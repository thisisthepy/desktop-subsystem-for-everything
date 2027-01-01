//! A connection between two processes of the host, or of the guest, that carries open files beside
//! bytes.

#[cfg(windows)]
#[path = "passing.mingw.rs"]
mod host;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android"))]
#[path = "passing.posix.rs"]
mod host;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android"))]
pub use host::file_from;
pub use host::Passing;

/// The longest message, which has room for two of the guest's longest paths.
pub const LONGEST: usize = 256 << 10;
