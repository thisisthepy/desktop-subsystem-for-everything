//! The settings of a new system, made once and kept for the guest.
//!
//! Making them reads the files of about 20,000 parts, which takes a quarter of a minute where the host's own guard
//! looks at each. So it is done ahead, by whoever gets a guest ready ([`Made::ready`]), and at a start only when nobody
//! did. What was made says of which state of the computer's system it is. Every part or package that comes or goes
//! changes that state, and then they are made anew: what was made before is not used any more.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;

use dsw_nt::linked::Files;
use dsw_nt::made::{add_edition, add_to_software, add_to_system, add_to_user};
use dsw_nt::release::Release;
use dsw_nt::settings::{rights, wide, Settings, BYTES, TEXTS};

use super::chosen::{choose, Part};
use super::packed::{common, text};
use super::places::{self, Place};
use super::policy;
use super::says::{File, Says};
use super::sockets::Sockets;
use super::unread::{count, Unread};
use super::{apps, drivers, events, zones};
use super::{Hears, Installed, Store, Told};
use crate::rights::{of_text, Rights};

/// The settings that the parts of a system say.
#[derive(Default)]
pub struct New {
    pub system: Settings,
    pub software: Settings,
    pub default: Settings,
    pub user: Settings,
    /// Which drivers are for which devices, but for those that a start needs.
    pub drivers: Settings,
    pub places: Vec<Place>,
    /// How many parts it has.
    pub parts: usize,
    /// How many values they say that are not understood here, and so are missing.
    pub left: usize,
}

impl New {
    fn put(&mut self, one: Says) {
        let into = match one.file {
            File::System => &mut self.system,
            File::Software => &mut self.software,
            File::Default => &mut self.default,
            File::User => &mut self.user,
        };
        one.put(into);
    }
}

/// The settings of a new system of `edition` that has the parts that `store` tells of, and is the release whose build is
/// `build`.
pub fn settings(
    store: &dyn Store,
    edition: &str,
    build: u32,
    hears: Hears<'_>,
) -> Result<New, String> {
    let unpacker = store.unpacker();
    let unpacker = unpacker.map_err(|why| format!("the library that unpacks its files: {why}"))?;
    let common = common(&unpacker)?;
    let parts = choose(store, &common, edition, build, hears)?;
    let mut new = New {
        parts: parts.len(),
        ..New::default()
    };
    // Where two say something else of the same, the one for programs of 64 bits holds.
    let mut last = Vec::new();
    let (mut publishers, mut sockets) = (Vec::new(), Sockets::default());
    let mut managed = BTreeSet::new();
    let (order, others): (Vec<_>, Vec<_>) = parts.into_iter().partition(Part::is_short);
    for part in order.into_iter().chain(others) {
        new.left += part.left;
        let is_short = part.is_short();
        for one in part.says {
            match one.is_last {
                true => last.push(one),
                false => new.put(one),
            }
        }
        // The kernel's drivers are those for programs of 64 bits.
        if !is_short {
            part.network.iter().for_each(|one| one.put(&mut new.system));
        }
        new.places.extend(part.places);
        publishers.extend(part.publishers);
        sockets.add(part.sockets);
        managed.extend(part.managed);
        for app in part.apps {
            let told = store.of_part(&app.part).ok();
            let put = told.and_then(|told| apps::put(&app, &told, &mut new.software));
            new.left += usize::from(put.is_none());
        }
    }
    last.into_iter().for_each(|one| new.put(one));
    // These are one list each of what all parts have.
    events::put(publishers, &mut new.system, &mut new.software);
    sockets.put(&mut new.system);
    if !managed.is_empty() {
        let list = managed.iter().flat_map(|one| wide(one)).chain([0; 2]);
        let key = new.software.key(r"Microsoft\WBEM\CIMOM");
        key.set("Autorecover MOFs", TEXTS, list.collect());
    }
    zones::put(&mut new.software, zones::this_year());
    new.drivers = drivers::apart(&mut new.system);
    Ok(new)
}

/// Adds what `edition` may do, as its file in the system's `folder` says. A system that has no such file has it from the
/// edition's parts.
fn add_policy(system: &mut Settings, folder: &Path, edition: &str) -> Result<(), String> {
    let file = folder.join(policy::file(edition));
    let failed = |why: String| format!("what the edition {edition} may do: {why}");
    let told = match fs::read(&file) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(()),
        told => told.map_err(|why| failed(format!("{}: {why}", file.display())))?,
    };
    let kept = text(&[], told).and_then(|told| policy::kept(&told));
    let product = system.key(r"ControlSet001\Control\ProductOptions");
    product.set("ProductPolicy", BYTES, kept.map_err(failed)?);
    Ok(())
}

/// The value that the settings are to be made without: its key and its name. Only a build that is for looking for what a
/// guest needs (`is_for_looking`) hears what was `said`.
fn left_out(is_for_looking: bool, said: Option<String>) -> Option<(String, String)> {
    let said = said.filter(|_| is_for_looking)?;
    let (key, name) = said.rsplit_once('\\')?;
    Some((key.to_owned(), name.to_owned()))
}

fn left_out_here() -> Option<(String, String)> {
    left_out(
        cfg!(feature = "leave-out"),
        std::env::var("DSW_LEAVE_OUT").ok(),
    )
}

/// Gives every key of `new` its rights, where a part has words for them. How many kinds of words are not understood. What
/// is added later has no rights by what is above it, so this is the last that is done.
fn give_rights(new: &mut New) -> usize {
    let mut given = Given::default();
    for settings in [
        &mut new.system,
        &mut new.software,
        &mut new.default,
        &mut new.user,
        &mut new.drivers,
    ] {
        given.to(settings);
    }
    given.left
}

/// Rights, or how a part says them.
type Text = Arc<[u8]>;

/// Gives each key its rights: what its part says, and else what it has from the key above.
#[derive(Default)]
struct Given {
    /// What came out for what is above and what is said.
    known: HashMap<(Text, Option<Text>), Text>,
    /// How many were said in a way that is not understood. Those have what is above.
    left: usize,
}

impl Given {
    fn to(&mut self, settings: &mut Settings) {
        // A part may say it of the first key as well, whose rights nothing above it gives.
        let own = self.of(&rights().into(), settings.rights.take());
        self.below(settings, &own);
        settings.rights = Some(own);
    }

    fn below(&mut self, key: &mut Settings, above: &Arc<[u8]>) {
        for one in key.keys.values_mut() {
            let own = self.of(above, one.rights.take());
            self.below(one, &own);
            one.rights = Some(own);
        }
    }

    fn of(&mut self, above: &Arc<[u8]>, said: Option<Arc<[u8]>>) -> Arc<[u8]> {
        let both = (above.clone(), said);
        if let Some(known) = self.known.get(&both) {
            return known.clone();
        }
        let from = Rights::of_key(above);
        let said = both.1.as_deref().map(|said| {
            let text = std::str::from_utf8(said).ok()?;
            of_text(text).ok()
        });
        let own = match said {
            Some(None) => {
                self.left += 1;
                None
            }
            said => said.flatten(),
        };
        let given = from.and_then(|from| from.below_key(own.as_deref()));
        // This computer reads the words, and takes its own guest and administrator where they mean the system's.
        let given = given.map(Rights::without_accounts);
        let given = given.map_or(above.clone(), |given| given.bytes().into());
        self.known.insert(both, given.clone());
        given
    }
}

/// What the parts of a new system of `edition` say that is not read here, in the release whose build is `build`.
pub fn unread(
    store: &dyn Store,
    edition: &str,
    build: u32,
    hears: Hears<'_>,
) -> Result<Unread, String> {
    let unpacker = store.unpacker();
    let unpacker = unpacker.map_err(|why| format!("the library that unpacks its files: {why}"))?;
    let common = common(&unpacker)?;
    let mut all = Unread::new();
    for part in choose(store, &common, edition, build, hears)? {
        let failed = |why: String| format!("{}: {why}", part.file);
        let read = store.read(Told::Parts, &part.file);
        let read = read.map_err(|why| failed(why.to_string()))?;
        let told = text(&common, read).map_err(failed)?;
        count(&told, &mut all).map_err(failed)?;
    }
    Ok(all)
}

/// The files of a guest's settings, as whoever starts it asks for them.
const SYSTEM: &str = "system";
const SOFTWARE: &str = "software";
/// Those of whoever works before a user came, and those that a new user begins with.
const DEFAULT: &str = "default";
const USER: &str = "ntuser.dat";
const DRIVERS: &str = "drivers";
/// Which folders and files a new system has.
const PLACES: &str = "places";
const ALL: [&str; 6] = [SYSTEM, SOFTWARE, DEFAULT, USER, DRIVERS, PLACES];
/// What says of which state they are.
const STATE: &str = "state";
/// Whoever makes them has this file for itself meanwhile.
const ALONE: &str = "making";

/// The settings for a guest that uses this computer's system.
pub struct Made {
    installed: Installed,
    release: Release,
    edition: String,
    /// Where they are kept.
    folder: PathBuf,
    is_there: OnceLock<Result<(), String>>,
}

impl Made {
    /// For the system in `system`, which is `release` in `edition`. They are kept in `folder`.
    pub fn new(system: PathBuf, release: Release, edition: String, folder: PathBuf) -> Self {
        Self {
            installed: Installed(system),
            release,
            edition,
            folder,
            is_there: OnceLock::new(),
        }
    }

    /// What tells one state of the computer's system from another: a folder's time changes with every file that
    /// comes or goes.
    pub fn state(&self) -> io::Result<String> {
        /// Raised when the same files are to give other settings.
        const FORM: u32 = 22;
        let mut state = format!("{FORM} {} {}", self.release.build, self.edition);
        for told in [Told::Parts, Told::Packages] {
            let changed = fs::metadata(self.installed.folder(told))?.modified()?;
            let changed = changed.duration_since(UNIX_EPOCH).unwrap_or_default();
            state.push_str(&format!(" {}", changed.as_nanos()));
        }
        if let Some((key, name)) = left_out_here() {
            state.push_str(&format!(" without {key}\\{name}"));
        }
        Ok(state)
    }

    fn is_kept(&self, state: &str) -> bool {
        let said = fs::read_to_string(self.folder.join(STATE));
        let mut files = ALL.iter().map(|name| self.folder.join(name));
        said.is_ok_and(|said| said == state) && files.all(|file| file.is_file())
    }

    /// Sees that they are there and of the state that the computer's system is in now, and makes them if not.
    /// `says` is told what goes on then, a line at a time. Whether they were made here.
    pub fn ready(&self, says: &(dyn Fn(&str) + Sync)) -> Result<bool, String> {
        let state = self.state();
        let state = state.map_err(|why| format!("when its parts last changed: {why}"))?;
        if self.is_kept(&state) {
            return Ok(false);
        }
        let kept = |why: io::Error| format!("keeping them in {}: {why}", self.folder.display());
        fs::create_dir_all(&self.folder).map_err(kept)?;
        // Another program may be making them. One of the two is enough.
        let _alone = alone(&self.folder.join(ALONE), says).map_err(kept)?;
        if self.is_kept(&state) {
            return Ok(false);
        }
        says("making the settings of a new system of what this computer's parts say");
        let hears = |read: usize| says(&format!("{read} files read"));
        let said = self.folder.join(STATE);
        let mut new = settings(&self.installed, &self.edition, self.release.build, &hears)?;
        let parts = new.parts;
        add_to_system(&mut new.system);
        add_to_software(&mut new.software, &self.release);
        match add_edition(&mut new.system, &mut new.software, &self.edition) {
            true => add_policy(&mut new.system, &self.installed.0, &self.edition)?,
            false => says(&format!(
                "the edition {} is what its parts say",
                self.edition
            )),
        }
        add_to_user(&mut new.default);
        add_to_user(&mut new.user);
        if let Some((key, name)) = left_out_here() {
            let is_there = new.system.at(&key).is_some() && new.system.key(&key).take(&name);
            if !is_there {
                return Err(format!("SYSTEM has no {name} in {key} to leave out"));
            }
            says(&format!("made without {name} in {key}"));
        }
        let left = give_rights(&mut new);
        if left > 0 {
            says(&format!(
                "the rights of {left} kinds of keys are not understood"
            ));
        }
        // It is said last what they are of, so that a half of them is never taken for all.
        match fs::remove_file(&said) {
            Err(why) if why.kind() != io::ErrorKind::NotFound => return Err(kept(why)),
            _ => {}
        }
        for (name, settings) in [
            (SYSTEM, new.system),
            (SOFTWARE, new.software),
            (DEFAULT, new.default),
            (USER, new.user),
            (DRIVERS, new.drivers),
        ] {
            let settings = settings.file(&name.to_uppercase());
            put(&self.folder.join(name), &settings).map_err(kept)?;
        }
        let places = places::kept(&new.places);
        put(&self.folder.join(PLACES), places.as_bytes()).map_err(kept)?;
        put(&said, state.as_bytes()).map_err(kept)?;
        says(&format!("made of {parts} parts"));
        Ok(true)
    }

    /// Which folders and files a new system has.
    pub fn places(&self, says: &(dyn Fn(&str) + Sync)) -> Result<Vec<Place>, String> {
        self.ready(says)?;
        let file = self.folder.join(PLACES);
        let text = fs::read_to_string(&file);
        let text = text.map_err(|why| format!("reading {}: {why}", file.display()))?;
        places::read(&text).ok_or_else(|| format!("{} is not whole", file.display()))
    }
}

/// Has the file at `path` for this program alone, as long as what is given back is there. It waits for another one that
/// has it, and says so. The host takes it back from a program that ended, however it did.
#[cfg(windows)]
pub(crate) fn alone(path: &Path, says: &(dyn Fn(&str) + Sync)) -> io::Result<fs::File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    let file = fs::File::create(path)?;
    let lock = |how| {
        let mut place = OVERLAPPED::default();
        // SAFETY: the handle is the file's, which is not one for work in the background, so the call is over when
        // it returns and `place` is there until then.
        match unsafe { LockFileEx(file.as_raw_handle().cast(), how, 0, 1, 0, &mut place) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    };
    if lock(LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY).is_err() {
        says("another program is making the settings of a new system: waiting for it");
        lock(LOCKFILE_EXCLUSIVE_LOCK)?;
    }
    Ok(file)
}

/// Only a Windows computer has parts to make them of.
#[cfg(not(windows))]
fn alone(path: &Path, _: &(dyn Fn(&str) + Sync)) -> io::Result<fs::File> {
    fs::File::create(path)
}

/// Writes beside `path` first, so that nobody ever reads a half.
pub(crate) fn put(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let fresh = path.with_extension(format!("new-{}", std::process::id()));
    fs::write(&fresh, bytes).and_then(|()| fs::rename(&fresh, path))
}

impl Files for Made {
    fn file(&self, name: &str) -> Option<Vec<u8>> {
        if !matches!(name, SYSTEM | SOFTWARE | DEFAULT | USER | DRIVERS) {
            return None;
        }
        let is_there = self.is_there.get_or_init(|| {
            let ready = self.ready(&|line| eprintln!("{line}"));
            ready.map(|_| ())
        });
        let read = is_there.clone().and_then(|()| {
            let read = fs::read(self.folder.join(name));
            read.map_err(|why| why.to_string())
        });
        read.map_err(|why| eprintln!("the settings of a new system: {why}"))
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr1_the_first_key_of_a_file_has_rights_too_and_not_the_words_for_them() {
        let words: Arc<[u8]> = b"D:P(A;CI;GA;;;SY)"[..].into();
        for (at, below) in [("", "A"), ("A", r"A\B")] {
            let mut settings = Settings::default();
            settings.key(at).rights = Some(words.clone());
            settings.key(below).number("Number", 1);
            let mut given = Given::default();
            given.to(&mut settings);
            // Where the words are not understood, what is above holds, and the file is whole all the same.
            assert_eq!(given.left, usize::from(!cfg!(windows)));
            dsw_nt::whole::check(&settings.file("TEST")).unwrap();
        }
    }
    use crate::image::Image;
    use crate::parts::testing;
    use dsw_nt::hive::{Hive, Key};
    use dsw_nt::release;
    use std::collections::BTreeMap;

    type Value = (u32, Vec<u8>);
    /// Settings in a file, each key by its path in small letters.
    type Flat = BTreeMap<String, BTreeMap<String, Value>>;

    fn flat(file: &[u8]) -> Flat {
        fn add(key: &Key<'_>, path: String, into: &mut Flat) {
            let values = key.values().unwrap().into_iter();
            let values = values.map(|(name, kind, bytes)| (name.to_lowercase(), (kind, bytes)));
            for below in key.keys().unwrap() {
                add(
                    &below,
                    format!(r"{path}\{}", below.name().to_lowercase()),
                    into,
                );
            }
            into.insert(path, values.collect());
        }
        let mut all = Flat::new();
        let hive = Hive::read(file).unwrap();
        add(&hive.key("").unwrap(), String::new(), &mut all);
        all
    }

    /// The services that are started with the kernel: what each is, but for its place among the others.
    fn started_first(all: &Flat) -> BTreeMap<String, Vec<Option<Value>>> {
        const SERVICES: &str = r"\controlset001\services\";
        const FIRST: [u8; 4] = [0; 4];
        let services = all.iter().filter_map(|(path, values)| {
            let name = path
                .strip_prefix(SERVICES)
                .filter(|name| !name.contains('\\'))?;
            let (_, start) = values.get("start")?;
            let what = ["type", "errorcontrol", "group", "imagepath"];
            let what = what.map(|name| values.get(name).cloned());
            (*start == FIRST).then(|| (name.to_owned(), what.to_vec()))
        });
        services.collect()
    }

    /// Of the maker's settings, how much is the same here, is missing and is something else.
    #[derive(Debug, Default)]
    struct Compared {
        keys: usize,
        keys_missing: usize,
        keys_more: usize,
        same: usize,
        missing: usize,
        other: usize,
    }

    fn compare(real: &Flat, made: &Flat) -> Compared {
        // The image was put together on a disk of another letter.
        let letter = |bytes: &[u8]| {
            let mut bytes = bytes.to_vec();
            for at in (0..bytes.len().saturating_sub(5)).step_by(2) {
                if bytes[at..at + 6] == *b"X\0:\0\\\0" {
                    bytes[at] = b'C';
                }
            }
            bytes
        };
        let mut all = Compared {
            keys: real.len(),
            keys_more: made.keys().filter(|path| !real.contains_key(*path)).count(),
            ..Compared::default()
        };
        for (path, values) in real {
            let Some(here) = made.get(path) else {
                all.keys_missing += 1;
                continue;
            };
            for (name, (kind, bytes)) in values {
                match here.get(name) {
                    None => all.missing += 1,
                    Some(value) if *value == (*kind, letter(bytes)) => all.same += 1,
                    Some(_) => all.other += 1,
                }
            }
        }
        all
    }

    /// The parts of the image's system, read out of it one after another.
    fn store(system: &crate::image::System<impl crate::image::Bytes>) -> testing::Files {
        let mut store = testing::Files::default();
        let parts = ["Windows", "WinSxS", "Manifests"];
        let packages = ["Windows", "servicing", "Packages"];
        for (path, into) in [(&parts, &mut store.parts), (&packages, &mut store.packages)] {
            for (name, file) in system.all_in(path).unwrap() {
                into.insert(name, file);
            }
        }
        let folders = system.names(&["Windows", "WinSxS"]).unwrap();
        let folder = crate::parts::newest_unpacker(folders).unwrap();
        let unpacker = system.at(&["Windows", "WinSxS", &folder, crate::parts::UNPACKER]);
        store.unpacker = unpacker.unwrap().unwrap();
        let editions: Vec<&str> = ["Windows"]
            .into_iter()
            .chain(crate::parts::EDITIONS.split('/'))
            .collect();
        store.editions = system.at(&editions).unwrap();
        let of_edition = crate::parts::edition::file(crate::kept::EDITION);
        let of_edition: Vec<&str> = ["Windows"]
            .into_iter()
            .chain(of_edition.split('/'))
            .collect();
        if let Some(file) = system.at(&of_edition).unwrap() {
            store
                .of_editions
                .insert(crate::kept::EDITION.to_owned(), file);
        }
        store
    }

    #[test]
    #[ignore = "needs the maker's image, whose path is in DSW_IMAGE"]
    fn w_fr4_made_settings_are_those_of_the_makers_image() {
        let image = std::env::var_os("DSW_IMAGE").expect("DSW_IMAGE is the path of an image");
        let system = Image::open(Path::new(&image)).unwrap();
        let system = system.system(crate::kept::EDITION).unwrap();
        let begun = std::time::Instant::now();
        let store = store(&system);
        println!("the image's parts were read in {:?}", begun.elapsed());
        let begun = std::time::Instant::now();
        let mut new = settings(
            &store,
            crate::kept::EDITION,
            release::SUPPORTED[0].build,
            &|_| {},
        )
        .unwrap();
        println!(
            "{} parts, {} values not understood, in {:?}",
            new.parts,
            new.left,
            begun.elapsed()
        );
        add_to_system(&mut new.system);
        add_to_software(&mut new.software, &release::SUPPORTED[0]);
        let edition = crate::kept::EDITION;
        assert!(add_edition(&mut new.system, &mut new.software, edition));
        // Which product it is, is the same as there.
        let there = system.read("system").unwrap().unwrap();
        let there = Hive::read(&there).unwrap();
        let product = r"ControlSet001\Control\ProductOptions";
        let there = there.key(product).unwrap();
        for name in ["OSProductPfn", "OSProductContentId"] {
            let ours = new.system.at(product).unwrap().value(name).unwrap();
            assert_eq!(ours.1, wide(&there.text(name).unwrap()), "{name}");
        }
        let mut made = [
            flat(&new.system.file("SYSTEM")),
            flat(&new.software.file("SOFTWARE")),
        ];
        let mut real =
            ["system", "software"].map(|name| flat(&system.read(name).unwrap().unwrap()));
        // A driver is in the same of the two files as there.
        let packages = |all: &Flat| -> Vec<String> {
            let names = all.keys();
            let names =
                names.filter_map(|path| path.strip_prefix(r"\driverdatabase\driverpackages\"));
            names
                .filter(|name| !name.contains('\\'))
                .map(str::to_owned)
                .collect()
        };
        let drivers = flat(&system.read("drivers").unwrap().unwrap());
        let ours = flat(&new.drivers.file("DRIVERS"));
        let theirs = [packages(&real[0]), packages(&drivers)];
        let ours = [packages(&made[0]), packages(&ours)];
        for (which, ours) in ours.iter().enumerate() {
            let same = ours
                .iter()
                .filter(|one| theirs[which].contains(one))
                .count();
            println!(
                "drivers: {same} of {} are there as well, which has {}",
                ours.len(),
                theirs[which].len()
            );
            let wrong: Vec<_> = ours
                .iter()
                .filter(|one| theirs[1 - which].contains(one))
                .collect();
            assert!(wrong.is_empty(), "{wrong:?}");
            assert!(same * 10 >= theirs[which].len() * 9);
        }
        // The lists of drivers were looked at above. The rest is what the installer of parts and apps wrote down of its own
        // work, which no part says.
        const APART: [&str; 4] = [
            r"\driverdatabase",
            r"\microsoft\windows\currentversion\sidebyside",
            r"\microsoft\windows\currentversion\component based servicing",
            r"\microsoft\windows\currentversion\appx",
        ];
        for all in made.iter_mut().chain(&mut real) {
            all.retain(|path, _| !APART.iter().any(|apart| path.starts_with(apart)));
        }
        for (real, made) in real.iter().zip(&made) {
            let compared = compare(real, made);
            println!("{compared:?}");
            let all = compared.same + compared.missing + compared.other;
            assert!(compared.same * 10 >= all * 9, "{compared:?}");
            let odd = compared.keys_missing + compared.keys_more;
            assert!(odd * 4 <= compared.keys, "{compared:?}");
        }
        let (real, made) = (started_first(&real[0]), started_first(&made[0]));
        let missing: Vec<_> = real
            .keys()
            .filter(|name| !made.contains_key(*name))
            .collect();
        let more: Vec<_> = made
            .keys()
            .filter(|name| !real.contains_key(*name))
            .collect();
        println!("started with the kernel: missing {missing:?}, more {more:?}");
        // One of them is another only when the disk asks for it, and the other is of old notebooks.
        assert_eq!(missing, ["bttflt", "pcmcia"]);
        for (name, what) in &made {
            assert!(real.get(name).is_none_or(|real| real == what), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "reads all parts of this computer's system"]
    fn w_fr4_the_settings_of_this_computers_system_are_made_of_its_parts() {
        let windows = crate::facts().windows.unwrap();
        let begun = std::time::Instant::now();
        use crate::parts::beside;
        use dsw_nt::closed;
        let programs = windows.folder.join("System32");
        let build: u32 = windows.build.parse().unwrap();
        let mut new =
            settings(&Installed(windows.folder), &windows.edition, build, &|_| {}).unwrap();
        // Parts of later releases are there as well, and one of each says another number.
        let about = new.software.key(r"Microsoft\Windows NT\CurrentVersion");
        for name in ["CurrentBuild", "CurrentBuildNumber"] {
            let (_, said) = about.value(name).unwrap();
            let all = || {
                // Which parts say one, for a computer that nobody can look at any more.
                let store = Installed(programs.parent().unwrap().to_owned());
                let common = common(&store.unpacker().unwrap()).unwrap();
                let parts = choose(&store, &common, &windows.edition, build, &|_| {}).unwrap();
                let parts = parts.into_iter().map(|one| one.file);
                let names = ["versioninfo", "enablement", "ekb"];
                let of_it = parts.filter(|file| names.iter().any(|name| file.contains(name)));
                let all = store.names(Told::Parts).unwrap().into_iter();
                let there = all.filter(|file| file.contains(&format!("_10.{build}.")));
                (of_it.collect::<Vec<_>>(), there.collect::<Vec<_>>())
            };
            assert!(
                *said == wide(&windows.build),
                "{name}: {said:?} by {:?}",
                all()
            );
        }
        // The part says what one of the editions that share it may do, the one with the most rights, and that edition's own
        // file says the same.
        const PRODUCT: &str = r"ControlSet001\Control\ProductOptions";
        let folder = programs.parent().unwrap();
        let said = |system: &Settings| {
            let (_, policy) = system.at(PRODUCT)?.value("ProductPolicy")?;
            Some(policy.clone())
        };
        let shared = said(&new.system).unwrap();
        let editions = fs::read_dir(folder.join("System32/spp/tokens/skus")).unwrap();
        let editions = editions.map(|one| one.unwrap().file_name().into_string().unwrap());
        let mut others = Vec::new();
        for edition in editions {
            let mut own = Settings::default();
            // Some only bring what others may use, and say nothing of an edition.
            if add_policy(&mut own, folder, &edition).is_err() {
                continue;
            }
            let Some(own) = said(&own) else {
                continue;
            };
            let (part, file) = (policy::values(&shared), policy::values(&own));
            let names: std::collections::BTreeSet<_> = part.keys().chain(file.keys()).collect();
            let differs = names
                .into_iter()
                .filter(|name| part.get(*name) != file.get(*name));
            let differs = differs.map(|name| (name.clone(), part.get(name), file.get(name)));
            let differs: Vec<_> = differs.map(|one| format!("{one:?}")).collect();
            others.push((differs.len(), own == shared, edition, differs));
        }
        others.sort();
        let is_one = others.iter().any(|(_, is_same, ..)| *is_same);
        // A server's part is not what this says, and nobody makes a guest of one: `source::choose` takes no such system.
        // What differs there from the nearest edition is told all the same.
        if !is_one {
            for (count, _, edition, differs) in others.iter().take(2) {
                println!("the part's policy and that of {edition} differ in {count}: {differs:#?}");
            }
        }
        assert!(is_one || windows.kind != "Client");
        add_policy(&mut new.system, folder, &windows.edition).unwrap();
        // The system has a list of its own of the products that there are.
        let list = fs::read(programs.join("pkeyhelper.dll")).unwrap();
        if add_edition(&mut new.system, &mut new.software, &windows.edition) {
            let product = new.system.at(PRODUCT).unwrap();
            for name in ["OSProductPfn", "OSProductContentId"] {
                let (_, said) = product.value(name).unwrap();
                assert!(list.windows(said.len()).any(|one| one == said), "{name}");
            }
        }
        // Without these no signature is trusted.
        let trusted = r"Microsoft\SystemCertificates\ROOT\Certificates";
        let trusted = new.software.at(trusted).unwrap();
        assert!(!trusted.keys.is_empty());
        let has_it = |one: &Settings| one.value("Blob").is_some_and(|(_, it)| !it.is_empty());
        assert!(trusted.keys.values().all(has_it));
        println!("{} kinds of rights not understood", give_rights(&mut new));
        let made = begun.elapsed();
        let len = new.system.file("SYSTEM").len() + new.software.file("SOFTWARE").len();
        let all = begun.elapsed();
        println!(
            "{} parts, {} values not understood, {len} bytes: read in {made:?}, all in {all:?}",
            new.parts, new.left
        );
        assert!(!started_first(&flat(&new.system.file("SYSTEM"))).is_empty());
        // Those that a session begins with, the program of the first start, and one with every kind of word in it.
        for name in [
            "dwm.exe",
            "LogonUI.exe",
            "cmd.exe",
            "explorer.exe",
            "notepad.exe",
        ] {
            let folder = programs.parent().unwrap();
            let file = fs::read(programs.join(name)).or_else(|_| fs::read(folder.join(name)));
            let file = file.unwrap();
            let at = |words: &[u8]| file.windows(words.len()).position(|one| one == words);
            let (begin, end) = (at(b"<assembly").unwrap(), at(b"</assembly>").unwrap());
            let manifest = std::str::from_utf8(&file[begin..end + b"</assembly>".len()]).unwrap();
            let processor = match cfg!(target_arch = "aarch64") {
                true => "arm64",
                false => "amd64",
            };
            let missing = beside::lacks(manifest, processor, &new.software).unwrap();
            assert_eq!(missing, [""; 0], "{name}");
        }
        for (name, settings) in [
            ("SYSTEM", &new.system),
            ("SOFTWARE", &new.software),
            ("DEFAULT", &new.default),
            ("NTUSER.DAT", &new.user),
            ("DRIVERS", &new.drivers),
        ] {
            let whole = dsw_nt::whole::check(&settings.file(name));
            whole.unwrap_or_else(|why| panic!("{name}: {why}"));
            // A guest ends at once where its first program may not read what it starts by.
            let closed = closed::to_the_system(&settings.file(name)).unwrap();
            println!("{name}: {} keys that the system may not read", closed.len());
            let needed = r"controlset001\control\session manager";
            let wrong = |path: &&String| path.is_empty() || path.starts_with(needed);
            let wrong: Vec<_> = closed.iter().filter(wrong).collect();
            assert!(wrong.is_empty(), "{name}: {wrong:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn w_fr4_one_program_makes_them_and_another_waits_for_it() {
        let path = std::env::temp_dir().join(format!("dsw-alone-{}", std::process::id()));
        let first = alone(&path, &|line| panic!("{line}")).unwrap();
        let (waits, waiting) = std::sync::mpsc::channel();
        let second = {
            let path = path.clone();
            let waits = std::sync::Mutex::new(waits);
            std::thread::spawn(move || {
                let says = |_: &str| waits.lock().unwrap().send(()).unwrap();
                alone(&path, &says).map(drop)
            })
        };
        // It says that it waits, and goes on when the first is done.
        waiting.recv().unwrap();
        assert!(!second.is_finished());
        drop(first);
        second.join().unwrap().unwrap();
        fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn w_fr8_no_account_of_this_computer_is_in_the_rights_of_a_key() {
        let mut new = New::default();
        // The rules are for the guest account and for the system.
        let key = new.software.key("A");
        key.rights = Some(b"D:P(D;;KA;;;LG)(A;;KA;;;SY)"[..].into());
        assert_eq!(give_rights(&mut new), 0);
        let given = new.software.at("A").unwrap().rights.clone().unwrap();
        let of_an_account = [0, 0, 0, 0, 0, 5, 21, 0, 0, 0];
        assert!(!given.windows(10).any(|part| part == of_an_account));
        let system = Rights::of_key(&of_text("D:P(A;;KA;;;SY)").unwrap()).unwrap();
        assert_eq!(Rights::of_key(&given), Some(system));
    }

    #[test]
    fn w_fr4_nothing_is_left_out_of_the_settings_but_in_a_build_for_looking() {
        let said = || Some(r"ControlSet001\Control\Own\Value".to_owned());
        assert_eq!(left_out(false, said()), None);
        assert_eq!(left_out(true, None), None);
        let expected = (r"ControlSet001\Control\Own".to_owned(), "Value".to_owned());
        assert_eq!(left_out(true, said()), Some(expected));
        let mut all = Settings::default();
        all.key("Own").number("Value", 1);
        assert!(all.key("Own").take("VALUE") && !all.key("Own").take("Value"));
        assert!(all.at("Own").unwrap().value("Value").is_none());
    }

    #[test]
    fn w_fr4_settings_that_were_made_are_kept_until_the_computers_parts_change() {
        let top = std::env::temp_dir().join(format!("dsw-made-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let folder = top.join("made");
        let system = top.join("Windows");
        for told in [Told::Parts, Told::Packages] {
            fs::create_dir_all(Installed(system.clone()).folder(told)).unwrap();
        }
        let made = || {
            let release = release::SUPPORTED[0];
            Made::new(
                system.clone(),
                release,
                "Professional".to_owned(),
                folder.clone(),
            )
        };
        // There is nothing to make them of.
        assert_eq!(made().file(SYSTEM), None);
        assert!(!folder.join(SYSTEM).exists() && !folder.join(STATE).exists());
        fs::write(folder.join(SYSTEM), "kept").unwrap();
        fs::write(folder.join(SOFTWARE), "too").unwrap();
        for name in [DEFAULT, USER, DRIVERS] {
            fs::write(folder.join(name), "").unwrap();
        }
        fs::write(folder.join(PLACES), "F\ta\tb\n").unwrap();
        assert_eq!(made().file(SYSTEM), None);
        fs::write(folder.join(STATE), made().state().unwrap()).unwrap();
        assert_eq!(made().file(SYSTEM).unwrap(), b"kept");
        assert_eq!(made().file(SOFTWARE).unwrap(), b"too");
        assert_eq!(made().file("sam"), None);
        assert_eq!(made().places(&|line| panic!("{line}")).unwrap().len(), 1);
        // What is there is not made again, and nothing is said.
        let ready = made().ready(&|line| panic!("{line}"));
        assert_eq!(ready, Ok(false));
        let other = Made::new(
            system.clone(),
            release::SUPPORTED[0],
            "Core".to_owned(),
            folder.clone(),
        );
        assert_eq!(other.file(SYSTEM), None);
        fs::remove_dir_all(top).unwrap();
    }
}
