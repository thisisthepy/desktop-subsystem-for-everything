//! The host's file calls behind [`super::Folders`], on Windows.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Error, Result};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileDispositionInformation, FileDispositionInformationEx, FileRenameInformation,
    FileRenameInformationEx, NtCreateFile, NtSetInformationFile, FILE_CREATE, FILE_DIRECTORY_FILE,
    FILE_INFORMATION_CLASS, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT,
    FILE_OPEN_REPARSE_POINT, FILE_RENAME_IGNORE_READONLY_ATTRIBUTE, FILE_RENAME_POSIX_SEMANTICS,
    FILE_RENAME_REPLACE_IF_EXISTS, FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_DISPOSITION,
    NTCREATEFILE_CREATE_OPTIONS,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_FUNCTION,
    ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NOT_SAME_DEVICE, ERROR_NOT_SUPPORTED,
    ERROR_NO_MORE_FILES, ERROR_PRIVILEGE_NOT_HELD, ERROR_SHARING_VIOLATION, ERROR_TOO_MANY_LINKS,
    ERROR_USER_MAPPED_FILE, FILETIME, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    OBJ_CASE_INSENSITIVE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileAllocationInfo, FileBasicInfo, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
    FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, FileStandardInfo, FindClose,
    FindFirstFileW, GetDiskFreeSpaceExW, GetFileInformationByHandle, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, GetLogicalDrives, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ALLOCATION_INFO, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED,
    FILE_ID_BOTH_DIR_INFO, FILE_ID_EXTD_DIR_INFO, FILE_NAME_OPENED, FILE_READ_ATTRIBUTES,
    FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, SYNCHRONIZE, VOLUME_NAME_NT, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};

use super::{About, Errno, FILE, FOLDER, LINK};
use crate::errno;
pub(super) use crate::safe_paths::is_below;

#[path = "folder_holes.mingw.rs"]
mod holes;
pub(super) use holes::{
    clear, emptied, fill, hole, keep_holes, skip, write_at, Holes, CLEARED_AS_ONE,
};

#[path = "folder_links.mingw.rs"]
mod links;
pub(super) use links::{
    link, link_text, make_link, mode_of, name_for, name_of, remove_link, LinkAt,
};

#[path = "folder_parts.mingw.rs"]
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

const SHARED: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// Whether names are found by other spellings ([`About::folds`]).
pub(super) const FOLDS: u32 = 1;

/// Whether the time of the last write is noted when the file it was made through is closed.
pub(super) const NOTES_LATE: bool = true;

/// Whether a process in a container changes a file it was given as whoever gave it can.
pub(super) const GIVEN_WHOLE: bool = true;

pub(super) fn open(path: &Path, purpose: For) -> Result<File> {
    open_with(path, purpose, 0)
}

/// As [`open`], but a link that is at `path` is opened itself, by its names alone. What else has a
/// reparse point there, such as a file that is only online so far, is opened as every program does.
pub(super) fn open_itself(path: &Path, purpose: For) -> Result<File> {
    let file = open_as_it_is(path, purpose)?;
    if links::leads_on(&file)? {
        return open_with(&links::verbatim(path), purpose, 0);
    }
    Ok(file)
}

/// Opens what has the name, whatever it leads to.
fn open_as_it_is(path: &Path, purpose: For) -> Result<File> {
    open_with(
        &links::verbatim(path),
        purpose,
        FILE_FLAG_OPEN_REPARSE_POINT,
    )
}

fn open_with(path: &Path, purpose: For, more: u32) -> Result<File> {
    OpenOptions::new()
        .access_mode(match purpose {
            For::Looking => FILE_READ_ATTRIBUTES,
            For::Reading | For::ReadingDirect => GENERIC_READ,
            For::Writing => GENERIC_WRITE | FILE_READ_ATTRIBUTES,
            For::Both | For::Direct => GENERIC_READ | GENERIC_WRITE,
            For::Changing => FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES,
        })
        // Without it the host opens no folder.
        .custom_flags(
            match purpose {
                For::Direct => FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_NO_BUFFERING,
                // Only such a file is read into several places at once.
                For::ReadingDirect => {
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED
                }
                _ => FILE_FLAG_BACKUP_SEMANTICS,
            } | more,
        )
        .open(path)
}

/// The number of the volume that a file is on.
pub(super) fn volume(file: &File) -> Result<u64> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: an open file, and room for what is said of it.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::last_os_error());
    }
    Ok(info.dwVolumeSerialNumber.into())
}

/// Where the host says the file is, with every link on the way followed. The form is only for
/// comparing: the volume goes by its device, and names as they were opened, since a program in
/// a container may not ask for either the drive's letter or the names of folders above its own.
pub(super) fn real_path(file: &File) -> Result<PathBuf> {
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: an open handle, and a buffer of the length given.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_OPENED | VOLUME_NAME_NT,
            )
        } as usize;
        if length == 0 {
            return Err(Error::last_os_error());
        }
        if length < buffer.len() {
            return Ok(OsString::from_wide(&buffer[..length]).into());
        }
        buffer.resize(length + 1, 0);
    }
}

pub(super) fn about(file: &File) -> Result<About> {
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle and a structure the call fills.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::last_os_error());
    }
    let is = |attribute: u32| info.dwFileAttributes & attribute != 0;
    let link = is(FILE_ATTRIBUTE_REPARSE_POINT) && links::is_link(file)?;
    let folder = is(FILE_ATTRIBUTE_DIRECTORY);
    Ok(About {
        id: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        // The id counts how often its place was used. When the file was made is no help: a file
        // that takes the name of one just gone is given that one's time too.
        born: 0,
        read: nanoseconds(info.ftLastAccessTime),
        changed: nanoseconds(info.ftLastWriteTime),
        size: u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow),
        kind: match (link, folder) {
            (true, _) => LINK,
            (false, true) => FOLDER,
            (false, false) => FILE,
        },
        links: info.nNumberOfLinks,
        // On a folder the attribute says something else: that the shell shows it its own way.
        read_only: (!link && !folder && is(FILE_ATTRIBUTE_READONLY)).into(),
        folds: FOLDS,
        ..About::default()
    })
}

const FROM_1601_TO_1970: i64 = 116_444_736_000_000_000;

/// The host counts 100 ns steps from 1601.
fn nanoseconds(time: FILETIME) -> i64 {
    let steps = i64::from(time.dwHighDateTime) << 32 | i64::from(time.dwLowDateTime);
    (steps - FROM_1601_TO_1970).saturating_mul(100)
}

/// Whether a direct read or write of `length` bytes at `at` is one the host would refuse. The
/// host's own open refuses it here, so it is not asked twice.
pub(super) fn refuses_direct(_at: u64, _length: usize) -> bool {
    false
}

pub(super) fn read_at(file: &File, at: u64, into: &mut [u8]) -> Result<usize> {
    file.seek_read(into, at)
}

pub(super) fn sync(file: &File) -> Result<()> {
    match file.sync_all() {
        Err(why) if is(&why, ERROR_ACCESS_DENIED) => {}
        done => return done,
    }
    // The host flushes only what is open to be written, and a folder by the right to add to it.
    // No name at all is the open file itself.
    opened(file, "", FILE_OPEN, 0, FILE_WRITE_DATA)?.sync_all()
}

/// [`sync`] of a disk that is a device.
pub(super) fn sync_device(file: &File) -> Result<()> {
    file.sync_all()
}

pub(super) fn reserve(file: &File, at: u64, length: u64) -> Result<()> {
    let end = at
        .checked_add(length)
        .and_then(|end| i64::try_from(end).ok());
    let end = end.ok_or_else(|| Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32))?;
    let mut now = FILE_STANDARD_INFO::default();
    // SAFETY: an open handle and a structure of the size given, which the call fills.
    let known = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut now).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if known == 0 {
        return Err(Error::last_os_error());
    }
    // Less room than the file has would cut it.
    if end > now.AllocationSize {
        allocate(file, end)?;
    }
    if end > now.EndOfFile {
        file.set_len(end as u64)?;
    }
    Ok(())
}

/// Gives the file room for `size` bytes and no more, which also cuts one that is longer.
fn allocate(file: &File, size: i64) -> Result<()> {
    let room = FILE_ALLOCATION_INFO {
        AllocationSize: size,
    };
    // SAFETY: an open handle and a structure of the size given.
    let done = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileAllocationInfo,
            (&raw const room).cast(),
            size_of::<FILE_ALLOCATION_INFO>() as u32,
        )
    };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// NTFS lets a file that is cut keep all the room it had for as long as anyone has it open, so
/// that room is taken from it here. The file is as long as asked either way: when the host refuses
/// this, the room comes back as the file is closed.
pub(super) fn cut(file: &File, size: u64) {
    if let Ok(size) = i64::try_from(size) {
        let _ = allocate(file, size);
    }
}

fn control<T>(file: &File, code: u32, what: Option<&T>) -> Result<()> {
    let size = what.map_or(0, size_of_val);
    let mut told = 0;
    // SAFETY: an open handle that waits for what it is asked, and a structure of the size given
    // or none, which the call only reads.
    let done = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            what.map_or(std::ptr::null(), |what| std::ptr::from_ref(what).cast()),
            size as u32,
            std::ptr::null_mut(),
            0,
            &mut told,
            std::ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Opens the one name `name` in the open folder `parent`, or makes it.
fn child(parent: &File, name: &str, folder: bool, make: bool, access: u32) -> Result<File> {
    let disposition = if make { FILE_CREATE } else { FILE_OPEN };
    let kind = if folder {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    opened(parent, name, disposition, kind, access)
}

/// Opens what `name` is from the open file `from`. A link there is opened itself.
fn opened(
    from: &File,
    name: &str,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
    options: NTCREATEFILE_CREATE_OPTIONS,
    access: u32,
) -> Result<File> {
    let mut name: Vec<u16> = name.encode_utf16().collect();
    let length = (name.len() * 2) as u16;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: from.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut handle = std::ptr::null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: an open handle and structures that live until the call returns.
    let answer = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            SHARED,
            disposition,
            options
                | FILE_OPEN_REPARSE_POINT
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    said(answer)?;
    // SAFETY: the host just opened it, and nothing else owns it.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// What a call of the host's native interface answered.
fn said(status: i32) -> Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: it takes any number.
    let code = unsafe { RtlNtStatusToDosError(status) };
    Err(Error::from_raw_os_error(code as i32))
}

fn is(why: &Error, code: u32) -> bool {
    why.raw_os_error() == Some(code as i32)
}

/// Whether the file system does not know this way of asking, as ones older than NTFS do not.
fn not_known(why: &Error) -> bool {
    [
        ERROR_INVALID_FUNCTION,
        ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
    ]
    .iter()
    .any(|code| is(why, *code))
}

pub(super) fn make(parent: &File, name: &str, folder: bool) -> Result<File> {
    child(parent, name, folder, true, FILE_READ_ATTRIBUTES)
}

pub(super) fn remove(parent: &File, name: &str, folder: bool) -> Result<()> {
    remove_open(&child(parent, name, folder, false, DELETE)?)
}

fn remove_open(file: &File) -> Result<()> {
    // The name is gone at once, also while someone has the file open.
    let now = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: a structure of the size given, as this way of asking takes it.
    match unsafe {
        tell(
            file,
            FileDispositionInformationEx,
            (&raw const now).cast(),
            4,
        )
    } {
        Err(why) if not_known(&why) => {
            // SAFETY: as above; this one is a single byte that says yes.
            unsafe { tell(file, FileDispositionInformation, (&raw const YES).cast(), 1) }
        }
        done => done,
    }
}

static YES: u8 = 1;

/// # Safety
///
/// `at` is `length` bytes of what `class` takes, at the alignment it needs.
unsafe fn tell(
    file: &File,
    class: FILE_INFORMATION_CLASS,
    at: *const std::ffi::c_void,
    length: usize,
) -> Result<()> {
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: an open handle, and the caller's contract.
    said(unsafe {
        NtSetInformationFile(file.as_raw_handle(), &mut status, at, length as u32, class)
    })
}

pub(super) fn rename(
    old: &File,
    old_name: &str,
    new: &File,
    new_name: &str,
    replace: bool,
) -> Result<()> {
    let access = DELETE | FILE_READ_ATTRIBUTES;
    let (file, folder) = match child(old, old_name, true, false, access) {
        Ok(file) => (file, true),
        Err(why) if why.kind() == std::io::ErrorKind::NotADirectory => {
            (child(old, old_name, false, false, access)?, false)
        }
        Err(why) => return Err(why),
    };
    match give_name(&file, new, new_name, replace) {
        Err(why)
            if folder
                && replace
                && (is(&why, ERROR_ACCESS_DENIED) || is(&why, ERROR_ALREADY_EXISTS)) =>
        {
            // The host puts nothing in the place of a folder, not even of an empty one, so
            // that one goes first. It does not when it is the folder itself, spelled otherwise.
            let Ok(there) = child(new, new_name, true, false, access) else {
                return Err(why);
            };
            if about(&there)?.id == about(&file)?.id {
                return Err(why);
            }
            remove_open(&there)?;
            drop(there);
            give_name(&file, new, new_name, false)
        }
        // Nor in that of a link that is a folder for it. The guest knows that it is a link.
        Err(why)
            if replace && (is(&why, ERROR_ACCESS_DENIED) || is(&why, ERROR_ALREADY_EXISTS)) =>
        {
            if !links::clear_way(new, new_name).unwrap_or(false) {
                return Err(why);
            }
            give_name(&file, new, new_name, false)
        }
        done => done,
    }
}

/// What gives a file the name `name` in the open folder `parent`, and how long it is.
fn named(parent: &File, name: &str, flags: u32) -> (Vec<u64>, usize) {
    let name: Vec<u16> = name.encode_utf16().collect();
    let name_at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let length = (name_at + name.len() * 2).max(size_of::<FILE_RENAME_INFO>());
    let mut words = vec![0u64; length.div_ceil(8)];
    let info = words.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the words are as many as the structure with the name at its end, and begin at a
    // multiple of 8 as it must.
    unsafe {
        (*info).Anonymous.Flags = flags;
        (*info).RootDirectory = parent.as_raw_handle();
        (*info).FileNameLength = (name.len() * 2) as u32;
        let to = info.cast::<u8>().add(name_at).cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), to, name.len());
    }
    (words, length)
}

fn give_name(file: &File, parent: &File, name: &str, replace: bool) -> Result<()> {
    let mut flags = FILE_RENAME_POSIX_SEMANTICS | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE;
    if replace {
        flags |= FILE_RENAME_REPLACE_IF_EXISTS;
    }
    let (mut words, length) = named(parent, name, flags);
    let info = words.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the structure above.
    match unsafe { tell(file, FileRenameInformationEx, info.cast(), length) } {
        Err(why) if not_known(&why) => {
            // SAFETY: as above; the older form has a single byte where the flags were.
            unsafe {
                (*info).Anonymous.Flags = u32::from(replace);
                tell(file, FileRenameInformation, info.cast(), length)
            }
        }
        done => done,
    }
}

pub(super) fn is_spelled(path: &Path) -> Result<bool> {
    let Some(name) = path.file_name() else {
        return Ok(true);
    };
    let whole = links::verbatim(path);
    let wide: Vec<u16> = whole.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut found = WIN32_FIND_DATAW::default();
    // SAFETY: a path that ends in zero, and a structure the call fills.
    let search = unsafe { FindFirstFileW(wide.as_ptr(), &mut found) };
    if search == INVALID_HANDLE_VALUE {
        return Err(Error::last_os_error());
    }
    // SAFETY: the search begun above, which ends here.
    unsafe { FindClose(search) };
    let kept = found
        .cFileName
        .iter()
        .copied()
        .take_while(|unit| *unit != 0);
    Ok(name.encode_wide().eq(kept))
}

/// What a time of [`FILE_BASIC_INFO`] says when it is to stay, and when the host is to note
/// the file's writes in it again, which it stops when a time was set through the same handle.
const STAYS: i64 = 0;
const NOTED: i64 = -2;

fn set_basic(file: &File, read: i64, changed: i64, attributes: u32) -> Result<()> {
    let info = FILE_BASIC_INFO {
        CreationTime: STAYS,
        LastAccessTime: read,
        LastWriteTime: changed,
        ChangeTime: STAYS,
        FileAttributes: attributes,
    };
    // SAFETY: an open handle and a structure of the size given.
    let done = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

pub(super) fn set_times(file: &File, read: Option<i64>, changed: Option<i64>) -> Result<()> {
    // The host's earliest time is 1601, and its first steps mean something else above.
    let steps = |time: Option<i64>| {
        time.map_or(STAYS, |time| {
            (time.div_euclid(100) + FROM_1601_TO_1970).max(1)
        })
    };
    set_basic(file, steps(read), steps(changed), 0)
}

pub(super) fn time_again(file: &File) -> Result<()> {
    set_basic(file, NOTED, NOTED, 0)
}

pub(super) fn set_read_only(file: &File, on: bool) -> Result<()> {
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle and a structure the call fills.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::last_os_error());
    }
    let others = info.dwFileAttributes & !FILE_ATTRIBUTE_READONLY;
    let attributes = match (on, others) {
        (true, others) => others | FILE_ATTRIBUTE_READONLY,
        // None at all would say that they stay as they are.
        (false, 0) => FILE_ATTRIBUTE_NORMAL,
        (false, others) => others,
    };
    set_basic(file, STAYS, STAYS, attributes)
}

/// A name in a folder, with its id and kind when the host said them with the name.
pub(super) struct Found {
    pub(super) name: OsString,
    pub(super) is: Option<(u64, u32)>,
}

/// The names in `folder`. The host is not asked for the short names of old programs with them: NTFS looks
/// each of them up on its own, which takes minutes in a folder of tens of thousands of files. A file system
/// that does not list without them is asked for that, and so is one whose ids are longer than the 64 bits that
/// a file says of itself (ReFS), as such an id is not a part of the longer one.
pub(super) fn names(folder: &File) -> Result<Vec<Found>> {
    let long = (FileIdExtdDirectoryRestartInfo, FileIdExtdDirectoryInfo);
    let listed = names_as(folder, long, |info: &FILE_ID_EXTD_DIR_INFO| {
        let id = u128::from_le_bytes(info.FileId.Identifier);
        Some(Entry {
            next: info.NextEntryOffset,
            attributes: info.FileAttributes,
            id: u64::try_from(id).ok()?,
            length: info.FileNameLength,
            name_at: std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileName),
        })
    });
    match listed {
        Err(why) if not_known(&why) => {}
        listed => return listed,
    }
    let both = (FileIdBothDirectoryRestartInfo, FileIdBothDirectoryInfo);
    names_as(folder, both, |info: &FILE_ID_BOTH_DIR_INFO| {
        Some(Entry {
            next: info.NextEntryOffset,
            attributes: info.FileAttributes,
            id: info.FileId as u64,
            length: info.FileNameLength,
            name_at: std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName),
        })
    })
}

/// What is read of one name in a list of the host: how far the next one is, and where this one's letters are.
struct Entry {
    next: u32,
    attributes: u32,
    id: u64,
    length: u32,
    name_at: usize,
}

/// The names in `folder` in the list that the host gives for the first class and then the second, whose
/// entries are of `T`. When `read` has nothing of an entry, the list is not known.
fn names_as<T>(
    folder: &File,
    (first, then): (i32, i32),
    read: impl Fn(&T) -> Option<Entry>,
) -> Result<Vec<Found>> {
    let mut found = Vec::new();
    // Of 8 byte words, since the structures the host writes begin at multiples of 8.
    let mut buffer = vec![0u64; 8 << 10];
    let mut class = first;
    loop {
        // SAFETY: an open handle, and a buffer of the length given.
        let more = unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
            )
        };
        if more == 0 {
            let why = Error::last_os_error();
            return match why.raw_os_error() {
                Some(code) if code == ERROR_NO_MORE_FILES as i32 => Ok(found),
                _ => Err(why),
            };
        }
        class = then;
        let mut at = buffer.as_ptr().cast::<u8>();
        loop {
            // SAFETY: the host wrote such a structure here.
            let Some(entry) = read(unsafe { &*at.cast::<T>() }) else {
                return Err(Error::from_raw_os_error(ERROR_NOT_SUPPORTED as i32));
            };
            // SAFETY: the name follows the structure, whose length and place the host said in it.
            let name = unsafe {
                let name = at.add(entry.name_at).cast::<u16>();
                std::slice::from_raw_parts(name, entry.length as usize / 2)
            };
            let kind = if entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                FOLDER
            } else {
                FILE
            };
            found.push(Found {
                name: OsString::from_wide(name),
                is: (entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0)
                    .then_some((entry.id, kind)),
            });
            if entry.next == 0 {
                break;
            }
            // SAFETY: as above.
            at = unsafe { at.add(entry.next as usize) };
        }
    }
}

/// The drives of the host, each by its letter.
pub(super) fn drives() -> Vec<(String, PathBuf)> {
    // SAFETY: it takes nothing and returns a bit for each letter.
    let letters = unsafe { GetLogicalDrives() };
    ('a'..='z')
        .enumerate()
        .filter(|(bit, _)| letters >> bit & 1 != 0)
        .filter_map(|(_, letter)| Some((letter.to_string(), drive(&letter.to_string())?)))
        .collect()
}

/// Where the drive called `name` is, if the host has one.
pub(super) fn drive(name: &str) -> Option<PathBuf> {
    match name.as_bytes() {
        [letter @ b'a'..=b'z'] => {
            Some(format!("{}:\\", letter.to_ascii_uppercase() as char).into())
        }
        _ => None,
    }
}

pub(super) fn space(path: &Path) -> Result<(u64, u64)> {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total) = (0, 0);
    // SAFETY: a path that ends in zero, and two numbers the call fills.
    let done =
        unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok((total, free))
}

pub(super) fn number_of(why: &Error) -> Option<Errno> {
    match why.raw_os_error()? as u32 {
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_USER_MAPPED_FILE => {
            Some(errno::EBUSY)
        }
        ERROR_NOT_SAME_DEVICE => Some(errno::EXDEV),
        ERROR_TOO_MANY_LINKS => Some(errno::EMLINK),
        ERROR_PRIVILEGE_NOT_HELD => Some(errno::EPERM),
        _ => None,
    }
}
