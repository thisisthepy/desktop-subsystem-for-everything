//! macOS: the files that the Terminal app takes a profile from, in the folder of DSL's state.
//! Terminal reads no folder by itself, so a profile is in its list from the first time that a
//! distribution is opened in a window from the settings app.

use std::path::Path;

use dsx_process::terminal::host::{self, file_name, remove_in, write_in};
use dsx_process::terminal::TerminalProfile;

use crate::{install, layout};

pub fn follow(state: &Path, dsl: &Path, ids: &[String]) -> Result<(), String> {
    write(state, None, dsl, ids)
}

fn write(state: &Path, told: Option<&Path>, dsl: &Path, ids: &[String]) -> Result<(), String> {
    let folder = layout::terminal_profiles(state);
    if ids.is_empty() {
        return remove_in(&folder);
    }
    let profiles: Vec<TerminalProfile> = ids
        .iter()
        .map(|id| super::of(dsl, told, id, "", "~"))
        .collect();
    write_in(&folder, &profiles).map(drop)
}

/// Opens a window of Terminal with a shell in the distribution `id`. Terminal gets the profile the first
/// time, and only the window after that.
pub fn open(dsl: &Path, state: &Path, id: &str) -> Result<(), String> {
    let is_own = crate::places::state().is_some_and(|own| own == state);
    let told = (!is_own).then_some(state);
    write(state, told, dsl, install::read_installed(state).ids())?;
    let name = file_name(&super::of(dsl, told, id, "", "~"));
    host::open(&layout::terminal_profiles(state).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distros::display_name;

    #[test]
    fn l_fr6_each_distribution_has_a_profile_until_it_is_removed() {
        let state = std::env::temp_dir().join(format!("dsl-terminal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let folder = layout::terminal_profiles(&state);
        let names = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            follow(&state, Path::new("/usr/local/lib/dsl/bin/dsl"), &ids).unwrap();
            let mut names: Vec<String> = host::written_in(&folder)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            names.sort();
            names
        };
        let ubuntu = format!("{} (DSL)", display_name("ubuntu-24.04"));
        assert_eq!(names(&["ubuntu-24.04"]), [&*ubuntu]);
        assert_eq!(names(&["ubuntu-24.04", "mine"]).len(), 2);
        assert_eq!(names(&["ubuntu-24.04"]), [&*ubuntu]);
        assert!(names(&[]).is_empty());
        assert!(!folder.exists());
        std::fs::remove_dir_all(&state).unwrap();
    }
}
