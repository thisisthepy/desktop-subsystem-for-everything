//! The files of this computer's own system, as the guest's disk is made of them: their names, how they are, and what they
//! hold, read where they are. Nothing of them is copied, and nothing here writes.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::journal::low;
use crate::parts::each;
use crate::rights::Rights;
use dsw_volume::table::Table;
use dsw_volume::tree::{Contents, Extended, Name, Node, Times, Tree, Which, MOST_OF_EXTENDED, TOP};
use windows_sys::Wdk::Storage::FileSystem::NtQueryEaFile;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_FILES, FILETIME};
use windows_sys::Win32::Security::{
    GetKernelObjectSecurity, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION,
    LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileIdExtdDirectoryInfo, FileIdInfo, FileStandardInfo,
    GetFileInformationByHandleEx, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_READ_EA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_STANDARD_INFO, READ_CONTROL,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;

/// The folders of the system whose files a guest's disk has.
pub use crate::parts::places::FOLDERS;

/// The one with all of the system's parts. Every other file of the system is one of these under another name.
const PARTS: &str = "WinSxS";

/// What in them is this computer's and its users', and no guest is given: the settings, the journals and what was done.
const OF_THIS_COMPUTER: [&str; 16] = [
    r"system32\appmgmt",
    r"system32\catroot2",
    r"system32\config",
    r"system32\logfiles",
    r"system32\winevt",
    r"system32\sru",
    r"system32\spool",
    r"system32\tasks",
    r"system32\wdi",
    r"system32\wbem\repository",
    r"system32\microsoft\protect",
    r"system32\winbiodatabase",
    r"system32\spp\store",
    r"system32\smi\store",
    r"syswow64\config",
    r"winsxs\temp",
];

/// What was found.
pub struct Listed {
    pub tree: Tree,
    /// What was left out, and why.
    pub left_out: Vec<(PathBuf, String)>,
    pub spent: Spent,
}

/// What it took, of all processors together.
#[derive(Debug, Clone, Copy, Default)]
pub struct Spent {
    /// How many folders were read, and how long that took.
    pub folders: u32,
    pub on_folders: Duration,
    /// How many files and folders were opened to be asked of themselves, and how long that took.
    pub opened: u32,
    pub on_opened: Duration,
}

impl Spent {
    fn add(&mut self, other: Spent) {
        self.folders += other.folders;
        self.on_folders += other.on_folders;
        self.opened += other.opened;
        self.on_opened += other.on_opened;
    }
}

/// What is known of the files from before, and where to look again.
pub struct Before<'a> {
    pub table: &'a Table,
    pub look: Look,
}

/// Which folders may have changed.
pub enum Look {
    /// These alone, by their numbers in the table.
    At(HashSet<Which>),
    /// Any. One that has the time it had has the files that it had. Each says its time itself: NTFS writes what the
    /// folder above says of it down only later. Those are read that have folders.
    ByTimes,
}

impl Before<'_> {
    /// Whether the folder `which`, which is at `path` and is now as `node` says, may have others in it than before.
    fn may_differ(&self, which: Which, node: &Node, path: &Path) -> bool {
        match &self.look {
            Look::At(folders) => folders.contains(&which),
            Look::ByTimes => {
                let was = self.table.node(which);
                let mut inside = self.table.in_folder(which);
                if was.id != node.id || inside.any(|(_, one)| self.table.node(one).is_folder) {
                    return true;
                }
                let now = open(path, FILE_READ_ATTRIBUTES).and_then(|folder| own_times(&folder));
                now.map_or(true, |now| moments(&was.times) != moments(&now))
            }
        }
    }
}

/// Whether nothing of a file changed between two looks, but when it was last read.
fn same(one: &Node, other: &Node) -> bool {
    (one.id, one.is_folder, one.len) == (other.id, other.is_folder, other.len)
        && moments(&one.times) == moments(&other.times)
}

/// Those that say whether something changed.
fn moments(times: &Times) -> [u64; 3] {
    [times.made, times.written, times.changed]
}

fn times(told: &FILE_BASIC_INFO) -> Times {
    Times {
        made: told.CreationTime as u64,
        written: told.LastWriteTime as u64,
        changed: told.ChangeTime as u64,
        read: told.LastAccessTime as u64,
    }
}

/// The times of `file` as it says them itself.
fn own_times(file: &File) -> io::Result<Times> {
    ask(file, FileBasicInfo).map(|told| times(&told))
}

/// The time now, as files have it.
fn now() -> u64 {
    let mut now = FILETIME::default();
    // SAFETY: there is room for the answer.
    unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
    u64::from(now.dwHighDateTime) << 32 | u64::from(now.dwLowDateTime)
}

/// `times` as a later look may go by them. The clock that files have theirs from goes on in steps, so one that changed just
/// `now` may change again and keep its time. It is told as a moment older than that, which it will never say of itself.
fn settled(times: Times, now: u64) -> Times {
    /// Twice the longest step, which is 1/64 of a second.
    const STEPS: u64 = 2 * 156_250;
    let is_new = now.saturating_sub(times.changed) < STEPS;
    Times {
        changed: times.changed - u64::from(is_new && times.changed > 0),
        ..times
    }
}

/// One that is in a folder.
struct Seen {
    name: String,
    /// Its `id` is the same for each name of a file.
    node: Node,
    /// Which one it was before.
    was: Option<Which>,
}

fn open(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn ask<T: Default>(file: &File, what: FILE_INFO_BY_HANDLE_CLASS) -> io::Result<T> {
    let mut told = T::default();
    // SAFETY: the handle is open as long as `file` is, and the room is as long as said.
    let done = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            what,
            (&raw mut told).cast(),
            size_of::<T>() as u32,
        )
    };
    match done {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(told),
    }
}

/// Who may do what with `file`.
fn rights(file: &File) -> io::Result<Vec<u8>> {
    const WHAT: u32 = OWNER_SECURITY_INFORMATION
        | GROUP_SECURITY_INFORMATION
        | DACL_SECURITY_INFORMATION
        | LABEL_SECURITY_INFORMATION;
    // Most are shorter. The words are for their place alone.
    let mut room = vec![0u32; 256];
    loop {
        let len = (room.len() * 4) as u32;
        let mut needed = 0;
        // SAFETY: the handle is open, and there is as much room as said.
        let done = unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                WHAT,
                room.as_mut_ptr().cast::<c_void>(),
                len,
                &mut needed,
            )
        };
        if done != 0 {
            let bytes: Vec<u8> = room.iter().flat_map(|word| word.to_le_bytes()).collect();
            return Ok(bytes[..len_of_rights(&bytes)].to_vec());
        }
        let why = io::Error::last_os_error();
        if why.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed <= len {
            return Err(why);
        }
        room.resize(needed.div_ceil(4) as usize, 0);
    }
}

/// What Windows wrote at a file when it installed it: which of its lists says who signed it. The kernel looks there first,
/// and finds the signature or does not. Without it, it reads the lists one after the other, all 250 MiB of them.
const WHERE_SIGNED: &str = "$CI.CATALOGHINT";

/// Where it is said who signed `file`, if anywhere. Nothing else that somebody wrote at it is asked for.
fn where_signed(file: &File) -> Option<Extended> {
    /// Behind how far the next one is: its marks, how long its name and its value are, and these.
    const HEAD: usize = 8;
    let len = WHERE_SIGNED.len();
    let mut asked = [0u32; 8];
    // SAFETY: every bit pattern is a byte, and the words have no others.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(asked.as_mut_ptr().cast::<u8>(), size_of_val(&asked))
    };
    bytes[4] = len as u8;
    bytes[5..5 + len].copy_from_slice(WHERE_SIGNED.as_bytes());
    let mut room = [0u32; (MOST_OF_EXTENDED + 16) / 4];
    let mut told = Default::default();
    // SAFETY: the handle is open, and each room is as long as said.
    let status = unsafe {
        NtQueryEaFile(
            file.as_raw_handle(),
            &mut told,
            room.as_mut_ptr().cast(),
            size_of_val(&room) as u32,
            true,
            asked.as_ptr().cast(),
            // Up to the zero behind the name.
            (5 + len + 1) as u32,
            std::ptr::null(),
            true,
        )
    };
    // Most files that have none say so by that.
    if status != 0 {
        return None;
    }
    let room: Vec<u8> = room.iter().flat_map(|word| word.to_le_bytes()).collect();
    let (name, value) = (usize::from(room[5]), u16::from_le_bytes([room[6], room[7]]));
    let from = HEAD + name + 1;
    let value = room.get(from..from + usize::from(value))?.to_vec();
    (!value.is_empty()).then(|| Extended {
        name: WHERE_SIGNED.to_owned(),
        value,
    })
}

/// How long the rights at the beginning of `bytes` are, whose parts are named by where they are in it.
fn len_of_rights(bytes: &[u8]) -> usize {
    let at = |place: usize| u32::from_le_bytes([0, 1, 2, 3].map(|index| bytes[place + index]));
    let mut end = 20;
    for place in [4, 8] {
        let owner = at(place) as usize;
        if owner != 0 {
            end = end.max(owner + 8 + usize::from(bytes[owner + 1]) * 4);
        }
    }
    for place in [12, 16] {
        let list = at(place) as usize;
        if list != 0 {
            let len = u16::from_le_bytes([bytes[list + 2], bytes[list + 3]]);
            end = end.max(list + usize::from(len));
        }
    }
    end
}

/// The number of the file, by which NTFS tells it from others.
pub fn id(file: &File) -> io::Result<u64> {
    let id: FILE_ID_INFO = ask(file, FileIdInfo)?;
    Ok(low(&id.FileId.Identifier))
}

/// The number of the disk that `file` is on.
pub fn disk_of(file: &File) -> io::Result<u64> {
    let id: FILE_ID_INFO = ask(file, FileIdInfo)?;
    Ok(id.VolumeSerialNumber)
}

/// What was met so far.
#[derive(Default)]
struct Known {
    /// The rights, each once.
    rights: Mutex<HashMap<Vec<u8>, u32>>,
    /// Where files say that it is told who signed them, each once.
    extended: Mutex<HashMap<Extended, u32>>,
    /// The files, by their numbers: one that has several names is opened once.
    files: Mutex<HashMap<u64, Node>>,
}

fn held<T>(all: &Mutex<T>) -> MutexGuard<'_, T> {
    all.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the file at `path` is, with who may do what with it, which no list of a folder says.
fn node(path: &Path, known: &Known) -> io::Result<Node> {
    let file = open(path, FILE_READ_ATTRIBUTES | FILE_READ_EA | READ_CONTROL)?;
    let told: FILE_BASIC_INFO = ask(&file, FileBasicInfo)?;
    let len: FILE_STANDARD_INFO = ask(&file, FileStandardInfo)?;
    let (id, rights) = (id(&file)?, rights(&file)?);
    let is_folder = told.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let extended = (!is_folder).then(|| where_signed(&file)).flatten();
    let extended = extended.map(|one| {
        let mut all = held(&known.extended);
        let next = all.len() as u32;
        *all.entry(one).or_insert(next)
    });
    let mut all = held(&known.rights);
    let next = all.len() as u32;
    Ok(Node {
        is_folder,
        len: if is_folder { 0 } else { len.EndOfFile as u64 },
        attributes: told.FileAttributes,
        times: times(&told),
        rights: *all.entry(rights).or_insert(next),
        extended,
        id,
    })
}

/// The times of the folder at `path` before anything in it was read, and the names in it, with how each file is as far as the folder says it: not its rights. For a file with
/// more names the folder may say how it once was.
///
/// Short names of the DOS kind are not asked for: NTFS looks up each by itself, which took 160 seconds for the 37,000 names
/// of one folder of the system's, and without them it is 50 milliseconds.
fn names(path: &Path) -> io::Result<(Times, Vec<(String, Node)>)> {
    let folder = open(path, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)?;
    let times = settled(own_times(&folder)?, now());
    let mut room = vec![0u64; 8 << 10];
    let mut all = Vec::new();
    loop {
        let len = room.len() * 8;
        // SAFETY: the handle is open, and there is as much room as said.
        let done = unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                FileIdExtdDirectoryInfo,
                room.as_mut_ptr().cast(),
                len as u32,
            )
        };
        if done == 0 {
            let why = io::Error::last_os_error();
            return match why.raw_os_error() {
                Some(code) if code == ERROR_NO_MORE_FILES as i32 => Ok((times, all)),
                _ => Err(why),
            };
        }
        let mut at = 0;
        loop {
            // SAFETY: Windows put an entry there, whose name is behind it, and each is at a multiple of 8.
            let (next, node, name) = unsafe {
                let entry = room
                    .as_ptr()
                    .cast::<u8>()
                    .add(at)
                    .cast::<FILE_ID_EXTD_DIR_INFO>();
                let units = std::slice::from_raw_parts(
                    (&raw const (*entry).FileName).cast::<u16>(),
                    (*entry).FileNameLength as usize / 2,
                );
                let name = String::from_utf16(units);
                let is_folder = (*entry).FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                let node = Node {
                    is_folder,
                    len: if is_folder {
                        0
                    } else {
                        (*entry).EndOfFile as u64
                    },
                    attributes: (*entry).FileAttributes,
                    times: Times {
                        made: (*entry).CreationTime as u64,
                        written: (*entry).LastWriteTime as u64,
                        changed: (*entry).ChangeTime as u64,
                        read: (*entry).LastAccessTime as u64,
                    },
                    rights: 0,
                    extended: None,
                    id: low(&(*entry).FileId.Identifier),
                };
                ((*entry).NextEntryOffset, node, name)
            };
            match name {
                Ok(name) if matches!(&*name, "." | "..") => {}
                Ok(name) => all.push((name, node)),
                Err(_) => return Err(io::Error::other("a name in it is no text")),
            }
            if next == 0 {
                break;
            }
            at += next as usize;
        }
    }
}

/// A folder that is still to be looked into: which one it is, where it is below the system's, and which one it was.
struct Waiting {
    which: Which,
    below: PathBuf,
    was: Option<Which>,
}

/// What a folder has, and what of it was left out.
#[derive(Default)]
struct Found {
    /// Its own times, where it was read.
    times: Option<Times>,
    seen: Vec<Seen>,
    left_out: Vec<(PathBuf, String)>,
    spent: Spent,
}

fn look(system: &Path, below: &Path, known: &Known, before: Option<&Before<'_>>) -> Found {
    let mut found = Found::default();
    let begun = Instant::now();
    let all = names(&system.join(below));
    found.spent.on_folders = begun.elapsed();
    found.spent.folders = 1;
    let all = match all {
        Ok((times, all)) => {
            found.times = Some(times);
            all
        }
        Err(why) => {
            found.left_out.push((below.to_owned(), why.to_string()));
            return found;
        }
    };
    for (name, told) in all {
        let path = below.join(&name);
        let small = path.to_string_lossy().to_lowercase();
        if OF_THIS_COMPUTER.contains(&&*small) {
            let why = "it is this computer's own".to_owned();
            found.left_out.push((path, why));
            continue;
        }
        // A link of any kind, or a file that is not there until somebody reads it.
        if told.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            found.left_out.push((path, "it leads elsewhere".to_owned()));
            continue;
        }
        let was = before.and_then(|it| it.table.by_id(told.id));
        let old = was.and_then(|was| Some(before?.table.node(was)));
        if let Some(node) = old.filter(|old| same(old, &told)) {
            found.seen.push(Seen { name, node, was });
            continue;
        }
        let other_name = held(&known.files).get(&told.id).cloned();
        let node = other_name.map(Ok).unwrap_or_else(|| {
            let begun = Instant::now();
            let node = node(&system.join(&path), known);
            found.spent.on_opened += begun.elapsed();
            found.spent.opened += 1;
            node
        });
        match node {
            Ok(node) => {
                if !node.is_folder {
                    held(&known.files).insert(node.id, node.clone());
                }
                found.seen.push(Seen { name, node, was });
            }
            Err(why) => found.left_out.push((path, why.to_string())),
        }
    }
    found
}

/// What the folder `which` had, by the table.
fn from_before(before: &Before<'_>, which: Which) -> Found {
    let all = before.table.in_folder(which);
    let seen = all.map(|(name, one)| Seen {
        name,
        node: before.table.node(one),
        was: Some(one),
    });
    // What the disk was given is not this computer's system's, and is given anew. Of a file that is one of its own there
    // the number is the part's, which has it first.
    let is_systems = |one: &Seen| one.was.is_some() && one.was == before.table.by_id(one.node.id);
    let seen = seen.filter(is_systems);
    Found {
        seen: seen.collect(),
        ..Found::default()
    }
}

/// The disk's files: a folder `Windows`, and in it those of `folders` in the folder `system`, with all that is below them.
/// What did not change since `before` is taken from there.
pub fn list(system: &Path, folders: &[&str], before: Option<&Before<'_>>) -> io::Result<Listed> {
    const SYSTEM: Which = 1;
    const NAME: &str = "Windows";
    let known = Known::default();
    if let Some(before) = before {
        // The files from there name their rights by the numbers there.
        let all = before.table.all_rights().into_iter().zip(0..);
        held(&known.rights).extend(all);
        let all = before.table.all_extended().into_iter().zip(0..);
        held(&known.extended).extend(all);
    }
    let was = |folder: Option<Which>, name: &str| {
        let mut all = before?.table.in_folder(folder?);
        all.find(|(one, _)| one == name).map(|(_, which)| which)
    };
    let mut tree = Tree::default();
    let top = node(system, &known)?;
    let system_was = was(Some(TOP), NAME);
    // The disk's own top folder is as the system's here. A guest's disk is no drive of this computer.
    let own = Node {
        id: 0,
        ..top.clone()
    };
    tree.nodes.extend([own, top]);
    tree.names.push(Name {
        folder: TOP,
        of: SYSTEM,
        name: NAME.to_owned(),
    });
    let mut waiting = Vec::new();
    for folder in folders {
        let which = tree.nodes.len() as Which;
        waiting.push(Waiting {
            which,
            below: folder.into(),
            was: was(system_was, folder),
        });
        tree.names.push(Name {
            folder: SYSTEM,
            of: which,
            name: (*folder).to_owned(),
        });
        tree.nodes.push(node(&system.join(folder), &known)?);
    }
    let (mut left_out, mut spent) = (Vec::new(), Spent::default());
    let mut files: HashMap<u64, Which> = HashMap::new();
    let processors = std::thread::available_parallelism().map_or(1, |count| count.get());
    while !waiting.is_empty() {
        let next = AtomicUsize::new(0);
        let found: Vec<Mutex<Found>> = waiting.iter().map(|_| Mutex::default()).collect();
        let work = || loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(one) = waiting.get(index) else {
                break;
            };
            let node = &tree.nodes[one.which as usize];
            let as_before = before.zip(one.was);
            let path = system.join(&one.below);
            let as_before = as_before.filter(|(before, was)| !before.may_differ(*was, node, &path));
            *held(&found[index]) = match as_before {
                Some((before, was)) => from_before(before, was),
                None => look(system, &one.below, &known, before),
            };
        };
        // The threads are worth it only for more than a few.
        std::thread::scope(|threads| {
            for _ in 1..processors.min(waiting.len() / 8) {
                threads.spawn(work);
            }
            work();
        });
        let mut below = Vec::new();
        for (folder, found) in waiting.iter().zip(found) {
            let found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
            left_out.extend(found.left_out);
            spent.add(found.spent);
            if let Some(times) = found.times {
                tree.nodes[folder.which as usize].times = times;
            }
            for one in found.seen {
                let next = tree.nodes.len() as Which;
                let of = match one.node.is_folder {
                    true => next,
                    // Another name of a file that was seen.
                    false => *files.entry(one.node.id).or_insert(next),
                };
                if of == next {
                    if one.node.is_folder {
                        below.push(Waiting {
                            which: next,
                            below: folder.below.join(&one.name),
                            was: one.was,
                        });
                    }
                    tree.nodes.push(one.node);
                }
                tree.names.push(Name {
                    folder: folder.which,
                    of,
                    name: one.name,
                });
            }
        }
        waiting = below;
    }
    if folders.contains(&PARTS) {
        keep_systems(&mut tree, system, &packages(system)?, &mut left_out);
    }
    let extended = known.extended.into_inner();
    let extended = extended.unwrap_or_else(PoisonError::into_inner);
    let mut extended: Vec<(Extended, u32)> = extended.into_iter().collect();
    extended.sort_by_key(|(_, number)| *number);
    tree.extended = extended.into_iter().map(|(one, _)| one).collect();
    let rights = known.rights.into_inner();
    let rights = rights.unwrap_or_else(PoisonError::into_inner);
    let mut rights: Vec<(Vec<u8>, u32)> = rights.into_iter().collect();
    rights.sort_by_key(|(_, number)| *number);
    // No account of this computer is one of the guest's.
    let without_accounts = |one: Vec<u8>| match Rights::read(&one) {
        Some(read) if read.clone().without_accounts() != read => read.without_accounts().bytes(),
        _ => one,
    };
    let rights = rights.into_iter().map(|(one, _)| one);
    tree.rights = rights.map(without_accounts).collect();
    Ok(Listed {
        tree,
        left_out,
        spent,
    })
}

/// The names of the system's packages, in small letters. Each has a file by its name among those that say who signed what.
fn packages(system: &Path) -> io::Result<HashSet<String>> {
    let all = match std::fs::read_dir(system.join("servicing").join("Packages")) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        all => all?,
    };
    all.map(|one| Ok(stem(&one?.file_name().to_string_lossy())))
        .collect()
}

/// A file's name without what is behind the last point, in small letters.
fn stem(name: &str) -> String {
    let name = name.to_lowercase();
    name.rsplit_once('.')
        .map_or(&*name, |(stem, _)| stem)
        .to_owned()
}

/// Leaves in `tree` what is the system's own, and nothing that somebody installed on this computer: drivers of other makers
/// with who signed them, their libraries, fonts, and what was written down here.
///
/// The system's files are those of its parts, by another name or as a copy that holds the same, and the lists of who
/// signed what that its packages have. Of a copy the guest gets the part's own file. A folder goes with the last of its
/// files.
fn keep_systems(
    tree: &mut Tree,
    system: &Path,
    packages: &HashSet<String>,
    left_out: &mut Vec<(PathBuf, String)>,
) {
    const LISTS: &str = "catroot";
    let count = tree.nodes.len();
    let (mut is_parts, mut has_lists) = (vec![false; count], vec![false; count]);
    let mut copies: HashMap<(String, u64), Vec<Which>> = HashMap::new();
    // Below the folder of the system.
    let mut paths = vec![PathBuf::new(); count];
    let mut first_name = vec![PathBuf::new(); count];
    // A folder is told of before what is in it.
    for one in &tree.names {
        let (folder, of) = (one.folder as usize, one.of as usize);
        let node = &tree.nodes[of];
        if node.is_folder && one.folder != TOP {
            paths[of] = paths[folder].join(&one.name);
        }
        if node.is_folder {
            is_parts[of] = is_parts[folder] || one.name == PARTS;
            has_lists[of] = has_lists[folder] || one.name.eq_ignore_ascii_case(LISTS);
        } else if is_parts[folder] && paths[folder] != Path::new(PARTS) {
            // What is beside the parts is what the installer wrote down of its work here.
            is_parts[of] = true;
            first_name[of] = paths[folder].join(&one.name);
            let same = copies.entry((one.name.to_lowercase(), node.len));
            same.or_default().push(one.of);
        }
    }
    // One that is no part's by its number may be a copy, or hold what this computer's user wrote into it.
    let mut asked = Vec::new();
    for (index, one) in tree.names.iter().enumerate() {
        let (folder, of) = (one.folder as usize, one.of as usize);
        let node = &tree.nodes[of];
        if node.is_folder || is_parts[of] || has_lists[folder] {
            continue;
        }
        if let Some(same) = copies.get(&(one.name.to_lowercase(), node.len)) {
            asked.push((index, paths[folder].join(&one.name), same));
        }
    }
    let found = each(&asked, |(index, path, same)| {
        // One that cannot be read is none of the system's to the guest.
        let Ok(own) = std::fs::read(system.join(path)) else {
            return Ok(None);
        };
        let mut same = same.iter().copied();
        let same = same.find(|one| {
            let part = std::fs::read(system.join(&first_name[*one as usize]));
            part.is_ok_and(|part| part == own)
        });
        Ok(same.map(|same| (*index, same)))
    });
    for (index, same) in found.unwrap_or_default().into_iter().flatten() {
        tree.names[index].of = same;
    }
    let mut had = vec![false; count];
    let mut has = vec![false; count];
    let mut above = vec![TOP; count];
    let is_kept: Vec<bool> = (tree.names.iter())
        .map(|one| {
            let (folder, of) = (one.folder as usize, one.of as usize);
            had[folder] = true;
            let node = &tree.nodes[of];
            let is_kept = node.is_folder
                || is_parts[of]
                || has_lists[folder] && packages.contains(&stem(&one.name));
            if node.is_folder {
                above[of] = one.folder;
            } else {
                has[folder] |= is_kept;
            }
            is_kept
        })
        .collect();
    // One is behind the folder that it is in, so from the last on each is done when its turn comes.
    for of in (1..count).rev().filter(|of| tree.nodes[*of].is_folder) {
        // One that is empty here is empty there.
        has[of] |= !had[of];
        has[above[of] as usize] |= has[of];
    }
    let names = std::mem::take(&mut tree.names).into_iter().zip(is_kept);
    let mut out = 0;
    tree.names = names
        .filter(|(one, is_kept)| {
            let of = one.of as usize;
            // The folders that were asked for are there in any case.
            let is_first = above[one.folder as usize] == TOP;
            let is_kept = match tree.nodes[of].is_folder {
                true => has[of] || is_first,
                false => *is_kept,
            };
            out += usize::from(!is_kept);
            is_kept
        })
        .map(|(one, _)| one)
        .collect();
    if out > 0 {
        let why = format!("{out} files and folders are none of the system's own");
        left_out.push((PathBuf::new(), why));
    }
    let mut is_named = vec![false; count];
    is_named[TOP as usize] = true;
    for one in &tree.names {
        is_named[one.of as usize] = is_named[one.folder as usize];
    }
    tree.names.retain(|one| is_named[one.of as usize]);
    let mut next = 0;
    let numbers: Vec<Which> = (is_named.iter())
        .map(|is_named| {
            let number = next;
            next += Which::from(*is_named);
            number
        })
        .collect();
    let mut index = 0;
    tree.nodes.retain(|_| {
        index += 1;
        is_named[index - 1]
    });
    for one in &mut tree.names {
        one.folder = numbers[one.folder as usize];
        one.of = numbers[one.of as usize];
    }
}

/// What the user is told when this computer's system put another file in the place of one that the guest did not read yet.
pub const CHANGED: &str =
    "Windows on this computer was updated: close the apps of DSW and open them again";

/// What those files hold. A file that was read once stays open, so that it is the same one until the end, also when this
/// computer's system puts another in its place.
pub struct Held {
    system: PathBuf,
    /// Where the files are that the disk was given ([`crate::given`]).
    given: PathBuf,
    open: Mutex<HashMap<Which, Arc<File>>>,
}

/// An error that says that a file is not the one that was looked for.
fn another(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn is_another(why: &io::Error) -> bool {
    why.kind() == io::ErrorKind::InvalidData
}

/// What cannot be read of the files in `table`, each with why: every one is opened, and none is left open.
#[cfg(test)]
pub(crate) fn unread(table: &Table, system: &Path, given: &Path) -> Vec<String> {
    let files = (0..table.count()).filter(|one| !table.node(*one).is_folder);
    let files: Vec<Which> = files.collect();
    let wrong = each(&files, |one| {
        let held = Held::new(system.to_owned(), given.to_owned());
        Ok(held.file(table, *one).err().map(|why| why.to_string()))
    });
    wrong.unwrap().into_iter().flatten().collect()
}

impl Held {
    /// Those of the folder `system`, and those that the disk was given, below `given`.
    pub fn new(system: PathBuf, given: PathBuf) -> Held {
        Held {
            system,
            given,
            open: Mutex::default(),
        }
    }

    fn file(&self, table: &Table, file: Which) -> io::Result<Arc<File>> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = open.get(&file) {
            return Ok(known.clone());
        }
        let known = table.node(file);
        let found = Arc::new(match known.id {
            0 => {
                let path = table.path(file);
                Self::the_same(&known, &path, &self.given.join(&path))?
            }
            _ => self.by_any_name(table, file, &known)?,
        });
        open.insert(file, found.clone());
        Ok(found)
    }

    /// The system's file that is `known`, by the first of its names that is its name on this computer too. Not all are:
    /// where a file of the system's may be changed, the guest has the part's own under that name, and this computer
    /// perhaps another one. One that is a file of its own there holds what the part's does, which has the same number.
    fn by_any_name(&self, table: &Table, file: Which, known: &Node) -> io::Result<File> {
        let file = table.by_id(known.id).unwrap_or(file);
        let mut wrong: Vec<io::Error> = Vec::new();
        for (folder, name) in table.names_of(file) {
            let path = format!(r"{}\{name}", table.path(folder));
            let below = path.split_once('\\').map_or("", |(_, below)| below);
            match Self::the_same(known, below, &self.system.join(below)) {
                Ok(found) => return Ok(found),
                Err(why) => wrong.push(why),
            }
        }
        // It may be there still, and only not to be opened now.
        let is_gone =
            |why: &io::Error| matches!(why.kind(), io::ErrorKind::NotFound) || is_another(why);
        let kind = wrong.iter().find(|why| !is_gone(why)).map(io::Error::kind);
        let all: Vec<_> = wrong.iter().map(io::Error::to_string).collect();
        let all = all.join("; ");
        Err(match kind {
            Some(kind) => io::Error::new(kind, all),
            None => io::Error::other(format!("{all}: {CHANGED}")),
        })
    }

    /// The file at `path`, which is called `below`, if it is the one that is `known`.
    fn the_same(known: &Node, below: &str, path: &Path) -> io::Result<File> {
        let failed = |why: io::Error| io::Error::new(why.kind(), format!("{below}: {why}"));
        // Whoever writes to it would change the guest's file.
        let found = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(path)
            .map_err(failed)?;
        let times: FILE_BASIC_INFO = ask(&found, FileBasicInfo).map_err(failed)?;
        let len = found.metadata().map_err(failed)?.len();
        let id = match known.id {
            0 => 0,
            _ => id(&found).map_err(failed)?,
        };
        let written = times.LastWriteTime as u64;
        let differ: Vec<String> = [
            ("number", known.id, id),
            ("length", known.len, len),
            ("time it was written", known.times.written, written),
        ]
        .into_iter()
        .filter(|(_, was, is)| was != is)
        .map(|(what, was, is)| format!("its {what} is {is:#x} and was {was:#x}"))
        .collect();
        if !differ.is_empty() {
            return Err(another(format!(
                "{below} is another file than the disk was made with: {}",
                differ.join(", ")
            )));
        }
        Ok(found)
    }
}

impl Contents for Held {
    fn read(&self, table: &Table, file: Which, at: u64, into: &mut [u8]) -> io::Result<()> {
        let file = self.file(table, file)?;
        let mut done = 0;
        while done < into.len() {
            match file.seek_read(&mut into[done..], at + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                count => done += count,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsw_volume::table::Form;
    use std::fs;

    const FOLDERS: [&str; 2] = ["System32", "WinSxS"];

    fn form() -> Form {
        Form {
            sectors: 1 << 20,
            before: 0,
            serial: 1,
            name: String::new(),
            letters: (0..=u16::MAX).collect(),
            made: 0,
        }
    }

    /// Every path with how long its file is, and which one it is.
    fn paths(table: &Table) -> Vec<(String, u64, u64)> {
        let mut all = Vec::new();
        let mut waiting = vec![(TOP, String::new())];
        while let Some((folder, path)) = waiting.pop() {
            for (name, which) in table.in_folder(folder) {
                let (path, node) = (format!("{path}\\{name}"), table.node(which));
                if node.is_folder {
                    waiting.push((which, path.clone()));
                }
                all.push((path, node.len, node.id));
            }
        }
        all.sort();
        all
    }

    #[test]
    fn w_fr8_what_somebody_installed_on_this_computer_is_not_the_guests() {
        let system = std::env::temp_dir().join(format!("dsw-installed-{}", std::process::id()));
        for (path, holds) in [
            ("WinSxS/part/a.dll", "library"),
            ("WinSxS/part/b.xml", "words"),
            ("WinSxS/device/device.inf", "device"),
            ("servicing/Packages/Own~1.mum", ""),
            // A copy that may be changed, and one that was.
            ("System32/b.xml", "words"),
            ("System32/drivers/etc/b.xml", "sworn"),
            ("WinSxS/poqexec.log", "of here"),
            ("System32/other/b.xml", "others"),
            ("System32/nvidia.dll", "of another maker"),
            ("System32/CatRoot/{1}/Own~1.cat", "signed"),
            ("System32/CatRoot/{1}/oem1.cat", "signed"),
            ("System32/DriverStore/device.inf_1/device.PNF", "of here"),
            ("System32/DriverStore/oem.inf_2/oem.inf", "oem"),
        ] {
            let path = system.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, holds).unwrap();
        }
        fs::create_dir_all(system.join("System32/empty")).unwrap();
        for (from, to) in [
            ("WinSxS/part/a.dll", "System32/A.dll"),
            (
                "WinSxS/device/device.inf",
                "System32/DriverStore/device.inf_1/device.inf",
            ),
        ] {
            fs::hard_link(system.join(from), system.join(to)).unwrap();
        }
        let listed = list(&system, &FOLDERS, None).unwrap();
        let table = Table::new(listed.tree, form()).unwrap();
        let all = paths(&table);
        let all: Vec<_> = (all.iter())
            .filter_map(|(path, ..)| path.strip_prefix(r"\Windows\System32\"))
            .collect();
        assert_eq!(
            all,
            [
                "A.dll",
                "CatRoot",
                r"CatRoot\{1}",
                r"CatRoot\{1}\Own~1.cat",
                "DriverStore",
                r"DriverStore\device.inf_1",
                r"DriverStore\device.inf_1\device.inf",
                "b.xml",
                "empty",
            ]
        );
        // The copy is the part's own file, which nobody here can have changed.
        let which = |path: &str| table.find(path).map(|one| table.node(one).id);
        let copy = which(r"Windows\System32\b.xml");
        assert!(copy.is_some() && copy == which(r"Windows\WinSxS\part\b.xml"));
        assert_eq!(which(r"Windows\WinSxS\poqexec.log"), None);
        // This computer's file of that name is another one, and the guest's is read all the same.
        assert_eq!(unread(&table, &system, Path::new("")), [""; 0]);
        let copy = table.find(r"Windows\System32\b.xml").unwrap();
        let read = || {
            let held = Held::new(system.clone(), PathBuf::new());
            let mut read = [0; 5];
            held.read(&table, copy, 0, &mut read).map(|()| read)
        };
        assert_eq!(&read().unwrap(), b"words");
        // One that somebody writes to cannot be read now, which is not that the system was updated.
        let part = system.join("WinSxS/part/b.xml");
        let writes = OpenOptions::new().append(true).open(&part).unwrap();
        let why = read().unwrap_err().to_string();
        assert!(!why.contains(CHANGED), "{why}");
        drop(writes);
        fs::write(part, "longer words").unwrap();
        let why = read().unwrap_err().to_string();
        assert!(why.contains("its length is 0xc and was 0x5"), "{why}");
        assert!(why.contains(CHANGED), "{why}");
        fs::remove_dir_all(system).unwrap();
    }

    #[test]
    fn w_fr8_the_files_are_listed_once_and_what_is_this_computers_is_not() {
        let system = std::env::temp_dir().join(format!("dsw-listed-{}", std::process::id()));
        fs::create_dir_all(system.join("System32/config")).unwrap();
        fs::create_dir_all(system.join("WinSxS/part/below")).unwrap();
        fs::write(system.join("System32/config/SYSTEM"), "of this computer").unwrap();
        fs::write(system.join("WinSxS/part/a.dll"), "library").unwrap();
        fs::write(system.join("WinSxS/part/below/b.dll"), "other").unwrap();
        fs::hard_link(
            system.join("WinSxS/part/a.dll"),
            system.join("System32/A.dll"),
        )
        .unwrap();
        let listed = list(&system, &FOLDERS, None).unwrap();
        // The top, the system, its two folders, the part with another in it, and two files.
        assert_eq!(listed.tree.nodes.len(), 8);
        let mut names: Vec<_> = listed.tree.names.iter().map(|one| &*one.name).collect();
        names.sort();
        assert_eq!(
            names,
            ["A.dll", "System32", "WinSxS", "Windows", "a.dll", "b.dll", "below", "part"]
        );
        let left: Vec<_> = listed.left_out.iter().map(|(path, _)| path).collect();
        assert_eq!(left, [Path::new(r"System32\config")]);
        // Each of the four folders was read, and each file and folder opened once.
        assert_eq!((listed.spent.folders, listed.spent.opened), (4, 4));
        let table = Table::new(listed.tree, form()).unwrap();
        let library = (0..table.count()).find(|one| table.node(*one).len == 7);
        let mut read = [0; 4];
        let held = Held::new(system.clone(), PathBuf::new());
        held.read(&table, library.unwrap(), 3, &mut read).unwrap();
        assert_eq!(&read, b"rary");
        drop(held);

        // A new file, one that holds something else, and one that is gone.
        let known = paths(&table);
        fs::write(system.join("WinSxS/part/below/c.dll"), "new").unwrap();
        fs::write(system.join("WinSxS/part/below/b.dll"), "changed").unwrap();
        fs::remove_file(system.join("System32/A.dll")).unwrap();
        let which = |name: &str| (0..table.count()).find(|one| table.path(*one).ends_with(name));
        let folders = [which("below").unwrap(), which("System32").unwrap()];
        for look in [Look::ByTimes, Look::At(folders.into())] {
            let is_told = matches!(look, Look::At(_));
            let before = Before {
                table: &table,
                look,
            };
            let again = list(&system, &FOLDERS, Some(&before)).unwrap();
            if is_told {
                assert_eq!(again.spent.folders, 2);
            }
            let file = Table::file(again.tree, form(), Some(&table)).unwrap();
            let now = Table::open(Arc::new(file)).unwrap();
            // By another list of all, it is the same.
            let whole = list(&system, &FOLDERS, None).unwrap();
            let whole = Table::new(whole.tree, form()).unwrap();
            assert_eq!(paths(&now), paths(&whole));
            assert_ne!(paths(&now), known);
            // What was changed is no longer read as it was.
            let changed = which("b.dll").unwrap();
            let held = Held::new(system.clone(), PathBuf::new());
            assert!(held.read(&table, changed, 0, &mut read).is_err());
        }
        fs::remove_dir_all(system).unwrap();
    }

    #[test]
    fn w_fr8_a_file_of_its_own_holds_what_the_parts_does_and_is_not_the_systems() {
        let system = std::env::temp_dir().join(format!("dsw-own-{}", std::process::id()));
        fs::create_dir_all(system.join("System32")).unwrap();
        fs::create_dir_all(system.join("WinSxS/part")).unwrap();
        fs::write(system.join("WinSxS/part/hosts"), "words").unwrap();
        let mut tree = list(&system, &FOLDERS, None).unwrap().tree;
        let of = |name: &str| tree.names.iter().find(|one| one.name == name).unwrap().of;
        let (folder, part) = (of("System32"), of("hosts"));
        let own = tree.nodes.len() as Which;
        tree.nodes.push(Node {
            attributes: 6,
            ..tree.nodes[part as usize].clone()
        });
        tree.names.push(Name {
            folder,
            of: own,
            name: "hosts".to_owned(),
        });
        let table = Table::new(tree, form()).unwrap();
        let which = table.find(r"Windows\System32\hosts").unwrap();
        assert_ne!(Some(which), table.find(r"Windows\WinSxS\part\hosts"));
        let held = Held::new(system.clone(), PathBuf::new());
        let mut read = [0; 5];
        held.read(&table, which, 0, &mut read).unwrap();
        assert_eq!(&read, b"words");
        // Nothing changed, so the folder is taken from the table: without the file that only the disk has.
        let before = Before {
            table: &table,
            look: Look::At(HashSet::new()),
        };
        let again = list(&system, &FOLDERS, Some(&before)).unwrap().tree;
        let found: Vec<_> = again.names.iter().filter(|it| it.name == "hosts").collect();
        assert_eq!(found.len(), 1);
        assert_eq!(
            again.nodes[found[0].of as usize],
            table.node(table.by_id(table.node(which).id).unwrap())
        );
        fs::remove_dir_all(system).unwrap();
    }

    #[test]
    fn w_fr8_a_folder_that_changed_just_now_is_looked_into_again() {
        let at = |changed: u64| Times {
            made: 1,
            written: 2,
            changed,
            read: 3,
        };
        let now = 1 << 40;
        // Within a step of the clock it may change again and say the same time.
        for ago in [0, 156_250] {
            let told = settled(at(now - ago), now);
            assert_eq!(told.changed, now - ago - 1);
            assert_ne!(moments(&told), moments(&at(now - ago)));
        }
        let old = at(now - 10_000_000);
        assert_eq!(moments(&settled(at(old.changed), now)), moments(&old));
        assert_eq!(settled(at(0), 0).changed, 0);
    }

    #[test]
    #[ignore = "opens every file of this computer's system"]
    fn w_fr8_every_file_is_the_one_that_the_list_of_its_folder_tells_of() {
        let system = crate::facts().windows.unwrap().folder;
        let listed = list(&system, &FOLDERS, None).unwrap();
        let form = Form {
            sectors: 1 << 31,
            ..form()
        };
        let table = Table::new(listed.tree, form).unwrap();
        let begun = Instant::now();
        let wrong = unread(&table, &system, Path::new(""));
        println!("all were opened in {:?}", begun.elapsed());
        assert_eq!(wrong, [""; 0]);
    }

    /// Every folder where a system keeps what is its computer's or its users', on the computer that this runs on.
    #[test]
    #[ignore = "looks through all of this computer's system"]
    fn w_fr8_nothing_of_this_computer_and_its_users_is_the_guests() {
        const ITS: [&str; 25] = [
            r"System32\appmgmt",
            r"System32\config",
            r"SysWOW64\config",
            r"System32\LogFiles",
            r"System32\winevt\Logs",
            r"System32\sru",
            r"System32\wbem\Repository",
            r"System32\wbem\AutoRecover",
            r"System32\wbem\Logs",
            r"System32\Tasks",
            r"SysWOW64\Tasks",
            r"System32\catroot2",
            r"System32\spool",
            r"System32\spp\store",
            r"System32\WinBioDatabase",
            r"System32\Microsoft\Protect",
            r"System32\SMI\Store",
            r"System32\wdi",
            r"System32\NDF",
            r"System32\SleepStudy",
            r"System32\Recovery",
            r"System32\networklist\signatures",
            r"System32\LxssManager",
            r"WinSxS\Temp",
            r"WinSxS\InstallTemp",
        ];
        let system = crate::facts().windows.unwrap().folder;
        let listed = list(&system, &FOLDERS, None).unwrap();
        for (path, why) in &listed.left_out {
            println!("left out: {} {why}", path.display());
        }
        // Nearly every program of the system says where it is told who signed it.
        let count = listed.tree.nodes.iter().filter(|one| !one.is_folder);
        let (count, told) = count.fold((0, 0), |(count, told), one| {
            (count + 1, told + usize::from(one.extended.is_some()))
        });
        let kinds = listed.tree.extended.len();
        println!("{told} of {count} files say where it is told who signed them, of {kinds} kinds");
        assert!(told > 0);
        for rights in &listed.tree.rights {
            let read = Rights::read(rights).unwrap();
            assert_eq!(read.clone().without_accounts(), read);
        }
        // Folders of a user are called by the user's number, which has the computer's in it.
        let names = listed.tree.names.iter().map(|one| one.name.to_string());
        let of_users = names.filter(|name| name.contains("S-1-5-21-"));
        assert_eq!(of_users.count(), 0);
        // The files are more than the volume of the other tests has room for.
        let form = Form {
            sectors: 1 << 31,
            ..form()
        };
        let table = Table::new(listed.tree, form).unwrap();
        let (mut count, mut wrong) = (0, Vec::new());
        let mut inside: HashMap<&str, usize> = HashMap::new();
        for which in 0..table.count() {
            if table.node(which).is_folder {
                continue;
            }
            count += 1;
            let names = table.names_of(which).into_iter();
            let paths = names.map(|(folder, name)| format!(r"{}\{name}", table.path(folder)));
            let paths: Vec<_> = paths.map(|path| path.to_lowercase()).collect();
            // A part's own file may have any name.
            let is_part = paths.iter().any(|path| {
                let inside = path.strip_prefix(r"windows\winsxs\");
                inside.is_some_and(|inside| inside.contains('\\'))
            });
            let is_list = |path: &String| path.starts_with(r"windows\system32\catroot\");
            for path in paths {
                let is_in = |folder: &&&str| {
                    path.starts_with(&format!(r"windows\{}\", folder.to_lowercase()))
                };
                for folder in ITS.iter().filter(is_in) {
                    *inside.entry(*folder).or_default() += 1;
                }
                if !is_part && !is_list(&path) {
                    wrong.push(path);
                }
            }
        }
        for folder in ITS {
            let count = inside.get(folder).copied().unwrap_or(0);
            println!("{folder}: {count} files, each of a part");
        }
        println!("{count} files, and of this computer: {wrong:?}");
        assert!(count > 0 && wrong.is_empty());
    }
}
