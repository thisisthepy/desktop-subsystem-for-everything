//! Links and names of a guest of Linux on a Windows volume, as WSL has them there, so that each reads
//! what the other made.
//!
//! WSL makes a link in one of two forms. Where Windows can follow it too it is a symbolic link of
//! Windows: its text is relative, what it leads to is there, and nothing on the way is a link itself.
//! Windows lets a user make one with a right that administrators have, or in developer mode. In every
//! other case it is a reparse point of WSL's own (`IO_REPARSE_TAG_LX_SYMLINK`), which holds the text as
//! it is and which anybody may make. No program of Windows follows that one.
//!
//! What is read as a link is both of these, and a junction. The text of a link of Windows names places
//! of Windows, and becomes that of the same place for the guest.
//!
//! With its option `metadata` WSL writes the mode of a file beside it, in extended attributes of NTFS, and a
//! guest that has said nothing else of the file has that mode ([`mode_of`]). Whose the file is it writes
//! there as well. That is not read: any program of the user's can write it.
//!
//! A letter that no name of Windows has is another one of a range that is for private use
//! ([`name_for`]). Names that programs of Windows cannot open are made as they are.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows_sys::Wdk::Storage::FileSystem::{
    FileEaInformation, FileLinkInformation, FileStatLxInformation, NtQueryInformationFile,
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_EA_INFORMATION, FILE_INFORMATION_CLASS,
    FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_STAT_LX_INFORMATION, IO_REPARSE_TAG_LX_SYMLINK,
    LX_FILE_METADATA_HAS_MODE,
};
use windows_sys::Win32::Foundation::{ERROR_NOT_A_REPARSE_POINT, ERROR_PRIVILEGE_NOT_HELD};
use windows_sys::Win32::Storage::FileSystem::{
    FileAttributeTagInfo, GetFileInformationByHandleEx, DELETE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
    FILE_READ_EA, FILE_WRITE_ATTRIBUTES, MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
};
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT};
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};

use super::super::Place;
use super::{named, not_known, opened, remove_open, tell, For};
use crate::safe_paths::{is_below, same_path};

const LX_SYMLINK: u32 = IO_REPARSE_TAG_LX_SYMLINK as u32;

/// The longest text that Linux has for a link.
const LONGEST: usize = 4095;

/// Before what a reparse point holds: its tag, how long that is, and two bytes of nothing.
const HEAD: usize = 8;

/// In what a symbolic link of Windows holds: its text begins at the folder that it is in.
const RELATIVE: u32 = 1;

/// Where the letters of the private range begin that stand for those from 0 on.
const PRIVATE: u32 = 0xf000;

/// Where a link is, for a text of Windows to be read as the guest's.
pub(in super::super) struct LinkAt<'a> {
    pub(in super::super) path: &'a Path,
    /// The folder that the guest has, or `None` where it has every drive.
    pub(in super::super) place: Option<&'a PathBuf>,
    /// Where the guest has the host's drives.
    pub(in super::super) drives: &'a str,
}

/// Whether no name of Windows has the letter `c`, which a name of Linux may have.
fn is_refused(c: char) -> bool {
    matches!(
        c,
        '\u{1}'..='\u{1f}' | '"' | '*' | ':' | '<' | '>' | '?' | '\\' | '|'
    )
}

/// The name on the volume of the file that the guest calls `name`.
pub(in super::super) fn name_for(name: &str) -> Cow<'_, str> {
    if !name.contains(is_refused) {
        return name.into();
    }
    let other = |c: char| match is_refused(c) {
        true => char::from_u32(PRIVATE + u32::from(c)).unwrap_or(c),
        false => c,
    };
    name.chars().map(other).collect()
}

/// What the guest calls the file that has `name` on the volume.
pub(in super::super) fn name_of(name: String) -> String {
    let meant = |c: char| {
        let meant = u32::from(c).checked_sub(PRIVATE).and_then(char::from_u32);
        meant.filter(|c| is_refused(*c))
    };
    if !name.contains(|c| meant(c).is_some()) {
        return name;
    }
    name.chars().map(|c| meant(c).unwrap_or(c)).collect()
}

/// `path` as Windows takes it without reading anything into its names, such as a device or a dot at
/// the end, and whatever its length.
pub(super) fn verbatim(path: &Path) -> Cow<'_, Path> {
    let Some(text) = path.to_str() else {
        return path.into();
    };
    if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        path.into()
    } else if let Some(share) = text.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{share}")).into()
    } else {
        PathBuf::from(format!(r"\\?\{text}")).into()
    }
}

/// The attributes of an open file, and the tag of the reparse point that it is, if it is one.
fn attributes(file: &File) -> Result<(u32, Option<u32>)> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: an open file, and a structure of the size given, which the call fills.
    let known = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if known == 0 {
        return Err(Error::last_os_error());
    }
    let is_point = info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    Ok((info.FileAttributes, is_point.then_some(info.ReparseTag)))
}

/// The mode that WSL wrote beside the open file, if it did.
pub(in super::super) fn mode_of(file: &File) -> Option<u32> {
    // Few files have any such attribute, and the host says that at once.
    let mut any = FILE_EA_INFORMATION::default();
    ask(file, FileEaInformation, &mut any).ok()?;
    if any.EaSize == 0 {
        return None;
    }
    // They are read by a right of their own. No name at all is the open file itself.
    let file = opened(file, "", FILE_OPEN, 0, FILE_READ_ATTRIBUTES | FILE_READ_EA).ok()?;
    let mut said = FILE_STAT_LX_INFORMATION::default();
    ask(&file, FileStatLxInformation, &mut said).ok()?;
    (said.LxFlags & LX_FILE_METADATA_HAS_MODE != 0).then_some(said.LxMode)
}

/// Has the host's native interface say `class` of an open file, which is a `T`.
fn ask<T>(file: &File, class: FILE_INFORMATION_CLASS, into: &mut T) -> Result<()> {
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: an open file, and a structure of the size given, which the call fills.
    super::said(unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &mut status,
            std::ptr::from_mut(into).cast(),
            size_of::<T>() as u32,
            class,
        )
    })
}

/// Whether the open file is what the guest is shown as a link.
pub(super) fn is_link(file: &File) -> Result<bool> {
    match attributes(file) {
        Ok((_, Some(LX_SYMLINK | IO_REPARSE_TAG_SYMLINK))) => Ok(true),
        // A volume that has a folder in place of a letter is no link.
        Ok((_, Some(IO_REPARSE_TAG_MOUNT_POINT))) => {
            Ok(matches!(&held(file)?, Held::Windows { text, .. } if !is_volume(text)))
        }
        Ok(_) => Ok(false),
        // A file system that has no such points does not know the question.
        Err(why) if not_known(&why) => Ok(false),
        Err(why) => Err(why),
    }
}

/// Whether the open file is a reparse point that is no link: what somebody has there who opens the
/// name is told by whoever made the point, such as a file that is only online so far.
pub(super) fn leads_on(file: &File) -> Result<bool> {
    match attributes(file) {
        Ok((_, Some(_))) => is_link(file).map(|link| !link),
        Ok(_) => Ok(false),
        Err(why) if not_known(&why) => Ok(false),
        Err(why) => Err(why),
    }
}

/// What a link holds.
#[derive(Debug, PartialEq, Eq)]
enum Held {
    /// The text as the guest reads it.
    Linux(String),
    /// A place of Windows.
    Windows { text: String, relative: bool },
    /// The text is what the file has in it, as the first versions of WSL made them.
    InTheFile,
}

/// Reads what the reparse point `bytes` holds. `None` for one that is no link, or not a whole one.
fn parse(bytes: &[u8]) -> Option<Held> {
    let half = |at: usize| {
        let bytes = bytes.get(at..at + 2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    };
    let word = |at: usize| Some(u32::from(half(at)?) | u32::from(half(at + 2)?) << 16);
    let tag = word(0)?;
    let end = HEAD + usize::from(half(4)?);
    let names_at = match tag {
        LX_SYMLINK => {
            return match word(HEAD)? {
                1 => Some(Held::InTheFile),
                2 => {
                    let text = bytes.get(HEAD + 4..end)?;
                    Some(Held::Linux(String::from_utf8(text.to_vec()).ok()?))
                }
                _ => None,
            };
        }
        IO_REPARSE_TAG_SYMLINK => HEAD + 12,
        IO_REPARSE_TAG_MOUNT_POINT => HEAD + 8,
        _ => return None,
    };
    let (from, length) = (usize::from(half(HEAD)?), usize::from(half(HEAD + 2)?));
    let name = bytes.get(names_at + from..names_at + from + length)?;
    let name: Vec<u16> = (name.chunks_exact(2))
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
        .collect();
    let relative = tag == IO_REPARSE_TAG_SYMLINK && word(HEAD + 8)? & RELATIVE != 0;
    Some(Held::Windows {
        text: String::from_utf16(&name).ok()?,
        relative,
    })
}

fn held(file: &File) -> Result<Held> {
    let mut room = vec![0u64; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize / 8];
    let mut length = 0;
    // SAFETY: an open file that waits for what it is asked, and room of the length given.
    let done = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            room.as_mut_ptr().cast(),
            size_of_val(&room[..]) as u32,
            &mut length,
            std::ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: the room's own bytes, of which the call filled that many.
    let bytes = unsafe { std::slice::from_raw_parts(room.as_ptr().cast(), length as usize) };
    parse(bytes).ok_or_else(|| ErrorKind::InvalidData.into())
}

fn is_volume(text: &str) -> bool {
    text.trim_start_matches(r"\??\").starts_with("Volume{")
}

/// The text of the open link `file`, which is at `at`, as the guest reads it.
pub(in super::super) fn link_text(file: &File, at: &LinkAt<'_>) -> Result<String> {
    match held(file)? {
        Held::Linux(text) => Ok(text),
        Held::Windows { text, relative } => Ok(guests_text(&text, relative, at)),
        Held::InTheFile => {
            // No name at all is the open file itself.
            let file = opened(
                file,
                "",
                FILE_OPEN,
                0,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES,
            )?;
            let mut text = vec![0; LONGEST];
            let length = file.seek_read(&mut text, 0)?;
            text.truncate(length);
            String::from_utf8(text).map_err(|_| ErrorKind::InvalidData.into())
        }
    }
}

/// The letter of the drive that `path` begins at, and the rest after it.
fn of_drive(path: &str) -> Option<(char, &str)> {
    let mut letters = path.chars();
    let letter = letters.next().filter(char::is_ascii_alphabetic)?;
    (letters.next()? == ':').then(|| (letter.to_ascii_lowercase(), letters.as_str()))
}

/// The names of `path` as the guest has them, each after a `/`.
fn guests_names(path: &str) -> String {
    let names = path.split(['\\', '/']).filter(|name| !name.is_empty());
    names
        .map(|name| format!("/{}", name_of(name.to_owned())))
        .collect()
}

/// What the guest reads for the text of a link of Windows.
fn guests_text(text: &str, relative: bool, at: &LinkAt<'_>) -> String {
    let own = at.path.to_str().unwrap_or_default();
    let own = own.strip_prefix(r"\\?\").unwrap_or(own);
    let whole = if !relative {
        let text = [r"\??\", r"\\?\"]
            .iter()
            .find_map(|start| text.strip_prefix(start))
            .unwrap_or(text);
        match text.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => text.to_owned(),
        }
    } else if text.starts_with('\\') {
        // From the beginning of the drive that the link is on.
        match of_drive(own) {
            Some((drive, _)) => format!("{drive}:{text}"),
            None => text.to_owned(),
        }
    } else {
        let names: Vec<String> = text
            .split('\\')
            .map(|name| name_of(name.to_owned()))
            .collect();
        return names.join("/");
    };
    // The guest may have the folder and not the drives.
    let place = at.place.and_then(|place| place.to_str());
    if let Some(place) = place.filter(|place| is_below(Path::new(&whole), Path::new(place))) {
        let place = place.trim_end_matches('\\');
        let up = own.get(place.len()..).map_or(0, |below| {
            let names = below.split('\\').filter(|name| !name.is_empty());
            names.count().saturating_sub(1)
        });
        let up = vec![".."; up].join("/");
        let down = guests_names(whole.get(place.len()..).unwrap_or_default());
        return match (up.as_str(), down.as_str()) {
            ("", "") => ".".to_owned(),
            ("", down) => down[1..].to_owned(),
            (up, down) => format!("{up}{down}"),
        };
    }
    match of_drive(&whole) {
        Some((drive, rest)) => {
            format!(
                "{}/{drive}{}",
                at.drives.trim_end_matches('/'),
                guests_names(rest)
            )
        }
        // Another computer's: the guest has no place for it, and the link leads nowhere.
        None => format!("/{}", guests_names(&whole)),
    }
}

/// The text of a link of Windows to what `text` leads to from the folder at `folder`, and whether that
/// is a folder. `None` where Windows would not come to the same: then the link is WSL's.
fn windows_text(text: &str, place: &Place, folder: &Path) -> Option<(String, bool)> {
    let below = folder.strip_prefix(&place.path).ok()?;
    let mut way: Vec<OsString> = below.iter().map(OsString::from).collect();
    let (mut names, mut down) = (Vec::new(), false);
    for name in text.split('/') {
        match name {
            // A link that begins at `/`, or that would be read with one `/` less than it has.
            "" => return None,
            "." => {}
            // Windows takes the name before it away, and Linux goes up from where that leads.
            ".." if down => return None,
            ".." => {
                way.pop()?;
            }
            name => {
                down = true;
                // Programs of Windows read something else into it.
                if name.ends_with(['.', ' ']) {
                    return None;
                }
                way.push(OsString::from(&*name_for(name)));
            }
        }
        names.push(name_for(name));
    }
    let below: PathBuf = way.iter().collect();
    let file = super::open_as_it_is(&place.path.join(&below), For::Looking).ok()?;
    // Nothing on the way was a link.
    if !same_path(&super::real_path(&file).ok()?, &place.real.join(&below)) {
        return None;
    }
    let (attributes, _) = attributes(&file).ok()?;
    Some((names.join(r"\"), attributes & FILE_ATTRIBUTE_DIRECTORY != 0))
}

/// What a symbolic link of Windows to `text` holds, from the folder it is in.
fn windows_link(text: &str) -> Option<Vec<u8>> {
    let name: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let length = u16::try_from(name.len()).ok()?;
    let mut held = Vec::new();
    // The name that is followed and the one that is shown, of which each is at its place and so long.
    for part in [0, length, length, length] {
        held.extend(part.to_le_bytes());
    }
    held.extend(RELATIVE.to_le_bytes());
    held.extend(&name);
    held.extend(&name);
    point(IO_REPARSE_TAG_SYMLINK, &held)
}

/// What a link of WSL's to `text` holds.
fn linux_link(text: &str) -> Option<Vec<u8>> {
    point(
        LX_SYMLINK,
        &[&2u32.to_le_bytes()[..], text.as_bytes()].concat(),
    )
}

fn point(tag: u32, held: &[u8]) -> Option<Vec<u8>> {
    let length = u16::try_from(held.len()).ok()?;
    let head = [&tag.to_le_bytes()[..], &length.to_le_bytes(), &[0; 2]].concat();
    let whole = [&head[..], held].concat();
    (whole.len() <= MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize).then_some(whole)
}

/// Makes the reparse point `point` at the one name `name` in the open folder `parent`, or leaves nothing.
fn make_point(parent: &File, name: &str, folder: bool, point: &[u8]) -> Result<File> {
    let kind = if folder {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let access = FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | DELETE;
    let file = opened(parent, name, FILE_CREATE, kind, access)?;
    if let Err(why) = set_point(&file, point) {
        remove_open(&file)?;
        return Err(why);
    }
    Ok(file)
}

/// Makes the open file, which is empty or a folder with nothing in it, the reparse point `point`.
fn set_point(file: &File, point: &[u8]) -> Result<()> {
    let mut told = 0;
    // SAFETY: an open file that waits for what it is asked, and bytes of the length given, which the
    // call only reads.
    let done = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            point.as_ptr().cast(),
            point.len() as u32,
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

/// Makes a link to `text` at the one name `name` in the open folder `parent`, which is at `path` below
/// `place`, and gives it open.
pub(in super::super) fn make_link(
    parent: &File,
    name: &str,
    text: &str,
    place: &Place,
    path: &Path,
) -> Result<File> {
    if text.is_empty() || text.len() > LONGEST {
        return Err(ErrorKind::InvalidInput.into());
    }
    let folder = path.parent().unwrap_or(path);
    if let Some((text, is_folder)) = windows_text(text, place, folder) {
        let made = windows_link(&text).map(|link| make_point(parent, name, is_folder, &link));
        match made {
            Some(Err(why)) if super::is(&why, ERROR_PRIVILEGE_NOT_HELD) => {}
            Some(made) => return made.map_err(no_links),
            None => {}
        }
    }
    let link = linux_link(text).ok_or(ErrorKind::InvalidInput)?;
    make_point(parent, name, false, &link).map_err(no_links)
}

/// Why no link is made on a file system that has none: the error that says so to the guest.
fn no_links(why: Error) -> Error {
    if not_known(&why) {
        return Error::from_raw_os_error(ERROR_PRIVILEGE_NOT_HELD as i32);
    }
    why
}

pub(in super::super) fn remove_link(parent: &File, name: &str) -> Result<()> {
    let file = opened(parent, name, FILE_OPEN, 0, DELETE | FILE_READ_ATTRIBUTES)?;
    if !is_link(&file)? {
        // It was a link when the guest looked.
        return Err(Error::from_raw_os_error(ERROR_NOT_A_REPARSE_POINT as i32));
    }
    remove_open(&file)
}

/// Takes the link away that is a folder for Windows and has the one name `name` in the open folder
/// `parent`. Whether there was one.
pub(super) fn clear_way(parent: &File, name: &str) -> Result<bool> {
    let file = opened(parent, name, FILE_OPEN, 0, DELETE | FILE_READ_ATTRIBUTES)?;
    let (attributes, _) = attributes(&file)?;
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 || !is_link(&file)? {
        return Ok(false);
    }
    remove_open(&file).map(|()| true)
}

/// Gives what is at `old_name` in one open folder the name `new_name` in the other as well. A link
/// that is there is not followed.
pub(in super::super) fn link(old: &File, old_name: &str, new: &File, new_name: &str) -> Result<()> {
    let file = opened(old, old_name, FILE_OPEN, 0, FILE_WRITE_ATTRIBUTES)?;
    // It is laid out as a new name for a file is.
    let (info, length) = named(new, new_name, 0);
    // SAFETY: the structure with the name at its end, of that length.
    unsafe { tell(&file, FileLinkInformation, info.as_ptr().cast(), length) }.map_err(no_links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Wdk::Storage::FileSystem::NtSetEaFile;
    use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_EA;

    fn read(text: &str, relative: bool, path: &str, place: Option<&str>) -> String {
        let place = place.map(PathBuf::from);
        let at = LinkAt {
            path: Path::new(path),
            place: place.as_ref(),
            drives: "/mnt",
        };
        guests_text(text, relative, &at)
    }

    #[test]
    fn x_fr21_a_link_of_windows_leads_to_the_same_place_in_the_guest() {
        let link = r"C:\Users\ana\Documents\work\link";
        let documents = Some(r"C:\Users\ana\Documents");
        assert_eq!(read(r"..\a b\c", true, link, None), "../a b/c");
        assert_eq!(read(r"a\b", true, link, documents), "a/b");
        assert_eq!(read(r"\Windows", true, link, None), "/mnt/c/Windows");
        assert_eq!(read(r"\??\D:\a\b", false, link, documents), "/mnt/d/a/b");
        assert_eq!(read(r"\??\C:\", false, link, None), "/mnt/c");
        // In a folder that the guest has, it is reached without the drives.
        let inside = r"\??\c:\users\Ana\documents\other\x";
        assert_eq!(read(inside, false, link, documents), "../other/x");
        assert_eq!(
            read(r"\??\C:\Users\ana\Documents", false, link, documents),
            ".."
        );
        let top = r"C:\Users\ana\Documents\link";
        assert_eq!(read(inside, false, top, documents), "other/x");
        assert_eq!(
            read(r"\??\C:\Users\ana\Documents", false, top, documents),
            "."
        );
        // A folder whose name only begins the same is another one.
        let beside = r"\??\C:\Users\ana\Documents2\x";
        assert_eq!(
            read(beside, false, top, documents),
            "/mnt/c/Users/ana/Documents2/x"
        );
        assert_eq!(
            read(r"\??\UNC\nas\share\x", false, link, None),
            "//nas/share/x"
        );
    }

    #[test]
    fn x_fr21_what_a_link_holds_is_read_as_it_was_written() {
        let linux = linux_link("/proc/self/한글").unwrap();
        assert_eq!(parse(&linux), Some(Held::Linux("/proc/self/한글".into())));
        assert_eq!(
            parse(&windows_link(r"..\a").unwrap()),
            Some(Held::Windows {
                text: r"..\a".into(),
                relative: true
            })
        );
        let old = point(LX_SYMLINK, &1u32.to_le_bytes()).unwrap();
        assert_eq!(parse(&old), Some(Held::InTheFile));
        // One that is cut short, or says that it is longer than it is, is no link.
        for length in 0..linux.len() {
            assert_eq!(parse(&linux[..length]), None, "{length}");
        }
        let mut wrong = windows_link("abc").unwrap();
        wrong[HEAD + 2] = 0xff;
        assert_eq!(parse(&wrong), None);
        assert_eq!(parse(&point(0x9000_001a, &[0; 32]).unwrap()), None);
    }

    #[test]
    fn x_fr21_a_letter_that_windows_refuses_is_written_as_wsl_writes_it() {
        assert_eq!(name_for("foo:bar"), "foo\u{f03a}bar");
        for name in [
            "a:b*c?d\"e<f>g|h\\i\u{1}\u{1f}",
            "plain",
            "한글",
            "trailing. ",
        ] {
            assert_eq!(name_of(name_for(name).into_owned()), name);
        }
        // What stands for no such letter is a letter of its own.
        assert_eq!(name_of("\u{f061}".into()), "\u{f061}");
    }

    /// Writes beside `path` what WSL does with its option `metadata`.
    fn as_wsl(path: &Path, mode: u32) {
        let mut all: Vec<u8> = Vec::new();
        let items = [("$LXUID", 0), ("$LXGID", 0), ("$LXMOD", mode)];
        for (n, (name, value)) in items.into_iter().enumerate() {
            // How far the next one is, no flags, the lengths of the name and the value, then both.
            let size = 8 + name.len() + 1 + 4;
            let next = if n + 1 == items.len() {
                0
            } else {
                size.next_multiple_of(4) as u32
            };
            all.extend(next.to_le_bytes());
            all.extend([0, name.len() as u8, 4, 0]);
            all.extend(name.as_bytes());
            all.push(0);
            all.extend(u32::to_le_bytes(value));
            all.resize(all.len().next_multiple_of(4), 0);
        }
        let mut words = vec![0u32; all.len() / 4];
        for (word, bytes) in words.iter_mut().zip(all.chunks_exact(4)) {
            *word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        let file = super::super::open_as_it_is(path, For::Looking).unwrap();
        let file = opened(&file, "", FILE_OPEN, 0, FILE_WRITE_EA).unwrap();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: an open file, and as many bytes as are said, which begin at a multiple of 4.
        super::super::said(unsafe {
            NtSetEaFile(
                file.as_raw_handle(),
                &mut status,
                words.as_ptr().cast(),
                all.len() as u32,
            )
        })
        .unwrap();
    }

    #[test]
    fn x_fr21_a_mode_that_wsl_wrote_is_told_to_a_guest_of_linux_alone() {
        use crate::folder::{Folders, FOLDER, MODE_GIVEN, MODE_LOOKED};
        let own = std::env::temp_dir().join(format!("dsx-wsl-modes-{}", std::process::id()));
        std::fs::create_dir_all(own.join("folder")).unwrap();
        for name in ["plain", "with", "setuid"] {
            std::fs::write(own.join(name), name).unwrap();
        }
        as_wsl(&own.join("with"), 0o100640);
        as_wsl(&own.join("setuid"), 0o104755);
        as_wsl(&own.join("folder"), 0o040700);
        let folders = Folders::new(&[("docs".into(), own.clone())]).unwrap();
        let mode = |path: &str| folders.look(0, path.as_bytes()).unwrap().mode;
        assert_eq!(mode("/with"), 0);
        folders.show_links(0, b"/mnt").unwrap();
        let given = MODE_LOOKED | MODE_GIVEN;
        assert_eq!(mode("/plain"), MODE_LOOKED);
        assert_eq!(mode("/with"), given | 0o640);
        assert_eq!(mode("/setuid"), given | 0o755);
        assert_eq!(mode("/folder"), given | 0o700);
        assert_eq!(folders.look(0, b"/folder").unwrap().kind, FOLDER);
        std::fs::remove_dir_all(own).unwrap();
    }

    /// Every form that a link has on a volume of Windows says how many bytes its text is.
    #[test]
    fn x_fr21_a_link_of_any_form_is_as_large_as_its_text() {
        use crate::folder::{Folders, LINK, READ};
        let own = std::env::temp_dir().join(format!("dsx-link-sizes-{}", std::process::id()));
        std::fs::create_dir_all(own.join("폴더")).unwrap();
        let folders = Folders::new(&[("docs".into(), own.clone())]).unwrap();
        folders.show_links(0, b"/mnt").unwrap();
        let parent = super::super::open(&own, For::Looking).unwrap();
        let junction = |to: &str| {
            let to: Vec<u8> = to.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let length = to.len() as u16;
            // The name that is followed, then one that is shown and is empty, each with two bytes of nothing.
            let mut held = Vec::new();
            for part in [0, length, length + 2, 0] {
                held.extend(part.to_le_bytes());
            }
            held.extend(&to);
            held.extend([0; 4]);
            point(IO_REPARSE_TAG_MOUNT_POINT, &held).unwrap()
        };
        let place = own.to_str().unwrap();
        make_point(&parent, "wsl", false, &linux_link("폴더/없음").unwrap()).unwrap();
        make_point(
            &parent,
            "in",
            true,
            &junction(&format!(r"\??\{place}\폴더")),
        )
        .unwrap();
        make_point(&parent, "out", true, &junction(r"\??\C:\Windows")).unwrap();
        // The first form of WSL's has its text in the file.
        std::fs::write(own.join("first"), "/v1/링크").unwrap();
        let first = super::super::open_as_it_is(&own.join("first"), For::Looking).unwrap();
        let first = opened(&first, "", FILE_OPEN, 0, FILE_WRITE_ATTRIBUTES).unwrap();
        set_point(&first, &point(LX_SYMLINK, &1u32.to_le_bytes()).unwrap()).unwrap();
        drop(first);
        let mut wanted = vec![
            ("wsl", "폴더/없음"),
            ("in", "폴더"),
            ("out", "/mnt/c/Windows"),
            ("first", "/v1/링크"),
        ];
        // One of Windows, where a program may make it.
        let link = windows_link("폴더").unwrap();
        match make_point(&parent, "windows", true, &link) {
            Ok(_) => wanted.push(("windows", "폴더")),
            Err(why) => assert!(super::super::is(&why, ERROR_PRIVILEGE_NOT_HELD), "{why}"),
        }
        for (name, text) in &wanted {
            let path = format!("/{name}");
            let about = folders.look(0, path.as_bytes()).unwrap();
            let read = folders.link_text(0, path.as_bytes()).unwrap();
            assert_eq!((about.kind, &*read), (LINK, *text), "{name}");
            assert_eq!(about.size, text.len() as u64, "{name}");
        }
        let (open, _) = folders.open(0, b"/", READ).unwrap();
        let length = folders.list(open, 0, &mut [0; 4096]).unwrap();
        assert!(length > 0);
        folders.close(open);
        for (name, _) in &wanted {
            folders
                .remove(0, format!("/{name}").as_bytes(), LINK)
                .unwrap();
        }
        // The folder that two of them led to is all that is left.
        assert_eq!(std::fs::read_dir(&own).unwrap().count(), 1);
        std::fs::remove_dir_all(own).unwrap();
    }

    #[test]
    fn x_fr21_a_path_is_opened_by_its_names_alone() {
        let same = |path: &str| verbatim(Path::new(path)).to_str().unwrap().to_owned();
        assert_eq!(same(r"C:\a\aux.c"), r"\\?\C:\a\aux.c");
        assert_eq!(same(r"\\nas\share\a."), r"\\?\UNC\nas\share\a.");
        assert_eq!(same(r"\\?\C:\a"), r"\\?\C:\a");
    }
}
