//! The host's programs that this program reaches, and whose program this is.
//!
//! The devices that lead to those programs are root's. Whoever opens the window manager's is a
//! distribution's compositor for the host: it names the distribution itself, and may show windows,
//! hear the keys typed in them and read the host's clipboard. So no app may open it, and the user's own
//! programs may not either. systemd starts this program as root. It opens the devices, becomes the user
//! before it reads anything else, and connects through what it holds as often as it has to. The kernel
//! lets no other program of that user look into one that was root.

use std::ffi::{CStr, OsStr};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::sync::OnceLock;

use dsl_base_protocol::{
    BUFFERS_LINK, GRAPHICS_PROCESS_LINK, GRAPHICS_WINDOWS_LINK, PICTURES_LINK, WINDOWS_LINK,
};
use dsx_base::process_states::States;

/// The host's programs, by the names of their devices. A host has the first where it shows windows,
/// and the others as it draws.
const PROGRAMS: [&str; 5] = [
    WINDOWS_LINK,
    BUFFERS_LINK,
    PICTURES_LINK,
    GRAPHICS_WINDOWS_LINK,
    GRAPHICS_PROCESS_LINK,
];

static HELD: OnceLock<Vec<(&str, File)>> = OnceLock::new();

/// The kernel's ear for which apps the user sees, or `None` for one that has none.
static STATES: OnceLock<Option<States>> = OnceLock::new();

/// Opens the devices there are. An error when the window manager's cannot be opened.
pub fn hold() -> io::Result<()> {
    let mut held = Vec::new();
    for name in PROGRAMS {
        let device = format!("/dev/host-{name}");
        match OpenOptions::new().read(true).write(true).open(&device) {
            Ok(file) => held.push((name, file)),
            Err(why) if name == WINDOWS_LINK => {
                return Err(io::Error::new(why.kind(), format!("{device}: {why}")));
            }
            Err(why) if why.kind() == io::ErrorKind::NotFound => {}
            Err(why) => eprintln!("dsl-compositor: {device} is not opened: {why}"),
        }
    }
    let _ = HELD.set(held);
    let states = States::open().unwrap_or_else(|why| {
        eprintln!("dsl-compositor: the kernel does not hear which apps are seen: {why}");
        None
    });
    let _ = STATES.set(states);
    Ok(())
}

/// The device of the host's program `name`.
pub fn held(name: &str) -> io::Result<&'static File> {
    let held = HELD.get().map(Vec::as_slice).unwrap_or_default();
    (held.iter().find(|(one, _)| *one == name))
        .map(|(_, device)| device)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("the host has no {name}")))
}

/// Where the kernel hears which apps the user sees.
pub fn states() -> Option<&'static States> {
    STATES.get()?.as_ref()
}

/// Makes this program the user `uid`'s for good, with that user's groups, home and name. It has one
/// thread until then.
pub fn become_user(uid: u32) -> io::Result<()> {
    // SAFETY: takes nothing and cannot fail.
    if unsafe { libc::getuid() } == uid {
        return Ok(());
    }
    // SAFETY: gives a structure of the C library's, or none, which nothing writes to before it was read
    // here.
    let user = unsafe { libc::getpwuid(uid).as_ref() }.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("the distribution has no user {uid}"),
        )
    })?;
    let done = |answer: libc::c_int| match answer {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    };
    // SAFETY: the texts of that structure end with a zero, and the rest are numbers.
    let told = unsafe {
        done(libc::initgroups(user.pw_name, user.pw_gid as _))?;
        done(libc::setgid(user.pw_gid))?;
        done(libc::setuid(uid))?;
        [
            ("USER", user.pw_name),
            ("LOGNAME", user.pw_name),
            ("HOME", user.pw_dir),
            ("SHELL", user.pw_shell),
        ]
        .map(|(name, text)| (name, CStr::from_ptr(text).to_bytes().to_vec()))
    };
    for (name, text) in told {
        std::env::set_var(name, OsStr::from_bytes(&text));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_a_program_that_the_host_does_not_have_is_said_by_its_name() {
        let why = held("of-nobody").unwrap_err();
        assert_eq!(why.kind(), io::ErrorKind::NotFound);
        assert!(why.to_string().contains("of-nobody"));
    }

    #[test]
    fn l_fr4_the_compositor_never_goes_on_as_somebody_else_than_it_was_told() {
        // SAFETY: takes nothing and cannot fail.
        let own = unsafe { libc::getuid() };
        become_user(own).unwrap();
        // No distribution gives out this number.
        assert!(become_user(u32::MAX - 1).is_err());
    }
}
