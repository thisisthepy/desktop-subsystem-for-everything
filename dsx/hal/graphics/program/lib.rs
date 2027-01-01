//! The graphics renderer as a program of its own, and the window manager's side that starts it.
//!
//! The guest's processes send their Vulkan calls to the host's renderer (gfxstream, `dsx-gfx-sys`),
//! which runs them on the host's GPU. It is linked into a program apart from the window manager,
//! so a crash in it, or in the GPU driver under it, ends that program alone: the windows stay
//! with their last frame, and the renderer is started again.
//!
//! - [`supervise`]: what every host shares of starting it, hearing of its end and giving it the
//!   guest's connections.
//! - [`words`]: the GPU asked for and the GPU it runs on, in the messages between the two.
//! - [`vulkan_driver`]: which Vulkan of the host it runs on.
//! - [`held`]: what it holds in memory, for the log.
//! - `client` and `process`: the two sides on this host.
//!
//! A subsystem gives its names ([`names::use_names`]) and its way of listening for the guest; its
//! renderer program is a `main` that calls `process::run`.

pub mod copying;
pub mod held;
pub mod names;
pub mod supervise;
pub mod vulkan_driver;
pub mod words;

#[cfg(windows)]
#[path = "adapter.mingw.rs"]
pub mod adapter;
#[cfg(windows)]
#[path = "client.mingw.rs"]
pub mod client;
#[cfg(windows)]
#[path = "committed.mingw.rs"]
pub mod committed;
#[cfg(windows)]
#[path = "lent.mingw.rs"]
pub mod lent;
#[cfg(windows)]
#[path = "process.mingw.rs"]
pub mod process;
#[cfg(windows)]
#[path = "reservations.mingw.rs"]
mod reservations;

use dsx_transport::Connection;

/// What the guest connected for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GraphicsStreamKind {
    /// A thread's graphics commands, and their answers. The thread is of the guest's own system,
    /// which shows the pictures of every app, or of an app where nothing tells the two apart.
    Command,
    /// The same of an app: it may use the pictures its process made or was handed, and shows none.
    App,
    /// What a process keeps open for as long as it lives, and is given its number on.
    ProcessPipe,
    /// The guest's kernel lends the renderer memory of its own on it.
    Memory,
}

/// What draws the guest's graphics streams.
pub trait GraphicsRenderer: Send + Sync + 'static {
    /// Serves a connection of the given kind until its other side ends it, or an error.
    fn serve_stream(
        &self,
        kind: GraphicsStreamKind,
        connection: Box<dyn Connection>,
    ) -> Result<(), String>;
}
