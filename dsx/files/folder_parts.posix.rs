//! One read into several places in memory, on Linux and macOS.

use std::fs::File;
use std::io::{Error, IoSliceMut, Result};
use std::os::fd::AsRawFd;

/// The most parts that one call takes (`IOV_MAX` of both).
const MOST: usize = 1024;

/// Reads from byte `at` into the first of `parts`, then the next. How many bytes came: fewer than there is room
/// for where the file ends, and where there are more parts than one call takes.
pub(in super::super) fn read_parts(
    file: &File,
    _past_cache: bool,
    at: u64,
    parts: &mut [IoSliceMut<'_>],
) -> Result<usize> {
    let at = libc::off_t::try_from(at).map_err(|_| Error::from_raw_os_error(libc::EINVAL))?;
    let count = parts.len().min(MOST);
    // SAFETY: an open file, and parts that can be written, which are laid out as the call takes them.
    let read = unsafe {
        libc::preadv(
            file.as_raw_fd(),
            parts.as_mut_ptr().cast(),
            count as libc::c_int,
            at,
        )
    };
    usize::try_from(read).map_err(|_| Error::last_os_error())
}
