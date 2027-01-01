//! DSL's Wayland compositor. It runs in each distribution, takes the place a desktop's
//! compositor has there, and composes nothing: every window of a guest app is a window of the
//! host, which moves, sizes and stacks it. This program tells the host what windows there are
//! and hands over their frames, and tells the apps what the host's user does.
//!
//! What it knows without a window system is in the plain modules; the Wayland and X11 sides are
//! for Linux alone, as is the program.

pub mod apps;
pub mod away;
pub mod clips;
pub mod clock;
pub mod frame;
pub mod gfx;
pub mod keymap;
pub mod loans;
pub mod maximize;
pub mod paint;
pub mod picture;
pub mod text;
pub mod units;

#[cfg(target_os = "linux")]
#[path = "server.linux.rs"]
pub mod server;
