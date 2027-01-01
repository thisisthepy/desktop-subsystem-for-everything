//! What a guest's disk has beside the files of this computer's system: the folders of a new system, the parts' files that
//! are elsewhere, and the settings that the guest begins with, which are its own to change.
//!
//! The settings are those of a new system, never this computer's. Some of them begin empty, as they do in the maker's own
//! image: the accounts, the secrets, and what the starts have written down.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use dsw_nt::linked::Files;
use dsw_nt::settings::Settings;
use dsw_nt::traced::{traced, Trace, APPS, DISPLAYS};
use dsw_volume::tree::{Name, Node, Times, Tree, Which, TOP};
use sha2::{Digest, Sha256};

use crate::parts::beside::WINNERS;
use crate::parts::made::Made;
use crate::parts::places::{Is, Place};
use crate::rights::{of_text, Rights};
use crate::{INPUT, SCREEN};

/// The file of the system's settings, below the top of the disk, with which the kernel begins.
pub const SYSTEM: &str = r"Windows\System32\config\SYSTEM";
/// What a file of settings has two of beside it, for what changed and is not in the file yet.
pub const LOGS: [&str; 2] = [".LOG1", ".LOG2"];

/// Those of the programs.
const PROGRAMS: &str = r"Windows\System32\config\SOFTWARE";

/// The files of settings: where each is in the guest, by which name whoever has them knows them, and whether a new system
/// has nothing in it.
const SETTINGS: [(&str, &str, bool); 9] = [
    (SYSTEM, "system", false),
    (PROGRAMS, "software", false),
    (r"Windows\System32\config\DEFAULT", "default", false),
    (r"Windows\System32\config\DRIVERS", "drivers", false),
    (r"Windows\System32\config\SAM", "sam", true),
    (r"Windows\System32\config\SECURITY", "security", true),
    (r"Windows\System32\config\ELAM", "elam", true),
    (r"Windows\System32\config\BBI", "bbi", true),
    (r"Users\Default\NTUSER.DAT", "ntuser.dat", false),
];

/// What the guest writes down of itself, each with a word for it. Only a build that is for looking for what a guest needs
/// has any.
fn traces() -> impl Iterator<Item = (&'static str, Trace)> {
    let all = [
        ("traced", "DSW_SCREEN_TRACE", DISPLAYS),
        ("apps-traced", "DSW_APP_TRACE", APPS),
    ];
    let is_asked = |name: &str| cfg!(feature = "leave-out") && std::env::var_os(name).is_some();
    let asked = all.into_iter().filter(move |(_, name, _)| is_asked(name));
    asked.map(|(word, _, trace)| (word, trace))
}

/// Whoever is told what goes on, a line at a time.
type Says<'a> = &'a (dyn Fn(&str) + Sync);

/// What a disk is given.
pub struct Given {
    pub places: Vec<Place>,
    /// Files with what they hold.
    pub files: Vec<(String, Vec<u8>)>,
}

/// Whoever has it.
pub trait Source: Send + Sync {
    /// What tells it from what the same one gives after a change, or another one. No blanks are in it.
    fn state(&self) -> Result<String, String>;
    fn given(&self, says: Says<'_>) -> Result<Given, String>;
}

/// A new system, made of the parts of this computer's. With `image` its settings are those in the maker's image.
pub struct New {
    pub made: Made,
    pub image: Option<PathBuf>,
}

impl Source for New {
    fn state(&self) -> Result<String, String> {
        let mut state = self.made.state().map_err(|why| why.to_string())?;
        if let Some(image) = &self.image {
            let failed = |why: io::Error| format!("{}: {why}", image.display());
            let file = fs::File::open(image).map_err(failed)?;
            state += &crate::identity::of(&file).map_err(failed)?;
        }
        // Another driver is another file on the disk.
        for (name, driver) in [("screen", SCREEN), ("input", INPUT)] {
            let sum = Sha256::digest(driver);
            let sum = sum.iter().take(8).map(|byte| format!("{byte:02x}"));
            state += &format!("-{name}-{}", sum.collect::<String>());
        }
        for (word, _) in traces() {
            state += &format!("-{word}");
        }
        Ok(state.replace(char::is_whitespace, "-"))
    }

    fn given(&self, says: Says<'_>) -> Result<Given, String> {
        let places = self.made.places(says)?;
        let mut files = match &self.image {
            Some(image) => {
                let image = crate::settings_of(image)?;
                settings(&WithOwnParts(&*image, &self.made), says)?
            }
            None => settings(&self.made, says)?,
        };
        for (path, driver) in [(dsw_nt::screen::PATH, SCREEN), (dsw_nt::input::PATH, INPUT)] {
            if !driver.is_empty() {
                files.push((format!(r"Windows\{path}"), driver.to_vec()));
            }
        }
        let first = (dsw_nt::disk::FIRST_FILE, dsw_nt::disk::first_file());
        files.push((first.0.to_owned(), first.1));
        let system = files.iter_mut().find(|(path, _)| path == SYSTEM);
        if let Some((_, system)) = system {
            for (_, trace) in traces() {
                *system = traced(system, &trace)?;
            }
        }
        Ok(Given { places, files })
    }
}

/// The settings of an image for the files of this computer's system. The two are of one release and not always of one
/// update, and the folder of a driver has a name that every update changes: the drivers' files are where the parts here say.
/// Libraries that are there side by side are found by their version, so these are the versions here. And all files are on
/// the guest's disk.
struct WithOwnParts<'a>(&'a dyn Files, &'a dyn Files);

impl Files for WithOwnParts<'_> {
    fn file(&self, name: &str) -> Option<Vec<u8>> {
        let mut file = self.0.file(name)?;
        if let Err(why) = dsw_nt::disk::on_the_guests_disk(&mut file) {
            eprintln!("the settings {name} of the image: {why}");
            return None;
        }
        let done = match name {
            "system" => dsw_nt::disk::with_drivers_of(&file, &self.1.file(name)?),
            "software" => dsw_nt::disk::with_versions_of(&file, &self.1.file(name)?, WINNERS),
            _ => return Some(file),
        };
        done.map_err(|why| eprintln!("the image's settings with the parts that are here: {why}"))
            .ok()
    }
}

/// The files of settings that a guest begins with, out of `files`.
fn settings(files: &dyn Files, says: Says<'_>) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut all = Vec::new();
    let own = dsw_nt::disk::OnDisk {
        has_screen: !SCREEN.is_empty(),
        has_input: !INPUT.is_empty(),
    };
    for (path, name, is_empty) in SETTINGS {
        let file = match files.file(name) {
            None if is_empty => Settings::default().file(&name.to_uppercase()),
            None => {
                says(&format!("nothing says what a new system has in {path}"));
                continue;
            }
            Some(file) if path == SYSTEM => dsw_nt::disk::for_a_start(&file, own)?,
            Some(file) if path == PROGRAMS => dsw_nt::disk::programs_for_a_start(&file)?,
            Some(file) => file,
        };
        // A kernel that finds something wrong stops, and says no more than a number.
        dsw_nt::whole::check(&file).map_err(|why| format!("the settings for {path}: {why}"))?;
        all.push((path.to_owned(), file));
        all.extend(LOGS.map(|log| (format!("{path}{log}"), Vec::new())));
    }
    Ok(all)
}

/// Writes the files below `folder`, each where the guest has it.
pub fn put(files: &[(String, Vec<u8>)], folder: &Path) -> io::Result<()> {
    for (path, bytes) in files {
        let path = folder.join(path);
        path.parent().map_or(Ok(()), fs::create_dir_all)?;
        fs::write(path, bytes)?;
    }
    Ok(())
}

/// The rights that `text` says (SDDL). This computer reads it, and takes its own accounts where it means the system's.
fn rights(text: &str) -> io::Result<Option<Rights>> {
    Ok(Rights::read(&of_text(text)?).map(Rights::without_accounts))
}

/// The tree, and where in it everything is.
struct Adds<'a> {
    tree: &'a mut Tree,
    inside: HashMap<(Which, String), Which>,
    /// The numbers of rights that were made: of those above, by what is said of its own, and whether for a folder.
    made: HashMap<(u32, Option<String>, bool), u32>,
    times: Times,
}

impl Adds<'_> {
    fn find(&self, path: &str) -> Option<Which> {
        let mut names = path.split('\\');
        names.try_fold(TOP, |folder, name| {
            self.inside.get(&(folder, name.to_lowercase())).copied()
        })
    }

    fn name(&mut self, folder: Which, of: Which, name: &str) {
        self.inside.insert((folder, name.to_lowercase()), of);
        self.tree.names.push(Name {
            folder,
            of,
            name: name.to_owned(),
        });
    }

    /// The rights of something in `folder`.
    fn rights(&mut self, folder: Which, own: Option<&str>, is_folder: bool) -> Result<u32, String> {
        let above = self.tree.nodes[folder as usize].rights;
        let key = (above, own.map(str::to_owned), is_folder);
        if let Some(known) = self.made.get(&key) {
            return Ok(*known);
        }
        let own = own.map(|own| rights(own).map_err(|why| format!("the rights {own}: {why}")));
        let above = Rights::read(&self.tree.rights[above as usize]);
        let above = above.ok_or("the rights of a folder are cut off")?;
        let bytes = above.below(own.transpose()?.flatten(), is_folder).bytes();
        let known = self.tree.rights.iter().position(|one| *one == bytes);
        let number = known.unwrap_or(self.tree.rights.len()) as u32;
        if known.is_none() {
            self.tree.rights.push(bytes);
        }
        self.made.insert(key, number);
        Ok(number)
    }

    /// The folder at `path`, which is made where it is not, with those above it.
    /// What several say of one folder holds together.
    fn folder(&mut self, path: &str, attributes: u32, own: Option<&str>) -> Result<Which, String> {
        if let Some(known) = self.find(path) {
            self.tree.nodes[known as usize].attributes |= attributes;
            return Ok(known);
        }
        let (above, name) = path.rsplit_once('\\').unwrap_or(("", path));
        let above = match above {
            "" => TOP,
            above => self.folder(above, 0, None)?,
        };
        let rights = self.rights(above, own, true)?;
        let which = self.tree.nodes.len() as Which;
        self.tree.nodes.push(Node {
            is_folder: true,
            attributes,
            times: self.times,
            rights,
            ..Node::default()
        });
        self.name(above, which, name);
        Ok(which)
    }
}

/// What Windows says of every file that was not kept elsewhere yet.
const ARCHIVE: u32 = 0x20;

/// Adds to `tree` what is given. A file with what it holds is below `folder` on this computer, and has no number: that is
/// how it is told from the system's own.
pub fn add(tree: &mut Tree, given: &Given, folder: &Path) -> Result<(), String> {
    let inside = tree.names.iter();
    let inside = inside.map(|one| ((one.folder, one.name.to_lowercase()), one.of));
    let mut adds = Adds {
        inside: inside.collect(),
        made: HashMap::new(),
        times: tree.nodes[TOP as usize].times,
        tree,
    };
    // One above another first, so that what is said of it holds for those below.
    let mut folders: Vec<_> = given.places.iter().collect();
    // Of two that tell of one folder, whoever says who may use it.
    folders.sort_by_key(|one| {
        let has_rights = matches!(
            &one.is,
            Is::Folder {
                rights: Some(_),
                ..
            }
        );
        (one.path.matches('\\').count(), !has_rights)
    });
    for one in folders {
        if let Is::Folder { attributes, rights } = &one.is {
            adds.folder(&one.path, *attributes, rights.as_deref())?;
        }
    }
    // Names of a part's file whose place has one of its own in the guest.
    let mut instead: HashMap<(Which, String), Which> = HashMap::new();
    let mut owned = HashSet::new();
    for one in &given.places {
        let Is::File { part, own } = &one.is else {
            continue;
        };
        // The part may be one that is only named here, and a file that two parts have is there once.
        let Some(of) = adds.find(&format!(r"Windows\WinSxS\{part}")) else {
            continue;
        };
        let known = adds.find(&one.path);
        let is_done = known.is_some_and(|known| own.is_none() || owned.contains(&known));
        if is_done || adds.tree.nodes[of as usize].is_folder {
            continue;
        }
        let (above, name) = one.path.rsplit_once('\\').unwrap_or(("", &one.path));
        let above = match above {
            "" => TOP,
            above => adds.folder(above, 0, None)?,
        };
        let Some(own) = own else {
            adds.name(above, of, name);
            continue;
        };
        let rights = adds.rights(above, own.rights.as_deref(), false)?;
        let which = adds.tree.nodes.len() as Which;
        // Its number is the part's, which says whose bytes it holds.
        adds.tree.nodes.push(Node {
            attributes: ARCHIVE | own.attributes,
            rights,
            ..adds.tree.nodes[of as usize].clone()
        });
        owned.insert(which);
        if known.is_none() {
            adds.name(above, which, name);
        } else {
            let key = (above, name.to_lowercase());
            adds.inside.insert(key.clone(), which);
            instead.insert(key, which);
        }
    }
    if !instead.is_empty() {
        let folders: HashSet<Which> = instead.keys().map(|(folder, _)| *folder).collect();
        let names = adds.tree.names.iter_mut();
        for one in names.filter(|one| folders.contains(&one.folder)) {
            if let Some(own) = instead.get(&(one.folder, one.name.to_lowercase())) {
                one.of = *own;
            }
        }
    }
    for (path, bytes) in &given.files {
        let (above, name) = path.rsplit_once('\\').unwrap_or(("", path));
        let above = match above {
            "" => TOP,
            above => adds.folder(above, 0, None)?,
        };
        let failed = |why: io::Error| format!("{}: {why}", folder.join(path).display());
        let written = fs::metadata(folder.join(path)).and_then(|it| it.modified());
        let times = time(written.map_err(failed)?);
        let rights = adds.rights(above, None, false)?;
        let which = adds.tree.nodes.len() as Which;
        adds.tree.nodes.push(Node {
            len: bytes.len() as u64,
            attributes: ARCHIVE,
            times: Times {
                made: times,
                written: times,
                changed: times,
                read: times,
            },
            rights,
            ..Node::default()
        });
        adds.name(above, which, name);
    }
    Ok(())
}

/// A time as Windows counts it.
fn time(it: std::time::SystemTime) -> u64 {
    /// From the year 1601 to 1970, in tenths of a microsecond.
    const BEFORE: u64 = 116_444_736_000_000_000;
    let since = it.duration_since(UNIX_EPOCH).unwrap_or_default();
    BEFORE + (since.as_nanos() / 100) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parts::places::Own;

    #[test]
    fn w_fr8_a_disk_gets_the_folders_and_the_settings_of_a_new_system() {
        let own = rights("O:SYG:SYD:P(A;OICI;FA;;;SY)").unwrap().unwrap();
        let guest = rights("O:LAG:SYD:P(D;OICI;FA;;;LG)(A;OICI;FA;;;SY)").unwrap();
        assert_eq!(guest.as_ref(), Some(&own));
        let folder = |id| Node {
            is_folder: true,
            id,
            ..Node::default()
        };
        let mut tree = Tree {
            nodes: vec![folder(0), folder(1), folder(2), folder(3)],
            names: Vec::new(),
            rights: vec![own.bytes()],
            extended: Vec::new(),
        };
        tree.nodes.push(Node {
            id: 4,
            len: 9,
            ..Node::default()
        });
        for (folder, of, name) in [
            (0, 1, "Windows"),
            (1, 2, "WinSxS"),
            (2, 3, "p"),
            (3, 4, "e.exe"),
        ] {
            tree.names.push(Name {
                folder,
                of,
                name: name.to_owned(),
            });
        }
        let place = |path: &str, is| Place {
            path: path.to_owned(),
            is,
        };
        let with = |rights: Option<&str>| Is::Folder {
            attributes: 2,
            rights: rights.map(str::to_owned),
        };
        let file = |part: &str| Is::File {
            part: part.to_owned(),
            own: None,
        };
        let own = |attributes, rights: Option<&str>| Is::File {
            part: r"p\e.exe".to_owned(),
            own: Some(Own {
                attributes,
                rights: rights.map(str::to_owned),
            }),
        };
        let top = std::env::temp_dir().join(format!("dsw-given-{}", std::process::id()));
        let given = Given {
            places: vec![
                place(r"Users\Default", with(None)),
                place("users", with(Some("D:P(A;OICI;GR;;;WD)"))),
                place(r"Windows\e.exe", file(r"p\e.exe")),
                place(r"Windows\none.exe", file(r"q\none.exe")),
                place(r"Users\desktop.ini", own(6, None)),
                // One that was there as another name of the part's.
                place(r"Windows\E.EXE", own(0, Some("D:P(A;;FA;;;BA)"))),
            ],
            files: vec![(r"Users\Default\NTUSER.DAT".to_owned(), b"user".to_vec())],
        };
        put(&given.files, &top).unwrap();
        add(&mut tree, &given, &top).unwrap();
        let names: Vec<_> = tree.names[4..]
            .iter()
            .map(|one| (&*one.name, one.of))
            .collect();
        assert_eq!(
            names,
            [
                ("users", 5),
                ("Default", 6),
                ("e.exe", 8),
                ("desktop.ini", 7),
                ("NTUSER.DAT", 9)
            ]
        );
        // Files of their own, which hold what the part's does.
        let part = tree.nodes[4].clone();
        for (which, attributes, said) in [
            (7, 0x26, "O:SYG:SYD:AI(A;ID;FR;;;WD)"),
            (8, 0x20, "D:P(A;;FA;;;BA)"),
        ] {
            let node = tree.nodes[which].clone();
            assert_eq!((node.id, node.len, node.attributes), (4, 9, attributes));
            let expected = rights(said).unwrap().unwrap().bytes();
            assert_eq!(tree.rights[node.rights as usize], expected);
        }
        assert_eq!((part.id, part.attributes), (4, 0));
        let told = tree.nodes[9].clone();
        assert_eq!((told.len, told.id, told.attributes), (4, 0, 0x20));
        // What is below has what the folder says for it.
        let said = &tree.rights[told.rights as usize];
        let expected = rights("O:SYG:SYD:AI(A;ID;FR;;;WD)").unwrap().unwrap();
        assert_eq!(*said, expected.bytes());
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn w_fr8_a_new_system_begins_without_accounts_and_secrets() {
        struct One;
        impl Files for One {
            fn file(&self, name: &str) -> Option<Vec<u8>> {
                (name == "system").then(dsw_nt::made::system)
            }
        }
        let missing = std::sync::Mutex::new(0);
        let all = settings(&One, &|_| *missing.lock().unwrap() += 1).unwrap();
        // Five files of settings, each with its two logs, and four that nobody has.
        assert_eq!((all.len(), *missing.lock().unwrap()), (15, 4));
        for (path, bytes) in &all {
            if LOGS.iter().any(|log| path.ends_with(log)) {
                assert!(bytes.is_empty());
                continue;
            }
            let hive = dsw_nt::hive::Hive::read(bytes).unwrap();
            let has_keys = !hive.key("").unwrap().keys().unwrap().is_empty();
            assert_eq!(has_keys, path == SYSTEM, "{path}");
        }
    }
}
