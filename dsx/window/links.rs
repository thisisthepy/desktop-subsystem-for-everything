//! Opens the web links of a guest's programs in the user's default browser.
//!
//! A link is checked ([`web_link::checked`]) right before it is handed on, whoever checked it
//! before, and a guest that opens many at once is held back ([`LinkGate`]).

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dsx_base::web_link;

#[cfg(target_os = "linux")]
#[path = "links.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "links.macos.rs"]
mod host;
#[cfg(windows)]
#[path = "links.mingw.rs"]
mod host;

/// How many links a guest may open on the host in [`LINK_WINDOW`]. A person taps a few
/// links a second at most; a program that opens more is not following a person, and the extra
/// links are dropped so it cannot flood the host with browser tabs.
pub const LINKS_PER_WINDOW: usize = 5;

/// The time [`LINKS_PER_WINDOW`] counts over.
pub const LINK_WINDOW: Duration = Duration::from_secs(10);

/// Lets through at most [`LINKS_PER_WINDOW`] links in any [`LINK_WINDOW`].
#[derive(Debug, Default)]
pub struct LinkGate {
    recent: Vec<Instant>,
}

impl LinkGate {
    /// Whether a link that arrives `now` may open.
    pub fn allow(&mut self, now: Instant) -> bool {
        self.recent
            .retain(|at| now.saturating_duration_since(*at) < LINK_WINDOW);
        if self.recent.len() >= LINKS_PER_WINDOW {
            return false;
        }
        self.recent.push(now);
        true
    }
}

/// Opens a link in the user's default browser.
pub trait LinkOpener: Send {
    fn open(&mut self, url: &str) -> Result<(), String>;
}

/// The host's own way: the shell on Windows, `/usr/bin/open` on macOS, `xdg-open` on Linux.
#[derive(Debug, Default)]
pub struct HostBrowser;

impl LinkOpener for HostBrowser {
    fn open(&mut self, url: &str) -> Result<(), String> {
        host::open(web_link::checked(url)?)
    }
}

/// The command that opens `url` with `program` (the host's own opener, which takes the link as
/// its only argument), with no input and no output. The link is checked first, and it starts with
/// `http`, so no opener reads it as an option.
pub fn open_command(program: &str, url: &str) -> Result<Command, String> {
    let mut command = Command::new(program);
    command
        .arg(web_link::checked(url)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// Runs [`open_command`]. The program is reaped on a thread that ends with it, so a browser that
/// takes its time holds nothing up.
#[cfg(unix)]
fn run(program: &str, url: &str) -> Result<(), String> {
    let mut child = open_command(program, url)?
        .spawn()
        .map_err(|why| format!("{program} cannot run: {why}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr24_the_open_command_carries_the_checked_link_as_its_one_argument() {
        let command = open_command("opener", " https://example.com/a ").unwrap();
        assert_eq!(command.get_program(), "opener");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["https://example.com/a"]);
        assert!(open_command("opener", "file:///etc/passwd").is_err());
    }

    #[test]
    fn l_fr24_the_hosts_browser_is_never_handed_what_is_no_web_link() {
        for url in ["file:///etc/passwd", "ms-settings:", "calc.exe", ""] {
            assert!(HostBrowser.open(url).is_err(), "{url:?}");
        }
    }

    #[test]
    fn l_fr24_a_flood_of_links_is_cut_off() {
        let mut gate = LinkGate::default();
        let start = Instant::now();
        for _ in 0..LINKS_PER_WINDOW {
            assert!(gate.allow(start));
        }
        assert!(!gate.allow(start + Duration::from_secs(1)));
        assert!(gate.allow(start + LINK_WINDOW));
    }
}
