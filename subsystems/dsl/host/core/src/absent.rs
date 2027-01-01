//! An app that the user opens while nothing of it is on this computer and there is no connection: the user is told
//! before anything of the guest runs, with how much is to come, and it opens once there is a connection.

use std::path::Path;

use dsx_window::notice_connected;

use crate::integration::menu;
use crate::{features, notices, system_pieces};

/// Whether to open `app` of a distribution: at once when some of it is here or the computer has a connection, and
/// else as soon as it has one. False when the user cancels.
pub fn may_open(state: &Path, programs: &Path, id: &str, app: &str) -> Result<bool, String> {
    let Some(bytes) = features::absent(state, id, app) else {
        return Ok(true);
    };
    let name = menu::label(state, id, app);
    let reconnects = system_pieces::reconnects().map_err(|why| why.to_string())?;
    notice_connected::may_open(&reconnects, &notices::program(programs), &name, bytes)
}
