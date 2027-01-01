//! The folders of a distribution's systems, as the process of its kernel has them.
//!
//! That process opens the files of a system itself, so its container is let into their folders, and the
//! kernel knows each by a name. It is started with those of every system there is on it then. One that is
//! added later gets its folders as it starts, and one that is moved or removed has them taken back first,
//! while the others go on.
//!
//! On Linux a container that runs is let into no folder but those in DSL's own ([`layout::distributions`]).
//! The files of a distribution that came later to a folder of the user's choice are opened by this
//! service then, for as long as the kernel runs, as those of the folders that the user shares.
//!
//! The pieces of a system that is not all there ([`system_pieces`]) are brought by this service, from
//! before the kernel has the folder until it was taken back.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use dsl_integration_protocol::{ChangeFeatures, Installed, Starts};
use dsx_files::feature_store::Looks;
use dsx_files::folder::{is_same_volume, Bringing, LentDisk, Offered};
use dsx_process::admissions::Admissions;
use dsx_window::notice_waiting;

use crate::systems::kernel_of;

use crate::kernel::{Distribution, DATA_FOLDER, OLD_FOLDER, SYSTEM_FILE, SYSTEM_FOLDER};
use crate::{data_files, features, layout, notices, place, system_pieces};

/// How the kernel's process has a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Had {
    /// It opens the files itself.
    Own,
    /// This service opens them.
    Offered,
}

/// A folder the kernel has, by the name it mounts it by.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Folder {
    name: String,
    path: PathBuf,
    had: Had,
}

/// What one kernel's process has.
pub struct Held {
    pieces: Arc<Pieces>,
    offered: Arc<Offered>,
    admissions: Admissions,
    now: Mutex<BTreeMap<String, Vec<Folder>>>,
}

/// What brings the pieces of the systems of every kernel that runs.
pub struct Pieces {
    state: PathBuf,
    brings: All,
    /// Held while a kernel gets a system's files, and while those of one that no kernel has change.
    giving: Mutex<()>,
}

/// Who brings the pieces of a system, and what looks after its features.
#[derive(Clone)]
struct Brings {
    by: Weak<Bringing>,
    looks: Looks,
    /// The volume that the system is on.
    path: PathBuf,
}

/// All of them, by the folders' names.
type All = Arc<Mutex<BTreeMap<String, Brings>>>;

/// Makes `bytes` of room for the distribution of the folder `name`: with what nobody uses of its own first, and
/// then with that of the others on the same volume. Whether there is any now.
fn make_room(all: &All, name: &str, bytes: u64) -> bool {
    let (own, others): (Vec<_>, Vec<_>) = {
        let all = all.lock().unwrap_or_else(PoisonError::into_inner);
        let all = all.iter().map(|(name, one)| (name.clone(), one.clone()));
        all.partition(|(one, _)| one == name)
    };
    let Some((_, own)) = own.into_iter().next() else {
        return false;
    };
    if own.looks.make_room(bytes) {
        return true;
    }
    let mut others = others.into_iter().map(|(_, one)| one);
    others.any(|one| is_same_volume(&own.path, &one.path) && one.looks.make_room(bytes))
}

/// The names and the places of a distribution's folders.
pub fn folders(of: &Distribution) -> Vec<(String, PathBuf)> {
    let old = of.old.as_ref().map(|old| (OLD_FOLDER, old));
    [(SYSTEM_FOLDER, &of.system), (DATA_FOLDER, &of.data)]
        .into_iter()
        .chain(old)
        .map(|(prefix, path)| (format!("{prefix}{}", of.id), path.clone()))
        .collect()
}

/// The distribution `id` for a start, with its files made ready. An error says why it cannot start.
fn ready(state: &Path, id: &str) -> Result<Distribution, String> {
    if place::is_changing(state, id) {
        return Err("it is being moved or removed; it can start after that".to_owned());
    }
    Ok(Distribution {
        id: id.to_owned(),
        system: layout::system(state, id),
        data: layout::data(state, id),
        old: data_files::ready(state, id).map_err(|why| why.to_string())?,
    })
}

/// The systems of `ids` that the kernel `kernel` is started with. One without its files is left out, and
/// says why when it is to start.
pub fn at_start(state: &Path, kernel: &str, ids: &[String]) -> Vec<Distribution> {
    let one = |id: &String| {
        ready(state, id)
            .inspect_err(|why| eprintln!("dsl-hostd: {id}: {why}"))
            .ok()
    };
    let its = ids.iter().filter(|id| kernel_of(id) == kernel);
    its.filter_map(one).collect()
}

/// Has the pieces of the folder `name`, when it is a system that comes in pieces, brought from now on.
/// `starts` says that its distribution is about to start.
fn bring(
    offered: &Offered,
    brings: &All,
    state: &Path,
    (name, path): (&str, &Path),
    starts: bool,
) -> io::Result<()> {
    let Some(id) = name.strip_prefix(SYSTEM_FOLDER) else {
        return Ok(());
    };
    let Some(by) = system_pieces::bringing(path)? else {
        return Ok(());
    };
    let looks = features::look_after(state, id, &by);
    if starts {
        by.hold_more();
        looks.starts();
    }
    notice_waiting::tell(id, &by, notices::program_beside());
    let one = Brings {
        by: Arc::downgrade(&by),
        looks: looks.clone(),
        path: path.to_owned(),
    };
    by.on_full({
        let (all, name) = (Arc::downgrade(brings), name.to_owned());
        move |bytes| {
            all.upgrade()
                .is_some_and(|all| make_room(&all, &name, bytes))
        }
    });
    // Before the kernel has the file, which may want room at once.
    let mut all = brings.lock().unwrap_or_else(PoisonError::into_inner);
    all.insert(name.to_owned(), one);
    drop(all);
    offered.bring(name, &format!("/{SYSTEM_FILE}"), Arc::clone(&by));
    // What a start may run, of which some did not come before DSL ended.
    by.have(system_pieces::not_here_to_start(path, &by)?.into_iter());
    if by.pieces().keeps_all() {
        // What did not come yet, as DSL ended before.
        by.have(0..by.pieces().count());
    }
    looks.look();
    Ok(())
}

impl Pieces {
    pub fn new(state: &Path) -> Pieces {
        Pieces {
            state: state.to_owned(),
            brings: All::default(),
            giving: Mutex::default(),
        }
    }

    fn giving(&self) -> MutexGuard<'_, ()> {
        self.giving.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user of a distribution installed something there ([`system_pieces::user_installed`]).
    pub fn user_installed(&self, installed: &Installed) -> Result<(), String> {
        let id = &installed.distribution;
        let by = self.by(id);
        // One that is there whole has nothing that could go.
        let Some(by) = by else {
            return Ok(());
        };
        system_pieces::user_installed(&layout::system(&self.state, id), &by, installed)
            .map_err(|why| format!("{id}: {why}"))
    }

    fn by(&self, id: &str) -> Option<Arc<Bringing>> {
        self.one(id).map(|(by, _)| by)
    }

    /// Changes the features of a distribution, and returns once that is done.
    pub fn change_features(&self, asked: &ChangeFeatures) -> Result<(), String> {
        let id = &asked.distribution;
        if let Some(by) = self.by(id) {
            return features::change_here(&self.state, id, Some(by), asked);
        }
        // No kernel gets the files meanwhile.
        let _giving = self.giving();
        if let Some(by) = self.by(id) {
            return features::change_here(&self.state, id, Some(by), asked);
        }
        features::change_here(&self.state, id, None, asked)
    }

    /// A distribution started, or ended: what nobody waits for may come now. Whether some of what it read could not come.
    pub fn has_started(&self, id: &str) -> bool {
        let one = self.one(id);
        one.is_some_and(|(by, looks)| {
            looks.started();
            by.go_on_with_more()
        })
    }

    /// Keeps the files that a start may run, with what this one read, and returns once all of it is there.
    pub fn may_start(&self, starts: &Starts) -> Result<(), String> {
        let id = &starts.distribution;
        let Some((by, looks)) = self.one(id) else {
            return Ok(());
        };
        let system = layout::system(&self.state, id);
        system_pieces::may_start(&system, &by, starts, looks.take_started())
            .map_err(|why| format!("{id}: {why}"))
    }

    fn one(&self, id: &str) -> Option<(Arc<Bringing>, Looks)> {
        let brings = self.brings.lock().unwrap_or_else(PoisonError::into_inner);
        let one = brings.get(&format!("{SYSTEM_FOLDER}{id}"))?;
        Some((one.by.upgrade()?, one.looks.clone()))
    }

    /// A distribution ended: something of it may not have been used for long.
    pub fn look_for_unused(&self, id: &str) {
        let brings = self.brings.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(one) = brings.get(&format!("{SYSTEM_FOLDER}{id}")) {
            one.looks.look();
        }
    }
}

impl Held {
    /// The kernel is started with the folders of `first`, of which it starts those of `starts`.
    pub fn new(
        pieces: &Arc<Pieces>,
        first: &[Distribution],
        starts: &[String],
        offered: Arc<Offered>,
        admissions: Admissions,
    ) -> Held {
        let _giving = pieces.giving();
        let (state, brings) = (&pieces.state, &pieces.brings);
        let own = |(name, path): (String, PathBuf), starts: bool| {
            if let Err(why) = bring(&offered, brings, state, (&name, &path), starts) {
                // The kernel cannot read it then, and says so as the distribution starts.
                eprintln!("dsl-hostd: {}: {why}", path.display());
            }
            Folder {
                name,
                path,
                had: Had::Own,
            }
        };
        let now = (first.iter())
            .map(|one| {
                let starts = starts.contains(&one.id);
                let all = folders(one).into_iter().map(|one| own(one, starts));
                (one.id.clone(), all.collect())
            })
            .collect();
        Held {
            pieces: Arc::clone(pieces),
            offered,
            admissions,
            now: Mutex::new(now),
        }
    }

    /// The process is gone, and with it what brought the pieces of its systems.
    pub fn over(&self) {
        let gone: Vec<_> = std::mem::take(&mut *self.now())
            .into_values()
            .flatten()
            .collect();
        let mut brings = (self.pieces.brings.lock()).unwrap_or_else(PoisonError::into_inner);
        for folder in gone {
            brings.remove(&folder.name);
        }
    }

    /// Lends the kernel a disk of the host's by the folder `name` ([`crate::disks`]).
    pub fn lend_disk(&self, name: &str, disk: LentDisk) -> Result<(), String> {
        let lent = self.offered.lend_disk(name, disk);
        lent.map_err(|why| format!("the kernel does not take the disk: {why}"))
    }

    /// Takes it back. The kernel's process has it no longer when this returns.
    pub fn take_disk(&self, name: &str) {
        self.offered.remove(name);
    }

    fn now(&self) -> MutexGuard<'_, BTreeMap<String, Vec<Folder>>> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the kernel have the folders of `id`, which is about to start.
    pub fn give(&self, id: &str) -> Result<(), String> {
        let _giving = self.pieces.giving();
        let mut now = self.now();
        if now.contains_key(id) {
            if let Some((by, looks)) = self.pieces.one(id) {
                by.hold_more();
                looks.starts();
            }
            return Ok(());
        }
        let mut given = Vec::new();
        for (name, path) in folders(&ready(&self.pieces.state, id)?) {
            match self.give_one(name, path) {
                Ok(folder) => given.push(folder),
                Err(why) => {
                    for folder in &given {
                        let _ = self.take_one(folder);
                    }
                    return Err(why);
                }
            }
        }
        now.insert(id.to_owned(), given);
        Ok(())
    }

    fn give_one(&self, name: String, path: PathBuf) -> Result<Folder, String> {
        bring(
            &self.offered,
            &self.pieces.brings,
            &self.pieces.state,
            (&name, &path),
            true,
        )
        .map_err(|why| format!("{}: {why}", path.display()))?;
        let given = self.have(&name, &path);
        if given.is_err() {
            self.offered.bring_no_more(&name);
        }
        given.map(|had| Folder { name, path, had })
    }

    /// Has the kernel have the folder at `path` by `name`, and says how it does.
    fn have(&self, name: &str, path: &Path) -> Result<Had, String> {
        let failed = |why: io::Error| format!("{}: {why}", path.display());
        let had = match self.admissions.let_in(path) {
            Ok(()) => {
                if let Err(why) = self.offered.lend(name, path) {
                    let _ = self.admissions.let_out(path);
                    return Err(failed(why));
                }
                Had::Own
            }
            Err(why) if why.kind() == io::ErrorKind::Unsupported => {
                self.offered.add(name, path).map_err(failed)?;
                Had::Offered
            }
            Err(why) => return Err(failed(why)),
        };
        Ok(had)
    }

    /// Has the kernel's process let go of the folders of `id`, whose disks the guest closed. While a
    /// file there is open nothing is taken back, and the error says so.
    pub fn take_back(&self, id: &str) -> Result<(), String> {
        let _giving = self.pieces.giving();
        let mut now = self.now();
        let Some(folders) = now.get(id) else {
            return Ok(());
        };
        for (at, folder) in folders.iter().enumerate() {
            let Err(why) = self.take_one(folder) else {
                continue;
            };
            let why = format!("{}: {why}", folder.path.display());
            // Those before it are had again, so the distribution can start as before.
            let mut left = folders[at..].to_vec();
            for gone in &folders[..at] {
                match self.give_one(gone.name.clone(), gone.path.clone()) {
                    Ok(folder) => left.push(folder),
                    Err(why) => eprintln!("dsl-hostd: {id}: {why}"),
                }
            }
            // One without all of them gets them anew at its next start.
            let whole = left.len() == folders.len();
            if whole {
                now.insert(id.to_owned(), left);
            } else {
                left.iter().for_each(|folder| drop(self.take_one(folder)));
                now.remove(id);
            }
            return Err(why);
        }
        now.remove(id);
        Ok(())
    }

    fn take_one(&self, folder: &Folder) -> io::Result<()> {
        match folder.had {
            Had::Offered => {
                self.offered.remove(&folder.name);
                Ok(())
            }
            Had::Own => {
                self.offered.take_back(&folder.name)?;
                self.admissions.let_out(&folder.path).inspect_err(|_| {
                    // The container still has it, and so has the kernel then.
                    let _ = bring(
                        &self.offered,
                        &self.pieces.brings,
                        &self.pieces.state,
                        (&folder.name, &folder.path),
                        false,
                    );
                    let _ = self.offered.lend(&folder.name, &folder.path);
                })
            }
        }
    }
}
