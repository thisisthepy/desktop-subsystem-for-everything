//! How DSL shows its notices ([`dsx_window::notice`]): `dsl-open` does, in the user's language, and on Windows over the
//! window of the program that one is about.

use std::path::{Path, PathBuf};

use dsx_window::notice::Own;
use dsx_window::widget_windows::ScreenRect;

use crate::integration::menu;

/// The program that shows them, in the folder of DSL's programs.
pub fn program(programs: &Path) -> PathBuf {
    programs.join(format!("{}{}", menu::OPENER, std::env::consts::EXE_SUFFIX))
}

/// The same, beside this program.
pub fn program_beside() -> PathBuf {
    let own = std::env::current_exe().ok();
    let programs = own.as_deref().and_then(Path::parent);
    program(programs.unwrap_or(Path::new("")))
}

pub fn own() -> Own {
    Own {
        name: "DSL",
        language: menu::language(),
        window_of,
    }
}

#[cfg(windows)]
fn window_of(distribution: &str, number: u64) -> Option<ScreenRect> {
    crate::windows::of_program::window_of(distribution, number)
}

/// The desktop's own notifications and alerts are over no window.
#[cfg(not(windows))]
fn window_of(_: &str, _: u64) -> Option<ScreenRect> {
    None
}
