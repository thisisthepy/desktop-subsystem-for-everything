//! What DSL's windows go by on a Windows desktop, and how its programs find each other there.

use std::path::Path;

use dsx_window::compositor::log::LogNames;
use dsx_window::window_names::WindowNames;

use crate::channels;

/// The names of DSL's windows on the desktop.
pub const WINDOW_NAMES: WindowNames = WindowNames {
    task_window_class: "DslAppWindow",
    task_property: "DslTaskId",
    first_frame_property: "DslFirstFramePresented",
    first_shown_property: "DslFirstFrameShown",
    trace_press_message: "DslTracePress",
    marks_event: r"Local\dsl-window-marks",
    window_manager_class: "DslWindowManager",
    pass_to_window_manager: "DslPassForeground",
    quit_event: r"Local\dsl-hostd-quit",
    thread_prefix: "dsl",
    class_prefix: "Dsl",
};

/// What the window manager calls itself in its log.
pub const MANAGER_LOG: LogNames = LogNames {
    program: "dsl-wm",
    input_trace_env: "DSL_INPUT_TRACE",
    resize_trace_env: "DSL_RESIZE_TRACE",
};

/// What an app's window program calls itself in the same log.
pub const APP_WINDOW_LOG: LogNames = LogNames {
    program: "dsl-app-window",
    ..MANAGER_LOG
};

/// The property of the window manager's window that says which program of a distribution the window `task` is of,
/// as [`program_mark`].
pub fn program_property(task: i32) -> String {
    format!("DslProgram{task}")
}

/// A program, by its number in its distribution, which is not 0.
pub fn program_mark(distribution: &str, number: u32) -> isize {
    // FNV-1a: it only tells a few names apart.
    let name = distribution.bytes().fold(0x811c_9dc5_u32, |sum, byte| {
        (sum ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    (u64::from(name) << 32 | u64::from(number)) as isize
}

/// The program that shows every app's windows, beside the service.
pub const MANAGER: &str = "dsl-wm.exe";

/// The program that has the windows of one app.
pub const APP_WINDOW: &str = "dsl-app-window.exe";

/// The program that draws what the apps draw with the GPU, one for each kernel that has such apps.
pub const RENDERER: &str = "dsl-gfx.exe";

/// The folder beside the service with the guests' driver for it.
pub const GRAPHICS_FOLDER_HERE: &str = "graphics";

/// The folder of the user's state, for a program of these.
pub const STATE_ARGUMENT: &str = "--state";

/// Where the window manager is handed the distributions' connections.
pub const FROM_ARGUMENT: &str = "--from";

/// Where the apps' window programs connect.
pub fn hosts(state: &Path) -> String {
    channels::place(state, "app-windows")
}

/// Where a renderer calls the window manager that started it. `start` is its own among the starts of
/// that window manager.
pub fn renderer(state: &Path, start: u64) -> String {
    channels::place(state, &format!("renderer.{}.{start}", std::process::id()))
}

/// Where they say what is dragged over the windows and out of them.
pub fn drags(state: &Path) -> String {
    channels::place(state, "app-drags")
}

/// Where they send what the user does in the windows.
pub fn input(state: &Path) -> String {
    channels::place(state, "app-input")
}
