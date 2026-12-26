//! Reading what is about to be touched, on Windows.

use std::io::{Error, Result};
use windows_sys::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Has the host bring the `len` bytes at `at`, of views of files in this process, into its cache with as few
/// and as large reads as it can. It does not make them this process's.
pub(crate) fn reads(at: *mut u8, len: usize) -> Result<()> {
    let range = WIN32_MEMORY_RANGE_ENTRY {
        VirtualAddress: at.cast(),
        NumberOfBytes: len,
    };
    // SAFETY: the call takes one range by its address, and changes no byte of it.
    match unsafe { PrefetchVirtualMemory(GetCurrentProcess(), 1, &range, 0) } {
        0 => Err(Error::last_os_error()),
        _ => Ok(()),
    }
}
