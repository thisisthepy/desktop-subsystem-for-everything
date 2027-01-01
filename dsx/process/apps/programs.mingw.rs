//! Each app's own programs: its window's and its processes', named after the app and signed by who made the
//! subsystem.
//!
//! Windows' task manager, its firewall and other programs that tell programs apart go by the file
//! a process runs from. So every app has files in a folder of its own, one for each program, and
//! each is a further name (a hard link) of a program the subsystem installed ([`Subsystem`]):
//!
//! ```text
//! <programs>\apps\<user>\<app>\<App> (DSA).exe                 its window
//! <programs>\apps\<user>\<app>\en-US\<App> (DSA).exe.mui       its name and icon
//! <programs>\apps\<user>\<app>\process\<App> (DSA).exe         its processes
//! <programs>\apps\<user>\<app>\process\en-US\<App> (DSA).exe.mui
//! <programs>\apps\<user>\<app>\group\<App> (DSA).exe           what the others are below
//! <programs>\apps\<user>\<app>\group\en-US\<App> (DSA).exe.mui
//! <programs>\apps\<user>\<app>\made.json                      what they were made from
//! ```
//!
//! The name says whose the program is, as Windows has settings that go by a file name alone
//! ([`ends`]). The desktop shows the app's own name, from the file beside the program.
//!
//! Not a byte of the program differs, so its signature holds, and processes of all apps share its
//! pages in memory. What Windows shows comes from the file of resources beside it
//! ([`dsx_exe_resources::mui`]), which holds nothing to run.
//!
//! Here is how the files are made and what they are called. Which apps there are, and when their files are
//! made, is the subsystem's to say. Only somebody with an administrator's rights makes them ([`maker`]), as
//! nobody else may write there: a program at a place anybody may write to could be another.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[path = "programs/ends.mingw.rs"]
pub mod ends;
#[path = "programs/maker.mingw.rs"]
pub mod maker;
#[path = "programs/names.rs"]
pub mod names;
#[path = "programs/rules.mingw.rs"]
pub mod rules;

pub use maker::{Ends, Maker, Programs, Rules, Said};

/// The folder of the apps' own programs, in the folder of the subsystem's.
pub const APPS_FOLDER: &str = "apps";

/// The folder of the program of an app's processes, in the app's.
pub const PROCESS_FOLDER: &str = "process";

/// The folder of the program that groups an app's processes, in the app's.
pub const GROUP_FOLDER: &str = "group";

/// The numbers of the resources with the pictures that a window's program draws itself.
#[derive(Debug, Clone, Copy)]
pub struct Drawings {
    pub splash: u16,
    pub caption: u16,
}

/// Whose apps they are.
#[derive(Debug)]
pub struct Subsystem {
    /// What its programs have behind the app's name, in brackets: `DSA`.
    pub mark: &'static str,
    /// What Windows shows of a program beside the app's name.
    pub product: &'static str,
    pub company: &'static str,
    pub version: &'static str,
    /// The files of the installed programs that an app's are further names of: its window's, its
    /// processes' and the one both are below.
    pub window: &'static str,
    pub process: &'static str,
    pub group: &'static str,
    /// The program that Windows starts before one of the processes is ended ([`ends`]).
    pub notice: &'static str,
    /// The resources of the window's program with what it draws as it opens and in its title bar. `None`
    /// where the program is told both.
    pub drawings: Option<Drawings>,
    /// Whether an identifier is one that an app of the guest's can have.
    pub is_app: fn(&str) -> bool,
    /// Whether an identifier is of a program that something is only asked under. Nothing of the guest runs
    /// from it, so it stays whichever apps there are.
    pub is_asked_under: fn(&str) -> bool,
}

/// The note in an app's folder of what its files were made from.
const NOTE_NAME: &str = "made.json";

/// What an app's files were made from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Note {
    pub package: String,
    /// The app's name, and the one its programs have.
    pub label: String,
    pub name: String,
    /// Whether the name is the one a launcher shows.
    pub(crate) listed: bool,
    /// The digests of the pictures.
    pub(crate) icon: String,
    pub(crate) small: String,
    pub(crate) splash: String,
    pub(crate) caption: String,
    /// The marks of the installed programs the files are names of.
    pub(crate) window: String,
    pub(crate) process: String,
    pub(crate) group: String,
    /// The earlier names of the window's program that a shortcut may still run.
    pub(crate) older: Vec<String>,
    /// Whether nothing of the guest runs under this name: only a question is asked under it.
    pub(crate) window_only: bool,
    /// Whether the firewall's rules were made. They are the user's from then on.
    pub(crate) rules: bool,
}

/// The folder of all apps' programs, where DSA's are in `programs`.
pub fn apps_folder(programs: &Path) -> PathBuf {
    programs.join(APPS_FOLDER)
}

/// The folder of the programs of the apps of the user `sid`.
pub fn user_folder(programs: &Path, sid: &str) -> PathBuf {
    apps_folder(programs).join(sid)
}

/// The note in the app's folder `folder`.
pub fn note_in(folder: &Path) -> Option<Note> {
    let text = std::fs::read(folder.join(NOTE_NAME)).ok()?;
    serde_json::from_slice(&text).ok()
}

/// The window program of `package` in the folder of a user's apps, `apps`, if it is there.
pub fn window_program(apps: &Path, package: &str) -> Option<PathBuf> {
    let folder = apps.join(names::folder_name(package));
    let note = note_in(&folder).filter(|note| note.package == package)?;
    let program = folder.join(format!("{}.exe", note.name));
    program.is_file().then_some(program)
}

/// The app whose window program is at `program`: its package and its name. `None` when it is no
/// app's.
pub fn app_of(program: &Path) -> Option<(String, String)> {
    let note = note_in(program.parent()?)?;
    Some((note.package, note.label))
}

/// Whether the program at `program` draws its app with `icon_png`, as the guest gave it for a window.
pub fn draws(program: &Path, icon_png: &[u8]) -> bool {
    let note = program.parent().and_then(note_in);
    note.is_some_and(|note| !note.splash.is_empty() && note.splash == maker::digest(icon_png))
}

/// Whether the app of the window program `program` has another of an earlier name still.
pub fn has_older(program: &Path) -> bool {
    let note = program.parent().and_then(note_in);
    note.is_some_and(|note| !note.older.is_empty())
}

/// Whether the program at `program` is a name of the one at `installed`: of this release of the subsystem's.
pub fn is_current(program: &Path, installed: &Path) -> bool {
    (maker::stamp(program).ok()).is_some_and(|own| maker::stamp(installed).ok() == Some(own))
}

/// Removes the programs of every user's apps and their rules, as the subsystem is uninstalled
/// from `programs`. Returns what is left.
pub fn clear(subsystem: &'static Subsystem, programs: &Path, rules: &dyn Rules) -> Vec<String> {
    let folder = apps_folder(programs);
    let users: Vec<String> = (std::fs::read_dir(&folder).into_iter().flatten().flatten())
        .filter_map(|user| user.file_name().into_string().ok())
        .collect();
    let mut left: Vec<String> = (users.iter())
        .flat_map(|user| Maker::of(subsystem, programs, user, rules).clear())
        .collect();
    match std::fs::remove_dir(&folder) {
        Err(why) if why.kind() != std::io::ErrorKind::NotFound => {
            left.push(format!("removing {}: {why}", folder.display()));
        }
        // Setup could not remove the subsystem's own folder while this one was in it.
        _ => drop(std::fs::remove_dir(programs)),
    }
    left
}
