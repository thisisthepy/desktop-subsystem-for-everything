//! What a host's user knows a guest's apps by.
//!
//! - `admin` (the feature of that name): the small service that does what needs an administrator, while it is asked.
//! - `consent` (Windows, the feature of that name): how the person at the computer is asked for their consent.
//! - `programs` (Windows): a program of its own for each app, with the app's name and icon.
//! - `groups` (Windows): what an app's window and processes are children of, for one row in the task manager.
//!
//! `group.rs` is the program that an app's others are below, which a subsystem ships under a name of its own.

#[cfg(feature = "admin")]
pub mod admin;
#[cfg(all(
    windows,
    feature = "consent",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "consent.mingw.rs"]
pub mod consent;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "groups.mingw.rs"]
pub mod groups;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "programs.mingw.rs"]
pub mod programs;
