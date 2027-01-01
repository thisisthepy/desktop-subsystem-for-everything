//! A notice on Windows: a dialog in the look of the system's, over the window of the program that it is about.
//! For a program at a terminal it is a notification first, with an icon beside the clock for as long as it is so,
//! and the dialog comes when the user clicks one of the two.

use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, Ordering};

use crate::compositor::fluent_dialog::{self, DialogText, Request};
use crate::widget_windows::ScreenRect;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Shell::{
    ExtractIconExW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP,
    NIIF_USER, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NIN_BALLOONUSERCLICK, NIN_SELECT,
    NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, LoadIconW, PostQuitMessage,
    RegisterClassExW, TranslateMessage, IDI_INFORMATION, MSG, WM_APP, WNDCLASSEXW, WS_POPUP,
};

use super::{About, Answer, Own, Text};

/// What the icon says, as the shell tells it.
const WM_ICON: u32 = WM_APP + 1;
/// NIN_KEYSELECT, which windows-sys does not name: the icon was pressed by the keyboard.
const NIN_KEY_SELECT: u32 = 0x401;

/// The window of the icon that is shown, or 0.
static ICON: AtomicIsize = AtomicIsize::new(0);

pub fn show(text: &Text, about: &About, own: &Own) -> Answer {
    // SAFETY: takes no pointers.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let over = match about {
        About::Waits {
            at_terminal: true, ..
        } => {
            loop {
                if !wait_for_click(text, own) {
                    // Without the taskbar there is still the dialog.
                    break;
                }
                // Closed without an answer, it is beside the clock again.
                match ask(text, None) {
                    Answer::Closed => {}
                    answer => return answer,
                }
            }
            None
        }
        About::Waits { guest, number, .. } => (own.window_of)(guest, *number),
        About::Absent { .. } => None,
    };
    ask(text, over)
}

fn ask(text: &Text, over: Option<ScreenRect>) -> Answer {
    let text = DialogText {
        title: text.title.clone(),
        body: text.body.clone(),
        check: None,
        primary: text.first.clone(),
        secondary: text.second.clone(),
        keys: [None; 3],
    };
    let asked = fluent_dialog::show(Request {
        text: &text,
        timeout: None,
        over,
    });
    match asked {
        fluent_dialog::Answer::Confirmed { .. } => Answer::First,
        fluent_dialog::Answer::Declined => Answer::Second,
        fluent_dialog::Answer::Cancelled => Answer::Closed,
    }
}

/// Takes the icon away, which would stay beside the clock until the pointer is over it.
pub fn leave() {
    let window = ICON.swap(0, Ordering::AcqRel);
    if window != 0 {
        let data = icon_of(window as HWND);
        // SAFETY: a structure that says its size, which lives through the call.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Puts as much of `text` as there is room for, and a zero.
fn put(text: &str, to: &mut [u16]) {
    let mut at = 0;
    for letter in text.chars() {
        let mut units = [0; 2];
        let units = letter.encode_utf16(&mut units);
        if at + units.len() >= to.len() {
            break;
        }
        to[at..at + units.len()].copy_from_slice(units);
        at += units.len();
    }
    to[at] = 0;
}

fn icon_of(window: HWND) -> NOTIFYICONDATAW {
    // SAFETY: plain data, for which zero is a value.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = window;
    data.uID = 1;
    data
}

/// Shows the notification and the icon, and sleeps until the user clicks one. False when there is no taskbar to
/// show them.
fn wait_for_click(text: &Text, own: &Own) -> bool {
    let class = wide(&format!("{}Notice", own.name));
    // SAFETY: the class and the window are of this thread, the texts live through the calls, and each structure
    // says its size.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let mut about: WNDCLASSEXW = std::mem::zeroed();
        about.cbSize = size_of::<WNDCLASSEXW>() as u32;
        about.lpfnWndProc = Some(heard);
        about.hInstance = module;
        about.lpszClassName = class.as_ptr();
        // The second time it is there already.
        RegisterClassExW(&about);
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module,
            std::ptr::null(),
        );
        if window.is_null() {
            return false;
        }
        let mut data = icon_of(window);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP | NIF_INFO;
        data.uCallbackMessage = WM_ICON;
        data.hIcon = own_icon();
        data.dwInfoFlags = NIIF_USER;
        put(&text.title, &mut data.szTip);
        put(&text.title, &mut data.szInfoTitle);
        put(&text.body, &mut data.szInfo);
        if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
            return false;
        }
        ICON.store(window as isize, Ordering::Release);
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &data);
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        leave();
    }
    true
}

unsafe extern "system" fn heard(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_ICON {
        let what = l as u32 & 0xffff;
        if [NIN_BALLOONUSERCLICK, NIN_SELECT, NIN_KEY_SELECT].contains(&what) {
            // SAFETY: takes no pointers.
            unsafe { PostQuitMessage(0) };
        }
        return 0;
    }
    // SAFETY: what Windows gave this procedure.
    unsafe { DefWindowProcW(window, message, w, l) }
}

fn own_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    let own = std::env::current_exe().unwrap_or_default();
    let own = wide(&own.display().to_string());
    let mut icon = std::ptr::null_mut();
    // SAFETY: the path lives through the call, which writes the local.
    unsafe {
        ExtractIconExW(own.as_ptr(), 0, std::ptr::null_mut(), &mut icon, 1);
        match icon.is_null() {
            true => LoadIconW(std::ptr::null_mut(), IDI_INFORMATION),
            false => icon,
        }
    }
}
