//! Devices behind the guest's HAL: what the host lends the guest, and each host's way of
//! reaching it.
//!
//! The plain files hold what every host shares: the device's rules, the messages it takes and
//! the state it keeps. A file with a host's suffix reaches that host's own device (`.mingw.rs`
//! Windows, `.linux.rs` Linux, `.macos.rs` macOS) and appears as the module `host` of the
//! device it serves. When two hosts reach a device with the same kind of call, the plain file
//! keeps all but the call itself, as a function that takes the call from the host.
//!
//! - [`allowed`]: a camera or the microphone for one process of the guest, where each app has switches.
//! - [`app_audio`]: each app's sound under its own name and volume in the host's mixer.
//! - [`audio`]: the guest's sound on the host's output device, and the host's microphone in the
//!   guest.
//! - [`bluetooth`]: the host's Bluetooth, lent to the apps in the guest through the guest's
//!   Bluetooth HAL while they use it.
//! - [`camera`]: the host's cameras, used by the apps in the guest.
//! - [`cellular`]: the host's cellular modem, lent to the guest for text messages: which messages
//!   cross, once each, and when a guest has telephony at all.
//! - `capability_access` (Windows): the user's privacy switches for the camera, the location
//!   and the microphone, followed as Windows changes them.
//! - [`connection`]: what the host is on the internet by, which the guest shows its apps as its
//!   own connection.
//! - [`display_refresh`]: how fast the user's monitors refresh, which the guest's display
//!   follows.
//! - [`dns_servers`]: the DNS servers that resolver asks.
//! - [`dns_servers`]: the DNS servers that resolver asks.
//! - [`gamepads`]: the host's game controllers, which the guest shows its apps as gamepads.
//! - [`geocode`]: address lookups of the guest's apps, answered from the administrative
//!   boundaries the host keeps ([`boundaries`]).
//! - [`graphics_memory`]: the graphics memory the host shares with the guest, and the rule by
//!   which it grows and shrinks, and [`graphics_link`] that memory where the guest's kernel is a
//!   program of the host, which the renderer takes as `lent_graphics` says; [`graphics_state`]: what the user's renderer runs on;
//!   [`renderer_memory`]: what the renderer holds, as it counts it.
//! - [`host_certificates`]: the root certificates a user or an administrator added to the host,
//!   which the guest trusts beside its own.
//! - [`iio_scan`]: how a Linux IIO sensor's buffer lays out its samples, which the Linux
//!   sensors read.
//! - [`location`]: the host's location, which the guest's GNSS HAL gives its apps.
//! - [`power`]: the host's power, sleep and memory pressure, which every guest follows, and
//!   the hub that hands them to every guest's session.
//! - [`host_name`]: the computer's name, which a guest of Linux's is called by.
//! - [`proxied`]: whether the host's user goes through a proxy, for a guest that is told of nothing else.
//! - [`print`]: the documents apps in the guest print, which the host prints, and
//!   [`print_region`], what the memory of one looks like.
//!   [`print_job`] is one job's line between the host's print dialog and the guest, and
//!   [`print_link`] the memory of each document where the guest's kernel is a program of the host.
//! - [`render_gpu`]: which GPU the user wants the host renderer on, and the request for it.
//! - [`sensors`]: the host's motion, light and environment sensors, read by the guest's sensors
//!   HAL.
//! - [`self_run`]: what a HAL asks of a child of its own program, which every program serving
//!   the HALs answers.
//! - [`time_zone`]: the host's time zone, which a guest shows its time in.
//! - [`video`]: the guest's video, decoded on the host's hardware decoder, with
//!   [`video_keyframe`], [`video_layout`], [`video_nal`], [`video_restore`] and [`video_slots`].
//! - [`web_connections`]: connections to the web that the host's own library keeps from one question to the next.

pub mod allowed;
pub mod app_audio;
pub mod audio;
pub mod bluetooth;
pub mod boundaries;
pub mod camera;
pub mod cellular;
pub mod clipboard;
pub mod clipboard_formats;
#[cfg(windows)]
#[path = "clipboard_window.mingw.rs"]
pub mod clipboard_window;
// The user's privacy switches for a device, which Windows keeps in the registry.
#[cfg(windows)]
#[path = "capability_access.mingw.rs"]
pub mod capability_access;
pub mod connection;
pub mod display_refresh;
pub mod dns_servers;
#[cfg(target_os = "linux")]
#[path = "file_watch.linux.rs"]
mod file_watch;
pub mod gamepads;
pub mod geocode;
pub mod graphics_link;
pub mod graphics_memory;
pub mod graphics_state;
pub mod host_certificates;
pub mod host_name;
pub mod iio_scan;
#[cfg(any(windows, unix))]
pub mod lent_graphics;
pub mod location;
#[cfg(target_os = "macos")]
#[path = "notification.macos.rs"]
mod notification;
pub mod power;
pub mod print;
pub mod print_job;
pub mod print_link;
pub mod print_region;
pub mod proxied;
pub mod render_gpu;
pub mod renderer_memory;
pub mod self_run;
pub mod sensors;
pub mod stream_costs;
pub mod time_zone;
pub mod video;
pub mod video_keyframe;
pub mod video_layout;
pub mod video_nal;
#[cfg(any(test, feature = "pattern-video"))]
pub mod video_pattern;
pub mod video_restore;
pub mod video_slots;
pub mod web_connections;
