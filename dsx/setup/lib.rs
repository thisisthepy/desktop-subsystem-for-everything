//! What a subsystem's setup sets on the computer, for every subsystem alike. Each one gives its
//! own names, words and programs.
//!
//! - `endings` (Windows): what is started before a program of a guest's is ended.
//! - [`firewall`]: who may connect to the servers of a guest, decided at the installation.
//! - `installer` (Windows): the installation that calls an action of the subsystem's package.
//! - `running` (Windows, Linux, macOS): whether a program runs, whoever started it, and on Windows the
//!   programs that run from the folder that is replaced.
//! - [`virtualization`]: what keeps the computer's hypervisor off.
//! - [`virtualization_fix`]: turning it on, once the user approved what changes.
//!
//! The window of a setup program on Windows is C# (`window.mingw/`), which each subsystem compiles
//! into its own setup program. `package.mingw/` makes the package and setup.exe of a subsystem that has
//! programs, a place on the path and no service, with what is in `actions/`. `packages.linux.sh` makes a
//! .deb and an .rpm of a folder of files.
#[cfg(windows)]
#[path = "endings.mingw.rs"]
pub mod endings;
pub mod firewall;
#[cfg(windows)]
#[path = "installer.mingw.rs"]
pub mod installer;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[cfg_attr(windows, path = "running.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "running.linux.rs")]
#[cfg_attr(target_os = "macos", path = "running.macos.rs")]
pub mod running;
pub mod virtualization;
pub mod virtualization_fix;
