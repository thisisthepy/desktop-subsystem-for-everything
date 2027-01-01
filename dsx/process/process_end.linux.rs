//! By the program's pidfd, which is ready to be read once it ended.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd};

pub use dsx_kernel::links::Hearing as Follows;

/// The program, or `None` for one that is gone.
pub fn open(process: u32) -> io::Result<Option<OwnedFd>> {
    // SAFETY: a call that takes two numbers.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, process as libc::pid_t, 0) };
    if fd < 0 {
        let why = io::Error::last_os_error();
        return match why.raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            _ => Err(why),
        };
    }
    // SAFETY: the descriptor the call made, which nobody else has.
    Ok(Some(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
}

pub fn follow(program: OwnedFd, mut ended: impl FnMut() + Send + 'static) -> io::Result<Follows> {
    dsx_kernel::links::hear(program, move |_| {
        ended();
        false
    })
}
