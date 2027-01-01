//! The guest's disk on a Windows computer: made of this computer's system once, and looked after since.
//!
//! What is kept is where each file has its place ([`Table`]), in a file of the user's own folder of DSW, and how far the
//! host's journal was read. A start reads what the journal has since. Mostly that is nothing of the system's, and then
//! the disk is ready at once. What changed is looked at again, and nothing else.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Instant, UNIX_EPOCH};

use dsw_nt::logged::{steps, whole, Rest, Step};
use dsw_nt::whole::check;
use dsw_volume::disk::{sectors_of_volume, BEFORE};
use dsw_volume::file::{Kept, Place};
use dsw_volume::letters;
use dsw_volume::table::{Form, Table};
use dsw_volume::tree::Tree;
use dsw_volume::volume::Volume;
use dsw_volume::written::{belongs_to, Start, Written};
use dsw_volume::{CLUSTER, SECTOR};
use dsx_files::bytes::Bytes;
use dsx_memory::ShownFile;
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemTimeOfDayInformation,
};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
};

use crate::given::{self, Source, LOGS, SYSTEM};
use crate::journal::{self, Seen};
use crate::listed::{self, Before, Held, Look, FOLDERS};
use crate::parts::made::{alone, put};
use crate::zone;

/// What says which table is the newest, and up to where the journal was read.
const STATE: &str = "state";
const TABLE: &str = "table-";
const ALONE: &str = "making";
/// What the guest wrote, and which clusters of the disk that is.
const DATA: &str = "written";
const MARKS: &str = "written.marks";
/// The end of the settings where their file has no room for it yet, with the number from which on it counts.
const REST: &str = "settings-rest-";
/// What the disk was given beside the files of this computer's system, for each table.
const GIVEN: &str = "given-";
/// Raised when the same files are to give another table.
const VERSION: u32 = 17;

/// Whoever is told what goes on, a line at a time.
pub type Says<'a> = &'a (dyn Fn(&str) + Sync);

/// The disk for a guest that uses the system in `system`, which is kept in `folder`.
pub struct Disk {
    system: PathBuf,
    folder: PathBuf,
    source: Box<dyn Source>,
}

struct State {
    table: u64,
    /// The disk of the host's that the files are on. Their numbers mean something there alone.
    on: u64,
    /// What it was given ([`Source::state`]).
    given: String,
    seen: Option<Seen>,
}

impl State {
    /// Whether what is kept in `folder` was kept by a version of DSW that did so in another way.
    fn is_other(folder: &Path) -> bool {
        let text = fs::read_to_string(folder.join(STATE)).unwrap_or_default();
        let version = text.split_whitespace().next();
        version.is_some_and(|version| version.parse() != Ok(VERSION))
    }

    fn read(folder: &Path) -> Option<State> {
        let text = fs::read_to_string(folder.join(STATE)).ok()?;
        let mut words = text.split_whitespace();
        (words.next()?.parse() == Ok(VERSION)).then_some(())?;
        let (table, on) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
        let given = words.next()?.to_owned();
        let seen = match (words.next(), words.next()) {
            (Some(journal), Some(next)) => Some(Seen {
                journal: journal.parse().ok()?,
                next: next.parse().ok()?,
            }),
            _ => None,
        };
        Some(State {
            table,
            on,
            given,
            seen,
        })
    }

    fn write(&self, folder: &Path) -> io::Result<()> {
        let mut text = format!("{VERSION} {} {} {}", self.table, self.on, self.given);
        if let Some(seen) = self.seen {
            text.push_str(&format!(" {} {}", seen.journal, seen.next));
        }
        put(&folder.join(STATE), text.as_bytes())
    }
}

/// The volume, and which state of the system it is.
type Found = Result<(Volume<Held>, u64), String>;

/// The disk of a guest that starts meanwhile. Whoever reads it first waits until it is ready.
///
/// A guest is given nothing of a disk that is not looked at yet, not even of a folder that is: a file may have a name in
/// another one, and what is in use on the disk is told by all of them together.
pub struct Coming {
    thread: Mutex<Option<JoinHandle<Found>>>,
    volume: OnceLock<Found>,
}

impl Coming {
    /// The volume, once it is ready.
    pub fn volume(&self) -> Result<&Volume<Held>, String> {
        self.found().map(|(volume, _)| volume)
    }

    fn found(&self) -> Result<&(Volume<Held>, u64), String> {
        let volume = self.volume.get_or_init(|| {
            let thread = self
                .thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let done = thread.map(JoinHandle::join);
            match done {
                Some(Ok(volume)) => volume,
                _ => Err("looking at the disk broke off".to_owned()),
            }
        });
        volume.as_ref().map_err(Clone::clone)
    }
}

impl Bytes for Coming {
    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        self.volume().map_err(io::Error::other)?.read(at, into)
    }
}

/// The whole disk, with the volume as its one partition, and what the guest wrote to it.
pub struct First {
    disk: Written<dsw_volume::disk::Disk<Coming>>,
    len: u64,
    folder: PathBuf,
}

impl First {
    fn made_of(&self) -> &dsw_volume::disk::Disk<Coming> {
        self.disk.base()
    }

    /// The number of the state of the system that the disk's places are of.
    fn state(&self) -> io::Result<u64> {
        let found = self.made_of().volume().found();
        found.map(|(_, state)| *state).map_err(io::Error::other)
    }
}

/// The volume as the guest left it.
struct AsLeft<'a>(&'a First);

impl Bytes for AsLeft<'_> {
    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        self.0.disk.read(BEFORE * SECTOR + at, into)
    }
}

impl First {
    fn place(&self, path: &str) -> io::Result<Option<Place>> {
        let volume = self.made_of().volume().volume().map_err(io::Error::other)?;
        let Some(which) = volume.table.find(path) else {
            return Ok(None);
        };
        let (at, sequence) = volume.table.record_of(which);
        Place::read(&AsLeft(self), at, sequence)
    }

    /// All files that the disk has now.
    pub fn files(&self) -> io::Result<Vec<Kept>> {
        dsw_volume::file::all(&AsLeft(self))
    }

    /// What the file `one` holds.
    pub fn take(&self, one: &Kept) -> io::Result<Vec<u8>> {
        let left = AsLeft(self);
        let place = Place::read(&left, one.at, one.sequence)?;
        place.map_or(Ok(Vec::new()), |place| place.bytes(&left))
    }

    /// The settings of the system as the guest left them, with the time zone that this computer has now. Where it ended
    /// without a word they are made whole. All of it is on the disk, or beside it, before anybody has them.
    fn read_settings(&self) -> Result<Vec<u8>, String> {
        let failed = |why: io::Error| why.to_string();
        let place = self.place(SYSTEM).map_err(failed)?;
        let place = place.ok_or_else(|| format!("the disk has no {SYSTEM}"))?;
        let left = AsLeft(self);
        let file = place.bytes(&left).map_err(failed)?;
        let logs = LOGS.map(|log| {
            let log = self.place(&format!("{SYSTEM}{log}"))?;
            log.map_or(Ok(Vec::new()), |log| log.bytes(&left))
        });
        let [one, other] = logs;
        let logs = [one.map_err(failed)?, other.map_err(failed)?];
        let rests = self.rests().map_err(failed)?;
        let read = rests.iter().filter_map(|(_, rest)| rest.clone());
        let read: Vec<Rest> = read.collect();
        let made = whole(&file, [&logs[0], &logs[1]], &read)?;
        let is_made = made.is_some();
        let mut settings = made.unwrap_or_else(|| file.clone());
        match zone::now().map(|zone| zone.changes(&settings)) {
            // The guest has another one then, and starts all the same.
            Some(Err(why)) => eprintln!("the guest's time zone is not this computer's: {why}"),
            Some(Ok(changes)) => {
                for (from, bytes) in changes {
                    settings[from..][..bytes.len()].copy_from_slice(&bytes);
                }
            }
            None => {}
        }
        match check(&settings) {
            // The kernel would stop with no more than a number, and use the logs again before that.
            Err(why) if is_made => {
                return Err(format!(
                    "the guest ended without a word, and its settings cannot be made whole: {why}. Nothing on its disk was changed"
                ))
            }
            // The guest wrote them to their end so. The kernel takes some of what it did, and nobody else can say.
            Err(why) => eprintln!("the guest's settings are not as they should be: {why}"),
            Ok(()) => {}
        }
        for step in steps(&file, &settings, place.room())? {
            self.keep_settings(&place, step).map_err(failed)?;
        }
        Ok(settings)
    }

    /// Does one step of what keeps the settings, whose file is at `place`.
    fn keep_settings(&self, place: &Place, step: Step) -> io::Result<()> {
        match step {
            Step::Rest(number, bytes) => {
                let path = self.folder.join(format!("{REST}{number}"));
                let fresh = path.with_extension("new");
                let mut file = File::create(&fresh)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&fresh, &path)
            }
            Step::Write(at, bytes) => self.change(place, at as u64, &bytes, self.state()?),
            Step::Keep => self.disk.keep(),
            Step::Only(kept) => {
                let kept = kept.map(|number| self.folder.join(format!("{REST}{number}")));
                for (path, _) in self.rests()? {
                    if Some(&path) != kept.as_ref() {
                        fs::remove_file(path)?;
                    }
                }
                Ok(())
            }
        }
    }

    /// What is kept beside the disk of settings that had no room in their file. One without a rest is of a start that
    /// broke off.
    fn rests(&self) -> io::Result<Vec<(PathBuf, Option<Rest>)>> {
        let mut all = Vec::new();
        for one in fs::read_dir(&self.folder)? {
            let one = one?;
            if one.file_name().to_string_lossy().starts_with(REST) {
                let is_new = one.path().extension().is_some();
                let read = if is_new {
                    Vec::new()
                } else {
                    fs::read(one.path())?
                };
                all.push((one.path(), Rest::read(&read)));
            }
        }
        Ok(all)
    }

    /// Writes `bytes` over what the file at `place` has from `from` on.
    fn change(&self, place: &Place, from: u64, bytes: &[u8], state: u64) -> io::Result<()> {
        let end = from + bytes.len() as u64;
        for (at, begins, len) in place.parts(end) {
            let (first, last) = (from.max(begins), end.min(begins + len));
            if first >= last {
                continue;
            }
            let at = at.ok_or(io::ErrorKind::Unsupported)?;
            let part = &bytes[(first - from) as usize..(last - from) as usize];
            let at = BEFORE * SECTOR + at + (first - begins);
            self.disk.write(at, part, state)?;
        }
        Ok(())
    }
}

impl dsw_nt::disk::Disk for First {
    fn len(&self) -> u64 {
        self.len
    }

    fn id(&self) -> [u8; 16] {
        self.made_of().id
    }

    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        self.disk.read(at, into)
    }

    fn write(&self, at: u64, bytes: &[u8]) -> io::Result<()> {
        self.disk.write(at, bytes, self.state()?)
    }

    fn keep(&self) -> io::Result<()> {
        self.disk.keep()
    }

    fn forget(&self, at: u64, len: u64) -> io::Result<()> {
        self.disk.forget(at, len, self.state()?)
    }

    fn settings(&self) -> Option<Result<Vec<u8>, String>> {
        Some(self.read_settings())
    }

    fn tells(&self, at: u64) -> String {
        let first = BEFORE * SECTOR;
        match (at.checked_sub(first), self.made_of().volume().volume()) {
            (Some(at), Ok(volume)) if at < volume.len() => volume.tells(at),
            _ => "the list of partitions".to_owned(),
        }
    }
}

fn open_table(path: &Path) -> io::Result<Option<Table>> {
    let file = match File::open(path) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    if file.metadata()?.len() == 0 {
        return Ok(None);
    }
    // SAFETY: a table is written under another name, and never again once it has this one. Windows refuses to shorten a
    // file that is shown.
    let shown = unsafe { ShownFile::of(&file)? };
    Ok(Table::open(Arc::new(shown)))
}

/// What to say when another guest has the disk.
fn in_use(why: &io::Error) -> Option<String> {
    let is_so = why.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32);
    is_so.then(|| "the guest's disk is in use: DSW is already running".to_owned())
}

/// What tells this start of the host from every other: when it was, whatever the clock was set to since.
fn host_start() -> io::Result<Start> {
    /// When it was, the time now, the zone's distance, its number, nothing, how far the clock was set, and how long it slept.
    const WORDS: usize = 6;
    let mut told = [0i64; WORDS];
    // SAFETY: there is as much room as said.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemTimeOfDayInformation,
            told.as_mut_ptr().cast(),
            size_of_val(&told) as u32,
            std::ptr::null_mut(),
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!("Windows says {status:#x}")));
    }
    let [when, _, _, _, set, _] = told;
    let mut start = [0; 16];
    start[..8].copy_from_slice(&when.wrapping_sub(set).to_le_bytes());
    // An empty one stands for none.
    start[15] = 1;
    Ok(start)
}

/// How much room is left on the disk with `folder`, which has what the guest writes.
fn room_on_disk(folder: &Path) -> io::Result<u64> {
    let mut name: Vec<u16> = folder.to_string_lossy().encode_utf16().collect();
    name.push(0);
    let mut len = 0;
    // SAFETY: the name ends with a zero, and there is room for the one answer that is asked for.
    let done = unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &mut len,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    match done {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(len),
    }
}

impl Disk {
    /// It has what `source` gives beside the files of the system.
    pub fn new(system: PathBuf, folder: PathBuf, source: Box<dyn Source>) -> Disk {
        Disk {
            system,
            folder,
            source,
        }
    }

    fn given(&self, number: u64) -> PathBuf {
        self.folder.join(format!("{GIVEN}{number}"))
    }

    fn volume(&self, table: Table, number: u64) -> Volume<Held> {
        Volume {
            table,
            contents: Held::new(self.system.clone(), self.given(number)),
        }
    }

    fn table(&self, number: u64) -> PathBuf {
        self.folder.join(format!("{TABLE}{number}"))
    }

    /// Sees that the disk is as this computer's system is now. Whether there was anything to do.
    pub fn ready(&self, says: Says<'_>) -> Result<bool, String> {
        self.look(says).map(|(_, done)| done)
    }

    /// Gets the disk ready beside what the caller goes on with. `says` is told what goes on, by another thread.
    pub fn begin(self, says: impl Fn(&str) + Send + Sync + 'static) -> Coming {
        self.begin_from(None, says)
    }

    /// As [`Disk::begin`]. With `pinned` it is the disk as it was in that state of the system: a guest wrote to it by the
    /// places it had then.
    fn begin_from(
        self,
        pinned: Option<u64>,
        says: impl Fn(&str) + Send + Sync + 'static,
    ) -> Coming {
        let thread = std::thread::spawn(move || {
            let begun = Instant::now();
            let volume = self.look_or(pinned, &says);
            says(&format!("ready after {:?}", begun.elapsed()));
            volume
        });
        Coming {
            thread: Mutex::new(Some(thread)),
            volume: OnceLock::new(),
        }
    }

    fn look_or(&self, pinned: Option<u64>, says: Says<'_>) -> Found {
        let Some(state) = pinned else {
            let (table, _) = self.look(says)?;
            // It is the newest one, which this has just seen to.
            let state = State::read(&self.folder).map(|state| state.table);
            let state = state.ok_or("the state of the disk was not kept")?;
            return Ok((self.volume(table, state), state));
        };
        let table = open_table(&self.table(state)).map_err(|why| why.to_string())?;
        let table = table.ok_or_else(|| {
            format!("a guest wrote to its disk as it was in the state {state}, which is not there any more")
        })?;
        if State::read(&self.folder).is_some_and(|newest| newest.table != state) {
            says("this computer's Windows has changed since the guest wrote to its disk: it goes on with the files as they were, and one that is another now cannot be read");
        }
        Ok((self.volume(table, state), state))
    }

    /// The state that the guest's writes are of, if it ever wrote.
    fn pinned(&self) -> io::Result<Option<u64>> {
        match File::open(self.folder.join(MARKS)) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(None),
            marks => belongs_to(&marks?),
        }
    }

    /// The disk, whose volume gets ready beside what the caller goes on with. How large it is, is known at once but for
    /// the very first time.
    pub fn first(self, says: impl Fn(&str) + Send + Sync + 'static) -> Result<First, String> {
        let kept = |why: io::Error| format!("keeping the disk in {}: {why}", self.folder.display());
        fs::create_dir_all(&self.folder).map_err(kept)?;
        // Nobody else has these two while this guest is there.
        let alone = |name: &str| {
            let mut how = OpenOptions::new();
            let how = how.read(true).write(true).create(true).truncate(false);
            how.share_mode(0).open(self.folder.join(name))
        };
        let pinned = self
            .pinned()
            .map_err(|why| in_use(&why).unwrap_or_else(|| kept(why)))?;
        let open =
            |name: &str| alone(name).map_err(|why| in_use(&why).unwrap_or_else(|| kept(why)));
        let (data, marks) = (open(DATA)?, open(MARKS)?);
        if pinned.is_some() && State::is_other(&self.folder) {
            return Err(format!(
                "the guest's disk is one of an earlier DSW, which this one does not go on with: remove {} to begin anew",
                self.folder.display()
            ));
        }
        let known = |disk: &Disk| {
            let state = pinned.or_else(|| Some(State::read(&disk.folder)?.table));
            let table = disk.table(state?);
            let table = open_table(&table).ok()??;
            Some((table.sectors(), table.serial()))
        };
        let known = known(&self);
        let folder = self.folder.clone();
        let coming = self.begin_from(pinned, says);
        let (sectors, serial) = match known {
            Some(known) => known,
            None => {
                let table = &coming.volume()?.table;
                (table.sectors(), table.serial())
            }
        };
        let id = |of: &[u8; 8]| -> [u8; 16] {
            let [low, high] = [*of, serial.to_le_bytes()];
            std::array::from_fn(|at| if at < 8 { low[at] } else { high[at - 8] })
        };
        let disk = dsw_volume::disk::Disk::new(coming, sectors, id(b"DSW disk"), id(b"DSW part"));
        let len = disk.len();
        let start = host_start().map_err(|why| format!("when this computer was started: {why}"))?;
        let disk = Written::open(disk, len, data, marks, start);
        let disk =
            disk.map_err(|why| format!("what the guest wrote, in {}: {why}", folder.display()))?;
        Ok(First { disk, len, folder })
    }

    /// The disk's volume, as this computer's system is now.
    pub fn open(&self, says: Says<'_>) -> Result<Volume<Held>, String> {
        self.look_or(None, says).map(|(volume, _)| volume)
    }

    fn look(&self, says: Says<'_>) -> Result<(Table, bool), String> {
        let kept = |why: io::Error| format!("keeping the disk in {}: {why}", self.folder.display());
        let read = |why: io::Error| format!("reading {}: {why}", self.system.display());
        fs::create_dir_all(&self.folder).map_err(kept)?;
        // Another program may be making it. One of the two is enough.
        let _alone = alone(&self.folder.join(ALONE), says).map_err(kept)?;
        let system = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&self.system)
            .map_err(read)?;
        let on = listed::disk_of(&system).map_err(read)?;
        let given = self.source.state()?;
        let state = State::read(&self.folder).filter(|state| state.on == on);
        let table = state.as_ref().map(|it| open_table(&self.table(it.table)));
        let table = table.transpose().map_err(kept)?.flatten();
        let Some((state, table)) = state.zip(table) else {
            // From here on, so that nothing is missed that changes meanwhile.
            let seen = journal::seen(&system).map_err(read)?;
            says("finding the files of this computer's system for the guest's disk: once, and later only what changed");
            let table = self.make(None, on, given, seen, says)?;
            return Ok((table, true));
        };

        let mut folders = HashSet::new();
        let mut hears = |file: u64, folder: u64| {
            folders.extend(table.by_id(folder));
            // A file has its names in folders of which one is told here.
            if let Some(file) = table.by_id(file) {
                folders.extend(table.names_of(file).into_iter().map(|(folder, _)| folder));
                folders.insert(file);
            }
        };
        let since = state
            .seen
            .map(|seen| journal::changed(&system, seen, &mut hears));
        let now = since.transpose().map_err(read)?.flatten();
        folders.retain(|one| table.node(*one).is_folder);
        if let Some(seen) = now.filter(|_| folders.is_empty() && state.given == given) {
            if state.seen != Some(seen) {
                let seen = Some(seen);
                State { seen, ..state }.write(&self.folder).map_err(kept)?;
            }
            return Ok((table, false));
        }
        let (look, seen) = match now {
            Some(seen) => (Look::At(folders), Some(seen)),
            None => (Look::ByTimes, journal::seen(&system).map_err(read)?),
        };
        let before = Before {
            table: &table,
            look,
        };
        let new = self.make(Some(before), on, given, seen, says)?;
        Ok((new, true))
    }

    /// Makes the table and keeps it, with a number that none before had: a guest may still use one of those.
    fn make(
        &self,
        before: Option<Before<'_>>,
        on: u64,
        state: String,
        seen: Option<Seen>,
        says: Says<'_>,
    ) -> Result<Table, String> {
        let kept = |why: io::Error| format!("keeping the disk in {}: {why}", self.folder.display());
        let number = self.numbers().max().unwrap_or(0) + 1;
        let found = listed::list(&self.system, &FOLDERS, before.as_ref());
        let mut found = found.map_err(|why| format!("reading {}: {why}", self.system.display()))?;
        says(&format!(
            "{} files and folders with {} names: {} folders were read and {} files opened",
            found.tree.nodes.len(),
            found.tree.names.len(),
            found.spent.folders,
            found.spent.opened
        ));
        // What has no path is said of all of them together.
        let left_out = found.left_out.iter();
        for (_, why) in left_out.filter(|(path, _)| path.as_os_str().is_empty()) {
            says(why);
        }
        let given = self.source.given(says)?;
        let folder = self.given(number);
        given::put(&given.files, &folder).map_err(kept)?;
        given::add(&mut found.tree, &given, &folder)?;
        let old = before.as_ref().map(|it| it.table);
        let form = match old {
            Some(old) => old.form(),
            None => self.form(&found.tree)?,
        };
        let file = Table::file(found.tree, form, old)?;
        let path = self.table(number);
        let fresh = self.folder.join("new");
        File::create(&fresh)
            .and_then(|mut into| {
                into.write_all(&file)?;
                // The state names it only once all of it is on the disk.
                into.sync_all()
            })
            .and_then(|()| fs::rename(&fresh, &path))
            .map_err(kept)?;
        drop(file);
        State {
            table: number,
            on,
            given: state,
            seen,
        }
        .write(&self.folder)
        .map_err(kept)?;
        self.remove_others(number);
        let table = open_table(&path).map_err(kept)?;
        table.ok_or_else(|| format!("{} is not whole", path.display()))
    }

    /// The numbers of the tables that are there.
    fn numbers(&self) -> impl Iterator<Item = u64> {
        let entries = fs::read_dir(&self.folder).into_iter().flatten().flatten();
        entries.filter_map(|entry| {
            let name = entry.file_name();
            name.to_string_lossy().strip_prefix(TABLE)?.parse().ok()
        })
    }

    /// Removes the tables that no guest uses any more. Windows refuses for one that is shown to somebody, and the next
    /// one who comes by here removes it.
    fn remove_others(&self, newest: u64) {
        // A guest's writes belong to the places of one of them.
        let Ok(pinned) = self.pinned() else {
            return;
        };
        let old = self
            .numbers()
            .filter(|one| *one != newest && Some(*one) != pinned);
        for number in old {
            if fs::remove_file(self.table(number)).is_ok() {
                let _ = fs::remove_dir_all(self.given(number));
            }
        }
    }

    /// A volume as large as its files and what is free on the host's disk: what the guest sees as free is what there is.
    /// NTFS reads what says which parts are in use when it begins, so a larger one costs something at each start.
    fn form(&self, tree: &Tree) -> Result<Form, String> {
        /// What NTFS keeps of each file, twice for those that come, and what it has beside that.
        const EACH: u64 = 4096;
        const BESIDE: u64 = 1 << 30;
        let large = fs::read(self.system.join("System32").join(letters::FILE));
        let large = large.ok().and_then(|file| letters::large(&file));
        let room = room_on_disk(&self.folder);
        let room = room.map_err(|why| format!("the disk of {}: {why}", self.folder.display()))?;
        let files = tree.nodes.iter();
        let files: u64 = files
            .map(|one| one.len.next_multiple_of(CLUSTER) + EACH)
            .sum();
        let len = (files + BESIDE + room).next_multiple_of(1 << 20);
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH);
        Ok(Form {
            sectors: sectors_of_volume(len).ok_or("the disk is too small")?,
            before: BEFORE,
            // Two volumes are not to have the same.
            serial: now.unwrap_or_default().as_nanos() as u64,
            name: "Windows".to_owned(),
            letters: large.ok_or_else(|| format!("the system has no {}", letters::FILE))?,
            made: tree.nodes[0].times.made,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsw_nt::settings::{self, Settings};

    /// Settings of our own, and a folder for them.
    struct Few;

    impl Source for Few {
        fn state(&self) -> Result<String, String> {
            Ok("few".to_owned())
        }

        fn given(&self, _: Says<'_>) -> Result<given::Given, String> {
            let system = dsw_nt::disk::for_a_start(&dsw_nt::made::system(), Default::default())?;
            let logs = LOGS.map(|log| (format!("{SYSTEM}{log}"), Vec::new()));
            Ok(given::Given {
                places: Vec::new(),
                files: [(SYSTEM.to_owned(), system)]
                    .into_iter()
                    .chain(logs)
                    .collect(),
            })
        }
    }

    #[test]
    fn w_fr8_the_disk_is_made_once_and_later_only_what_changed_is_looked_at() {
        let top = std::env::temp_dir().join(format!("dsw-disk-{}", std::process::id()));
        let system = top.join("system");
        for folder in FOLDERS {
            fs::create_dir_all(system.join(folder)).unwrap();
        }
        // The letters of this computer's own system, and one more file.
        let own = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let own = own.join("System32").join(letters::FILE);
        fs::copy(own, system.join("System32").join(letters::FILE)).unwrap();
        fs::create_dir(system.join("WinSxS/amd64_part_1_none_2")).unwrap();
        fs::write(system.join("WinSxS/amd64_part_1_none_2/one.inf"), "one").unwrap();
        // What the installer wrote down beside the parts is this computer's.
        fs::write(system.join("WinSxS").join("poqexec.log"), "of here").unwrap();
        let new =
            |system: &Path, kept: &str| Disk::new(system.to_owned(), top.join(kept), Box::new(Few));
        let disk = new(&system, "kept");
        let quiet: Says<'_> = &|_| {};
        assert_eq!(disk.ready(quiet), Ok(true));
        let names = |volume: &Volume<Held>| -> Vec<String> {
            let all = 0..volume.table.count();
            all.map(|which| volume.table.path(which)).collect()
        };
        let first = disk.open(quiet).unwrap();
        assert!(names(&first).contains(&r"Windows\WinSxS\amd64_part_1_none_2\one.inf".to_owned()));
        assert!(!names(&first).iter().any(|name| name.contains("poqexec")));
        let has_journal = State::read(&disk.folder).unwrap().seen.is_some();
        assert_eq!(disk.ready(quiet), Ok(!has_journal));
        fs::write(system.join("WinSxS/amd64_part_1_none_2/two.inf"), "two").unwrap();
        // A guest still has the first one.
        let second = disk.open(quiet).unwrap();
        assert!(names(&second).contains(&r"Windows\WinSxS\amd64_part_1_none_2\two.inf".to_owned()));
        assert!(!names(&first).contains(&r"Windows\WinSxS\amd64_part_1_none_2\two.inf".to_owned()));
        // Without a journal that goes back so far, the times of the folders say it.
        let mut state = State::read(&disk.folder).unwrap();
        state.seen = None;
        state.write(&disk.folder).unwrap();
        fs::remove_file(system.join("WinSxS/amd64_part_1_none_2/one.inf")).unwrap();
        let third = disk.open(quiet).unwrap();
        assert!(!names(&third).contains(&r"Windows\WinSxS\amd64_part_1_none_2\one.inf".to_owned()));
        // Whoever starts goes on meanwhile, and hears of what is wrong when it reads.
        let coming = new(&system, "kept").begin(|_| {});
        let mut boot = [0; 512];
        coming.read(0, &mut boot).unwrap();
        assert_eq!(&boot[3..7], b"NTFS");
        let none = new(&top.join("none"), "other").begin(|_| {});
        assert!(none.read(0, &mut boot).is_err() && none.volume().is_err());
        drop(coming);
        // What a guest writes is there the next time, also when this computer's system has changed meanwhile, and nobody
        // else has the disk as long as the guest does.
        use dsw_nt::disk::Disk as _;
        let first = || new(&system, "kept").first(|_| {});
        let guest = first().unwrap();
        let at = guest.len() / 2 / 4096 * 4096;
        guest.write(at, &[7; 4096]).unwrap();
        assert!(first().err().unwrap().contains("already running"));
        guest.keep().unwrap();
        let state = guest.state().unwrap();
        // Its settings are those on its disk. One that ended between two of them has them whole the next time.
        let first_settings = guest.settings().unwrap().unwrap();
        let place = guest.place(SYSTEM).unwrap().unwrap();
        let (begins, ..) = place.parts(1)[0];
        let mut half = first_settings.clone();
        half[4..8].copy_from_slice(&9u32.to_le_bytes());
        half[8..12].copy_from_slice(&8u32.to_le_bytes());
        dsw_nt::settings::seal(&mut half);
        let begins = BEFORE * SECTOR + begins.unwrap();
        guest.write(begins, &half[..4096]).unwrap();
        let again = guest.settings().unwrap().unwrap();
        assert_eq!(again[4096..], first_settings[4096..]);
        assert_eq!(again[4..12], [8, 0, 0, 0, 8, 0, 0, 0]);
        let mut now = vec![0; 4096];
        guest.read(begins, &mut now).unwrap();
        assert_eq!(now, again[..4096]);
        // One whose log has more of them than their file has room for: the rest is beside the disk, and is there again
        // when the guest's own logs are gone.
        let mut longer = Settings::default();
        longer.key("New").set("Long", 3, vec![1; 9000]);
        let longer = settings::with(&again, &longer).unwrap();
        assert!(longer.len() as u64 > place.room());
        let number = 8;
        let step = steps(&again, &longer, place.room()).unwrap();
        for step in step {
            guest.keep_settings(&place, step).unwrap();
        }
        for _ in 0..2 {
            assert_eq!(guest.settings().unwrap().unwrap(), longer);
            let rests = guest.rests().unwrap();
            assert_eq!(rests.len(), 1);
            assert!(rests[0].0.ends_with(format!("{REST}{number}")));
        }
        // What cannot be made whole is told of, and stays as it is.
        let mut wrong = longer[..4096].to_vec();
        wrong[4..8].copy_from_slice(&9u32.to_le_bytes());
        settings::seal(&mut wrong);
        guest.write(begins, &wrong).unwrap();
        for (path, _) in guest.rests().unwrap() {
            fs::remove_file(path).unwrap();
        }
        let why = guest.settings().unwrap().unwrap_err();
        assert!(why.contains("cannot be made whole"), "{why}");
        guest.read(begins, &mut now).unwrap();
        assert_eq!(now, wrong);
        drop(guest);
        fs::write(system.join("WinSxS/amd64_part_1_none_2/three.inf"), "three").unwrap();
        assert_eq!(disk.ready(quiet), Ok(true));
        let guest = first().unwrap();
        assert_eq!(guest.state().unwrap(), state);
        let mut read = [0; 512];
        guest.read(at, &mut read).unwrap();
        assert_eq!(read, [7; 512]);
        drop(guest);
        for name in [DATA, MARKS] {
            fs::remove_file(disk.folder.join(name)).unwrap();
        }
        // A table that is cut off is made again.
        drop((first, second, third));
        let number = State::read(&disk.folder).unwrap().table;
        fs::write(disk.table(number), "dswdisk1").unwrap();
        assert_eq!(disk.ready(quiet), Ok(true));
        fs::remove_dir_all(top).unwrap();
    }
}
