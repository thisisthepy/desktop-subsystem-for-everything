//! One run of a subsystem's program that the host's own scheduler makes, on the day on which something goes that
//! nobody uses ([`dsx_files::feature_store`]). The subsystem need not run for that, nor the user open anything.
//!
//! Nothing is asked of the host as long as there is nothing that could go. When the day comes and what was to go
//! was used meanwhile, that run asks for the next one, so the host is not told of each use.

use std::io;
use std::path::PathBuf;

use dsx_files::feature_book::Day;
use dsx_files::file_write::replace;

#[cfg_attr(windows, path = "maintenance.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "maintenance.linux.rs")]
#[cfg_attr(target_os = "macos", path = "maintenance.macos.rs")]
mod host;

/// Who the run is for, and with whose rights it is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    /// The user who asks, while they are signed in.
    User,
    /// The computer, for a service of its own.
    Computer,
}

/// What a subsystem has the host run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Maintenance {
    /// What the host's scheduler knows it by.
    pub name: String,
    pub whose: Whose,
    /// What it does, for who looks at what the host has to run.
    pub what: &'static str,
    pub program: PathBuf,
    pub arguments: Vec<String>,
    /// The file that says for which day the host was asked.
    pub note: PathBuf,
}

/// One run, on a day.
struct Run<'a> {
    of: &'a Maintenance,
    day: Day,
}

impl Maintenance {
    /// The day that the host was asked for.
    fn asked(&self) -> Option<Day> {
        let text = std::fs::read_to_string(&self.note).ok()?;
        text.trim().parse().ok()
    }

    /// Has the host run it on `next`, unless it does on an earlier day already, or never without one.
    pub fn follow(&self, next: Option<Day>) -> Result<(), String> {
        let at = |why: io::Error| format!("{}: {why}", self.note.display());
        match (self.asked(), next) {
            (None, None) => Ok(()),
            (Some(asked), Some(next)) if asked <= next => Ok(()),
            (_, Some(day)) => {
                host::ask(&Run { of: self, day })?;
                replace(&self.note, day.to_string().as_bytes(), "new").map_err(at)
            }
            (Some(_), None) => self.clear(),
        }
    }

    /// The run that was asked for is over: the host has none now.
    pub fn ran(&self) -> Result<(), String> {
        match self.asked() {
            Some(_) => self.clear(),
            None => Ok(()),
        }
    }

    /// Has the host forget it.
    pub fn clear(&self) -> Result<(), String> {
        host::forget(&self.name, self.whose)?;
        match std::fs::remove_file(&self.note) {
            Err(why) if why.kind() != io::ErrorKind::NotFound => Err(why.to_string()),
            _ => Ok(()),
        }
    }
}

/// One for the tests of the hosts' forms.
#[cfg(test)]
fn for_a_test(program: &str, arguments: &[&str], whose: Whose) -> Maintenance {
    Maintenance {
        name: "a".into(),
        whose,
        what: "Remove what is not used",
        program: program.into(),
        arguments: arguments.iter().map(|word| (*word).into()).collect(),
        note: PathBuf::new(),
    }
}
