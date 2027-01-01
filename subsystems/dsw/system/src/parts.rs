//! What a system begins with, made of what its parts say of themselves.
//!
//! A system tells of each of its parts in a file (a manifest), and of which parts belong together in others
//! (packages). Every user may read them. They say what each part sets, so the settings of a new system come out
//! of them, without an image, and without the settings that this computer's system has by now: those hold its
//! accounts and what its users did, and are never opened.
//!
//! - [`packed`]: the files as their maker packs them.
//! - [`chosen`]: which parts a new system of an edition has, and which version of each.
//! - [`says`]: what a part sets.
//! - [`edition`]: what the edition sets of it otherwise.
//! - [`network`]: what a part has of the network.
//! - [`drivers`]: which drivers are for which devices, in the two files that a system has of that.
//! - [`places`]: which folders and files a part has, and where.
//! - [`apps`]: which apps a part has in packages.
//! - [`zones`]: the time zones as they are this year.
//! - [`made`]: the settings of all of them, kept for the guest.

pub mod apps;
pub mod beside;
pub mod chosen;
pub mod doors;
pub mod drivers;
pub mod edition;
pub mod events;
pub mod made;
pub mod network;
pub mod packed;
pub mod places;
pub mod policy;
pub mod says;
pub mod sockets;
pub mod unread;
pub mod zones;

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The two kinds of files that tell of parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    Parts,
    Packages,
}

/// Whoever hears how far reading them is: how many files were read.
pub type Hears<'a> = &'a (dyn Fn(usize) + Sync);

/// Where the files are that tell of a system's parts.
pub trait Store: Sync {
    fn names(&self, told: Told) -> io::Result<Vec<String>>;
    fn read(&self, told: Told, name: &str) -> io::Result<Vec<u8>>;
    /// A file of a part's own: `path` is the part's name and where it is in the part.
    fn of_part(&self, path: &str) -> io::Result<Vec<u8>>;
    /// The library of the system that unpacks them.
    fn unpacker(&self) -> io::Result<Vec<u8>>;
    /// The file that says which editions are made of another one. `None` for a system without it.
    fn editions(&self) -> io::Result<Option<Vec<u8>>>;
    /// The file that says what `edition` sets otherwise. `None` for a system without it.
    fn of_edition(&self, edition: &str) -> io::Result<Option<Vec<u8>>>;
}

/// The system that is installed in a folder.
pub struct Installed(pub PathBuf);

impl Installed {
    pub fn folder(&self, told: Told) -> PathBuf {
        self.0.join(match told {
            Told::Parts => "WinSxS/Manifests",
            Told::Packages => "servicing/Packages",
        })
    }

    /// The file at `path` in the system's folder, if there is one.
    fn any(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(self.0.join(path)) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(None),
            file => file.map(Some),
        }
    }
}

fn names(folder: PathBuf) -> io::Result<Vec<String>> {
    let entries = folder.read_dir()?;
    entries
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

impl Store for Installed {
    fn names(&self, told: Told) -> io::Result<Vec<String>> {
        names(self.folder(told))
    }

    fn read(&self, told: Told, name: &str) -> io::Result<Vec<u8>> {
        std::fs::read(self.folder(told).join(name))
    }

    fn of_part(&self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(self.0.join("WinSxS").join(path))
    }

    fn unpacker(&self) -> io::Result<Vec<u8>> {
        let top = self.0.join("WinSxS");
        let found = newest_unpacker(names(top.clone())?).ok_or(io::ErrorKind::NotFound)?;
        std::fs::read(top.join(found).join(UNPACKER))
    }

    fn editions(&self) -> io::Result<Option<Vec<u8>>> {
        self.any(EDITIONS)
    }

    fn of_edition(&self, edition: &str) -> io::Result<Option<Vec<u8>>> {
        self.any(&edition::file(edition))
    }
}

pub const UNPACKER: &str = "wcp.dll";
pub const EDITIONS: &str = "servicing/Editions/EditionMappings.xml";

/// The folder of the newest version of the part that has the unpacker, among `folders`.
pub fn newest_unpacker(folders: Vec<String>) -> Option<String> {
    let ours = folders.into_iter().filter_map(|folder| {
        // What is before the name is the processor's. A system has one for its own.
        let (processor, rest) = folder.split_once("_microsoft-windows-servicingstack_")?;
        if !matches!(processor, "amd64" | "arm64") {
            return None;
        }
        let version = version(rest.split('_').nth(1)?)?;
        Some((version, folder))
    });
    ours.max().map(|(_, folder)| folder)
}

pub type Version = [u32; 4];

/// The version `text` says, which has four numbers.
pub fn version(text: &str) -> Option<Version> {
    let numbers: Option<Vec<u32>> = text.split('.').map(|one| one.parse().ok()).collect();
    numbers?.try_into().ok()
}

/// Does `work` for each of `all` on all processors, and gives what came out in the order of `all`.
pub(crate) fn each<I: Sync, O: Send>(
    all: &[I],
    work: impl Fn(&I) -> Result<O, String> + Sync,
) -> Result<Vec<O>, String> {
    let next = AtomicUsize::new(0);
    let some = || -> Result<Vec<(usize, O)>, String> {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(one) = all.get(index) else {
                return Ok(done);
            };
            done.push((index, work(one)?));
        }
    };
    let processors = std::thread::available_parallelism().map_or(1, |count| count.get());
    let workers = processors.min(all.len());
    let done: Result<Vec<_>, String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..workers).map(|_| scope.spawn(some)).collect();
        let done = workers.into_iter().map(|worker| {
            let done = worker.join();
            done.unwrap_or_else(|why| std::panic::resume_unwind(why))
        });
        done.collect()
    });
    let mut done: Vec<_> = done?.into_iter().flatten().collect();
    done.sort_unstable_by_key(|(index, _)| *index);
    Ok(done.into_iter().map(|(_, out)| out).collect())
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::collections::BTreeMap;

    /// Files that tell of parts, in memory.
    #[derive(Default)]
    pub struct Files {
        pub parts: BTreeMap<String, Vec<u8>>,
        pub packages: BTreeMap<String, Vec<u8>>,
        pub of_parts: BTreeMap<String, Vec<u8>>,
        pub unpacker: Vec<u8>,
        pub editions: Option<Vec<u8>>,
        pub of_editions: BTreeMap<String, Vec<u8>>,
    }

    impl Files {
        fn of(&self, told: Told) -> &BTreeMap<String, Vec<u8>> {
            match told {
                Told::Parts => &self.parts,
                Told::Packages => &self.packages,
            }
        }
    }

    impl Store for Files {
        fn names(&self, told: Told) -> io::Result<Vec<String>> {
            Ok(self.of(told).keys().cloned().collect())
        }

        fn read(&self, told: Told, name: &str) -> io::Result<Vec<u8>> {
            let found = self.of(told).get(name).cloned();
            found.ok_or_else(|| io::ErrorKind::NotFound.into())
        }

        fn of_part(&self, path: &str) -> io::Result<Vec<u8>> {
            let found = self.of_parts.get(path).cloned();
            found.ok_or_else(|| io::ErrorKind::NotFound.into())
        }

        fn unpacker(&self) -> io::Result<Vec<u8>> {
            Ok(self.unpacker.clone())
        }

        fn editions(&self) -> io::Result<Option<Vec<u8>>> {
            Ok(self.editions.clone())
        }

        fn of_edition(&self, edition: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(self.of_editions.get(edition).cloned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr4_the_newest_version_is_by_its_numbers() {
        let folder = |version: &str| {
            format!("amd64_microsoft-windows-servicingstack_31bf_{version}_none_1a")
        };
        let mut folders = ["10.0.26100.1", "10.0.26100.10248", "10.0.26100.998"].map(folder);
        folders.sort();
        let newest = newest_unpacker([folders.to_vec(), vec!["other".to_owned()]].concat());
        assert_eq!(newest, Some(folder("10.0.26100.10248")));
        let on_arm = folder("10.0.26100.1").replace("amd64", "arm64");
        let of_old = folder("10.0.26100.2").replace("amd64", "x86");
        assert_eq!(newest_unpacker(vec![of_old, on_arm.clone()]), Some(on_arm));
        assert_eq!((version("1.2.3"), version("1.2.3.4.5")), (None, None));
    }

    #[test]
    fn w_fr4_what_is_done_by_many_is_in_order() {
        let all: Vec<u32> = (0..5000).collect();
        let doubled = each(&all, |one| Ok(one * 2)).unwrap();
        assert!(doubled.iter().zip(&all).all(|(out, one)| *out == one * 2));
        assert_eq!(doubled.len(), all.len());
        let failed = each(&all, |one| match one {
            7 => Err("seven".to_owned()),
            _ => Ok(()),
        });
        assert_eq!(failed, Err("seven".to_owned()));
    }
}
