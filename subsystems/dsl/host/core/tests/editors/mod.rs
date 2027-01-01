//! What editors that know SSH do with a distribution, by the host's own SSH client.

use std::process::{Command, Stdio};

use crate::{program, shell, USER};
use dsl_host_core::ssh;

#[test]
#[ignore = "needs DSL's kernel, a distribution's image and the host's SSH client"]
fn l_fr23_the_hosts_ssh_reaches_the_distribution_and_leaves_no_server() {
    let shell = shell("editors");
    shell.has_a_user();
    let home = shell.state.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let dsl = program(&shell.programs, "dsl").get_program().to_owned();
    let ids = [shell.id.clone()];
    ssh::follow_in(&shell.state, &home, dsl.as_ref(), &ids).unwrap();
    let ssh = |words: &[&str]| {
        let done = Command::new("ssh")
            .arg("-F")
            .arg(home.join(ssh::USERS))
            .arg(format!("{}.dsl", shell.id))
            .args(words)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout).trim().to_owned();
        let complained = String::from_utf8_lossy(&done.stderr).into_owned();
        assert_eq!(complained, "", "{words:?}");
        (done.status.code(), said)
    };
    let servers = || shell.must_as_root(&["sh", "-c", "pgrep -c sshd || true"]);
    let ports = || shell.must_as_root(&["sh", "-c", "ss -Hltn | sort"]);
    let before = ports();

    assert_eq!(ssh(&["id", "-un"]), (Some(0), USER.to_owned()));
    assert_eq!(ssh(&["exit", "7"]).0, Some(7));
    // A session is like one that `dsl shell` opens.
    let path = shell.must(&["printenv", "PATH"]);
    assert_eq!(ssh(&["printenv", "PATH"]).1, path.trim());
    assert_eq!(ssh(&["umask"]).1, "0022");
    // Nothing waits, neither while one is there nor after it.
    assert_eq!(ssh(&["ss", "-Hltn", "|", "sort"]).1, before.trim());
    assert_eq!(servers().trim(), "0");
    assert_eq!(ports(), before);
}
