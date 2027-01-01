//! The host's file calls behind [`super::Folders`], on Linux.

use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::{About, Errno, FILE, FOLDER, LINK};

#[path = "folder_holes.posix.rs"]
mod holes;
/// The names in a folder.
#[path = "folder_names.posix.rs"]
mod names;
pub(super) use holes::{hole, Holes};
pub(super) use names::{names, Found};
/// Links and names as they are.
#[path = "folder_links.posix.rs"]
mod links;
pub(super) use links::{link, make_link, name_for, name_of, remove_link, LinkAt};
#[path = "folder_parts.posix.rs"]
mod parts;
pub(super) use parts::read_parts;

/// What a file is opened for.
#[derive(Clone, Copy)]
pub(super) enum For {
    Looking,
    Reading,
    Writing,
    Both,
    /// Read and written past the host's cache.
    Direct,
    /// Its times and whether it may be written.
    Changing,
    /// Read past the host's cache.
    ReadingDirect,
}

/// Whether names are found by other spellings ([`About::folds`]).
pub(super) const FOLDS: u32 = 0;

/// Whether the time of the last write is noted when the file it was made through is closed.
pub(super) const NOTES_LATE: bool = false;

/// Whether a process in a container changes a file it was given as whoever gave it can.
pub(super) const GIVEN_WHOLE: bool = true;

pub(super) fn open(path: &Path, purpose: For) -> Result<File> {
    OpenOptions::new()
        .read(!matches!(purpose, For::Writing))
        .write(matches!(purpose, For::Writing | For::Both | For::Direct))
        .custom_flags(flags_for(purpose))
        .open(path)
}

fn flags_for(purpose: For) -> libc::c_int {
    match purpose {
        For::Looking | For::Changing => libc::O_PATH,
        // A pipe would otherwise wait for its other end; `about` then refuses it.
        For::Reading | For::Writing | For::Both => libc::O_NONBLOCK,
        For::Direct | For::ReadingDirect => libc::O_NONBLOCK | libc::O_DIRECT,
    }
}

/// As [`open`], but a link that is at `path` is opened itself, to be looked at or changed. For
/// anything else it is as if nothing were there: the guest follows its links itself.
pub(super) fn open_itself(path: &Path, purpose: For) -> Result<File> {
    let opened = OpenOptions::new()
        .read(!matches!(purpose, For::Writing))
        .write(matches!(purpose, For::Writing | For::Both | For::Direct))
        .custom_flags(flags_for(purpose) | libc::O_NOFOLLOW)
        .open(path);
    opened.map_err(|why| match why.raw_os_error() {
        Some(libc::ELOOP) => ErrorKind::NotFound.into(),
        _ => why,
    })
}

/// The text of the open link `file`.
pub(super) fn link_text(file: &File, _at: &LinkAt<'_>) -> Result<String> {
    let mut text = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: an open link, an empty name, and room of the length given.
    let length = unsafe {
        libc::readlinkat(
            file.as_raw_fd(),
            c"".as_ptr(),
            text.as_mut_ptr().cast(),
            text.len(),
        )
    };
    text.truncate(usize::try_from(length).map_err(|_| Error::last_os_error())?);
    links::text(text)
}

/// The number of the volume that a file is on.
pub(super) fn volume(file: &File) -> Result<u64> {
    file.metadata().map(|about| about.dev())
}

/// Where the host says the file is, with every link on the way followed.
pub(super) fn real_path(file: &File) -> Result<PathBuf> {
    std::fs::read_link(itself(file))
}

/// A path that leads to the open file itself, whatever it is called now.
fn itself(file: &File) -> String {
    format!("/proc/self/fd/{}", file.as_raw_fd())
}

pub(super) fn is_below(inner: &Path, root: &Path) -> bool {
    inner.starts_with(root)
}

pub(super) fn about(file: &File) -> Result<About> {
    let about = file.metadata()?;
    let kind = if about.is_dir() {
        FOLDER
    } else if about.is_file() {
        FILE
    } else if about.is_symlink() {
        LINK
    } else {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "only files, folders and links are shown to the guest",
        ));
    };
    let born = about
        .created()
        .ok()
        .and_then(|born| born.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos() as i64);
    let nanoseconds = |seconds: i64, rest: i64| seconds.saturating_mul(1_000_000_000) + rest;
    Ok(About {
        id: about.ino(),
        born,
        read: nanoseconds(about.atime(), about.atime_nsec()),
        changed: nanoseconds(about.mtime(), about.mtime_nsec()),
        size: about.size(),
        kind,
        links: about.nlink() as u32,
        read_only: (about.mode() & 0o222 == 0).into(),
        folds: FOLDS,
        ..About::default()
    })
}

/// No Linux writes the modes that it has of a file beside it here.
pub(super) fn mode_of(_file: &File) -> Option<u32> {
    None
}

/// Whether a direct read or write of `length` bytes at `at` is one the host would refuse. The
/// host's own open refuses it here, so it is not asked twice.
pub(super) fn refuses_direct(_at: u64, _length: usize) -> bool {
    false
}

pub(super) fn read_at(file: &File, at: u64, into: &mut [u8]) -> Result<usize> {
    file.read_at(into, at)
}

pub(super) fn write_at(file: &File, _: &Holes, at: u64, bytes: &[u8]) -> Result<usize> {
    if at != super::END {
        return file.write_at(bytes, at);
    }
    let part = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: an open file, and one part that the call only reads.
    let written = unsafe { libc::pwritev2(file.as_raw_fd(), &part, 1, 0, libc::RWF_APPEND) };
    usize::try_from(written).map_err(|_| Error::last_os_error())
}

pub(super) fn sync(file: &File) -> Result<()> {
    file.sync_all()
}

/// [`sync`] of a disk that is a device.
pub(super) fn sync_device(file: &File) -> Result<()> {
    file.sync_all()
}

pub(super) fn reserve(file: &File, at: u64, length: u64) -> Result<()> {
    let [Ok(at), Ok(length)] = [at, length].map(libc::off_t::try_from) else {
        return Err(Error::from_raw_os_error(libc::EFBIG));
    };
    // SAFETY: an open file.
    let fallocate = |how| said(unsafe { libc::fallocate(file.as_raw_fd(), how, at, length) });
    // When the disk fills up halfway, the host keeps what it has got so far, and the file has
    // grown by it. So the room comes first and the file grows once all of it is there.
    if let Err(why) = fallocate(libc::FALLOC_FL_KEEP_SIZE) {
        // Setting the size a file has gives back the room past its end.
        file.set_len(file.metadata()?.len())?;
        return Err(why);
    }
    fallocate(0)
}

/// A file that grew has a hole there, and one stays on either side of what is written in it.
pub(super) fn keep_holes(_file: &File, _from: u64) -> Result<()> {
    Ok(())
}

/// A write past a file's end leaves a hole before it.
pub(super) fn skip(_: &File, _: &Holes, _from: u64, _at: u64, _length: u64) -> Result<()> {
    Ok(())
}

/// The disk has the room of what was cut off already.
pub(super) fn cut(_file: &File, _size: u64) {}

pub(super) fn emptied(_file: &File, _holes: &Holes, _before: &Metadata) {}

pub(super) fn fill(file: &File, _: &Holes, at: u64, length: u64) -> Result<()> {
    let [Ok(at), Ok(length)] = [at, length].map(libc::off_t::try_from) else {
        return Err(Error::from_raw_os_error(libc::EFBIG));
    };
    // SAFETY: an open file.
    said(unsafe { libc::fallocate(file.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, at, length) })
}

/// Each block's room comes back on its own.
pub(super) const CLEARED_AS_ONE: u64 = 0;

pub(super) fn clear(file: &File, _holes: &Holes, at: u64, length: u64) -> Result<()> {
    let [Ok(at), Ok(length)] = [at, length].map(libc::off_t::try_from) else {
        return Err(Error::from_raw_os_error(libc::EFBIG));
    };
    let how = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
    // SAFETY: an open file.
    said(unsafe { libc::fallocate(file.as_raw_fd(), how, at, length) })
}

fn said(answer: libc::c_int) -> Result<()> {
    if answer < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

fn child(parent: &File, name: &str, flags: libc::c_int) -> Result<File> {
    let name = CString::new(name)?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: an open folder and a name that ends in zero.
    let file = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o666) };
    said(file)?;
    // SAFETY: the host just opened it, and nothing else owns it.
    Ok(unsafe { File::from_raw_fd(file) })
}

pub(super) fn make(parent: &File, name: &str, folder: bool) -> Result<File> {
    if !folder {
        return child(parent, name, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY);
    }
    let path = CString::new(name)?;
    // SAFETY: an open folder and a name that ends in zero.
    said(unsafe { libc::mkdirat(parent.as_raw_fd(), path.as_ptr(), 0o777) })?;
    child(parent, name, libc::O_PATH | libc::O_DIRECTORY)
}

pub(super) fn remove(parent: &File, name: &str, folder: bool) -> Result<()> {
    let name = CString::new(name)?;
    let flags = if folder { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: an open folder and a name that ends in zero.
    said(unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) })
}

pub(super) fn rename(
    old: &File,
    old_name: &str,
    new: &File,
    new_name: &str,
    replace: bool,
) -> Result<()> {
    let (old_name, new_name) = (CString::new(old_name)?, CString::new(new_name)?);
    // SAFETY: two open folders and names that end in zero.
    said(unsafe {
        libc::renameat2(
            old.as_raw_fd(),
            old_name.as_ptr(),
            new.as_raw_fd(),
            new_name.as_ptr(),
            if replace { 0 } else { libc::RENAME_NOREPLACE },
        )
    })
}

/// The host tells every spelling from every other.
pub(super) fn is_spelled(_path: &Path) -> Result<bool> {
    Ok(true)
}

pub(super) fn set_times(file: &File, read: Option<i64>, changed: Option<i64>) -> Result<()> {
    let time = |time: Option<i64>| libc::timespec {
        tv_sec: time.map_or(0, |time| time.div_euclid(1_000_000_000)),
        tv_nsec: time.map_or(libc::UTIME_OMIT, |time| time.rem_euclid(1_000_000_000)),
    };
    let times = [time(read), time(changed)];
    let path = CString::new(itself(file))?;
    // SAFETY: a path that ends in zero, and the two times the call reads.
    said(unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) })
}

/// The host notes every write.
pub(super) fn time_again(_file: &File) -> Result<()> {
    Ok(())
}

pub(super) fn set_read_only(file: &File, on: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.metadata()?.mode() & 0o7777;
    let mode = if on { mode & !0o222 } else { mode | 0o200 };
    std::fs::set_permissions(itself(file), std::fs::Permissions::from_mode(mode))
}

/// Where a desktop's service for disks makes a folder for each user, with their drives in it.
const MEDIA: [&str; 2] = ["/run/media", "/media"];

/// The drives of the host, each by its volume's name.
pub(super) fn drives() -> Vec<(String, PathBuf)> {
    // Where udisks mounts what a desktop's user plugs in: a folder of the user's own.
    // SAFETY: it takes nothing and cannot fail.
    let user = crate::file_share::host::User::from_uid(unsafe { libc::getuid() });
    let Ok(user) = user else {
        return Vec::new();
    };
    MEDIA
        .iter()
        .filter_map(|media| std::fs::read_dir(Path::new(media).join(&user.name)).ok())
        .flatten()
        .flatten()
        .filter_map(|drive| Some((drive.file_name().into_string().ok()?, drive.path())))
        .collect()
}

/// Where the drive called `name` is, if the host has one.
pub(super) fn drive(name: &str) -> Option<PathBuf> {
    drives()
        .into_iter()
        .find_map(|(known, path)| (known == name).then_some(path))
}

pub(super) fn space(path: &Path) -> Result<(u64, u64)> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut space: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a path that ends in zero, and a structure the call fills.
    if unsafe { libc::statvfs(path.as_ptr(), &mut space) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok((
        space.f_blocks * space.f_frsize,
        space.f_bavail * space.f_frsize,
    ))
}

/// The host's error numbers are the guest's.
pub(super) fn number_of(why: &Error) -> Option<Errno> {
    why.raw_os_error().map(|number| number as Errno)
}
