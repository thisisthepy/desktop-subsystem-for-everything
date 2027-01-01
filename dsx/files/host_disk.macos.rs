//! Disks on macOS.
//!
//! A device is opened to be written, which the host's kernel refuses while a volume of it is mounted or
//! belongs to an APFS container that is in use. Where the user may not open it, the host's own `authopen`
//! asks for an administrator's password and gives the open device.

use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};

use super::Held;
use crate::passing::file_from;

/// `/dev/disk<number>`, or the same device without the host's cache (`/dev/rdisk<number>`).
pub(super) fn device(name: &str) -> Option<String> {
    let name = name.strip_prefix("/dev/")?;
    let number = name
        .strip_prefix("rdisk")
        .or_else(|| name.strip_prefix("disk"))?;
    let number: u32 = number.parse().ok()?;
    Some(format!("/dev/disk{number}"))
}

pub(super) fn open_image(path: &Path, written: bool) -> Result<File> {
    let mut how = OpenOptions::new();
    // A pipe would otherwise wait for its other end.
    how.read(true).write(written).custom_flags(libc::O_NONBLOCK);
    let file = how.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let lock = if written {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: an open file.
    if unsafe { libc::flock(file.as_raw_fd(), lock | libc::LOCK_NB) } != 0 {
        return Err(match Error::last_os_error() {
            why if why.kind() == ErrorKind::WouldBlock => {
                Error::new(ErrorKind::ResourceBusy, "another program uses it")
            }
            why => why,
        });
    }
    // Past the host's cache: what the guest reads is in memory once.
    // SAFETY: an open file.
    match unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) } {
        -1 => Err(Error::last_os_error()),
        _ => Ok(file),
    }
}

/// The numbers of the disks that `text` names: `disk3s1` is a part of the third.
fn numbers(text: &str) -> Vec<u32> {
    let after = text
        .match_indices("disk")
        .map(|(at, word)| &text[at + word.len()..]);
    let digits = after.map(|rest| rest.split(|letter: char| !letter.is_ascii_digit()).next());
    let mut all: Vec<u32> = digits
        .flatten()
        .filter_map(|number| number.parse().ok())
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// The disks that the host itself is on: the one that APFS shows, and those that it is made of.
fn own() -> std::result::Result<Vec<u32>, String> {
    let said = Command::new("/usr/sbin/diskutil")
        .args(["info", "-plist", "/"])
        .output();
    let said = said.map_err(|why| format!("diskutil: {why}"))?;
    match numbers(&String::from_utf8_lossy(&said.stdout)) {
        found if said.status.success() && !found.is_empty() => Ok(found),
        _ => Err("diskutil does not say which disk this computer runs from".to_owned()),
    }
}

#[cfg(test)]
pub(super) fn own_disks() -> std::result::Result<Vec<String>, String> {
    Ok(own()?
        .iter()
        .map(|number| format!("/dev/disk{number}"))
        .collect())
}

/// What is mounted: each device, and where.
fn mounted() -> std::result::Result<Vec<(String, String)>, String> {
    let said = Command::new("/sbin/mount").output();
    let said = said.map_err(|why| format!("mount: {why}"))?;
    let said = String::from_utf8_lossy(&said.stdout).into_owned();
    // `/dev/disk4s1 on /Volumes/Some disk (msdos, local)`
    let one = |line: &str| {
        let (device, rest) = line.split_once(" on ")?;
        let at = rest.rsplit_once(" (").map_or(rest, |(at, _)| at);
        Some((device.to_owned(), at.to_owned()))
    };
    Ok(said.lines().filter_map(one).collect())
}

/// Why no guest is given the disk `name`, whoever asks: the host itself is on it, or a volume of it is
/// mounted. This takes no rights.
pub fn check(name: &str) -> std::result::Result<(), String> {
    let wanted = numbers(name);
    let [wanted] = wanted.as_slice() else {
        return Err(format!("{name} is no disk of this computer"));
    };
    let own = own().map_err(|why| format!("{name}: {why}"))?;
    if own.contains(wanted) {
        return Err(format!(
            "{name}: it is the disk that this computer runs from, which no guest is given"
        ));
    }
    for (device, at) in mounted()? {
        if device.starts_with("/dev/disk") && numbers(&device).contains(wanted) {
            return Err(format!("{name}: it is in use at {at}; eject it there first (`diskutil unmountDisk {name}`)"));
        }
    }
    Ok(())
}

/// Has the host's `authopen` open the device, which asks the user.
fn ask(path: &str) -> std::result::Result<File, String> {
    let failed = |why: Error| format!("{path}: {why}");
    let (ours, theirs) = UnixStream::pair().map_err(failed)?;
    let mut asking = Command::new("/usr/libexec/authopen")
        .args(["-stdoutpipe", "-o", &libc::O_RDWR.to_string(), path])
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(theirs))
        .spawn()
        .map_err(failed)?;
    // Its own end closes with it, so this does not wait for one that is gone.
    let came = file_from(&ours);
    let ended = asking.wait().map_err(failed)?;
    match came.map_err(failed)? {
        Some(file) if ended.success() => Ok(file),
        _ => Err(format!(
            "{path}: an administrator did not allow it, or another program uses it"
        )),
    }
}

/// Opens the disk `name` for this program alone, or says why not. The host asks the user for an
/// administrator's password where the user has not the right to open it.
pub fn open_device(name: &str) -> std::result::Result<Held, String> {
    check(name)?;
    let path = name.replacen("/dev/disk", "/dev/rdisk", 1);
    let said = |why: Error| match why.raw_os_error() {
        Some(libc::EBUSY) => format!("{name}: this computer uses it, or a part of it"),
        _ => format!("{name}: {why}"),
    };
    let disk = match OpenOptions::new().read(true).write(true).open(&path) {
        Err(why) if why.kind() == ErrorKind::PermissionDenied => ask(&path)?,
        opened => opened.map_err(said)?,
    };
    let sector: u32 = number(&disk, BLOCK_SIZE).map_err(said)?;
    let count: u64 = number(&disk, BLOCK_COUNT).map_err(said)?;
    let written: u32 = number(&disk, IS_WRITABLE).map_err(said)?;
    Ok(Held {
        disk,
        size: count * u64::from(sector),
        sector: sector.into(),
        written: written != 0,
        kept: Vec::new(),
    })
}

/// `sys/disk.h`: the size of a device's blocks, how many it has, and whether it takes writes.
const BLOCK_SIZE: libc::c_ulong = 0x4004_6418;
const BLOCK_COUNT: libc::c_ulong = 0x4008_6419;
const IS_WRITABLE: libc::c_ulong = 0x4004_641d;

/// What the device answers `what` with, whose number has the size of `T` in it.
fn number<T: Default + Copy>(disk: &File, what: libc::c_ulong) -> Result<T> {
    assert_eq!((what >> 16) & 0x1fff, size_of::<T>() as libc::c_ulong);
    let mut number = T::default();
    // SAFETY: an open device, and a number of the size that the call writes.
    match unsafe { libc::ioctl(disk.as_raw_fd(), what, &mut number) } {
        0 => Ok(number),
        _ => Err(Error::last_os_error()),
    }
}

/// The host looks at the disk again by itself once nobody has it open to be written.
pub(super) fn let_go(_disk: &File) {}
