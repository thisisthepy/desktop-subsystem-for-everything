//! Makes and removes the files of a user's apps ([`super`] says which and where).
//!
//! Only the service calls this, and it runs with every right there is, while what the files show
//! comes from the apps. So each folder on the way is opened as itself and held while files are made
//! in it, a link among them is refused, and nothing an app gave is decoded here: a picture goes into
//! a file of resources as the bytes it came as, for whoever shows it to read with their own rights.

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use dsx_base::folder_access::make_folder_as;
use dsx_base::hex::encode as hex;
use dsx_exe_resources::{
    dib_image, icon_group, mui, png_icon, version_info, Resource, VersionStrings, ICON_GROUP_ID,
    LANG_EN_US, MAX_ICON_IMAGE_SIDE, RT_GROUP_ICON, RT_ICON, RT_RCDATA, RT_VERSION, VERSION_ID,
};
use dsx_files::safe_fs::{guard_below, make_below, read_plain_file, write_plain_file, GuardedDir};
use sha2::{Digest, Sha256};

use super::names::{file_name_within, folder_name, shown_name, without_mark};
use super::{Drawings, Note, Subsystem, GROUP_FOLDER, NOTE_NAME, PROCESS_FOLDER};

/// The largest file of an app's that is read back.
const LARGEST: u64 = 32 << 20;

/// How many earlier files of one name can be in use at once before no more are put aside.
const MOST_ASIDE: u32 = 64;

/// The longest path that every program and every call of Windows' takes, in the units it counts.
const LONGEST_PATH: usize = 259;

/// What a file that could not be removed yet ends with.
const ASIDE: &str = ".old";

/// The firewall's rules for the programs of apps ([`super::rules`]). They are the user's
/// to change once they are made.
pub trait Rules: Send + Sync {
    /// Makes the rules of the new program `program`, that of the app `app`.
    fn make(&self, program: &Path, app: &str) -> Result<(), String>;
    /// The rules of `from` are those of `to` now, as the user has left them, and carry the name
    /// `app`.
    fn follow(&self, from: &Path, to: &Path, app: &str) -> Result<(), String>;
    /// Removes every rule of `programs`.
    fn remove(&self, programs: &[PathBuf]) -> Result<(), String>;
}

/// Has Windows tell of the ends of the processes that run from apps' programs, by their file names
/// ([`super::ends`]).
pub trait Ends: Send + Sync {
    /// Android's processes may run from `program` from now on.
    fn comes(&self, program: &Path) -> Result<(), String>;
    /// None runs any more from some programs that were there.
    fn some_went(&self) -> Result<(), String>;
}

/// As DSA is removed, and in a test: what is set for all programs goes by itself.
pub struct Untold;

impl Ends for Untold {
    fn comes(&self, _program: &Path) -> Result<(), String> {
        Ok(())
    }

    fn some_went(&self) -> Result<(), String> {
        Ok(())
    }
}

/// What Android says of an app. What is `None` it did not say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Said {
    pub package: String,
    pub label: String,
    /// The app's icon as a list shows it, at most [`MAX_ICON_IMAGE_SIDE`] pixels wide and high.
    pub icon: Option<Vec<u8>>,
    /// The same icon in the size of a list's row, for the programs that have no window. They show `icon`
    /// where this is `None`.
    pub small_icon: Option<Vec<u8>>,
    /// What the app's window shows while it opens, and in its title bar.
    pub window: Option<(Vec<u8>, Vec<u8>)>,
    /// Whether this is the name a list shows. The name that comes with a window may be another, and
    /// counts only until there is one from a list.
    pub listed: bool,
    /// Whether only the window's program is made: nothing of this name runs in Android.
    pub window_only: bool,
}

/// An app's programs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Programs {
    pub window: PathBuf,
    pub process: PathBuf,
    /// What the other two are children of ([`dsx_process::above`]).
    pub group: PathBuf,
    /// Names the icon they show.
    pub icon: String,
}

/// One of an app's programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Window,
    Process,
    Group,
}

impl Part {
    const ALL: [Part; 3] = [Part::Window, Part::Process, Part::Group];

    /// Its folder in the app's folder `folder`.
    fn folder(self, folder: &Path) -> PathBuf {
        match self {
            Part::Window => folder.to_path_buf(),
            Part::Process => folder.join(PROCESS_FOLDER),
            Part::Group => folder.join(GROUP_FOLDER),
        }
    }

    /// Whether an app that `note` tells of has it.
    fn is_of(self, note: &Note) -> bool {
        self == Part::Window || !note.window_only
    }

    /// The mark in `note` of the installed program it was made from.
    fn stamp(self, note: &Note) -> &str {
        match self {
            Part::Window => &note.window,
            Part::Process => &note.process,
            Part::Group => &note.group,
        }
    }
}

impl Programs {
    fn of(&self, part: Part) -> &Path {
        match part {
            Part::Window => &self.window,
            Part::Process => &self.process,
            Part::Group => &self.group,
        }
    }
}

/// The pictures in an app's files. An empty one is none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Pictures {
    icon: Vec<u8>,
    small: Vec<u8>,
    splash: Vec<u8>,
    caption: Vec<u8>,
}

pub(super) fn digest(bytes: &[u8]) -> String {
    match bytes {
        [] => String::new(),
        bytes => hex(&Sha256::digest(bytes)),
    }
}

/// Whether `png` can be one of an app's pictures, and one of a program's icon.
fn picture(png: &[u8], of_program: bool) -> bool {
    if of_program && dib_image(png).is_some() {
        return true;
    }
    let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    png_icon(png).is_some()
        && (!of_program || (side(16) <= MAX_ICON_IMAGE_SIDE && side(20) <= MAX_ICON_IMAGE_SIDE))
}

/// The access list of a user's folder: administrators and the service write, the user reads and
/// runs, and so do the containers their programs run in, which Windows asks for as well as the
/// user. Another user does not see which apps this one has.
pub fn access_of(sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;{sid})(A;OICI;GRGX;;;AC)")
}

/// Makes the files of one user's apps. One at a time does.
pub struct Maker<'a> {
    subsystem: &'static Subsystem,
    /// The subsystem's own folder, with the programs.
    programs: PathBuf,
    /// The program that Android's kernel starts for each process.
    guest_program: PathBuf,
    /// The user's folder in it.
    root: PathBuf,
    access: String,
    rules: &'a dyn Rules,
    ends: &'a dyn Ends,
    /// What each installed program says of its language files, once it was read.
    configs: [OnceCell<Vec<u8>>; Part::ALL.len()],
}

impl<'a> Maker<'a> {
    /// Of the user `sid`, with the programs of `subsystem` in `programs`.
    pub fn of(
        subsystem: &'static Subsystem,
        programs: &Path,
        sid: &str,
        rules: &'a dyn Rules,
    ) -> Self {
        Self::with_access(subsystem, programs, sid, rules, access_of(sid))
    }

    /// [`Maker::of`], where the user's folder has the access list `access`.
    pub fn with_access(
        subsystem: &'static Subsystem,
        programs: &Path,
        sid: &str,
        rules: &'a dyn Rules,
        access: String,
    ) -> Self {
        Self {
            subsystem,
            programs: programs.to_path_buf(),
            guest_program: programs.join(subsystem.process),
            root: super::user_folder(programs, sid),
            access,
            rules,
            ends: &Untold,
            configs: Default::default(),
        }
    }

    /// Has the programs of the apps' processes be further names of `guest_program`, the very file
    /// that Android's kernel runs where an app has none. Every name of a file has the file's one
    /// access list, so the kernel's container, which is let into the folder of that file, may run
    /// these as well, and they are always of the kernel's own release.
    pub fn with_guest_program(mut self, guest_program: &Path) -> Self {
        self.guest_program = guest_program.to_path_buf();
        self
    }

    /// Has `ends` hear of the programs that Android's processes run from.
    pub fn with_ends(mut self, ends: &'a dyn Ends) -> Self {
        self.ends = ends;
        self
    }

    fn folder(&self, package: &str) -> PathBuf {
        self.root.join(folder_name(package))
    }

    /// Makes the user's folder and, in it, that of `package`, and holds them.
    fn hold(&self, package: &str) -> Result<Vec<GuardedDir>, String> {
        let all = super::apps_folder(&self.programs);
        let mut held = make_below(&self.programs, &all)?;
        make_folder_as(&self.root, &self.access)?;
        let languages = |folder: PathBuf| folder.join(mui::LANGUAGE_FOLDER);
        let folder = self.folder(package);
        held.extend(make_below(&self.root, &languages(folder.clone()))?);
        for part in [Part::Process, Part::Group] {
            held.extend(make_below(&folder, &languages(part.folder(&folder)))?);
        }
        Ok(held)
    }

    fn note(&self, package: &str) -> Option<Note> {
        super::note_in(&self.folder(package)).filter(|note| note.package == package)
    }

    /// The installed program that `part` is a further name of.
    fn template(&self, part: Part) -> PathBuf {
        match part {
            Part::Window => self.programs.join(self.subsystem.window),
            Part::Process => self.guest_program.clone(),
            Part::Group => self.programs.join(self.subsystem.group),
        }
    }

    /// How long the name of `package`'s programs can be, with the longest path of its files.
    fn room(&self, package: &str) -> usize {
        let folder = Part::Process.folder(&self.folder(package));
        let ends = format!("{}\\.exe.mui.{}{ASIDE}", mui::LANGUAGE_FOLDER, MOST_ASIDE);
        let taken = folder.to_string_lossy().encode_utf16().count() + 1 + ends.len();
        LONGEST_PATH.saturating_sub(taken)
    }

    /// The mark of the installed program that `part` is a name of.
    fn stamp_of(&self, part: Part) -> Result<String, String> {
        let file = self.template(part);
        stamp(&file).map_err(|why| format!("{}: {why}", file.display()))
    }

    fn made(&self, note: &Note) -> Programs {
        let folder = self.folder(&note.package);
        let of = |part: Part| part.folder(&folder).join(format!("{}.exe", note.name));
        Programs {
            window: of(Part::Window),
            process: of(Part::Process),
            group: of(Part::Group),
            icon: note.icon.clone(),
        }
    }

    /// Whether the files `note` tells of are all there, and of the installed programs.
    fn is_whole(&self, note: &Note) -> Result<bool, String> {
        let programs = self.made(note);
        for part in Part::ALL.into_iter().filter(|part| part.is_of(note)) {
            let program = programs.of(part);
            let there = [program.to_path_buf(), language_file(program)]
                .iter()
                .all(|file| fs::symlink_metadata(file).is_ok());
            if !there || self.stamp_of(part)? != part.stamp(note) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Makes the files show what `said` says, where they do not yet. `Ok` holds what could not be
    /// done and does not keep the programs from being used.
    pub fn follow(&self, said: &Said) -> Result<Vec<String>, String> {
        let package = &*said.package;
        if !(self.subsystem.is_app)(package) {
            return Err(format!("{package:?} is no name of an app"));
        }
        let _held = self.hold(package)?;
        let before = self.note(package);
        let whole = match &before {
            Some(note) => self.is_whole(note)?,
            None => false,
        };
        let mut pictures = match &before {
            Some(note) => self.pictures(note),
            None => Pictures::default(),
        };
        let mut note = before.clone().unwrap_or_default();
        note.package = package.to_owned();
        note.window_only = said.window_only && before.as_ref().is_none_or(|it| it.window_only);
        if said.listed || !note.listed {
            note.label = shown_name(package, &said.label);
            note.name = file_name_within(
                self.subsystem.mark,
                package,
                &said.label,
                self.room(package),
            );
            note.listed |= said.listed;
        }
        // One that Android could not draw this time takes no other's place.
        if let Some(icon) = (said.icon.as_ref()).filter(|png| picture(png, true)) {
            if *icon != pictures.icon {
                // What the window drew was the icon before this one.
                pictures = Pictures {
                    icon: icon.clone(),
                    ..Pictures::default()
                };
            }
            if let Some(small) = (said.small_icon.as_ref()).filter(|png| picture(png, true)) {
                pictures.small = small.clone();
            }
        }
        if let Some((splash, caption)) = &said.window {
            if picture(splash, false) {
                let caption = match picture(caption, false) {
                    true => caption.clone(),
                    // The same icon without the title bar's: the one known for it stays.
                    false if *splash == pictures.splash => pictures.caption.clone(),
                    false => Vec::new(),
                };
                pictures.splash = splash.clone();
                pictures.caption = caption;
            }
        }
        note.icon = digest(&pictures.icon);
        note.small = digest(&pictures.small);
        note.splash = digest(&pictures.splash);
        note.caption = digest(&pictures.caption);
        if whole && before.as_ref() == Some(&note) && (note.rules || note.window_only) {
            return Ok(Vec::new());
        }
        self.make(before.as_ref(), note, &pictures)
    }

    /// What the installed program of `part` says of its language files.
    fn config(&self, part: Part) -> Result<&[u8], String> {
        let known = &self.configs[part as usize];
        if let Some(config) = known.get() {
            return Ok(config);
        }
        let template = self.template(part);
        let config = (fs::read(&template).map_err(|why| why.to_string()))
            .and_then(|program| mui::config_of(&program))
            .map_err(|why| format!("{}: {why}", template.display()))?;
        Ok(known.get_or_init(|| config))
    }

    /// Makes the files that `note` and `pictures` tell of, and takes away what those of `before`
    /// have that these do not. The folders are held.
    fn make(
        &self,
        before: Option<&Note>,
        mut note: Note,
        pictures: &Pictures,
    ) -> Result<Vec<String>, String> {
        let folder = self.folder(&note.package);
        let programs = self.made(&note);
        let mut problems = Vec::new();
        let same_name = before.is_some_and(|before| before.name == note.name);
        for part in Part::ALL.into_iter().filter(|part| part.is_of(&note)) {
            let program = programs.of(part);
            // The name and the icon first: at no moment does the program show another's.
            let shows =
                language_file_of(self.subsystem, self.config(part)?, &note, pictures, part)?;
            put(&language_file(program), &shows)?;
            let then = before.map(|before| part.stamp(before));
            let now = self.stamp_of(part)?;
            if !(same_name && then == Some(&*now) && fs::symlink_metadata(program).is_ok()) {
                link(&self.template(part), program)?;
            }
            if part == Part::Process {
                // Before anything runs from it.
                if let Err(why) = self.ends.comes(program) {
                    problems.push(why);
                }
            }
        }
        note.window = self.stamp_of(Part::Window)?;
        note.process = self.stamp_of(Part::Process)?;
        note.group = self.stamp_of(Part::Group)?;
        let mut gone_name = false;
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        if let Some(before) = before.filter(|before| !same(&before.name, &note.name)) {
            let earlier = self.made(before);
            if note.rules {
                let to = &programs.process;
                if let Err(why) = (self.rules).follow(
                    &earlier.process,
                    to,
                    without_mark(self.subsystem.mark, &note.name),
                ) {
                    problems.push(why);
                }
            }
            // Only the user's shortcuts still name the window's.
            let gone = [earlier.process, earlier.group];
            for file in (gone.into_iter()).flat_map(|program| [language_file(&program), program]) {
                problems.extend(put_aside(&file).err());
            }
            note.older.push(before.name.clone());
            gone_name = true;
        }
        note.older.retain(|older| !same(older, &note.name));
        if !note.rules && !note.window_only {
            match self.rules.make(
                &programs.process,
                without_mark(self.subsystem.mark, &note.name),
            ) {
                Ok(()) => note.rules = true,
                Err(why) => problems.push(why),
            }
        }
        let text = serde_json::to_vec(&note).map_err(|why| why.to_string())?;
        write_plain_file(&folder.join(NOTE_NAME), &text)?;
        clear_aside(&folder);
        if gone_name {
            problems.extend(self.ends.some_went().err());
        }
        Ok(problems)
    }

    /// The pictures in the files `note` tells of, those that are the ones it names.
    fn pictures(&self, note: &Note) -> Pictures {
        let made = self.made(note);
        let read = |program: &Path| {
            let bytes = read_plain_file(&language_file(program), LARGEST);
            bytes.ok().flatten().unwrap_or_default()
        };
        let of = |bytes: &[u8], kind, id, named: &str| {
            (mui::resource(bytes, kind, id).ok().flatten())
                .filter(|found| !named.is_empty() && digest(found) == named)
                .map(<[u8]>::to_vec)
                .unwrap_or_default()
        };
        let window = read(&made.window);
        let taken = |kind, id, named: &str| of(&window, kind, id, named);
        let small = match note.small.is_empty() {
            true => Vec::new(),
            false => of(&read(&made.process), RT_ICON, 1, &note.small),
        };
        let drawn = |which: fn(Drawings) -> u16, named: &str| {
            let drawings = self.subsystem.drawings.map(which);
            drawings.map_or_else(Vec::new, |id| taken(RT_RCDATA, id, named))
        };
        Pictures {
            icon: taken(RT_ICON, 1, &note.icon),
            small,
            splash: drawn(|it| it.splash, &note.splash),
            caption: drawn(|it| it.caption, &note.caption),
        }
    }

    /// The programs of `package`, made again first when they are of another release of DSA's or not
    /// all there. `None` when it is no app of the user's.
    pub fn programs(&self, package: &str) -> Result<Option<Programs>, String> {
        let Some(note) = self.note(package) else {
            return Ok(None);
        };
        let name = file_name_within(
            self.subsystem.mark,
            package,
            &note.label,
            self.room(package),
        );
        // Also one whose name does not say yet that it is DSA's.
        if name != note.name || !self.is_whole(&note)? {
            let _held = self.hold(package)?;
            let pictures = self.pictures(&note);
            let mut again = note.clone();
            // A picture that is lost is one that Android has to send again.
            again.icon = digest(&pictures.icon);
            again.small = digest(&pictures.small);
            again.splash = digest(&pictures.splash);
            again.caption = digest(&pictures.caption);
            again.name = name;
            self.make(Some(&note), again.clone(), &pictures)?;
            return Ok(Some(self.made(&again)));
        }
        Ok(Some(self.made(&note)))
    }

    /// Whether anything was made for `package`.
    pub fn has(&self, package: &str) -> bool {
        self.note(package).is_some()
    }

    /// The programs of `package`, when they are of the installed release and show `label` and `icon` already.
    /// Nothing is made. An `icon` that no program can show counts as none.
    pub fn made_as(&self, package: &str, label: &str, icon: &[u8]) -> Option<Programs> {
        let note = self.note(package)?;
        let name = file_name_within(self.subsystem.mark, package, label, self.room(package));
        let icon = Some(icon).filter(|png| !png.is_empty() && picture(png, true));
        let is_same = note.name == name
            && note.label == shown_name(package, label)
            && icon.is_none_or(|icon| digest(icon) == note.icon)
            && self.is_whole(&note).unwrap_or(false);
        is_same.then(|| self.made(&note))
    }

    /// The packages that have files.
    pub fn packages(&self) -> Vec<String> {
        let Ok(folders) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        (folders.flatten())
            .filter_map(|folder| super::note_in(&folder.path()))
            .map(|note| note.package)
            .collect()
    }

    /// Whether no app has files.
    pub fn is_empty(&self) -> bool {
        let mut folders = fs::read_dir(&self.root).into_iter().flatten().flatten();
        !folders.any(|folder| super::note_in(&folder.path()).is_some())
    }

    /// Makes the files of every app again that are of another release of DSA's. Returns what went
    /// wrong.
    pub fn renew(&self) -> Vec<String> {
        (self.packages().iter())
            .filter_map(|package| self.programs(package).err())
            .collect()
    }

    /// No shortcut of the user's runs a program of an earlier name of `package` any more.
    pub fn shortcuts_followed(&self, package: &str) -> Result<(), String> {
        let Some(mut note) = self.note(package).filter(|note| !note.older.is_empty()) else {
            return Ok(());
        };
        let _held = self.hold(package)?;
        let folder = self.folder(package);
        for older in std::mem::take(&mut note.older) {
            let program = folder.join(format!("{older}.exe"));
            for file in [language_file(&program), program] {
                put_aside(&file)?;
            }
        }
        let text = serde_json::to_vec(&note).map_err(|why| why.to_string())?;
        write_plain_file(&folder.join(NOTE_NAME), &text)?;
        clear_aside(&folder);
        Ok(())
    }

    /// Only `installed` are the user's apps: the files and the rules of every other go. Returns
    /// what is left, and why.
    pub fn keep(&self, installed: &BTreeSet<&str>) -> Vec<String> {
        // A program that nothing of Android runs from is no app's, whatever asks under it.
        let asking = self
            .packages()
            .into_iter()
            .filter(|package| !installed.is_empty() && (self.subsystem.is_asked_under)(package));
        let kept: BTreeSet<String> = (installed.iter().map(|package| package.to_string()))
            .chain(asking)
            .map(|package| folder_name(&package).to_lowercase())
            .collect();
        let gone: Vec<PathBuf> = (fs::read_dir(&self.root).into_iter().flatten().flatten())
            .filter(|it| !kept.contains(&it.file_name().to_string_lossy().to_lowercase()))
            .map(|it| it.path())
            .collect();
        if gone.is_empty() {
            return Vec::new();
        }
        let programs: Vec<PathBuf> = (gone.iter())
            .filter_map(|folder| super::note_in(folder))
            .map(|note| self.made(&note).process)
            .collect();
        // The note says of which programs the rules are, so it stays until they are gone.
        if let Err(why) = self.rules.remove(&programs) {
            return vec![why];
        }
        let _held = match guard_below(&self.programs, &self.root) {
            Ok(held) => held,
            Err(why) => return vec![why],
        };
        let mut left: Vec<String> = (gone.iter())
            .filter_map(|folder| remove_folder(folder).err())
            .collect();
        left.extend(self.ends.some_went().err());
        left
    }

    /// Removes everything of the user's.
    pub fn clear(&self) -> Vec<String> {
        if fs::symlink_metadata(&self.root).is_err() {
            return Vec::new();
        }
        let mut problems = self.keep(&BTreeSet::new());
        let removed = guard_below(&self.programs, &super::apps_folder(&self.programs))
            .and_then(|_held| remove_folder(&self.root));
        problems.extend(removed.err());
        problems
    }
}

/// What the program at `file` is: a program put in its place by another release differs in it, and
/// a further name of the same one does not.
pub fn stamp(file: &Path) -> io::Result<String> {
    let it = fs::metadata(file)?;
    let changed = (it.modified()?.duration_since(UNIX_EPOCH)).map_or(0, |since| since.as_nanos());
    Ok(format!("{}-{changed}", it.len()))
}

/// The file beside `program` that Windows takes its name and icon from.
fn language_file(program: &Path) -> PathBuf {
    let mut name = program.file_name().unwrap_or_default().to_owned();
    name.push(".mui");
    program.with_file_name(mui::LANGUAGE_FOLDER).join(name)
}

/// The bytes of that file, for the installed program that says `config` of its language files.
fn language_file_of(
    subsystem: &Subsystem,
    config: &[u8],
    note: &Note,
    pictures: &Pictures,
    part: Part,
) -> Result<Vec<u8>, String> {
    let of = |kind, id, data| Resource {
        kind,
        id,
        language: LANG_EN_US,
        data,
    };
    let strings = VersionStrings {
        description: note.label.clone(),
        product: subsystem.product.to_owned(),
        company: subsystem.company.to_owned(),
        internal_name: note.package.clone(),
        version: subsystem.version.to_owned(),
    };
    let mut resources = vec![of(
        RT_VERSION,
        VERSION_ID,
        version_info(&strings, LANG_EN_US),
    )];
    let icon = match part {
        Part::Process | Part::Group if !pictures.small.is_empty() => &pictures.small,
        _ => &pictures.icon,
    };
    // One that an earlier release scaled down is a bitmap.
    if let Some(icon) = png_icon(icon).or_else(|| dib_image(icon)) {
        resources.push(of(RT_ICON, 1, icon.data.clone()));
        resources.push(of(RT_GROUP_ICON, ICON_GROUP_ID, icon_group(&[icon], 1)));
    }
    if let Some(drawings) = subsystem.drawings.filter(|_| part == Part::Window) {
        // What the window shows as it opens. The app's icon does until its window was drawn once.
        let splash = match pictures.splash.is_empty() {
            true if png_icon(&pictures.icon).is_some() => &pictures.icon,
            _ => &pictures.splash,
        };
        for (id, png) in [
            (drawings.splash, splash),
            (drawings.caption, &pictures.caption),
        ] {
            if !png.is_empty() {
                resources.push(of(RT_RCDATA, id, png.clone()));
            }
        }
    }
    mui::language_file(config, &resources)
}

/// Puts `bytes` in the place of `file`, which somebody may be reading.
fn put(file: &Path, bytes: &[u8]) -> Result<(), String> {
    if read_plain_file(file, LARGEST).ok().flatten().as_deref() == Some(bytes) {
        return Ok(());
    }
    put_aside(file)?;
    write_plain_file(file, bytes)
}

/// Gives `template` the further name `program`, in the place of whatever has it.
fn link(template: &Path, program: &Path) -> Result<(), String> {
    put_aside(program)?;
    fs::hard_link(template, program).map_err(|why| {
        format!(
            "giving {} the name {}: {why}",
            template.display(),
            program.display()
        )
    })
}

/// Takes away the file at `path`. One that is in use gets out of the way, and is removed the next
/// time the app's files change.
fn put_aside(path: &Path) -> Result<(), String> {
    let why = match fs::remove_file(path) {
        Ok(()) => return Ok(()),
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(why) => why,
    };
    let aside = |number: u32| {
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{number}{ASIDE}"));
        path.with_file_name(name)
    };
    // One that is in use there keeps its place.
    match (0..MOST_ASIDE).any(|number| fs::rename(path, aside(number)).is_ok()) {
        true => Ok(()),
        false => Err(format!("removing {}: {why}", path.display())),
    }
}

/// Removes what was put aside in an app's folder and nobody uses any more.
fn clear_aside(folder: &Path) {
    let folders = Part::ALL.map(|part| part.folder(folder));
    let languages = folders.each_ref().map(|it| it.join(mui::LANGUAGE_FOLDER));
    for folder in languages.iter().chain(&folders) {
        for file in fs::read_dir(folder).into_iter().flatten().flatten() {
            if file.file_name().to_string_lossy().ends_with(ASIDE) {
                let _ = fs::remove_file(file.path());
            }
        }
    }
}

/// Removes the folder at `path` with all in it. A link in it goes, and what it leads to stays.
fn remove_folder(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => {
            Err(format!("removing {}: {why}", path.display()))
        }
        _ => Ok(()),
    }
}
