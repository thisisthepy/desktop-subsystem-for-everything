//! The run of `dsl features tidy` that the host's own scheduler makes on the day on which something goes that nobody
//! uses ([`dsx_process::maintenance`]).

use std::path::Path;

use dsx_process::maintenance::{Maintenance, Whose};
use sha2::{Digest, Sha256};

use crate::{layout, places};

/// The program, which on Windows is one without a window: `dsl` would have one for a moment.
#[cfg(windows)]
const PROGRAM: &str = "dsl-open";
#[cfg(not(windows))]
const PROGRAM: &str = "dsl";

/// What the program is told.
fn words(state: &str) -> Vec<String> {
    #[cfg(windows)]
    let words = ["--tidy", state];
    #[cfg(not(windows))]
    let words = ["--state", state, "features", "tidy"];
    words.map(str::to_owned).into()
}

/// Setup removes the tasks of all users by these names.
#[cfg(windows)]
fn users() -> String {
    let user = dsx_base::user::current_user_sid().unwrap_or_default();
    format!("DSL unused features {user}")
}

#[cfg(target_os = "macos")]
fn users() -> String {
    "org.thisisthepy.dsl.unused-features".to_owned()
}

#[cfg(target_os = "linux")]
fn users() -> String {
    "dsl-unused-features".to_owned()
}

/// The name of the task: the user has one, and each state of a test's another.
fn name(state: &Path) -> String {
    match places::state().as_deref() == Some(state) {
        true => users(),
        false => {
            let sum = Sha256::digest(state.to_string_lossy().as_bytes());
            let sum: String = sum[..4].iter().map(|byte| format!("{byte:02x}")).collect();
            format!("{}-{sum}", users())
        }
    }
}

/// DSL's for what is in `state`.
pub(crate) fn of(state: &Path) -> Result<Maintenance, String> {
    let own = std::env::current_exe().map_err(|why| why.to_string())?;
    let folder = own.parent().ok_or("this program is in no folder")?;
    let state_word = state.to_str().ok_or("the folder of the state is no text")?;
    Ok(Maintenance {
        name: name(state),
        whose: Whose::User,
        what: "Remove what no program of a distribution used for long from the disk",
        program: folder.join(format!("{PROGRAM}{}", std::env::consts::EXE_SUFFIX)),
        arguments: words(state_word),
        note: layout::maintenance(state),
    })
}
