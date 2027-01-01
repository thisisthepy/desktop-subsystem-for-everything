//! What the publisher of a distribution says of it, in the `/etc/wsl-distribution.conf` of a `.wsl` file:
//! <https://learn.microsoft.com/windows/wsl/build-custom-distro>.
//!
//! | Key | What DSL does with it |
//! |---|---|
//! | `oobe.defaultName` | the name it is installed under, unless the user gives one |
//! | `oobe.command` | runs as root in the first terminal, and makes the first user |
//! | `oobe.defaultUid` | who that user is, by number |
//! | `shortcut.icon` | the picture of its profile in Windows Terminal |
//! | `windowsterminal.enabled` | whether it has a profile there |
//! | `windowsterminal.profileTemplate` | how that profile looks |
//!
//! Nobody has checked such a file, so nothing in it is taken as it is. The paths in it are those of the
//! distribution's disk, looked up on that disk alone, and no file is taken that is longer than its kind may
//! be. The command runs in the distribution and nowhere else. Of the terminal's profile only the settings of
//! its look are kept, each checked: none that starts a program, names a file or an address, or changes
//! another profile. What is wrong is told and left out, and the distribution is installed without it.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read};
use std::path::Path;

use dsl_base_protocol::settings::lines;
use dsx_files::file_write::replace_on_disk;
use dsx_process::terminal::Look;
use serde_json::{json, Map, Value};

use crate::image::erofs::{self, Kind, Writer};
use crate::{image::tar, layout};

const FILE: &[u8] = b"/etc/wsl-distribution.conf";
/// The longest file, icon (as WSL has it), and template of a profile.
const LONGEST_FILE: u64 = 64 << 10;
const LARGEST_ICON: u64 = 10 << 20;
const LONGEST_TEMPLATE: u64 = 256 << 10;
/// The longest command.
const LONGEST_COMMAND: usize = 4096;

/// What DSL keeps of it, in the folder of the distribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publisher {
    /// Makes the first user.
    pub first_user: Option<String>,
    /// The number that user has.
    pub uid: Option<u32>,
    /// Whether it has a profile in the terminal.
    pub in_terminal: bool,
    pub look: Look,
}

impl Default for Publisher {
    /// Of a distribution whose publisher says nothing.
    fn default() -> Self {
        Publisher {
            first_user: None,
            uid: None,
            in_terminal: true,
            look: Look::default(),
        }
    }
}

/// What a distribution's disk has of its publisher.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub publisher: Publisher,
    /// An icon as Windows has them.
    pub icon: Option<Vec<u8>>,
    /// What was left out, and why.
    pub wrong: Vec<String>,
}

/// The file as it is, whose paths lead to other files.
#[derive(Debug, Default, PartialEq, Eq)]
struct Said {
    name: Option<String>,
    command: Option<String>,
    uid: Option<u32>,
    icon: Option<String>,
    has_no_profile: bool,
    template: Option<String>,
    wrong: Vec<String>,
}

fn read_file(text: &str) -> Said {
    let mut said = Said::default();
    for line in lines(text) {
        let (section, key, value) = match line {
            Ok(line) => line,
            Err(why) => {
                said.wrong.push(why);
                continue;
            }
        };
        if value.is_empty() {
            continue;
        }
        let name = format!("{section}.{key}").to_ascii_lowercase();
        match name.as_str() {
            "oobe.defaultname" => said.name = Some(value),
            "oobe.command" if value.len() > LONGEST_COMMAND || value.contains(char::is_control) => {
                (said.wrong).push("oobe.command is no command of one line".to_owned());
            }
            "oobe.command" => said.command = Some(value),
            "oobe.defaultuid" => match value.parse() {
                Ok(uid) => said.uid = Some(uid),
                Err(_) => (said.wrong).push("oobe.defaultUid is no number of a user".to_owned()),
            },
            "shortcut.icon" => said.icon = Some(value),
            "windowsterminal.enabled" => {
                said.has_no_profile = matches!(&*value.to_ascii_lowercase(), "false" | "0");
            }
            "windowsterminal.profiletemplate" => said.template = Some(value),
            // DSL has no shortcut for a distribution, and keys of a newer WSL are nothing wrong.
            _ => {}
        }
    }
    said
}

/// Gives what the plain file at a path of a disk holds, through links as a program of the distribution finds
/// it, unless it is longer than the number.
pub type Reads<'a> = dyn FnMut(&[u8], u64) -> io::Result<Option<Vec<u8>>> + 'a;

/// What the disk says of its publisher; `None` when it has no such file.
pub fn of_disk(read: &mut Reads<'_>) -> io::Result<Option<Found>> {
    let Some(text) = read(FILE, LONGEST_FILE)? else {
        return Ok(None);
    };
    let said = read_file(&String::from_utf8_lossy(&text));
    let mut found = Found {
        publisher: Publisher {
            first_user: said.command,
            uid: said.uid,
            in_terminal: !said.has_no_profile,
            look: Look::default(),
        },
        icon: None,
        wrong: said.wrong,
    };
    if let Some(path) = said.icon {
        match read(path.as_bytes(), LARGEST_ICON)? {
            Some(icon) if is_icon(&icon) => found.icon = Some(icon),
            _ => (found.wrong).push("shortcut.icon is no icon that can be taken".to_owned()),
        }
    }
    if let Some(path) = said.template {
        let template = read(path.as_bytes(), LONGEST_TEMPLATE)?;
        match template.and_then(|text| look_of(&text)) {
            Some(look) => found.publisher.look = look,
            None => (found.wrong)
                .push("windowsterminal.profileTemplate is no profile of the terminal's".to_owned()),
        }
    }
    Ok(Some(found))
}

/// The name that a tarball, as it is unpacked, says a distribution made of it has. Nothing of it is kept.
pub fn name_in(unpacked: &mut dyn Read) -> io::Result<Option<String>> {
    // A disk of the links alone finds the file as the distribution would.
    let mut out = Cursor::new(Vec::new());
    let mut disk = Writer::new(&mut out)?;
    let mut files: BTreeMap<Vec<Vec<u8>>, Vec<u8>> = BTreeMap::new();
    tar::read_to(unpacked, &mut |path, about, kind| match kind {
        Kind::Link(target) => disk.add(path, about, Kind::Link(target)),
        Kind::File { size, data } if size <= LONGEST_FILE && path.ends_with(b".conf") => {
            let mut text = Vec::new();
            data.take(size).read_to_end(&mut text)?;
            // They are few, and small ones: more are of no distribution.
            if files.len() < 4096 {
                files.insert(erofs::parts(path)?, text);
            }
            let kind = Kind::File {
                size: 0,
                data: &mut io::empty(),
            };
            disk.add(path, about, kind)
        }
        _ => Ok(()),
    })?;
    let text = disk.real(FILE).and_then(|path| files.remove(&path));
    Ok(text.and_then(|text| read_file(&String::from_utf8_lossy(&text)).name))
}

/// Whether `bytes` are an icon of Windows' whose pictures are all in it, each a PNG or a bitmap.
fn is_icon(bytes: &[u8]) -> bool {
    const HEAD: usize = 6;
    const ENTRY: usize = 16;
    const MOST: usize = 64;
    let word = |at: usize| {
        let bytes = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
    };
    let Some(&[0, 0, 1, 0, low, high]) = bytes.first_chunk::<HEAD>() else {
        return false;
    };
    let count = usize::from(u16::from_le_bytes([low, high]));
    let pictures = HEAD + count * ENTRY;
    let is_whole = |entry: usize| {
        let at = HEAD + entry * ENTRY;
        let (length, from) = (word(at + 8)?, word(at + 12)?);
        let picture = bytes.get(from..from.checked_add(length)?)?;
        let is_known = picture.starts_with(b"\x89PNG\r\n\x1a\n")
            || (picture.len() >= 40 && picture.starts_with(&40u32.to_le_bytes()));
        Some(from >= pictures && is_known)
    };
    (1..=MOST).contains(&count) && (0..count).all(|entry| is_whole(entry) == Some(true))
}

/// What of a template of Windows Terminal's says how a profile looks; `None` when it is none.
/// <https://learn.microsoft.com/windows/terminal/customize-settings/profile-appearance>
fn look_of(text: &[u8]) -> Option<Look> {
    // It may begin with the mark of UTF-8.
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    let template: Value = serde_json::from_slice(text).ok()?;
    let template = template.as_object()?;
    let profile = template.get("profiles").and_then(|all| all.get(0));
    let settings = (profile.and_then(Value::as_object).into_iter().flatten())
        .filter_map(|(name, value)| Some((name.clone(), setting(name, value)?.to_string())))
        .collect();
    let schemes = template.get("schemes").and_then(Value::as_array);
    let schemes = (schemes.into_iter().flatten())
        .take(16)
        .filter_map(|one| Some(scheme(one)?.to_string()))
        .collect();
    Some(Look { settings, schemes })
}

/// A word or two for a person, such as the name of a font.
fn is_name(value: &Value) -> bool {
    let is_fine = |text: &str| {
        let is_plain = |c: char| c.is_alphanumeric() || " ,.-_()+".contains(c);
        (1..=128).contains(&text.len()) && text.chars().all(is_plain)
    };
    value.as_str().is_some_and(is_fine)
}

fn is_color(value: &Value) -> bool {
    let digits = value.as_str().and_then(|text| text.strip_prefix('#'));
    digits.is_some_and(|digits| {
        matches!(digits.len(), 3 | 6) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// The value of the setting `name` of a profile when it says only how it looks.
fn setting(name: &str, value: &Value) -> Option<Value> {
    let is_number = |value: &Value, most: f64| {
        (value.as_f64()).is_some_and(|number| (0.0..=most).contains(&number))
    };
    let is_taken = match name {
        "colorScheme" => {
            let by_theme = value.as_object().is_some_and(|both| {
                both.iter()
                    .all(|(theme, name)| matches!(&**theme, "light" | "dark") && is_name(name))
            });
            by_theme || is_name(value)
        }
        "antialiasingMode" | "cursorShape" | "intenseTextStyle" | "scrollbarState" => {
            is_name(value)
        }
        "background" | "cursorColor" | "foreground" | "selectionBackground" | "tabColor" => {
            is_color(value)
        }
        "useAcrylic" | "adjustIndistinguishableColors" => value.is_boolean() || is_name(value),
        "cursorHeight" | "opacity" => is_number(value, 100.0),
        "padding" => is_number(value, 100.0) || is_name(value),
        "fontWeight" => is_number(value, 990.0) || is_name(value),
        "fontSize" => is_number(value, 128.0),
        "fontFace" => is_name(value),
        "font" => {
            let mut font = Map::new();
            for (name, value) in value.as_object()? {
                let is_taken = match name.as_str() {
                    "face" => is_name(value),
                    "size" => is_number(value, 128.0),
                    "weight" => is_number(value, 990.0) || is_name(value),
                    _ => false,
                };
                if is_taken {
                    font.insert(name.clone(), value.clone());
                }
            }
            return (!font.is_empty()).then_some(Value::Object(font));
        }
        _ => false,
    };
    is_taken.then(|| value.clone())
}

/// A colour scheme with its name and its colours alone.
fn scheme(value: &Value) -> Option<Value> {
    let scheme = value.as_object()?;
    let name = scheme.get("name").filter(|name| is_name(name))?;
    let mut taken = Map::from_iter([("name".to_owned(), name.clone())]);
    for (name, value) in scheme {
        let is_plain = name.len() <= 32 && name.bytes().all(|byte| byte.is_ascii_alphabetic());
        if is_plain && is_color(value) {
            taken.insert(name.clone(), value.clone());
        }
    }
    Some(Value::Object(taken))
}

/// Keeps what was `found` in the folder of the distribution, which is not installed yet.
pub fn keep(folder: &Path, found: &Found) -> io::Result<()> {
    let publisher = &found.publisher;
    let settings: Vec<_> = (publisher.look.settings.iter())
        .map(|(name, value)| json!([name, value]))
        .collect();
    let text = json!({
        "first_user": publisher.first_user,
        "uid": publisher.uid,
        "in_terminal": publisher.in_terminal,
        "settings": settings,
        "schemes": publisher.look.schemes,
    });
    let text = text.to_string();
    replace_on_disk(&folder.join(layout::PUBLISHER), text.as_bytes(), "new")?;
    match &found.icon {
        Some(icon) => replace_on_disk(&folder.join(layout::ICON), icon, "new"),
        None => Ok(()),
    }
}

/// What the publisher of the distribution `id` says of it, as far as that is known.
pub fn read(state: &Path, id: &str) -> Publisher {
    let text = std::fs::read_to_string(layout::publisher(state, id)).unwrap_or_default();
    let said: Value = serde_json::from_str(&text).unwrap_or_default();
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let all = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let settings = (all(&said["settings"]).iter())
        .filter_map(|one| Some((text(&one[0])?, text(&one[1])?)))
        .collect();
    Publisher {
        first_user: text(&said["first_user"]),
        uid: (said["uid"].as_u64()).and_then(|uid| uid.try_into().ok()),
        in_terminal: said["in_terminal"].as_bool().unwrap_or(true),
        look: Look {
            settings,
            schemes: all(&said["schemes"]).iter().filter_map(text).collect(),
        },
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// An icon with this one picture.
    pub fn icon(picture: &[u8]) -> Vec<u8> {
        let mut icon = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
        icon.extend((picture.len() as u32).to_le_bytes());
        icon.extend(22u32.to_le_bytes());
        icon.extend(picture);
        icon
    }

    pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\nand more";

    fn found(files: &[(&str, &[u8])]) -> Option<Found> {
        of_disk(&mut |path, most| {
            let file = files.iter().find(|(name, _)| name.as_bytes() == path);
            let text = file.map(|(_, text)| text.to_vec());
            Ok(text.filter(|text| text.len() as u64 <= most))
        })
        .unwrap()
    }

    const CONF: &str = "/etc/wsl-distribution.conf";

    #[test]
    fn l_fr26_what_a_publisher_says_is_read_as_debian_and_fedora_write_it() {
        let debian =
            "[oobe]\ncommand = /usr/lib/wsl/oobe.sh\ndefaultUid = 1000\ndefaultName = Debian\n\n\
                      [shortcut]\nicon = /usr/lib/wsl/debian_logo.ico\n";
        let icon = icon(PNG);
        let known = found(&[
            (CONF, debian.as_bytes()),
            ("/usr/lib/wsl/debian_logo.ico", &icon),
        ])
        .unwrap();
        assert_eq!(
            known.publisher.first_user.as_deref(),
            Some("/usr/lib/wsl/oobe.sh")
        );
        assert_eq!(known.publisher.uid, Some(1000));
        assert!(known.publisher.in_terminal && known.wrong.is_empty());
        assert_eq!(known.icon, Some(icon));
        assert_eq!(read_file(debian).name.as_deref(), Some("Debian"));
        let fedora =
            "# comment\n[oobe]\n# more\ndefaultName = FedoraLinux-45\n[shortcut]\nenabled = true\n";
        assert_eq!(read_file(fedora).name.as_deref(), Some("FedoraLinux-45"));
        assert_eq!(found(&[]), None);
    }

    #[test]
    fn l_fr26_what_is_wrong_is_left_out_and_told() {
        let text = "[oobe]\ncommand = a\x07b\ndefaultUid = -1\n[shortcut]\nicon = /a.ico\n\
                    [WindowsTerminal]\nEnabled = False\nProfileTemplate = /none\nodd\n";
        let known = found(&[(CONF, text.as_bytes()), ("/a.ico", b"MZ")]).unwrap();
        assert_eq!(known.wrong.len(), 5, "{:?}", known.wrong);
        let left = Publisher {
            in_terminal: false,
            ..Publisher::default()
        };
        assert_eq!((known.publisher, known.icon), (left, None));
        let long = vec![b'#'; LONGEST_FILE as usize + 1];
        assert_eq!(found(&[(CONF, &long)]), None);
    }

    #[test]
    fn l_fr26_an_icon_is_one_only_when_all_its_pictures_are_in_it() {
        let whole = icon(PNG);
        assert!(is_icon(&whole));
        let mut bitmap = 40u32.to_le_bytes().to_vec();
        bitmap.resize(60, 0);
        assert!(is_icon(&icon(&bitmap)));
        assert!(!is_icon(&whole[..whole.len() - 1]));
        assert!(!is_icon(&icon(b"MZ and a program")));
        assert!(!is_icon(&[0, 0, 1, 0, 0, 0]));
        assert!(!is_icon(&[0, 0, 1, 0, 255, 255]));
        assert!(!is_icon(b""));
        // One whose picture begins in the list of them, and one whose length goes around.
        let mut early = whole.clone();
        early[18] = 0;
        assert!(!is_icon(&early));
        let mut around = whole;
        around[14..18].fill(0xff);
        assert!(!is_icon(&around));
    }

    #[test]
    fn l_fr26_a_template_gives_a_profile_its_look_and_nothing_else() {
        let template = br##"{"profiles": [{
            "colorScheme": "Tango", "fontWeight": "bold", "tabColor": "#E95420", "opacity": 90,
            "font": {"face": "Cascadia Code", "size": 11, "features": {"a": 1}},
            "commandline": "calc.exe", "name": "Ubuntu", "guid": "{0}", "elevate": true,
            "icon": "\\\\server\\a.ico", "backgroundImage": "\\\\server\\a.png",
            "startingDirectory": "C:\\", "environment": {"PATH": "x"}, "source": "x",
            "experimental.pixelShaderPath": "\\\\server\\a.hlsl", "foreground": "url(x)"
          }, {"name": "second"}],
          "schemes": [{"name": "Tango", "black": "#0C0C0C", "red": "x", "path": "C:\\"}, {"black": "#000"}],
          "actions": [{"command": "x"}]}"##;
        let look = look_of(template).unwrap();
        let names: Vec<_> = look.settings.iter().map(|(name, _)| &**name).collect();
        assert_eq!(
            names,
            ["colorScheme", "font", "fontWeight", "opacity", "tabColor"]
        );
        let font = &look.settings[1].1;
        assert_eq!(font, r#"{"face":"Cascadia Code","size":11}"#);
        assert_eq!(look.schemes, [r##"{"black":"#0C0C0C","name":"Tango"}"##]);
        for none in [&b"[]"[..], b"{", b"\xff"] {
            assert_eq!(look_of(none), None);
        }
    }

    #[test]
    fn l_fr26_what_was_found_is_read_again_and_goes_with_the_distribution() {
        let state = std::env::temp_dir().join(format!("dsl-publisher-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let folder = layout::distribution(&state, "a");
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(read(&state, "a"), Publisher::default());
        let kept = Found {
            publisher: Publisher {
                first_user: Some("/usr/lib/a \"b\"".into()),
                uid: Some(1000),
                in_terminal: false,
                look: look_of(br##"{"profiles":[{"tabColor":"#fff"}],"schemes":[{"name":"A"}]}"##)
                    .unwrap(),
            },
            icon: Some(icon(PNG)),
            wrong: Vec::new(),
        };
        keep(&folder, &kept).unwrap();
        assert_eq!(read(&state, "a"), kept.publisher);
        assert_eq!(std::fs::read(layout::icon(&state, "a")).ok(), kept.icon);
        for name in [layout::PUBLISHER, layout::ICON] {
            assert!(layout::OF_A_DISTRIBUTION.contains(&name));
        }
        std::fs::remove_dir_all(state).unwrap();
    }
}
