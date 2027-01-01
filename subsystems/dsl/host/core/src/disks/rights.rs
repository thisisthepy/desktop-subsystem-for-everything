//! A device that only an administrator may open, for the service, which has no more rights than the user.
//!
//! The service listens at a place that is made for one device alone, and the `dsl` command that the user typed
//! has the host ask for the rights ([`bring`]). Who has them then opens the device, if it is one that a guest
//! may have, and gives the open one there. They are not kept: no program that has them is left, and the
//! kernel's process never has them.

use std::path::Path;

use dsx_files::host_disk::Held;
use dsx_process::link_listener::LinkListener;
use dsx_transport::Listener;

use crate::channels;

#[cfg(windows)]
#[path = "rights.mingw.rs"]
mod host;
#[cfg(not(windows))]
#[path = "rights.native.rs"]
mod host;

/// Has the device `disk` opened with an administrator's rights, which the host asks the user for, and given to
/// the service at `place` after `key`.
pub fn bring(disk: &str, place: &str, key: &[u8]) -> Result<(), String> {
    host::bring(disk, place, key)
}

/// What the `dsl` command does that [`bring`] started with those rights, with the words after
/// [`LEND`]. Another host needs no such program.
pub fn lend(words: &[&str]) -> Result<(), String> {
    host::lend(words)
}

/// The word that [`bring`] starts the `dsl` command with on Windows.
pub const LEND: &str = "lend-disk";

/// Listens for one device, has `ask` bring it, which gets the place and the key, and gives it.
pub fn wait_for(
    state: &Path,
    ask: impl FnOnce(&str, &[u8]) -> Result<(), String>,
) -> Result<Held, String> {
    let mut key = [0; 16];
    getrandom::getrandom(&mut key).map_err(|why| why.to_string())?;
    let name = format!("disk-{}", hex(&key[..8]));
    let place = channels::place(state, &name);
    let mut listener =
        LinkListener::bind_for_administrators(&place).map_err(|why| format!("{place}: {why}"))?;
    let closer = listener.closer();
    std::thread::scope(|scope| {
        let taking = scope.spawn(move || {
            let mut from = listener.accept_given().map_err(|why| why.to_string())?;
            Held::take(&mut from).map_err(|why| why.to_string())
        });
        let asked = ask(&place, &key);
        // Whoever brings it is done by now, and nobody else comes.
        closer.close();
        let taken = taking
            .join()
            .unwrap_or_else(|_| Err("its thread ended".to_owned()));
        asked?;
        match taken? {
            (said, held) if said == key => Ok(held),
            _ => Err("another program gave a disk that nobody asked for".to_owned()),
        }
    })
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr16_a_device_that_nobody_allowed_does_not_come() {
        let state = std::env::temp_dir().join(format!("dsl-rights-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        channels::make_folders(&state).unwrap();
        let refused = wait_for(&state, |_, _| {
            Err("an administrator did not allow it".into())
        });
        assert_eq!(refused.unwrap_err(), "an administrator did not allow it");
        // One that says it did, and gave none.
        assert!(wait_for(&state, |_, _| Ok(())).is_err());
        std::fs::remove_dir_all(state).unwrap();
    }
}
