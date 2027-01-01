//! macOS: Terminal opens a window for the distribution's profile ([`terminal_profiles`]).

use std::path::Path;

use crate::terminal_profiles;

pub fn open(program: &Path, state: &Path, id: &str) -> Result<(), String> {
    terminal_profiles::open(program, state, id)
}
