//! Which of the host's folders and drives each distribution sees.
//!
//! The definitions are the same for every distribution, and the values are each one's own: they
//! are kept in the distribution's folder of the state and go with it. What was not chosen has
//! the default, which is on, except in a sandbox: there nothing of the host is seen until the
//! user turns it on.
//!
//! [`Sharing`] is what they see while DSL runs. This service opens the files itself for the process of
//! each kernel ([`Offered`]), which is offered what its own distribution sees and nothing else. Its container is let into none of these folders, so one is
//! there the moment it is turned on and closed the moment it is turned off.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dsl_integration_protocol::shares::{Place, Seen, DRIVES, FOLDER};
use dsx_base::number::number;
use dsx_files::file_share::{ShareHost, FOLDERS};
use dsx_files::folder::{Offered, EVERY_DRIVE};

use super::{lock, say};
use crate::systems::kernel_of;
use crate::{layout, own_settings};

/// The word the drives are chosen by.
pub const ALL_DRIVES: &str = "drives";

/// What each distribution sees, by its id.
pub type AllShares = BTreeMap<String, Shares>;

/// What the user chose for one distribution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    /// The drives, or a standard folder's name, and whether it is seen.
    pub known: BTreeMap<String, bool>,
    /// The user's own folders of the host.
    pub folders: Vec<PathBuf>,
    /// Whether the distribution's own file turns the drives off, which counts until they are chosen.
    drives_first_off: bool,
}

impl Chosen {
    /// What `text` of a settings file says. A line this build does not know is left out.
    pub fn parse(text: &str) -> Chosen {
        let mut chosen = Chosen::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("folder", path)) => chosen.add(Path::new(path)),
                Some((name, value)) if is_known(name) => {
                    chosen.known.insert(name.to_owned(), value == "on");
                }
                _ => {}
            }
        }
        chosen
    }

    fn to_text(&self) -> String {
        let known = self
            .known
            .iter()
            .map(|(name, on)| format!("{name}={}\n", if *on { "on" } else { "off" }));
        let folders = self
            .folders
            .iter()
            .map(|path| format!("folder={}\n", path.display()));
        known.chain(folders).collect()
    }

    /// What the user chose for the distribution `id`.
    pub fn read(state: &Path, id: &str) -> Chosen {
        let text = std::fs::read_to_string(layout::settings(state, id)).unwrap_or_default();
        let mut chosen = Chosen::parse(&text);
        chosen.drives_first_off = own_settings::first(state, id).drives == Some(false);
        chosen
    }

    pub fn write(&self, state: &Path, id: &str) -> io::Result<()> {
        let path = layout::settings(state, id);
        dsx_files::file_write::replace_on_disk(&path, self.to_text().as_bytes(), "new")
    }

    fn add(&mut self, path: &Path) {
        if path.is_absolute() && !self.folders.iter().any(|known| known == path) {
            self.folders.push(path.to_owned());
        }
    }

    /// Turns the drives, a standard folder or a folder of the user's on or off.
    pub fn set(&mut self, what: &str, on: bool) -> Result<(), String> {
        if let Some(name) = known_name(what) {
            self.known.insert(name.to_owned(), on);
            return Ok(());
        }
        let path = Path::new(what);
        if !path.is_absolute() || what.contains(['\n', '\r']) {
            return Err(format!(
                "{what:?} is neither {ALL_DRIVES}, one of {}, nor the whole path of a folder",
                FOLDERS.join(", ")
            ));
        }
        if on {
            if !path.is_dir() {
                return Err(format!("{what} is not a folder"));
            }
            self.add(path);
        } else {
            self.folders.retain(|known| known != path);
        }
        Ok(())
    }

    /// Whether `name` (the drives or a standard folder) is seen.
    pub fn is_on(&self, name: &str, sandbox: bool) -> bool {
        let first = !sandbox && !(self.drives_first_off && name == ALL_DRIVES);
        self.known.get(name).copied().unwrap_or(first)
    }
}

fn known_name(what: &str) -> Option<&'static str> {
    std::iter::once(ALL_DRIVES)
        .chain(FOLDERS)
        .find(|name| name.eq_ignore_ascii_case(what))
}

fn is_known(name: &str) -> bool {
    known_name(name) == Some(name)
}

/// One folder of the host's as a distribution sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Folder {
    /// The name the kernel mounts it by.
    name: String,
    path: PathBuf,
    place: Place,
}

/// What one distribution sees of the host's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shares {
    drives: bool,
    folders: Vec<Folder>,
}

impl Shares {
    /// What a distribution sees now for which the user chose this.
    pub(super) fn now(chosen: &Chosen) -> Shares {
        let host = host_folders();
        let find = |name: &str| host.as_ref().and_then(|host| host.folder(name));
        Shares::of(chosen, super::is_sandbox(), &find)
    }

    fn of(chosen: &Chosen, sandbox: bool, standard: &dyn Fn(&str) -> Option<PathBuf>) -> Shares {
        let mut folders: Vec<Folder> = Vec::new();
        let mut add = |path: PathBuf, place: Place| {
            // Two of one name would be mounted over each other: the first is seen.
            if path.is_dir() && !folders.iter().any(|known| known.place == place) {
                let name = format!("{FOLDER}{:016x}", number(path.to_string_lossy().as_bytes()));
                folders.push(Folder { name, path, place });
            }
        };
        for name in FOLDERS {
            if chosen.is_on(name, sandbox) {
                if let Some(path) = standard(name) {
                    add(path, Place::Standard(name.to_owned()));
                }
            }
        }
        for path in &chosen.folders {
            if let Some(name) = path.file_name() {
                let name = name.to_string_lossy().into_owned();
                add(path.clone(), Place::Named(name));
            }
        }
        Shares {
            drives: chosen.is_on(ALL_DRIVES, sandbox),
            folders,
        }
    }

    /// Whether the drives are seen.
    pub(super) fn drives(&self) -> bool {
        self.drives
    }

    /// The name the kernel mounts each folder it sees by, and where that folder is.
    pub(super) fn mounted(&self) -> impl Iterator<Item = (&str, &Path)> + '_ {
        let folders = self.folders.iter();
        folders.map(|folder| (folder.name.as_str(), folder.path.as_path()))
    }

    /// The host's file or folder `path` as the guest is told of it: the name the kernel mounts
    /// the folder it is in by, and the way from there.
    pub fn told(&self, path: &Path) -> Option<String> {
        self.told_with(path, &dsx_files::folder::every_drive)
    }

    fn told_with(
        &self,
        path: &Path,
        every_drive: &dyn Fn() -> Vec<(String, PathBuf)>,
    ) -> Option<String> {
        let below = |name: &str, first: Option<&str>, root: &Path| {
            let rest = path.strip_prefix(root).ok()?;
            let names: Option<Vec<&str>> = first
                .map(Some)
                .into_iter()
                .chain(rest.iter().map(|name| name.to_str()))
                .collect();
            Some(format!("{name}:{}", names?.join("/")))
        };
        // The folder the file is deepest in, so its owner and mode are the same however it is
        // opened.
        let mut folders: Vec<&Folder> = self.folders.iter().collect();
        folders.sort_by_key(|folder| std::cmp::Reverse(folder.path.components().count()));
        if let Some(told) = folders
            .iter()
            .find_map(|folder| below(&folder.name, None, &folder.path))
        {
            return Some(told);
        }
        if !self.drives {
            return None;
        }
        let mut drives = every_drive();
        drives.sort_by_key(|(_, root)| std::cmp::Reverse(root.components().count()));
        drives
            .iter()
            .find_map(|(name, root)| below(DRIVES, Some(name), root))
    }

    /// The folders of the host it takes, by the name the kernel mounts each by.
    fn folders(&self) -> impl Iterator<Item = (String, PathBuf)> + '_ {
        let drives = self.drives.then(|| (DRIVES.into(), EVERY_DRIVE.into()));
        let folders = self.folders.iter();
        drives
            .into_iter()
            .chain(folders.map(|folder| (folder.name.clone(), folder.path.clone())))
    }

    /// The words the guest is told it with, for the distribution `id`.
    fn words(&self, id: &str) -> BTreeSet<String> {
        let drives = self.drives.then(|| Seen::Drives {
            distribution: id.to_owned(),
        });
        let folders = self.folders.iter().map(|folder| Seen::Folder {
            distribution: id.to_owned(),
            folder: folder.name.clone(),
            place: folder.place.clone(),
        });
        drives
            .into_iter()
            .chain(folders)
            .map(|seen| seen.word())
            .collect()
    }
}

/// The user's standard folders on this host.
pub(super) fn host_folders() -> Option<Box<dyn ShareHost>> {
    #[cfg(windows)]
    {
        let sid = dsx_base::user::current_user_sid().ok()?;
        Some(Box::new(dsx_files::file_share::host::UserFolders::new(
            &sid,
        )))
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: it takes nothing and cannot fail.
        let uid = unsafe { libc::getuid() };
        let folders = dsx_files::file_share::host::UserFolders::for_uid(uid).ok()?;
        Some(Box::new(folders))
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?.into();
        Some(Box::new(dsx_files::file_share::host::MacFolders { home }))
    }
}

/// What every distribution sees while DSL runs.
pub struct Sharing {
    state: PathBuf,
    /// What each kernel that runs is offered.
    offered: Mutex<BTreeMap<String, Arc<Offered>>>,
    seen: Mutex<AllShares>,
    /// Held by whoever changes what is seen, until the guest has it so.
    switching: Mutex<()>,
}

/// The folders that the systems of `kernel` take. One folder that two of them see is one of the kernel's.
fn taken(all: &AllShares, kernel: &str) -> BTreeMap<String, PathBuf> {
    let its = all.iter().filter(|(id, _)| kernel_of(id) == kernel);
    its.flat_map(|(_, shares)| shares.folders()).collect()
}

fn offer(offered: &Offered, name: &str, path: &Path) {
    if let Err(why) = offered.add(name, path) {
        say(&format!("{} is not shared: {why}", path.display()));
    }
}

impl Sharing {
    /// What `distributions` see by their choices in `state`.
    pub fn new(state: &Path, distributions: &[String]) -> Sharing {
        let seen: AllShares = distributions
            .iter()
            .map(|id| (id.clone(), Shares::now(&Chosen::read(state, id))))
            .collect();
        Sharing {
            state: state.to_owned(),
            offered: Mutex::default(),
            seen: Mutex::new(seen),
            switching: Mutex::default(),
        }
    }

    /// Where the choices are kept.
    pub(crate) fn state(&self) -> &Path {
        &self.state
    }

    /// What opens the files for the process of `kernel`, which is about to start.
    pub fn kernel_starts(&self, kernel: &str) -> Arc<Offered> {
        let _one_at_a_time = lock(&self.switching);
        let offered = Arc::new(Offered::new());
        for (name, path) in taken(&lock(&self.seen), kernel) {
            offer(&offered, &name, &path);
        }
        lock(&self.offered).insert(kernel.to_owned(), Arc::clone(&offered));
        offered
    }

    /// Its process is gone.
    pub fn kernel_is_gone(&self, kernel: &str) {
        let _one_at_a_time = lock(&self.switching);
        lock(&self.offered).remove(kernel);
    }

    /// The words that tell the guest what the distribution `id` sees as it starts.
    pub fn words(&self, id: &str) -> Vec<String> {
        let seen = lock(&self.seen);
        let words = seen.get(id).map(|shares| shares.words(id));
        words.into_iter().flatten().collect()
    }

    /// The host's file `path` as `distribution` is told of it ([`Shares::told`]).
    pub fn told(&self, distribution: &str, path: &Path) -> Option<String> {
        let shares = lock(&self.seen).get(distribution).cloned();
        shares?.told(path)
    }

    /// The other systems on the kernel of `distribution`, which see the same folders.
    pub fn others(&self, distribution: &str) -> Vec<String> {
        let seen = lock(&self.seen);
        let is_other =
            |id: &&String| *id != distribution && kernel_of(id) == kernel_of(distribution);
        seen.keys().filter(is_other).cloned().collect()
    }

    pub fn has(&self, distribution: &str) -> bool {
        lock(&self.seen).contains_key(distribution)
    }

    /// Turns `what` on or off for `distribution`, now and from now on. `tell` has the guest take
    /// the first words' mounts away and make the second's, and waits until it did.
    ///
    /// What is turned off is closed for the kernel's process before the guest hears of it, unless
    /// another system of the same kernel still sees it.
    pub fn switch(
        &self,
        distribution: &str,
        what: &str,
        on: bool,
        tell: impl FnOnce(Vec<String>, Vec<String>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.switch_with(distribution, Some((what, on)), &Shares::now, tell)
    }

    /// These are the distributions from now on. One that is new is off, and so is one that is gone.
    pub fn set_installed(&self, distributions: &[String]) {
        let _one_at_a_time = lock(&self.switching);
        let before = lock(&self.seen).clone();
        let seen = |id: &String| {
            let shares = before.get(id).cloned();
            shares.unwrap_or_else(|| Shares::now(&Chosen::read(&self.state, id)))
        };
        let after: AllShares = (distributions.iter())
            .map(|id| (id.clone(), seen(id)))
            .collect();
        for (kernel, offered) in lock(&self.offered).iter() {
            let (had, has) = (taken(&before, kernel), taken(&after, kernel));
            for (name, path) in has.iter().filter(|(name, _)| !had.contains_key(*name)) {
                offer(offered, name, path);
            }
            for name in had.keys().filter(|name| !has.contains_key(*name)) {
                offered.remove(name);
            }
        }
        *lock(&self.seen) = after;
    }

    /// Has `distribution` see what its settings say by now. Its own file, which may turn the drives
    /// off, is read as it starts. `tell` is as in [`Sharing::switch`].
    pub fn read_again(
        &self,
        distribution: &str,
        tell: impl FnOnce(Vec<String>, Vec<String>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.switch_with(distribution, None, &Shares::now, tell)
    }

    fn switch_with(
        &self,
        distribution: &str,
        what: Option<(&str, bool)>,
        now: &dyn Fn(&Chosen) -> Shares,
        tell: impl FnOnce(Vec<String>, Vec<String>) -> Result<(), String>,
    ) -> Result<(), String> {
        let _one_at_a_time = lock(&self.switching);
        let before = lock(&self.seen).clone();
        let was = (before.get(distribution))
            .ok_or_else(|| format!("{distribution} is not installed"))?
            .words(distribution);
        let mut chosen = Chosen::read(&self.state, distribution);
        if let Some((what, on)) = what {
            chosen.set(what, on)?;
        }
        let shares = now(&chosen);
        let is = shares.words(distribution);
        let mut after = before.clone();
        after.insert(distribution.to_owned(), shares);

        let kernel = kernel_of(distribution);
        let (had, has) = (taken(&before, kernel), taken(&after, kernel));
        // A kernel that does not run is offered it as it starts. A folder that cannot be is refused now.
        let offered = lock(&self.offered).get(kernel).cloned();
        let offered = offered.unwrap_or_else(|| Arc::new(Offered::new()));
        let mut added: Vec<&String> = Vec::new();
        let mut done = Ok(());
        for (name, path) in has.iter().filter(|(name, _)| !had.contains_key(*name)) {
            done = (offered.add(name, path)).map_err(|e| format!("{}: {e}", path.display()));
            if done.is_err() {
                break;
            }
            added.push(name);
        }
        let done = done.and_then(|()| {
            if what.is_none() {
                return Ok(());
            }
            let settings = layout::settings(&self.state, distribution);
            (chosen.write(&self.state, distribution))
                .map_err(|e| format!("{}: {e}", settings.display()))
        });
        if done.is_err() {
            // Nothing changed then, for the kernel's process either.
            for name in added {
                offered.remove(name);
            }
            return done;
        }
        for name in had.keys().filter(|name| !has.contains_key(*name)) {
            offered.remove(name);
        }
        *lock(&self.seen) = after;
        let removed: Vec<String> = was.difference(&is).cloned().collect();
        let added: Vec<String> = is.difference(&was).cloned().collect();
        if removed.is_empty() && added.is_empty() {
            return Ok(());
        }
        tell(removed, added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("dsl-shares-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn x_fr21_a_sandbox_sees_nothing_until_it_is_turned_on() {
        let documents = folder("a");
        let standard = |name: &str| (name == "Documents").then(|| documents.clone());
        let new = Chosen::default();
        assert_eq!(Shares::of(&new, true, &standard), Shares::default());
        let seen = Shares::of(&new, false, &standard);
        assert!(seen.drives);
        assert_eq!(seen.folders.len(), 1);

        let mut chosen = Chosen::default();
        chosen.set("documents", true).unwrap();
        let seen = Shares::of(&chosen, true, &standard);
        assert!(!seen.drives);
        assert_eq!(seen.folders[0].place, Place::Standard("Documents".into()));
        std::fs::remove_dir_all(documents).unwrap();
    }

    #[test]
    fn x_fr20_each_distribution_has_its_own_choices() {
        let state = folder("b");
        let mut chosen = Chosen::default();
        chosen.set("Music", false).unwrap();
        chosen.set(state.to_str().unwrap(), true).unwrap();
        chosen.write(&state, "one").unwrap();
        assert_eq!(Chosen::read(&state, "one"), chosen);
        assert_eq!(Chosen::read(&state, "two"), Chosen::default());
        chosen.set(state.to_str().unwrap(), false).unwrap();
        assert!(chosen.folders.is_empty());
        assert!(chosen.set("work", true).is_err());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr21_a_folder_two_systems_of_a_kernel_see_is_shared_once() {
        let work = folder("c");
        let mut chosen = Chosen::default();
        chosen.set(work.to_str().unwrap(), true).unwrap();
        let shares = Shares::of(&chosen, true, &|_| None);
        let all: AllShares = [("a", shares.clone()), ("a+z", shares.clone())]
            .map(|(id, shares)| (id.to_owned(), shares))
            .into();
        // Another kernel is offered none of it.
        assert!(taken(&all, "b").is_empty());
        let taken = taken(&all, "a");
        assert_eq!(taken.len(), 1);
        assert_ne!(shares.words("a"), shares.words("a+z"));

        let inside = work.join("x").join("y.txt");
        let told = shares.told_with(&inside, &Vec::new).unwrap();
        assert_eq!(told, format!("{}:x/y.txt", taken.keys().next().unwrap()));
        assert_eq!(shares.told_with(&std::env::temp_dir(), &Vec::new), None);
        std::fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn x_fr21_a_folder_is_switched_while_dsl_runs() {
        let state = folder("d");
        let work = state.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let path = work.to_str().unwrap();
        let none = |id: &str| (id.to_owned(), Shares::default());
        let sharing = Sharing {
            state: state.clone(),
            offered: Mutex::default(),
            seen: Mutex::new([none("a"), none("a+z"), none("b")].into()),
            switching: Mutex::default(),
        };
        let (offered, others) = (sharing.kernel_starts("a"), sharing.kernel_starts("b"));
        let now = |chosen: &Chosen| Shares::of(chosen, true, &|_| None);
        let switch = |id: &str, on| {
            let mut told = (Vec::new(), Vec::new());
            let done = sharing.switch_with(id, Some((path, on)), &now, |removed, added| {
                told = (removed, added);
                Ok(())
            });
            done.map(|()| told)
        };
        let name = || taken(&lock(&sharing.seen), "a").into_keys().next();
        let (removed, added) = switch("a", true).unwrap();
        assert_eq!((removed.len(), added.len()), (0, 1));
        assert_eq!(sharing.words("a"), added);
        assert!(sharing.words("b").is_empty());
        assert!(sharing.told("a", &work.join("x")).is_some());
        assert_eq!(sharing.told("b", &work.join("x")), None);
        let shared = name().unwrap();
        assert!(offered.add(&shared, &work).is_err());
        assert!(!others.remove(&shared), "another kernel has it");

        // Turned on again nothing changes, and off for one it stays for the other.
        assert_eq!(switch("a", true).unwrap(), (Vec::new(), Vec::new()));
        switch("a+z", true).unwrap();
        assert_eq!(switch("a", false).unwrap(), (added, Vec::new()));
        assert!(offered.add(&shared, &work).is_err());
        assert!(Chosen::read(&state, "a").folders.is_empty());

        // Nobody sees it: the kernel's process has it no more.
        switch("a+z", false).unwrap();
        assert!(!offered.remove(&shared));
        assert!(switch("c", true).is_err());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr21_a_file_of_a_drive_is_told_by_the_drives_name() {
        let shares = Shares {
            drives: true,
            folders: Vec::new(),
        };
        let root = std::env::temp_dir();
        let drives = || vec![("c".to_owned(), root.clone())];
        let told = shares.told_with(&root.join("a b").join("c.txt"), &drives);
        assert_eq!(told.as_deref(), Some("drives:c/a b/c.txt"));
    }

    #[test]
    fn l_fr19_a_file_of_the_guests_turns_the_drives_off_for_its_distribution_alone() {
        let state = folder("e");
        let now = |chosen: &Chosen| Shares {
            drives: chosen.is_on(ALL_DRIVES, false),
            folders: Vec::new(),
        };
        let sees = |id: &str| (id.to_owned(), now(&Chosen::read(&state, id)));
        let sharing = Sharing {
            state: state.clone(),
            offered: Mutex::default(),
            seen: Mutex::new([sees("a"), sees("b")].into()),
            switching: Mutex::default(),
        };
        let says = |drives| {
            let read = own_settings::Settings {
                drives,
                ..Default::default()
            };
            own_settings::keep_first(&state, "a", &read).unwrap();
            let mut told = None;
            let done = sharing.switch_with("a", None, &now, |removed, added| {
                told = Some((removed.len(), added.len()));
                Ok(())
            });
            done.map(|()| told).unwrap()
        };
        assert_eq!(says(Some(true)), None);
        assert_eq!(says(Some(false)), Some((1, 0)));
        assert!(sharing.words("a").is_empty());
        assert_eq!(sharing.words("b").len(), 1);
        // What the user chooses on the host counts first, on and off.
        let choose = |on| sharing.switch_with("a", Some((ALL_DRIVES, on)), &now, |_, _| Ok(()));
        choose(true).unwrap();
        assert_eq!(says(Some(false)), None);
        assert_eq!(sharing.words("a").len(), 1);
        choose(false).unwrap();
        assert_eq!(says(Some(true)), None);
        assert!(sharing.words("a").is_empty());
        std::fs::remove_dir_all(state).unwrap();
    }
}
