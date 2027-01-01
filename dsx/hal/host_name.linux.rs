//! Linux's name of the computer, which its kernel has, and tells of a change of through the file that says it: a
//! `poll` of `/proc/sys/kernel/hostname` for `POLLPRI` returns once another name was set.

use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::thread::JoinHandle;

const NAME: &str = "/proc/sys/kernel/hostname";

pub(super) fn now() -> Option<String> {
    super::without_domain(&std::fs::read_to_string(NAME).ok()?)
}

pub(super) struct Watch {
    stop: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    pub(super) fn new(changed: Box<dyn Fn() + Send + Sync>) -> Result<Self> {
        // The kernel counts changes from when the file was opened, so none is missed from here on.
        let file = File::open(NAME)?;
        // SAFETY: makes a descriptor.
        let stop = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if stop < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: made just now, and this one's own.
        let stop = unsafe { OwnedFd::from_raw_fd(stop) };
        let stopped = stop.try_clone()?;
        let run = move || {
            let waited = |fd: &dyn AsRawFd, events| libc::pollfd {
                fd: fd.as_raw_fd(),
                events,
                revents: 0,
            };
            loop {
                let mut both = [waited(&file, libc::POLLPRI), waited(&stopped, libc::POLLIN)];
                // SAFETY: as many of them as is said.
                if unsafe { libc::poll(both.as_mut_ptr(), 2, -1) } < 0 {
                    if Error::last_os_error().kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                if both[1].revents != 0 {
                    return;
                }
                if both[0].revents & libc::POLLPRI != 0 {
                    changed();
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("host name".into())
            .spawn(run)?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: eight bytes into the descriptor that the thread waits on.
        unsafe { libc::write(self.stop.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
