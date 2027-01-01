//! Two distributions at once: which one opens, whose shell it is, one that starts and ends while
//! the other goes on, and settings of its own for each.
//!
//! Beside what the other tests need, `DSL_TEST_SECOND` is the id of a second distribution, whose
//! image is downloaded from its publisher as for a user. `DSL_TEST_DESKTOP` is the id of a desktop
//! with files of its own, which is downloaded too.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};

use serde_json::Value;

use super::*;

const LIMIT: Duration = Duration::from_secs(60);
const PASSWORD: &str = "only-for-this-test-1\r";
/// How a distribution's first opening asks for its user.
const ASKS: &str = "New username";

/// DSL with two distributions.
struct Two {
    /// The first one, which was installed first.
    shell: Shell,
    second: String,
    /// What ran before of the guests of other tests, one of which may have been cut off.
    others: BTreeSet<String>,
}

impl Two {
    fn new() -> Two {
        let shell = super::shell("two");
        let second = std::env::var("DSL_TEST_SECOND").expect("DSL_TEST_SECOND is not set");
        let others = guests(&shell, false);
        let two = Two {
            shell,
            second,
            others,
        };
        two.must(&["install", &two.second]);
        two
    }

    fn first(&self) -> &str {
        &self.shell.id
    }

    fn dsl(&self, words: &[&str]) -> Output {
        let done = program(&self.shell.programs, "dsl")
            .arg("--state")
            .arg(&self.shell.state)
            .args(words)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        Shell::show(&format!("dsl {words:?}"), &done);
        done
    }

    /// `dsl <words>` in a terminal.
    fn window(&self, words: &[&str]) -> terminal::Terminal {
        let dsl = format!("dsl{}", std::env::consts::EXE_SUFFIX);
        let words = [&["--state", self.shell.state.to_str().unwrap()], words].concat();
        terminal::Terminal::start(&self.shell.programs.join(dsl), &words, (30, 100))
    }

    /// What `dsl <words>` says, which has to succeed.
    fn must(&self, words: &[&str]) -> String {
        let done = self.dsl(words);
        assert!(
            done.status.success(),
            "{words:?} ended with {}",
            done.status
        );
        String::from_utf8_lossy(&done.stdout).trim().to_owned()
    }

    /// What `dsl <words>` complains of, which has to fail.
    fn fails(&self, words: &[&str]) -> String {
        let done = self.dsl(words);
        assert!(!done.status.success(), "{words:?} succeeded");
        String::from_utf8_lossy(&done.stderr).into_owned()
    }

    /// What `line` says in a shell of `id`'s default user.
    fn say(&self, id: &str, line: &str) -> String {
        let words = ["shell", "-d", id, "--cd", "~", "--"];
        let line: Vec<&str> = line.split(' ').collect();
        self.must(&[&words[..], &line].concat())
    }

    fn status(&self) -> Value {
        serde_json::from_str(&self.must(&["status", "--json"])).unwrap()
    }

    /// How `id` is, as `dsl status` says it.
    fn how(&self, id: &str) -> Value {
        let status = self.status();
        let all = status["distributions"].as_array().unwrap();
        all.iter().find(|one| one["id"] == id).unwrap().clone()
    }

    /// The programs of the guest's that run on the host: its kernel's, and one for each process.
    fn guests(&self) -> usize {
        guests(&self.shell, false).difference(&self.others).count()
    }

    /// Only the kernels of them.
    fn kernels(&self) -> usize {
        guests(&self.shell, true).difference(&self.others).count()
    }

    /// Returns once `is` holds of the guests' processes, and else says which there are.
    fn until(&self, what: &str, is: impl Fn(&Two) -> bool) {
        assert!(comes(|| is(self)), "{what}:\n{}", processes());
    }

    fn has_kernels(&self, count: usize, what: &str) {
        let kernels = self.kernels();
        assert_eq!(kernels, count, "{what}:\n{}", processes());
    }

    /// Writes `text` to the file `path` of `id` as its root.
    fn write(&self, id: &str, path: &str, text: &str) {
        let mut dsl = program(&self.shell.programs, "dsl")
            .arg("--state")
            .arg(&self.shell.state)
            .args(["shell", "-d", id, "-u", "root", "--", "tee", path])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut input = dsl.stdin.take().unwrap();
        input.write_all(text.as_bytes()).unwrap();
        drop(input);
        assert!(dsl.wait().unwrap().success());
        // Here, so that what never came is told from what was lost later.
        let there = self.dsl(&["shell", "-d", id, "-u", "root", "--", "cat", path]);
        assert_eq!(
            String::from_utf8_lossy(&there.stdout),
            text,
            "{path} of {id}"
        );
    }

    /// Has a service of `id`'s answer at `port` until that one is off.
    fn serve(&self, id: &str, port: u16) {
        let server = format!(
            "import os, socket; place = socket.create_server(('127.0.0.1', {port})); \
             os.fork() and os._exit(0); \
             [place.accept()[0].sendall(b'inside') for _ in iter(int, 1)]"
        );
        const PLACE: &str = "/run/dsl-test-server.py";
        self.write(id, PLACE, &server);
        // Without a pipe to it, for which `systemd-run` would wait until the service ends.
        let words = ["shell", "-d", id, "-u", "root", "--cd", "~", "--"];
        let run = ["systemd-run", "--service-type=forking", "python3", PLACE];
        self.must(&[&words[..], &run].concat());
    }
}

/// The processes on the host of all guests that DSL's programs of the test run, by their numbers. Of
/// each guest that is its kernel's alone with `kernels`.
///
/// `dsl-kernel` is also the program that starts the kernel's process in the container (`--inside`), and on
/// Linux the container's first process. Neither runs a kernel.
fn guests(
    #[cfg_attr(windows, allow(unused_variables))] shell: &Shell,
    kernels: bool,
) -> BTreeSet<String> {
    #[cfg(windows)]
    {
        if kernels {
            // Of the lists that Windows has of processes this one has what each was started with. One that
            // does not say it counts.
            const KERNELS: &str = "$ErrorActionPreference = 'Stop'; Get-CimInstance Win32_Process | \
                 Where-Object { $_.Name -eq 'dsl-kernel.exe' -and $_.CommandLine -notlike '* --inside *' } | \
                 ForEach-Object { $_.ProcessId }";
            let said = Command::new("powershell")
                .args(["-NoProfile", "-Command", KERNELS])
                // A newer PowerShell above this program leaves its own modules in it, which this one
                // cannot load.
                .env_remove("PSModulePath")
                .output()
                .unwrap();
            assert!(said.status.success(), "{said:?}");
            let said = String::from_utf8_lossy(&said.stdout).into_owned();
            return said.split_whitespace().map(str::to_owned).collect();
        }
        let said = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .output();
        let said = String::from_utf8_lossy(&said.unwrap().stdout).into_owned();
        let is = |line: &&str| line.contains("dsl-kernel.exe") || line.contains("dsl-process.exe");
        // "dsl-kernel.exe","1234",...
        let number = |line: &str| line.split('"').nth(3).map(str::to_owned);
        said.lines().filter(is).filter_map(number).collect()
    }
    #[cfg(not(windows))]
    {
        let is = |process: &Path| {
            let image = std::fs::read_link(process.join("exe")).unwrap_or_default();
            let name = image.file_name().unwrap_or_default().to_string_lossy();
            let started_with = std::fs::read(process.join("cmdline")).unwrap_or_default();
            let mut words = started_with.split(|byte| *byte == 0);
            let is_beside = words.any(|word| word == b"--inside" || word == b"dsx-container-first");
            image.starts_with(&shell.programs)
                && match kernels {
                    true => name.starts_with("dsl-kernel") && !is_beside,
                    false => name.starts_with("dsl-kernel") || name.starts_with("dsl-process"),
                }
        };
        let all = std::fs::read_dir("/proc").unwrap().flatten();
        let all = all.map(|process| process.path()).filter(|it| is(it));
        all.map(|process| process.display().to_string()).collect()
    }
}

/// Every process on the host of DSL's kernels and guests, for whoever reads a failure: its name, its number,
/// its parent's, its state and what it was started with. One that ended and that nobody waited for has the
/// state `Z` on Linux.
fn processes() -> String {
    #[cfg(windows)]
    let mut listed = {
        const LIST: &str =
            "Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'dsl-*' } | \
             ForEach-Object { '{0} {1} parent {2} threads {3}: {4}' -f \
             $_.Name, $_.ProcessId, $_.ParentProcessId, $_.ThreadCount, $_.CommandLine }";
        let mut list = Command::new("powershell");
        list.args(["-NoProfile", "-Command", LIST]);
        list.env_remove("PSModulePath");
        list
    };
    #[cfg(not(windows))]
    let mut listed = {
        let mut list = Command::new("sh");
        list.args([
            "-c",
            "ps -eo comm,pid,ppid,stat,wchan:20,args -ww | grep -E '^COMMAND|ds[lx]-'",
        ]);
        list
    };
    match listed.output() {
        Ok(said) => String::from_utf8_lossy(&said.stdout).into_owned(),
        Err(why) => format!("the processes are not known: {why}"),
    }
}

/// Whether somebody answers at `port` of the host's localhost.
fn answers(port: u16) -> bool {
    use std::io::Read;
    let at = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut reached) = TcpStream::connect_timeout(&at, LIMIT) else {
        return false;
    };
    reached.set_read_timeout(Some(LIMIT)).unwrap();
    let mut said = String::new();
    reached.read_to_string(&mut said).is_ok() && said == "inside"
}

/// Whether `is` holds within [`LIMIT`], which nothing tells the host's programs of.
fn comes(is: impl Fn() -> bool) -> bool {
    let end = Instant::now() + LIMIT;
    while !is() {
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// Returns once `is` holds.
fn until(what: &str, is: impl Fn() -> bool) {
    assert!(comes(is), "{what}");
}

#[test]
#[ignore = "needs DSL's kernel and the images of two distributions"]
fn l_fr10_l_fr11_l_fr13_l_fr19_two_distributions_each_go_their_own_way() {
    let two = Two::new();
    let (first, second) = (two.first().to_owned(), two.second.clone());
    let (first, second) = (first.as_str(), second.as_str());
    l_fr10_the_named_one_opens_and_else_the_default(&two, first, second);
    l_fr11_each_has_a_default_user_of_its_own(&two, first, second);
    l_fr13_one_ends_and_the_other_goes_on(&two, first, second);
    l_fr19_each_has_settings_of_its_own(&two, first, second);
    l_fr14_l_fr15_one_is_copied_moved_and_removed_while_the_other_goes_on(&two, first, second);
    l_fr13_all_end_and_a_question_starts_nothing(&two);
}

fn l_fr10_the_named_one_opens_and_else_the_default(two: &Two, first: &str, second: &str) {
    let is = |id: &str, release: &str| {
        let version = id.rsplit('-').next().unwrap();
        assert!(
            release.contains(&format!("VERSION_ID=\"{version}\"")),
            "{id}: {release}"
        );
    };
    let release = ["--", "cat", "/etc/os-release"];
    // The first that was installed, until another is chosen.
    is(first, &two.must(&[&["shell"], &release[..]].concat()));
    assert_eq!(two.how(second)["state"], "stopped");
    two.must(&["set-default", second]);
    is(second, &two.must(&[&["shell"], &release[..]].concat()));
    is(
        first,
        &two.must(&[&["shell", "-d", first], &release[..]].concat()),
    );
    assert_eq!(two.how(first)["default"], false);
    assert_eq!(two.how(second)["default"], true);
    let why = two.fails(&[&["shell", "-d", "no-such-1"], &release[..]].concat());
    assert!(why.contains(first) && why.contains(second), "{why}");
}

fn l_fr11_each_has_a_default_user_of_its_own(two: &Two, first: &str, second: &str) {
    let kept = two.shell.state.join("kept-of-the-user");
    std::fs::create_dir(&kept).unwrap();
    share(&two.shell.programs, &two.shell.state, second, &kept);
    // A command has nobody to ask, and settles nothing.
    assert_eq!(two.say(second, "id -un"), "root");
    assert_eq!(two.how(second)["default_user"], Value::Null);
    let window = |words: &[&str]| two.window(words);
    let opens = ["shell", "-d", second, "--cd", "~"];

    // Given up at the password: no shell, and nobody was made.
    let mut asked = window(&opens);
    asked.until(ASKS, LIMIT);
    asked.type_in("ana\r");
    asked.until("password:", LIMIT);
    asked.type_in("\x03");
    assert_ne!(asked.end(), 0);
    two.fails(&["shell", "-d", second, "--", "getent", "passwd", "ana"]);
    assert_eq!(two.how(second)["default_user"], Value::Null);

    // So the next one asks again: for a name that can be one, and for a password twice, in the
    // distribution's own `passwd`.
    let mut asked = window(&opens);
    asked.until(ASKS, LIMIT);
    asked.type_in("1 Ana\r");
    asked.until(ASKS, LIMIT);
    asked.type_in("ana\r");
    asked.until("password:", LIMIT);
    asked.type_in(PASSWORD);
    asked.until("password:", LIMIT);
    asked.type_in("another-one-2\r");
    asked.until("Try again?", LIMIT);
    asked.type_in("y\r");
    for _ in 0..2 {
        asked.until("password:", LIMIT);
        asked.type_in(PASSWORD);
    }
    // `passwd` throws away what was typed before it is done.
    asked.until("$ ", LIMIT);
    asked.type_in("echo i-am-$(id -un)-$((40 + 2)); exit\r");
    asked.until("i-am-ana-42", LIMIT);
    assert_eq!(asked.end(), 0);

    // Never again. Their own terminal is theirs, and with their password they do root's work.
    let mut later = window(&opens);
    later.type_in("test -w $(tty) && test -O $(tty) && echo it-is-$((40 + 2))\r");
    let before = later.until("it-is-42", LIMIT);
    assert!(!before.contains(ASKS), "{before}");
    later.type_in("sudo sh -c 'echo now-$(id -un)-$((40 + 3))'; exit\r");
    // "[sudo] password for ana:", and "[sudo: authenticate] Password:" since Ubuntu 26.04.
    later.until("assword", LIMIT);
    later.type_in(PASSWORD);
    later.until("now-root-43", LIMIT);
    later.end();
    assert_eq!(two.say(second, "id -un"), "ana");
    assert_eq!(two.say(second, "pwd"), "/home/ana");
    let groups = two.say(second, "id -Gn");
    assert!(groups.split(' ').any(|group| group == "sudo"), "{groups}");
    // The host's folders are theirs at once.
    let mounts = two.say(second, "findmnt --noheadings --output=TARGET --list");
    let mut places = mounts.lines().map(str::trim);
    let place = places.find(|it| it.ends_with("/kept-of-the-user"));
    let owner = two.say(second, &format!("stat --format=%U {}", place.unwrap()));
    assert_eq!(owner, "ana");

    let root = ["shell", "-d", second, "-u", "root", "--", "id", "-un"];
    assert_eq!(two.must(&root), "root");
    // The other one has still nobody.
    assert_eq!(two.say(first, "id -un"), "root");
    assert_eq!(two.how(first)["default_user"], Value::Null);
    assert_eq!(two.how(second)["default_user"], "ana");

    // Another user alone changes nothing of whose shell opens, until they are made the default.
    let mut adds = window(&["add-user", second, "bo"]);
    for _ in 0..2 {
        adds.until("password:", LIMIT);
        adds.type_in(PASSWORD);
    }
    assert_eq!(adds.end(), 0);
    assert_eq!(two.say(second, "id -un"), "ana");
    for user in ["bo", "ana"] {
        two.must(&["set-default-user", second, user]);
        assert_eq!(two.say(second, "id -un"), user);
    }
    // Nobody is made the default who is not there, or opens a shell.
    two.fails(&["set-default-user", second, "nobody-here"]);
    let why = two.fails(&["shell", "-d", second, "-u", "nobody-here", "--", "true"]);
    assert!(why.contains("nobody-here"), "{why}");
}

fn l_fr13_one_ends_and_the_other_goes_on(two: &Two, first: &str, second: &str) {
    const FIRST: u16 = 3051;
    const SECOND: u16 = 3052;
    // What the first one has alone, which is all that may be left once the second is off.
    two.must(&["start", first]);
    two.serve(first, FIRST);
    until("a server is not reached", || answers(FIRST));
    two.must(&["stop", second]);
    two.until("the kernel of one that is off goes on", |two| {
        two.kernels() == 1
    });
    let alone = two.guests();
    for id in [first, second] {
        two.must(&["start", id]);
        let how = two.how(id);
        assert_eq!(how["state"], "running", "{how}");
        let memory = |what: &str| how["memory"][what].as_u64().unwrap();
        let kinds = memory("anonymous_kb") + memory("file_kb");
        assert!(memory("private_kb") > 0 && kinds > 0, "{how}");
        assert!(how["disk_bytes"].as_u64().unwrap() > 100 << 20, "{how}");
    }
    two.serve(second, SECOND);
    until("a server is not reached", || answers(SECOND));
    assert!(two.guests() > alone, "the second one has no process");
    two.has_kernels(2, "each distribution has a kernel of its own");

    let keep = "kept=$(date +%s) && echo $kept > /home/ana/kept && sync /home/ana/kept";
    let words = ["shell", "-d", second, "-u", "root", "--", "sh"];
    let mut dsl = program(&two.shell.programs, "dsl")
        .arg("--state")
        .arg(&two.shell.state)
        .args(words)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = dsl.stdin.take().unwrap();
    input.write_all(format!("{keep}\n").as_bytes()).unwrap();
    drop(input);
    assert!(dsl.wait().unwrap().success());
    two.must(&["stop", second]);
    let how = two.how(second);
    assert_eq!(
        (&how["state"], &how["memory"]),
        (&"stopped".into(), &Value::Null)
    );
    assert_eq!(how["problem"], "");
    until("a server goes on in one that is off", || !answers(SECOND));
    two.until("the processes of one that is off go on", |two| {
        two.guests() <= alone
    });
    two.has_kernels(1, "the kernels that run");
    assert_eq!(two.how(first)["state"], "running");
    assert!(answers(FIRST), "the other one's server ended too");
    assert_eq!(two.say(first, "echo on"), "on");
    // It was written right before, and is whole.
    let kept = two.say(second, "cat kept");
    assert!(kept.parse::<u64>().is_ok(), "{kept:?}");

    // Without being asked, too, and again afterwards.
    two.must(&["stop", second, "--force"]);
    assert_eq!(two.how(second)["state"], "stopped");
    assert_eq!(two.say(second, "cat kept"), kept);
    assert!(answers(FIRST), "the other one's server ended too");
}

fn l_fr19_each_has_settings_of_its_own(two: &Two, first: &str, second: &str) {
    // As a file for WSL has them, with some that are wrong. It turns on what the user turned off.
    let file = "[user]\ndefault=a b\n[network]\nhostname=of-the-file\ngenerateHosts=false\n\
                [wsl2]\nmemory=4GB\n[automount]\nenabled=true\n\
                [boot]\ncommand=id -u > /root/did\n";
    two.write(second, "/etc/wsl.conf", file);
    // One is the user's own from here on, and the other DSL's again at the next start.
    const HOSTS: &str = "127.0.0.1 localhost of-the-user\n";
    two.write(second, "/etc/hosts", HOSTS);
    two.write(first, "/etc/hosts", HOSTS);
    two.must(&["share", second, "drives", "off"]);
    two.must(&["option", first, "host-name", "chosen"]);
    let own = two.say(second, "hostname");
    let host = dsx_hal::host_name::now();
    assert_eq!(own, host.unwrap_or_else(|| second.replace('.', "-")));
    // Which file systems may be written to, for when what was written now is not there later.
    let words = ["shell", "-d", second, "-u", "root", "--"];
    two.dsl(&[&words[..], &["cat", "/proc/self/mountinfo"]].concat());

    two.must(&["stop", second]);
    two.must(&["stop", first]);
    assert_eq!(two.say(first, "hostname"), "chosen");
    assert!(two.say(first, "getent hosts chosen").contains("127.0.1.1"));
    // What the name comes from, which is in the test's output when it is another one.
    for from in [
        "stat /etc/wsl.conf /etc/hostname",
        "cat /etc/wsl.conf /etc/hostname /proc/1/cmdline",
    ] {
        let words = ["shell", "-d", second, "-u", "root", "--"];
        let line: Vec<&str> = from.split(' ').collect();
        two.dsl(&[&words[..], &line].concat());
    }
    assert_eq!(two.say(second, "hostname"), "of-the-file");
    // What was chosen here comes before the file, and holds for that one alone.
    assert_eq!(two.say(second, "id -un"), "ana");
    assert_eq!(two.say(first, "id -un"), "root");
    let root = |line: &str| {
        let words = ["shell", "-d", second, "-u", "root", "--"];
        let line: Vec<&str> = line.split(' ').collect();
        two.dsl(&[&words[..], &line].concat())
    };
    assert!(
        !root("findmnt /mnt").status.success(),
        "the file turned the drives on"
    );
    assert_eq!(root("cat /etc/hosts").stdout, HOSTS.as_bytes());
    assert!(!two.say(first, "cat /etc/hosts").contains("of-the-user"));
    until("the command did not run", || {
        root("cat /root/did").stdout.ends_with(b"0\n")
    });
    let after = root("cat /etc/wsl.conf");
    assert_eq!(String::from_utf8_lossy(&after.stdout), file);
    let log = std::fs::read(layout::log(&two.shell.state)).unwrap();
    let log = String::from_utf8_lossy(&log);
    for wrong in ["user.default", "wsl2.memory"] {
        assert!(log.contains(wrong), "the log has no {wrong}");
    }
}

fn l_fr14_l_fr15_one_is_copied_moved_and_removed_while_the_other_goes_on(
    two: &Two,
    first: &str,
    second: &str,
) {
    // Only as long as the first one runs.
    two.write(first, "/run/still-there", "yes");
    let goes_on = || assert_eq!(two.say(first, "cat /run/still-there"), "yes");
    let kept = |id: &str| {
        let words = ["shell", "-d", id, "-u", "root", "--"];
        two.must(&[&words[..], &["cat", "/home/ana/kept"]].concat())
    };
    let wanted = kept(second);
    let file = two.shell.state.join("second.tar");
    let file_text = file.to_str().unwrap();
    two.must(&["export", second, file_text, "--stop"]);
    goes_on();
    // It ended for that, and starts again as before.
    assert_eq!(kept(second), wanted);

    // One that comes while DSL runs starts in it.
    const THIRD: &str = "third";
    two.must(&["import", THIRD, file_text]);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(two.how(THIRD)["state"], "stopped");
    assert_eq!(kept(THIRD), wanted);
    goes_on();

    let place = two.shell.state.with_extension("third");
    two.must(&["move", THIRD, place.to_str().unwrap()]);
    assert!(place.join(layout::FILES).is_dir());
    assert!(!layout::own_place(&two.shell.state, THIRD).exists());
    two.write(THIRD, "/root/after", "moved");
    assert_eq!(kept(THIRD), wanted);
    goes_on();

    two.must(&["remove", THIRD]);
    assert!(!place.exists());
    assert!(!two.must(&["list"]).contains(THIRD));
    two.fails(&["start", THIRD]);
    assert_eq!(kept(second), wanted);
    goes_on();
}

fn l_fr13_all_end_and_a_question_starts_nothing(two: &Two) {
    assert_eq!(two.status()["state"], "running");
    two.must(&["stop", "--all"]);
    two.until("a process of the guest's is left", |two| two.guests() == 0);
    for _ in 0..2 {
        let status = two.status();
        assert_eq!(status["state"], "stopped");
        for one in status["distributions"].as_array().unwrap() {
            assert_eq!(
                (&one["state"], &one["memory"]),
                (&"stopped".into(), &Value::Null)
            );
        }
        two.must(&["list"]);
        two.must(&["settings", "--json"]);
        assert_eq!(two.guests(), 0);
        let service = starting::Service::connect(&two.shell.state);
        assert!(matches!(service, Ok(None)), "a question started DSL");
    }
}

#[test]
#[ignore = "needs DSL's kernel, a distribution's image and a desktop's"]
fn x_fr39_desktops_share_their_distributions_kernel_and_go_without_a_trace() {
    let shell = super::shell("desktops");
    let desktop = std::env::var("DSL_TEST_DESKTOP").expect("DSL_TEST_DESKTOP is not set");
    let others = guests(&shell, false);
    let first = shell.id.clone();
    let system = format!("{first}+{desktop}");
    let two = Two {
        shell,
        second: system.clone(),
        others,
    };
    let first = first.as_str();
    two.must(&["start", first]);
    two.write(first, "/root/kept", "before");
    two.must(&["desktop", first, "add", &desktop]);
    let kept = |id: &str| two.dsl(&["shell", "-d", id, "-u", "root", "--", "cat", "/root/kept"]);
    // One that cannot be taken back while the kernel runs, one of the network's, and one for crashes.
    let settings = || {
        let of = "/proc/sys/kernel/yama/ptrace_scope /proc/sys/net/ipv4/icmp_echo_ignore_all \
                  /proc/sys/kernel/core_pattern /proc/sys/vm/swappiness";
        two.say(first, &format!("cat {of}"))
    };
    let before = settings();
    // What the distribution has alone, after it was asked all that it is asked again below.
    let alone = two.guests();

    // Both are on, each with files of its own, on one kernel.
    two.must(&["start", &system]);
    assert!(two.guests() > alone, "the desktop has no process");
    two.has_kernels(1, "a desktop has a kernel of its own");
    assert_eq!(kept(first).stdout, b"before");
    assert!(!kept(&system).status.success(), "they have the same files");
    // Its image leaves the kernel as it was, and nobody is in it who needs no password.
    assert_eq!(settings(), before);
    let users = two.must(&[
        "shell",
        "-d",
        &system,
        "-u",
        "root",
        "--",
        "cat",
        "/etc/shadow",
    ]);
    let is_open = |line: &str| line.split(':').nth(1) == Some("");
    assert!(!users.lines().any(is_open), "a user has no password");
    // Whoever opens it first is asked who they are, and needs their password for root's work.
    let mut opened = two.window(&["shell", "-d", &system, "--cd", "~"]);
    opened.until(ASKS, LIMIT);
    opened.type_in("ana\r");
    for _ in 0..2 {
        opened.until("password:", LIMIT);
        opened.type_in(PASSWORD);
    }
    // The password is asked for in a terminal of its own, which has every key until it closes. The user's
    // shell is there once it shows where to type.
    opened.until("password updated", LIMIT);
    opened.until("$ ", LIMIT);
    opened.type_in("sudo sh -c 'echo now-$(id -un)-$((40 + 3))'; exit\r");
    // Its question, and not a word that is said before it: what is typed until then is thrown away.
    opened.until("[sudo", LIMIT);
    opened.until("assword", LIMIT);
    opened.type_in(PASSWORD);
    opened.until("now-root-43", LIMIT);
    assert_eq!(opened.end(), 0, "the first shell");
    assert_eq!(two.say(&system, "id -un"), "ana");
    two.fails(&["shell", "-d", &system, "--", "sudo", "-n", "true"]);

    // One that is off has no process, and what it is added to goes on.
    two.must(&["stop", &system]);
    two.until("the processes of one that is off go on", |two| {
        two.guests() <= alone
    });
    two.has_kernels(1, "the kernels that run");
    assert_eq!(kept(first).stdout, b"before");

    // It takes all of its files with it, and nothing of the distribution's.
    let place = layout::own_place(&two.shell.state, &system);
    assert!(place.exists());
    two.must(&["desktop", first, "remove", &desktop]);
    assert!(!place.exists(), "its files are left");
    two.fails(&["start", &system]);
    assert_eq!(kept(first).stdout, b"before");

    two.must(&["stop", first]);
    two.until("the kernel goes on without a system", |two| {
        two.guests() == 0
    });
}

/// `DSL_TEST_DESKTOP` is one here that is packages of the distribution.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn x_fr39_a_desktop_of_packages_comes_and_goes_among_the_same_files() {
    let desktop = std::env::var("DSL_TEST_DESKTOP").expect("DSL_TEST_DESKTOP is not set");
    let program = match desktop.as_str() {
        "gnome" => "/usr/bin/gnome-shell",
        "kde" => "/usr/bin/plasmashell",
        other => panic!("{other} is no desktop of packages"),
    };
    let shell = super::shell("packages");
    let others = guests(&shell, false);
    let two = Two {
        second: String::new(),
        shell,
        others,
    };
    let first = two.first();
    two.write(first, "/root/kept", "before");
    let is_there = ["shell", "-d", first, "--", "test", "-x", program];
    two.fails(&is_there);
    for (what, has) in [("add", true), ("remove", false)] {
        two.must(&["desktop", first, what, &desktop]);
        assert_eq!(two.dsl(&is_there).status.success(), has, "{what}");
        assert_eq!(two.say(first, "cat /root/kept"), "before");
        two.has_kernels(1, "the kernels that run");
    }
    two.must(&["stop", first]);
    two.until("the kernel goes on without a system", |two| {
        two.guests() == 0
    });
}

/// `DSL_TEST_PUBLISHED` is the id of a distribution that DSL offers and whose publisher says how its first
/// user is made. With `DSL_TEST_FILE`, a `.wsl` file, that is installed instead, under the name it says.
#[test]
#[ignore = "needs DSL's kernel, and downloads a distribution"]
fn l_fr26_a_publishers_distribution_has_its_first_user_packages_and_services() {
    let programs = given("DSL_TEST_PROGRAMS");
    let id = std::env::var("DSL_TEST_PUBLISHED").expect("DSL_TEST_PUBLISHED is not set");
    let state = given("DSL_TEST_STATE").join("published");
    let _ = std::fs::remove_dir_all(&state);
    let shell = Shell {
        programs,
        state,
        id,
        asks: stuck::Asks::default(),
    };
    let others = guests(&shell, false);
    let mut two = Two {
        second: String::new(),
        shell,
        others,
    };
    match std::env::var("DSL_TEST_FILE")
        .ok()
        .filter(|file| !file.is_empty())
    {
        None => drop(two.must(&["install", &two.shell.id])),
        Some(file) => {
            two.must(&["install", "--from-file", &file]);
            let installed = std::fs::read_to_string(layout::installed(&two.shell.state)).unwrap();
            two.shell.id = installed.trim().to_owned();
        }
    }
    let id = two.first();
    two.must(&["start", id]);
    let release = two.say(id, "cat /etc/os-release");
    println!("{release}");
    let is = |name: &str| (release.lines()).any(|line| line == format!("ID={name}"));
    // Until somebody is asked, all of it is root's.
    assert_eq!(two.say(id, "id -un"), "root");
    assert_eq!(two.how(id)["default_user"], Value::Null);

    // The publisher's own words ask, in the first terminal.
    let mut first = two.window(&["shell", "-d", id, "--cd", "~"]);
    first.until("account", LIMIT);
    // Debian says it in a line of its own before it asks, and Fedora says a line and asks with the word.
    first.until(
        if is("fedora") {
            "user account: "
        } else {
            "username: "
        },
        LIMIT,
    );
    first.type_in("ana\r");
    if !is("fedora") {
        for _ in 0..2 {
            first.until("password:", LIMIT);
            first.type_in(PASSWORD);
        }
    }
    first.until("$ ", LIMIT);
    first.type_in("echo i-am-$(id -un)-$((40 + 2)); exit\r");
    first.until("i-am-ana-42", LIMIT);
    assert_eq!(first.end(), 0, "the first shell");
    // Every later one is that user's, without a question.
    let mut later = two.window(&["shell", "-d", id, "--cd", "~"]);
    later.type_in("echo it-is-$(id -u)-$((40 + 2)); exit\r");
    let before = later.until("it-is-1000-42", LIMIT);
    assert!(!before.contains("account"), "{before}");
    later.end();
    assert_eq!(two.say(id, "id -un"), "ana");
    assert_eq!(two.how(id)["default_user"], "ana");
    let groups = two.say(id, "id -Gn");
    let leads = |group: &str| matches!(group, "sudo" | "wheel");
    assert!(groups.split(' ').any(leads), "{groups}");

    // Its own package manager reaches the network, and what it installs runs.
    let root = |line: &str| two.must(&["shell", "-d", id, "-u", "root", "--", "sh", "-c", line]);
    root(
        "if command -v dnf; then dnf -y install hello; else \
         apt-get update && DEBIAN_FRONTEND=noninteractive apt-get -y install hello; fi",
    );
    assert!(two.say(id, "hello").contains("Hello"));

    // A service that is turned on runs, and starts again with the distribution.
    let service =
        "[Service]\nExecStart=/bin/sleep infinity\n[Install]\nWantedBy=multi-user.target\n";
    two.write(id, "/etc/systemd/system/dsl-test.service", service);
    root("systemctl daemon-reload && systemctl enable --now dsl-test.service");
    assert_eq!(root("systemctl is-active dsl-test.service"), "active");
    println!(
        "{}",
        root("systemctl --failed --no-legend; ps -eo pid,user,comm")
    );
    two.must(&["stop", id]);
    two.until("the processes of one that is off go on", |two| {
        two.guests() == 0
    });
    assert_eq!(two.say(id, "id -un"), "ana");
    until("the service does not start again", || {
        let words = ["shell", "-d", id, "-u", "root", "--"];
        let asks = ["systemctl", "is-active", "--quiet", "dsl-test.service"];
        two.dsl(&[&words[..], &asks].concat()).status.success()
    });
    assert!(two.say(id, "hello").contains("Hello"));
    two.must(&["remove", id]);
    assert!(!layout::own_place(&two.shell.state, id).exists());
}
