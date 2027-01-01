//! How a program of the guest's system talks with the host: a [`Connection`] of the core's, over the driver of the guest's
//! disk (`guest/disk`). Only a program that runs as the system itself is let in.
//!
//! A request for the next message waits in the driver until there is one, so a thread that waits here sleeps, and nothing
//! wakes it but a message, its time, or the connection's end.
//!
//! [`Connection`]: dsx_transport::Connection

#[cfg(windows)]
#[path = "lib.mingw.rs"]
mod inside;
#[cfg(windows)]
pub use inside::Host;
