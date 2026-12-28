//! What Windows says of its memory: its figures (`GlobalMemoryStatusEx`) and when it runs low
//! (a memory resource notification), for `/proc/pressure/memory` and the watches of the guest's
//! programs.
//!
//! Windows counts no stall time itself. It signals one notification object while its memory is
//! low and another while it is plentiful again: those two events bound each stretch in which the
//! guest's programs stall for memory, and the stall is counted from their times
//! ([`super::Tracker`]). Low memory on Windows is the point where it takes pages from programs to
//! give them to others, so every program that runs may wait for its pages: the stretch counts as
//! `full`, and so as `some` too.
//!
//! One wait of Windows' thread pool is registered at a time, for the low object while memory is
//! plentiful and for the high one while it is low, from the kernel's start, so the figures are
//! there before any program asks. A watch is woken by a thread pool timer, set once to the
//! moment its stall reaches what it asked for, and only while memory is low. The kernel's own
//! ([`super::SHORT`]) needs none: it is told in the callback that memory ran low.

#[cfg(feature = "counts")]
#[path = "pressure_trial.mingw.rs"]
pub(crate) mod trial;

use super::{Figures, Level, Stall, SHORT};
use std::ffi::c_void;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateMemoryResourceNotification, HighMemoryResourceNotification, LowMemoryResourceNotification,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CloseThreadpoolTimer, CreateThreadpoolTimer, RegisterWaitForSingleObject, SetThreadpoolTimer,
    UnregisterWaitEx, WaitForThreadpoolTimerCallbacks, INFINITE, PTP_CALLBACK_INSTANCE, PTP_TIMER,
    WT_EXECUTEONLYONCE,
};

pub(super) fn figures() -> Option<Figures> {
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        // SAFETY: a plain structure, all of whose fields may be zero.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: room of the size its first field says.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    // Windows counts what is free and what its standby cache could give back as one figure: both
    // are what a program could have at once.
    Some(Figures {
        total: status.ullTotalPhys,
        free: status.ullAvailPhys,
        available: status.ullAvailPhys,
        // Windows counts the guest's processes as no group of their own: what the host uses.
        used: status.ullTotalPhys.saturating_sub(status.ullAvailPhys),
    })
}

pub(super) fn stalls() -> Option<String> {
    super::tracker().text(Instant::now())
}

/// A handle of Windows that this module alone owns.
struct Owned(HANDLE);

// SAFETY: a handle of the process, which any thread may use.
unsafe impl Send for Owned {}
// SAFETY: as above; Windows' calls on it are its own to order.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: opened by this module, and closed once here.
        unsafe { CloseHandle(self.0) };
    }
}

/// The notification objects: memory has run low, and memory is plentiful.
struct Notifications {
    low: Owned,
    high: Owned,
}

impl Notifications {
    fn new() -> io::Result<Self> {
        let made = |kind| {
            // SAFETY: a plain value.
            let handle = unsafe { CreateMemoryResourceNotification(kind) };
            if handle.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(Owned(handle))
            }
        };
        Ok(Self {
            low: made(LowMemoryResourceNotification)?,
            high: made(HighMemoryResourceNotification)?,
        })
    }
}

/// The thread pool timer that wakes the next watch.
struct Timer(PTP_TIMER);

// SAFETY: a thread pool object, which any thread may set.
unsafe impl Send for Timer {}
// SAFETY: as above.
unsafe impl Sync for Timer {}

impl Timer {
    /// Goes off once at `at`, or never with none; what was set before is replaced.
    fn set(&self, at: Option<Instant>) {
        match at {
            Some(at) => {
                // Relative, in units of 100 ns, as a negative FILETIME.
                let wait = at.saturating_duration_since(Instant::now());
                let units = -(i64::try_from(wait.as_nanos() / 100).unwrap_or(i64::MAX)).max(1);
                let due = FILETIME {
                    dwLowDateTime: units as u32,
                    dwHighDateTime: (units >> 32) as u32,
                };
                // SAFETY: a timer of this module's, and a time it copies.
                unsafe { SetThreadpoolTimer(self.0, &due, 0, 0) };
            }
            // SAFETY: as above; no time stops the timer.
            None => unsafe { SetThreadpoolTimer(self.0, std::ptr::null(), 0, 0) },
        }
    }
}

struct State {
    /// The wait registered now.
    wait: Option<Owned>,
    notifications: Option<Notifications>,
    /// The shortages that a build which counts is told of besides.
    #[cfg(feature = "counts")]
    trial: Option<trial::Shortages>,
}

struct Shared {
    fired: Box<dyn Fn(u64) + Send + Sync>,
    state: Mutex<State>,
    timer: Option<Timer>,
}

impl Shared {
    /// Tells the waiters of the watches due at `now`, and sets the timer for the next one.
    fn wake(&self, now: Instant) {
        let (due, next) = {
            let mut tracker = super::tracker();
            (tracker.due(now), tracker.next())
        };
        if let Some(timer) = &self.timer {
            timer.set(next);
        }
        for watch in due {
            (self.fired)(watch);
        }
    }
}

pub(super) struct Watches(Arc<Shared>);

impl Watches {
    pub(super) fn new(fired: Box<dyn Fn(u64) + Send + Sync>) -> Self {
        let notifications = Notifications::new();
        let shared = Arc::new_cyclic(|weak: &std::sync::Weak<Shared>| {
            // SAFETY: a callback of this module's; its context is `Shared`, which outlives the
            // timer (`Drop` closes it after waiting for its callbacks).
            let timer = unsafe {
                CreateThreadpoolTimer(
                    Some(deadline),
                    weak.as_ptr().cast_mut().cast(),
                    std::ptr::null(),
                )
            };
            Shared {
                fired,
                state: Mutex::new(State {
                    wait: None,
                    notifications: None,
                    #[cfg(feature = "counts")]
                    trial: None,
                }),
                timer: (timer != 0).then_some(Timer(timer)),
            }
        });
        let watches = Self(shared);
        #[cfg(feature = "counts")]
        {
            let shared = watches.0.clone();
            let trial = trial::Shortages::start(move || (shared.fired)(SHORT));
            (watches.0.state.lock())
                .unwrap_or_else(PoisonError::into_inner)
                .trial = trial;
        }
        let started = notifications.and_then(|notifications| {
            let mut state = watches
                .0
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.notifications = Some(notifications);
            super::tracker().listening(Instant::now());
            let wait = register(Arc::as_ptr(&watches.0), &state, For::Low)?;
            state.wait = Some(wait);
            Ok(())
        });
        if let Err(error) = started {
            eprintln!("the guest is not told when the host's memory runs low: {error}");
        }
        if watches.0.timer.is_none() {
            eprintln!(
                "the guest's memory pressure watches cannot be woken: {}",
                io::Error::last_os_error()
            );
        }
        watches
    }

    pub(super) fn add(&self, watch: u64, stall: Stall) -> io::Result<()> {
        if self.0.timer.is_none()
            || self
                .0
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .wait
                .is_none()
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let now = Instant::now();
        super::tracker().add(watch, stall, now);
        // A watch made while memory is low may be due sooner than the timer is set.
        self.0.wake(now);
        Ok(())
    }

    pub(super) fn remove(&self, watch: u64) {
        super::tracker().remove(watch);
        if let Some(timer) = &self.0.timer {
            timer.set(super::tracker().next());
        }
    }
}

impl Drop for Watches {
    fn drop(&mut self) {
        #[cfg(feature = "counts")]
        {
            // Its thread ends with this, and does not wait for the lock.
            let trial = (self.0.state.lock())
                .unwrap_or_else(PoisonError::into_inner)
                .trial
                .take();
            drop(trial);
        }
        let wait = (self.0.state.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .wait
            .take();
        // Waits for a callback under way, which uses `Shared` through its raw pointer.
        if let Some(wait) = wait {
            unregister(wait, true);
        }
        if let Some(timer) = &self.0.timer {
            timer.set(None);
            // SAFETY: the timer of this module's, closed once, after its callbacks returned.
            unsafe {
                WaitForThreadpoolTimerCallbacks(timer.0, 1);
                CloseThreadpoolTimer(timer.0);
            }
        }
    }
}

/// Which object a registered wait is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum For {
    Low,
    High,
}

/// Registers a wait for the object `what` stands for, of `state`'s notifications, with
/// `shared` as the callback's context.
fn register(shared: *const Shared, state: &State, what: For) -> io::Result<Owned> {
    let notifications = state
        .notifications
        .as_ref()
        .ok_or(io::ErrorKind::NotFound)?;
    let (object, callback): (HANDLE, unsafe extern "system" fn(*mut c_void, bool)) = match what {
        For::Low => (notifications.low.0, ran_low),
        For::High => (notifications.high.0, plentiful),
    };
    let mut wait: HANDLE = std::ptr::null_mut();
    // SAFETY: an object of this module's, an out pointer, and a context that stays until the
    // wait is unregistered: `Watches` does that, waiting for its callback, before `Shared` goes,
    // and a callback registers the next wait only while it holds the state's lock.
    let registered = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            object,
            Some(callback),
            shared.cast(),
            INFINITE,
            WT_EXECUTEONLYONCE,
        )
    };
    if registered == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Owned(wait))
}

/// Unregisters `wait`; with `finish`, after its callback under way has returned. Without, from
/// that callback itself.
fn unregister(wait: Owned, finish: bool) {
    let completion = if finish {
        INVALID_HANDLE_VALUE
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: a wait this module registered, unregistered once; the handle is no object to close.
    unsafe { UnregisterWaitEx(wait.0, completion) };
    std::mem::forget(wait);
}

/// The callback of a wait for `what`: the stall begins or ends now, and the wait that ran is
/// replaced by the one for the other object.
///
/// # Safety
/// `context` is the `Shared` of the `Watches` that registered the wait.
unsafe fn next(context: *mut c_void, what: For) {
    // SAFETY: as the caller promises; `Watches` keeps it until this has returned.
    let shared = unsafe { &*(context as *const Shared) };
    let now = Instant::now();
    let (began, ran) = {
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.wait.is_none() {
            // Unregistered meanwhile, by `Drop`, which waits for this.
            return;
        }
        let (level, following) = match what {
            For::Low => (Level::Critical, For::High),
            For::High => (Level::Normal, For::Low),
        };
        let began = super::tracker().level(level, now);
        let ran = match register(std::ptr::from_ref(shared), &state, following) {
            Ok(wait) => state.wait.replace(wait),
            Err(error) => {
                eprintln!("the guest is not told of the host's memory any more: {error}");
                state.wait.take()
            }
        };
        (began, ran)
    };
    if let Some(ran) = ran {
        unregister(ran, false);
    }
    if began {
        (shared.fired)(SHORT);
    }
    crate::start::memory_low(what == For::Low);
    shared.wake(now);
}

unsafe extern "system" fn ran_low(context: *mut c_void, _: bool) {
    // SAFETY: registered with this context by `register`.
    unsafe { next(context, For::Low) }
}

unsafe extern "system" fn plentiful(context: *mut c_void, _: bool) {
    // SAFETY: registered with this context by `register`.
    unsafe { next(context, For::High) }
}

/// The timer's callback: a watch's stall has reached what it asked for.
unsafe extern "system" fn deadline(_: PTP_CALLBACK_INSTANCE, context: *mut c_void, _: PTP_TIMER) {
    // SAFETY: the timer was made with its `Shared` as the context, which outlives it.
    let shared = unsafe { &*(context as *const Shared) };
    shared.wake(Instant::now());
}
