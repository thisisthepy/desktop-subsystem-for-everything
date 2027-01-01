//! The rules a task window's frames follow on their way to the screen.
//!
//! [`display_model`] holds a guest's own numbers the rest work with,
//! [`caption`] lays out and draws the title bar a window draws over its app,
//! [`caption_icon`] whether its icon stands out against it, [`caption_names`] what a screen
//! reader hears for each of its buttons, and [`caption_pieces`] splits it so
//! its buttons move with the window's content in a resize,
//! [`blank_windows`] closes a window that outlived a window manager restart but only shows an
//! empty frame, [`early_frames`] keeps a task's first frames until its window host connects,
//! [`frame_buffers`] keeps a window's buffers at one size while it is resized,
//! [`frame_follow`] keeps a window at the size of the frame it shows, and [`grown_window`]
//! where a window that has grown shows its last frame until the app draws at its new size,
//! [`frame_requests`] asks the guest for a task's frame when a window has none yet,
//! [`idle_device`] says when the graphics device is let go of and made again,
//! [`manager_looks`] when a window manager next looks at its windows' timers,
//! [`overlay_windows`] where an app's overlay windows go on the desktop,
//! [`memory_frames`] the frames whose pixels are in memory this process reads,
//! [`read_back_frames`] turns a frame the renderer read back into the order a surface takes,
//! [`resize_latency`] measures how long a resized window waits for a frame of its new size,
//! [`resize_pacing`] sends a drag's sizes no faster than the app draws them, and
//! [`resize_queue`] holds and folds the sizes that wait for it,
//! [`shown_windows`] says whether any window is shown, which lets the guest sleep,
//! [`splash`] draws what a window shows before its first frame,
//! [`window_hosts`] which app window host shows which task window, and what passes between
//! the window manager and the window hosts, [`window_menu`] the items the subsystem adds to a
//! task window's menu,
//! [`window_mode`] says whether a window fills its monitor or floats as picture-in-picture,
//! [`window_monitor`] which monitor an app's window opens on, and where,
//! [`window_reconnect`] how an app window host outlives its window manager,
//! [`window_tasks`] which guest task each of a window host's windows shows,
//! [`surface_calls`] what an app window host asks of the window manager's GPU, and on a host
//! that shares frame surfaces, `surface` and `surface_port` the surfaces and their handing over,
//! [`task_windows`] the size a task's window opens at and the changes its window carries out,
//! [`visible_change`] says when a press first visibly changes a window,
//! [`window_buffers`] what a window holds in buffers of its size, and
//! [`window_sizing`] how a window's size and scale reach its task.
//!
//! [`window_manager`] holds the window manager's rules, which use all of these, behind the
//! calls each platform makes for them; [`manager_wake`] wakes its loop. [`gpu_reset`] keeps an
//! app's window through a GPU reset, [`frame_stall`] notices a guest compositor that never
//! draws again after one, [`blank_frames`] which watched windows show one colour, and
//! [`program_exit`] whether a window program crashed. [`present_watch`] says when a window's
//! presented frames reached the screen.
//!
//! On Windows, `present` shows a task's frames in its window through DirectComposition, `surfaces`
//! holds a window's swapchains on the window manager's devices, `gpu` makes those devices and
//! `device_recovery` makes them again after a GPU reset, `frames` routes each display's frames
//! from the renderer to its window; `log` is the window programs' log,
//! `window_marks` the marks other processes read on a window, `occlusion` which windows are
//! covered, `layer_canvas` draws a window whose frame is several pictures in memory, `shutdown` ends the window manager at sign-out or when asked, `fluent`, `fluent_menu`
//! and `fluent_dialog` are the Fluent menus and dialogs, and `widget_card` and `widget_menu` a
//! widget window's card and menu in that look; `widget_automation` is a widget window's UI
//! Automation tree.
//!
//! A desktop where the window draws its own title bar and menus (a Wayland or X11 desktop) has
//! [`toplevel`], a task window's sizes, scale, mode and title bar, [`task_frames`], the frames
//! on their way to its windows, [`drawn_title_bar`] what its title bar shows and what its points
//! do, [`drawn_window_menu`] and [`drawn_widget_menu`] the menus it draws for a task window and
//! a widget window, and [`widget_windows`] what a widget window is there. On Linux, `dmabuf_read`
//! reads GPU frames back to memory, `text` draws text with Pango, `wayland` is the Wayland
//! desktop (its toplevels, buffers, seat, data device, menus and widget windows) and `x11_pip`
//! the picture-in-picture windows through XWayland where the desktop has no layer shell.
//! [`clip_formats`] says which of a desktop's clipboard formats carry text and images.

#[cfg(target_os = "macos")]
#[path = "compositor/accessibility.macos.rs"]
pub mod accessibility;
pub mod aspect;
#[cfg(windows)]
#[path = "compositor/background.mingw.rs"]
pub mod background;
pub mod blank_frames;
pub mod blank_windows;
pub mod caption;
pub mod caption_icon;
pub mod caption_names;
pub mod caption_pieces;
pub mod clip_formats;
#[cfg(windows)]
#[path = "compositor/device_recovery.mingw.rs"]
pub mod device_recovery;
pub mod display_model;
#[cfg(target_os = "linux")]
#[path = "compositor/dmabuf_read.linux.rs"]
pub mod dmabuf_read;
#[cfg(target_os = "macos")]
#[path = "compositor/dock_menu.macos.rs"]
pub mod dock_menu;
pub mod drawn_title_bar;
pub mod drawn_widget_menu;
pub mod drawn_window_menu;
pub mod early_frames;
#[cfg(target_os = "linux")]
#[path = "compositor/file_chooser.linux.rs"]
pub mod file_chooser;
#[cfg(windows)]
#[path = "compositor/fluent.mingw.rs"]
pub mod fluent;
#[cfg(windows)]
#[path = "compositor/fluent_dialog.mingw.rs"]
pub mod fluent_dialog;
#[cfg(windows)]
#[path = "compositor/fluent_menu.mingw.rs"]
pub mod fluent_menu;
pub mod frame_buffers;
pub mod frame_damage;
pub mod frame_display;
pub mod frame_follow;
pub mod frame_gate;
pub mod frame_requests;
pub mod frame_ring;
#[cfg(windows)]
#[path = "compositor/frame_section.mingw.rs"]
pub mod frame_section;
pub mod frame_stall;
#[cfg(windows)]
#[path = "compositor/frames.mingw.rs"]
pub mod frames;
#[cfg(windows)]
#[path = "compositor/gpu.mingw.rs"]
pub mod gpu;
pub mod gpu_reset;
pub mod grown_window;
pub mod host_vsync;
#[cfg(windows)]
#[path = "compositor/hosts.mingw.rs"]
pub mod hosts;
pub mod idle_device;
#[cfg(target_os = "macos")]
#[path = "compositor/key_map.macos.rs"]
pub mod key_map;
#[cfg(windows)]
#[path = "compositor/layer_canvas.mingw.rs"]
mod layer_canvas;
#[cfg(windows)]
#[path = "compositor/log.mingw.rs"]
pub mod log;
pub mod manager_looks;
#[cfg(windows)]
#[path = "compositor/manager_start.mingw.rs"]
pub mod manager_start;
pub mod manager_wake;
pub mod memory_frames;
#[cfg(target_os = "macos")]
#[path = "compositor/menu_bar.macos.rs"]
pub mod menu_bar;
#[cfg(target_os = "macos")]
#[path = "compositor/metal.macos.rs"]
pub mod metal;
pub mod next_frame;
#[cfg(windows)]
#[path = "compositor/occlusion.mingw.rs"]
pub mod occlusion;
pub mod overlay_windows;
#[cfg(windows)]
#[path = "compositor/png.mingw.rs"]
pub mod png;
pub mod popup_place;
#[cfg(windows)]
#[path = "compositor/present.mingw.rs"]
pub mod present;
pub mod present_watch;
#[cfg(windows)]
#[path = "compositor/presentation.mingw.rs"]
pub mod presentation;
pub mod program_exit;
pub mod read_back_frames;
pub mod resize_latency;
pub mod resize_pacing;
pub mod resize_queue;
pub mod resize_split;
pub mod say_pictures;
pub mod screenshot;
pub mod shown_windows;
pub mod sizing;
pub mod splash;
// The frame surfaces a window manager shares with its window hosts, and how they are handed
// over, on the hosts that share them this way.
#[cfg(target_os = "macos")]
#[path = "compositor/presented.macos.rs"]
pub mod presented;
#[cfg(windows)]
#[path = "compositor/shutdown.mingw.rs"]
pub mod shutdown;
#[cfg(target_os = "macos")]
#[path = "compositor/surface.macos.rs"]
pub mod surface;
pub mod surface_calls;
#[cfg(target_os = "macos")]
#[path = "compositor/surface_port.macos.rs"]
pub mod surface_port;
#[cfg(windows)]
#[path = "compositor/surfaces.mingw.rs"]
pub mod surfaces;
#[cfg(target_os = "linux")]
#[path = "compositor/symbolic_icons.linux.rs"]
pub mod symbolic_icons;
pub mod task_frames;
pub mod task_windows;
#[cfg(target_os = "linux")]
#[path = "compositor/text.linux.rs"]
pub mod text;
pub mod title_bar;
pub mod toplevel;
#[cfg(windows)]
#[path = "compositor/touch_gestures.mingw.rs"]
pub mod touch_gestures;
pub mod visible_change;
#[cfg(target_os = "linux")]
#[path = "compositor/wayland.linux.rs"]
pub mod wayland;
#[cfg(windows)]
#[path = "compositor/widget_automation.mingw.rs"]
pub mod widget_automation;
#[cfg(windows)]
#[path = "compositor/widget_card.mingw.rs"]
pub mod widget_card;
#[cfg(windows)]
#[path = "compositor/widget_menu.mingw.rs"]
pub mod widget_menu;
pub mod widget_windows;
#[cfg(windows)]
#[path = "compositor/widgets.mingw.rs"]
pub mod widgets;
#[cfg(target_os = "macos")]
#[path = "compositor/window.macos.rs"]
pub mod window;
pub mod window_buffers;
#[cfg(target_os = "macos")]
#[path = "compositor/window_host.macos.rs"]
pub mod window_host;
pub mod window_hosts;
pub mod window_manager;
#[cfg(windows)]
#[path = "compositor/window_marks.mingw.rs"]
pub mod window_marks;
pub mod window_menu;
pub mod window_menu_bar;
pub mod window_mode;
pub mod window_monitor;
pub mod window_reconnect;
pub mod window_sizing;
pub mod window_tasks;
#[cfg(target_os = "linux")]
#[path = "compositor/x11_pip.linux.rs"]
pub mod x11_pip;
