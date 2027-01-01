//! `dsl`: DSL's command.
//!
//! ```text
//! dsl list                 the installed distributions, and the ones that can be added
//! dsl install [<id>]       adds a distribution, or the default one
//! dsl install --json [<id>]
//!                          says how much of the download has come as lines of JSON, and stops when
//!                          its input ends. What has come is kept for the next try
//! dsl install --from-file <file> [<id>|<name>]
//!                          adds it from its publisher's image, which was downloaded already, or a
//!                          distribution of a `.wsl` file, under that name or the one the file says
//! dsl install --location <folder> [<id>]
//!                          keeps it in that folder, a new or an empty one, on any drive
//! dsl desktop <id>         the desktops that can be added to a distribution, and those it has. They share
//!                          its kernel, and each app has a window of its own as before
//! dsl desktop <id> add [--location <folder>] <name>
//!                          adds one, and says first whether the programs that are installed are in it. One
//!                          that they are not in is a system of its own, which `dsl shell -d`, `dsl start`
//!                          and the other commands know as `<id>+<name>`
//! dsl desktop <id> remove <name>
//!                          takes it away. The distribution and its other desktops stay as they are
//! dsl remove <id>          removes a distribution, its desktops and its disks, the default one too. As for a
//!                          move, one that runs is shut down for it, and the others go on
//! dsl export <id> <file>|- [--gzip|--xz] [--stop]
//!                          writes all of its files to a tarball, or to this program's output. One that
//!                          runs is shut down for it only once you said so, here or with `--stop`
//! dsl import [--location <folder>] <name> <file>|-
//!                          makes a distribution of such a tarball, or of one that WSL exported
//! dsl move <id> <folder>   takes a distribution to another folder or drive
//! dsl limit <id> [<size>|none]
//!                          shows or sets the most that its files may take, such as 50GB
//! dsl start [<id>]         starts a distribution, or the default one, and ends once it is up
//! dsl stop [<id>] [--force]
//!                          shuts one down, or the default one, and ends once it is off; the
//!                          others go on. With `--force` nothing in it is asked to end first
//! dsl stop --all [--force] shuts every distribution down, and ends once DSL is gone
//! dsl status [<id>] [--json]
//!                          how DSL and each distribution, or that one, are: on or off, the default
//!                          one (`*`), its user, the memory and the disk it takes. It starts nothing
//! dsl set-default <id>     makes that one the default: the one that is opened when none is named
//! dsl set-default-user <id> <user>
//!                          whose shells and apps open in that distribution
//! dsl add-user <id> <user> makes a user in a distribution and asks for their password there
//! dsl first-user <id>      runs what the distribution's publisher makes its first user with, as the first
//!                          shell in it does by itself
//! dsl set-up-user <id>     opens a terminal window that asks for the distribution's default user
//! dsl set-up-user <id> <user>
//!                          makes that user the first default one, with the password that is the first
//!                          line of this program's input; does nothing when there is a default user
//! dsl open-terminal <id>   opens a terminal window with a shell in that distribution
//! dsl guided [<id>]        has the settings app not open the first settings of that distribution, or of
//!                          DSL itself, by itself again
//! dsl option <id> [<name> [<value>|--reset]]
//!                          the settings of a distribution, or changes one. They hold from its
//!                          next start on, and count before those of its `/etc/wsl.conf`
//! dsl shell                opens a shell in the default distribution, starting it when it is off.
//!                          It starts in the current folder as the distribution has it, and in
//!                          the home folder, saying why, when the distribution does not see it.
//!                          The first one in a distribution asks for its default user's name and
//!                          password, and the shell is that user's. A command before that is root's
//! dsl shell -d <id> -u <user> ...
//!                          in that distribution, or as that user of it, with the words below
//! dsl shell -- <command> [<argument>...]
//!                          has the shell there run one command, and ends with its exit code
//! dsl shell --cd <folder> [-- <command>...]
//!                          starts in that folder, of the host or of the distribution; `~` is
//!                          the user's home there. No shell opens when it is not there. An entry
//!                          of the start menu or of a terminal's profiles opens `--cd ~`.
//!                          On Linux and macOS a path that begins with `/` is the
//!                          distribution's, unless it is in the host user's home, in a shared
//!                          folder or on a drive other than the one at `/`; a relative path is
//!                          always the host's
//! dsl ssh <id>             what SSH's client runs for the name `<id>.dsl`, which an editor or an IDE that
//!                          knows SSH opens a distribution by: its SSH server, over this program's input
//!                          and output. No port is open, and the server ends with the connection
//! dsl share <id>           the host's folders and drives a distribution sees
//! dsl share <id> <what> on|off
//!                          turns one on or off: `drives`, a standard folder (`Documents`), or
//!                          the whole path of a folder; at once when DSL runs. What a program has
//!                          open in a folder that is turned off gives it an error from then on
//! dsl port <id>            the ports of a distribution the host's programs reach at `localhost`
//! dsl port <id> <port>[/tcp|/udp] on|off [<host port>]
//!                          opens or closes one at once, and keeps it so; with another number,
//!                          that is the one it has on the host. A number alone is a port of TCP
//! dsl mount <disk> [-d <id>] [--partition <number>] [--type <file system>] [--options <options>]
//!           [--name <name>]
//!                          has a distribution read and write a disk that this computer may not: a disk
//!                          of its own by its name (`\\.\PHYSICALDRIVE1`, `/dev/sdb`, `/dev/disk4`), for
//!                          which it asks for an administrator's consent, or the file of an image (raw,
//!                          VHD or VHDX). It is at `/media/<name>` there. Nothing else can use it until it
//!                          is unmounted or the distribution is off. The options are those of `mount -o`
//! dsl mount <disk> [-d <id>] --bare
//!                          only has the disk in the distribution's `/dev`, and mounts nothing of it
//! dsl unmount [<disk>]     takes it away, or every one, once all that was written is on it
//! dsl features <id> [list] [--all] [--json]
//!                          the packages of a distribution that comes as it is used: how much of the
//!                          disk each takes, how much comes back without it, and when it was used
//! dsl features <id> add <name>...
//!                          gets all of them and what they need, and keeps them until they are removed
//! dsl features <id> remove <name>...|--unchosen
//!                          has the disk have their room back, or that of all that nobody chose. They
//!                          stay installed there, and come again when a program reads them
//! dsl features <id> after [<days> <days>|never]
//!                          after how many days without a use goes what was used on one day, and
//!                          what was used on several. What the user chose never does
//! dsl cuda-packages [--json]
//!                          NVIDIA's libraries that were fetched because a program needed them, and how
//!                          much of the disk each takes
//! dsl cuda-packages remove <name> <version>|--all
//!                          has the disk have their room back. The next program that needs one has it
//!                          fetched again
//! dsl update               installs the newest DSL. Distributions that run are shut down only once
//!                          you said so, here or with `--stop`
//! dsl update --check       only says whether there is a newer one; with `--json`, as JSON
//! dsl --version            which DSL, kernel and distributions are installed
//! dsl settings             opens the settings app
//! dsl settings --json [--watch]
//!                          what that app shows, as one line of JSON; with `--watch` another one
//!                          at each change, until this program's input ends
//! ```
//!
//! `dsl --state <folder> ...` uses another folder than the user's own for DSL's state, for tests.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};

use dsl_host_core::commands::{self, ShellWords};
use dsl_host_core::distros::{self, Processor};
use dsl_host_core::integration::shares::{Chosen, ALL_DRIVES};
use dsl_host_core::integration::{self, opener};
use dsl_host_core::running::Running;
use dsl_host_core::starting::Service;
use dsl_host_core::systems::desktop_of;
use dsl_host_core::{
    choosing, cuda_packages, desktops, disks, features, file_commands, first_user, install, layout,
    places, ports, settings, update, versions,
};
use dsx_api::guest_ports::Port;
use dsx_files::file_share::FOLDERS;
use dsx_files::lock::Lock;
use dsx_process::terminal::NOT_STARTED;
use dsx_protocol::host_api::types::SetGuestPort;

/// Where this host's build of the settings app is, below the folder of this program.
#[cfg(windows)]
const SETTINGS_APP: &str = r"settings\DsxSettings.exe";
#[cfg(target_os = "linux")]
const SETTINGS_APP: &str = "dsx-settings";
#[cfg(target_os = "macos")]
const SETTINGS_APP: &str = "DSX Settings.app/Contents/MacOS/DsxSettings";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let (named, words) = match words.as_slice() {
        ["--state", folder, rest @ ..] => (Some(PathBuf::from(folder)), rest),
        words => (None, words),
    };
    let is_named = named.is_some();
    let result = match (named.or_else(places::state), words) {
        (None, _) => Err("this user has no folder for DSL's state".to_owned()),
        (Some(state), ["list"]) => list(&state),
        (Some(state), ["remove", id]) => install::remove(&state, id),
        (Some(state), ["start"]) => commands::start(&state, None),
        (Some(state), ["start", id]) => commands::start(&state, Some(id)),
        (Some(state), ["stop", "--all"]) => stop(&state),
        (Some(state), ["stop", "--all", "--force"]) => {
            commands::stop_all_by_force(&state).and_then(|()| stop(&state))
        }
        (Some(state), ["stop"]) => commands::stop(&state, None, false),
        (Some(state), ["stop", "--force"]) => commands::stop(&state, None, true),
        (Some(state), ["stop", id]) => commands::stop(&state, Some(id), false),
        (Some(state), ["stop", id, "--force"]) => commands::stop(&state, Some(id), true),
        (Some(state), ["status"]) => say(commands::status(&state, None, false)),
        (Some(state), ["status", "--json"]) => say(commands::status(&state, None, true)),
        (Some(state), ["status", id]) => say(commands::status(&state, Some(id), false)),
        (Some(state), ["status", id, "--json"]) => say(commands::status(&state, Some(id), true)),
        (Some(state), ["set-default", id]) => choosing::set_default(&state, id),
        (Some(state), ["set-default-user", id, user]) => {
            commands::set_default_user(&state, id, user)
        }
        (Some(state), ["add-user", id, user]) => {
            return ended(commands::add_user(&state, id, user));
        }
        (Some(state), ["first-user", id]) => {
            return ended(first_user::run_publishers(&state, id));
        }
        (Some(state), ["set-up-user", id]) => commands::open_terminal(&state, id),
        (Some(state), ["set-up-user", id, user]) => set_up_user(&state, id, user),
        (Some(state), ["open-terminal", id]) => commands::open_terminal(&state, id),
        (Some(state), ["guided"]) => commands::guided(&state, None),
        (Some(state), ["guided", id]) => commands::guided(&state, Some(id)),
        (Some(state), ["option", id]) => say(commands::options(&state, id)),
        (Some(state), ["option", id, name, "--reset"]) => {
            commands::set_option(&state, id, name, None)
        }
        (Some(state), ["option", id, name, value]) => {
            commands::set_option(&state, id, name, Some(value))
        }
        (Some(state), ["shell", rest @ ..]) if ShellWords::parse(rest).is_some() => {
            let asked = ShellWords::parse(rest).unwrap_or_default();
            return ended(commands::shell(&state, &asked));
        }
        (Some(state), ["ssh", id]) => return ended(commands::ssh(&state, id)),
        (Some(state), ["share", id]) => shared(&state, id),
        (Some(state), ["share", id, what, "on"]) => share(&state, id, what, true),
        (Some(state), ["share", id, what, "off"]) => share(&state, id, what, false),
        (Some(state), ["port", id]) => list_ports(&state, id),
        (Some(state), ["port", id, port, on, rest @ ..]) if rest.len() < 2 => {
            port_words(port, on, rest.first().copied())
                .and_then(|(port, open, host_port)| set_port(&state, id, port, open, host_port))
        }
        (Some(state), ["features", rest @ ..]) => {
            features::run(&state, rest).unwrap_or_else(|| Err(format!("usage: {}", features::USAGE)))
        }
        (Some(state), ["desktop", rest @ ..]) => {
            desktops::run(&state, rest).unwrap_or_else(|| Err(format!("usage: {}", desktops::USAGE)))
        }
        (Some(state), ["cuda-packages", rest @ ..]) => cuda_packages::run(&state, rest)
            .unwrap_or_else(|| Err(format!("usage: {}", cuda_packages::USAGE))),
        (Some(state), ["update", rest @ ..]) => update::run(&state, rest),
        (Some(state), ["--version"]) => versions::print(&state),
        (Some(state), ["settings"]) => open_settings(&state, is_named),
        (Some(state), ["settings", "--json"]) => {
            println!("{}", settings::once(&state));
            Ok(())
        }
        (Some(state), ["settings", "--json", "--watch"]) => {
            settings::watch(&state, std::io::stdin(), &mut std::io::stdout())
        }
        (Some(state), words @ ["mount" | "unmount" | disks::rights::LEND, ..]) => {
            disks::commands::run(&state, words)
                .unwrap_or_else(|| Err(format!("usage: {}", disks::commands::USAGE)))
        }
        (Some(state), words) => file_commands::run(&state, words).unwrap_or_else(|| {
            Err(format!(
                "usage: {} | dsl list | dsl remove <id> | \
             dsl start [<id>] | dsl stop [<id>|--all] [--force] | dsl status [<id>] [--json] | \
             dsl shell [-d <id>] [-u <user>] [--cd <folder>] [-- <command>] | \
             dsl set-default <id> | dsl set-default-user <id> <user> | dsl add-user <id> <user> | dsl first-user <id> | \
             dsl set-up-user <id> [<user>] | dsl open-terminal <id> | \
             dsl option <id> [<name> [<value>|--reset]] | \
             dsl ssh <id> | dsl share <id> [<folder>|drives on|off] | dsl port <id> [<port>[/udp] on|off [<host port>]] | \
             dsl update [--check [--json] | --stop] | dsl --version | dsl settings | {} | {} | {} | {}",
                file_commands::USAGE,
                cuda_packages::USAGE,
                desktops::USAGE,
                features::USAGE,
                disks::commands::USAGE
            ))
        }),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dsl: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Sets up the first default user with the password on this program's input, which no other program can see
/// as it could the words this one was started with.
fn set_up_user(state: &Path, id: &str, user: &str) -> Result<(), String> {
    let id = choosing::named(state, Some(id))?;
    let mut password = String::new();
    let read = std::io::stdin().lock().read_line(&mut password);
    read.map_err(|why| format!("the password: {why}"))?;
    let password = password.trim_end_matches(['\r', '\n']);
    first_user::set_up_with(state, &id, user, password)
}

/// Opens DSX's settings app, which asks this program for everything it shows.
fn open_settings(state: &Path, is_named: bool) -> Result<(), String> {
    let own = std::env::current_exe().map_err(|why| why.to_string())?;
    let app = own.with_file_name(SETTINGS_APP);
    let mut command = std::process::Command::new(&app);
    if is_named {
        let state = std::path::absolute(state).map_err(|why| why.to_string())?;
        command.arg("--state").arg(state);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|why| format!("{}: {why}", app.display()))
}

fn list(state: &Path) -> Result<(), String> {
    let installed = install::read_installed(state);
    for offered in distros::offered_on(Processor::host()) {
        let mark = if installed.contains(offered.id) {
            "*"
        } else {
            " "
        };
        println!("{mark} {:<16} {}", offered.id, offered.name);
    }
    for id in installed.ids() {
        if desktop_of(id).is_some() {
            println!("* {id:<16} {}", distros::display_name(id));
        } else if !distros::OFFERED.iter().any(|offered| offered.id == id) {
            println!("* {id:<16} yours");
        }
    }
    Ok(())
}

/// Says what a question gave.
fn say(answer: Result<String, String>) -> Result<(), String> {
    answer.map(|answer| println!("{answer}"))
}

/// Ends as the shell did that this program ran.
fn ended(shell: Result<i32, String>) -> ExitCode {
    let code = shell.unwrap_or_else(|error| {
        eprintln!("dsl: {error}");
        NOT_STARTED
    });
    ExitCode::from(code as u8)
}

fn check_installed(state: &Path, id: &str) -> Result<(), String> {
    if install::read_installed(state).contains(id) {
        Ok(())
    } else {
        Err(format!("{id} is not installed"))
    }
}

fn shared(state: &Path, id: &str) -> Result<(), String> {
    check_installed(state, id)?;
    let chosen = Chosen::read(state, id);
    for name in std::iter::once(ALL_DRIVES).chain(FOLDERS) {
        let on = chosen.is_on(name, integration::is_sandbox());
        println!("{} {name}", if on { "on " } else { "off" });
    }
    for folder in &chosen.folders {
        println!("on  {}", folder.display());
    }
    Ok(())
}

fn share(state: &Path, id: &str, what: &str, on: bool) -> Result<(), String> {
    check_installed(state, id)?;
    if opener::share(state, id, what, on)? {
        return Ok(());
    }
    // DSL does not run: it starts with what is chosen here.
    let mut chosen = Chosen::read(state, id);
    chosen.set(what, on)?;
    chosen
        .write(state, id)
        .map_err(|e| format!("{}: {e}", layout::settings(state, id).display()))
}

/// The words after a distribution in `dsl port`. Without a host's port it stays what it was.
fn port_words(
    port: &str,
    on: &str,
    host_port: Option<&str>,
) -> Result<(Port, bool, Option<u32>), String> {
    let number = |word: &str| {
        let number = word.parse().ok().filter(|port| (1..=65535).contains(port));
        number.ok_or_else(|| format!("a port is a number from 1 to 65535, not {word}"))
    };
    let open = ports::on_or_off(on).ok_or_else(|| format!("a port is on or off, not {on}"))?;
    Ok((port.parse()?, open, host_port.map(number).transpose()?))
}

fn list_ports(state: &Path, id: &str) -> Result<(), String> {
    check_installed(state, id)?;
    for port in settings::ports_of(state, id)? {
        let on = if port.open { "on " } else { "off" };
        let at = if port.host_port == port.port {
            String::new()
        } else {
            format!(" at {}", port.host_port)
        };
        let taken = if port.taken {
            ", which another program has"
        } else {
            ""
        };
        let udp = if port.udp { "/udp" } else { "" };
        let own = format!("{}{udp}", port.port);
        println!("{on} {own:<9}{at}{taken} {}", port.name);
    }
    Ok(())
}

fn set_port(
    state: &Path,
    id: &str,
    port: Port,
    open: bool,
    host_port: Option<u32>,
) -> Result<(), String> {
    check_installed(state, id)?;
    let kept = || {
        let chosen = ports::read(state, &[id.to_owned()]);
        let host_port = chosen.get(id, port)?.host_port?;
        Some(u32::from(host_port))
    };
    let set = SetGuestPort {
        owner: id.to_owned(),
        port: port.number.into(),
        udp: port.udp,
        open,
        host_port: host_port.or_else(kept).unwrap_or(0),
    };
    match Service::connect(state)? {
        Some(mut service) => service.set_port(set),
        // DSL does not run: it starts with what is chosen here.
        None => ports::keep(state, &set),
    }
}

fn stop(state: &Path) -> Result<(), String> {
    if !state.is_dir() {
        return Ok(());
    }
    // A service that is just starting takes no connection yet, and would run on: whoever starts
    // it holds this until it does.
    let starting = layout::starting(state);
    let alone = Lock::wait(&starting).map_err(|why| format!("{}: {why}", starting.display()))?;
    if let Some(mut service) = Service::connect(state)? {
        service.stop()?;
        // It closes the connection as it ends.
        service.watch(|_| false)?;
    }
    drop(alone);
    // What the service leaves for its last act is done once another could start.
    Running::wait(state)
        .map(drop)
        .map_err(|why| format!("{}: {why}", state.display()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use dsl_host_core::layout;
    use dsl_host_core::running::Running;
    use dsx_files::lock::Lock;

    use super::{port_words, stop, Port};

    #[test]
    fn lfr1_stop_also_ends_a_service_that_is_just_starting() {
        let state = std::env::temp_dir().join(format!("dsl-stop-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        // What another `dsl` does: it holds this until the service it starts takes requests.
        let starting = Lock::wait(&layout::starting(&state)).unwrap();
        let ended = AtomicBool::new(false);
        let (says, asked) = mpsc::channel();
        std::thread::scope(|scope| {
            let stopping = scope.spawn(|| {
                says.send(()).unwrap();
                stop(&state).map(|()| ended.load(Ordering::SeqCst))
            });
            asked.recv().unwrap();
            let service = Running::wait(&state).unwrap();
            drop(starting);
            ended.store(true, Ordering::SeqCst);
            drop(service);
            assert_eq!(
                stopping.join().unwrap(),
                Ok(true),
                "stop did not wait for the service"
            );
        });
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn lfr1_stop_without_any_state_has_nothing_to_do() {
        let state = std::env::temp_dir().join(format!("dsl-none-{}", std::process::id()));
        assert_eq!(stop(&state), Ok(()));
        assert!(!state.exists());
    }

    #[test]
    fn l_fr20_the_command_opens_closes_and_moves_a_port() {
        assert_eq!(port_words("80", "off", None), Ok((80.into(), false, None)));
        let udp = Port {
            number: 53,
            udp: true,
        };
        assert_eq!(port_words("53/udp", "off", None), Ok((udp, false, None)));
        assert_eq!(
            port_words("80", "on", Some("8080")),
            Ok((80.into(), true, Some(8080)))
        );
        for (port, on, host_port) in [
            ("0", "on", None),
            ("65536", "on", None),
            ("80", "open", None),
            ("80/x", "on", None),
            ("80", "on", Some("0")),
            ("80", "on", Some("81/udp")),
        ] {
            assert!(port_words(port, on, host_port).is_err());
        }
    }
}
