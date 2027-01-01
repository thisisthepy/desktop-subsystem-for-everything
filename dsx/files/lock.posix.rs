//! Linux and macOS lock an open file for one holder.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

/// The file, which closes when this process runs another program unless it is told otherwise.
fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn lock(file: &File, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: the file is open for the call.
    match unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | flags) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

pub fn take(path: &Path) -> io::Result<Option<File>> {
    let file = open(path)?;
    match lock(&file, libc::LOCK_NB) {
        Ok(()) => Ok(Some(file)),
        Err(why) if why.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(why) => Err(why),
    }
}

/// Nobody holds it any more, whoever has a copy of the open file.
pub fn let_go(file: &File) {
    // Only a file that is not open could fail here.
    // SAFETY: the file is open for the call.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
}

pub fn wait(path: &Path) -> io::Result<File> {
    let file = open(path)?;
    loop {
        match lock(&file, 0) {
            Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
            locked => return locked.map(|()| file),
        }
    }
}
