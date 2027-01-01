//! The guest's side of DSL's integration with the host: a distribution's apps for the host's
//! start menu, its sound and its files.
//!
//! - [`apps`], [`icons`], [`mime`], [`exec`]: what a distribution's `.desktop` files say.
//! - [`browser`], `links`: opens a link of a program, with a browser of the distribution's or the host's.
//! - `path`: what a path is on the other side.
//! - `door`: where these ask the host.
//! - [`user`]: the distribution's user, who the host's user is there.
//! - `sound`: the server its apps play and record with.
//! - `watch`: tells the host the apps of every distribution, now and as packages change them, and
//!   passes on what the host opens. It is a thread of the guest's first program, since no program
//!   of DSL's stays running in a distribution.
//! - `open`: opens an app, in the distribution, for as long as that takes.
//! - `installed`: tells the host what the user installed.
//! - `starts`: tells the host which files a start may run.
//! - `shares`: the host's folders and drives in a distribution.
//! - [`proxy`]: what tells a distribution's programs of the host's proxy.
//! - [`session`]: what the programs of a shell find of a desktop, with nothing of it running before.
//! - [`units`]: how a distribution's systemd starts these when they are asked for.

pub mod apps;
pub mod browser;
#[cfg(target_os = "linux")]
#[path = "door.linux.rs"]
pub mod door;
pub mod exec;
pub mod icons;
#[cfg(target_os = "linux")]
#[path = "installed.linux.rs"]
pub mod installed;
#[cfg(target_os = "linux")]
#[path = "links.linux.rs"]
pub mod links;
pub mod mime;
#[cfg(target_os = "linux")]
#[path = "open.linux.rs"]
pub mod open;
#[cfg(target_os = "linux")]
#[path = "path.linux.rs"]
pub mod path;
pub mod proxy;
#[cfg(target_os = "linux")]
#[path = "root.linux.rs"]
pub mod root;
pub mod session;
#[cfg(target_os = "linux")]
#[path = "shares.linux.rs"]
pub mod shares;
#[cfg(target_os = "linux")]
pub mod sound;
#[cfg(target_os = "linux")]
#[path = "starts.linux.rs"]
pub mod starts;
pub mod tree;
pub mod units;
pub mod user;
#[cfg(target_os = "linux")]
#[path = "watch.linux.rs"]
pub mod watch;

/// What this build calls itself to the host.
pub const BUILD: &str = concat!("dsl-integration ", env!("CARGO_PKG_VERSION"));

/// The folder of a distribution that has the sockets its systemd listens on for the host.
pub const SOCKETS: &str = "/run/dsl";

/// The socket an app is opened through, in [`SOCKETS`].
pub const OPEN_SOCKET: &str = "integration.socket";

/// The link that is there once somebody listens on [`OPEN_SOCKET`].
pub const OPEN_READY: &str = "integration.ready";
