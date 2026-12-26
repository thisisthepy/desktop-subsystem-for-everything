//! Files: where the host keeps its own, safe access to a folder a user can change, and the
//! user's folders shared with the guest.
//!
//! - [`paths`]: where the host keeps its files, a port each host fills in.
//! - [`file_write`]: writing a file so that a reader never sees half of it.
//! - [`file_names`]: a name a user reads, made into a file's name every host takes.
//! - [`errno`]: Linux's error numbers, which the guest is told.
//! - [`file_share`]: which of the user's host folders are in the guest's shared storage, and
//!   each host's way of finding those folders and acting as their user.
//! - [`guest_view`]: the guest's whole file tree, shown to the host's programs by path, served
//!   by a program of the guest with its user's rights.
//! - [`folder`] (Windows, Linux and macOS): the same folders as a file system of the guest's kernel,
//!   which runs as a host process and calls the host for each file.
//! - [`folder_watch`] (Windows, Linux and macOS): hears what comes, goes or is replaced in a
//!   folder, from the host, with no timer.
//! - [`image`]: disk images and tarballs of a guest's files, made and read without the host's programs.
//! - `lent_file` (Windows): a part of a file that a guest's program lends a program of the host.
//! - [`passing`]: a connection between two processes that carries open files beside bytes.
//! - [`plain_file`]: writing on at the end of a file without following a link in its place.
//! - `held_folder` (Windows): a folder held open from the root of its drive down while a service
//!   works in it.
//! - `safe_fs` (Windows): file operations a service running as SYSTEM makes in a folder its
//!   user can change, and [`safe_paths`], the path comparisons they check with and the names no
//!   file can take on some hosts.
//! - `user_rights` (Windows): what a user may do to a file, who need not be signed in.

pub mod errno;
pub mod file_names;
pub mod file_share;
pub mod file_write;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod folder;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod folder_watch;
pub mod guest_view;
#[cfg(windows)]
#[path = "held_folder.mingw.rs"]
pub mod held_folder;
pub mod held_folders;
pub mod image;
#[cfg(windows)]
#[path = "lent_file.mingw.rs"]
pub mod lent_file;
#[cfg(any(
    windows,
    target_os = "linux",
    target_os = "macos",
    target_os = "android"
))]
pub mod passing;
pub mod paths;
pub mod plain_file;
#[cfg(windows)]
#[path = "safe_fs.mingw.rs"]
pub mod safe_fs;
pub mod safe_paths;
#[cfg(windows)]
#[path = "user_rights.mingw.rs"]
pub mod user_rights;
#[cfg(windows)]
#[path = "winfsp.mingw.rs"]
pub mod winfsp;
