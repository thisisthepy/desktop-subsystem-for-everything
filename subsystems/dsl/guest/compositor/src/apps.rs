//! What an app is called and looks like, for the host's taskbar: an app names itself in its
//! windows (an app ID, or an X11 class), and the distribution's `.desktop` file of that name
//! says the rest.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use dsx_guest_windows::types::AppDescribed;

/// The sizes of an icon theme's pictures, the best for a taskbar first.
const SIZES: [u32; 7] = [256, 128, 96, 64, 48, 512, 32];
/// The largest picture sent.
const MAX_ICON: u64 = 2 * 1024 * 1024;

/// What of a `.desktop` file is used.
#[derive(Debug, Default, PartialEq, Eq)]
struct Entry {
    name: String,
    icon: String,
    class: String,
}

fn parse(text: &str) -> Entry {
    let mut entry = Entry::default();
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            // Only the first group is the app's; the others are its actions'.
            if inside {
                break;
            }
            inside = line == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| inside) else {
            continue;
        };
        let value = value.trim_start();
        match key.trim_end() {
            "Name" => entry.name = value.to_owned(),
            "Icon" => entry.icon = value.to_owned(),
            "StartupWMClass" => entry.class = value.to_owned(),
            _ => {}
        }
    }
    entry
}

pub struct Apps {
    /// Where packages install, the user's own first.
    data: Vec<PathBuf>,
    /// The apps the host was told of.
    told: HashSet<String>,
}

impl Apps {
    pub fn new(data: Vec<PathBuf>) -> Apps {
        Apps {
            data,
            told: HashSet::new(),
        }
    }

    /// The folders the system's packages and the user's own install into.
    pub fn of_this_system() -> Apps {
        let own = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/share")));
        let shared = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
        let shared = if shared.is_empty() {
            "/usr/local/share:/usr/share:/var/lib/flatpak/exports/share:/var/lib/snapd/desktop"
        } else {
            &shared
        };
        Apps::new(
            own.into_iter()
                .chain(shared.split(':').map(PathBuf::from))
                .collect(),
        )
    }

    /// The host is another one: it knows no app.
    pub fn told_nobody(&mut self) {
        self.told.clear();
    }

    fn entry(&self, id: &str) -> Option<Entry> {
        if id.is_empty() || id.contains('/') {
            return None;
        }
        for name in [id.to_owned(), id.to_lowercase()] {
            for data in &self.data {
                let path = data.join("applications").join(format!("{name}.desktop"));
                if let Ok(text) = std::fs::read_to_string(path) {
                    return Some(parse(&text));
                }
            }
        }
        // A window's class need not be its file's name; the file says which it is.
        for data in &self.data {
            let Ok(files) = std::fs::read_dir(data.join("applications")) else {
                continue;
            };
            for file in files.flatten() {
                if file.path().extension().is_none_or(|kind| kind != "desktop") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(file.path()) else {
                    continue;
                };
                let entry = parse(&text);
                if entry.class.eq_ignore_ascii_case(id) {
                    return Some(entry);
                }
            }
        }
        None
    }

    fn icon(&self, name: &str) -> Vec<u8> {
        let read = |path: &Path| {
            let about = std::fs::metadata(path).ok()?;
            (about.is_file() && about.len() <= MAX_ICON)
                .then(|| std::fs::read(path).ok())
                .flatten()
                .filter(|bytes| bytes.starts_with(b"\x89PNG"))
        };
        if name.starts_with('/') {
            return read(Path::new(name)).unwrap_or_default();
        }
        if name.is_empty() || name.contains('/') {
            return Vec::new();
        }
        let file = format!("{}.png", name.strip_suffix(".png").unwrap_or(name));
        for size in SIZES {
            for data in &self.data {
                let path = data.join(format!("icons/hicolor/{size}x{size}/apps/{file}"));
                if let Some(bytes) = read(&path) {
                    return bytes;
                }
            }
        }
        self.data
            .iter()
            .find_map(|data| read(&data.join("pixmaps").join(&file)))
            .unwrap_or_default()
    }

    /// What the host is told of the app `id` before its first window, once.
    pub fn describe(&mut self, id: &str) -> Option<AppDescribed> {
        if !self.told.insert(id.to_owned()) {
            return None;
        }
        let entry = self.entry(id)?;
        Some(AppDescribed {
            app_id: id.to_owned(),
            icon_png: self.icon(&entry.icon),
            name: entry.name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr4_a_desktop_file_names_its_app_and_not_its_actions() {
        let text = "# made by hand\n[Desktop Entry]\nName=Text Editor\nName[ko]=편집기\n\
                    Icon = org.gnome.TextEditor\nStartupWMClass=gedit\n\n\
                    [Desktop Action new-window]\nName=New Window\n";
        assert_eq!(
            parse(text),
            Entry {
                name: "Text Editor".to_owned(),
                icon: "org.gnome.TextEditor".to_owned(),
                class: "gedit".to_owned(),
            }
        );
        assert_eq!(parse("Name=No group"), Entry::default());
    }

    #[test]
    fn lfr4_an_app_without_a_desktop_file_is_told_as_nothing() {
        let mut apps = Apps::new(Vec::new());
        assert_eq!(apps.describe("xeyes"), None);
        assert_eq!(apps.describe("../secret"), None);
    }
}
