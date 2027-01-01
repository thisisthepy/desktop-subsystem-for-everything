//! What a user's programs find of a desktop, whoever started them: a shell, the host's start menu or a
//! service. That is a folder for what runs (`XDG_RUNTIME_DIR`), the displays of Wayland and X11, the
//! user's D-Bus and PipeWire.
//!
//! Nothing of it runs before a program connects. The displays are the compositor's own sockets
//! ([`windows`]). The D-Bus belongs to the user's own systemd, which would listen there itself, but costs
//! more memory than a shell and takes a login to start. So the system's systemd listens at another place
//! in its stead ([`RELAYED`]), and the first program that connects starts a login of the user's. The
//! program of that login ([`relay`]) carries the bytes between the two, and the open files that go with
//! them. It ends with the last of those connections, and the login and all it started with it.

#[path = "../../compositor/src/units.rs"]
pub mod windows;

#[cfg(target_os = "linux")]
#[path = "session/prepare.linux.rs"]
pub mod prepare;
#[cfg(target_os = "linux")]
#[path = "session/relay.linux.rs"]
pub mod relay;

use crate::units::PROGRAM;

/// Where the sockets of each user are, in a folder that is the user's alone.
pub const USERS: &str = "/run/dsl/users";

/// The link in [`USERS`] to the folder of the user whose apps the host opens.
pub const MAIN: &str = "main";

/// What the name of the file ends with, beside a user's folder, that has the variables for the programs of
/// the user's own systemd. In the folder the user could lead root, who writes it, to another file.
pub const ENVIRONMENT: &str = ".environment";

/// The sockets of the user's own systemd that a program may ask for before that runs, each with the unit
/// that listens there then. A distribution has the unit when it has the service.
pub const RELAYED: [(&str, &str); 2] = [("bus", "dbus.socket"), ("pipewire-0", "pipewire.socket")];

/// Where a user's sockets are.
pub fn folder(uid: u32) -> String {
    format!("{USERS}/{uid}")
}

/// The user's folder for what runs.
pub fn runtime(uid: u32) -> String {
    format!("/run/user/{uid}")
}

/// The units of the user `uid`, by name. The login says its own kind: systemd starts the user's own systemd
/// for every login that says none, but for root's since its version 258. Those that end in `.socket` are to be started, and start the others.
pub fn units(uid: u32, is_main: bool) -> Vec<(String, String)> {
    let folder = folder(uid);
    let service = format!("dsl-session-{uid}.service");
    let listens: String = RELAYED
        .iter()
        .map(|(socket, _)| format!("ListenStream={folder}/{socket}\n"))
        .collect();
    let mut units = vec![
        (
            session_socket(uid),
            format!(
                "\
[Unit]
Description=Waits for the first program that uses the session of user {uid}
[Socket]
{listens}Service={service}
"
            ),
        ),
        (
            service,
            format!(
                "\
[Unit]
Description=The session of user {uid} for programs of a shell
After=dbus.socket systemd-user-sessions.service
StartLimitIntervalSec=0
[Service]
ExecStart={PROGRAM} session
User={uid}
PAMName=login
Environment=XDG_SESSION_CLASS=background
"
            ),
        ),
    ];
    if has_displays(uid, is_main) {
        units.extend(windows::units(uid, &folder, is_main));
    }
    units
}

/// Whether a user has displays of their own. Root's apps are shown with those of the user whose apps the
/// host opens, as in WSL, unless that is root.
fn has_displays(uid: u32, is_main: bool) -> bool {
    uid != 0 || is_main
}

fn session_socket(uid: u32) -> String {
    format!("dsl-session-{uid}.socket")
}

/// What the user's own systemd gives to its programs, so that one it starts opens its windows here too.
pub fn environment(uid: u32, is_main: bool) -> String {
    format!(
        "WAYLAND_DISPLAY={}\nDISPLAY={}\n",
        windows::WAYLAND,
        display(uid, is_main)
    )
}

fn display(uid: u32, is_main: bool) -> String {
    if is_main || !has_displays(uid, is_main) {
        windows::MAIN_X11.to_owned()
    } else {
        format!(":{}", windows::x11_number(uid))
    }
}

/// Files under `/run`, by path, that are the same for every user. The user's own systemd is given the
/// variables above, and the folder for what runs stays as long as the distribution does: a shell has it
/// too, and is not a login that systemd's keeper of logins knows of. For the same reason that keeper leaves
/// the user's shared memory alone after a login: it would take it from the programs of an open shell.
pub fn files() -> [(&'static str, String); 3] {
    [
        (
            "/run/systemd/system/user@.service.d/50-dsl.conf",
            format!("[Service]\nEnvironmentFile=-{USERS}/%i{ENVIRONMENT}\n"),
        ),
        (
            "/run/systemd/system/user-runtime-dir@.service.d/50-dsl.conf",
            format!(
                "[Service]\n\
                 ExecStart=\n\
                 ExecStart={PROGRAM} folder %i\n\
                 ExecStop=\n\
                 ExecStop={PROGRAM} folder %i anew\n"
            ),
        ),
        (
            "/run/systemd/logind.conf.d/50-dsl.conf",
            "[Login]\nRemoveIPC=no\n".to_owned(),
        ),
    ]
}

/// The file that says of what kind the session is to all that a user's own systemd starts, on a host with a
/// desktop. That is a file, as the login would say otherwise by a variable.
pub const KIND: (&str, &str) = (
    "/run/environment.d/60-dsl-windows.conf",
    "XDG_SESSION_TYPE=wayland\n",
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr6_nothing_of_a_users_session_runs_until_a_program_connects() {
        let units = units(1000, true);
        let text = |wanted: &str| {
            let found = units.iter().find(|(name, _)| name == wanted);
            found.map(|(_, text)| text.as_str()).unwrap()
        };
        let socket = text("dsl-session-1000.socket");
        for (name, _) in RELAYED {
            assert!(socket.contains(&format!("ListenStream=/run/dsl/users/1000/{name}\n")));
        }
        for (name, text) in units.iter().filter(|(name, _)| name.ends_with(".socket")) {
            let service = text.lines().find_map(|line| line.strip_prefix("Service="));
            let service = service.unwrap_or_else(|| panic!("{name} starts nothing"));
            assert!(units.iter().any(|(name, _)| name == service));
        }
        // A login of that user's is what starts their own systemd.
        let service = text("dsl-session-1000.service");
        assert!(service.contains("User=1000\nPAMName=login\n"));
        // Root's too, also where systemd would take root's login for one that needs no systemd.
        for uid in [0, 1000] {
            let all = super::units(uid, true);
            let of = format!("dsl-session-{uid}.service");
            let (_, text) = all.iter().find(|(name, _)| *name == of).unwrap();
            assert!(text.contains("\nEnvironment=XDG_SESSION_CLASS=background\n"));
        }
    }

    #[test]
    fn l_fr6_what_the_users_systemd_starts_finds_the_users_own_displays() {
        assert!(environment(1000, true).contains("DISPLAY=:0\n"));
        assert!(environment(1001, false).contains("DISPLAY=:1101\n"));
        for uid in [1000, 1001] {
            assert!(environment(uid, uid == 1000).starts_with("WAYLAND_DISPLAY=wayland-0\n"));
        }
    }

    #[test]
    fn l_fr6_root_has_displays_of_its_own_only_as_the_default_user() {
        let has = |is_main| {
            let units = units(0, is_main);
            units
                .iter()
                .any(|(name, _)| *name == windows::compositor(0))
        };
        assert!(has(true) && !has(false));
        assert!(environment(0, false).contains("DISPLAY=:0\n"));
    }

    #[test]
    fn l_fr6_the_folder_for_what_runs_outlives_a_login() {
        let files = files();
        let (_, folder) = &files[1];
        assert!(folder.contains("ExecStop=\nExecStop="));
        assert!(!folder.contains("systemd-user-runtime-dir"));
        assert!(files.iter().all(|(path, _)| path.starts_with("/run/")));
        // systemd reads what is written there for the user.
        assert!(files[0].1.contains("=-/run/dsl/users/%i.environment\n"));
    }
}
