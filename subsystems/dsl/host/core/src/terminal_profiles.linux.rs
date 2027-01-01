//! Linux: Konsole's profiles, for a user who has Konsole.

use std::path::{Path, PathBuf};

use dsx_process::terminal::host::{folder_in, is_used, write_in};
use dsx_process::terminal::TerminalProfile;

/// The picture of DSX's settings app, which the package puts among the desktop's.
const ICON: &str = "io.github.thisisthepy.DSX.Settings";

pub fn follow(state: &Path, dsl: &Path, ids: &[String]) -> Result<(), String> {
    // The user's own state is a folder in the user's data folder.
    let data = state.parent().ok_or("the user has no data folder")?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let programs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if !is_used(data, programs) {
        return Ok(());
    }
    follow_in(&folder_in(data), dsl, ids)
}

fn follow_in(folder: &Path, dsl: &Path, ids: &[String]) -> Result<(), String> {
    let profiles: Vec<TerminalProfile> = ids
        .iter()
        .map(|id| super::of(dsl, None, id, ICON, "~"))
        .collect();
    write_in(folder, &dsl.to_string_lossy(), &profiles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distros::display_name;

    #[test]
    fn l_fr6_each_distribution_has_a_profile_until_it_is_removed() {
        let folder = std::env::temp_dir().join(format!("dsl-konsole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let count = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            follow_in(&folder, Path::new("/usr/lib/dsl/bin/dsl"), &ids).unwrap();
            for id in &ids {
                let file = folder.join(format!("{} (DSL).profile", display_name(id)));
                let text = std::fs::read_to_string(file).unwrap();
                assert!(
                    text.contains(&format!("dsl shell -d {id} --cd ~\n")),
                    "{text}"
                );
            }
            std::fs::read_dir(&folder).unwrap().count()
        };
        assert_eq!(count(&["ubuntu-24.04"]), 1);
        assert_eq!(count(&["ubuntu-24.04", "mine"]), 2);
        assert_eq!(count(&["mine"]), 1);
        assert_eq!(count(&[]), 0);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
