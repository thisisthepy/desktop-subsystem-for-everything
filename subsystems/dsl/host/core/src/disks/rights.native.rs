//! On Linux and macOS a program of the host's own asks for the rights and gives the open device to this one
//! (`dsx_files::host_disk`).

use dsx_files::host_disk::open_device;
use dsx_process::link_listener::{connect_passing, Keeper};

pub fn bring(disk: &str, place: &str, key: &[u8]) -> Result<(), String> {
    let _asks = Asks::in_this_terminal();
    let held = open_device(disk)?;
    let given = connect_passing(place, Keeper::User).and_then(|mut to| held.give(&mut to, key));
    given.map_err(|why| format!("DSL does not take {disk}: {why}"))
}

pub fn lend(_words: &[&str]) -> Result<(), String> {
    Err("this computer asks for an administrator's rights by itself".to_owned())
}

/// What asks for a password where no desktop does: polkit's own program for a terminal. It goes with this.
struct Asks(Option<std::process::Child>);

impl Asks {
    fn in_this_terminal() -> Asks {
        use std::io::IsTerminal;
        let has_desktop = ["DISPLAY", "WAYLAND_DISPLAY"].map(std::env::var_os);
        let is_wanted = cfg!(target_os = "linux")
            && has_desktop.iter().all(Option::is_none)
            && std::io::stdin().is_terminal();
        if !is_wanted {
            return Asks(None);
        }
        Asks(Asks::start().ok())
    }

    /// Starts it, and returns once polkit knows of it: it closes the pipe then.
    fn start() -> std::io::Result<std::process::Child> {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let (mut told, tells) = std::os::unix::net::UnixStream::pair()?;
        let number = tells.as_raw_fd();
        // SAFETY: an open descriptor, which the program that is started next is to have too.
        unsafe { libc::fcntl(number, libc::F_SETFD, 0) };
        let asks = std::process::Command::new("pkttyagent")
            .args(["--process", &std::process::id().to_string()])
            .args(["--notify-fd", &number.to_string(), "--fallback"])
            .spawn();
        drop(tells);
        let asks = asks?;
        let _ = told.read(&mut [0]);
        Ok(asks)
    }
}

impl Drop for Asks {
    fn drop(&mut self) {
        if let Some(asks) = &mut self.0 {
            let _ = asks.kill();
            let _ = asks.wait();
        }
    }
}
