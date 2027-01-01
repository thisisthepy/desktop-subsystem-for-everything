//! Disks on Linux.
//!
//! A device is opened with `O_EXCL`, which the host's kernel refuses while a file system, a swap area or
//! another device made of it (LVM, RAID, dm-crypt) has it or a partition of it. Where the user may not open
//! it, UDisks opens it for the user once polkit let them.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use dsx_base::dbus::open_disk;

use super::Held;

const BLOCKS: &str = "/sys/class/block";

pub(super) fn device(name: &str) -> Option<String> {
    let path = fs::canonicalize(name).ok()?;
    let is_one = fs::metadata(&path).is_ok_and(|about| about.file_type().is_block_device());
    is_one.then(|| path.display().to_string())
}

/// Locks the open file for as long as it is open, against other programs that lock it: another DSL, and
/// `losetup` or qemu. Linux keeps no others from it.
fn lock(file: &File, written: bool) -> Result<()> {
    let how = if written {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: an open file.
    match unsafe { libc::flock(file.as_raw_fd(), how | libc::LOCK_NB) } {
        0 => Ok(()),
        _ => Err(match Error::last_os_error() {
            why if why.kind() == ErrorKind::WouldBlock => {
                Error::new(ErrorKind::ResourceBusy, "another program uses it")
            }
            why => why,
        }),
    }
}

pub(super) fn open_image(path: &Path, written: bool) -> Result<File> {
    let open = |flags| {
        let mut how = OpenOptions::new();
        how.read(true).write(written);
        // A pipe would otherwise wait for its other end.
        how.custom_flags(flags | libc::O_NONBLOCK).open(path)
    };
    // Past the host's cache where its file system takes the sectors that the disk has. What the guest reads
    // is in memory once then.
    #[repr(align(4096))]
    struct Sector([u8; crate::disk_image::SECTOR as usize]);
    let mut first = Sector([0; crate::disk_image::SECTOR as usize]);
    let file = match open(libc::O_DIRECT) {
        Ok(file) if file.read_at(&mut first.0, 0).is_ok() => file,
        _ => open(0)?,
    };
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    lock(&file, written)?;
    Ok(file)
}

/// The devices below `name` in the kernel's list that it is made of, down to the disks.
fn made_of(name: &str, all: &mut BTreeSet<String>) {
    if !all.insert(name.to_owned()) {
        return;
    }
    let place = Path::new(BLOCKS).join(name);
    for below in fs::read_dir(place.join("slaves"))
        .into_iter()
        .flatten()
        .flatten()
    {
        made_of(&below.file_name().to_string_lossy(), all);
    }
    // The folder of a partition is in that of its disk.
    if place.join("partition").exists() {
        let disk = fs::canonicalize(&place).ok();
        let disk = disk
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::file_name);
        if let Some(disk) = disk {
            made_of(&disk.to_string_lossy(), all);
        }
    }
}

/// The devices that are mounted, each with where: what the kernel calls it, by its number or its path.
fn mounted() -> Result<Vec<(String, String)>> {
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    let name = |path: PathBuf| Some(path.file_name()?.to_str()?.to_owned());
    let one = |line: &str| {
        let mut words = line.split(' ').skip(2);
        let number = words.next()?;
        let place = words.nth(1)?.to_owned();
        let by_number = fs::canonicalize(format!("/sys/dev/block/{number}"));
        // Btrfs has a number of its own, and says the device's path.
        let source = line
            .split_once(" - ")
            .and_then(|(_, rest)| rest.split(' ').nth(1));
        let by_path = || fs::canonicalize(source.filter(|path| path.starts_with("/dev/"))?).ok();
        Some((by_number.ok().or_else(by_path).and_then(name)?, place))
    };
    Ok(mounts.lines().filter_map(one).collect())
}

/// Where the host's own files are.
const OWN: [&str; 6] = ["/", "/usr", "/var", "/boot", "/boot/efi", "/efi"];

/// All that the host itself is on.
fn own() -> Result<BTreeSet<String>> {
    let mut all = BTreeSet::new();
    for (name, _) in mounted()?
        .iter()
        .filter(|(_, at)| OWN.contains(&at.as_str()))
    {
        made_of(name, &mut all);
    }
    Ok(all)
}

#[cfg(test)]
pub(super) fn own_disks() -> Result<Vec<String>> {
    // A computer in a container is on no device.
    Ok(own()?.iter().map(|name| format!("/dev/{name}")).collect())
}

/// Why no guest is given the disk `name`, whoever asks: the host itself is on it, or a file system of it is
/// mounted. This takes no rights.
pub fn check(name: &str) -> std::result::Result<(), String> {
    let said = |why: Error| format!("{name}: {why}");
    let own_name = Path::new(name).file_name().unwrap_or_default();
    let own_name = own_name.to_string_lossy();
    let own = own().map_err(said)?;
    // A partition of the disk that the host is on is no other disk.
    let mut wanted = BTreeSet::new();
    made_of(&own_name, &mut wanted);
    if wanted.iter().any(|name| own.contains(name)) {
        return Err(format!(
            "{name}: it is the disk that this computer runs from, which no guest is given"
        ));
    }
    for (used, at) in mounted().map_err(said)? {
        let mut all = BTreeSet::new();
        made_of(&used, &mut all);
        if all.contains(own_name.as_ref()) {
            return Err(format!("{name}: it is in use at {at}; unmount it first"));
        }
    }
    Ok(())
}

/// Opens the disk `name` for this program alone, or says why not. The desktop asks the user for an
/// administrator's rights where the user has not the right to open it.
pub fn open_device(name: &str) -> std::result::Result<Held, String> {
    check(name)?;
    let said = |why: Error| match why.raw_os_error() {
        Some(libc::EBUSY) => format!("{name}: this computer uses it, or a partition of it"),
        _ => format!("{name}: {why}"),
    };
    let flags = libc::O_EXCL | libc::O_DIRECT;
    let open = |written| {
        let mut how = OpenOptions::new();
        how.read(true).write(written).custom_flags(flags).open(name)
    };
    let mut disk = match open(true) {
        Err(why) if why.raw_os_error() == Some(libc::EACCES) => {
            let device = name.rsplit('/').next().unwrap_or_default();
            open_disk(device, flags | libc::O_CLOEXEC).map_err(|why| format!("{name}: {why}"))?
        }
        // A card whose switch says that it is only read.
        Err(why) if why.raw_os_error() == Some(libc::EROFS) => open(false).map_err(said)?,
        opened => opened.map_err(said)?,
    };
    let size = disk.seek(SeekFrom::End(0)).map_err(said)?;
    let sector = number(&disk, BLKSSZGET).map_err(said)?;
    let only_read = number(&disk, BLKROGET).map_err(said)?;
    // The first sector is read once here, so that a disk that does not answer is heard of now.
    disk.seek(SeekFrom::Start(0)).map_err(said)?;
    #[repr(align(4096))]
    struct First([u8; 4096]);
    disk.read_exact(&mut First([0; 4096]).0).map_err(said)?;
    Ok(Held {
        disk,
        size,
        sector: sector as u64,
        written: only_read == 0,
        kept: Vec::new(),
    })
}

/// `linux/fs.h`: the size of a disk's sectors, and whether it is only read.
const BLKSSZGET: libc::c_ulong = 0x1268;
const BLKROGET: libc::c_ulong = 0x125e;

fn number(disk: &File, what: libc::c_ulong) -> Result<libc::c_int> {
    let mut number: libc::c_int = 0;
    // SAFETY: an open device, and a number that the call writes.
    match unsafe { libc::ioctl(disk.as_raw_fd(), what as _, &mut number) } {
        0 => Ok(number),
        _ => Err(Error::last_os_error()),
    }
}

/// The kernel looks at the partitions again as the last who had the device open to write closes it.
pub(super) fn let_go(_disk: &File) {}
