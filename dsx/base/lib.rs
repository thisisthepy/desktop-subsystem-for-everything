//! Small tools every layer of the shared core uses and that belong to none of them.
//!
//! Nothing here knows which guest runs, and nothing here depends on another package of the
//! core. The plain files are the same on every host; a file with a host's suffix is that
//! host's own.
//!
//! - [`allowed`]: what each app of a guest may use of the host, where its user has switches for that.
//! - [`app_bundle`]: the text of a macOS application bundle's `Info.plist`.
//! - [`background_process`]: starting a helper program without the busy pointer (the starting
//!   part on Windows only).
//! - [`child_probe`]: running this program again, briefly, to ask something of a driver stack
//!   (the running part on Windows only).
//! - [`clock_trace`]: the host's clock paired with the guest's, for the input trace.
//! - [`color`]: colors as the hosts draw them.
//! - [`crc32`]: the CRC-32 that zip archives, PNG images and disk headers keep.
//! - `com_apartment` (Windows): COM for as long as the process runs.
//! - `dbus` (Linux): D-Bus proxies, the desktop portal's requests, and what a failed call means.
//! - [`desktop_entry`]: the text of a freedesktop.org desktop entry.
//! - `folder_access` (Windows): the access lists of folders.
//! - `heap` (Windows, Linux, macOS): giving the host back what this process's heap keeps.
//! - [`hex`]: bytes as lower-case hexadecimal text.
//! - [`hour_format`]: whether the host's time format shows a 24-hour clock.
//! - [`icon_files`]: Windows' and macOS' icon files, made from PNG images.
//! - [`identity`]: the names a subsystem goes by, which the core shows for it.
//! - [`inflate`]: a raw DEFLATE decoder.
//! - [`input_trace`]: a trace of where a touch's time goes on its way to the screen.
//! - [`loaded_modules`]: which libraries a process loaded at each stage, for its log (the
//!   listing on Windows only).
//! - [`log_file`]: the host's own log files, moved aside over a size so each stays bounded.
//! - [`number`]: a number for a text that every build gives alike.
//! - `objc` (macOS): the part of the Objective-C runtime, Foundation and libdispatch the
//!   host calls.
//! - [`own_folder`]: folders that nobody but this user looks into.
//! - [`percent`]: percent-encoded text.
//! - `permissions` (macOS): the user's permission for the camera and the microphone.
//! - [`png`]: PNG images in and out.
//! - `process_states` (Linux, as a guest): which processes' windows the user sees, and which are heard.
//! - [`resize_trace`]: a trace of where the time goes between a window taking a new size and
//!   showing a frame of it.
//! - [`sandbox`]: when a guest is a sandbox, and how its apps are named then.
//! - `security` (macOS): the part of CoreFoundation and Security.framework the host calls.
//! - [`ui_language`]: the fourteen languages a subsystem's own user interface is shown in, and
//!   how the system's display language picks one.
//! - [`ui_text`]: the words every host shows itself, in each of those languages.
//! - `user` (Windows): the host's users, their tokens and the sessions they are signed in to.
//! - `user_folders` (Windows): where a user's own folders are, whoever started the program.
//! - `wait` (Windows): timed waits on kernel objects that never end before their deadline.
//! - [`web_link`]: which links of a guest the host opens in the user's browser.
//! - [`wiped_heap`]: a program's heap whose blocks are overwritten as they are let go of.

pub mod allowed;
pub mod app_bundle;
pub mod background_process;
#[cfg(windows)]
#[path = "blocks_heap.mingw.rs"]
mod blocks_heap;
pub mod child_probe;
pub mod clock_trace;
pub mod color;
#[cfg(windows)]
#[path = "com_apartment.mingw.rs"]
pub mod com_apartment;
pub mod crc32;
#[cfg(target_os = "linux")]
#[path = "dbus.linux.rs"]
pub mod dbus;
pub mod desktop_entry;
#[cfg(windows)]
#[path = "folder_access.mingw.rs"]
pub mod folder_access;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[cfg_attr(windows, path = "heap.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "heap.linux.rs")]
#[cfg_attr(target_os = "macos", path = "heap.macos.rs")]
pub mod heap;
pub mod hex;
pub mod hour_format;
pub mod icon_files;
pub mod identity;
pub mod inflate;
pub mod input_trace;
pub mod loaded_modules;
pub mod log_file;
pub mod number;
#[cfg(target_os = "macos")]
#[path = "objc.macos.rs"]
pub mod objc;
pub mod own_folder;
pub mod percent;
#[cfg(target_os = "macos")]
#[path = "permissions.macos.rs"]
pub mod permissions;
pub mod png;
#[cfg(target_os = "linux")]
#[path = "process_states.linux.rs"]
pub mod process_states;
pub mod resize_trace;
pub mod sandbox;
pub mod secret;
#[cfg(target_os = "macos")]
#[path = "security.macos.rs"]
pub mod security;
pub mod ui_language;
pub mod ui_text;
#[cfg(windows)]
#[path = "user.mingw.rs"]
pub mod user;
#[cfg(windows)]
#[path = "user_folders.mingw.rs"]
pub mod user_folders;
#[cfg(windows)]
#[path = "wait.mingw.rs"]
pub mod wait;
pub mod web_link;
#[cfg(windows)]
#[path = "windows_build.mingw.rs"]
pub mod windows_build;
pub mod wiped_heap;
