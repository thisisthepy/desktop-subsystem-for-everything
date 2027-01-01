//! The units that start this program in a distribution, each when something asks for it. Nothing
//! of them runs before.

/// Where a distribution finds this program.
pub const PROGRAM: &str = "/run/dsl/parts/integration/dsl-integration";

/// The command that converts a path, which is that program by another name.
pub const PATH_PROGRAM: &str = "/usr/bin/dsl-path";

/// The system's units: the name, the text, and whether it starts with the distribution.
pub fn system() -> Vec<(&'static str, String, bool)> {
    vec![
        (
            "dsl-open.socket",
            format!(
                "\
[Unit]
Description=Apps and files the host opens
[Socket]
ListenStream={folder}/{socket}
SocketMode=0600
Symlinks={folder}/{ready}
Accept=yes
MaxConnections=256
",
                folder = crate::SOCKETS,
                socket = crate::OPEN_SOCKET,
                ready = crate::OPEN_READY,
            ),
            true,
        ),
        (
            "dsl-open@.service",
            format!(
                "\
[Unit]
Description=Opens what the host asked for
After=dbus.socket systemd-user-sessions.service
CollectMode=inactive-or-failed
[Service]
ExecStart={PROGRAM} open
StandardInput=socket
StandardOutput=journal
"
            ),
            false,
        ),
        (
            "dsl-sound.socket",
            "\
[Unit]
Description=The host's sound for apps
[Socket]
ListenStream=/run/pulse/native
SocketMode=0666
DirectoryMode=0755
"
            .to_owned(),
            true,
        ),
        (
            "dsl-sound.service",
            format!(
                "\
[Unit]
Description=Plays and records apps' sound on the host
StartLimitIntervalSec=0
[Service]
ExecStart={PROGRAM} sound
CapabilityBoundingSet=
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
"
            ),
            false,
        ),
    ]
}

/// Files under `/run`, by path. An empty unit there stands for none: the sound servers that a
/// distribution would run for each user have no sound card to serve, and the apps then use
/// `/run/pulse/native`, the place of the system's server.
pub fn files() -> Vec<(String, String)> {
    let user = "/run/systemd/user";
    let mut files: Vec<(String, String)> = [
        "pulseaudio.service",
        "pulseaudio.socket",
        "pipewire-pulse.service",
        "pipewire-pulse.socket",
    ]
    .iter()
    .map(|unit| (format!("{user}/{unit}"), String::new()))
    .collect();
    files.extend([
        (
            format!("{user}/pipewire.service.d/50-dsl.conf"),
            "[Unit]\nWants=dsl-pipewire.service\n".to_owned(),
        ),
        (
            format!("{user}/dsl-pipewire.service"),
            "\
[Unit]
Description=The host's sound for apps that use PipeWire
BindsTo=pipewire.service
After=pipewire.service
[Service]
ExecStart=pipewire -c /run/dsl/pipewire.conf
"
            .to_owned(),
        ),
        ("/run/dsl/pipewire.conf".to_owned(), PIPEWIRE.to_owned()),
    ]);
    files
}

/// The targets a computer reaches as it starts, which DSL does not start. What the user turned on for one of them it
/// starts by itself.
pub const OF_A_COMPUTER: [&str; 10] = [
    "default.target",
    "graphical.target",
    "multi-user.target",
    "basic.target",
    "sockets.target",
    "timers.target",
    "paths.target",
    "remote-fs.target",
    "getty.target",
    "cloud-init.target",
];

/// The unit that looks anew for what a start runs.
pub const STARTS_AGAIN: &str = "dsl-starts-again.service";

/// The units of a distribution whose system comes in pieces: the name, the text, and whether it starts with the
/// distribution. They have the host get what a start may run, once it is up and as units are turned on. `not_these` are
/// units that are turned on and that no start begins.
pub fn in_pieces(not_these: &[String]) -> [(&'static str, String, bool); 4] {
    let not_these = not_these.join(" ");
    let service = |again: &str| {
        format!(
            "\
[Unit]
Description=Has all that a start runs be on the host's disk
[Service]
Type=oneshot
ExecStart={PROGRAM} starts {not_these}
{again}"
        )
    };
    let turned_on = [
        "multi-user",
        "graphical",
        "sockets",
        "timers",
        "sysinit",
        "paths",
    ];
    let folders =
        turned_on.map(|target| format!("PathChanged=/etc/systemd/system/{target}.target.wants\n"));
    [
        (
            "dsl-starts.path",
            "\
[Unit]
Description=Waits until the distribution is up
[Path]
PathExists=/run/dsl/up
"
            .to_owned(),
            true,
        ),
        // It stays active, as the file stays there.
        (
            "dsl-starts.service",
            service("RemainAfterExit=yes\n"),
            false,
        ),
        (
            "dsl-starts-again.path",
            format!(
                "\
[Unit]
Description=Hears that a unit is turned on
[Path]
PathChanged=/etc/systemd/system
{}",
                folders.concat()
            ),
            true,
        ),
        (STARTS_AGAIN, service(""), false),
    ]
}

/// Files by which dpkg and apt run this program after they installed something, for a distribution whose system
/// comes in pieces. An installation goes on without it.
pub fn after_installing() -> [(&'static str, String); 2] {
    let run = format!("test ! -x {PROGRAM} || {PROGRAM} installed || true");
    [
        ("/etc/dpkg/dpkg.cfg.d/90dsl", format!("post-invoke={run}\n")),
        (
            "/etc/apt/apt.conf.d/90dsl",
            format!("AptCli::Hooks::Install {{ \"{run}\"; }};\n"),
        ),
    ]
}

/// A client of the user's PipeWire that gives it the host's speakers and microphone.
const PIPEWIRE: &str = r#"context.properties = { }
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-pulse-tunnel
      args = {
          tunnel.mode = sink
          pulse.server.address = "unix:/run/pulse/native"
          stream.props = { node.name = "dsl.speakers" node.description = "Host speakers" }
      } }
    { name = libpipewire-module-pulse-tunnel
      args = {
          tunnel.mode = source
          pulse.server.address = "unix:/run/pulse/native"
          stream.props = { node.name = "dsl.microphone" node.description = "Host microphone" }
      } }
]
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr5_nothing_of_the_integration_runs_until_it_is_asked_for() {
        for (name, _, started) in system() {
            assert_eq!(started, name.ends_with(".socket"), "{name}");
        }
    }

    #[test]
    fn x_fr37_only_paths_that_wait_start_with_a_distribution_in_pieces() {
        for (name, text, started) in in_pieces(&["a.timer".into()]) {
            assert_eq!(started, name.ends_with(".path"), "{name}");
            assert!(!text.contains("OnCalendar"));
        }
    }

    #[test]
    fn lfr5_every_file_is_in_the_memory_of_run() {
        let files = files();
        assert!(files.iter().all(|(path, _)| path.starts_with("/run/")));
        let empty = files.iter().filter(|(_, text)| text.is_empty()).count();
        assert_eq!(empty, 4);
    }
}
