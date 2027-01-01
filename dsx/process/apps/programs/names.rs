//! What an app's files are called. The names come from the app, which may have been made to do
//! harm, so nothing of them but letters reaches the disk: no separator, no name Windows keeps for a
//! device or another stream of a file, nothing that turns the direction of the text around, and
//! nothing Windows would drop again.

use dsx_base::hex::encode as hex;
use dsx_files::safe_paths::is_device_name;
use dsx_setup::endings::mark;
use sha2::{Digest, Sha256};

/// The longest name of a program, in the units Windows counts, before `.exe`.
const LONGEST_NAME: usize = 64;

/// The longest package name that is a folder's name as it is. A program's path stays below the
/// 260 characters many programs take with it, whatever the user's identifier and the app's name.
const LONGEST_FOLDER: usize = 72;

/// Whether `c` shows nothing and changes how the letters beside it are shown or compared: the
/// marks for the direction of text, and spaces without a width. The two joiners stay: words of
/// several languages, and pictures of people, are wrong without them.
fn unseen(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
        | '\u{e0000}'..='\u{e007f}')
}

/// `label` in one line, without what is not shown: the name Windows shows. `package` stands in when
/// nothing is left.
pub fn shown_name(package: &str, label: &str) -> String {
    let letters: String = (label.chars())
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !unseen(*c))
        .collect();
    match letters.trim() {
        "" => package.to_owned(),
        letters => letters.to_owned(),
    }
}

/// The file name, without `.exe`, of the program of `package` whose name is `label`.
pub fn program_name(package: &str, label: &str) -> String {
    // With the room for what is put after a device's name.
    program_name_within(package, label, LONGEST_NAME + 1)
}

/// The file name, without `.exe`, of an app's programs: [`program_name`] and what says that it is
/// the subsystem's `whose` ([`super::Subsystem::mark`]).
/// Windows does what it is told to do before a program ends for every program of a file name, so no other
/// program's may be the same. The name the desktop shows is in the file beside the program, without that.
pub fn file_name_within(whose: &str, package: &str, label: &str, room: usize) -> String {
    let mark = mark(whose);
    let room = room.saturating_sub(mark.len());
    program_name_within(package, label, room) + &mark
}

/// What the desktop calls the program of the file name `name` ([`file_name_within`]), also one of an
/// earlier release's.
pub fn without_mark<'a>(whose: &str, name: &'a str) -> &'a str {
    name.strip_suffix(&mark(whose)).unwrap_or(name)
}

/// [`program_name`] for a folder whose path leaves room for `room` characters of it.
pub fn program_name_within(package: &str, label: &str, room: usize) -> String {
    // One more is put after a device's name.
    let longest = room.saturating_sub(1).clamp(1, LONGEST_NAME);
    let mut name = String::new();
    let mut length = 0;
    for c in shown_name(package, label).chars() {
        if "<>:\"/\\|?*".contains(c) {
            continue;
        }
        length += c.len_utf16();
        if length > longest {
            break;
        }
        name.push(c);
    }
    // Windows drops the dots and spaces at the end of a name.
    let mut name = name.trim_matches(['.', ' ']).to_owned();
    if name.is_empty() {
        name = package.chars().take(longest).collect();
        name.truncate(name.trim_end_matches('.').len());
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    // Windows counts the raised digits as digits here.
    let plain: String = (stem.chars())
        .map(|c| match c {
            '\u{b9}' => '1',
            '\u{b2}' => '2',
            '\u{b3}' => '3',
            c => c,
        })
        .collect();
    if is_device_name(&plain) || matches!(&*plain.to_ascii_lowercase(), "conin$" | "conout$") {
        return format!("{name}_");
    }
    name
}

/// The folder of `package` in a user's. Android tells packages apart by the case of their letters
/// and Windows does not, and a package name can be longer than a path has room for or begin as a
/// device's: such a package's folder says so with a sign no package name has, and tells it apart by
/// a digest. Any other subsystem's identifier has one in the same way.
pub fn folder_name(package: &str) -> String {
    let stem = package.split('.').next().unwrap_or_default();
    // Of an identifier that is no Android package, only what is in one is a folder's name.
    let is_known = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_';
    let plain = package.len() <= LONGEST_FOLDER
        && !package.contains(|c: char| c.is_ascii_uppercase() || !is_known(c))
        && !is_device_name(stem);
    if plain {
        return package.to_owned();
    }
    let digest = hex(&Sha256::digest(package));
    let first: String = (package.chars().take(LONGEST_FOLDER - 18))
        .map(|c| if is_known(c) { c } else { '-' })
        .collect();
    format!("~{first}~{}", &digest[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKAGE: &str = "org.example.app";

    #[test]
    fn fr37_a_program_is_called_as_its_app() {
        for name in [
            "Settings",
            "메모",
            "Notes 2.0",
            "Ärzte & Co",
            "\u{1f468}\u{200d}\u{1f469}",
        ] {
            assert_eq!(program_name(PACKAGE, name), name);
        }
        assert_eq!(
            program_name(PACKAGE, "  Two\nlines\u{a0}here "),
            "Two lines here"
        );
    }

    #[test]
    fn nfr5_a_hostile_label_names_a_file_in_its_own_folder_and_no_device() {
        for (label, name) in [
            ("..\\..\\Windows\\explorer", "Windowsexplorer"),
            ("C:/Users", "CUsers"),
            ("a:stream", "astream"),
            ("dots... . ", "dots"),
            ("..", PACKAGE),
            ("...hidden", "hidden"),
            ("", PACKAGE),
            ("\u{202e}\u{200b}", PACKAGE),
            ("NUL", "NUL_"),
            ("con.txt", "con.txt_"),
            ("COM\u{b9}", "COM\u{b9}_"),
            ("conout$", "conout$_"),
            // It would be shown as "Exam exe.pdf".
            ("Exam \u{202e}fdp.exe", "Exam fdp.exe"),
            ("tab\tand\0nothing", "tab andnothing"),
        ] {
            assert_eq!(program_name(PACKAGE, label), name, "{label:?}");
        }
        for label in ["x".repeat(500), "\u{1f600}".repeat(500), ".".repeat(500)] {
            let name = program_name(PACKAGE, &label);
            assert!((1..=LONGEST_NAME).contains(&name.encode_utf16().count()));
        }
        let long = format!("a.{}", "b".repeat(200));
        assert_eq!(program_name(&long, "").len(), LONGEST_NAME);
        assert_eq!(program_name("con.example", ""), "con.example_");
    }

    #[test]
    fn fr37_a_name_leaves_room_for_the_path_of_its_folder() {
        for (label, room, name) in [
            ("Personalization Services", 30, "Personalization Services"),
            ("Personalization Services", 12, "Personaliza"),
            // The space the cut leaves at the end goes too.
            ("Personalization Services", 17, "Personalization"),
            ("NUL and more", 4, "NUL_"),
            ("", 8, "org.exa"),
            ("Clock", 0, "C"),
        ] {
            assert_eq!(program_name_within(PACKAGE, label, room), name, "{label:?}");
        }
    }

    #[test]
    fn x_fr35_a_file_name_says_that_the_program_is_dsas() {
        for (label, room, name) in [
            ("Clock", 60, "Clock (DSA)"),
            ("시계", 60, "시계 (DSA)"),
            ("Personalization Services", 23, "Personalization (DSA)"),
            ("NUL", 60, "NUL_ (DSA)"),
        ] {
            let named = file_name_within("DSA", PACKAGE, label, room);
            assert_eq!(named, name);
            assert!(named.len() < room || room == 60);
            assert_eq!(format!("{} (DSA)", without_mark("DSA", &named)), named);
        }
        assert_eq!(without_mark("DSA", "Clock"), "Clock");
    }

    #[test]
    fn fr37_every_package_has_a_folder_of_its_own() {
        assert_eq!(folder_name(PACKAGE), PACKAGE);
        let long = |end: &str| format!("org.example.{}{end}", "a".repeat(200));
        let packages = [
            "ubuntu-24.04/../../../windows".to_owned(),
            "ubuntu-24.04/..\\..\\windows".to_owned(),
            "ubuntu-24.04/계산기.desktop".to_owned(),
            "com.example.Notes".to_owned(),
            "com.example.notes".to_owned(),
            "com.example.NOTES".to_owned(),
            "con.example".to_owned(),
            long("1"),
            long("2"),
        ];
        let mut folders: Vec<String> = (packages.iter())
            .map(|package| folder_name(package).to_lowercase())
            .collect();
        for folder in &folders {
            assert!(folder.len() <= LONGEST_FOLDER, "{folder}");
            assert!(!folder.contains(['/', '\\', ' ']), "{folder}");
            assert!(!is_device_name(folder.split('.').next().unwrap()));
        }
        folders.sort();
        folders.dedup();
        assert_eq!(folders.len(), packages.len());
    }
}
