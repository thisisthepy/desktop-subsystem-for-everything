//! What DSL takes back from a user when its programs are removed from the computer.
//!
//! On Linux and macOS the package runs this as each user who has DSL's state, before its programs
//! go. On Windows setup does it itself, as it also has users who are not signed in.

use std::io;
use std::path::Path;

use crate::integration::menu;
use crate::running::Running;
use crate::{layout, maintenance, ssh, terminal_profiles};

/// Takes away the apps' entries in the host's menu, the terminal program's profiles and what DSL keeps in `state`, except the
/// distributions, the list of them and which one is the default, which a DSL installed later has again. DSL is stopped
/// before.
pub fn leave(state: &Path) -> Result<(), String> {
    if !state.is_dir() {
        return Ok(());
    }
    let at = |why: io::Error| format!("{}: {why}", state.display());
    let running = Running::take(state).map_err(at)?.ok_or("DSL still runs")?;
    menu::clear(state, &[])?;
    terminal_profiles::follow(state, &[])?;
    // A line that cannot be taken out leads to no file then, which SSH passes over: DSL goes all the same.
    if let Err(why) = ssh::clear(state) {
        eprintln!("dsl: {why}");
    }
    maintenance::of(state)?.clear()?;
    let kept = [
        layout::installed(state),
        layout::default_distribution(state),
        layout::distributions(state),
        layout::running(state),
    ];
    for entry in std::fs::read_dir(state).map_err(at)? {
        let entry = entry.map_err(at)?;
        let path = entry.path();
        if kept.contains(&path) {
            continue;
        }
        let gone = if entry.file_type().map_err(at)?.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        gone.map_err(|why| format!("{}: {why}", path.display()))?;
    }
    drop(running);
    std::fs::remove_file(layout::running(state)).map_err(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr11_a_removal_leaves_a_user_the_distributions_alone() {
        let state = std::env::temp_dir().join(format!("dsl-leave-{}", std::process::id()));
        let disk = layout::names(&state, "ubuntu-24.04");
        std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
        std::fs::write(&disk, "a disk").unwrap();
        std::fs::write(layout::installed(&state), "ubuntu-24.04\n").unwrap();
        std::fs::write(layout::default_distribution(&state), "ubuntu-24.04").unwrap();
        std::fs::write(layout::log(&state), "said").unwrap();
        std::fs::create_dir_all(layout::apps(&state).join("icons")).unwrap();
        leave(&state).unwrap();
        let mut left: Vec<_> = std::fs::read_dir(&state)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["default", "distros", "installed"]);
        assert_eq!(std::fs::read(&disk).unwrap(), b"a disk");
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn x_fr11_nothing_is_taken_while_dsl_runs() {
        let state = std::env::temp_dir().join(format!("dsl-stay-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(layout::log(&state), "said").unwrap();
        let running = Running::take(&state).unwrap().unwrap();
        assert_eq!(leave(&state), Err("DSL still runs".to_owned()));
        assert!(layout::log(&state).exists());
        drop(running);
        std::fs::remove_dir_all(&state).unwrap();
    }
}
