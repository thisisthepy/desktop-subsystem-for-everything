//! Reading what is about to be touched, on Linux and macOS.

use std::io::{Error, Result};

/// Has the host read the `len` bytes at `at`, of maps of files in this process, into its cache ahead.
pub(crate) fn reads(at: *mut u8, len: usize) -> Result<()> {
    // SAFETY: advice about the range, which changes no byte of it.
    match unsafe { libc::madvise(at.cast(), len, libc::MADV_WILLNEED) } {
        0 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}
