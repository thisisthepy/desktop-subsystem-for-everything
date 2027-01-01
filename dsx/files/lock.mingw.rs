//! Windows locks a range of an open file for one holder.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, ERROR_LOCK_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
};
use windows_sys::Win32::System::IO::OVERLAPPED;

fn lock(path: &Path, flags: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let mut whole = OVERLAPPED::default();
    // SAFETY: the file is open for the call, which waits in the call itself when it waits at all.
    let locked = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | flags,
            0,
            u32::MAX,
            u32::MAX,
            &mut whole,
        )
    };
    match locked {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(file),
    }
}

pub fn take(path: &Path) -> io::Result<Option<File>> {
    let held = [ERROR_LOCK_VIOLATION, ERROR_IO_PENDING].map(|code| Some(code as i32));
    match lock(path, LOCKFILE_FAIL_IMMEDIATELY) {
        Ok(file) => Ok(Some(file)),
        Err(why) if held.contains(&why.raw_os_error()) => Ok(None),
        Err(why) => Err(why),
    }
}

pub fn wait(path: &Path) -> io::Result<File> {
    lock(path, 0)
}
