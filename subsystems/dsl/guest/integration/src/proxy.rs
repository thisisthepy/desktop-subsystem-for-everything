//! Tells a distribution's programs of the host's proxy.
//!
//! The guest's kernel answers at its own address, port 3128, and has the host say for each connection what is on
//! the way there: a proxy, another one, or nothing. So a program that has the variables goes by the host's settings
//! as they are at that moment, also once the host has no proxy any more. They are given only while the host has one,
//! as each connection by them has one more step.
//!
//! Containers with a network of their own reach nothing at that address, and have none of this.

/// The variables, which are here while the host has a proxy: a shell's programs get what is in it.
pub const PLACE: &str = "/run/dsl/proxy";

/// This is there once they came while the distribution runs, for [`units`].
pub const CAME: &str = "/run/dsl/proxy.came";

/// What a user's own systemd reads as it starts.
const USERS: &str = "/run/environment.d/62-dsl-proxy.conf";

/// What the system's reads as it starts, before the files of the distribution's and the user's.
const SYSTEMS: &str = "/run/systemd/system.conf.d/00-dsl-proxy.conf";

/// The names and the values.
pub const VARIABLES: [(&str, &str); 3] = [
    ("http_proxy", "http://127.0.0.1:3128"),
    ("https_proxy", "http://127.0.0.1:3128"),
    ("no_proxy", "localhost,127.0.0.1,::1"),
];

/// `sudo` keeps them for whoever may do everything by it, such as for `sudo apt update`. Debian's own file has this
/// line for the same, as a comment.
pub const SUDOERS: &str = "/etc/sudoers.d/dsl-proxy";
pub const SUDOERS_TEXT: &str = "\
Defaults:%sudo env_keep += \"http_proxy https_proxy no_proxy\"
Defaults:%wheel env_keep += \"http_proxy https_proxy no_proxy\"
";

fn joined(between: &str) -> String {
    VARIABLES
        .map(|(name, value)| format!("{name}={value}"))
        .join(between)
}

/// The files that are there while the host has a proxy, by path.
pub fn files() -> [(&'static str, String); 3] {
    let lines = format!("{}\n", joined("\n"));
    [
        (PLACE, lines.clone()),
        (USERS, lines),
        (
            SYSTEMS,
            format!("[Manager]\nDefaultEnvironment={}\n", joined(" ")),
        ),
    ]
}

/// What tells the systemds that run already: the name, the text, and whether it starts with the distribution. systemd
/// is told by the kernel when [`CAME`] is there, and nothing runs before. One that has a proxy of its own by then keeps
/// that. When the host's goes, nothing is to be told: the way leads past it then.
pub fn units() -> [(&'static str, String, bool); 2] {
    let tell = "$as systemctl $of show-environment | grep -q \"^http_proxy=\" || \
                $as systemctl $of set-environment \"$@\"";
    let script = format!(
        "rm -f {CAME}; set -- {}; as=; of=--system; {tell}; \
         for place in /run/user/*/systemd/private; do [ -S \"$place\" ] || continue; \
         own=${{place%/systemd/private}}; \
         as=\"setpriv --reuid ${{own##*/}} --clear-groups env XDG_RUNTIME_DIR=$own\"; of=--user; \
         {tell}; done",
        joined(" ")
    );
    // What systemd would take for its own.
    let script = script.replace('$', "$$").replace('%', "%%");
    [
        (
            "dsl-proxy.path",
            format!(
                "[Unit]\nDescription=Waits until the host has a proxy\n[Path]\nPathExists={CAME}\n"
            ),
            true,
        ),
        (
            "dsl-proxy.service",
            format!(
                "[Unit]\nDescription=Tells of the host's proxy\nStartLimitIntervalSec=0\n\
                 [Service]\nType=oneshot\nExecStart=/bin/sh -c '{script}'\n"
            ),
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr27_shells_services_and_apps_get_the_same_variables() {
        for (path, text) in files() {
            for (name, value) in VARIABLES {
                assert!(text.contains(&format!("{name}={value}")), "{path}");
            }
        }
        let [_, (_, service, _)] = units();
        for (name, value) in VARIABLES {
            assert!(service.contains(&format!("{name}={value}")));
            assert!(SUDOERS_TEXT.lines().all(|line| line.contains(name)));
        }
    }

    #[test]
    fn l_fr27_systemd_gives_the_script_as_it_is_written() {
        let [(path, wait, starts), (service, text, runs)] = units();
        assert_eq!(path.strip_suffix(".path"), service.strip_suffix(".service"));
        assert!(starts && !runs);
        assert!(wait.contains(&format!("PathExists={CAME}\n")));
        let line = text
            .lines()
            .find_map(|line| line.strip_prefix("ExecStart="));
        let line = line.unwrap();
        // In one pair of quotes, with none within, and nothing left that systemd fills in.
        assert_eq!(line.matches('\'').count(), 2);
        let left = line.replace("$$", "").replace("%%", "");
        assert!(!left.contains(['$', '%']), "{left}");
        // It is gone before the rest, so one that comes meanwhile starts this again.
        assert!(line.starts_with(&format!("/bin/sh -c 'rm -f {CAME};")));
    }
}
