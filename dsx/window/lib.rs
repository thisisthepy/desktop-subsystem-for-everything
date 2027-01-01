//! The shared core's window layer: one host window for each guest window, and what the user
//! does in it.
//!
//! - [`accessibility`]: the accessibility tree of a task's window, as a host accessibility
//!   client reads it.
//! - `app_window` (Windows): what passes from the user to the guest through a task's window:
//!   keys, text input and the pointer lock.
//! - [`app_windows`]: a user's window settings for each app, and what a task's window does
//!   with them.
//! - [`ax`]: what a node of a task's tree is to macOS' accessibility clients, and what their
//!   actions ask of the guest.
//! - [`compositor`]: the rules a task window's frames follow on their way to the screen.
//! - [`drag`]: files and text an app drags out of its window onto the host.
//! - [`guest_model`]: what one guest gives the window layer, its name, its display's numbers
//!   and the facts about its apps.
//! - [`ime`]: text input through the host's input method in a task's window.
//! - [`input`]: what the mouse, a finger or a pen does in a task's window, as the guest task
//!   receives it.
//! - [`keys`]: key input in a task's window, as the guest task receives it.
//! - [`key_map`]: a user's map of keys, mouse buttons and controller buttons to touches on a
//!   game's window, its profiles, its file and its editor.
//! - [`key_map_follow`]: how a host's windows keep up with the user's key maps on the
//!   subsystem's service.
//! - [`key_map_hud`]: how the key map's hints, notes, title bar cells and editor look, as a
//!   list of drawing primitives every host draws.
//! - [`key_map_overlay`]: the key map's overlay painted as pixels, for a host that draws it
//!   on the CPU.
//! - [`key_map_windows`]: what every host's window code does with the key maps of its task
//!   windows.
//! - [`links`]: opens the web links of a guest's programs in the user's default browser.
//! - [`media`]: what a window's media buttons show of an app's media session, and what they
//!   ask of it.
//! - [`notice`]: tells the user that something waits for the internet, and hears what they choose. [`notice_waiting`]
//!   does so for the programs that wait for a part of their system, and [`notice_connected`] for what is opened while
//!   it is not on this computer. [`notice_board`] keeps those of a service that runs in no session of the user's.
//! - [`pointer_lock`]: the mouse held for an app that holds pointer capture.
//! - [`program_names`]: the names a window program goes by where each has its own windows
//!   (macOS): its Objective-C classes, threads and log lines.
//! - [`records`]: where the small records the window layer keeps for an app are kept, as the
//!   subsystem says.
//! - [`screenshot`]: the picture a screenshot of a window takes, and the name it is saved
//!   under.
//! - `shell_link` (Windows): the shortcuts of the start menu, written and read.
//! - [`stack_tray`]: the rules of the subsystem's own icon in the notification area: its menu,
//!   its tooltip, and what [Stop all] and [Start] do.
//! - [`still_frames`]: when a stream of frames has stopped, with one timer and no cost per
//!   frame.
//! - [`tasks`]: a guest's app tasks as their windows know them, and what the host asks of the
//!   guest about them.
//! - [`text_edit`]: where two versions of a text differ, as an editor tells the other side
//!   what a person typed.
//! - [`touch_gestures`]: whether the user's window manager can turn the host's own touch
//!   gestures off while a task window is in front.
//! - [`window_words`]: what some guests say of their windows and hear of them, beyond a task's
//!   own words: where a window is on the desktop, and what an app asks of its window.
//! - [`tree_watch`]: when a task window reads its guest's accessibility tree, and the watch that
//!   reads it.
//! - [`window_manager`]: keeping a user's window manager running while their guest runs.
//! - Windows only: [`foreground`] (passing the right to take the foreground to the window
//!   manager), [`scheduling`] (keeping the window code off efficiency scheduling),
//!   [`single_instance`] (one window manager per session), [`window_monitors`] (the monitors a
//!   window can open on) and [`window_names`] (the names other processes find the windows by).
//! - [`widget_stacks`]: widgets placed one over another, one shown at a time.
//! - [`widget_windows`]: the guest's widgets as borderless windows on the user's desktop.
//! - [`widgets`]: the widgets and their frames as a host keeps them, and the checks they pass.
//!
//! This layer names no guest and no subsystem. The rest of the window code still lives in the
//! subsystem and moves here a piece at a time.

pub mod accessibility;
#[cfg(windows)]
#[path = "app_window.mingw.rs"]
pub mod app_window;
pub mod app_windows;
pub mod ax;
pub mod background_apps;
pub mod compositor;
pub mod drag;
pub mod flyout;
#[cfg(windows)]
#[path = "foreground.mingw.rs"]
pub mod foreground;
pub mod gestures;
pub mod guest_model;
pub mod ime;
pub mod input;
pub mod key_map;
pub mod key_map_follow;
pub mod key_map_hud;
pub mod key_map_icons;
pub mod key_map_overlay;
pub mod key_map_theme;
pub mod key_map_windows;
pub mod keys;
pub mod links;
pub mod media;
pub mod notice;
pub mod notice_board;
pub mod notice_connected;
pub mod notice_waiting;
#[cfg(target_os = "macos")]
#[path = "objc.macos.rs"]
pub mod objc;
pub mod pointer_lock;
pub mod program_names;
pub mod records;
#[cfg(windows)]
#[path = "scheduling.mingw.rs"]
pub mod scheduling;
pub mod screenshot;
#[cfg(windows)]
#[path = "shell_link.mingw.rs"]
pub mod shell_link;
#[cfg(windows)]
#[path = "single_instance.mingw.rs"]
pub mod single_instance;
pub mod stack_tray;
pub mod still_frames;
pub mod tasks;
pub mod text_edit;
pub mod touch_gestures;
pub mod tree_watch;
pub mod ui_automation;
pub mod ui_text;
pub mod widget_stacks;
pub mod widget_windows;
pub mod widgets;
pub mod window_manager;
#[cfg(windows)]
#[path = "window_monitors.mingw.rs"]
pub mod window_monitors;
#[cfg(windows)]
#[path = "window_names.mingw.rs"]
pub mod window_names;
pub mod window_words;
pub mod wm;
