//! Files: where the host keeps its own, safe access to a folder a user can change, and the
//! user's folders shared with the guest.
//!
//! - [`bytes`]: bytes that are read from any place on, wherever they are.
//! - [`pieces`] (Windows, Linux and macOS): a file whose content comes a piece at a time, once it is
//!   asked for, and goes again.
//! - [`paths`]: where the host keeps its files, a port each host fills in.
//! - [`file_write`]: writing a file so that a reader never sees half of it.
//! - [`file_names`]: a name a user reads, made into a file's name every host takes.
//! - [`disk_image`]: the disk in a raw image, a VHD or a VHDX, read and written.
//! - `host_disk` (Windows, Linux and macOS): opens the file or the device of a disk for a guest, with the
//!   administrator's consent for a device.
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
//! - [`lock`]: a file that one process at a time holds, for as long as it runs
//!   at the most.
//! - [`passing`]: a connection between two processes that carries open files beside bytes.
//! - [`plain_file`]: writing on at the end of a file without following a link in its place.
//! - `held_folder` (Windows): a folder held open from the root of its drive down while a service
//!   works in it.
//! - `safe_fs` (Windows): file operations a service running as SYSTEM makes in a folder its
//!   user can change, and [`safe_paths`], the path comparisons they check with and the names no
//!   file can take on some hosts.
//! - `user_rights` (Windows): what a user may do to a file, who need not be signed in.

pub mod bytes;
pub mod disk_image;
pub mod errno;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod feature_book;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod feature_store;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod features;
pub mod file_names;
pub mod file_share;
pub mod file_write;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod folder;
pub mod folder_stream;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod folder_watch;
pub mod guest_view;
#[cfg(windows)]
#[path = "held_folder.mingw.rs"]
pub mod held_folder;
pub mod held_folders;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod host_disk;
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
pub mod lock;
#[cfg(any(
    windows,
    target_os = "linux",
    target_os = "macos",
    target_os = "android"
))]
pub mod passing;
pub mod paths;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod pieces;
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
