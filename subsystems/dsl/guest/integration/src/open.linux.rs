//! Opens an app of the distribution, or its files, for the host. Its systemd starts this program
//! for each request, as root, with the request on its input; it ends when the request is done.

use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use dsl_integration_protocol::shares::{plain, DRIVES, FOLDER};
use dsl_integration_protocol::terminals::TERMINALS;
use dsl_integration_protocol::{decode, encode, Body, OpenApp, Opened};
use dsx_base::desktop_entry::value;
use dsx_files::folder::Passing;
use dsx_files::guest_view::{serve, Places};
use dsx_transport::host_link;

use crate::apps::{data_folders, entries, program, MAX_ENTRY};
use crate::exec::{commands, Target};
use crate::root::Root;
use crate::session::prepare::prepare;
use crate::tree::Tree;
use crate::units::PROGRAM;
use crate::user::{self, User};

/// Where systemd hears a service, by this variable.
const NOTIFY: &str = "NOTIFY_SOCKET";

/// Answers the request on this program's input.
pub fn main() -> Result<(), String> {
    let input = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|error| error.to_string())?;
    let mut connection = Passing::new(UnixStream::from(input));
    let (frame, link) = connection
        .receive()
        .map_err(|error| error.to_string())?
        .ok_or("whoever asked is gone")?;
    match decode(&frame)? {
        Some(Body::OpenApp(asked)) => {
            let request = asked.request;
            let error = open(&asked).err().unwrap_or_default();
            let opened = encode(Body::Opened(Opened { request, error }));
            (connection.send(&opened, None)).map_err(|error| error.to_string())
        }
        Some(Body::UseDefaultUser(asked)) => {
            let request = asked.request;
            let users = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
            let user = user::or_root(&users, &asked.user);
            let error = prepare(&user, true).err();
            let error = error.map(|why| why.to_string()).unwrap_or_default();
            let opened = encode(Body::Opened(Opened { request, error }));
            (connection.send(&opened, None)).map_err(|error| error.to_string())
        }
        Some(Body::ServeFiles(asked)) => {
            drop(connection);
            let link = link.ok_or("the connection to the host did not come along")?;
            files(link.into(), &asked.user)
        }
        _ => Err("the request is not one this program knows".into()),
    }
}

fn open(asked: &OpenApp) -> Result<(), String> {
    let tree = Root::open(Path::new("/")).map_err(|error| error.to_string())?;
    let user = user::find(&tree, &asked.user);
    let language = user::language(&tree);
    let path = entries(&tree, &data_folders(&user.home))
        .remove(&asked.app)
        .ok_or_else(|| format!("{} is not installed", asked.app))?;
    let text = tree
        .text(&path, MAX_ENTRY)
        .ok_or_else(|| format!("{path} cannot be read"))?;
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let targets: Vec<Target> = asked
        .files
        .iter()
        .map(|file| {
            Target::parse(&here(file, &mounts))
                .ok_or_else(|| format!("{file:?} is no path and no URL"))
        })
        .collect::<Result<_, _>>()?;
    let lines = if value(&text, "Exec").is_none() && asked.action.is_empty() {
        vec![activation(&asked.app, &targets)?]
    } else {
        commands(&text, &path, &asked.action, &targets, &language)?
    };
    let folder = value(&text, "Path").filter(|path| Path::new(path).is_dir());
    if let Err(why) = prepare(&user, true) {
        // The app may have no windows, or need none.
        eprintln!("dsl-integration: {} has no displays: {why}", user.name);
    }
    for mut line in lines {
        line[0] = program(&tree, &line[0]).ok_or_else(|| format!("{} is not there", line[0]))?;
        if value(&text, "Terminal").is_some_and(|value| value == "true") {
            line = in_terminal(&tree, line)?;
        }
        start(&user, folder.as_deref().unwrap_or(&user.home), &line)?;
    }
    Ok(())
}

/// Where the host's file `file` is here: the host names the folder it is in as the kernel mounts
/// it (`share-1a2b:a/b.txt`), and `mounts` (`/proc/self/mountinfo`) says where that is. Anything
/// else stays as it is.
pub fn here(file: &str, mounts: &str) -> String {
    let place = file.split_once(':').and_then(|(name, below)| {
        let known = name == DRIVES || name.starts_with(FOLDER);
        let place = known.then(|| mounted(name, mounts)).flatten()?;
        Some(format!("{}/{below}", place.trim_end_matches('/')))
    });
    place.unwrap_or_else(|| file.to_owned())
}

/// Where the folder that the kernel mounts by `name` is.
fn mounted(name: &str, mounts: &str) -> Option<String> {
    mounts.lines().find_map(|line| {
        let (mount, source) = line.split_once(" - ")?;
        let mut source = source.split(' ');
        if source.next() != Some("hosted") || source.next() != Some(name) {
            return None;
        }
        Some(plain(mount.split(' ').nth(4)?))
    })
}

/// The command that has D-Bus start an app that is only started so.
fn activation(id: &str, targets: &[Target]) -> Result<Vec<String>, String> {
    let name = id.strip_suffix(".desktop").unwrap_or(id);
    let object = format!("/{}", name.replace('.', "/").replace('-', "_"));
    let mut line: Vec<String> = ["busctl", "--user", "call", name, &object]
        .map(str::to_owned)
        .to_vec();
    line.push("org.freedesktop.Application".into());
    if targets.is_empty() {
        line.extend(["Activate", "a{sv}", "0"].map(str::to_owned));
    } else {
        line.extend(["Open", "asa{sv}"].map(str::to_owned));
        line.push(targets.len().to_string());
        line.extend(targets.iter().map(Target::url));
        line.push("0".into());
    }
    Ok(line)
}

fn in_terminal(tree: &dyn Tree, line: Vec<String>) -> Result<Vec<String>, String> {
    let (terminal, before) = TERMINALS
        .iter()
        .find_map(|(name, before)| Some((program(tree, name)?, before)))
        .ok_or("it runs in a terminal, and the distribution has none installed")?;
    let mut all = vec![terminal];
    all.extend(before.iter().map(|word| (*word).to_owned()));
    all.extend(line);
    Ok(all)
}

/// Starts `line` as `user`, in a session of the user's: the user's own systemd and D-Bus run
/// from then on, as they do after a login. What the app leaves running when its first process ends goes
/// on. (systemd has no service with a login's session that says so by `KillMode=process`.)
///
/// The service says itself that it has started ([`session`]). `Type=exec` has systemd find that out by
/// the end of a pipe, which systemd before version 256 leaves open in the process that keeps the login's
/// session: such a service never starts, and is ended after a minute and a half.
fn start(user: &User, folder: &str, line: &[String]) -> Result<(), String> {
    let output = Command::new("systemd-run")
        .args(["--quiet", "--collect", "--property=PAMName=login"])
        .args(["--property=Type=notify", "--property=ExitType=cgroup"])
        .arg(format!("--uid={}", user.uid))
        .arg(format!("--working-directory={folder}"))
        .args(["--", PROGRAM, "start"])
        .args(line)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("systemd-run: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

/// Says to the systemd that listens at `place` that this service has started.
fn say_started(place: &OsStr) -> io::Result<()> {
    let bytes = place.as_bytes();
    let address = match bytes.strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(place)?,
    };
    UnixDatagram::unbound()?.send_to_addr(b"READY=1", &address)?;
    Ok(())
}

/// Becomes the program of `line`, with what the user's session says its programs get (where the
/// windows go, the input method): the session's systemd keeps those values. Right before, it says that the
/// app has started, which whoever opened it waits for.
pub fn session(line: &[std::ffi::OsString]) -> Result<(), String> {
    let (name, arguments) = line.split_first().ok_or("there is no program to start")?;
    let mut command = Command::new(name);
    // The place is this program's to speak at, and not the app's.
    command.args(arguments).env_remove(NOTIFY);
    let said = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .env_remove(NOTIFY)
        .stderr(Stdio::null())
        .output();
    match said {
        Ok(said) if said.status.success() => {
            command.envs(environment(&String::from_utf8_lossy(&said.stdout)));
        }
        _ => eprintln!("dsl-integration: the session does not say its programs' environment"),
    }
    let failed = |why: io::Error| format!("{}: {why}", name.to_string_lossy());
    let program = CString::new(name.as_bytes()).map_err(|why| failed(why.into()))?;
    // SAFETY: a NUL-terminated path.
    if unsafe { libc::access(program.as_ptr(), libc::X_OK) } != 0 {
        // Said before it counts as started, so whoever opened it hears of it.
        return Err(failed(io::Error::last_os_error()));
    }
    if let Some(place) = std::env::var_os(NOTIFY) {
        say_started(&place).map_err(|why| format!("systemd is not told: {why}"))?;
    }
    Err(failed(command.exec()))
}

/// The names and values of `systemctl show-environment`: one on each line, a value that a shell
/// would read otherwise as `$'...'`.
fn environment(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            let quoted = value.strip_prefix("$'").and_then(|v| v.strip_suffix('\''));
            Some((name.to_owned(), quoted.map_or(value.to_owned(), unquote)))
        })
        .collect()
}

fn unquote(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => bytes.push(b'\n'),
            Some('t') => bytes.push(b'\t'),
            Some('r') => bytes.push(b'\r'),
            Some('x') => {
                let digits: String = chars.by_ref().take(2).collect();
                bytes.extend(u8::from_str_radix(&digits, 16));
            }
            Some(other) => bytes.extend_from_slice(other.encode_utf8(&mut [0; 4]).as_bytes()),
            None => {}
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Serves the distribution's files to the host over `link` as its default user `user`, so its
/// kernel says what the host's user may do. Ends when nothing of them is open on the host.
fn files(link: OwnedFd, user: &str) -> Result<(), String> {
    let tree = Root::open(Path::new("/")).map_err(|error| error.to_string())?;
    let user = user::find(&tree, user);
    become_user(&user).map_err(|error| format!("becoming {}: {error}", user.name))?;
    let places = Places {
        root: "/".into(),
        instead: Vec::new(),
    };
    serve(host_link::LinkSocket::from(link), places).map_err(|error| error.to_string())
}

fn become_user(user: &User) -> io::Result<()> {
    let name = std::ffi::CString::new(user.name.as_str())?;
    // SAFETY: a NUL-terminated name; this program has one thread here.
    let done = unsafe {
        libc::initgroups(name.as_ptr(), user.gid as _) == 0
            && libc::setgid(user.gid) == 0
            && libc::setuid(user.uid) == 0
    };
    if done {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::fake::Files;

    #[test]
    fn lfr5_an_app_says_that_it_has_started_where_systemd_listens() {
        let name = format!("dsl-notify-{}", std::process::id());
        let path = std::env::temp_dir().join(&name);
        let _ = std::fs::remove_file(&path);
        let places = [
            (
                UnixDatagram::bind(&path).unwrap(),
                path.clone().into_os_string(),
            ),
            (
                UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name).unwrap()).unwrap(),
                format!("@{name}").into(),
            ),
        ];
        for (systemd, place) in places {
            say_started(&place).unwrap();
            let mut said = [0; 32];
            let length = systemd.recv(&mut said).unwrap();
            assert_eq!(&said[..length], b"READY=1");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn lfr5_a_program_that_cannot_run_is_said_before_the_app_counts_as_started() {
        let why = session(&["/nowhere/app".into()]).unwrap_err();
        assert!(why.starts_with("/nowhere/app: "), "{why}");
    }

    #[test]
    fn lfr5_the_sessions_environment_is_read_as_systemctl_writes_it() {
        assert_eq!(
            environment("WAYLAND_DISPLAY=wayland-0\nNAME=$'two words\\t\\xed\\x95\\x9c'\nodd\n"),
            [
                ("WAYLAND_DISPLAY".to_owned(), "wayland-0".to_owned()),
                ("NAME".to_owned(), "two words\t한".to_owned())
            ]
        );
    }

    #[test]
    fn lfr5_a_file_of_the_hosts_is_opened_where_the_distribution_has_it() {
        let mounts = "36 25 0:31 / /home/me/My\\040work rw,nosuid - hosted share-1 rw\n\
                      37 25 0:32 / /mnt rw,nosuid shared:1 - hosted drives rw\n";
        assert_eq!(
            here("share-1:a/b c.txt", mounts),
            "/home/me/My work/a/b c.txt"
        );
        assert_eq!(here("drives:c/x", mounts), "/mnt/c/x");
        assert_eq!(here("mailto:a", mounts), "mailto:a");
    }

    #[test]
    fn lfr5_an_app_that_dbus_starts_is_given_its_files() {
        let line = activation("org.x.Text-Editor.desktop", &[Target::File("/a b".into())]);
        assert_eq!(
            line.unwrap()[3..],
            [
                "org.x.Text-Editor",
                "/org/x/Text_Editor",
                "org.freedesktop.Application",
                "Open",
                "asa{sv}",
                "1",
                "file:///a%20b",
                "0"
            ]
        );
    }

    #[test]
    fn lfr5_an_app_for_a_terminal_opens_in_the_one_that_is_installed() {
        let line = vec!["/usr/bin/top".to_owned()];
        assert!(in_terminal(&Files::default(), line.clone()).is_err());
        let files = Files::default().with("/usr/bin/konsole", "");
        assert_eq!(
            in_terminal(&files, line).unwrap(),
            ["/usr/bin/konsole", "-e", "/usr/bin/top"]
        );
    }
}
