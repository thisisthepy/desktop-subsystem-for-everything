//! The host's clock on Windows: the time since this process first read it. A guest process
//! reads no clock of the host itself there, so the kernel's clock only has to go on evenly.
//!
//! The timer's wait on Windows: a high-resolution waitable timer, waited for together with an
//! event that a processor sets when it asks for another time. A wait with a timeout in
//! milliseconds (what `Condvar::wait_timeout` and `WaitForSingleObject` take) ends on the
//! system's clock tick, 15.6 ms by default, so a guest timer asked for 1 ms from now would go off
//! up to a tick late. Raising the whole system's timer resolution (`timeBeginPeriod`) would make
//! those waits precise at the cost of every program's power; a high-resolution timer is precise
//! for this wait alone.

use std::io;
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, WAIT_FAILED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};
use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;

/// Nanoseconds since this process first asked.
pub(super) fn monotonic() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// How long the computer was awake. The other clock here goes on while it sleeps.
pub(super) fn awake() -> Duration {
    let mut tenths_of_micros = 0;
    // SAFETY: the call writes the one value, this frame's.
    unsafe { QueryUnbiasedInterruptTime(&mut tenths_of_micros) };
    Duration::from_nanos(tenths_of_micros.saturating_mul(100))
}

/// A handle this process owns, closed when dropped.
struct Owned(HANDLE);

// SAFETY: a handle to an event or a timer may be used and closed from any thread.
unsafe impl Send for Owned {}
// SAFETY: as above; setting and waiting are the kernel's own synchronisation.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own and nothing uses it any more.
        unsafe { CloseHandle(self.0) };
    }
}

/// An event of this process's own that resets when a wait takes it, not set. A set made while nobody waits
/// stays set for the next wait.
fn event() -> io::Result<Owned> {
    // SAFETY: an unnamed event with no attributes.
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    match event.is_null() {
        true => Err(io::Error::last_os_error()),
        false => Ok(Owned(event)),
    }
}

/// What one of the kernel's processors sleeps on while it has nothing to do: an event, which a guest
/// process that has a handle of its own to it rings as well.
pub(super) struct Ring(Owned);

impl Ring {
    /// `_word` is the processor's word of waiting interrupts.
    pub(super) fn new(_word: &AtomicU64) -> io::Result<Ring> {
        event().map(Ring)
    }

    /// Wakes who sleeps on it, or has its next sleep end at once.
    pub(super) fn ring(&self) {
        // SAFETY: this value's own event.
        unsafe { SetEvent(self.0 .0) };
    }

    /// The handle of the event in this process.
    pub(super) fn number(&self) -> Option<usize> {
        Some(self.0 .0 as usize)
    }

    /// Lets go of `held`, sleeps until [`Ring::ring`], and takes `lock` again. It may also return earlier.
    pub(super) fn wait<'a, T>(
        &self,
        held: MutexGuard<'a, T>,
        lock: &'a Mutex<T>,
    ) -> MutexGuard<'a, T> {
        drop(held);
        // SAFETY: this value's own event.
        let woke = unsafe { WaitForSingleObject(self.0 .0, INFINITE) };
        debug_assert_ne!(woke, WAIT_FAILED, "the event is its own");
        lock.lock().unwrap_or_else(|held| held.into_inner())
    }
}

/// What the kernel's timer thread sleeps on until the first time a processor asked for, or
/// until a processor asks for one before it.
pub(super) struct Alarm {
    /// Set when a processor asked for another time, or the kernel is gone. It resets when a
    /// wait takes it, and a set made while nobody waits stays set for the next wait, so no ask
    /// is missed between the timer thread letting go of the lock and its wait.
    asked: Owned,
    /// Goes off at the time the timer thread waits for, to within the hardware's clock rather
    /// than the system's tick.
    timer: Owned,
}

impl Alarm {
    pub(super) fn new() -> io::Result<Alarm> {
        Ok(Alarm {
            asked: event()?,
            timer: timer()?,
        })
    }

    /// Wakes the timer thread: a processor asked for an earlier time, or the kernel is gone.
    pub(super) fn ring(&self) {
        // SAFETY: this value's own event.
        unsafe { SetEvent(self.asked.0) };
    }

    /// The handle of what rings it, in this process.
    pub(super) fn number(&self) -> Option<usize> {
        Some(self.asked.0 as usize)
    }

    /// Lets go of `held`, sleeps until `until` (with none, for good) or until [`ring`], and
    /// takes `lock` again. It may also return earlier; the caller looks at the time again.
    ///
    /// [`ring`]: Alarm::ring
    pub(super) fn wait<'a, T>(
        &self,
        held: MutexGuard<'a, T>,
        lock: &'a Mutex<T>,
        until: Option<Instant>,
    ) -> MutexGuard<'a, T> {
        // The time is set before the lock goes, so a later ask, which comes under the lock,
        // rings after it.
        let timed = until.is_some_and(|until| self.set(until));
        drop(held);
        let woke = if timed {
            let both = [self.asked.0, self.timer.0];
            // SAFETY: both handles are this value's own and live as long as it.
            unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, INFINITE) }
        } else if let Some(until) = until {
            // The timer could not be set: a wait on the system's tick keeps the time, late.
            let left = until.saturating_duration_since(Instant::now());
            let millis = left
                .as_nanos()
                .div_ceil(1_000_000)
                .min(INFINITE as u128 - 1) as u32;
            // SAFETY: this value's own event.
            unsafe { WaitForSingleObject(self.asked.0, millis) }
        } else {
            // SAFETY: this value's own event.
            unsafe { WaitForSingleObject(self.asked.0, INFINITE) }
        };
        debug_assert_ne!(woke, WAIT_FAILED, "the timer's handles are its own");
        lock.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Sets the timer to go off at `until`, from now. True when it is set.
    fn set(&self, until: Instant) -> bool {
        // A due time below zero is relative, in units of 100 ns; rounded up, so the timer never
        // goes off before `until`, and at least one unit, so it is never taken as absolute.
        let left = until.saturating_duration_since(Instant::now());
        let units = left.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64;
        let due = -units;
        // SAFETY: this value's own timer; a single time, with no routine to call.
        unsafe { SetWaitableTimer(self.timer.0, &due, 0, None, std::ptr::null(), 0) != 0 }
    }
}

/// A waitable timer that resets when a wait takes it: a high-resolution one, or on a Windows
/// older than 10 version 1803, which has none, an ordinary one, which goes off on the tick.
fn timer() -> io::Result<Owned> {
    let make = |flags| {
        // SAFETY: an unnamed timer with no attributes.
        unsafe {
            CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), flags, TIMER_ALL_ACCESS)
        }
    };
    let precise = make(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION);
    if !precise.is_null() {
        return Ok(Owned(precise));
    }
    // SAFETY: reads the calling thread's last error, which the failed call set.
    let why = unsafe { GetLastError() };
    let plain = make(0);
    if plain.is_null() {
        return Err(io::Error::from_raw_os_error(why as i32));
    }
    Ok(Owned(plain))
}
