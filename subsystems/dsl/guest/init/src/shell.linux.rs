//! A shell in a distribution for the host's terminal.
//!
//! The service asks for it over the first program's connection. A process of its own then opens a
//! connection for this shell alone (`/dev/host-dsl-shell`), enters the distribution and carries
//! the bytes until the shell ends or the host's side leaves: the first process never waits for a
//! shell, and one that writes faster than its terminal takes holds up nothing else.
//!
//! What the shell is like is as `wsl.exe` has it: the user's login shell when no command is given,
//! and otherwise the same shell run for that command, in the folder the host names. The user is the
//! one the host names, with the groups the distribution has them in.
//!
//! It is no login that systemd knows of: that would start the user's own systemd, D-Bus and all they
//! bring for a shell that may need none of it. Its programs find all of that at the places
//! [`dsl_integration::session`] has for it, where it starts as the first one connects. The variables that
//! lead there are set before the shell reads the user's profile, so what the user sets there wins.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use dsl_base_protocol::types::{OpenShell, ShellOpened, Variable};
use dsl_base_protocol::{Body, SHELL_LINK};
use dsl_integration::open::here;
use dsl_integration::session::prepare::{prepare, variables};
use dsl_integration::user::{self, User};
use dsl_run_protocol::PATHS;
use dsx_protocol::host_api::types::{self, envelope};
use dsx_protocol::SHELL_INPUT_WINDOW;
use dsx_shell::{Said, NOT_STARTED};
use dsx_transport::{host_link, Connection, TransportError};

use crate::sys::{self, fail};

const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/usr/games:\
                    /usr/local/games";

/// Starts the process that runs the shell the service asked for, in the distribution whose first
/// process is `systemd`, and gives its number. It ends with an error only when it could not reach
/// the host; everything else that fails it tells the host itself.
pub fn open(
    asked: &OpenShell,
    systemd: libc::pid_t,
    signals: &sys::Signals,
) -> io::Result<libc::pid_t> {
    let pid = sys::fork()?;
    if pid != 0 {
        return Ok(pid);
    }
    signals.restore();
    // The connections of the first process are not this one's.
    sys::close_all();
    let done = reach(asked.shell).and_then(|mut host| {
        // Nothing below comes back but an error: the process ends with the shell.
        let why = enter(systemd).and_then(|()| run(&mut *host, asked)).err();
        let why = why.map(|why| format!("the shell did not start: {why}"));
        send(
            |frame| host.send(frame),
            exited(NOT_STARTED, why.unwrap_or_default()),
        )?;
        // The host closes the connection once it has all of it.
        while !matches!(host.recv(None), Err(why) if why != TransportError::Timeout) {}
        Ok(())
    });
    if let Err(why) = &done {
        sys::say(&format!("dsl-init: a shell: {why}"));
    }
    std::process::exit(i32::from(done.is_err()));
}

/// The connection of the shell `number`.
fn reach(number: u64) -> io::Result<Box<dyn Connection>> {
    let link = host_link::link(SHELL_LINK)?.ok_or(io::ErrorKind::NotFound)?;
    let mut host = host_link::framed(link);
    let opened = Body::ShellOpened(ShellOpened { shell: number });
    dsl_base_protocol::send(&mut *host, opened).map_err(io::Error::other)?;
    Ok(host)
}

/// Makes this process one of the distribution whose first process is `systemd`.
fn enter(systemd: libc::pid_t) -> io::Result<()> {
    // Its group of processes, so that the distribution's limits hold for the shell too.
    let group = fs::read_to_string(format!("/proc/{systemd}/cgroup"))?;
    let group = group
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| io::Error::other("the distribution has no group of processes"))?;
    fs::write(format!("/sys/fs/cgroup{group}/cgroup.procs"), "0")?;
    let kinds = libc::CLONE_NEWNS
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWCGROUP;
    let process = sys::open_process(systemd)?;
    // SAFETY: an open descriptor of a process, whose namespaces of these kinds this one enters.
    if unsafe { libc::setns(process.as_raw_fd(), kinds) } != 0 {
        return Err(fail("entering the distribution"));
    }
    // A process has its number for good, so the distribution's process is a child of this one.
    match sys::fork()? {
        0 => std::env::set_current_dir("/"),
        _ => std::process::exit(0),
    }
}

/// Runs the shell to its end, or until the host's side leaves.
fn run(host: &mut dyn Connection, asked: &OpenShell) -> io::Result<()> {
    let users = fs::read_to_string("/etc/passwd")?;
    let (account, not_them) = Account::asked(&users, asked)?;
    let groups = fs::read_to_string("/etc/group").unwrap_or_default();
    let ids = Ids {
        uid: account.0.uid,
        gid: account.0.gid,
        groups: groups_of(&groups, &account.0.name, account.0.gid),
    };
    // The distribution's mounts, where the folders of the host have their places.
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let (folder, not_there) = account.folder(asked, &mounts)?;
    for why in [not_them, not_there].into_iter().flatten() {
        let end = if asked.pty { "\r\n" } else { "\n" };
        let data = format!("dsl: {why}{end}").into_bytes();
        let said = types::ShellOutput { data, stderr: true };
        send(|frame| host.send(frame), envelope::Body::ShellOutput(said))?;
    }
    let terminal = (asked.pty).then(|| (cells(asked.rows), cells(asked.cols)));
    let mut command = account.command(asked, language(), &folder);
    if let Err(why) = prepare(&account.0, false) {
        eprintln!("dsl-init: a shell's programs have no session: {why}");
    }
    command.envs(variables(Path::new("/"), &account.0));
    command.envs(passed(&asked.variables, &mounts));
    // SAFETY: it makes system calls alone, and takes no memory.
    unsafe { command.pre_exec(move || ids.take()) };
    carry(host, command, terminal)?;
    std::process::exit(0);
}

fn cells(count: u32) -> u16 {
    u16::try_from(count).unwrap_or(u16::MAX)
}

/// Runs `command` with a terminal of this many rows and columns, or on pipes, and carries its
/// bytes until the host's side leaves. That is seen at once: nothing here waits for a shell that
/// takes no input. The host sends at most [`SHELL_INPUT_WINDOW`] bytes that the shell has not
/// taken, and is told how many it took.
fn carry(
    host: &mut dyn Connection,
    command: Command,
    terminal: Option<(u16, u16)>,
) -> io::Result<()> {
    let sender = host
        .try_clone_sender()
        .ok_or_else(|| io::Error::other("the connection cannot send while it receives"))?;
    let sender = Mutex::new(sender);
    let say = move |said| {
        let body = match said {
            Said::Output { data, stderr } => {
                envelope::Body::ShellOutput(types::ShellOutput { data, stderr })
            }
            Said::Taken(count) => envelope::Body::ShellInputTaken(types::ShellInputTaken {
                count: count as u32,
            }),
            Said::Exited(code) => exited(code, String::new()),
        };
        let mut sender = sender.lock().unwrap_or_else(PoisonError::into_inner);
        send(|frame| sender.send(frame), body)
    };
    let mut shell = dsx_shell::start(command, terminal, SHELL_INPUT_WINDOW, say)?;
    loop {
        let frame = match host.recv(None) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => continue,
            Err(TransportError::Closed) => break,
            Err(why) => {
                eprintln!("dsl-init: a shell lost the host's side: {why}");
                break;
            }
        };
        match dsx_protocol::host_api::decode(&frame).map(|envelope| envelope.body) {
            Ok(Some(envelope::Body::ShellInput(input))) => {
                if let Err(why) = shell.write(&input.data) {
                    eprintln!("dsl-init: a shell is hung up: {why}");
                    break;
                }
            }
            Ok(Some(envelope::Body::ShellInputEnd(_))) => shell.end_input(),
            // One that ended meanwhile has no size.
            Ok(Some(envelope::Body::ShellResize(size))) => {
                let _ = shell.resize(cells(size.rows), cells(size.cols));
            }
            _ => {}
        }
    }
    // The host's side left: after the shell's end, or its terminal was closed.
    shell.hang_up();
    Ok(())
}

fn exited(exit_code: i32, error: String) -> envelope::Body {
    envelope::Body::ShellExited(types::ShellExited { exit_code, error })
}

fn send(
    mut to: impl FnMut(&[u8]) -> Result<(), TransportError>,
    body: envelope::Body,
) -> io::Result<()> {
    let envelope = types::Envelope { body: Some(body) };
    to(&dsx_protocol::host_api::encode(&envelope)).map_err(io::Error::other)
}

/// A user of the distribution, and what a shell of theirs is like.
#[derive(Debug, PartialEq, Eq)]
struct Account(User);

impl Account {
    /// The user the host asked for, or root with why it is not them, when that will do.
    fn asked(users: &str, asked: &OpenShell) -> io::Result<(Account, Option<String>)> {
        if let Some(user) = user::named(users, &asked.user) {
            return Ok((Account(user), None));
        }
        let why = format!("the distribution has no user {}", asked.user);
        if !asked.user_or_root {
            return Err(io::Error::other(why));
        }
        let user = user::or_root(users, &asked.user);
        let why = format!("the shell is {}'s: {why}", user.name);
        Ok((Account(user), Some(why)))
    }

    /// The folder the shell starts in, and why it is the home instead of the one asked for. An
    /// error when that one is not there and no other will do.
    fn folder(&self, asked: &OpenShell, mounts: &str) -> io::Result<(String, Option<String>)> {
        let home = self.0.home.trim_end_matches('/');
        let named = match asked.folder.as_str() {
            "" | "~" => return Ok((self.home_or_root().to_owned(), None)),
            folder => match folder.strip_prefix("~/") {
                Some(below) => format!("{home}/{below}"),
                None => here(folder, mounts),
            },
        };
        if Path::new(&named).is_dir() {
            return Ok((named, None));
        }
        let why = format!("the distribution has no folder {named}");
        if !asked.folder_or_home {
            return Err(io::Error::other(why));
        }
        let why = format!("the shell opens in your home folder: {why}");
        Ok((self.home_or_root().to_owned(), Some(why)))
    }

    fn home_or_root(&self) -> &str {
        if Path::new(&self.0.home).is_dir() {
            &self.0.home
        } else {
            "/"
        }
    }

    /// The user's login shell, or what was asked for, in `folder`.
    fn command(&self, asked: &OpenShell, language: Option<String>, folder: &str) -> Command {
        let mut command = if asked.command.is_empty() {
            let mut shell = Command::new(&self.0.shell);
            let name = self.0.shell.rsplit('/').next().unwrap_or(&self.0.shell);
            // By this name a shell knows that it is a login shell.
            shell.arg0(format!("-{name}"));
            shell
        } else {
            let mut shell = Command::new(&self.0.shell);
            shell.args(["-c", &asked.command]);
            shell
        };
        command
            .env_clear()
            .env("PATH", path(&fs::read_to_string(PATHS).unwrap_or_default()))
            .env("HOME", &self.0.home)
            .env("USER", &self.0.name)
            .env("LOGNAME", &self.0.name)
            .env("SHELL", &self.0.shell)
            .env("TERM", "xterm-256color")
            .envs(language.map(|language| ("LANG", language)))
            .envs(crate::cuda::environment());
        command.current_dir(folder);
        command
    }
}

/// The variables that the host's user chose to pass, with the paths they name as this distribution has them. A folder
/// that it does not have any more is left out.
fn passed<'a>(
    chosen: &'a [Variable],
    mounts: &'a str,
) -> impl Iterator<Item = (&'a str, String)> + 'a {
    let is_name = |name: &str| !name.is_empty() && !name.contains(['=', '\0']);
    let chosen = chosen.iter().filter(move |one| is_name(&one.name));
    chosen.filter_map(|one| {
        let paths = one.places.iter().map(|place| here(place, mounts));
        let paths: Vec<String> = paths.filter(|path| path.starts_with('/')).collect();
        let value = match (one.places.is_empty(), paths.is_empty()) {
            (true, _) => one.value.clone(),
            (false, true) => return None,
            (false, false) => paths.join(":"),
        };
        (!value.contains('\0')).then_some((one.name.as_str(), value))
    })
}

/// The distribution's own folders of programs first, and then `hosts`, those of the host's.
fn path(hosts: &str) -> String {
    match hosts.trim_end_matches('\n') {
        "" => PATH.to_owned(),
        hosts => format!("{PATH}:{hosts}"),
    }
}

/// The groups that `groups`, the distribution's `/etc/group`, has the user `name` in, with the
/// user's own first.
fn groups_of(groups: &str, name: &str, own: libc::gid_t) -> Vec<libc::gid_t> {
    let others = groups.lines().filter_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        let [_, _, gid, members] = fields[..] else {
            return None;
        };
        let gid: libc::gid_t = gid.parse().ok()?;
        let has = members.split(',').any(|member| member.trim() == name);
        (has && gid != own).then_some(gid)
    });
    [own].into_iter().chain(others).collect()
}

/// Whom the kernel takes the shell for.
struct Ids {
    uid: libc::uid_t,
    gid: libc::gid_t,
    groups: Vec<libc::gid_t>,
}

impl Ids {
    /// Makes the calling process, a child before it runs the shell, the user's. The kernel is
    /// asked itself: a C library does this for every thread of a process, and this one has none.
    fn take(&self) -> io::Result<()> {
        // SAFETY: plain values, and a list of this length that outlives the call.
        unsafe {
            for fd in 0..3 {
                // The user's own terminal or pipes, which their programs may open by name. Where
                // the kernel has no owner for one, that is all that is missing.
                libc::fchown(fd, self.uid, self.gid);
            }
            let list = (self.groups.len(), self.groups.as_ptr());
            if libc::syscall(libc::SYS_setgroups, list.0, list.1) != 0
                || libc::syscall(libc::SYS_setgid, self.gid) != 0
                || libc::syscall(libc::SYS_setuid, self.uid) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

/// The language the distribution is set to.
fn language() -> Option<String> {
    ["/etc/default/locale", "/etc/locale.conf"]
        .into_iter()
        .filter_map(|file| fs::read_to_string(file).ok())
        .find_map(|text| language_in(&text))
}

fn language_in(settings: &str) -> Option<String> {
    let value = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("LANG="))?;
    let value = value.trim().trim_matches(['"', '\'']);
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::thread::JoinHandle;

    use dsl_host_core::shells::pass;
    use dsx_process::console::TerminalInput;
    use dsx_process::shell_client::{ShellReply, ShellStream};

    use super::*;

    /// More than anything between a command line and a program holds.
    const MUCH: usize = 64 * SHELL_INPUT_WINDOW;

    /// The service and the guest's process of one shell, each until it has left.
    struct Passing {
        service: JoinHandle<Result<(), TransportError>>,
        guest: JoinHandle<io::Result<()>>,
    }

    impl Passing {
        fn ends(self) {
            self.service.join().unwrap().unwrap();
            self.guest.join().unwrap().unwrap();
        }
    }

    /// `script` in a shell, from a command line through the service to the guest.
    fn attach(script: &str, pty: bool) -> (ShellStream, Passing) {
        let (program, service) = UnixStream::pair().unwrap();
        let (host, guest) = UnixStream::pair().unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let passing = Passing {
            service: std::thread::spawn(move || {
                pass(
                    host_link::framed(service.into()),
                    host_link::framed(host.into()),
                )
            }),
            guest: std::thread::spawn(move || {
                let terminal = pty.then_some((24, 80));
                carry(&mut *host_link::framed(guest.into()), command, terminal)
            }),
        };
        (ShellStream::new(host_link::framed(program.into())), passing)
    }

    /// All a shell writes until `what` is in it.
    fn until(shell: &mut ShellStream, what: &str) -> String {
        let mut wrote = String::new();
        while !wrote.contains(what) {
            match shell.reply().unwrap() {
                ShellReply::Output { data, .. } => wrote.push_str(&String::from_utf8_lossy(&data)),
                end => panic!("the shell ended with {end:?} after {wrote:?}"),
            }
        }
        wrote
    }

    /// The process whose number is the first line of `wrote`.
    fn process(wrote: &str) -> OwnedFd {
        let number: libc::pid_t = wrote.lines().next().unwrap().trim().parse().unwrap();
        // SAFETY: takes no pointer and gives a new descriptor.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, number, 0) };
        assert!(fd >= 0, "{}", io::Error::last_os_error());
        // SAFETY: just made, and nobody else has it.
        unsafe { OwnedFd::from_raw_fd(fd as i32) }
    }

    /// Sleeps until the process has ended.
    fn ends(process: &OwnedFd) {
        let mut wait = libc::pollfd {
            fd: process.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut wait, 1, 20_000) };
        assert_eq!(ready, 1, "the guest's command still runs");
    }

    #[test]
    fn l_fr6_a_command_line_that_is_killed_ends_a_command_that_reads_nothing() {
        for pty in [false, true] {
            let (mut shell, passing) = attach("echo $$; exec sleep 1000", pty);
            let process = process(&until(&mut shell, "\n"));
            shell.input().unwrap().write(&vec![b'\n'; MUCH]).unwrap();
            drop(shell);
            ends(&process);
            passing.ends();
        }
    }

    #[test]
    fn l_fr6_a_file_larger_than_every_window_comes_through_cat_byte_for_byte() {
        let (mut shell, passing) = attach("exec cat", false);
        let file: Vec<u8> = (0..MUCH as u32 + 5)
            .map(|at| (at ^ (at >> 9)) as u8)
            .collect();
        let input = shell.input().unwrap();
        let sent = file.clone();
        let reads = std::thread::spawn(move || {
            let mut left = &sent[..];
            while !left.is_empty() {
                // As the command line reads its standard input: what there is room for.
                let part = input.room().unwrap().min(left.len());
                input.write(&left[..part]).unwrap();
                left = &left[part..];
            }
            input.end().unwrap();
        });
        let mut came = Vec::new();
        let end = loop {
            match shell.reply().unwrap() {
                ShellReply::Output { data, .. } => came.extend(data),
                end => break end,
            }
        };
        reads.join().unwrap();
        assert!(matches!(end, ShellReply::Exited { code: 0, .. }), "{end:?}");
        assert!(came == file, "{} bytes of {}", came.len(), file.len());
        drop(shell);
        passing.ends();
    }

    #[test]
    fn l_fr6_a_size_reaches_a_command_that_reads_nothing_while_input_waits() {
        let script = "stty raw -echo; trap 'stty size; exit 5' WINCH; echo ready; \
                      while :; do sleep 0.1; done";
        let (mut shell, passing) = attach(script, true);
        until(&mut shell, "ready");
        let input = shell.input().unwrap();
        input.write(&vec![b'a'; MUCH]).unwrap();
        input.resize(50, 132).unwrap();
        until(&mut shell, "50 132");
        let end = shell.reply().unwrap();
        assert!(matches!(end, ShellReply::Exited { code: 5, .. }), "{end:?}");
        drop(shell);
        passing.ends();
    }

    #[test]
    fn l_fr6_the_user_is_as_the_distribution_has_them() {
        let users = "daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
                     root:x:0:0:root:/root:/bin/bash\nbare:x:7:7:::\n";
        let root = user::named(users, "root").unwrap();
        let has = |user: &User| (user.home.clone(), user.shell.clone());
        assert_eq!(has(&root), ("/root".into(), "/bin/bash".into()));
        let bare = user::named(users, "bare").unwrap();
        assert_eq!(has(&bare), ("/".into(), "/bin/sh".into()));
        assert_eq!((bare.uid, bare.gid), (7, 7));
        assert_eq!(user::named(users, "nobody"), None);
    }

    #[test]
    fn l_fr25_a_shell_has_the_variables_that_were_passed_with_its_own_paths() {
        let mounts = "36 25 0:31 / /home/me/My\\040work rw - hosted share-1 rw\n";
        let of = |name: &str, value: &str, places: &[&str]| Variable {
            name: name.into(),
            value: value.into(),
            places: places.iter().map(|place| (*place).to_owned()).collect(),
        };
        let chosen = [
            of("PLAIN", "x", &[]),
            of("DIR", r"C:\x", &["/mnt/c/x"]),
            of("LIST", "", &["share-1:a", "share-2:b", "/mnt/c/x"]),
            of("GONE", "", &["share-2:b"]),
            of("A=B", "x", &[]),
        ];
        let passed: Vec<_> = passed(&chosen, mounts).collect();
        let is = [
            ("PLAIN", "x"),
            ("DIR", "/mnt/c/x"),
            ("LIST", "/home/me/My work/a:/mnt/c/x"),
        ];
        assert_eq!(passed, is.map(|(name, value)| (name, value.to_owned())));
    }

    #[test]
    fn l_fr11_a_user_has_their_groups_and_one_who_is_gone_is_said() {
        let users = "root:x:0:0:root:/root:/bin/bash\nana:x:1000:1000::/home/ana:/bin/zsh\n";
        let groups = "root:x:0:\nsudo:x:27:bo,ana\nana:x:1000:ana\nvideo:x:44:anna\nodd:x:y:ana\n";
        assert_eq!(groups_of(groups, "ana", 1000), [1000, 27]);
        assert_eq!(groups_of("", "root", 0), [0]);
        let mut asked = OpenShell {
            user: "ana".into(),
            ..OpenShell::default()
        };
        let (ana, why) = Account::asked(users, &asked).unwrap();
        assert_eq!((ana.0.name.as_str(), why), ("ana", None));
        assert_eq!(ana.0.shell, "/bin/zsh");
        asked.user = "gone".into();
        assert!(Account::asked(users, &asked).is_err());
        asked.user_or_root = true;
        let (root, why) = Account::asked(users, &asked).unwrap();
        assert_eq!(root.0.uid, 0);
        assert!(why.unwrap().contains("no user gone"));
    }

    /// Root, whose home is `/`.
    fn root() -> Account {
        Account(user::named("root:x:0:0::/:/bin/sh", "root").unwrap())
    }

    #[test]
    fn l_fr6_a_shell_with_no_command_is_the_users_login_shell() {
        let root = root();
        let mut asked = OpenShell::default();
        let command = root.command(&asked, Some("C.UTF-8".into()), "/");
        assert_eq!(command.get_program(), "/bin/sh");
        assert_eq!(command.get_args().count(), 0);
        asked.command = "printf '%s %s' \"$HOME\" \"$USER\"".into();
        let said = root.command(&asked, None, "/").output().unwrap();
        assert_eq!(said.stdout, b"/ root");
    }

    #[test]
    fn lfr12_the_shell_starts_in_the_folder_it_is_told() {
        let root = root();
        let mut asked = OpenShell::default();
        let mounts = "36 25 0:31 / /usr rw - hosted share-1 rw\n";
        let at = |asked: &OpenShell| root.folder(asked, mounts).map(|(folder, _)| folder);
        for (told, there) in [
            ("", "/"),
            ("~", "/"),
            ("~/usr", "/usr"),
            ("/usr/bin", "/usr/bin"),
            ("share-1:bin", "/usr/bin"),
        ] {
            asked.folder = told.into();
            assert_eq!(at(&asked).unwrap(), there, "{told:?}");
        }
        asked.folder = "/no/such/folder".into();
        assert!(at(&asked).is_err());
        asked.folder_or_home = true;
        let (folder, why) = root.folder(&asked, mounts).unwrap();
        assert_eq!(folder, "/");
        assert!(why.unwrap().contains("/no/such/folder"));
    }

    #[test]
    fn l_fr18_the_hosts_path_comes_after_the_distributions() {
        assert_eq!(path("\n"), PATH);
        assert_eq!(path(""), PATH);
        assert_eq!(
            path("/mnt/c/a:/mnt/c/b c\n"),
            format!("{PATH}:/mnt/c/a:/mnt/c/b c")
        );
    }

    #[test]
    fn l_fr6_the_language_is_the_distributions() {
        assert_eq!(
            language_in("# set\nLANG=\"ko_KR.UTF-8\"\n").as_deref(),
            Some("ko_KR.UTF-8")
        );
        assert_eq!(language_in("LC_TIME=C\n"), None);
    }
}
