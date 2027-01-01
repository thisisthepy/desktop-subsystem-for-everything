//! By a kqueue that is told of the program's exit alone, and is itself ready to be read then.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub use dsx_kernel::links::Hearing as Follows;

/// What is told of the program, or `None` for one that is gone.
pub fn open(process: u32) -> io::Result<Option<OwnedFd>> {
    // SAFETY: the call has no arguments.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor the call made, which nobody else has.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    // SAFETY: a descriptor of this program's own, which no program that it starts is to have.
    unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    let exit = libc::kevent {
        ident: process as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: one record in, none out, and no time to wait.
    let added = unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            &exit,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if added < 0 {
        let why = io::Error::last_os_error();
        return match why.raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            _ => Err(why),
        };
    }
    Ok(Some(queue))
}

pub fn follow(program: OwnedFd, mut ended: impl FnMut() + Send + 'static) -> io::Result<Follows> {
    dsx_kernel::links::hear(program, move |_| {
        ended();
        false
    })
}
