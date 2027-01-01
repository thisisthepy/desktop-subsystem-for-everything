//! Programs of a Windows host that a distribution runs, as `explorer.exe .` typed in its shell.
//!
//! The guest's kernel starts `dsl-run` (`guest/run/`) in place of a file that is a program of
//! Windows. That connects to this service, says what is to be run, and carries the program's
//! standard streams. The program is this service's child: it runs in the session of the user who
//! opened DSL and with that user's ordinary rights, also when DSL was opened by an administrator
//! ([`dsx_base::user::ordinary_token`]). The kernel's process, which has fewer rights than
//! the user, only carries the bytes.
//!
//! Whoever may run a program here may do all that the user may. So whether a distribution may is
//! decided here, at each request ([`switches`]), and nothing the guest says is part of it. Which
//! distribution asks is known by a key that the service makes at each of its starts and tells the guest's
//! first program alone. That one opens each connection, says the key on it and hands it to the
//! program of the distribution that asked, so no distribution ever has a key. The name of a
//! device would not do: a distribution's root can make a device of any name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use dsl_base_protocol::types::WindowsPrograms;
use dsl_run_protocol::types::RunProgram;
use dsx_process::terminal::quote_argument;

use crate::integration::shell_folder::{shown_at, Places};
use crate::own_settings;

#[cfg(windows)]
#[path = "../../platform/windows/programs/mod.rs"]
mod windows;
#[cfg(windows)]
pub use windows::{in_console, Links};

/// The most characters Windows takes as one command line, with its end.
#[cfg_attr(not(windows), allow(dead_code))]
const LONGEST_LINE: usize = 32_767;

/// Where the host shows the distributions' files.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SHOWN_AT: &str = r"\\dsx";

type Key = [u8; 32];

/// Whether the distribution `id` runs the host's programs now, and whether its shells find them by
/// the host's `PATH`. This is the one place that says it, and it asks each time: the user may
/// change both while the distribution runs.
pub fn switches(state: &Path, id: &str) -> (bool, bool) {
    let now = own_settings::now(state, id);
    let run = cfg!(windows) && now.windows_programs == Some(true);
    (run, run && now.windows_path == Some(true))
}

/// The distributions that were started, by the key each one asks with.
pub struct Programs {
    state: PathBuf,
    keys: Mutex<BTreeMap<String, Key>>,
}

impl Programs {
    pub fn new(state: &Path) -> Programs {
        Programs {
            state: state.to_owned(),
            keys: Mutex::default(),
        }
    }

    /// What the guest is told of the distribution `id`, which starts, or `None` on a host that is
    /// not Windows: there is nothing to run. One that may not run the host's programs now has its
    /// key too, since the user may turn them on while it runs.
    pub fn starts(&self, id: &str) -> Result<Option<WindowsPrograms>, String> {
        if !cfg!(windows) {
            return Ok(None);
        }
        // Its own file, which the guest reads as it starts, may turn the PATH off as well.
        let chosen = own_settings::chosen(&self.state, id);
        let path = if chosen.windows_path == Some(false) {
            String::new()
        } else {
            let hosts = std::env::var_os("PATH").unwrap_or_default();
            path(&Places::of(&self.state, id), &hosts)
        };
        let key = self.new_key(id)?.to_vec();
        Ok(Some(WindowsPrograms { key, path }))
    }

    /// Another key for `id`: the one of its last start counts no more.
    fn new_key(&self, id: &str) -> Result<Key, String> {
        let mut key = Key::default();
        getrandom::getrandom(&mut key)
            .map_err(|why| format!("the computer gives no random numbers: {why}"))?;
        self.keys().insert(id.to_owned(), key);
        Ok(key)
    }

    /// The distribution that asks with this key.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn asks(&self, key: &[u8]) -> Option<String> {
        let keys = self.keys();
        let one = keys.iter().find(|(_, own)| *own == key);
        one.map(|(id, _)| id.clone())
    }

    fn keys(&self) -> MutexGuard<'_, BTreeMap<String, Key>> {
        self.keys.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The folders of the host's `PATH` as a distribution has them, for its own. One it does not see,
/// or that it would read as two, is left out.
fn path(places: &Places, hosts: &std::ffi::OsStr) -> String {
    let mut folders: Vec<String> = Vec::new();
    for folder in std::env::split_paths(hosts) {
        let folder = folder.to_str().and_then(|path| places.guest(path).ok());
        // What is not below a drive has its place in a home that only the guest knows.
        let folder = folder.filter(|path| path.starts_with('/') && !path.contains([':', '\n']));
        if let Some(folder) = folder.filter(|folder| !folders.contains(folder)) {
            folders.push(folder);
        }
    }
    folders.join(":")
}

/// What Windows is asked to start.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
struct Line {
    program: String,
    /// The program's name and its arguments, as a program of Windows reads them.
    line: String,
    /// The current folder, or why the distribution's has no path here.
    folder: Result<String, String>,
    variables: Vec<(String, String)>,
}

/// Reads what the distribution `id` asks for. `places` is what it sees of the host.
#[cfg_attr(not(windows), allow(dead_code))]
fn line(asked: &RunProgram, places: &Places, id: &str) -> Result<Line, String> {
    let shown_at = shown_at(id);
    let host = |place: &str| places.host(place, &shown_at);
    let mut line = quote_argument(&asked.name);
    for argument in &asked.arguments {
        // A name that no file of Windows can have stays as it was typed.
        let place = (!argument.place.is_empty()).then(|| host(&argument.place).ok());
        let text = place.flatten().unwrap_or_else(|| argument.text.clone());
        line.push(' ');
        line.push_str(&quote_argument(&text));
    }
    let variables = asked.variables.iter().map(|variable| {
        let value = if variable.places.is_empty() {
            variable.value.clone()
        } else {
            let places = variable.places.iter().filter_map(|place| host(place).ok());
            places.collect::<Vec<_>>().join(";")
        };
        (variable.name.clone(), value)
    });
    let line = Line {
        program: host(&asked.program)?,
        line,
        folder: host(&asked.folder),
        variables: variables.collect(),
    };
    let mut texts = vec![&line.program, &line.line];
    texts.extend(line.folder.iter());
    texts.extend(
        line.variables
            .iter()
            .flat_map(|(name, value)| [name, value]),
    );
    if texts.iter().any(|text| text.contains('\0')) {
        return Err("a word of it has a zero byte, which Windows takes for its end".into());
    }
    if line.line.encode_utf16().count() >= LONGEST_LINE {
        return Err("its arguments are longer than Windows takes".into());
    }
    if let Some((name, _)) = (line.variables.iter())
        .find(|(name, value)| name.is_empty() || name.contains('=') || value.len() > LONGEST_LINE)
    {
        return Err(format!("the variable {name:?} is none that Windows takes"));
    }
    Ok(line)
}

/// The exit code the guest's shell gets for Windows' own. A shell has the lowest byte alone, so
/// one that would read as a success there is told as 255, and the end by Ctrl+C as shells have it.
#[cfg_attr(not(windows), allow(dead_code))]
fn guest_code(code: u32) -> u32 {
    const CONTROL_C: u32 = 0xc000_013a;
    match code {
        CONTROL_C => 130,
        code if code != 0 && code & 0xff == 0 => 255,
        code => code & 0xff,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsl_run_protocol::types::{Argument, Variable};

    /// What a distribution sees of a Windows host with the drive `C:`.
    fn places() -> Places {
        Places::with_drives(&[("c", r"C:\")])
    }

    fn argument(text: &str, place: &str) -> Argument {
        Argument {
            text: text.into(),
            place: place.into(),
        }
    }

    fn asked() -> RunProgram {
        RunProgram {
            program: "drives:c/Windows/system32/cmd.exe".into(),
            name: "cmd.exe".into(),
            folder: "drives:c/work".into(),
            ..RunProgram::default()
        }
    }

    #[test]
    fn l_fr18_a_distribution_runs_programs_until_the_user_turns_them_off() {
        use crate::own_settings::{choose, Setting};
        let state = std::env::temp_dir().join(format!("dsl-programs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        // Only a host of Windows has any, where a Linux guest is in no sandbox.
        let windows = cfg!(windows);
        assert_eq!(switches(&state, "a"), (windows, windows));
        choose(&state, "a", Setting::WindowsPath, Some("off")).unwrap();
        assert_eq!(switches(&state, "a"), (windows, false));
        choose(&state, "a", Setting::WindowsPath, None).unwrap();
        choose(&state, "a", Setting::WindowsPrograms, Some("off")).unwrap();
        assert_eq!(switches(&state, "a"), (false, false));
        assert_eq!(switches(&state, "b"), (windows, windows));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr18_a_sandbox_runs_nothing_whatever_was_chosen() {
        use dsl_base_protocol::settings::effective;
        use dsl_base_protocol::types::Settings;
        let on = Settings {
            windows_programs: Some(true),
            windows_path: Some(true),
            ..Settings::default()
        };
        let now = effective(&on, &on, true);
        assert_ne!(now.windows_programs, Some(true));
        assert_ne!(now.windows_path, Some(true));
    }

    #[test]
    fn l_fr18_a_distribution_is_known_by_its_own_key_alone() {
        let programs = Programs::new(Path::new("x"));
        let [a, b] = ["a", "b"].map(|id| programs.new_key(id).unwrap());
        assert_ne!(a, b);
        assert_eq!(programs.asks(&a).as_deref(), Some("a"));
        assert_eq!(programs.asks(&b).as_deref(), Some("b"));
        for wrong in [&[][..], &a[..31], &Key::default(), b"a"] {
            assert_eq!(programs.asks(wrong), None);
        }
        // The key of its last start is nobody's.
        let next = programs.new_key("a").unwrap();
        assert_eq!(programs.asks(&a), None);
        assert_eq!(programs.asks(&next).as_deref(), Some("a"));
    }

    // Only Windows shows a distribution's own files by a path.
    #[cfg(windows)]
    #[test]
    fn l_fr18_the_folder_and_the_paths_become_the_hosts() {
        let mut asked = asked();
        asked.arguments = vec![
            argument("/c", ""),
            argument("/mnt/c/a b/x.txt", "drives:c/a b/x.txt"),
            argument("/etc/passwd", "/etc/passwd"),
            // No file of Windows has this name.
            argument("/tmp/a:b", "/tmp/a:b"),
        ];
        let line = line(&asked, &places(), "ubuntu").unwrap();
        assert_eq!(line.program, r"C:\Windows\system32\cmd.exe");
        assert_eq!(line.folder.as_deref(), Ok(r"C:\work"));
        assert_eq!(
            line.line,
            r#"cmd.exe /c "C:\a b\x.txt" \\dsx\ubuntu\etc\passwd /tmp/a:b"#
        );
    }

    // Only Windows shows a distribution's own files by a path.
    #[cfg(windows)]
    #[test]
    fn l_fr18_a_variable_the_user_chose_is_passed_with_its_paths_changed() {
        let mut asked = asked();
        let variable = |name: &str, value: &str, places: &[&str]| Variable {
            name: name.into(),
            value: value.into(),
            places: places.iter().map(|place| place.to_string()).collect(),
        };
        asked.variables = vec![
            variable("PLAIN", "/c:/d", &[]),
            variable("LIST", "", &["drives:c/a", "/srv"]),
        ];
        let variables = line(&asked, &places(), "ubuntu").unwrap().variables;
        assert_eq!(
            variables,
            [
                ("PLAIN".to_owned(), "/c:/d".to_owned()),
                ("LIST".to_owned(), r"C:\a;\\dsx\ubuntu\srv".to_owned())
            ]
        );
        for (name, value) in [("", "x"), ("a=b", "x"), ("a", "x\0y")] {
            asked.variables = vec![variable(name, value, &[])];
            assert!(line(&asked, &places(), "ubuntu").is_err(), "{name:?}");
        }
    }

    #[test]
    fn l_fr18_what_windows_does_not_take_is_refused() {
        let mut long = asked();
        long.arguments = vec![argument(&"x".repeat(LONGEST_LINE), "")];
        assert!(line(&long, &places(), "ubuntu").is_err());
        let mut zero = asked();
        zero.arguments = vec![argument("a\0b", "")];
        assert!(line(&zero, &places(), "ubuntu").is_err());
        let mut outside = asked();
        outside.program = "drives:c/../x.exe".into();
        assert!(line(&outside, &places(), "ubuntu").is_err());
    }

    #[test]
    fn l_fr18_a_failure_never_reads_as_a_success() {
        assert_eq!(guest_code(0), 0);
        assert_eq!(guest_code(3), 3);
        assert_eq!(guest_code(0x100), 255);
        assert_eq!(guest_code(0xc000_013a), 130);
        assert_eq!(guest_code(0xffff_ffff), 255);
    }

    #[cfg(windows)]
    #[test]
    fn l_fr18_the_hosts_path_is_as_the_distribution_has_it() {
        let hosts = r"C:\Windows\system32;C:\Program Files\x;C:\Windows\system32;Z:\none;;relative";
        assert_eq!(
            path(&places(), hosts.as_ref()),
            "/mnt/c/Windows/system32:/mnt/c/Program Files/x"
        );
    }
}
