//! A profile for each distribution in the host's terminal program, which opens its shell in the
//! home folder. What a profile holds and how it is written is the core's
//! ([`dsx_process::terminal`]); which profiles there are, for the user's distributions, is here.
//!
//! They are written as a distribution is installed or removed, and looked at again as DSL starts,
//! since a DSL that is installed again finds the distributions of before.

use std::path::Path;

use dsx_process::terminal::{profile, TerminalProfile};

use crate::distros::display_name;
use crate::publisher;

#[cfg_attr(windows, path = "terminal_profiles.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "terminal_profiles.linux.rs")]
#[cfg_attr(target_os = "macos", path = "terminal_profiles.macos.rs")]
mod host;

#[cfg(target_os = "macos")]
pub use host::open;

/// DSL's name in a profile, and on Windows the folder of its fragment. A removal of DSL knows it too.
const PRODUCT: &str = "DSL";

/// Has the user's terminal program list the distributions `ids` and no others of DSL's. Another
/// state than the user's own, as a test has, is nothing the user's terminal lists.
pub fn follow(state: &Path, ids: &[String]) -> Result<(), String> {
    if crate::places::state().is_none_or(|own| own != state) {
        return Ok(());
    }
    let own = std::env::current_exe().map_err(|why| why.to_string())?;
    let dsl = own.with_file_name(format!("dsl{}", std::env::consts::EXE_SUFFIX));
    // A publisher may want none.
    let ids: Vec<String> = (ids.iter())
        .filter(|id| publisher::read(state, id).in_terminal)
        .cloned()
        .collect();
    host::follow(state, &dsl, &ids).map_err(|why| format!("the terminal's profiles: {why}"))
}

/// The profile of the distribution `id`. `state` is told only when it is not the user's own.
fn of(dsl: &Path, state: Option<&Path>, id: &str, icon: &str, folder: &str) -> TerminalProfile {
    let mut command = vec![dsl.to_string_lossy().into_owned()];
    if let Some(state) = state {
        command.extend(["--state".to_owned(), state.to_string_lossy().into_owned()]);
    }
    command.extend(["shell", "-d", id, "--cd", "~"].map(str::to_owned));
    profile(PRODUCT, &display_name(id), command, icon, folder)
}
