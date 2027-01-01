//! Where a file is on the other side, when both sides see it. One that is copied or dragged is then named
//! and not copied, and a folder goes as well as a file. `dsl-path` and `dsl shell` ask for paths too.

use std::path::{Path, PathBuf};

use dsx_guest_windows::types::ClipFile;

#[cfg(windows)]
use crate::integration::shell_folder::shown_at;
use crate::integration::shell_folder::Places;

/// Finds files by what each distribution sees of the host now.
#[derive(Clone)]
pub struct Paths {
    state: PathBuf,
}

impl Paths {
    pub fn new(state: &Path) -> Paths {
        Paths {
            state: state.to_owned(),
        }
    }

    fn places(&self, distribution: &str) -> Places {
        Places::of(&self.state, distribution)
    }

    /// The place in `distribution` of the host's `path`: a path of the distribution's, or one below a folder of
    /// the host's by the name the kernel mounts it by, as only the guest knows where that is. A path that is not
    /// whole stays so, and has the separators of the other side.
    pub fn to_guest(&self, distribution: &str, path: &str) -> Result<String, String> {
        // `C:` alone is the drive, and not the folder that a program is in there.
        let is_drive = cfg!(windows) && path.len() == 2 && path.ends_with(':');
        if !is_drive && !Path::new(path).is_absolute() {
            if cfg!(windows) && path.contains(':') {
                return Err("it is no whole path".into());
            }
            return Ok(path.replace(std::path::MAIN_SEPARATOR, "/"));
        }
        // Windows takes a `..` out by the text, which the rules between the two sides do not.
        let whole = (cfg!(windows) && !is_drive).then(|| std::path::absolute(path).ok());
        let whole = whole
            .flatten()
            .and_then(|path| path.to_str().map(str::to_owned));
        let path = whole.as_deref().unwrap_or(path);
        self.places(distribution).guest(path)
    }

    /// The path on this computer for a place in `distribution`.
    pub fn to_host(&self, distribution: &str, place: &str) -> Result<String, String> {
        #[cfg(windows)]
        let shown_at = shown_at(distribution);
        #[cfg(not(windows))]
        let shown_at = {
            if place.starts_with('/') {
                return Err("this computer does not show the distribution's own files".into());
            }
            String::new()
        };
        self.places(distribution).host(place, &shown_at)
    }

    /// The path in `distribution` of each of the host's `files`, empty for one that it does not
    /// see, or that has a place there only its kernel knows.
    pub fn in_guest(&self, distribution: &str, files: &[PathBuf]) -> Vec<String> {
        if files.is_empty() {
            return Vec::new();
        }
        let places = self.places(distribution);
        files
            .iter()
            .map(|file| in_guest(&places, file).unwrap_or_default())
            .collect()
    }

    /// The path on this computer of each of `files` of `distribution`; `None` for one that no program
    /// here can name.
    pub fn on_host(&self, distribution: &str, files: &[ClipFile]) -> Vec<Option<String>> {
        if files.is_empty() {
            return Vec::new();
        }
        let places = self.places(distribution);
        files
            .iter()
            .map(|file| on_host(&places, distribution, file))
            .collect()
    }
}

fn in_guest(places: &Places, file: &Path) -> Option<String> {
    let path = places.guest(file.to_str()?).ok()?;
    path.starts_with('/').then_some(path)
}

fn on_host(places: &Places, distribution: &str, file: &ClipFile) -> Option<String> {
    // One of the host's own is that file, and not one the distribution shows.
    if !file.place.is_empty() {
        // Only what the distribution sees: it says the place itself.
        let own = !file.place.starts_with('/');
        return own.then(|| places.host(&file.place, "").ok()).flatten();
    }
    #[cfg(windows)]
    return places.host(&file.path, &shown_at(distribution)).ok();
    // This host shows nothing of a distribution's own files.
    #[cfg(not(windows))]
    {
        let _ = distribution;
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn file(path: &str, place: &str) -> ClipFile {
        ClipFile {
            path: path.to_owned(),
            place: place.to_owned(),
            ..ClipFile::default()
        }
    }

    #[test]
    fn l_fr5_a_file_has_a_path_on_both_sides() {
        let places = Places::with_drives(&[("c", r"C:\"), ("d", r"D:\")]);
        for (host, guest, place) in [
            (
                r"C:\Users\me\a b.txt",
                "/mnt/c/Users/me/a b.txt",
                "drives:c/Users/me/a b.txt",
            ),
            (r"D:\", "/mnt/d", "drives:d"),
            (r"\\dsx\ubuntu\home\me\x", "/home/me/x", ""),
        ] {
            let there = in_guest(&places, Path::new(host));
            assert_eq!(there.as_deref(), Some(guest));
            let back = on_host(&places, "ubuntu", &file(guest, place));
            assert_eq!(back.as_deref(), Some(host), "{guest}");
        }
        let other = Path::new(r"\\dsx\ubuntu-two\home\me\x");
        assert_eq!(in_guest(&places, other), None);
        // A name that no file of Windows has, and places that the distribution does not see.
        for wrong in [
            file("/home/me/a:b", ""),
            file("/mnt/z/x", "drives:z/x"),
            file("/home/me/x", "share-1:x"),
            file("/x", "/etc"),
        ] {
            assert_eq!(on_host(&places, "ubuntu", &wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn l_fr25_a_path_that_goes_to_the_host_and_back_is_the_same() {
        let paths = Paths::new(Path::new(r"C:\dsl-no-such-folder"));
        let drive = std::env::var("SystemDrive").unwrap();
        let letter = drive[..1].to_lowercase();
        for (place, guest, host) in [
            (
                format!("drives:{letter}/Users/a b"),
                format!("/mnt/{letter}/Users/a b"),
                format!(r"{drive}\Users\a b"),
            ),
            (
                "/home/me/x".to_owned(),
                "/home/me/x".to_owned(),
                r"\\dsx\ubuntu\home\me\x".to_owned(),
            ),
        ] {
            assert_eq!(paths.to_host("ubuntu", &place).as_ref(), Ok(&host));
            assert_eq!(paths.to_guest("ubuntu", &host).as_ref(), Ok(&guest));
            let mixed = host.replace('\\', "/");
            assert_eq!(paths.to_guest("ubuntu", &mixed).as_ref(), Ok(&guest));
        }
        let guest = |path: &str| paths.to_guest("ubuntu", path);
        assert_eq!(guest(&drive), Ok(format!("/mnt/{letter}")));
        assert_eq!(
            guest(&format!(r"{drive}\a\..\b")),
            Ok(format!("/mnt/{letter}/b"))
        );
        assert_eq!(guest(r"a\b"), Ok("a/b".to_owned()));
        assert!(guest("C:a").is_err());
        assert!(guest(r"\\server\share\x").is_err());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn l_fr5_a_file_in_a_folder_of_the_hosts_is_named_and_one_of_the_guests_own_is_not() {
        let places = Places::with_drives(&[("HD", "/"), ("usb", "/media/me/usb")]);
        let on_host = |path: &str, place: &str| {
            let file = ClipFile {
                path: path.to_owned(),
                place: place.to_owned(),
                ..ClipFile::default()
            };
            on_host(&places, "ubuntu", &file)
        };
        let there = on_host("/mnt/usb/a b", "drives:usb/a b");
        assert_eq!(there.as_deref(), Some("/media/me/usb/a b"));
        assert_eq!(on_host("/home/me/x", ""), None);
        assert_eq!(on_host("/mnt/no/x", "drives:no/x"), None);
        let seen = in_guest(&places, Path::new("/media/me/usb/a b"));
        assert_eq!(seen.as_deref(), Some("/mnt/usb/a b"));
    }
}
