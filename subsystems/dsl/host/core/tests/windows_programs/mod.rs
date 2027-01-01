//! Programs of the Windows host, run from a distribution's shell.

use super::*;
use dsl_host_core::own_settings::{choose, Setting};

/// What the program wrote, without the line's end.
fn said(done: &Output) -> String {
    String::from_utf8_lossy(&done.stdout).trim_end().to_owned()
}

/// Has a shell of the distribution run `script`, whichever code it ends with.
fn run_script(shell: &Shell, script: &str) -> Output {
    shell.feed(&["sh"], script)
}

/// Whether the groups that `whoami` lists are of a program that an administrator opened as one.
fn is_elevated(groups: &str) -> bool {
    groups.contains("S-1-16-12288") || groups.contains("S-1-16-16384")
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr18_a_program_of_windows_runs_from_the_shell() {
    let shell = shell("windows-programs");
    shell.has_a_user();
    let code = |command: &[&str]| shell.run(command).status.code();
    assert_eq!(code(&["cmd.exe", "/c", "exit", "3"]), Some(3));
    let found = run_script(&shell, "echo hi | findstr.exe hi");
    assert_eq!((said(&found), found.status.code()), ("hi".into(), Some(0)));
    assert_eq!(
        run_script(&shell, "echo no | findstr.exe hi").status.code(),
        Some(1)
    );
    let errors = run_script(&shell, "cmd.exe /c 'echo wrong>&2' 2>&1 >/dev/null");
    // What DSL says of the home, which is no folder of Windows, comes the same way before it.
    assert_eq!(said(&errors).lines().last(), Some("wrong"));

    // The host's PATH comes after the distribution's own, in a login shell too.
    let path = said(&run_script(&shell, "sh -lc 'echo $PATH'"));
    let place = |folder: &str| path.to_lowercase().find(folder);
    let (own, hosts) = (place("/usr/bin"), place("/windows/system32"));
    assert!(own.is_some() && own < hosts, "{path}");

    // systemd clears the kernel's list of formats and fills it anew.
    shell.must_as_root(&["systemctl", "restart", "systemd-binfmt"]);
    assert_eq!(code(&["cmd.exe", "/c", "exit", "4"]), Some(4));

    // Files as the streams, and paths that become the host's: the current folder and an argument.
    let (folder, place) = shell.share("for-windows");
    std::fs::write(folder.join("in.txt"), "no\r\nhi there\r\n").unwrap();
    let quoted = format!("'{place}'");
    shell.script(&format!("cd {quoted} && findstr.exe hi < in.txt > out.txt"));
    let out = std::fs::read_to_string(folder.join("out.txt")).unwrap();
    assert_eq!(out.trim_end(), "hi there");
    let here = said(&run_script(
        &shell,
        &format!("cd {quoted} && cmd.exe /c cd"),
    ));
    let same = |path: &str| std::fs::canonicalize(path).unwrap();
    assert_eq!(same(&here), std::fs::canonicalize(&folder).unwrap());
    let argument = run_script(&shell, &format!("findstr.exe hi {quoted}/in.txt"));
    assert_eq!(said(&argument), "hi there");

    // Only the variables that the user chose.
    let word = |chosen: &str| {
        let command = format!("DSL_WORD=one {chosen} cmd.exe /c 'echo %DSL_WORD%'");
        said(&run_script(&shell, &command))
    };
    assert_eq!(word("WSLENV=DSL_WORD"), "one");
    assert_eq!(word("WSLENV="), "%DSL_WORD%");

    // The user's own rights, and an administrator's only where the user has no others.
    let who = |arguments: &[&str]| {
        let done = Command::new("whoami.exe").args(arguments).output().unwrap();
        said(&done)
    };
    // By its place: Git for Windows has a program of the same name, which knows no groups and may come
    // first in the user's `Path`.
    let there = |argument: &str| {
        let whoami = "cmd.exe /c '%SystemRoot%\\System32\\whoami.exe'";
        said(&run_script(&shell, &format!("{whoami} {argument}")))
    };
    assert_eq!(there(""), who(&[]));
    let groups = there("/groups");
    assert!(groups.contains("S-1-16-"), "no level is among {groups}");
    let has_ordinary = dsx_base::user::ordinary_token().unwrap().is_some();
    if has_ordinary || !is_elevated(&who(&["/groups"])) {
        assert!(!is_elevated(&groups), "{groups}");
    }

    // Turned off, none runs, and the change counts at once.
    let turn = |value| choose(&shell.state, &shell.id, Setting::WindowsPrograms, value).unwrap();
    turn(Some("off"));
    let refused = shell.run(&["cmd.exe", "/c", "exit", "3"]);
    assert_eq!(refused.status.code(), Some(126));
    turn(None);
    assert_eq!(code(&["cmd.exe", "/c", "exit", "3"]), Some(3));
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr18_a_program_of_windows_has_the_shells_terminal() {
    let shell = shell("windows-console");
    shell.has_a_user();
    let state = shell.state.to_str().unwrap();
    let mut window = terminal::Terminal::start(
        &shell.programs.join("dsl.exe"),
        &["--state", state, "shell"],
        (30, 100),
    );
    let soon = Duration::from_secs(60);
    window.type_in("cmd.exe /c exit 5; echo code-$?\r");
    window.until("code-5", soon);
    // What is typed reaches a program that reads its console. While it runs all of it does, so
    // the test waits for its end before it types for the shell.
    let greets = "Microsoft Windows";
    window.type_in("cmd.exe; echo code-$?\r");
    window.until(greets, soon);
    window.type_in("echo typed-%OS%\r");
    window.until("typed-Windows_NT", soon);
    window.type_in("exit 7\r");
    window.until("code-7", soon);
    // One stream is a pipe and the others are the terminal, which is as it was afterwards.
    window.type_in("cmd.exe /c 'echo to-the-pipe' | tr a-z A-Z; echo done-$((1+1))\r");
    window.until("TO-THE-PIPE", soon);
    window.until("done-2", soon);
    window.type_in("echo size-$(stty size | tr ' ' x)\r");
    window.until("size-30x100", soon);
    // Its size is the terminal's, from the start and when that changes.
    window.type_in("cmd.exe; echo code-$?\r");
    window.until(greets, soon);
    window.type_in("mode con\r");
    window.until(" 100", soon);
    window.resize(41, 117);
    window.type_in("mode con\r");
    window.until(" 117", soon);
    // Ctrl+C ends what runs in it, and neither the console's own shell nor the distribution's.
    window.type_in("ping.exe -t 127.0.0.1\r");
    window.until("TTL=", soon);
    window.type_in("\x03");
    window.until("Control-C", soon);
    window.type_in("exit 8\r");
    window.until("code-8", soon);
    window.type_in("exit 6\r");
    assert_eq!(window.end(), 6);
}
