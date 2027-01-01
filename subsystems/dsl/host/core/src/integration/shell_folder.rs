//! The folder `dsl shell` starts in: the host's current folder as the distribution has it, or the
//! one `--cd` names.
//!
//! The paths are the core's rule between host and guest ([`to_guest_path`]). What is in a drive is
//! under `/mnt`, as with `wsl.exe`. A folder the distribution sees while it does not see the
//! drives has a place in the user's home that only the guest knows, so it is named to the guest by
//! the name the kernel mounts it by. A folder below `\\dsx\<id>` is one of the distribution's own.

use std::cmp::Reverse;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};

use dsx_files::file_share::FOLDERS;
use dsx_process::terminal::{to_guest_path, to_host_path, PathPlaces, SharedFolder, Sharing};

use super::shares::{host_folders, Chosen, Shares};
use crate::programs::SHOWN_AT;

/// Where the guest has the drives.
pub(crate) const DRIVES_AT: &str = "/mnt";

/// The folder a shell is asked to start in, as the local API says it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folder {
    /// Empty for the user's home in the guest.
    pub at: String,
    /// Whether the shell starts in the home, and says so, when the guest has no such folder.
    pub or_home: bool,
}

/// What of the host's one distribution sees, and how the host writes its paths.
pub struct Places {
    /// The name of each drive, and where it is.
    drives: Vec<(String, PathBuf)>,
    drives_on: bool,
    /// The folders it sees: the name the kernel mounts each by, and where it is.
    seen: Vec<(String, PathBuf)>,
    /// The standard folders that are turned off.
    off: Vec<(String, PathBuf)>,
    /// The host user's home.
    home: Option<String>,
    /// Where the host shows the distribution's own files, if it does.
    shown_at: Option<String>,
    separator: char,
}

impl Places {
    /// What the distribution `id` sees, as the user chose it.
    pub fn of(state: &Path, id: &str) -> Places {
        let chosen = Chosen::read(state, id);
        let shares = Shares::now(&chosen);
        let host = host_folders();
        let off = FOLDERS
            .iter()
            .filter(|name| !chosen.is_on(name, super::is_sandbox()))
            .filter_map(|name| Some((name.to_string(), host.as_ref()?.folder(name)?)))
            .collect();
        Places {
            drives: dsx_files::folder::every_drive(),
            drives_on: shares.drives(),
            seen: shares
                .mounted()
                .map(|(name, path)| (name.to_owned(), path.to_owned()))
                .collect(),
            off,
            home: std::env::var("HOME").ok(),
            shown_at: cfg!(windows).then(|| shown_at(id)),
            separator: MAIN_SEPARATOR,
        }
    }

    /// The guest's path for the host's `path`, when that is one of the files of the distribution's own.
    fn own(&self, path: &str) -> Option<String> {
        let places = PathPlaces {
            view_root: Some(self.shown_at.clone()?),
            separator: self.separator,
            ..PathPlaces::default()
        };
        to_guest_path(path, &places).ok()
    }

    /// The guest's path for the host's `path`, or why the guest does not see it.
    pub(crate) fn guest(&self, path: &str) -> Result<String, String> {
        if let Some(own) = self.own(path) {
            return Ok(own);
        }
        // The deepest first: a drive may be in another's folders, and so may a shared folder.
        let deepest = |folders: &[(String, PathBuf)], sharing: Sharing| {
            let mut folders: Vec<SharedFolder> = folders
                .iter()
                .map(|(name, root)| SharedFolder {
                    name: name.clone(),
                    host: root.to_string_lossy().into_owned(),
                    sharing: sharing.clone(),
                })
                .collect();
            folders.sort_by_key(|folder| Reverse(Path::new(&folder.host).components().count()));
            folders
        };
        let places = |root: &str, shared| PathPlaces {
            view_root: None,
            shared_roots: vec![root.to_owned()],
            shared,
            separator: self.separator,
        };
        if self.drives_on {
            let drives = places(DRIVES_AT, deepest(&self.drives, Sharing::On));
            if let Ok(guest) = to_guest_path(path, &drives) {
                return Ok(guest);
            }
        }
        // What is seen comes before what is off: a folder that is off may be in one that is seen.
        let mut folders = deepest(&self.seen, Sharing::On);
        folders.extend(deepest(&self.off, Sharing::Off));
        if !self.drives_on {
            folders.extend(deepest(&self.drives, Sharing::Off));
        }
        let guest = to_guest_path(path, &places("", folders))?;
        // `/share-1a2b/a/b`, which the guest is told as `share-1a2b:a/b`.
        let told = guest.trim_start_matches('/');
        let (name, below) = told.split_once('/').unwrap_or((told, ""));
        Ok(format!("{name}:{below}"))
    }

    /// What a distribution `ubuntu` sees of a host like this one with these drives.
    #[cfg(test)]
    pub(crate) fn with_drives(drives: &[(&str, &str)]) -> Places {
        let one = |(name, root): &(&str, &str)| (name.to_string(), root.into());
        Places {
            drives: drives.iter().map(one).collect(),
            drives_on: true,
            seen: Vec::new(),
            off: Vec::new(),
            home: None,
            shown_at: cfg!(windows).then(|| shown_at("ubuntu")),
            separator: MAIN_SEPARATOR,
        }
    }

    /// The host's path for a place the guest names: `drives:c/a`, `share-1a2b:a`, or a whole path
    /// of the distribution's own, which the host shows below `shown_at`.
    pub(crate) fn host(&self, place: &str, shown_at: &str) -> Result<String, String> {
        let shared = |folders: &[(String, PathBuf)]| {
            let one = |(name, root): &(String, PathBuf)| SharedFolder {
                name: name.clone(),
                host: root.to_string_lossy().into_owned(),
                sharing: Sharing::On,
            };
            folders.iter().map(one).collect()
        };
        let mut places = PathPlaces {
            view_root: None,
            shared_roots: vec!["/".to_owned()],
            shared: Vec::new(),
            separator: self.separator,
        };
        if place.starts_with('/') {
            places.shared_roots.clear();
            places.view_root = Some(shown_at.to_owned());
            return to_host_path(place, &places);
        }
        let (name, below) = place
            .split_once(':')
            .ok_or_else(|| format!("{place} is not a whole path"))?;
        if name == dsl_integration_protocol::shares::DRIVES {
            // One that was turned off is not seen, whatever the guest says.
            if self.drives_on {
                places.shared = shared(&self.drives);
            }
            to_host_path(&format!("/{below}"), &places)
        } else {
            places.shared = shared(&self.seen);
            to_host_path(&format!("/{name}/{below}"), &places)
        }
        .map_err(|_| format!("the distribution does not see {place}"))
    }

    /// Whether the host's folder `path`, outside the host user's home, is what a path that begins
    /// with `/` means: one in a shared folder, or on a drive that is not the one at `/`. That one
    /// has every path of the host's, and those are the guest's to name.
    fn is_the_hosts(&self, path: &str) -> bool {
        let drives = self
            .drives
            .iter()
            .filter(|(_, root)| root.parent().is_some());
        drives
            .chain(&self.seen)
            .any(|(_, root)| Path::new(path).starts_with(root))
    }

    /// Where the shell starts when `--cd` names no folder, and why that is the home instead of
    /// the host's current folder.
    pub fn current(&self, current: Result<PathBuf, String>) -> (Folder, Option<String>) {
        let guest = current.and_then(|path| match path.to_str() {
            Some(path) => self.guest(path),
            None => Err(format!("{} is not text", path.display())),
        });
        match guest {
            Ok(at) => (Folder { at, or_home: true }, None),
            Err(why) => (Folder::default(), Some(why)),
        }
    }

    /// The folder `--cd` names: one of the guest's, `~` or below it, or one of the host's. An
    /// error for a folder of the host's that is not there or that the guest does not see.
    pub fn chosen(&self, cd: &str) -> Result<Folder, String> {
        self.chosen_with(cd, &host_folder)
    }

    /// `host` gives the whole path of a folder of the host's, and `None` for what is none.
    fn chosen_with(
        &self,
        cd: &str,
        host: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Folder, String> {
        let at = |at: String| Ok(Folder { at, or_home: false });
        // Where a host's paths begin with a drive or with two separators, `/` is the guest's.
        let backslash = self.separator == '\\';
        if cd == "~" || cd.starts_with("~/") || (backslash && cd.starts_with("~\\")) {
            return at(cd.replace(self.separator, "/"));
        }
        if backslash && cd.starts_with('/') && !cd.starts_with("//") {
            return at(cd.to_owned());
        }
        if !backslash && cd.starts_with('/') {
            // Both write paths so here. The host's shell makes its own home of a `~` that was
            // typed without quotes, which is the guest's home all the same.
            let home = self.home.as_deref().map(|home| home.trim_end_matches('/'));
            if home == Some(cd.trim_end_matches('/')) {
                return at("~".to_owned());
            }
            let below = home.and_then(|home| cd.strip_prefix(home)?.strip_prefix('/'));
            if let Some(path) = host(cd) {
                if below.is_some() {
                    if let Ok(guest) = self.guest(&path) {
                        return at(guest);
                    }
                } else if self.is_the_hosts(&path) {
                    return at(self.guest(&path)?);
                }
            }
            return at(below.map_or_else(|| cd.to_owned(), |below| format!("~/{below}")));
        }
        // The distribution says itself whether it has that one: the host may not see into all of them.
        if let Some(own) = self.own(cd) {
            return at(own);
        }
        let path = host(cd).ok_or_else(|| format!("{cd} is not a folder on this computer"))?;
        at(self.guest(&path)?)
    }
}

/// Where programs of a Windows host find the files of the distribution `id`.
pub(crate) fn shown_at(id: &str) -> String {
    format!(r"{SHOWN_AT}\{id}")
}

fn host_folder(path: &str) -> Option<String> {
    // Without `..`, which would lead out of what the path begins with. Windows takes it out of
    // the text, where resolving the path would give it another form.
    let whole = if cfg!(windows) {
        std::path::absolute(path).ok()?
    } else {
        std::fs::canonicalize(path).ok()?
    };
    whole
        .is_dir()
        .then(|| whole.into_os_string().into_string())?
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(of: &[(&str, &str)]) -> Vec<(String, PathBuf)> {
        of.iter()
            .map(|(name, path)| (name.to_string(), path.into()))
            .collect()
    }

    fn windows(drives_on: bool) -> Places {
        Places {
            drives: folders(&[("c", r"C:\"), ("d", r"D:\")]),
            drives_on,
            seen: Vec::new(),
            off: Vec::new(),
            home: None,
            shown_at: Some(r"\\dsx\ubuntu".into()),
            separator: '\\',
        }
    }

    #[test]
    fn l_fr18_a_place_of_the_guests_is_a_path_of_the_hosts() {
        let mut places = windows(true);
        places.seen = folders(&[("share-1", r"E:\work")]);
        let host = |places: &Places, place: &str| places.host(place, r"\\dsx\ubuntu");
        for (place, there) in [
            ("drives:c", r"C:\"),
            ("drives:c/Users/me/a b.txt", r"C:\Users\me\a b.txt"),
            ("share-1:", r"E:\work"),
            ("share-1:a/b", r"E:\work\a\b"),
            ("/", r"\\dsx\ubuntu"),
            ("/etc/passwd", r"\\dsx\ubuntu\etc\passwd"),
        ] {
            assert_eq!(host(&places, place).as_deref(), Ok(there), "{place}");
        }
        for wrong in [
            "drives:c/../d/x",
            r"drives:c/a\..\b",
            "drives:c/a:stream",
            "drives:z/x",
            "share-2:a",
            "a/b",
            "/../x",
        ] {
            assert!(host(&places, wrong).is_err(), "{wrong}");
        }
        places.drives_on = false;
        assert!(host(&places, "drives:c/Users").is_err());
    }

    fn unix() -> Places {
        Places {
            drives: folders(&[("usb", "/media/me/usb")]),
            drives_on: true,
            seen: folders(&[("share-1", "/home/me/Documents")]),
            off: folders(&[("Music", "/home/me/Music")]),
            home: Some("/home/me".into()),
            shown_at: None,
            separator: '/',
        }
    }

    fn now(places: &Places, path: &str) -> (Folder, Option<String>) {
        places.current(Ok(path.into()))
    }

    fn folder(at: &str, or_home: bool) -> Folder {
        Folder {
            at: at.into(),
            or_home,
        }
    }

    #[test]
    fn lfr12_the_current_folder_is_the_one_the_guest_has_it_as() {
        let places = windows(true);
        for (host, guest) in [
            (r"D:\work", "/mnt/d/work"),
            (r"d:\Work\a b", "/mnt/d/Work/a b"),
            (r"C:\", "/mnt/c"),
        ] {
            assert_eq!(now(&places, host), (folder(guest, true), None), "{host}");
        }
    }

    #[test]
    fn lfr12_a_folder_below_dsx_is_the_distributions_own() {
        // Also while it sees no drive of the host's.
        for places in [windows(true), windows(false)] {
            let none = |_: &str| None;
            for (host, guest) in [
                (r"\\dsx\ubuntu", "/"),
                (r"\\dsx\ubuntu\home\me\a b", "/home/me/a b"),
                (r"\\DSX\Ubuntu\home\Me", "/home/Me"),
                ("//dsx/ubuntu/srv", "/srv"),
            ] {
                assert_eq!(now(&places, host), (folder(guest, true), None), "{host}");
                let cd = places.chosen_with(host, &none);
                assert_eq!(cd, Ok(folder(guest, false)), "{host}");
            }
            // Another distribution's, and a way out of its own.
            for other in [r"\\dsx\ubuntu-two\home", r"\\dsx\ubuntu\..\ubuntu-two"] {
                assert!(now(&places, other).1.is_some(), "{other}");
                assert!(places.chosen_with(other, &none).is_err(), "{other}");
            }
        }
    }

    #[test]
    fn lfr12_a_shared_folder_is_named_as_the_kernel_mounts_it_while_the_drives_are_off() {
        let mut places = windows(false);
        places.seen = folders(&[("share-1", r"D:\work")]);
        assert_eq!(
            now(&places, r"d:\WORK\sub\x"),
            (folder("share-1:sub/x", true), None)
        );
        assert_eq!(now(&places, r"D:\work").0, folder("share-1:", true));
        assert_eq!(now(&unix(), "/home/me/Documents/a").0.at, "share-1:a");
        assert_eq!(now(&unix(), "/media/me/usb/a").0.at, "/mnt/usb/a");
    }

    #[test]
    fn lfr12_a_folder_the_guest_does_not_see_opens_the_home_and_says_why() {
        let mut places = windows(false);
        places.seen = folders(&[("share-1", r"D:\work")]);
        for (path, word) in [
            (r"D:\other", "sharing is off"),
            (r"\\server\share\a", "not in a folder"),
        ] {
            let (at, why) = now(&places, path);
            let why = why.unwrap();
            assert_eq!(at, Folder::default(), "{path}");
            assert!(why.contains(word) && !why.contains('\n'), "{why}");
        }
        assert!(now(&unix(), "/home/me/Music").1.unwrap().contains("Music"));
        let (at, why) = places.current(Err("the current folder is gone".into()));
        assert_eq!((at, why.is_some()), (Folder::default(), true));
    }

    #[test]
    fn lfr12_cd_takes_the_home_a_guest_path_and_a_host_path() {
        let places = windows(true);
        let host = |path: &str| (path == "sub").then(|| r"D:\work\sub".to_owned());
        let cd = |cd: &str| places.chosen_with(cd, &host);
        assert_eq!(cd("~"), Ok(folder("~", false)));
        assert_eq!(cd(r"~\a"), Ok(folder("~/a", false)));
        assert_eq!(cd("/usr/share"), Ok(folder("/usr/share", false)));
        assert_eq!(cd("sub"), Ok(folder("/mnt/d/work/sub", false)));
    }

    #[test]
    fn lfr12_cd_to_a_folder_that_is_not_there_or_not_seen_fails() {
        let none = |_: &str| None;
        assert!(windows(true).chosen_with(r"D:\no", &none).is_err());
        let unseen = |_: &str| Some(r"D:\work".to_owned());
        let why = windows(false).chosen_with(r"D:\work", &unseen);
        assert!(why.unwrap_err().contains("sharing is off"));
        assert!(unix().chosen_with("no", &none).is_err());
    }

    #[test]
    fn lfr12_a_path_from_the_root_is_the_guests_though_the_drive_at_the_root_is_seen() {
        let mut places = unix();
        places.drives.extend(folders(&[("HD", "/")]));
        let host = |path: &str| Some(path.to_owned());
        let cd = |cd: &str| places.chosen_with(cd, &host);
        for guests in ["/etc", "/usr/src", "/tmp", "/opt/work", "/"] {
            assert_eq!(cd(guests), Ok(folder(guests, false)), "{guests}");
        }
        for (of_the_host, guest) in [
            ("/home/me", "~"),
            ("/home/me/x", "/mnt/HD/home/me/x"),
            ("/media/me/usb/a", "/mnt/usb/a"),
        ] {
            assert_eq!(cd(of_the_host), Ok(folder(guest, false)), "{of_the_host}");
        }
        // A relative path is the host's wherever it leads.
        let there = |_: &str| Some("/opt/work".to_owned());
        assert_eq!(
            places.chosen_with(".", &there),
            Ok(folder("/mnt/HD/opt/work", false))
        );
        // With the drives off, a shared folder is still the host's, and so is another drive,
        // which is not seen then.
        places.drives_on = false;
        places.seen = folders(&[("share-2", "/srv/shared")]);
        let cd = |cd: &str| places.chosen_with(cd, &host);
        assert_eq!(cd("/srv/shared/a"), Ok(folder("share-2:a", false)));
        assert_eq!(cd("/etc"), Ok(folder("/etc", false)));
        assert!(cd("/media/me/usb").is_err());
    }

    #[test]
    fn lfr12_cd_of_a_posix_host_is_the_hosts_folder_the_guest_sees_or_the_guests() {
        let places = unix();
        let host = |path: &str| Some(path.to_owned());
        for (cd, guest) in [
            ("/home/me", "~"),
            ("/home/me/", "~"),
            ("/home/me/Documents/a", "share-1:a"),
            ("/media/me/usb", "/mnt/usb"),
            ("/home/me/Music", "~/Music"),
            ("/usr/share", "/usr/share"),
        ] {
            assert_eq!(
                places.chosen_with(cd, &host),
                Ok(folder(guest, false)),
                "{cd}"
            );
        }
        // One that only the guest has, which the host's shell read from `~/x`.
        let none = |_: &str| None;
        assert_eq!(places.chosen_with("/home/me/x", &none).unwrap().at, "~/x");
    }
}
