//! Which window on the desktop is of a program of a distribution.

use dsx_window::widget_windows::ScreenRect;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetPropW, GetWindowRect, IsIconic, IsWindowVisible,
};

use super::names::{program_mark, program_property, WINDOW_NAMES};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Every window of the class `class` that no other one has.
fn windows_of(class: &str) -> impl Iterator<Item = HWND> {
    let class = wide(class);
    let mut last: HWND = std::ptr::null_mut();
    std::iter::from_fn(move || {
        // SAFETY: the name lives through the call. After one that is gone meanwhile there is none.
        last =
            unsafe { FindWindowExW(std::ptr::null_mut(), last, class.as_ptr(), std::ptr::null()) };
        (!last.is_null()).then_some(last)
    })
}

fn property(window: HWND, name: &str) -> isize {
    let name = wide(name);
    // SAFETY: the name lives through the call, and a window that is gone has no property.
    unsafe { GetPropW(window, name.as_ptr()) as isize }
}

/// Where the window is of the program `number` of a distribution. The window manager says which program each
/// window is of ([`program_property`]).
pub fn window_of(distribution: &str, number: u64) -> Option<ScreenRect> {
    let mark = program_mark(distribution, number as u32);
    windows_of(WINDOW_NAMES.task_window_class).find_map(|window| {
        let task = property(window, WINDOW_NAMES.task_property);
        let name = program_property((task - 1) as i32);
        let mut managers = windows_of(WINDOW_NAMES.window_manager_class);
        if task <= 0 || !managers.any(|manager| property(manager, &name) == mark) {
            return None;
        }
        let mut rect = RECT::default();
        // SAFETY: writes the local, and asks about a window that may be gone meanwhile, which fails.
        let is_seen = unsafe {
            IsWindowVisible(window) != 0
                && IsIconic(window) == 0
                && GetWindowRect(window, &mut rect) != 0
        };
        is_seen.then_some((rect.left, rect.top, rect.right, rect.bottom))
    })
}
