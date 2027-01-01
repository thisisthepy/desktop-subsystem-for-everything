//! The host's clock on a host with POSIX calls (Linux, macOS): its monotonic clock read as it is.
//! On Linux that is `CLOCK_MONOTONIC`, which a guest process reads without the guest's kernel
//! (the call passes). On macOS it is `CLOCK_UPTIME_RAW`, the processor's counter that a guest
//! process in its compartment reads too, in nanoseconds: it stops while the computer sleeps, as
//! Linux's monotonic clock does. Either way the kernel's clock and a guest process's are one
//! clock, and the two never disagree.
//!
//! The timer's wait is a condition variable's with a deadline in nanoseconds, which the host's
//! kernel keeps with a high-resolution timer: on Linux a futex (late by the thread's timer slack
//! at most, 50 µs by default), on macOS a timed wait the host's kernel wakes at the deadline.

use std::io;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg_attr(target_os = "linux", path = "ring.linux.rs")]
#[cfg_attr(target_os = "macos", path = "ring.macos.rs")]
mod ring;
pub(super) use ring::Ring;

/// What the kernel's timer thread sleeps on until the first time a processor asked for, or
/// until a processor asks for one before it.
pub(super) struct Alarm {
    rung: Condvar,
}

impl Alarm {
    pub(super) fn new() -> io::Result<Alarm> {
        Ok(Alarm {
            rung: Condvar::new(),
        })
    }

    /// Wakes the timer thread: a processor asked for an earlier time, or the kernel is gone. The
    /// change it tells of was made under the lock the timer thread waits with, so a timer thread
    /// that has not begun to wait yet finds it.
    pub(super) fn ring(&self) {
        self.rung.notify_one();
    }

    /// No other process rings it: no program's thread carries a processor on these hosts.
    pub(super) fn number(&self) -> Option<usize> {
        None
    }

    /// Lets go of `held`, sleeps until `until` (with none, for good) or until [`ring`], and
    /// takes the lock again. It may also return earlier; the caller looks at the time again.
    ///
    /// [`ring`]: Alarm::ring
    pub(super) fn wait<'a, T>(
        &self,
        held: MutexGuard<'a, T>,
        _lock: &'a Mutex<T>,
        until: Option<Instant>,
    ) -> MutexGuard<'a, T> {
        match until {
            None => self
                .rung
                .wait(held)
                .unwrap_or_else(|held| held.into_inner()),
            Some(until) => {
                let left = until.saturating_duration_since(Instant::now());
                match self.rung.wait_timeout(held, left) {
                    Ok((held, _)) => held,
                    Err(held) => held.into_inner().0,
                }
            }
        }
    }
}

/// The host's monotonic clock.
#[cfg(target_os = "linux")]
const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
#[cfg(target_os = "macos")]
const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;

/// The host's monotonic clock, in nanoseconds.
pub(super) fn monotonic() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a whole timespec of this frame's; the clock always exists.
    unsafe { libc::clock_gettime(CLOCK, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// How long the computer was awake: this clock stops while it sleeps.
pub(super) fn awake() -> Duration {
    Duration::from_nanos(monotonic())
}

#[cfg(test)]
mod tests {
    use super::{monotonic, CLOCK};

    fn host_monotonic() -> u64 {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: as in `monotonic`.
        unsafe { libc::clock_gettime(CLOCK, &mut now) };
        now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
    }

    #[test]
    fn fr49_the_kernels_clock_reads_what_a_guest_process_reads_from_the_host() {
        // A reading of the host's clock that a guest process makes itself, the kernel's, and the
        // host's again: the kernel's lies between them, as one clock's readings do.
        for _ in 0..1000 {
            let before = host_monotonic();
            let kernel = monotonic();
            let after = host_monotonic();
            assert!(
                before <= kernel && kernel <= after,
                "{before} {kernel} {after}"
            );
        }
    }
}
