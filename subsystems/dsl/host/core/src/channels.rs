//! The places where DSL's programs and the guest reach the service of one user: named pipes on
//! Windows and Unix sockets elsewhere. A state has places of its own, so a test's service and
//! the user's are apart, and every program of DSL's finds the service by the state's folder.
//!
//! What the guests' kernels connect to is apart from the rest ([`link`] and [`place`]): on Linux
//! and macOS those sockets are in a folder of their own, the only one its container is let into.

use std::io;
use std::path::{Path, PathBuf};

use dsx_process::contain::Container;
use dsx_process::link_listener::{Carries, LinkListener};

#[cfg(windows)]
#[path = "channels.mingw.rs"]
mod host;
#[cfg(not(windows))]
#[path = "channels.native.rs"]
mod host;

/// Where the service answers DSL's own programs.
pub const SERVICE: &str = "service";

/// Where the program that starts the service hears how that went.
pub const TOLD: &str = "told";

/// The place `name` of the service that keeps its state in `state`, for DSL's own programs.
pub fn place(state: &Path, name: &str) -> String {
    host::place(&whole(state), name)
}

/// The place where a part of the service answers the guest or its kernel's program. The guest
/// knows it as `/dev/host-<name>`.
pub fn link(state: &Path, name: &str) -> String {
    host::link(&whole(state), name)
}

/// [`link`] for one kernel alone: the one that has `number` in this service.
pub fn link_of(state: &Path, number: u64, name: &str) -> String {
    link(state, &format!("{number}-{name}"))
}

/// Who connects to a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// The user's programs, outside the kernel's container.
    User,
    /// The kernel's process too, in its container.
    Guest,
}

/// Listens at `place`, for `caller`.
pub fn bind(place: &str, carries: Carries, caller: Caller) -> Result<LinkListener, String> {
    let said = |why: io::Error| format!("{place}: {why}");
    let inside = match caller {
        Caller::User => None,
        Caller::Guest => Some(
            crate::container::name()
                .and_then(|name| Container::identity(&name))
                .map_err(said)?,
        ),
    };
    LinkListener::bind(place, carries, inside.as_deref()).map_err(said)
}

/// Makes the folders the places are in, which only the user may look into.
pub fn make_folders(state: &Path) -> io::Result<()> {
    host::make_folders(&whole(state))
}

/// The state's folder, however a program names it.
fn whole(state: &Path) -> PathBuf {
    std::path::absolute(state).unwrap_or_else(|_| state.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr7_each_state_has_places_of_its_own_that_every_program_finds() {
        let here = std::env::current_dir().unwrap();
        let one = Path::new("one");
        assert_eq!(place(one, SERVICE), place(&here.join("one"), SERVICE));
        assert_ne!(place(one, SERVICE), place(Path::new("two"), SERVICE));
        assert_ne!(place(one, SERVICE), place(one, TOLD));
        assert_ne!(place(one, SERVICE), link(one, SERVICE));
        assert_ne!(link_of(one, 1, SERVICE), link_of(one, 2, SERVICE));
        if cfg!(unix) {
            // The container is let into the folder of the one, where the other is not.
            let folder = |place: &str| Path::new(place).parent().map(Path::to_owned);
            assert_ne!(folder(&place(one, SERVICE)), folder(&link(one, SERVICE)));
        }
    }
}
