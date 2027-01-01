//! The X server that a distribution without one of its own shows its X11 apps with
//! (`subsystems/dsl/guest/x11/`).
//!
//! It stays files of the host, beside this program, and the guest is shown their folder: nothing of it is
//! in anybody's memory until an X11 app starts, and nothing of it is written to a distribution.

use std::path::Path;

use dsl_base_protocol::{X_SERVER, X_SERVER_FOLDER};

use crate::parts::{Given, Part, Running};

/// The part, which only says where the folder is.
#[derive(Default)]
pub struct XServer;

/// What the kernel's process starts with, when the server is in `folder`.
fn given(folder: &Path) -> Result<Given, String> {
    if !folder.join(X_SERVER).is_file() {
        return Err(format!(
            "{} is not there, so X11 apps open only in a distribution with an X server of its own",
            folder.join(X_SERVER).display()
        ));
    }
    let folder = format!("{X_SERVER_FOLDER}={}", folder.display());
    Ok(Given {
        arguments: vec!["--system-folder".to_owned(), folder],
        ..Given::default()
    })
}

impl Part for XServer {
    fn name(&self) -> &'static str {
        "x-server"
    }

    /// The guest starts without it all the same.
    fn prepare(&mut self, _running: &Running<'_>) -> Result<Given, String> {
        let own = std::env::current_exe().map_err(|why| why.to_string())?;
        Ok(
            given(&own.with_file_name(X_SERVER_FOLDER)).unwrap_or_else(|why| {
                eprintln!("dsl-hostd: {why}");
                Given::default()
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_the_guest_is_shown_the_x_server_that_is_installed() {
        let folder = std::env::temp_dir().join(format!("dsl-x-server-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir(&folder).unwrap();
        let why = given(&folder).unwrap_err();
        assert!(why.contains("Xwayland is not there"), "{why}");
        std::fs::write(folder.join(X_SERVER), "a program").unwrap();
        let word = format!("x-server={}", folder.display());
        let given = given(&folder).unwrap();
        assert_eq!(given.arguments, ["--system-folder", word.as_str()]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
