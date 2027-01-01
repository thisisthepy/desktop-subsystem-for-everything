//! What the kernel has the host do while its task sleeps, on a thread that is none of its processors.
//!
//! A processor that waits in the host takes no interrupts, and whoever wants a word of every processor waits with
//! it. So a call that may take long is made here.

use std::sync::{Condvar, Mutex, PoisonError};

#[cfg_attr(windows, path = "aside.mingw.rs")]
#[cfg_attr(not(windows), path = "aside.posix.rs")]
mod host;

/// What is to be done.
pub(crate) type Work = Box<dyn FnOnce() + Send>;

/// How much is under way.
static GOING: Mutex<usize> = Mutex::new(0);
static LESS: Condvar = Condvar::new();

/// Counts one that is under way, until it is done or was not begun.
struct Going;

impl Going {
    fn new() -> Self {
        *GOING.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Self
    }
}

impl Drop for Going {
    fn drop(&mut self) {
        *GOING.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        LESS.notify_all();
    }
}

/// Has `work` done on another thread, and waits for nothing. Where the host has none, it is done before this
/// returns.
pub(crate) fn does(work: impl FnOnce() + Send + 'static) {
    let going = Going::new();
    let work: Work = Box::new(move || {
        work();
        drop(going);
    });
    if let Err(work) = host::give(work) {
        work();
    }
}

/// Waits until all is done. What is under way uses what the kernel's end takes away.
pub(crate) fn over() {
    let going = GOING.lock().unwrap_or_else(PoisonError::into_inner);
    drop(
        LESS.wait_while(going, |going| *going > 0)
            .unwrap_or_else(PoisonError::into_inner),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn nfr4_what_is_done_aside_is_waited_for_by_nobody_but_the_end() {
        let (go_on, goes_on) = channel::<()>();
        let (done, is_done) = channel();
        let caller = std::thread::current().id();
        does(move || {
            // Nobody waits for this one meanwhile, or this never comes.
            goes_on.recv().unwrap();
            done.send(std::thread::current().id()).unwrap();
        });
        go_on.send(()).unwrap();
        over();
        assert_ne!(is_done.recv_timeout(Duration::ZERO).unwrap(), caller);
    }
}
