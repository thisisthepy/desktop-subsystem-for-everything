//! Linux and macOS: the kernel's program is given the open file, so the host counts it as held
//! until both are gone.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};

use dsx_files::lock::Lock;

/// The file says so itself.
pub fn kernel_left(_state: &Path, _wait: bool) -> io::Result<bool> {
    Ok(false)
}

/// The host itself knows which ones run.
#[derive(Debug, Default)]
pub struct Kernels {}

impl Kernels {
    pub fn start(&self, lock: &Lock, _state: &Path, kernel: &mut Command) -> io::Result<Child> {
        start(lock, kernel)
    }

    /// It held the file no longer than it ran.
    pub fn ended(&self, _state: &Path, _process: u32) {}
}

fn start(lock: &Lock, kernel: &mut Command) -> io::Result<Child> {
    let file = lock.give().as_raw_fd();
    // SAFETY: only calls that may be made between a fork and an exec. The signals this service
    // waits for ([`crate::session_end`]) are blocked in it, and are not to be in the kernel.
    unsafe {
        kernel.pre_exec(move || {
            let mut none = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            match libc::fcntl(file, libc::F_SETFD, 0) {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            }
        })
    };
    kernel.spawn()
}

/// The kernel runs in a container, whose program ends with 128 and the signal when a signal ended
/// the kernel. That signal is named too.
pub fn how_ended(status: ExitStatus) -> String {
    match status.code() {
        Some(code @ 129..=192) => format!("{status}, {}", ExitStatus::from_raw(code - 128)),
        _ => status.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr1_the_signal_that_ended_the_kernel_is_named_in_its_container_and_out_of_it() {
        let exited = |code: i32| how_ended(ExitStatus::from_raw(code << 8));
        assert_eq!(exited(3), "exit status: 3");
        assert_eq!(exited(128 + 9), "exit status: 137, signal: 9 (SIGKILL)");
        assert_eq!(how_ended(ExitStatus::from_raw(9)), "signal: 9 (SIGKILL)");
    }
}
