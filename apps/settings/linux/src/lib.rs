//! DSX Settings for Linux: every system DSX runs, and what it sees of the host, in the style of
//! GNOME Settings.
//!
//! The app asks each subsystem's own program ([`subsystem`]) for everything it shows, reads the
//! JSON that program prints ([`report`]) and has it make each change. It checks, stores and works
//! out nothing of its own. Its texts are the ones the apps of the other hosts have ([`texts`]).
//! The subsystem's program updates it as well ([`update`]), and installs another system ([`install`]). The
//! first settings are gone through step by step ([`guide`]).
//!
//! Only the window ([`ui`]) needs GTK 4 and libadwaita, and only Linux builds it. Everything else
//! builds and tests on any host, without a display.

pub mod guide;
pub mod install;
pub mod report;
pub mod subsystem;
pub mod texts;
pub mod update;

#[cfg(target_os = "linux")]
pub mod ui;

/// The app's ID: its D-Bus name, its `.desktop` file and its icon.
pub const APP_ID: &str = "io.github.thisisthepy.DSX.Settings";
