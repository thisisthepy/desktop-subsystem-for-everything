//! One service for each user at a time, with the kernels it runs.
//!
//! The service holds a file while it runs. A service that crashed leaves its kernels to power their
//! guests off, which have the distributions' disks open until they are done, so the file counts as
//! held until those kernels are gone too.

use std::io;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};

use crate::layout;
use dsx_files::lock::Lock;

#[cfg(windows)]
#[path = "running.mingw.rs"]
mod host;
#[cfg(not(windows))]
#[path = "running.native.rs"]
mod host;

/// Held while this process runs the user's distributions, or keeps them from running.
#[derive(Debug)]
pub struct Running(#[cfg_attr(windows, allow(dead_code))] Lock, host::Kernels);

impl Running {
    /// `None` while another service, or a kernel of one that crashed, runs.
    pub fn take(state: &Path) -> io::Result<Option<Running>> {
        match Lock::take(&layout::running(state))? {
            Some(lock) if !host::kernel_left(state, false)? => {
                Ok(Some(Running(lock, host::Kernels::default())))
            }
            _ => Ok(None),
        }
    }

    /// [`Running::take`], sleeping until the one before is gone.
    pub fn wait(state: &Path) -> io::Result<Running> {
        let lock = Lock::wait(&layout::running(state))?;
        host::kernel_left(state, true)?;
        Ok(Running(lock, host::Kernels::default()))
    }

    /// Starts a kernel's program, which this then stands for as well.
    pub fn start(&self, state: &Path, kernel: &mut Command) -> io::Result<Child> {
        self.1.start(&self.0, state, kernel)
    }

    /// The kernel's program with the number `process` ended.
    pub fn ended(&self, state: &Path, process: u32) {
        self.1.ended(state, process);
    }
}

/// How the kernel's program ended, as the host says it: its exit code, or the signal that ended it.
pub fn how_ended(status: ExitStatus) -> String {
    host::how_ended(status)
}
