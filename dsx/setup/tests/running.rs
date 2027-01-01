//! x_fr11: a setup ends the programs that run from the folder it replaces, and no other.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use dsx_setup::running::{end_all_from, is_from, running_from};

/// A copy in `folder` of a program that waits for its input to end.
fn waiting(folder: &Path) -> PathBuf {
    let system = std::env::var("SystemRoot").unwrap();
    let program = folder.join("dsx-test-waits.exe");
    std::fs::create_dir_all(folder).unwrap();
    std::fs::copy(Path::new(&system).join(r"System32\sort.exe"), &program).unwrap();
    program
}

#[test]
fn x_fr11_the_programs_of_the_folder_are_ended_and_no_other() {
    let folder = std::env::temp_dir().join(format!("dsx-running-{}", std::process::id()));
    let (ours, other) = (folder.join("DSX"), folder.join("DSX2"));
    let start = |program: PathBuf| {
        let mut command = Command::new(program);
        command.stdin(Stdio::piped()).stdout(Stdio::null());
        command.spawn().unwrap()
    };
    let (mut one, mut another) = (start(waiting(&ours)), start(waiting(&other)));
    let ids = |folder: &Path| -> Vec<u32> {
        let running = running_from(folder).unwrap();
        running.iter().map(|program| program.id).collect()
    };
    assert_eq!(ids(&ours), [one.id()]);
    assert_eq!(end_all_from(&ours), Ok(Vec::new()));
    assert!(ids(&ours).is_empty());
    assert_eq!(ids(&other), [another.id()]);
    assert_eq!(one.wait().unwrap().code(), Some(1));
    another.kill().unwrap();
    another.wait().unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn x_fr11_a_folder_with_a_name_that_begins_the_same_is_another() {
    let folder = Path::new(r"C:\Program Files\DSX\");
    assert!(is_from(folder, Path::new(r"c:\program files\dsx\a\B.exe")));
    assert!(!is_from(folder, Path::new(r"C:\Program Files\DSX2\b.exe")));
    assert!(!is_from(Path::new(""), Path::new(r"C:\b.exe")));
}
