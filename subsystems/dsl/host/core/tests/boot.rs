//! Starts a real distribution on DSL's kernel, through the service as a user's computer runs it.
//!
//! It needs what a runner builds, so it is ignored unless asked for:
//!
//! - `DSL_TEST_PROGRAMS`: a folder with `dsl`, `dsl-hostd`, `dsl-kernel`,
//!   `dsl-process`, `vmlinux` and `dsl-first-files.cpio`, and on Linux
//!   `dsx-process-guard` with the privileges an installation gives it, on Windows `dsl-wm` and
//!   `dsl-app-window`, and for the tests of windows `dsl-open` and the folder `x-server`;
//! - in that folder also `<id>.pieces`, the list of the distribution's pieces
//!   (`examples/pieces.rs`), for the test of one that comes in pieces;
//! - `DSL_TEST_IMAGE`: the image of the distribution as its publisher made it;
//! - `DSL_TEST_DISTRIBUTION`: its id, which may be of any distribution whose image that is: what differs
//!   between two releases is looked up in the one that runs;
//! - `DSL_TEST_STATE`: a folder for DSL's state, whose name must be short on Linux, where the
//!   name of a socket is at most 107 bytes. Without it, a folder of the build's.

use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use dsl_host_core::{layout, starting};

mod disks;
mod docker;
mod editors;
mod links;
mod name_times;
mod pieces;
mod shares;
mod stuck;
mod tarballs;
mod terminal;
mod two;
mod user_files;
#[cfg(any(windows, target_os = "linux"))]
mod windows;
#[cfg(windows)]
mod windows_programs;
mod zones;

/// What may run while no app window is open: systemd, the journal and D-Bus.
const ALWAYS: [&str; 3] = ["systemd", "systemd-journal", "dbus-daemon"];

fn given(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set")))
}

fn program(programs: &Path, name: &str) -> Command {
    Command::new(programs.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}

/// Runs the guest until `id` said all that runs in it, then ends the service's input, which is
/// the guest's power button. Gives what the guest said, once it powered off by itself.
fn run(programs: &Path, state: &Path, id: &str) -> Vec<String> {
    let mut service = program(programs, "dsl-hostd")
        .arg("--state")
        .arg(state)
        .arg("--report")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the service starts");
    let mut power_button = service.stdin.take();
    let mut said = Vec::new();
    let mut output = BufReader::new(service.stdout.take().unwrap());
    let mut line = Vec::new();
    while output.read_until(b'\n', &mut line).unwrap() != 0 {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        println!("{text}");
        if text.contains(&format!("dsl-init: {id} said all it runs")) {
            power_button = None;
        }
        said.push(text);
        line.clear();
    }
    let up = power_button.is_none();
    let status = service.wait().unwrap();
    assert!(up, "{id} did not come up");
    assert!(status.success(), "the kernel ended with {status}");
    said
}

/// The processes the guest said `id` runs: each one's number and name.
fn processes(said: &[String], id: &str) -> Vec<(u32, String)> {
    let start = format!("dsl-init: {id} runs ");
    said.iter()
        .filter_map(|line| line.split_once(&start))
        .map(|(_, process)| {
            let (number, name) = process.split_once(' ').unwrap();
            (number.parse().unwrap(), name.to_owned())
        })
        .collect()
}

/// A folder for DSL's state with the distribution installed in it.
fn installed(programs: &Path, name: &str, id: &str) -> PathBuf {
    let image = given("DSL_TEST_IMAGE");
    let state = std::env::var_os("DSL_TEST_STATE")
        .map_or_else(|| env!("CARGO_TARGET_TMPDIR").into(), PathBuf::from)
        .join(name);
    let _ = std::fs::remove_dir_all(&state);
    let installed = program(programs, "dsl")
        .arg("--state")
        .arg(&state)
        .args(["install", "--image"])
        .arg(&image)
        .arg(id)
        .status()
        .unwrap();
    assert!(installed.success());
    state
}

/// Has the distribution see a folder of the host, before DSL runs or while it does.
fn share(programs: &Path, state: &Path, id: &str, folder: &Path) {
    let shared = program(programs, "dsl")
        .arg("--state")
        .arg(state)
        .args(["share", id])
        .arg(folder)
        .arg("on")
        .status()
        .unwrap();
    assert!(shared.success());
}

/// The devices in a distribution's `/dev` that lead to the host's programs, and why each is there.
/// Only root opens them ([`l_fr6_a_shell_opens_in_the_distribution_and_starts_dsl_when_it_does_not_run`]
/// looks). What the host tells the guest's first program goes over others, which must not be here:
/// who opened one of those would be taken for that program.
///
/// The distribution's own service says over the one there is which app a sound is of, and hears how loud
/// the user has it. It has no part in the sound itself. Where DSL shows apps in windows of Windows, the
/// distribution's compositor hands them over the other.
#[cfg(windows)]
const DEVICES_OF_THE_HOST: &[&str] = &["host-dsl-sound", "host-dsl-windows"];
#[cfg(not(windows))]
const DEVICES_OF_THE_HOST: &[&str] = &["host-dsl-sound"];

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr3_l_nfr1_a_distribution_comes_up_and_runs_only_what_an_app_needs() {
    let programs = given("DSL_TEST_PROGRAMS");
    let id = std::env::var("DSL_TEST_DISTRIBUTION").expect("DSL_TEST_DISTRIBUTION is not set");
    let state = installed(&programs, "boot", &id);
    // The distribution unmounts it as it powers off, as it does all of its file systems.
    let shared = state.join("shared-by-the-test");
    std::fs::create_dir(&shared).unwrap();
    share(&programs, &state, &id, &shared);

    // The first start makes the file system of the user's disk, and the second finds it.
    for start in ["first", "second"] {
        let said = run(&programs, &state, &id);
        assert!(
            said.iter()
                .any(|line| line.contains(&format!("dsl-init: {id} powered off"))),
            "the {start} start did not power off by its systemd"
        );
        let failed: Vec<_> = said.iter().filter(|line| line.contains("FAILED")).collect();
        assert!(failed.is_empty(), "units failed: {failed:#?}");
        assert!(
            !said.iter().any(|line| line.contains("finalrd.service")),
            "finalrd ran, whose files nothing in a container uses"
        );
        let running = processes(&said, &id);
        assert_eq!(
            running.first(),
            Some(&(1, "systemd".to_owned())),
            "systemd is not the first process: {running:?}"
        );
        let more: Vec<_> = running
            .iter()
            .filter(|(_, name)| !ALWAYS.contains(&name.as_str()))
            .collect();
        assert!(more.is_empty(), "running with no app open: {more:?}");
    }
    std::fs::remove_dir_all(&state).unwrap();
}

/// Whose shell does what only an administrator may, by the words of `dsl shell`.
const AS_ROOT: [&str; 4] = ["-u", "root", "--cd", "~"];

/// The ordinary user that [`Shell::has_a_user`] sets up.
const USER: &str = "ana";

/// `dsl shell` with the state of a test, which leaves DSL running for the next one.
struct Shell {
    programs: PathBuf,
    state: PathBuf,
    id: String,
    asks: stuck::Asks,
}

impl Shell {
    /// Gives the distribution an ordinary user who may use `sudo`, as the first shell in a terminal does,
    /// and makes them its default user. What a user meets is tested as that user: root may do more. Until
    /// then the default user is root.
    fn has_a_user(&self) {
        self.script_as_root(&format!(
            "set -e\n\
             useradd --create-home --shell /bin/bash --groups adm,sudo {USER}\n\
             echo '{USER} ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/{USER}\n\
             chmod 440 /etc/sudoers.d/{USER}"
        ));
        self.is_default(USER);
        assert_eq!(self.must(&["id", "-un"]).trim(), USER);
    }

    /// In the default user's home, wherever the test runs.
    fn run(&self, command: &[&str]) -> Output {
        self.run_as(None, &["--cd", "~"], command)
    }

    /// `dsl shell <words> -- <command>`, from the folder `from` of the host's.
    fn run_as(&self, from: Option<&Path>, words: &[&str], command: &[&str]) -> Output {
        let mut dsl = program(&self.programs, "dsl");
        if let Some(from) = from {
            dsl.current_dir(from);
        }
        let running = dsl
            .arg("--state")
            .arg(&self.state)
            .arg("shell")
            .args(words)
            .arg("--")
            .args(command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let done = self.output(&format!("{command:?}"), running);
        Self::show(&format!("{command:?}"), &done);
        done
    }

    fn show(command: &str, done: &Output) {
        println!(
            "{command}: {}\n{}{}",
            done.status,
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr)
        );
    }

    /// Has `command`, a shell of the distribution, run `script`. It comes over the shell's input:
    /// what is after `dsl shell --` is read by the user's shell first, which puts its own values in
    /// place of each `$` in it. On Windows nobody quotes that against it.
    fn feed(&self, command: &[&str], script: &str) -> Output {
        self.feed_as(&["--cd", "~"], command, script)
    }

    fn feed_as(&self, words: &[&str], command: &[&str], script: &str) -> Output {
        let mut dsl = program(&self.programs, "dsl")
            .arg("--state")
            .arg(&self.state)
            .arg("shell")
            .args(words)
            .arg("--")
            .args(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The shell has read all of it before it runs any, and its programs read none of it.
        let input = format!("{{\n{script}\n}} < /dev/null\n");
        dsl.stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let done = self.output(script, dsl);
        Self::show(script, &done);
        done
    }

    /// Has a shell of the distribution run `script`, which must succeed.
    fn script(&self, script: &str) {
        self.script_done(self.feed(&["sh"], script));
    }

    fn script_as_root(&self, script: &str) {
        self.script_done(self.feed_as(&AS_ROOT, &["sh"], script));
    }

    fn script_done(&self, done: Output) {
        if !done.status.success() {
            self.look_around();
            panic!("the script ended with {}", done.status);
        }
    }

    /// Runs a command that must succeed. When it does not, everything that may say why is shown:
    /// the package tools' own logs, the units that failed, the journal and the kernel's log.
    fn must(&self, command: &[&str]) -> String {
        self.must_as(&["--cd", "~"], command)
    }

    fn must_as_root(&self, command: &[&str]) -> String {
        self.must_as(&AS_ROOT, command)
    }

    fn must_as(&self, words: &[&str], command: &[&str]) -> String {
        let done = self.run_as(None, words, command);
        if !done.status.success() {
            self.look_around();
            panic!("{command:?} ended with {}", done.status);
        }
        String::from_utf8_lossy(&done.stdout).into_owned()
    }

    /// Has the kernel's log say which program ended by a fault, and where.
    fn say_faults(&self) {
        self.must_as_root(&["sysctl", "--write", "kernel.print-fatal-signals=1"]);
    }

    /// Makes `user` the default user, so that a shell in a terminal opens without asking for one.
    fn is_default(&self, user: &str) {
        let chosen = program(&self.programs, "dsl")
            .arg("--state")
            .arg(&self.state)
            .args(["set-default-user", &self.id, user])
            .status()
            .unwrap();
        assert!(chosen.success());
    }

    fn look_around(&self) {
        for look in [
            "tail -n 100 /var/log/apt/term.log /var/log/dpkg.log",
            "dpkg --audit",
            "systemctl --failed --no-pager; systemctl list-jobs --no-pager",
            "journalctl --boot --no-pager --lines 300",
            "dmesg | tail -n 100",
            "date; df -h; cat /proc/meminfo; ps -ef",
        ] {
            self.run_as(None, &AS_ROOT, &["sh", "-c", look]);
        }
    }

    /// Has the distribution see the folder `name` that this makes in the test's state, and gives
    /// it with where the distribution has it.
    fn share(&self, name: &str) -> (PathBuf, String) {
        let folder = self.state.join(name);
        std::fs::create_dir(&folder).unwrap();
        share(&self.programs, &self.state, &self.id, &folder);
        let mounts = self.must(&["findmnt", "--noheadings", "--output=TARGET", "--list"]);
        let end = format!("/{name}");
        let place = mounts.lines().map(str::trim).find(|it| it.ends_with(&end));
        (folder, place.expect("it is not mounted").to_owned())
    }

    /// Fetches the lists of packages, all of them.
    fn update(&self) {
        let text = self.must_as_root(&["apt-get", "-o", "Acquire::Retries=0", "update"]);
        // It ends with 0 even when it reached nothing.
        if !text.contains("Get:") || text.contains("Err:") {
            self.look_around();
            panic!("apt-get update did not get every list: {text}");
        }
    }

    /// Returns once a `sleep` of the distribution's sleeps in the guest's kernel.
    fn wait_for_sleep(&self) {
        let end = Instant::now() + Duration::from_secs(60);
        while !self
            .run(&["ps", "-C", "sleep", "-o", "stat="])
            .stdout
            .starts_with(b"S")
        {
            assert!(Instant::now() < end, "sleep does not sleep");
        }
    }
}

impl Shell {
    /// Shuts the distribution down, which ends DSL. The next command starts both.
    fn power_off(&self) {
        self.asks.close();
        // The distribution's default user may be one who is not allowed to.
        self.run_as(None, &AS_ROOT, &["systemctl", "poweroff"]);
        if let Ok(Some(service)) = starting::Service::connect(&self.state) {
            let _ = service.watch(|_| false);
        }
    }

    /// What DSL said since it started. It begins anew with the next start.
    fn log(&self) -> String {
        let log = std::fs::read(layout::log(&self.state)).unwrap_or_default();
        String::from_utf8_lossy(&log).into_owned()
    }

    /// Returns once `unit` is in the state `state`, which it reaches by itself.
    fn wait_for_unit(&self, unit: &str, state: &str) {
        self.script(&format!(
            "timeout 60 sh -c 'until [ \"$(systemctl is-active {unit})\" = {state} ]; do sleep 0.1; done'"
        ));
    }

    /// The states of `units`, in their order.
    fn states(&self, units: &[&str]) -> Vec<String> {
        // It ends with an error when one of them does not run.
        let done = self.run(&[&["systemctl", "is-active"], units].concat());
        let said = String::from_utf8_lossy(&done.stdout);
        said.lines().map(str::to_owned).collect()
    }
}

impl Drop for Shell {
    /// Shuts the distribution down, and says what DSL said meanwhile.
    fn drop(&mut self) {
        if std::thread::panicking() {
            // Another distribution may run as well, and what DSL said until here is what matters.
            let before = std::fs::read(layout::log_before(&self.state)).unwrap_or_default();
            println!(
                "== dsl.log of the start before\n{}",
                String::from_utf8_lossy(&before)
            );
            println!("== dsl.log as the test failed\n{}", self.log());
            let mut dsl = program(&self.programs, "dsl");
            let _ = dsl
                .arg("--state")
                .arg(&self.state)
                .args(["stop", "--all"])
                .status();
            println!("== {}", starting::last_end(&self.state));
            return;
        }
        self.power_off();
        println!("== dsl.log\n{}", self.log());
        println!("== {}", starting::last_end(&self.state));
    }
}

fn shell(name: &str) -> Shell {
    let programs = given("DSL_TEST_PROGRAMS");
    let id = std::env::var("DSL_TEST_DISTRIBUTION").expect("DSL_TEST_DISTRIBUTION is not set");
    let state = installed(&programs, name, &id);
    Shell {
        programs,
        state,
        id,
        asks: stuck::Asks::default(),
    }
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr6_a_shell_opens_in_the_distribution_and_starts_dsl_when_it_does_not_run() {
    let shell = shell("shell");
    let said = |done: &Output| String::from_utf8_lossy(&done.stdout).trim().to_owned();

    // DSL does not run yet.
    let uname = shell.run(&["uname", "-r"]);
    assert_eq!(uname.status.code(), Some(0));
    assert!(said(&uname).starts_with(|c: char| c.is_ascii_digit()));
    shell.say_faults();
    let seven = shell.run(&["sh", "-c", "exit 7"]);
    assert_eq!(seven.status.code(), Some(7));
    assert_eq!(shell.run(&["false"]).status.code(), Some(1));
    // The two outputs stay apart, and the shell is root's until there is a default user.
    let who = || shell.run(&["sh", "-c", "id -un; pwd; cat /proc/1/comm; echo wrong >&2"]);
    assert_eq!(said(&who()), "root\n/root\nsystemd");
    shell.has_a_user();
    let both = who();
    assert_eq!(said(&both), format!("{USER}\n/home/{USER}\nsystemd"));
    assert_eq!(String::from_utf8_lossy(&both.stderr).trim(), "wrong");

    // Each of these was the last shell as it ended, with no window open. So is the next one, which
    // leaves the inodes of all it looked at (the contents of files are the host's). They stay for a
    // command that may follow. None does, and within a minute they are gone, although a shell is
    // open by then and nobody tells the kernel anything.
    let held = "held() { set -- $(cat /proc/sys/fs/inode-nr); echo $1; }; ";
    let last = "set -- $(held); find /usr > /dev/null; echo $1 $(held)";
    // By their input: on Windows the distribution's shell would read `$(...)` in a command first.
    let left = shell.feed(&["sh"], &format!("{held}{last}"));
    let left: Vec<u64> = said(&left)
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    let [before, after] = left[..] else {
        panic!("{left:?}");
    };
    assert!(after > before, "{left:?}");
    let half = (before + after) / 2;
    let gone = format!(
        "{held}waited=0; until [ $(held) -le {half} ]; do \
         waited=$((waited + 1)); [ $waited -le 60 ] || exit 1; sleep 1; done"
    );
    shell.script(&gone);

    let devices = shell.must(&["sh", "-c", "stat --format='%n %a %U' /dev/host-dsl*"]);
    let expected: Vec<String> = DEVICES_OF_THE_HOST
        .iter()
        .map(|name| format!("/dev/{name} 600 root"))
        .collect();
    assert_eq!(devices.lines().collect::<Vec<_>>(), expected);
    // The kernel hears from root alone which apps the user sees.
    let ear = shell.must(&["stat", "--format=%a %U", "/dev/dsx-state"]);
    assert_eq!(ear.trim(), "600 root");
    let says = "echo away 1 > /dev/dsx-state && echo shown 1 > /dev/dsx-state";
    shell.must_as_root(&["sh", "-c", says]);

    // The user unmounts a folder of the host as any other file system. What was written in another
    // one right before the distribution powers off is the host's.
    let (_, unmounted) = shell.share("test-unmounted");
    shell.must_as_root(&["umount", &unmounted]);
    let (kept, place) = shell.share("test-kept");

    // What it is given on its input comes out as it was, to the last byte.
    let bytes: Vec<u8> = (0..300_000u32).map(|n| (n * 7 % 251) as u8).collect();
    let mut cat = program(&shell.programs, "dsl")
        .arg("--state")
        .arg(&shell.state)
        .args(["shell", "--", "cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = cat.stdin.take().unwrap();
    let given = bytes.clone();
    let writing = std::thread::spawn(move || std::io::Write::write_all(&mut input, &given));
    let cat = cat.wait_with_output().unwrap();
    writing.join().unwrap().unwrap();
    assert!(cat.stdout == bytes, "{} bytes came back", cat.stdout.len());
    assert_eq!(cat.status.code(), Some(0));

    // A `dsl shell` that is killed ends its command, also one that reads nothing while more input
    // waits than anything on the way holds. (`tail` leaves once the process it is told of has.)
    let mut stuck = program(&shell.programs, "dsl")
        .arg("--state")
        .arg(&shell.state)
        .args(["shell", "--", "sh", "-c", "echo $$; exec sleep 1000"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut number = String::new();
    let mut output = std::io::BufReader::new(stuck.stdout.take().unwrap());
    std::io::BufRead::read_line(&mut output, &mut number).unwrap();
    let mut input = stuck.stdin.take().unwrap();
    let writing =
        std::thread::spawn(move || std::io::Write::write_all(&mut input, &vec![b'a'; 4 << 20]));
    // It waits: what is written has nowhere to go.
    shell.must(&["sleep", "1"]);
    assert!(!writing.is_finished());
    stuck.kill().unwrap();
    stuck.wait().unwrap();
    assert!(writing.join().unwrap().is_err());
    let gone = format!("--pid={}", number.trim());
    shell.must(&["timeout", "30", "tail", "-f", &gone, "/dev/null"]);

    let soon = Duration::from_secs(60);
    let state = shell.state.to_str().unwrap();
    let mut window = terminal::Terminal::start(
        &shell
            .programs
            .join(format!("dsl{}", std::env::consts::EXE_SUFFIX)),
        &["--state", state, "shell"],
        (30, 100),
    );
    window.type_in("echo size-$(stty size | tr ' ' x)\r");
    window.until("size-30x100", soon);
    // Before each prompt the shell reads its terminal's size and sets it again (`set_winsize` of GNU
    // Readline). A size that comes between the two is lost, in any terminal, and is never told again.
    window.until("$", soon);
    window.resize(41, 117);
    // The size reaches the shell on its own way, so it is asked for until it is there.
    window
        .type_in("until [ \"$(stty size)\" = '41 117' ]; do sleep 0.1; done; echo now-$((40+1))\r");
    window.until("now-41", soon);
    // The program says that it runs, so it has the terminal, before a signal is sent to it: first
    // from another shell, then by Ctrl+C.
    let sleeps = "sh -c 'echo runs-$((1+1)); exec sleep 1000'\r";
    window.type_in(sleeps);
    window.until("runs-2", soon);
    shell.wait_for_sleep();
    let killed = shell.run(&["pkill", "-INT", "-x", "sleep"]);
    assert_eq!(killed.status.code(), Some(0));
    window.type_in("echo killed-$?\r");
    window.until("killed-130", soon);
    window.type_in(sleeps);
    window.until("runs-2", soon);
    shell.wait_for_sleep();
    window.type_in("\x03");
    window.type_in("echo code-$?\r");
    window.until("code-130", soon);
    window.type_in("exit 3\r");
    assert_eq!(window.end(), 3);

    let write = r#"
import mmap, sys
with open(sys.argv[1] + "/mapped", "wb+") as file:
    file.truncate(8192)
    pages = mmap.mmap(file.fileno(), 8192)
    pages[:] = b"m" * 8192
    with open(sys.argv[1] + "/written", "wb") as other:
        other.write(b"w" * 5000)
"#;
    shell.must(&["python3", "-c", write, &place]);
    let log = layout::log(&shell.state);
    drop(shell);
    let read = |name: &str| std::fs::read(kept.join(name)).unwrap();
    assert!(read("mapped") == [b'm'; 8192]);
    assert!(read("written") == [b'w'; 5000]);
    let log = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
    assert!(!log.contains("Failed unmounting"), "{log}");
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn x_fr7_l_fr6_a_distribution_reaches_the_network_and_its_names() {
    let shell = shell("net");
    shell.say_faults();
    // What there is, for a failure to be read from.
    for look in [
        "ls -l /etc/resolv.conf; cat /etc/resolv.conf",
        "cat /proc/net/dev /proc/net/route",
        "ip address; ip route",
        "systemctl --failed --no-pager",
    ] {
        shell.run(&["sh", "-c", look]);
    }
    let names = shell.must(&["getent", "ahosts", "archive.ubuntu.com"]);
    assert!(names.contains("STREAM"), "{names}");
    name_times::the_guest_waits_no_longer_for_names_than_the_host(&shell);

    // A server's certificate holds between two dates, so the distribution's clock is the host's.
    let host = || {
        let now = std::time::SystemTime::now();
        now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
    };
    let before = host();
    let clock: u64 = shell.must(&["date", "+%s"]).trim().parse().unwrap();
    assert!((before..=host()).contains(&clock), "{before} and {clock}");
    let page = shell.must(&[
        "curl",
        "--fail",
        "--silent",
        "--show-error",
        "--verbose",
        "https://cloud-images.ubuntu.com/releases/noble/release/SHA256SUMS",
    ]);
    assert!(page.contains("ubuntu-24.04-server-cloudimg"), "{page}");

    shell.update();
}

/// What a user develops in the distribution opens at `localhost` in the host's browser, also a server
/// that listens there alone, as those of developers' tools do. The servers are a service of the
/// distribution's systemd, which says it started once they listen.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn x_fr7_a_server_in_a_distribution_is_reached_at_the_hosts_localhost() {
    use std::io::Read;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
    const LIMIT: Duration = Duration::from_secs(60);

    // A program of the host has a port that the distribution's server wants too.
    let taken = SocketAddr::from((Ipv4Addr::LOCALHOST, 3005));
    let host = TcpListener::bind(taken).unwrap();
    // And one that only the host has a server at.
    let hosts = [
        SocketAddr::from((Ipv4Addr::LOCALHOST, 3006)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, 3006)),
    ]
    .map(|at| TcpListener::bind(at).unwrap());

    let shell = shell("localhost");
    shell.say_faults();
    // Those at localhost alone have the same ports the second time, as when a developer starts a
    // server again at once.
    for (every, killed) in [(3010, false), (3020, true)] {
        let server = format!(
            "import os, socket, threading; \
             new = socket.create_server; six = socket.AF_INET6; \
             places = [new(('0.0.0.0', {every})), new(('::', {}), family=six), \
             new(('::', {}), family=six, dualstack_ipv6=True), \
             new(('127.0.0.1', 3003)), new(('::1', 3004), family=six), new(('127.0.0.1', 3005))]; \
             os.fork() and os._exit(0); \
             [threading.Thread(target=lambda place=place: \
             [place.accept()[0].sendall(b'inside') for _ in iter(int, 1)]).start() \
             for place in places]",
            every + 1,
            every + 2
        );
        shell.must(&[
            "systemd-run",
            "--unit=dsl-test-server",
            "--service-type=forking",
            "python3",
            "-c",
            &server,
        ]);
        let places = [
            SocketAddr::from((Ipv4Addr::LOCALHOST, every)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, every + 1)),
            SocketAddr::from((Ipv4Addr::LOCALHOST, every + 2)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, every + 2)),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 3003)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, 3004)),
        ];
        // The distribution's own list has each server once, where it listens.
        let listens = shell.must(&["ss", "--no-header", "--listening", "--tcp", "--numeric"]);
        let mut listens: Vec<&str> = (listens.lines())
            .filter_map(|line| line.split_whitespace().nth(3))
            .filter(|at| {
                let port = at.rsplit_once(':').and_then(|(_, port)| port.parse().ok());
                port.is_some_and(|port: u16| (3000..3030).contains(&port))
            })
            .collect();
        listens.sort_unstable();
        let mut expected = [
            format!("0.0.0.0:{every}"),
            format!("[::]:{}", every + 1),
            format!("*:{}", every + 2),
            "127.0.0.1:3003".into(),
            "[::1]:3004".into(),
            "127.0.0.1:3005".into(),
        ];
        expected.sort_unstable();
        assert_eq!(listens, expected);
        for at in places {
            let mut reached = TcpStream::connect_timeout(&at, LIMIT)
                .unwrap_or_else(|why| panic!("the server at {at} was not reached: {why}"));
            reached.set_read_timeout(Some(LIMIT)).unwrap();
            let mut said = String::new();
            reached.read_to_string(&mut said).unwrap();
            assert_eq!(said, "inside", "what {at} said");
        }
        // The port the host's program has is still that program's on the host, and the server's
        // in the distribution.
        let asks = "import socket; print(socket.create_connection(('127.0.0.1', 3005)).recv(9))";
        assert_eq!(shell.must(&["python3", "-c", asks]).trim(), "b'inside'");
        let reached = TcpStream::connect_timeout(&taken, LIMIT).unwrap();
        let (_, whose) = host.accept().unwrap();
        assert_eq!(whose, reached.local_addr().unwrap());

        // The other way is shut: no program of the distribution reaches the host's servers.
        for hosts in &hosts {
            let at = hosts.local_addr().unwrap();
            let asks = format!(
                "import socket; s = socket.socket(socket.{}); s.settimeout(5); \
                 print(s.connect_ex(('{}', {})) != 0)",
                if at.is_ipv4() { "AF_INET" } else { "AF_INET6" },
                at.ip(),
                at.port()
            );
            assert_eq!(shell.must(&["python3", "-c", &asks]).trim(), "True", "{at}");
            hosts.set_nonblocking(true).unwrap();
            let nobody = hosts.accept().map(|_| ()).unwrap_err();
            assert_eq!(nobody.kind(), std::io::ErrorKind::WouldBlock, "{at}");
        }

        if killed {
            // It has no time to close anything itself.
            let kill = [
                "systemctl",
                "kill",
                "--signal=KILL",
                "dsl-test-server.service",
            ];
            shell.must(&kill);
        }
        // This returns once no process of it is left.
        shell.must(&["systemctl", "stop", "dsl-test-server.service"]);
        for at in places {
            let reached = TcpStream::connect_timeout(&at, LIMIT);
            assert!(reached.is_err(), "{at} is still there after the server");
        }
    }
    datagrams_at_localhost(&shell);
}

/// A server for datagrams answers a program at the host's `localhost`, both as one that serves many
/// and as one that is for that program from then on, and a program at the distribution's own. It
/// reaches no other program of the host.
fn datagrams_at_localhost(shell: &Shell) {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
    const LIMIT: Duration = Duration::from_secs(60);

    let kinds: [(IpAddr, &str, &str, u16); 2] = [
        (Ipv4Addr::LOCALHOST.into(), "AF_INET", "0.0.0.0", 3030),
        (Ipv6Addr::LOCALHOST.into(), "AF_INET6", "::", 3031),
    ];
    for (localhost, family, every, port) in kinds {
        // One that the distribution's server never heard from.
        let silent = UdpSocket::bind((localhost, 0)).unwrap();
        let other = silent.local_addr().unwrap().port();
        let server = format!(
            "import os, socket\n\
             server = socket.socket(socket.{family}, socket.SOCK_DGRAM)\n\
             server.bind(('{every}', {port}))\n\
             os.fork() and os._exit(0)\n\
             for turn in range(2):\n\
             \x20   said, who = server.recvfrom(100)\n\
             \x20   try: server.sendto(b'reached', ('{localhost}', {other}))\n\
             \x20   except OSError: pass\n\
             \x20   server.sendto(b'many ' + said, who)\n\
             said, who = server.recvfrom(100)\n\
             server.connect(who)\n\
             server.send(b'one ' + said)\n"
        );
        shell.must(&[
            "systemd-run",
            &format!("--unit=dsl-test-datagrams-{port}"),
            "--service-type=forking",
            "python3",
            "-c",
            &server,
        ]);
        let program = UdpSocket::bind((localhost, 0)).unwrap();
        program.connect((localhost, port)).unwrap();
        program.set_read_timeout(Some(LIMIT)).unwrap();
        let asks = |wanted: &str| {
            program.send(b"asked").unwrap();
            let mut said = [0; 100];
            let length = (program.recv(&mut said))
                .unwrap_or_else(|why| panic!("{localhost}:{port} did not answer: {why}"));
            assert_eq!(String::from_utf8_lossy(&said[..length]), wanted);
        };
        asks("many asked");
        let inside = format!(
            "import socket\n\
             program = socket.socket(socket.{family}, socket.SOCK_DGRAM)\n\
             program.settimeout(60)\n\
             program.sendto(b'inside', ('{localhost}', {port}))\n\
             print(program.recv(100).decode())\n"
        );
        let said = shell.must(&["python3", "-c", &inside]);
        assert_eq!(said.trim(), "many inside");
        asks("one asked");
        silent.set_nonblocking(true).unwrap();
        let nobody = silent.recv(&mut [0; 100]).unwrap_err();
        assert_eq!(nobody.kind(), std::io::ErrorKind::WouldBlock);
    }
}

/// What `dsl settings --json --watch` says, which is what the settings app shows.
struct Watch {
    program: std::process::Child,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Watch {
    fn new(shell: &Shell) -> Watch {
        let mut program = program(&shell.programs, "dsl")
            .arg("--state")
            .arg(&shell.state)
            .args(["settings", "--json", "--watch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(program.stdout.take().unwrap()).lines();
        Watch { program, lines }
    }

    /// Returns once the one distribution's `port` is as `is` asks. It gets `null` for a port that
    /// is not listed.
    fn until(&mut self, port: u16, what: &str, is: impl Fn(&serde_json::Value) -> bool) {
        for line in self.lines.by_ref() {
            let said: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
            let ports = said["instances"][0]["ports"].as_array().unwrap();
            let row = ports.iter().find(|row| row["port"] == port);
            println!("port {port}: {row:?}");
            if is(row.unwrap_or(&serde_json::Value::Null)) {
                return;
            }
        }
        panic!("the settings ended before port {port} was {what}");
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // It ends with its input.
        drop(self.program.stdin.take());
        let _ = self.program.wait();
    }
}

/// The ports of a distribution as the settings app has them: listed while a server runs, turned
/// off and on, and given another number, which it keeps when the distribution was off.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr20_a_distributions_port_is_listed_turned_off_and_moved() {
    use std::io::Read;
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    const LIMIT: Duration = Duration::from_secs(60);
    const PORT: u16 = 3040;
    const MOVED: u16 = 3041;

    let shell = shell("ports");
    let dsl = |words: &[&str]| {
        let done = program(&shell.programs, "dsl")
            .arg("--state")
            .arg(&shell.state)
            .args(words)
            .status()
            .unwrap();
        assert!(done.success(), "{words:?} ended with {done}");
    };
    let turn = |how: &[&str]| dsl(&[&["port", &shell.id, &PORT.to_string()], how].concat());
    let serve = || {
        let server = format!(
            "import os, socket; place = socket.create_server(('127.0.0.1', {PORT})); \
             os.fork() and os._exit(0); \
             [place.accept()[0].sendall(b'inside') for _ in iter(int, 1)]"
        );
        shell.must(&[
            "systemd-run",
            "--unit=dsl-test-server",
            "--service-type=forking",
            "python3",
            "-c",
            &server,
        ]);
    };
    let answers = |port: u16| {
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let Ok(mut reached) = TcpStream::connect_timeout(&at, LIMIT) else {
            return false;
        };
        reached.set_read_timeout(Some(LIMIT)).unwrap();
        let mut said = String::new();
        reached.read_to_string(&mut said).is_ok() && said == "inside"
    };
    // The command ends when the service has the choice, and the kernel's process hears of it after
    // that, which nothing tells the host's programs.
    let becomes = |port: u16, open: bool| {
        let end = Instant::now() + LIMIT;
        while answers(port) != open {
            assert!(Instant::now() < end, "{port} did not become open={open}");
        }
    };

    shell.say_faults();
    let mut watch = Watch::new(&shell);
    watch.until(PORT, "absent", |row| row.is_null());
    serve();
    watch.until(PORT, "listed", |row| {
        row["listening"] == true && row["open"] == true && row["host_port"] == PORT
    });
    becomes(PORT, true);

    turn(&["off"]);
    watch.until(PORT, "off", |row| row["open"] == false);
    becomes(PORT, false);
    turn(&["on"]);
    watch.until(PORT, "on", |row| row["open"] == true);
    becomes(PORT, true);

    let moved = |row: &serde_json::Value| row["open"] == true && row["host_port"] == MOVED;
    turn(&["on", &MOVED.to_string()]);
    watch.until(PORT, "moved", moved);
    becomes(MOVED, true);
    becomes(PORT, false);

    drop(watch);
    dsl(&["stop"]);
    assert!(!answers(MOVED), "a distribution that is off has a server");
    // The shell starts DSL again.
    serve();
    let mut watch = Watch::new(&shell);
    watch.until(PORT, "moved again", |row| {
        moved(row) && row["listening"] == true
    });
    becomes(MOVED, true);
    assert!(!answers(PORT), "the port has its first number too");
}

/// As a user installs a program: `at` has a service, whose files its maintainer script gives to
/// another user before it has systemd start it, and `hello` is a program alone, installed from a
/// shell that a user types in.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr3_l_fr6_apt_installs_packages_and_their_programs_and_services_run() {
    let shell = shell("apt");
    shell.has_a_user();
    shell.say_faults();
    shell.update();
    shell.must(&["sudo", "apt-get", "install", "--yes", "at"]);
    let about = shell.must(&["dpkg-query", "--status", "at"]);
    assert!(about.contains("Status: install ok installed"), "{about}");
    // What the maintainer script did.
    let owner = shell.must_as_root(&["stat", "--format=%U", "/var/spool/cron/atjobs"]);
    assert_eq!(owner.trim(), "daemon");
    shell.must(&["systemctl", "status", "--no-pager", "atd.service"]);
    // The program runs, and so does its service: it is told of the job, and does it at once.
    let job = "mkfifo /tmp/done && echo 'echo did-it > /tmp/done' | at now";
    shell.must(&["sh", "-c", job]);
    let did = shell.must(&["timeout", "60", "cat", "/tmp/done"]);
    assert_eq!(did.trim(), "did-it");
    an_app_opens_at_once(&shell);

    let state = shell.state.to_str().unwrap();
    let mut window = terminal::Terminal::start(
        &shell
            .programs
            .join(format!("dsl{}", std::env::consts::EXE_SUFFIX)),
        &["--state", state, "shell"],
        (30, 100),
    );
    window.type_in("sudo apt install hello; echo installed-$?; hello\r");
    window.until("installed-0", Duration::from_secs(180));
    window.until("Hello, world!", Duration::from_secs(60));
    window.type_in("exit\r");
    assert_eq!(window.end(), 0);

    // The user installed it, so it runs again after the distribution was off.
    shell.power_off();
    shell.wait_for_unit("atd.service", "active");

    // It goes away as it came, and no package is left half done.
    shell.must(&["sudo", "apt-get", "purge", "--yes", "at", "hello"]);
    assert_eq!(shell.must(&["dpkg", "--audit"]), "");
}

/// An app that was asked for is said to be open once it runs. systemd gives up on a service that does not
/// say so after a minute and a half, so what takes near that was not told.
fn is_at_once(took: Duration) {
    assert!(took < Duration::from_secs(30), "it took {took:.1?}");
}

/// An app of the start menu's opens, and whoever opened it hears so while it runs. It is no one's of
/// systemd's to talk to.
fn an_app_opens_at_once(shell: &Shell) {
    use dsl_host_core::integration::opener::{open, Asked};
    shell.script_as_root(
        r#"
set -e
mkdir -p /usr/local/bin /usr/local/share/applications
cat > /usr/local/bin/stays <<'END'
#!/bin/sh
env > /tmp/stays.new
mv /tmp/stays.new /tmp/stays
exec sleep 600
END
chmod +x /usr/local/bin/stays
cat > /usr/local/share/applications/stays.desktop <<'END'
[Desktop Entry]
Type=Application
Name=Stays
Exec=/usr/local/bin/stays
END
"#,
    );
    let asked = Asked {
        state: Some(shell.state.clone()),
        programs: Some(shell.programs.clone()),
        distribution: shell.id.clone(),
        app: "stays.desktop".to_owned(),
        ..Asked::default()
    };
    let begin = Instant::now();
    let opened = open(&asked);
    let took = begin.elapsed();
    println!("== an app opened in {took:.1?}: {opened:?}");
    if opened.is_err() {
        shell.look_around();
    }
    opened.unwrap();
    is_at_once(took);
    shell.script(
        r#"
set -e
timeout 60 sh -c 'until [ -e /tmp/stays ]; do sleep 0.1; done'
pgrep -u "$(id -u)" -f 'sleep 600'
! grep NOTIFY_SOCKET /tmp/stays
pkill -f 'sleep 600'
"#,
    );
}

/// What systemd makes of an `/etc/rc.local`.
const RC_LOCAL: &str = "/run/systemd/generator/multi-user.target.wants/rc-local.service";

/// Checks that the devices are whose the distribution's own files say, and that systemd's program for it
/// is in the state `state`.
fn devices_are_theirs(shell: &Shell, state: &str) {
    let ask = "stat --format='%n %a %U %G' /dev/net/tun /dev/fuse /dev/loop-control";
    let said = shell.must(&["sh", "-c", ask]);
    let theirs = [
        "/dev/net/tun 666 root root",
        "/dev/fuse 666 root root",
        "/dev/loop-control 660 root disk",
    ];
    assert_eq!(said.lines().collect::<Vec<_>>(), theirs);
    let unit = "systemd-tmpfiles-setup-dev.service";
    assert_eq!(shell.states(&[unit]), [state]);
}

/// Checks what a start leaves out or does later, and writes files for which the next one does not.
fn leaves_out_what_changes_nothing(shell: &Shell) {
    devices_are_theirs(shell, "inactive");
    // What the guest's first program did itself, or had nothing to do for.
    let units = [
        "systemd-remount-fs.service",
        "systemd-journal-flush.service",
    ];
    assert_eq!(shell.states(&units), ["inactive"; 2]);
    let mounted = [
        "dev-mqueue.mount",
        "sys-kernel-tracing.mount",
        "sys-kernel-config.mount",
        "sys-fs-fuse-connections.mount",
        "proc-sys-fs-binfmt_misc.mount",
    ];
    assert_eq!(shell.states(&mounted), ["active"; 5]);
    shell.must(&["sh", "-c", "ls /proc/sys/fs/binfmt_misc/python3*"]);
    shell.wait_for_unit("systemd-user-sessions.service", "active");
    shell.must(&["test", "!", "-e", "/run/nologin"]);
    // The record of the start is there soon after, on a systemd that writes one.
    let record = "systemd-update-utmp.service";
    if shell.run(&["systemctl", "cat", record]).status.success() {
        shell.wait_for_unit(record, "active");
        assert!(shell.must(&["who", "-b"]).contains("system boot"));
        assert!(shell.must(&["last", "reboot"]).starts_with("reboot"));
    }
    shell.script(&format!(
        "test ! -e {RC_LOCAL}\n\
         printf '#!/bin/sh\\n' > /etc/rc.local\n\
         chmod +x /etc/rc.local\n\
         systemctl daemon-reload\n\
         test -L {RC_LOCAL}\n\
         echo 'c /dev/mine 0600 root root - 10:200' > /etc/tmpfiles.d/mine.conf\n\
         echo ':DSLTest:E::dsltest::/bin/cat:' > /etc/binfmt.d/mine.conf\n\
         echo 'none /srv tmpfs size=1M 0 0' > /etc/fstab\n\
         mkdir -p /etc/systemd/journald.conf.d\n\
         printf '[Journal]\\nStorage=persistent\\n' > /etc/systemd/journald.conf.d/mine.conf"
    ));
}

/// Checks that the start after that had what those files ask for.
fn has_what_the_user_wrote(shell: &Shell) {
    shell.must(&["test", "-L", RC_LOCAL]);
    shell.must(&["test", "-c", "/dev/mine"]);
    // A line that asks for more than an owner and a mode has systemd's program run as on any computer.
    devices_are_theirs(shell, "active");
    shell.must(&["test", "-e", "/proc/sys/fs/binfmt_misc/DSLTest"]);
    let units = [
        "systemd-remount-fs.service",
        "systemd-journal-flush.service",
        "srv.mount",
    ];
    assert_eq!(shell.states(&units), ["active"; 3]);
    shell.script(
        "rm /etc/rc.local /etc/tmpfiles.d/mine.conf /etc/binfmt.d/mine.conf /etc/fstab \
         /etc/systemd/journald.conf.d/mine.conf",
    );
}

/// Of what a distribution could run, only what its user turned on starts with it, and nobody waits
/// for that.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr3_only_the_services_the_user_turned_on_start_and_nothing_waits_for_them() {
    // On in Ubuntu's image, and never touched here.
    const IMAGES: [&str; 5] = [
        "rsyslog.service",
        "unattended-upgrades.service",
        "finalrd.service",
        "man-db.timer",
        "multi-user.target",
    ];
    // On there too, and turned on here. Some would start with what an app needs, or as soon as a
    // program looks for them on D-Bus.
    const TURNED_ON: [&str; 5] = [
        "ssh.service",
        "cron.service",
        "systemd-resolved.service",
        "systemd-networkd.service",
        "udisks2.service",
    ];
    let shell = shell("services");
    // How long a shell takes that has to start the distribution first.
    let opens = || {
        let begin = Instant::now();
        shell.must(&["true"]);
        let took = begin.elapsed();
        shell.opens_beside();
        took
    };
    opens();
    // Nothing of what the image came with fails here.
    let state = shell.run(&["systemctl", "is-system-running", "--wait"]);
    let state = String::from_utf8_lossy(&state.stdout).into_owned();
    let failed = shell.must(&["systemctl", "--failed", "--no-legend", "--no-pager"]);
    assert_eq!(state.trim(), "running", "{failed}");
    assert_eq!(shell.states(&IMAGES), ["inactive"; 5]);
    assert_eq!(shell.states(&TURNED_ON), ["inactive"; 5]);
    // The image has them on, and they are off in DSL, which the distribution says too.
    for unit in TURNED_ON {
        let enabled = shell.run(&["systemctl", "is-enabled", unit]);
        let enabled = String::from_utf8_lossy(&enabled.stdout).into_owned();
        assert_eq!(enabled.trim(), "disabled", "{unit}");
    }
    // A program that looks for the keeper of disks does not start it, and the user can.
    let disks = "org.freedesktop.UDisks2";
    let look = ["busctl", "introspect", disks, "/org/freedesktop/UDisks2"];
    assert!(!shell.run(&look).status.success());
    assert_eq!(shell.states(&["udisks2.service"]), ["inactive"]);
    shell.must(&["systemctl", "start", "udisks2.service"]);
    shell.must(&look);
    // The timer of a job that waits for the host is the job's switch, and never ends itself.
    let next = ["show", "--value", "--property=NextElapseUSecRealtime"];
    let next = [&["systemctl"], &next[..], &["man-db.timer"]].concat();
    shell.must(&["systemctl", "start", "man-db.timer"]);
    let next = shell.must(&next);
    assert!(matches!(next.trim(), "" | "n/a" | "0"), "{next}");
    let is_enabled = ["systemctl", "is-enabled", "man-db.timer"];
    assert_eq!(shell.must(&is_enabled).trim(), "enabled");
    shell.must(&["systemctl", "disable", "--now", "man-db.timer"]);
    assert!(!shell.run(&is_enabled).status.success());
    shell.power_off();
    let without = opens();
    leaves_out_what_changes_nothing(&shell);

    let units = r#"
set -e
cd /etc/systemd/system
unit() { printf '%b' "$2" > "$1.service"; }
on='[Install]\nWantedBy=multi-user.target'
unit needed '[Service]\nExecStart=/bin/sleep infinity\n'
unit mine "[Unit]\nRequires=needed.service\nAfter=needed.service\n[Service]\nExecStart=/bin/sleep infinity\n$on\n"
unit fails "[Service]\nExecStart=/bin/false\n$on\n"
unit hangs "[Service]\nType=oneshot\nExecStart=/bin/sleep infinity\n$on\n"
# One that a computer would wait for before anything else.
unit early "[Unit]\nDefaultDependencies=no\nBefore=sysinit.target\n[Service]\nType=oneshot\nExecStart=/bin/sleep infinity\n[Install]\nWantedBy=sysinit.target\n"
# The runner may have a server of its own at the usual port, which is the host's here too.
echo 'Port 22022' > /etc/ssh/sshd_config.d/test.conf
# A card that never comes, for which netplan writes a file all the same.
echo '{network: {version: 2, renderer: networkd, ethernets: {dsltest0: {dhcp4: true, optional: true}}}}' > /etc/netplan/test.yaml
chmod 600 /etc/netplan/test.yaml
# It waits for a network that no card of the guest's brings.
unit online "[Unit]\nWants=network-online.target\nAfter=network-online.target\n[Service]\nExecStart=/bin/sleep infinity\n$on\n"
systemctl enable mine fails hangs early online cron ssh systemd-resolved systemd-networkd udisks2
"#;
    shell.script(units);
    shell.power_off();
    let with = opens();
    println!("a shell opened in {without:?} without services, and in {with:?} with them");
    shell.wait_for_unit("hangs.service", "activating");
    shell.wait_for_unit("early.service", "activating");
    shell.wait_for_unit("fails.service", "failed");
    has_what_the_user_wrote(&shell);
    // netplan did its work for the user's file, by its unit or, before 26.04, as systemd started.
    shell.must(&[
        "test",
        "-s",
        "/run/systemd/network/10-netplan-dsltest0.network",
    ]);
    let netplan = shell.states(&["netplan-configure.service"]);
    assert!(
        netplan != ["failed"] && netplan != ["activating"],
        "{netplan:?}"
    );
    let own = ["mine.service", "needed.service", "online.service"];
    for unit in own.into_iter().chain(TURNED_ON) {
        shell.wait_for_unit(unit, "active");
    }
    shell.must(&look);
    // Names are still found, now by the distribution's own resolver, which asks the host.
    shell.must(&["resolvectl", "query", "archive.ubuntu.com"]);
    shell.must(&["getent", "ahosts", "archive.ubuntu.com"]);
    // Two that will never be up did not keep the shell from opening, nor do they now.
    assert_eq!(
        shell.states(&["hangs.service", "early.service"]),
        ["activating"; 2]
    );
    assert_eq!(shell.states(&IMAGES), ["inactive"; 5]);
    // What the user turned off stays off.
    assert!(!shell.run(&is_enabled).status.success());

    let off = "systemctl disable mine hangs early online ssh systemd-resolved systemd-networkd \
               udisks2 && systemctl mask cron";
    shell.must(&["sh", "-c", off]);
    shell.power_off();
    opens();
    // One is still on, and by its end the others would have begun.
    shell.wait_for_unit("fails.service", "failed");
    let off = [
        "mine.service",
        "needed.service",
        "hangs.service",
        "early.service",
        "online.service",
        "ssh.socket",
    ];
    assert_eq!(shell.states(&off), ["inactive"; 6]);
    assert_eq!(shell.states(&TURNED_ON), ["inactive"; 5]);
    assert_eq!(shell.states(&IMAGES), ["inactive"; 5]);
}

/// Where the distribution has the host's folder `folder`, which `share` of the test made, while it
/// sees the drives: on Windows under `/mnt`, by the drive's letter. A runner of another host has
/// no drive that the folder is in, so it is where the folder is shared.
fn where_the_guest_has(folder: &Path, shared_at: &str) -> String {
    if !cfg!(windows) {
        return shared_at.to_owned();
    }
    let text = folder.to_str().unwrap().replace('\\', "/");
    let (letter, below) = text.split_once(":/").unwrap();
    format!("/mnt/{}/{below}", letter.to_ascii_lowercase())
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn lfr12_a_shell_opens_in_the_hosts_current_folder_or_the_one_named() {
    let shell = shell("folder");
    shell.has_a_user();
    let said = |done: &Output| String::from_utf8_lossy(&done.stdout).trim().to_owned();
    let complained = |done: &Output| String::from_utf8_lossy(&done.stderr).trim().to_owned();
    let (folder, shared_at) = shell.share("work");
    let inside = folder.join("sub");
    std::fs::create_dir(&inside).unwrap();

    // The host's current folder, as the distribution has it: with a command, and without a word
    // about it.
    let here = shell.run_as(Some(&inside), &[], &["pwd"]);
    assert_eq!(
        said(&here),
        where_the_guest_has(&inside, &format!("{shared_at}/sub"))
    );
    assert_eq!(complained(&here), "");

    // `--cd` takes the home, a path of the distribution's and one of the host's.
    let pwd = |cd: &str| {
        let done = shell.run_as(Some(&inside), &["--cd", cd], &["pwd"]);
        assert_eq!(done.status.code(), Some(0), "{cd}");
        said(&done)
    };
    assert_eq!(pwd("~"), format!("/home/{USER}"));
    assert_eq!(pwd("/usr/share"), "/usr/share");
    if cfg!(windows) {
        // Where programs of Windows see the distribution's own files.
        let shown = format!(r"\\dsx\{}\usr\share", shell.id);
        assert_eq!(pwd(&shown), "/usr/share");
    }
    assert_eq!(
        pwd(folder.to_str().unwrap()),
        where_the_guest_has(&folder, &shared_at)
    );

    // One that is not there opens nothing.
    let missing = shell.state.join("no-such-folder");
    for cd in ["/no/such/folder", missing.to_str().unwrap()] {
        let done = shell.run_as(None, &["--cd", cd], &["echo", "opened"]);
        assert_ne!(done.status.code(), Some(0), "{cd}");
        assert_eq!(said(&done), "", "{cd}");
    }

    // With the drives off, a shared folder is in the home.
    let drives = |on: &str| {
        let done = program(&shell.programs, "dsl")
            .arg("--state")
            .arg(&shell.state)
            .args(["share", &shell.id, "drives", on])
            .status()
            .unwrap();
        assert!(done.success());
    };
    drives("off");
    let here = shell.run_as(Some(&inside), &[], &["pwd"]);
    assert_eq!(said(&here), format!("{shared_at}/sub"));

    // A folder the distribution does not see opens the home, and one line says why.
    let unseen = shell.state.join("unseen");
    std::fs::create_dir(&unseen).unwrap();
    let home = shell.run_as(Some(&unseen), &[], &["pwd"]);
    assert_eq!(home.status.code(), Some(0));
    assert_eq!(said(&home), format!("/home/{USER}"));
    let why = complained(&home);
    assert!(
        why.contains("home folder") && why.lines().count() == 1,
        "{why}"
    );
}
