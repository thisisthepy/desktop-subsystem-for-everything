//! `dsl-path`: the host's path for a file that the distribution sees, and the distribution's for one of the host's.
//! Its options are those of WSL's command for the same.
//!
//! Where the host's folders are is known by the host alone, so it converts, by the rules that it has for everything
//! else. What is here is what a path means in the folder this runs in.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use dsl_integration_protocol::shares::FOLDER;

use crate::door::{ask, Asked};
use crate::open::here;

/// The name it is called by.
pub const NAME: &str = "dsl-path";

const USAGE: &str = "\
usage: dsl-path [-a] [-u | -w | -m] <path>
  -a  give a whole path
  -u  from a path of the host's to one of the distribution's (without any of these three too)
  -w  from a path of the distribution's to one of the host's
  -m  as -w, with / in place of \\";

/// Whether this program was started by that name.
pub fn is_called(started_as: Option<&OsStr>) -> bool {
    started_as.and_then(|name| Path::new(name).file_name()) == Some(OsStr::new(NAME))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    Guest,
    Host,
    /// The host's, with slashes.
    Mixed,
}

#[derive(Debug, PartialEq, Eq)]
struct Wanted<'a> {
    to: To,
    is_whole: bool,
    path: &'a str,
}

/// `None` for the words of someone who asks how it is used.
fn parse(words: &[OsString]) -> Result<Option<Wanted<'_>>, String> {
    let (mut to, mut is_whole, mut path) = (None, false, None);
    let mut has_options = true;
    for word in words {
        let word = word.to_str().ok_or("the path is no text")?;
        match word {
            "--" if has_options => has_options = false,
            "--help" if has_options => return Ok(None),
            _ if has_options && word.len() > 1 && word.starts_with('-') => {
                for letter in word[1..].chars() {
                    let which = match letter {
                        'a' => {
                            is_whole = true;
                            continue;
                        }
                        'u' => To::Guest,
                        'w' => To::Host,
                        'm' => To::Mixed,
                        _ => return Err(format!("{word} is not an option\n{USAGE}")),
                    };
                    if to.replace(which).is_some_and(|before| before != which) {
                        return Err(format!("-u, -w and -m do not go together\n{USAGE}"));
                    }
                }
            }
            _ if path.replace(word).is_some() => {
                return Err(format!("one path at a time\n{USAGE}"));
            }
            _ => {}
        }
    }
    let path = path.filter(|path| !path.is_empty());
    Ok(Some(Wanted {
        to: to.unwrap_or(To::Guest),
        is_whole,
        path: path.ok_or_else(|| format!("no path is given\n{USAGE}"))?,
    }))
}

/// The whole path of `path` in the folder `folder`, by its text alone: for what is not there.
fn by_text(folder: &Path, path: &str) -> PathBuf {
    let mut whole = PathBuf::from("/");
    for part in folder.join(path).components() {
        match part {
            Component::Normal(name) => whole.push(name),
            Component::ParentDir => drop(whole.pop()),
            _ => {}
        }
    }
    whole
}

/// The end of `host`, the host's path for `whole`, that names it from `folder`; all of it for what is elsewhere.
fn from_here(host: &str, whole: &Path, folder: &Path) -> String {
    let Ok(below) = whole.strip_prefix(folder) else {
        return host.to_owned();
    };
    let parts = below.components().count();
    if parts == 0 {
        return ".".to_owned();
    }
    let between = if host.starts_with('/') { '/' } else { '\\' };
    let start = host.rmatch_indices(between).nth(parts - 1);
    start.map_or(host, |(at, _)| &host[at + 1..]).to_owned()
}

fn converted(wanted: &Wanted<'_>) -> Result<String, String> {
    let folder = std::env::current_dir().map_err(|why| format!("the current folder: {why}"))?;
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").map_err(|why| why.to_string())?;
    let is_whole = wanted.is_whole || Path::new(wanted.path).is_absolute();
    if wanted.to == To::Guest {
        let told = ask(&Asked::ToGuest(wanted.path.to_owned()))?;
        let path = here(&told, &mounts);
        if path == told && told.starts_with(FOLDER) && told.contains(':') {
            return Err("the distribution does not have that folder any more".into());
        }
        if !wanted.is_whole || path.starts_with('/') {
            return Ok(path);
        }
        return Ok(by_text(&folder, &path).to_string_lossy().into_owned());
    }
    let is_there = std::fs::canonicalize(wanted.path).ok();
    let whole = is_there
        .or_else(|| dsl_run::whole(wanted.path).map(PathBuf::from))
        .unwrap_or_else(|| by_text(&folder, wanted.path));
    let text = whole.to_str().ok_or("the path is no text")?;
    let host = ask(&Asked::ToHost(dsl_run::place(text, &mounts)))?;
    let given = if is_whole {
        host
    } else {
        from_here(&host, &whole, &folder)
    };
    Ok(match wanted.to {
        To::Mixed if !Path::new(&given).is_absolute() => given.replace('\\', "/"),
        _ => given,
    })
}

pub fn main(words: &[OsString]) -> Result<(), String> {
    let text = match parse(words)? {
        None => USAGE.to_owned(),
        Some(wanted) => converted(&wanted).map_err(|why| format!("{}: {why}", wanted.path))?,
    };
    writeln!(std::io::stdout(), "{text}").map_err(|why| why.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr25_the_options_are_those_of_wsls_command() {
        let of = |words: &[&str]| {
            let words: Vec<OsString> = words.iter().map(OsString::from).collect();
            let wanted = parse(&words)?;
            Ok::<_, String>(wanted.map(|one| (one.to, one.is_whole, one.path.to_owned())))
        };
        let is = |to, is_whole, path: &str| Ok(Some((to, is_whole, path.to_owned())));
        assert_eq!(of(&[r"C:\a"]), is(To::Guest, false, r"C:\a"));
        assert_eq!(of(&["-u", r"C:\a"]), is(To::Guest, false, r"C:\a"));
        assert_eq!(of(&["-aw", "."]), is(To::Host, true, "."));
        assert_eq!(of(&["-m", "-a", "x"]), is(To::Mixed, true, "x"));
        assert_eq!(of(&["-w", "--", "-x"]), is(To::Host, false, "-x"));
        assert_eq!(of(&["--help"]), Ok(None));
        for wrong in [
            &["-w"][..],
            &["-u", "-w", "x"],
            &["-x", "x"],
            &["a", "b"],
            &[""],
        ] {
            assert!(of(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn l_fr25_a_path_from_the_current_folder_stays_one() {
        let folder = Path::new("/mnt/c/work");
        let given = |host: &str, whole: &str| from_here(host, Path::new(whole), folder);
        assert_eq!(given(r"C:\work\a\b", "/mnt/c/work/a/b"), r"a\b");
        assert_eq!(given(r"C:\work", "/mnt/c/work"), ".");
        assert_eq!(given(r"C:\other", "/mnt/c/other"), r"C:\other");
        assert_eq!(given("/Users/ana/x", "/mnt/c/work/x"), "x");
        // From the root, whose way on the host has names of its own before it.
        let host = r"\\dsx\ubuntu\etc\passwd";
        let given = from_here(host, Path::new("/etc/passwd"), Path::new("/"));
        assert_eq!(given, r"etc\passwd");
    }

    #[test]
    fn l_fr25_what_is_not_there_is_named_by_its_text() {
        let folder = Path::new("/home/ana");
        for (path, whole) in [
            ("new/x", "/home/ana/new/x"),
            ("../bo/./y", "/home/bo/y"),
            ("/a/../../b", "/b"),
        ] {
            assert_eq!(by_text(folder, path), Path::new(whole), "{path}");
        }
    }

    #[test]
    fn l_fr25_the_program_goes_by_its_name() {
        assert!(is_called(Some(OsStr::new("/usr/bin/dsl-path"))));
        assert!(!is_called(Some(OsStr::new(crate::units::PROGRAM))));
    }
}
