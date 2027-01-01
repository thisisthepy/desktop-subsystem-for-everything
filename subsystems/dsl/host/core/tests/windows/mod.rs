//! The windows of a distribution's apps on the desktop of the user who runs the test: on Windows that
//! desktop itself, and on Linux one that the test plays ([`desktop`]), which needs no screen.

use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant, SystemTime};

use super::{program, shell, Shell, AS_ROOT, USER};

#[cfg_attr(windows, path = "desktop.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "desktop.linux.rs")]
mod desktop;

use desktop::Desktop;

/// How long an app may take to its first picture on a computer that does much else.
const SHOWN: Duration = Duration::from_secs(120);

/// Opens `app` as its entry in the start menu does. `dsl-open` says why it cannot in a message that
/// stays until somebody has read it, and nobody does here: what it says goes to its errors first, so
/// the test ends with that.
fn open(shell: &Shell, app: &str) {
    let mut opener = program(&shell.programs, "dsl-open")
        .arg("--state")
        .arg(&shell.state)
        .args([&shell.id, app])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    let mut errors = BufReader::new(opener.stderr.take().unwrap());
    while errors.read_line(&mut said).unwrap() > 0 {
        if said.contains("dsl-open: ") {
            opener.kill().unwrap();
            break;
        }
    }
    let ended = opener.wait().unwrap();
    assert!(ended.success(), "{app} does not open: {said}");
}

/// `time` as the journal's lines have it.
fn stamp(time: SystemTime) -> String {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    dsx_base::resize_trace::utc_stamp(since.unwrap_or_default())
}

/// Says what happened between an app's start and its window, on both sides and at which time, once the
/// window is there or the test gives up. The guest's clock is the host's.
struct Start<'a> {
    desktop: &'a Desktop,
    shell: &'a Shell,
    app: &'a str,
    asked: SystemTime,
    opened: Option<SystemTime>,
}

impl Drop for Start<'_> {
    fn drop(&mut self) {
        let now = SystemTime::now();
        let Start { app, asked, .. } = self;
        let took = now.duration_since(*asked).unwrap_or_default();
        println!("== {app}: {took:.1?} from asking for it until now");
        println!("   {} dsl-open was started", stamp(*asked));
        if let Some(opened) = self.opened {
            println!("   {} dsl-open said that it is open", stamp(opened));
        }
        for (what, at) in self.desktop.starts() {
            println!("   {} {what} was started", stamp(at));
        }
        println!("   {} now", stamp(now));
        // The user's own systemd and what it starts write there too.
        let since = asked.duration_since(SystemTime::UNIX_EPOCH);
        let since = format!("--since=@{}", since.unwrap_or_default().as_secs());
        let words = [
            "journalctl",
            "--no-pager",
            "--utc",
            "--output=short-iso-precise",
        ];
        self.shell.run(&[&words[..], &[since.as_str()]].concat());
        if std::thread::panicking() {
            // Who waits, and in which of the kernel's calls.
            let columns = "pid,ppid,stat,wchan:32,args";
            self.shell.run(&["ps", "-e", "-o", columns]);
        }
    }
}

/// foot draws into shared memory of its own, and xterm through the X server that DSL brings: the distribution
/// has none.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr4_a_wayland_app_and_an_x11_app_each_open_one_window() {
    let desktop = Desktop::begin();
    let shell = shell("windows");
    shell.has_a_user();
    let _log = desktop.log(&shell);
    shell.say_faults();
    shell.update();
    let packages = ["foot", "xterm"];
    shell.must_as_root(&[&["apt-get", "install", "--yes"][..], &packages].concat());
    assert!(desktop.windows().is_empty());

    shell.has_no_x_server();

    let mut known = Vec::new();
    let foot = shell.entry_of_foot();
    for app in [foot.as_str(), "debian-xterm.desktop"] {
        if app.contains("xterm") {
            shell.has_dsls_x_server();
        }
        let mut start = Start {
            desktop: &desktop,
            shell: &shell,
            app,
            asked: SystemTime::now(),
            opened: None,
        };
        open(&shell, app);
        let opened = SystemTime::now();
        start.opened = Some(opened);
        super::is_at_once(opened.duration_since(start.asked).unwrap_or_default());
        let windows = desktop.shown(known.len() + 1);
        drop(start);
        if known.is_empty() {
            desktop.has_a_size_from_the_start(&shell);
        }
        let new = (windows.iter().copied())
            .find(|window| !known.contains(window))
            .unwrap();
        assert_ne!(desktop.title(new), "", "the window of {app} has no title");
        known = windows;
    }
    desktop.has_a_program_for_each(&known);
    desktop.close(&known);
}

impl Shell {
    /// Begins `dsl shell <words> -- <command>`, whose input stays open.
    fn begin(&self, words: &[&str], command: &[&str]) -> Child {
        let shell = program(&self.programs, "dsl")
            .arg("--state")
            .arg(&self.state)
            .arg("shell")
            .args(words)
            .arg("--")
            .args(command)
            .stdin(Stdio::piped())
            .spawn();
        shell.unwrap()
    }

    /// Has a shell run the app `command`, whose one window opens and is closed, which ends the app.
    fn opens_a_window(&self, desktop: &Desktop, words: &[&str], command: &[&str]) {
        assert!(desktop.windows().is_empty());
        let begin = Instant::now();
        let mut app = self.begin(words, command);
        let windows = desktop.shown(1);
        let took = begin.elapsed();
        println!("== {words:?} {command:?}: a window after {took:.1?}");
        assert_eq!(app.try_wait().unwrap(), None, "{command:?} does not go on");
        desktop.close(&windows);
        app.wait().unwrap();
    }

    /// The entry of foot in the start menu, which goes by a shorter name on Ubuntu 26.04.
    fn entry_of_foot(&self) -> String {
        let all = self.must(&["ls", "/usr/share/applications"]);
        let is_it = |name: &&str| ["foot.desktop", "org.codeberg.dnkl.foot.desktop"].contains(name);
        let entry = all.lines().find(is_it);
        entry.expect("foot has no entry").to_owned()
    }

    fn has_no_x_server(&self) {
        let server = self.run(&["sh", "-c", "command -v Xwayland"]);
        assert!(!server.status.success(), "the distribution has one already");
    }

    /// The server is built apart from the rest of the guest, and the other tests run without it.
    fn has_dsls_x_server(&self) {
        let server = self.programs.join("x-server").join("Xwayland");
        let place = server.display();
        assert!(server.is_file(), "there is no X server to test: {place}");
    }
}

/// The app is typed in a shell, by the default user, another one and root, while another shell stays open.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr4_l_fr6_an_app_that_a_shell_starts_opens_its_window() {
    let desktop = Desktop::begin();
    let shell = shell("shell-windows");
    shell.has_a_user();
    let _log = desktop.log(&shell);
    shell.say_faults();
    shell.update();
    let packages = ["foot", "dbus-user-session", "pulseaudio-utils"];
    shell.must_as_root(&[&["apt-get", "install", "--yes"][..], &packages].concat());
    shell.script_as_root("useradd --create-home --shell /bin/bash bob");
    shell.script("echo 'export DISPLAY=:77' > ~/.bash_profile");
    let home = ["--cd", "~"];
    let bob = ["-u", "bob", "--cd", "~"];
    let has = |command: &[&str]| shell.must(command).trim().to_owned();

    // Not one of them is there for a shell alone, and what is said of them leads somewhere.
    let uid = has(&["id", "-u"]);
    let bobs = shell.must_as(&bob, &["id", "-u"]).trim().to_owned();
    let services = [
        format!("dsl-compositor-{uid}.service"),
        format!("dsl-compositor-{bobs}.service"),
        format!("dsl-session-{uid}.service"),
        format!("user@{uid}.service"),
    ];
    let services: Vec<&str> = services.iter().map(String::as_str).collect();
    let open = shell.begin(&home, &["cat"]);
    assert_eq!(shell.states(&services), ["inactive"; 4]);
    let runtime = format!("/run/user/{uid}");
    assert_eq!(has(&["printenv", "XDG_RUNTIME_DIR"]), runtime);
    let owned = format!("700:{USER}");
    assert_eq!(has(&["stat", "-c", "%a:%U", &runtime]), owned);
    for name in ["WAYLAND_DISPLAY", "DISPLAY", "DBUS_SESSION_BUS_ADDRESS"] {
        assert_ne!(has(&["printenv", name]), "", "{name}");
    }
    // The user's own profile has the last word.
    let login = has(&["bash", "--login", "-c", "printenv DISPLAY"]);
    assert_eq!(login, ":77");
    assert_eq!(shell.states(&services), ["inactive"; 4]);
    // The way to the host's window manager is the compositor's, and no program's of a user's.
    let device = "/dev/host-dsl-windows";
    let denied = shell.run(&["sh", "-c", &format!("exec 3<>{device}")]);
    assert!(!denied.status.success(), "a user opened {device}");

    for words in [&home[..], &bob, &AS_ROOT] {
        shell.opens_a_window(&desktop, words, &["foot"]);
    }

    // Two users' at the same time, each with a compositor of their own.
    let mut apps = [&home[..], &bob].map(|words| shell.begin(words, &["foot"]));
    let windows = desktop.shown(2);
    assert_eq!(shell.states(&services[..2]), ["active"; 2]);
    desktop.close(&windows);
    for app in &mut apps {
        app.wait().unwrap();
    }

    // The sound server answers the user. This computer may have no speakers, and that is another matter
    // than a server that may not reach the host.
    shell.must(&["pactl", "info"]);
    shell.script(
        "head -c 96000 /dev/zero > quiet\n\
         timeout 20 pacat --raw --rate=48000 --channels=2 --format=s16le quiet || true",
    );
    let journal = shell.must_as_root(&["journalctl", "--no-pager", "--boot"]);
    let denied = |line: &&str| line.contains("dsl-") && line.contains("Permission denied");
    let denied: Vec<&str> = journal.lines().filter(denied).collect();
    assert!(denied.is_empty(), "{denied:#?}");

    // The first program that uses the user's D-Bus has the user's own systemd start, and reaches it.
    let ask = ["busctl", "--user", "status", "org.freedesktop.systemd1"];
    shell.must(&ask);
    // Root's has it too, whose logins need none by themselves in systemd 258 and later.
    shell.must_as_root(&ask);
    // The compositors and the session went with their last programs. systemd keeps a user's own for ten seconds
    // after a login. One shell is still open.
    for service in &services {
        shell.wait_for_unit(service, "inactive");
    }
    // What was there before the login is there again.
    shell.must(&ask);
    drop(open);
}

/// xterm is typed in a shell. The distribution has no X server until the user installs one, which changes no
/// app.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr4_an_x11_app_opens_in_a_distribution_without_an_x_server() {
    let desktop = Desktop::begin();
    let shell = shell("x11");
    shell.has_dsls_x_server();
    shell.has_a_user();
    let _log = desktop.log(&shell);
    shell.say_faults();
    shell.update();
    shell.must(&["sudo", "apt-get", "install", "--yes", "xterm"]);
    shell.has_no_x_server();
    let home = ["--cd", "~"];
    shell.opens_a_window(&desktop, &home, &["xterm"]);
    shell.opens_a_window(&desktop, &AS_ROOT, &["xterm"]);
    shell.opens_a_window(&desktop, &home, &["sudo", "xterm"]);
    shell.must(&["sudo", "apt-get", "install", "--yes", "xwayland"]);
    shell.opens_a_window(&desktop, &home, &["xterm"]);
}
