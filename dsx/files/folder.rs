//! Folders of the host that the guest's kernel shows as a file system of its own.
//!
//! The kernel asks for a file by the folder's name and the path below it, and the host answers
//! with its own file calls: there is no server, no message and no copy kept here. What the
//! signed-in user may not open, the guest may not either.
//!
//! A path never leaves its folder. Each name on it is checked ([`check_name`]), and what was
//! opened is asked where it really is, after every link was followed. It is asked of the open
//! file and not of the path, so nothing can be put in its place in between. A name is made,
//! removed or moved in a folder that was opened and checked so, and only as that one name.
//!
//! What a link of the host is depends on who the guest is. Android's shared storage has none, so
//! there a name stands for the file its link leads to, when that is in the folder. A guest of Linux
//! has the links themselves ([`Folders::show_links`]): its own kernel follows them, by the names that
//! the guest has, so one that leads out of the folder leads to what the guest has there, or to
//! nothing. Names are any that Linux takes then, in the spelling that WSL has for them on Windows.
//!
//! The files are opened by this process itself, or by a program with the user's rights beside
//! the container this process runs in ([`Offered`]): that one gives the open file, which is read
//! and written from here as one's own, and its folders can come and go while the kernel runs. It
//! gives no open folder: from one of those a path may lead anywhere the user may go. It says what
//! the folder is and which names it has.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use dsx_base::number::number;

use crate::disk_image::DiskImage;
use crate::errno;

#[cfg(windows)]
#[path = "folder.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "folder.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "folder.macos.rs"]
mod host;

#[path = "folder_coming.rs"]
mod coming;
#[path = "folder_held.rs"]
mod held;
#[path = "folder_lent_disk.rs"]
mod lent_disk;
#[path = "folder_offered.rs"]
mod offered;

pub use crate::passing::Passing;
pub use coming::{Bringing, PieceNews, Reconnects, Waiter, Waits, Went};
pub use held::held;
pub use lent_disk::LentDisk;
pub use offered::{Connect, Offered};

/// What [`Folders::clear`] returns, for who asks before anything is cleared.
pub const CLEARED_AS_ONE: u64 = host::CLEARED_AS_ONE;

/// Why a call failed: one of Linux's error numbers, which is what the guest is told.
pub type Errno = u32;

/// What a file is.
pub const FILE: u32 = 1;
pub const FOLDER: u32 = 2;
/// A symbolic link, or what is one for the guest (a junction of Windows). Only where links are shown.
pub const LINK: u32 = 3;

/// What a file is opened to do ([`Folders::open`]): either, or both added up.
pub const READ: u32 = 1;
pub const WRITE: u32 = 2;
/// Added to both, or to [`READ`] alone: the bytes go between the disk and the caller's memory, past
/// the host's cache, so that they are in memory once. The caller reads and writes whole sectors only,
/// from memory that begins at a multiple of a page. A file that is only read so is read in whole pages,
/// and what somebody wrote to it may be in the host's cache alone until it is synced.
pub const DIRECT: u32 = 4;
/// Added to both: the file is the caller's alone, and no program of the host writes it. One that is
/// [`DIRECT`] to be written always is. The disk has the room of what is cut off it at once.
pub const OWN: u32 = 8;
/// With [`READ`], or both: what is opened is somebody else's disk, in a file or a device that a program beside
/// the container has open ([`Offered::lend_disk`]). It is read and written as the disk itself, whatever
/// format the file has ([`crate::disk_image`]), in whole sectors of the disk ([`Folders::sector`]).
pub const DISK: u32 = 16;

/// The path that stands for every drive the host has, instead of one folder: `/` has a folder
/// for each, and what is below it is the drive's. The drives are asked of the host each time, so
/// one that is plugged in is there at once, and one that is taken out is gone.
pub const EVERY_DRIVE: &str = "*";

/// The longest name a guest file system takes.
const MAX_NAME: usize = 255;

/// The place to write at that is the end of the file, wherever that is by then.
pub const END: u64 = u64::MAX;

/// What the host says of a file, laid out as the guest's kernel reads it.
///
/// `id` and `born` together name the file as long as it exists, whatever it is called: the
/// host gives an id again after a file is gone, but not with the same moment it was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct About {
    pub id: u64,
    /// When the file was made, in nanoseconds since 1970, or 0 on a host that never gives an
    /// id twice.
    pub born: i64,
    /// When the file was read and changed, in nanoseconds since 1970.
    pub read: i64,
    pub changed: i64,
    /// Of a link the length of its text.
    pub size: u64,
    /// [`FILE`], [`FOLDER`] or [`LINK`].
    pub kind: u32,
    /// How many names the file has.
    pub links: u32,
    /// 1 when the host lets nobody write it.
    pub read_only: u32,
    /// 1 when the host finds a file by other spellings of its name too.
    pub folds: u32,
    /// What a Linux of the host's user (WSL) wrote beside the file that its mode is: [`MODE_LOOKED`], and with
    /// [`MODE_GIVEN`] the bits of the mode. 0 where nobody looked, which says nothing.
    pub mode: u32,
    /// Nothing. The structure has no gap that way.
    pub rest: u32,
}

/// In [`About::mode`]: the bits below are the mode, and whether a mode was looked for.
pub const MODE_GIVEN: u32 = 1 << 16;
pub const MODE_LOOKED: u32 = 1 << 17;

/// One name in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    id: u64,
    kind: u32,
    name: String,
}

/// How long an entry is before its name, in what [`Folders::list`] writes.
const ENTRY: usize = 16;

struct Shared {
    name: String,
    opener: Arc<dyn Opener>,
    /// Its number among those a program beside the container offers, when it is one of them.
    offered: Option<u32>,
}

/// Whoever opens the files of one shared folder, with the user's rights. A path is the names from
/// the folder, each after a `/`; the folder itself is `/`.
trait Opener: Send + Sync {
    fn open(&self, path: &str, purpose: host::For) -> Result<Opened, Errno>;
    fn look(&self, path: &str) -> Result<About, Errno>;
    fn is_spelled(&self, path: &str) -> Result<bool, Errno>;
    fn make(&self, path: &str, kind: u32) -> Result<About, Errno>;
    fn remove(&self, path: &str, kind: u32) -> Result<(), Errno>;
    fn rename(&self, from: &str, to: &str, replace: bool) -> Result<(), Errno>;
    fn space(&self, path: &str) -> Result<(u64, u64), Errno>;
    /// The host's number of the volume that the folder is on, when it is one and on one.
    fn volume(&self) -> Result<u64, Errno> {
        Err(errno::EIO)
    }
    /// The names in the folder at `path`, when it is the one with `id`.
    fn list(&self, path: &str, id: u64) -> Result<Vec<Entry>, Errno>;
    /// The names in `folder`, which this opened by `path` on `drive`.
    fn entries(&self, folder: &File, path: &str, drive: u64) -> Result<Vec<Entry>, Errno>;
    /// [`Folders::show_links`]
    fn show_links(&self, drives: &str) -> Result<(), Errno>;
    /// [`Folders::link_text`]
    fn link_text(&self, path: &str) -> Result<String, Errno>;
    /// [`Folders::make_link`]
    fn make_link(&self, path: &str, text: &str) -> Result<About, Errno>;
    /// [`Folders::link`]
    fn link(&self, from: &str, to: &str) -> Result<(), Errno>;
    /// Returns when the names in the folder at `path` are on the disk, when it is the one with
    /// `id`.
    fn sync(&self, path: &str, id: u64) -> Result<(), Errno>;
    /// Changes the file at `path`, when it is the one with `id`.
    fn change(&self, path: &str, id: u64, change: Change) -> Result<(), Errno>;
    /// Changes a file this process has open, which was opened by `path`.
    fn change_open(&self, file: &File, path: &str, change: Change) -> Result<(), Errno>;
}

/// A file or folder that was opened.
struct Opened {
    /// `None` for the folder that has the drives, and for whatever this process has only by its
    /// path.
    file: Option<File>,
    /// Tells the ids of one drive's files from another's: each drive counts its own.
    drive: u64,
    about: About,
    /// The sectors of a device that is a disk. 0 for everything else.
    sector: u64,
}

fn about(file: &File, drive: u64) -> io::Result<About> {
    let mut about = host::about(file)?;
    about.id ^= drive;
    Ok(about)
}

/// What is changed of a file beside its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// How long it is.
    Length(u64),
    /// Room on the disk for so many bytes from the first number on.
    Room(u64, u64),
    /// When it was read and changed, each if given.
    Times(Option<i64>, Option<i64>),
    ReadOnly(bool),
}

impl Change {
    fn make(self, file: &File) -> Result<(), Errno> {
        match self {
            Change::Length(size) => file.set_len(size),
            Change::Room(at, length) => host::reserve(file, at, length),
            Change::Times(read, changed) => host::set_times(file, read, changed),
            Change::ReadOnly(on) => host::set_read_only(file, on),
        }
        .map_err(number_of)
    }
}

/// This process opens the files itself.
struct Own {
    root: Root,
    /// Where the guest has the host's drives, once links are shown to it ([`Folders::show_links`]).
    links: OnceLock<String>,
}

/// What the guest sees at `/`:
enum Root {
    /// A folder at this path, and what is known of it since it was first opened: that is later
    /// than the start for one the host lets this process into only then.
    Folder(PathBuf, OnceLock<Place>),
    /// The host's drives ([`EVERY_DRIVE`]).
    Drives,
    /// One disk that is open already, at `/disk`, and nothing else.
    Disk(LentDisk),
}

/// A folder of the host that paths begin at and never leave.
#[derive(Clone)]
struct Place {
    path: PathBuf,
    /// Where the host says the folder is, as it says it of an open file.
    real: PathBuf,
    /// [`Opened::drive`]
    drive: u64,
}

impl Place {
    fn new(path: PathBuf, drive: u64) -> io::Result<Place> {
        let file = host::open(&path, host::For::Looking)?;
        Ok(Place {
            real: host::real_path(&file)?,
            path,
            drive,
        })
    }

    /// Opens what is at `path`, which begins at this folder, and sees that it is below it.
    fn open(&self, path: &Path, purpose: host::For) -> Result<File, Errno> {
        self.checked(host::open(path, purpose))
    }

    /// As [`Place::open`], but a link that is at `path` is opened itself, to be looked at or changed.
    fn open_itself(&self, path: &Path, purpose: host::For) -> Result<File, Errno> {
        // The folder itself may be one that the user has elsewhere.
        if path == self.path {
            return self.open(path, purpose);
        }
        self.checked(host::open_itself(path, purpose))
    }

    fn checked(&self, file: io::Result<File>) -> Result<File, Errno> {
        let file = file.map_err(number_of)?;
        self.check(&file)?;
        Ok(file)
    }

    fn check(&self, file: &File) -> Result<(), Errno> {
        let real = host::real_path(file).map_err(number_of)?;
        if host::is_below(&real, &self.real) {
            Ok(())
        } else {
            Err(errno::EACCES)
        }
    }
}

/// A file or folder of the host by its path.
struct Below {
    place: Place,
    path: PathBuf,
}

/// An open folder in which a name is made, removed or moved.
struct Parent {
    file: File,
    drive: u64,
}

impl Own {
    /// `path` is a folder's, or [`EVERY_DRIVE`].
    fn new(path: &Path) -> io::Result<Own> {
        let own = Own::unseen(path)?;
        if let Root::Folder(path, known) = &own.root {
            match Place::new(path.clone(), 0) {
                Ok(place) => {
                    let _ = known.set(place);
                }
                Err(why)
                    if matches!(
                        why.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) => {}
                Err(why) => return Err(why),
            }
        }
        Ok(own)
    }

    /// As [`Own::new`], for a folder that nobody looks at before a file of it is asked for: only
    /// who asks waits for a disk that does not answer.
    fn unseen(path: &Path) -> io::Result<Own> {
        let root = if path.as_os_str() == EVERY_DRIVE {
            Root::Drives
        } else {
            Root::Folder(std::path::absolute(path)?, OnceLock::new())
        };
        Ok(Own {
            root,
            links: OnceLock::new(),
        })
    }

    /// One disk and nothing else.
    fn of_disk(disk: LentDisk) -> Own {
        Own {
            root: Root::Disk(disk),
            links: OnceLock::new(),
        }
    }

    /// Where `path` is on the host. `None` for the folder that has the drives.
    fn below(&self, path: &str) -> Result<Option<Below>, Errno> {
        let mut names = path.split('/').filter(|name| !name.is_empty());
        let place = match &self.root {
            Root::Folder(path, known) => match known.get() {
                Some(place) => place.clone(),
                None => {
                    let place = Place::new(path.clone(), 0).map_err(number_of)?;
                    known.get_or_init(|| place).clone()
                }
            },
            Root::Drives => {
                let Some(drive) = names.next() else {
                    return Ok(None);
                };
                let path = host::drive(drive).ok_or(errno::ENOENT)?;
                // A drive with no disk in it is not there.
                Place::new(path, number(drive.as_bytes())).map_err(|_| errno::ENOENT)?
            }
            // It has no path here, by which anything of it could be looked at or changed.
            Root::Disk(_) => return Err(errno::EACCES),
        };
        let mut whole = place.path.clone();
        for name in names {
            // The host has no file of a name it does not take.
            let name = self.hosts_name(name).map_err(|why| match why {
                errno::ENAMETOOLONG => why,
                _ => errno::ENOENT,
            })?;
            whole.push(&*name);
        }
        Ok(Some(Below { place, path: whole }))
    }

    /// How the host has the name that the guest gives.
    fn hosts_name<'a>(&self, name: &'a str) -> Result<Cow<'a, str>, Errno> {
        if self.links.get().is_none() {
            return check_name(name).map(|()| name.into());
        }
        match name {
            "" | "." | ".." => Err(errno::EACCES),
            name if name.len() > MAX_NAME => Err(errno::ENAMETOOLONG),
            name => Ok(host::name_for(name)),
        }
    }

    /// How the guest has a name of the host. `None` for one that it cannot ask for.
    fn guests_name(&self, name: OsString) -> Option<String> {
        let name = name.into_string().ok()?;
        if self.links.get().is_none() {
            return check_name(&name).is_ok().then_some(name);
        }
        // Windows lists the folder itself and the one above it with the names in it.
        if name == "." || name == ".." {
            return None;
        }
        let name = host::name_of(name);
        (name.len() <= MAX_NAME).then_some(name)
    }

    /// The folder that the last name of `path` is in, open and checked, and that name as the host has it.
    fn parent<'a>(&self, path: &'a str) -> Result<(Parent, Cow<'a, str>), Errno> {
        let (parent, name) = path.rsplit_once('/').ok_or(errno::EINVAL)?;
        let name = self.hosts_name(name)?;
        // The host's drives are not the guest's to make or to name.
        let below = self.below(parent)?.ok_or(errno::EACCES)?;
        let file = below.place.open(&below.path, host::For::Looking)?;
        if host::about(&file).map_err(number_of)?.kind != FOLDER {
            return Err(errno::ENOTDIR);
        }
        let drive = below.place.drive;
        Ok((Parent { file, drive }, name))
    }

    /// The text of the open link `file` at `below`, as the guest reads it.
    fn text_of(&self, file: &File, below: &Below) -> Result<String, Errno> {
        let drives = self.links.get().ok_or(errno::EINVAL)?;
        let whole = matches!(self.root, Root::Drives);
        let at = host::LinkAt {
            path: &below.path,
            place: (!whole).then_some(&below.place.path),
            drives,
        };
        host::link_text(file, &at).map_err(number_of)
    }
}

impl Own {
    /// Opens what is at `path`, when it is the one with `id`.
    fn known(&self, path: &str, id: u64, purpose: host::For) -> Result<Opened, Errno> {
        let opened = self.open(path, purpose)?;
        if opened.about.id == id {
            Ok(opened)
        } else {
            Err(errno::ENOENT)
        }
    }

    /// The host's drives. One with no disk in it is left out.
    fn drives(&self) -> Vec<Entry> {
        let drive = |(name, _): (String, PathBuf)| {
            let about = self.look(&format!("/{name}")).ok()?;
            Some(Entry {
                id: about.id,
                kind: about.kind,
                name,
            })
        };
        host::drives().into_iter().filter_map(drive).collect()
    }
}

impl Opener for Own {
    fn open(&self, path: &str, purpose: host::For) -> Result<Opened, Errno> {
        use host::For;
        if let Root::Disk(disk) = &self.root {
            return disk.open(path);
        }
        match self.below(path)? {
            Some(below) => {
                let file = match self.links.get() {
                    Some(_) => below.place.open_itself(&below.path, purpose)?,
                    None => below.place.open(&below.path, purpose)?,
                };
                let drive = below.place.drive;
                // What is neither a file, a folder nor a link is not given to anybody.
                let mut about = about(&file, drive).map_err(number_of)?;
                if about.kind == LINK {
                    if !matches!(purpose, For::Looking | For::Changing) {
                        // It took the place of a file, and the guest looks for the name again.
                        return Err(errno::ENOENT);
                    }
                    about.size = self.text_of(&file, &below)?.len() as u64;
                } else if self.links.get().is_some() && matches!(purpose, For::Looking) {
                    let given = host::mode_of(&file).map_or(0, |mode| MODE_GIVEN | mode & 0o777);
                    about.mode = MODE_LOOKED | given;
                }
                Ok(Opened {
                    file: Some(file),
                    drive,
                    about,
                    sector: 0,
                })
            }
            None if matches!(purpose, For::Looking | For::Reading) => Ok(Opened {
                file: None,
                drive: 0,
                about: DRIVES,
                sector: 0,
            }),
            None if matches!(purpose, For::Changing) => Err(errno::EACCES),
            None => Err(errno::EISDIR),
        }
    }

    fn look(&self, path: &str) -> Result<About, Errno> {
        Ok(self.open(path, host::For::Looking)?.about)
    }

    fn is_spelled(&self, path: &str) -> Result<bool, Errno> {
        match self.below(path)? {
            // A drive's name is found by one spelling alone.
            Some(below) if below.path != below.place.path => {
                host::is_spelled(&below.path).map_err(number_of)
            }
            _ => Ok(true),
        }
    }

    fn make(&self, path: &str, kind: u32) -> Result<About, Errno> {
        let (parent, name) = self.parent(path)?;
        let file = host::make(&parent.file, &name, kind == FOLDER).map_err(number_of)?;
        about(&file, parent.drive).map_err(number_of)
    }

    fn remove(&self, path: &str, kind: u32) -> Result<(), Errno> {
        let (parent, name) = self.parent(path)?;
        match kind {
            LINK => host::remove_link(&parent.file, &name),
            _ => host::remove(&parent.file, &name, kind == FOLDER),
        }
        .map_err(number_of)
    }

    fn rename(&self, from: &str, to: &str, replace: bool) -> Result<(), Errno> {
        let (old, old_name) = self.parent(from)?;
        let (new, new_name) = self.parent(to)?;
        host::rename(&old.file, &old_name, &new.file, &new_name, replace).map_err(number_of)
    }

    fn space(&self, path: &str) -> Result<(u64, u64), Errno> {
        match self.below(path)? {
            Some(below) => host::space(&below.place.path).map_err(number_of),
            // The folder that has the drives is on none.
            None => Ok((0, 0)),
        }
    }

    fn volume(&self) -> Result<u64, Errno> {
        let folder = self.below("/")?.ok_or(errno::EIO)?;
        let folder = host::open(&folder.place.path, host::For::Looking);
        folder
            .and_then(|folder| host::volume(&folder))
            .map_err(number_of)
    }

    fn list(&self, path: &str, id: u64) -> Result<Vec<Entry>, Errno> {
        match self.known(path, id, host::For::Reading)? {
            Opened {
                file: Some(file),
                drive,
                ..
            } => self.entries(&file, path, drive),
            _ => Ok(self.drives()),
        }
    }

    fn entries(&self, folder: &File, path: &str, drive: u64) -> Result<Vec<Entry>, Errno> {
        let entry = |found: host::Found| {
            let name = self.guests_name(found.name)?;
            let (id, kind) = match found.is {
                Some((id, kind)) => (id ^ drive, kind),
                // A link: it is one for the guest, or what matters is where it leads.
                None => {
                    let path = format!("{}/{name}", path.trim_end_matches('/'));
                    let about = self.look(&path).ok()?;
                    (about.id, about.kind)
                }
            };
            Some(Entry { id, kind, name })
        };
        let names = host::names(folder).map_err(number_of)?;
        Ok(names.into_iter().filter_map(entry).collect())
    }

    fn show_links(&self, drives: &str) -> Result<(), Errno> {
        let known = self.links.get_or_init(|| drives.to_owned());
        // Whoever has the folder already reads its links by those places.
        (known == drives).then_some(()).ok_or(errno::EBUSY)
    }

    fn link_text(&self, path: &str) -> Result<String, Errno> {
        let below = self.below(path)?.ok_or(errno::EINVAL)?;
        let file = below.place.open_itself(&below.path, host::For::Looking)?;
        match host::about(&file).map_err(number_of)?.kind {
            LINK => self.text_of(&file, &below),
            _ => Err(errno::EINVAL),
        }
    }

    fn make_link(&self, path: &str, text: &str) -> Result<About, Errno> {
        // Only a guest that has links makes any.
        self.links.get().ok_or(errno::EPERM)?;
        let below = self.below(path)?.ok_or(errno::EACCES)?;
        let (parent, name) = self.parent(path)?;
        let file = host::make_link(&parent.file, &name, text, &below.place, &below.path)
            .map_err(number_of)?;
        let mut about = about(&file, parent.drive).map_err(number_of)?;
        about.size = text.len() as u64;
        Ok(about)
    }

    fn link(&self, from: &str, to: &str) -> Result<(), Errno> {
        self.links.get().ok_or(errno::EPERM)?;
        let (old, old_name) = self.parent(from)?;
        let (new, new_name) = self.parent(to)?;
        host::link(&old.file, &old_name, &new.file, &new_name).map_err(number_of)
    }

    fn sync(&self, path: &str, id: u64) -> Result<(), Errno> {
        match self.known(path, id, host::For::Reading)?.file {
            Some(folder) => host::sync(&folder).map_err(number_of),
            None => Ok(()),
        }
    }

    fn change(&self, path: &str, id: u64, change: Change) -> Result<(), Errno> {
        let opened = self.known(path, id, host::For::Changing)?;
        change.make(opened.file.as_ref().ok_or(errno::EACCES)?)
    }

    fn change_open(&self, file: &File, _path: &str, change: Change) -> Result<(), Errno> {
        change.make(file)
    }
}

/// The folder that has the drives, which is no folder of the host's.
const DRIVES: About = About {
    id: 1,
    born: 0,
    read: 0,
    changed: 0,
    size: 0,
    kind: FOLDER,
    links: 1,
    read_only: 1,
    folds: host::FOLDS,
    mode: 0,
    rest: 0,
};

struct Open {
    /// [`Opened::file`]
    file: Option<File>,
    /// Which file it is.
    id: u64,
    folder: usize,
    opener: Arc<dyn Opener>,
    path: String,
    /// [`Opened::drive`]
    drive: u64,
    /// The file was opened to go past the host's cache.
    direct: bool,
    /// It was, and to be read only.
    read_direct: bool,
    /// The file is the guest's alone.
    own: bool,
    /// It was opened to be written.
    written: bool,
    /// The guest set the file's times, and nothing was written since.
    timed: AtomicBool,
    /// What is known of the room the file has.
    holes: host::Holes,
    /// The file's content comes a piece at a time ([`Folders::comes`]).
    coming: OnceLock<Arc<coming::Coming>>,
    /// A folder's names as they were when the reading of them began.
    entries: Mutex<Vec<Entry>>,
    /// The disk in it, when it was opened as one ([`DISK`]).
    disk: Option<DiskImage>,
}

/// The folders one kernel has, and the files it has open in them.
pub struct Folders {
    shelf: Arc<Shelf>,
    next: AtomicU64,
}

#[derive(Default)]
struct Shelf {
    /// By the number the guest knows each by. One that is gone leaves its place empty for good,
    /// so its number never means another folder.
    shared: RwLock<Vec<Option<Shared>>>,
    open: Mutex<HashMap<u64, Arc<Open>>>,
    /// How the program is reached that offers folders, which also has the content of files brought.
    connect: OnceLock<Connect>,
    news: coming::News,
    rooms: Arc<coming::Rooms>,
}

impl Shelf {
    fn add(&self, shared: Shared) {
        let mut all = self.shared.write().unwrap_or_else(PoisonError::into_inner);
        let known = |known: &Shared| shared.offered.is_some() && known.offered == shared.offered;
        if !all.iter().flatten().any(known) {
            all.push(Some(shared));
        }
    }

    /// Has the folder at `path` too, whose files this process opens itself.
    fn lend(&self, name: String, path: &Path) -> Result<(), Errno> {
        let own = Own::new(path).map_err(number_of)?;
        // One that the host does not let this process into is of no use, and whoever lends it hears
        // so now.
        own.look("/")?;
        let mut all = self.shared.write().unwrap_or_else(PoisonError::into_inner);
        if all.iter().flatten().any(|known| known.name == name) {
            return Err(errno::EEXIST);
        }
        all.push(Some(Shared {
            name,
            opener: Arc::new(own),
            offered: None,
        }));
        Ok(())
    }

    /// Lets go of the folder `name`, whose files this process opens itself, unless one is open.
    fn take_back(&self, name: &str) -> Result<(), Errno> {
        // In the order whoever opens a file takes the two: one that is being opened now is either
        // counted here, or finds the folder gone and is not kept.
        let open = self.files();
        let mut all = self.shared.write().unwrap_or_else(PoisonError::into_inner);
        let known = |place: &Option<Shared>| {
            (place.as_ref()).is_some_and(|it| it.offered.is_none() && it.name == name)
        };
        let Some(number) = all.iter().position(known) else {
            // It is gone, as is asked.
            return Ok(());
        };
        if open.values().any(|open| open.folder == number) {
            return Err(errno::EBUSY);
        }
        all[number] = None;
        Ok(())
    }

    /// Takes away the folders that are offered by a number `gone` holds for, and closes every
    /// file that is open in them.
    fn remove(&self, gone: impl Fn(u32) -> bool) {
        let mut left = Vec::new();
        {
            let mut all = self.shared.write().unwrap_or_else(PoisonError::into_inner);
            for (number, place) in all.iter_mut().enumerate() {
                if place.as_ref().and_then(|it| it.offered).is_some_and(&gone) {
                    *place = None;
                    left.push(number);
                }
            }
        }
        // One opened just before is among them, and one opened from here on is not kept.
        let closed: Vec<_> = {
            let mut open = self.files();
            let numbers: Vec<u64> = (open.iter())
                .filter(|(_, open)| left.contains(&open.folder))
                .map(|(number, _)| *number)
                .collect();
            numbers.iter().map(|number| open.remove(number)).collect()
        };
        drop(closed);
    }

    /// Whoever opens the files of folder `folder`. One that was taken away answers nothing any
    /// more, as a disk that was pulled out.
    fn opener(&self, folder: usize) -> Result<Arc<dyn Opener>, Errno> {
        let all = self.shared.read().unwrap_or_else(PoisonError::into_inner);
        match all.get(folder) {
            Some(Some(shared)) => Ok(Arc::clone(&shared.opener)),
            Some(None) => Err(errno::EIO),
            None => Err(errno::ENOENT),
        }
    }

    fn files(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Open>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Open {
    fn file(&self) -> Result<&File, Errno> {
        self.file.as_ref().ok_or(errno::EINVAL)
    }

    /// [`Folders::read_parts`]
    fn read_parts(&self, at: u64, parts: &mut [io::IoSliceMut<'_>]) -> Result<usize, Errno> {
        const PAGE: u64 = 4096;
        let whole = |part: &io::IoSliceMut<'_>| {
            part.as_ptr() as u64 % PAGE == 0 && part.len() as u64 % PAGE == 0
        };
        if self.read_direct && !(at % PAGE == 0 && parts.iter().all(whole)) {
            return Err(errno::EINVAL);
        }
        loop {
            match host::read_parts(self.file()?, self.read_direct, at, parts) {
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                done => return done.map_err(number_of),
            }
        }
    }
}

impl Folders {
    /// `folders` are what the guest calls each folder, and where it is on the host, or
    /// [`EVERY_DRIVE`].
    ///
    /// A folder that is not there yet, or that the host does not let this process into yet, is
    /// still the guest's by its name: each call about it fails as the host says until the host
    /// lets it in, and works from then on.
    pub fn new(folders: &[(String, PathBuf)]) -> io::Result<Self> {
        let shelf = Shelf::default();
        for (name, path) in folders {
            shelf.add(Shared {
                name: name.clone(),
                opener: Arc::new(Own::new(path)?),
                offered: None,
            });
        }
        Ok(Self {
            shelf: Arc::new(shelf),
            next: AtomicU64::new(1),
        })
    }

    /// Has the folders too that the program `connect` connects to offers, now and as they come
    /// and go. When one goes, every file open in it is closed and answers with an error from then
    /// on; when that program goes, so do all of its folders.
    pub fn follow(&self, connect: Connect) -> io::Result<()> {
        offered::follow(connect, Arc::clone(&self.shelf))
    }

    /// The number of the folder `name`.
    pub fn find(&self, name: &str) -> Result<usize, Errno> {
        let all = (self.shelf.shared.read()).unwrap_or_else(PoisonError::into_inner);
        all.iter()
            .position(|shared| shared.as_ref().is_some_and(|shared| shared.name == name))
            .ok_or(errno::ENOENT)
    }

    /// What the host says of the file at `path` in folder `folder`. A path is the names from
    /// the folder, each after a `/`; the folder itself is `/`.
    pub fn look(&self, folder: usize, path: &[u8]) -> Result<About, Errno> {
        self.shelf.opener(folder)?.look(text(path)?)
    }

    /// Whether the last name of `path` is spelled the way the host keeps it. A host that does
    /// not tell large letters from small ones finds a file by other spellings too.
    pub fn is_spelled(&self, folder: usize, path: &[u8]) -> Result<bool, Errno> {
        self.shelf.opener(folder)?.is_spelled(text(path)?)
    }

    /// Opens the file or folder at `path` in `folder`, for [`READ`], [`WRITE`] or both, and
    /// [`DIRECT`] or [`OWN`] with both, and [`DIRECT`] with the first alone. The number stands for it until [`Folders::close`].
    pub fn open(&self, folder: usize, path: &[u8], how: u32) -> Result<(u64, About), Errno> {
        let as_disk = how & DISK != 0;
        if as_disk && how & !(READ | WRITE) != DISK {
            return Err(errno::EINVAL);
        }
        let purpose = match (how & READ != 0, how & WRITE != 0, how & DIRECT != 0) {
            (true, true, true) => host::For::Direct,
            (true, false, true) if how & OWN == 0 => host::For::ReadingDirect,
            (_, _, true) => return Err(errno::EINVAL),
            (false, _, false) | (_, false, false) if how & OWN != 0 => return Err(errno::EINVAL),
            (true, false, false) => host::For::Reading,
            (false, true, false) => host::For::Writing,
            (true, true, false) => host::For::Both,
            (false, false, false) => host::For::Looking,
        };
        let path = text(path)?;
        let opener = self.shelf.opener(folder)?;
        let mut opened = opener.open(path, purpose)?;
        let mut about = opened.about;
        let disk = match as_disk {
            true => Some(lent_disk::disk(&mut opened, how & WRITE != 0)?),
            false => None,
        };
        if let Some(disk) = &disk {
            about.size = disk.size();
        }
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let changes = how & WRITE != 0;
        let open = Arc::new(Open {
            file: opened.file,
            id: about.id,
            folder,
            opener,
            path: path.to_owned(),
            drive: opened.drive,
            direct: matches!(purpose, host::For::Direct),
            read_direct: matches!(purpose, host::For::ReadingDirect),
            own: changes && how & (DIRECT | OWN) != 0,
            written: changes,
            timed: AtomicBool::new(false),
            holes: host::Holes::of(how & OWN != 0, changes && how & DIRECT != 0),
            coming: OnceLock::new(),
            entries: Mutex::new(Vec::new()),
            disk,
        });
        let mut files = self.shelf.files();
        // The folder may have gone meanwhile, and what was open in it was closed already.
        self.shelf.opener(folder)?;
        files.insert(number, open);
        Ok((number, about))
    }

    pub fn close(&self, open: u64) {
        let gone = self.shelf.files().remove(&open);
        // The host closes the file here, after the lock.
        drop(gone);
    }

    /// What the host says of an open file, also after its name is gone.
    pub fn about(&self, open: u64) -> Result<About, Errno> {
        let open = self.known(open)?;
        match &open.file {
            Some(file) => about(file, open.drive).map_err(number_of),
            None => {
                let about = open.opener.look(&open.path)?;
                (about.id == open.id).then_some(about).ok_or(errno::ENOENT)
            }
        }
    }

    /// Reads from byte `at` of an open file, until `into` is full or the file ends.
    pub fn read(&self, open: u64, at: u64, into: &mut [u8]) -> Result<usize, Errno> {
        let open = self.known(open)?;
        if let Some(disk) = &open.disk {
            return disk.read(at, into).map(|()| into.len()).map_err(number_of);
        }
        if open.read_direct {
            return open.read_parts(at, &mut [io::IoSliceMut::new(into)]);
        }
        if open.direct && host::refuses_direct(at, into.len()) {
            return Err(errno::EINVAL);
        }
        let mut done = 0;
        while done < into.len() {
            match host::read_at(open.file()?, at + done as u64, &mut into[done..]) {
                Ok(0) => break,
                Ok(read) => done += read,
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                // What was read already is the guest's; it meets the error when it goes on.
                Err(_) if done > 0 => break,
                Err(why) => return Err(number_of(why)),
            }
        }
        Ok(done)
    }

    /// Reads from byte `at` of an open file into the first of `parts`, then the next, with one call of the host
    /// where it has one for that. Fewer bytes than there is room for where the file ends, or where the host
    /// takes no more at once.
    pub fn read_parts(
        &self,
        open: u64,
        at: u64,
        parts: &mut [io::IoSliceMut<'_>],
    ) -> Result<usize, Errno> {
        self.known(open)?.read_parts(at, parts)
    }

    /// Writes `bytes` to an open file from byte `at` on, or after its last byte ([`END`]), and
    /// returns how many were written: fewer when the disk was full after some.
    pub fn write(&self, open: u64, at: u64, bytes: &[u8]) -> Result<usize, Errno> {
        let open = self.known(open)?;
        if let Some(disk) = &open.disk {
            return disk
                .write(at, bytes)
                .map(|()| bytes.len())
                .map_err(number_of);
        }
        if open.direct && host::refuses_direct(at, bytes.len()) {
            return Err(errno::EINVAL);
        }
        if open.timed.swap(false, Ordering::Relaxed) {
            host::time_again(open.file()?).map_err(number_of)?;
        }
        let mut done = 0;
        while done < bytes.len() {
            let at = if at == END { END } else { at + done as u64 };
            match host::write_at(open.file()?, &open.holes, at, &bytes[done..]) {
                Ok(0) => break,
                Ok(written) => done += written,
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                Err(_) if done > 0 => break,
                Err(why) => return Err(number_of(why)),
            }
        }
        Ok(done)
    }

    /// The files whose content comes that are open, on the volume that `volume` is the number of.
    fn coming_on(&self, volume: u64) -> Vec<Arc<coming::Coming>> {
        let open: Vec<_> = self.shelf.files().values().cloned().collect();
        let mut found: Vec<Arc<coming::Coming>> = Vec::new();
        for coming in open.iter().filter_map(|open| open.coming.get()) {
            if coming.volume() == Some(volume) && !found.iter().any(|one| Arc::ptr_eq(one, coming))
            {
                found.push(Arc::clone(coming));
            }
        }
        found
    }

    /// The host's volume of an open file, or of a folder when `open` is 0, is full: has who brings the content
    /// of files there let go of `bytes` of what nobody uses, or as much as there is. Gives the number to ask
    /// [`Folders::room_made`] with, or 0 when there is no such file. [`Folders::on_pieces`] is told when it is
    /// worth to ask.
    pub fn want_room(&self, open: u64, folder: usize, bytes: u64) -> Result<u64, Errno> {
        let volume = match open {
            0 => self.shelf.opener(folder)?.volume()?,
            open => host::volume(self.known(open)?.file()?).map_err(number_of)?,
        };
        let files = self.coming_on(volume);
        Ok(self.shelf.rooms.want(files, bytes))
    }

    /// How much of an open file whose content comes goes at once when its volume is full.
    pub fn spare_of(&self, open: u64) -> Result<u64, Errno> {
        let open = self.known(open)?;
        Ok(open.coming.get().ok_or(errno::EINVAL)?.spare())
    }

    /// Whether the room of that number was made, or `None` as long as that is not known. It is told once.
    pub fn room_made(&self, number: u64) -> Option<bool> {
        self.shelf.rooms.made(number)
    }

    /// Whether the content of an open file comes a piece at a time ([`crate::pieces`]). Of one that does,
    /// nothing is read before [`Folders::ready`] says that it is there. To be asked once, after the file
    /// was opened to be read.
    pub fn comes(&self, open: u64) -> Result<bool, Errno> {
        let open = self.known(open)?;
        let length = open.file()?.metadata().map_err(number_of)?.len();
        let folder = {
            let all = self.shelf.shared.read();
            let all = all.unwrap_or_else(PoisonError::into_inner);
            let shared = all.get(open.folder).and_then(Option::as_ref);
            shared.map(|shared| shared.name.clone()).ok_or(errno::EIO)?
        };
        let connect = self.shelf.connect.get().cloned();
        let news = (Arc::clone(&self.shelf.news), Arc::clone(&self.shelf.rooms));
        let volume = host::volume(open.file()?).ok();
        let opener = &*open.opener;
        let file = (&*open.path, length, volume);
        let coming = coming::Coming::of(opener, connect, &folder, file, news)?;
        Ok(match coming {
            Some(coming) => open.coming.set(coming).is_ok(),
            None => false,
        })
    }

    /// Whether the `length` bytes from `at` of a file whose content comes are there: `Some` with how many
    /// pieces were compared with their list for it, which is done once for each, or `None` when some are
    /// asked for now, and [`Folders::on_pieces`] is told when it is worth to ask again. `asked` is 0 the
    /// first time, and is given back as it was left. What did not come since then is an error.
    pub fn ready(
        &self,
        open: u64,
        at: u64,
        length: u64,
        asked: &mut u64,
    ) -> Result<Option<u64>, Errno> {
        let open = self.known(open)?;
        let coming = open.coming.get().ok_or(errno::EINVAL)?;
        coming.ready(open.file()?, at, length, asked)
    }

    /// Has `tell` called whenever a piece came that was asked for, or did not come, and when some are to
    /// go. Said once.
    pub fn on_pieces(&self, tell: impl Fn(PieceNews) + Send + Sync + 'static) {
        let _ = self.shelf.news.set(Box::new(tell));
    }

    /// Writes the numbers of the next pieces of an open file that are to go into `into`, and gives how many.
    /// Those with [`Folders::UNUSED`] stay when a program has them in its memory.
    pub fn goes(&self, open: u64, into: &mut [u64]) -> Result<usize, Errno> {
        let open = self.known(open)?;
        let coming = open.coming.get().ok_or(errno::EINVAL)?;
        Ok(coming.goes(into))
    }

    /// In a number that [`Folders::goes`] gives.
    pub const UNUSED: u64 = coming::UNUSED;

    /// Whether a piece that was to go is gone: nobody reads it before [`Folders::ready`] says that it is
    /// there.
    pub fn left(&self, open: u64, piece: u64, gone: bool) -> Result<(), Errno> {
        let open = self.known(open)?;
        open.coming.get().ok_or(errno::EINVAL)?.left(piece, gone);
        Ok(())
    }

    /// A program used a piece. `ends` says that it had it in its memory and ended.
    pub fn used(&self, open: u64, piece: u64, ends: bool) -> Result<(), Errno> {
        let open = self.known(open)?;
        open.coming.get().ok_or(errno::EINVAL)?.used(piece, ends);
        Ok(())
    }

    /// The program `number`, which the others beside it know by `seen`, waits for a piece of which
    /// [`Folders::ready`] said [`errno::EAGAIN`]. `how` says that it has a terminal ([`Folders::AT_TERMINAL`]),
    /// and that one of its threads begins to wait or no longer does. Whether the program is to end.
    pub fn waits(
        &self,
        open: u64,
        (number, seen): (u64, u64),
        how: u64,
        name: &[u8],
    ) -> Result<bool, Errno> {
        let open = self.known(open)?;
        let coming = open.coming.get().ok_or(errno::EINVAL)?;
        Ok(coming.waits(number, seen, how, name))
    }

    pub const AT_TERMINAL: u64 = coming::WAITS_AT_TERMINAL;
    pub const BEGINS: u64 = coming::WAITS_BEGINS;
    pub const ENDS: u64 = coming::WAITS_ENDS;
    /// How long a name is at the most.
    pub const NAME: usize = coming::WAITS_NAME;

    /// The host's own open file behind `open`, for what is done with it as memory.
    pub fn with_file<T>(
        &self,
        open: u64,
        call: impl FnOnce(&File) -> io::Result<T>,
    ) -> Result<T, Errno> {
        call(self.known(open)?.file()?).map_err(number_of)
    }

    /// Makes an open file `size` bytes long. A [`DIRECT`] or [`OWN`] one has holes where it grew, which stay
    /// around what is written there, and the disk has the room of what was cut off when this returns:
    /// nobody else makes the file longer before that.
    pub fn resize(&self, open: u64, size: u64) -> Result<(), Errno> {
        let open = self.known(open)?;
        let file = open.file()?;
        let before = match open.own {
            true => Some(file.metadata().map_err(number_of)?),
            false => None,
        };
        (open.opener).change_open(file, &open.path, Change::Length(size))?;
        let Some(before) = before else {
            return Ok(());
        };
        open.holes.resized(before.len(), size);
        if size < before.len() {
            host::cut(file, size);
        }
        if size == 0 {
            host::emptied(file, &open.holes, &before);
        }
        host::keep_holes(file, before.len()).map_err(number_of)
    }

    /// Says that `length` bytes are about to be written at `at`, and nothing of what is before them
    /// from `from` on, where the file has held nothing yet: that part takes no room on the disk.
    /// Nobody else writes after `from` before this returns, and the file may be longer then.
    pub fn skip(&self, open: u64, from: u64, at: u64, length: u64) -> Result<(), Errno> {
        let open = self.known(open)?;
        host::skip(open.file()?, &open.holes, from, at, length).map_err(number_of)
    }

    /// Returns when what was written to an open file, or the names in an open folder, are on
    /// the disk.
    pub fn sync(&self, open: u64) -> Result<(), Errno> {
        let open = self.known(open)?;
        if let Some(disk) = &open.disk {
            return disk.sync().map_err(number_of);
        }
        match &open.file {
            Some(file) => host::sync(file).map_err(number_of),
            None => open.opener.sync(&open.path, open.id),
        }
    }

    /// The smallest piece that an open [`DISK`] is read and written in.
    pub fn sector(&self, open: u64) -> Result<u64, Errno> {
        let open = self.known(open)?;
        open.disk
            .as_ref()
            .map(DiskImage::sector)
            .ok_or(errno::EINVAL)
    }

    /// Makes an empty file or a folder (`kind`) at `path`, where nothing may be yet.
    pub fn make(&self, folder: usize, path: &[u8], kind: u32) -> Result<About, Errno> {
        self.shelf.opener(folder)?.make(name(path)?, kind)
    }

    /// Takes the name at `path` away, which is a file's or an empty folder's (`kind`). Whoever
    /// has the file open keeps it.
    pub fn remove(&self, folder: usize, path: &[u8], kind: u32) -> Result<(), Errno> {
        self.shelf.opener(folder)?.remove(name(path)?, kind)
    }

    /// Gives what is at `from` the name `to`. What had that name before is gone then, unless
    /// `replace` is false: then the call fails.
    pub fn rename(
        &self,
        folder: usize,
        from: &[u8],
        to: &[u8],
        replace: bool,
    ) -> Result<(), Errno> {
        let (from, to) = (name(from)?, name(to)?);
        self.shelf.opener(folder)?.rename(from, to, replace)
    }

    /// Has the guest have the links of `folder` as links from now on, and every name that Linux takes. It has
    /// the host's drives at `drives`, such as `/mnt`, which is where a link leads that names a place on
    /// one. It is said before anything of the folder is looked at.
    pub fn show_links(&self, folder: usize, drives: &[u8]) -> Result<(), Errno> {
        self.shelf.opener(folder)?.show_links(name(drives)?)
    }

    /// Where the link at `path` leads, as the guest is to follow it.
    pub fn link_text(&self, folder: usize, path: &[u8]) -> Result<String, Errno> {
        self.shelf.opener(folder)?.link_text(text(path)?)
    }

    /// Makes a link that leads to `text` at `path`, where nothing may be yet. Nobody looks whether anything is
    /// there.
    pub fn make_link(&self, folder: usize, path: &[u8], text: &[u8]) -> Result<About, Errno> {
        let (path, text) = (name(path)?, name(text)?);
        self.shelf.opener(folder)?.make_link(path, text)
    }

    /// Gives the file at `from` the name `to` as well, which nothing may have yet. Of a link it is the link's.
    pub fn link(&self, folder: usize, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        let (from, to) = (name(from)?, name(to)?);
        self.shelf.opener(folder)?.link(from, to)
    }

    /// Keeps room on the disk for the `length` bytes from `at` on, and makes the file that long
    /// if it is shorter. The file is as long as before when there is not that much room.
    pub fn reserve(&self, open: u64, at: u64, length: u64) -> Result<(), Errno> {
        let open = self.known(open)?;
        open.holes.keeps(at.saturating_add(length));
        (open.opener).change_open(open.file()?, &open.path, Change::Room(at, length))
    }

    /// Keeps room on the disk for what an open file has none for in the `length` bytes from `at`
    /// on, which are within the file. What it holds there is as before. Nobody else may write
    /// there meanwhile: a host without a call for this writes the zeros that a hole reads as.
    pub fn fill(&self, open: u64, at: u64, length: u64) -> Result<(), Errno> {
        let open = self.known(open)?;
        host::fill(open.file()?, &open.holes, at, length).map_err(number_of)
    }

    /// The first part of the `length` bytes from `at` on that has no room on the disk: a hole, or
    /// what is past the end of the file. It is empty, at the end of them, when there is none. A
    /// file system without holes has room for all of a file.
    pub fn hole(&self, open: u64, at: u64, length: u64) -> Result<Range<u64>, Errno> {
        let open = self.known(open)?;
        let file = open.file()?;
        let end = at.checked_add(length).ok_or(errno::EINVAL)?;
        let size = file.metadata().map_err(number_of)?.len();
        let hole = match host::hole(file, at..end.min(size)).map_err(number_of)? {
            Some(hole) if hole.end < size => hole,
            Some(hole) => hole.start..end,
            None => at.max(size).min(end)..end,
        };
        Ok(hole)
    }

    /// Makes the `length` bytes from `at` on zeros and gives the host the room on its disk back.
    /// The file is as long as before. How much comes back at a time is the host's to say: what
    /// is left of it at either end is written over. Returns how much that is on a host that keeps
    /// the room of such an end even once all around it is zeros too, until one call clears the
    /// whole of it: 0 on the others.
    pub fn clear(&self, open: u64, at: u64, length: u64) -> Result<u64, Errno> {
        let open = self.known(open)?;
        host::clear(open.file()?, &open.holes, at, length).map_err(number_of)?;
        Ok(host::CLEARED_AS_ONE)
    }

    /// Sets when the file `id` was last read and changed, each if given. `path` is where it is,
    /// or was: another file may have that name by now, and a file without a name is found when
    /// it is open to be written.
    pub fn set_times(
        &self,
        folder: usize,
        path: &[u8],
        id: u64,
        read: Option<i64>,
        changed: Option<i64>,
    ) -> Result<(), Errno> {
        let change = Change::Times(read, changed);
        let named = (self.shelf.opener(folder)?).change(text(path)?, id, change);
        let writers = self.writers(folder, id);
        match named {
            Ok(()) if !host::NOTES_LATE => return Ok(()),
            Err(why) if writers.is_empty() => return Err(why),
            _ => {}
        }
        // A host may note the last write only when the file it was made through is closed, and
        // would put that over the time set here unless it was set through the same one.
        for open in writers {
            open.opener.change_open(open.file()?, &open.path, change)?;
            open.timed.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Has the host let nobody write the file `id`, or let its owner again. `path` is as for
    /// [`Folders::set_times`].
    pub fn set_read_only(
        &self,
        folder: usize,
        path: &[u8],
        id: u64,
        on: bool,
    ) -> Result<(), Errno> {
        let change = Change::ReadOnly(on);
        let named = (self.shelf.opener(folder)?).change(text(path)?, id, change);
        named.or_else(|why| {
            let writers = self.writers(folder, id);
            let open = writers.first().ok_or(why)?;
            open.opener.change_open(open.file()?, &open.path, change)
        })
    }

    /// Where the file `id` is open to be written.
    fn writers(&self, folder: usize, id: u64) -> Vec<Arc<Open>> {
        (self.shelf.files().values())
            .filter(|open| open.folder == folder && open.written && open.id == id)
            .cloned()
            .collect()
    }

    /// Writes the names of an open folder from number `from` on into `into`, as many as fit,
    /// and returns how many bytes they took: 0 after the last. Each is its id (8 bytes), its
    /// kind and the length of its name (4 bytes each), and the name, and begins at a multiple
    /// of 8. Names are read from the host when `from` is 0.
    ///
    /// Left out is what the guest could not open: a name that is not one, what leads out of
    /// the folder unless links are shown, and what is neither a file, a folder nor a link.
    pub fn list(&self, open: u64, from: u64, into: &mut [u8]) -> Result<usize, Errno> {
        let open = self.known(open)?;
        let mut entries = open.entries.lock().unwrap_or_else(|held| held.into_inner());
        if from == 0 {
            *entries = match &open.file {
                Some(file) => open.opener.entries(file, &open.path, open.drive)?,
                None => open.opener.list(&open.path, open.id)?,
            };
        }
        let mut done = 0;
        for entry in entries.iter().skip(from as usize) {
            let end = done + ENTRY + entry.name.len();
            let next = end.next_multiple_of(8);
            if next > into.len() {
                if done == 0 {
                    return Err(errno::EINVAL);
                }
                break;
            }
            into[done..done + 8].copy_from_slice(&entry.id.to_ne_bytes());
            into[done + 8..done + 12].copy_from_slice(&entry.kind.to_ne_bytes());
            into[done + 12..done + 16].copy_from_slice(&(entry.name.len() as u32).to_ne_bytes());
            into[done + ENTRY..end].copy_from_slice(entry.name.as_bytes());
            into[end..next].fill(0);
            done = next;
        }
        Ok(done)
    }

    /// The size of the disk that `path` of folder `folder` is on, and what is free of it for the
    /// user. The folder that has the drives is on none.
    pub fn space(&self, folder: usize, path: &[u8]) -> Result<(u64, u64), Errno> {
        let opener = self.shelf.opener(folder)?;
        let (total, free) = opener.space(text(path)?)?;
        // What of files goes before a write finds no room is room for the guest. Only that counts which is sure to
        // go: a guest that is told of too much begins with what it cannot end.
        let files = opener.volume().map(|volume| self.coming_on(volume));
        let files = files.unwrap_or_default();
        let spare: u64 = files.iter().map(|coming| coming.spare()).sum();
        Ok((total, (free + spare).min(total)))
    }

    fn known(&self, open: u64) -> Result<Arc<Open>, Errno> {
        // The guest asks about no file it closed: one that is not known went with its folder.
        (self.shelf.files().get(&open).cloned()).ok_or(errno::EIO)
    }
}

/// A path as the guest gives it.
fn text(path: &[u8]) -> Result<&str, Errno> {
    std::str::from_utf8(path).map_err(|_| errno::ENOENT)
}

/// The path of a name that is made, taken away or given.
fn name(path: &[u8]) -> Result<&str, Errno> {
    std::str::from_utf8(path).map_err(|_| errno::EINVAL)
}

/// Whether two files or folders are on the same volume of the host's. What cannot be looked at is on none.
pub fn is_same_volume(one: &Path, other: &Path) -> bool {
    let volume = |path: &Path| {
        let file = host::open(path, host::For::Looking).ok()?;
        host::volume(&file).ok()
    };
    let volume_of_one = volume(one);
    volume_of_one.is_some() && volume_of_one == volume(other)
}

/// Where each drive of the host is that the guest sees at `/` of [`EVERY_DRIVE`] now, by the name
/// it has there.
pub fn every_drive() -> Vec<(String, PathBuf)> {
    host::drives()
}

/// Makes `file` `size` bytes long. Where it grew it has holes on a host whose files may have them,
/// and they stay around what is written there. Nobody else writes there before this returns.
pub fn set_length(file: &File, size: u64) -> io::Result<()> {
    let before = file.metadata()?.len();
    file.set_len(size)?;
    host::keep_holes(file, before)
}

/// A file of the host's programs that takes room only where it is written, on a volume whose files may
/// have holes.
pub struct Sparse {
    file: File,
    holes: host::Holes,
}

impl Sparse {
    /// `file`, open to be read and written, which is `size` bytes long from now on. What it grew by is
    /// holes.
    pub fn of(file: File, size: u64) -> io::Result<Self> {
        let holes = host::Holes::of(false, false);
        let before = file.metadata()?.len();
        if before < size {
            host::skip(&file, &holes, before, size, 0)?;
        }
        if file.metadata()?.len() != size {
            set_length(&file, size)?;
        }
        Ok(Self { file, holes })
    }

    /// Fills `into` with what is at `at`. An error where the file ends before that.
    pub fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < into.len() {
            match host::read_at(&self.file, at + done as u64, &mut into[done..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => done += read,
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                Err(why) => return Err(why),
            }
        }
        Ok(())
    }

    /// Writes all of `bytes` at `at`.
    pub fn write(&self, at: u64, bytes: &[u8]) -> io::Result<()> {
        let mut done = 0;
        while done < bytes.len() {
            match host::write_at(&self.file, &self.holes, at + done as u64, &bytes[done..]) {
                Ok(0) => return Err(io::ErrorKind::StorageFull.into()),
                Ok(written) => done += written,
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                Err(why) => return Err(why),
            }
        }
        Ok(())
    }

    /// Has what was written on the disk.
    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    /// Makes the `length` bytes from `at` on zeros, whose room the host has back. No program may have
    /// them as its memory.
    pub fn clear(&self, at: u64, length: u64) -> io::Result<()> {
        host::clear(&self.file, &self.holes, at, length)
    }

    /// The first part of `range`, which is within the file, that has no room on the disk. `None` when
    /// there is none, or the volume's files have no holes.
    pub fn hole(&self, range: Range<u64>) -> io::Result<Option<Range<u64>>> {
        host::hole(&self.file, range)
    }
}

/// Has `write` write what it holds already to what of `range`, which is within the file, is a hole. That
/// is zeros, but a host may call a hole what it has in its cache alone so far.
#[cfg(not(target_os = "linux"))]
fn fill_holes(
    file: &File,
    range: Range<u64>,
    mut write: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    // A file opened direct takes only memory that begins at a page.
    #[derive(Clone, Copy)]
    #[repr(align(4096))]
    struct Page(#[expect(dead_code, reason = "read as plain bytes")] [u8; 4096]);
    let mut pages: Vec<Page> = Vec::new();
    let mut at = range.start;
    while let Some(hole) = host::hole(file, at..range.end)? {
        pages.resize(16, Page([0; 4096]));
        let room = size_of_val(&pages[..]);
        // SAFETY: the pages are plain bytes, one after the other, and are used by nobody else here.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(pages.as_mut_ptr().cast::<u8>(), room) };
        at = hole.start;
        while at < hole.end {
            let length = (hole.end - at).min(room as u64) as usize;
            let mut got = 0;
            while got < length {
                match host::read_at(file, at + got as u64, &mut bytes[got..length]) {
                    Ok(0) => break,
                    Ok(read) => got += read,
                    Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                    Err(why) => return Err(why),
                }
            }
            bytes[got..length].fill(0);
            write(at, &bytes[..length])?;
            at += length as u64;
        }
    }
    Ok(())
}

/// Has `write` write zeros to all of `range`, at most 64 KiB at a time, from memory that begins at
/// a page: a file opened direct takes no other.
#[cfg(not(target_os = "linux"))]
fn write_zeros(
    range: Range<u64>,
    mut write: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    #[repr(align(4096))]
    struct Zeros([u8; 1 << 16]);
    static ZEROS: Zeros = Zeros([0; 1 << 16]);
    let mut at = range.start;
    while at < range.end {
        let length = (range.end - at).min(ZEROS.0.len() as u64);
        write(at, &ZEROS.0[..length as usize])?;
        at += length;
    }
    Ok(())
}

/// The size in bytes of the host's disk that the folder at `path` is on, and what is free of it for
/// this program.
pub fn disk_space(path: &Path) -> io::Result<(u64, u64)> {
    host::space(path)
}

fn number_of(why: io::Error) -> Errno {
    host::number_of(&why).unwrap_or_else(|| errno_of(why))
}

/// Refuses a name the guest sends that is not one plain name in a folder: empty, `.` or
/// `..`, too long, with a folder separator, a drive or stream separator (`:`), a control
/// character or a character the host's file systems do not take, ending in a dot or a space
/// (which some host file systems drop, so two names would be one file), or a device name the
/// host reserves.
fn check_name(name: &str) -> Result<(), Errno> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(errno::EACCES);
    }
    if name.len() > MAX_NAME {
        return Err(errno::ENAMETOOLONG);
    }
    if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(|c| c.is_control())
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        return Err(errno::EINVAL);
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(errno::EINVAL);
    }
    Ok(())
}

/// The Linux error number for a host error, from what kind of error it is.
fn errno_of(error: io::Error) -> Errno {
    use io::ErrorKind as Kind;
    match error.kind() {
        Kind::NotFound => errno::ENOENT,
        Kind::PermissionDenied => errno::EACCES,
        Kind::AlreadyExists => errno::EEXIST,
        Kind::InvalidInput => errno::EINVAL,
        Kind::NotADirectory => errno::ENOTDIR,
        Kind::IsADirectory => errno::EISDIR,
        Kind::DirectoryNotEmpty => errno::ENOTEMPTY,
        Kind::StorageFull => errno::ENOSPC,
        Kind::ReadOnlyFilesystem => errno::EROFS,
        Kind::ResourceBusy | Kind::ExecutableFileBusy => errno::EBUSY,
        _ => errno::EIO,
    }
}
