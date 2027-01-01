//! Programs of Windows that the guest runs: how the kernel is told to start `dsl-run` in place of
//! one, and what `dsl-run` tells the host of the words and variables it was started with.
//!
//! A path is told by its place ([`place`]), and the host makes its own path of it: it alone knows
//! where its folders are. What is no path stays as it was typed.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};

use dsl_integration_protocol::shares::{plain, DRIVES, FOLDER};
use dsl_run_protocol::types::{Argument, Variable};

#[cfg(target_os = "linux")]
#[path = "handed.linux.rs"]
pub mod handed;
#[cfg(target_os = "linux")]
#[path = "run.linux.rs"]
pub mod run;

/// This program in the guest's first files, and as every distribution has it.
pub const FIRST: &str = "/dsl/run/dsl-run";
pub const PROGRAM: &str = "/run/dsl/parts/run/dsl-run";

/// The word that has `dsl-run` tell the kernel of itself again.
pub const REGISTER: &str = "--register";

/// Where the kernel has the programs that others are started by. It is one list for the whole guest.
pub const FORMATS: &str = "/proc/sys/fs/binfmt_misc";

/// The variable that names those the user passes to programs of Windows, as in WSL.
const CHOSEN: &str = "WSLENV";

/// Has the kernel start `program` for every file that begins as programs of Windows do (`MZ`).
///
/// `P` has the kernel say the name the program was called by too, and `F` has it open `program`
/// now: whatever a distribution puts at that place later is not what runs.
pub fn register(program: &str) -> io::Result<()> {
    let line = format!(":DSLWindows:M::MZ::{program}:PF");
    match std::fs::write(Path::new(FORMATS).join("register"), line) {
        // It knows already.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        done => done,
    }
}

/// A mount of the distribution's, of `/proc/self/mountinfo`.
struct Mount {
    at: PathBuf,
    /// What of it is mounted, when it is of the host's folders: the folder's name and the way
    /// from there.
    host: Option<(String, String)>,
}

fn mount(line: &str) -> Option<Mount> {
    let (mount, source) = line.split_once(" - ")?;
    let mut mount = mount.split(' ').skip(3);
    let (root, at) = (plain(mount.next()?), plain(mount.next()?));
    let mut source = source.split(' ');
    let hosts = source.next() == Some("hosted");
    let name = source.next().unwrap_or_default();
    let known = name == DRIVES || name.starts_with(FOLDER);
    Some(Mount {
        at: at.into(),
        host: (hosts && known).then(|| (name.to_owned(), root)),
    })
}

/// The place of the whole path `path`, by the distribution's mounts: `drives:c/a.txt` for one of
/// the host's files, and the path itself for one of its own.
pub fn place(path: &str, mounts: &str) -> String {
    let covers = |mount: &Mount| Path::new(path).starts_with(&mount.at);
    // The last of those that are mounted at one place is the one that is seen.
    let seen = (mounts.lines().filter_map(mount).filter(covers))
        .max_by_key(|mount| mount.at.components().count());
    let Some((mount, (name, root))) =
        seen.and_then(|mut mount| Some((mount.at, mount.host.take()?)))
    else {
        return path.to_owned();
    };
    let rest = Path::new(path).strip_prefix(mount).unwrap_or(Path::new(""));
    let rest = rest.to_str().unwrap_or_default();
    let way = [root.trim_matches('/'), rest];
    let way: Vec<&str> = way.into_iter().filter(|part| !part.is_empty()).collect();
    format!("{name}:{}", way.join("/"))
}

/// Where a path that was typed leads, when it is a file or folder that is there or can be made
/// there. The links on the way are followed, and the last name stays: it may be a link's own.
pub fn whole(path: &str) -> Option<String> {
    let path = Path::new(path);
    let whole = match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => folder.canonicalize().ok()?.join(name),
        _ => path.canonicalize().ok()?,
    };
    whole.to_str().map(str::to_owned)
}

/// Whether a word is a path of the guest's rather than an option of a program of Windows (`/c`,
/// `/out:x`): it begins at `/` and has a folder in it.
fn may_be_a_path(word: &str) -> bool {
    let mut parts = Path::new(word).components();
    parts.next() == Some(Component::RootDir) && parts.count() > 1
}

/// The arguments of a program. A path that means a file of the guest's has its place.
pub fn arguments(words: &[OsString], mounts: &str) -> Result<Vec<Argument>, String> {
    let one = |word: &OsString| {
        let text = text(word, "an argument")?;
        let path = may_be_a_path(&text).then(|| whole(&text)).flatten();
        let place = path.map(|path| place(&path, mounts)).unwrap_or_default();
        Ok(Argument { text, place })
    };
    words.iter().map(one).collect()
}

/// What the program is called: its own file name when the whole path was typed, whose `/` a
/// program of Windows would take for an option.
pub fn name(typed: &OsStr, program: &str) -> String {
    let typed = typed
        .to_str()
        .filter(|name| !name.is_empty() && !name.contains('/'));
    let own = || program.rsplit('/').next().unwrap_or(program);
    typed.unwrap_or_else(own).to_owned()
}

/// The variables that the user chose to pass, by the list in [`CHOSEN`]: names with a colon
/// between them, each with what is done to its value. `/p` has a path become the host's, `/l` a
/// list of paths, and `/u` names one that is passed only the other way.
pub fn variables(
    value_of: impl Fn(&str) -> Option<OsString>,
    mounts: &str,
) -> Result<Vec<Variable>, String> {
    let Some(chosen) = value_of(CHOSEN) else {
        return Ok(Vec::new());
    };
    let chosen = text(&chosen, CHOSEN)?;
    let mut variables = Vec::new();
    for one in chosen.split(':') {
        let (name, flags) = one.split_once('/').unwrap_or((one, ""));
        let has = |flag: char| flags.contains(flag);
        let Some(value) = value_of(name).filter(|_| !name.is_empty() && !has('u')) else {
            continue;
        };
        let value = text(&value, name)?;
        let paths: Vec<&str> = if has('l') {
            value.split(':').collect()
        } else if has('p') {
            vec![&value]
        } else {
            Vec::new()
        };
        let paths = paths.into_iter().filter(|path| path.starts_with('/'));
        let places = paths.map(|path| {
            let whole = whole(path).unwrap_or_else(|| path.to_owned());
            place(&whole, mounts)
        });
        variables.push(Variable {
            name: name.to_owned(),
            places: places.collect(),
            value,
        });
    }
    Ok(variables)
}

/// The words of Windows are text, and those of Linux any bytes.
pub fn text(word: &OsStr, what: &str) -> Result<String, String> {
    let text = word.to_str().map(str::to_owned);
    text.ok_or_else(|| format!("{what} is no text: {}", word.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "30 1 0:20 / / rw - overlay overlay rw\n\
        37 30 0:32 / /mnt rw,nosuid shared:1 - hosted drives rw\n\
        36 30 0:31 / /home/me/My\\040work rw,nosuid - hosted share-1 rw\n\
        38 30 0:31 /sub /srv/part rw,nosuid - hosted share-1 rw\n\
        39 37 0:40 / /mnt/usb rw - ext4 /dev/sda1 rw\n\
        40 30 0:41 / /gpu ro - hosted cuda rw\n";

    #[test]
    fn l_fr18_a_file_is_told_by_the_folder_of_the_hosts_it_is_in() {
        for (path, there) in [
            ("/mnt/c/a b.txt", "drives:c/a b.txt"),
            ("/mnt/c", "drives:c"),
            ("/home/me/My work/x", "share-1:x"),
            ("/home/me/My work", "share-1:"),
            ("/srv/part/x", "share-1:sub/x"),
            // What the distribution mounted over it is its own.
            ("/mnt/usb/x", "/mnt/usb/x"),
            ("/mntx/c", "/mntx/c"),
            ("/etc/passwd", "/etc/passwd"),
            // Not one that the user shares.
            ("/gpu/x", "/gpu/x"),
        ] {
            assert_eq!(place(path, MOUNTS), there, "{path}");
        }
    }

    #[test]
    fn l_fr18_an_option_of_windows_is_no_path() {
        for option in ["/c", "/out:x", "-x", "a/b", "", "/", "c:/x"] {
            assert!(!may_be_a_path(option), "{option}");
        }
        assert!(may_be_a_path("/etc/passwd"));
    }

    #[cfg(unix)]
    #[test]
    fn l_fr18_an_argument_that_names_a_file_has_its_place() {
        let folder = std::env::temp_dir().canonicalize().unwrap();
        let folder = folder.join(format!("dsl-run-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("real")).unwrap();
        std::os::unix::fs::symlink("real", folder.join("link")).unwrap();
        let path = |name: &str| folder.join(name).to_str().unwrap().to_owned();
        let words = [path("link/new.txt"), "/no-such/x".into(), "/c".into()];
        let words = words.map(OsString::from);
        let places: Vec<String> = arguments(&words, MOUNTS)
            .unwrap()
            .into_iter()
            .map(|argument| argument.place)
            .collect();
        assert_eq!(places, [path("real/new.txt"), "".into(), "".into()]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn l_fr18_only_the_variables_the_user_chose_are_passed() {
        let value_of = |name: &str| {
            let value = match name {
                "WSLENV" => "PLAIN:DIR/p:LIST/l:BACK/u:FORTH/w:MISSING::WORD/p",
                "PLAIN" => "/mnt/c/x",
                "DIR" => "/mnt/c/no-such/x",
                "LIST" => "/mnt/c/no-such/a:relative:/no-such/b",
                "BACK" | "FORTH" | "SECRET" | "WORD" => "word",
                _ => return None,
            };
            Some(OsString::from(value))
        };
        let passed = variables(value_of, MOUNTS).unwrap();
        let passed: Vec<(&str, &str, Vec<&str>)> = (passed.iter())
            .map(|one| {
                let places = one.places.iter().map(String::as_str).collect();
                (one.name.as_str(), one.value.as_str(), places)
            })
            .collect();
        assert_eq!(
            passed,
            [
                ("PLAIN", "/mnt/c/x", vec![]),
                ("DIR", "/mnt/c/no-such/x", vec!["drives:c/no-such/x"]),
                (
                    "LIST",
                    "/mnt/c/no-such/a:relative:/no-such/b",
                    vec!["drives:c/no-such/a", "/no-such/b"]
                ),
                ("FORTH", "word", vec![]),
                ("WORD", "word", vec![]),
            ]
        );
        assert!(variables(|_| None, MOUNTS).unwrap().is_empty());
    }

    #[test]
    fn l_fr18_a_program_is_called_by_its_name() {
        let program = "/mnt/c/Windows/system32/cmd.exe";
        assert_eq!(name("cmd.exe".as_ref(), program), "cmd.exe");
        assert_eq!(name(program.as_ref(), program), "cmd.exe");
        assert_eq!(name("".as_ref(), program), "cmd.exe");
    }
}
