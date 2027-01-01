//! What a task window says about itself to the subsystem's other processes on the computer,
//! for measurements: its task, and when it presented its first frame and when that frame was
//! shown. And the message the command line sends a task window before a press it injects, so the
//! window's input trace has the press and watches the pixels around it.
//!
//! Each fact is a window property, which any process of the same user can read. Times are on
//! the host's monotonic clock (`QueryPerformanceCounter`), which every process shares, in
//! microseconds plus one, so a property that is not set (0) never reads as a time.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, RECT, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForSingleObject,
};

use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetPropW, GetWindowRect, IsIconic, IsWindowVisible, RegisterWindowMessageW,
    SendMessageTimeoutW, SetPropW, SMTO_ABORTIFHUNG,
};

use crate::widget_windows::ScreenRect;
use crate::window_names::WindowNames;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The registered message number of the message that tells a task window a press is coming
/// at a point ([`WindowNames::trace_press_message`]): the task in `wParam`, the point in guest
/// pixels in `lParam` (x in the low 16 bits, y in the next 16). The window answers 1 when it
/// is the task's window.
pub fn trace_press_message_of(names: &WindowNames) -> u32 {
    let name = wide(names.trace_press_message);
    // SAFETY: the name lives through the call.
    unsafe { RegisterWindowMessageW(name.as_ptr()) }
}

/// Packs a point in guest pixels into the `lParam` of the trace press message.
pub fn pack_point((x, y): (u32, u32)) -> isize {
    (x.min(0xffff) | (y.min(0xffff) << 16)) as isize
}

/// The point [`pack_point`] packed.
pub fn unpack_point(lparam: isize) -> (u32, u32) {
    let value = lparam as usize;
    ((value & 0xffff) as u32, ((value >> 16) & 0xffff) as u32)
}

fn set(hwnd: isize, name: &str, value: isize) {
    let name = wide(name);
    // SAFETY: the name lives through the call; a window that is gone fails it harmlessly.
    unsafe {
        SetPropW(hwnd as *mut c_void, name.as_ptr(), value as *mut c_void);
    }
}

fn get(hwnd: isize, name: &str) -> isize {
    let name = wide(name);
    // SAFETY: the name lives through the call; a window that is gone reads as 0.
    unsafe { GetPropW(hwnd as *mut c_void, name.as_ptr()) as isize }
}

/// Says on the window `hwnd` that it shows task `task_id`.
pub fn mark_task_of(names: &WindowNames, hwnd: isize, task_id: i32) {
    set(hwnd, names.task_property, task_id as isize + 1);
    announce(names.marks_event);
}

/// Says on the window `hwnd` that `name` happened at `at` on the host clock.
pub fn mark_time_of(names: &WindowNames, hwnd: isize, name: &str, at: Duration) {
    set(hwnd, name, at.as_micros() as isize + 1);
    announce(names.marks_event);
}

/// Opens or makes the event `name` (manual reset, so every waiter wakes).
///
/// It is the user's, whichever of their programs made it. By default Windows would keep what a program
/// makes that runs as an administrator from the user's others: the windows, which never do, could then
/// not say a mark to one that waits for it.
fn marks_event(name: &str) -> Option<HANDLE> {
    let name = wide(name);
    let open = |attributes: *const SECURITY_ATTRIBUTES| {
        // SAFETY: a NUL-terminated name, and attributes that live through the call, or none.
        let event = unsafe { CreateEventW(attributes, 1, 0, name.as_ptr()) };
        (!event.is_null()).then_some(event)
    };
    let users = the_users().and_then(|descriptor| {
        let event = open(&SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        });
        // SAFETY: made by `the_users`, and nothing uses it any more.
        unsafe { LocalFree(descriptor) };
        event
    });
    // A program with fewer rights than the user's ordinary ones may not label what it makes with those.
    users.or_else(|| open(std::ptr::null()))
}

/// What lets the user's programs have a thing, those with ordinary rights too. The caller frees it.
fn the_users() -> Option<PSECURITY_DESCRIPTOR> {
    let user = dsx_base::user::current_user_sid().ok()?;
    let rules = wide(&format!("D:(A;;GA;;;{user})(A;;GA;;;SY)S:(ML;;NW;;;ME)"));
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a NUL-terminated string, and a pointer to fill.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rules.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    (made != 0).then_some(descriptor)
}

/// Sets the event `name`: a mark changed. Three times in a window's life (its task, its first
/// frame presented and shown), so the event is opened only for each.
fn announce(name: &str) {
    if let Some(event) = marks_event(name) {
        // SAFETY: an event just opened, closed once.
        unsafe {
            SetEvent(event);
            CloseHandle(event);
        }
    }
}

/// What tells a process that a task window's marks changed: it [`arm`](Self::arm)s, reads the
/// windows, and [`wait_until`](Self::wait_until)s, which returns once a mark was set after the
/// arm, or at the deadline. Nothing in it runs on a timer.
pub struct MarksChanged {
    event: HANDLE,
}

// SAFETY: a kernel event handle, which any thread may wait on.
unsafe impl Send for MarksChanged {}

impl MarksChanged {
    /// The watch of this session's task windows. A window property gives no notice when it is
    /// set, so a process that waits for a mark waits for the event
    /// [`WindowNames::marks_event`] instead of reading the windows on a timer.
    pub fn of(names: &WindowNames) -> Result<MarksChanged, String> {
        MarksChanged::named(names.marks_event)
    }

    fn named(name: &str) -> Result<MarksChanged, String> {
        marks_event(name)
            .map(|event| MarksChanged { event })
            .ok_or_else(|| {
                format!(
                    "the task windows cannot be watched: {}",
                    std::io::Error::last_os_error()
                )
            })
    }

    /// Called before the windows are read, so a mark set while they are read wakes the wait
    /// after it.
    pub fn arm(&self) {
        // SAFETY: this value's own event.
        unsafe { ResetEvent(self.event) };
    }

    /// Waits until a mark was set since the [`arm`](Self::arm), or until `deadline`. True when
    /// a mark was set.
    pub fn wait_until(&self, deadline: Instant) -> bool {
        dsx_base::wait::wait_until_deadline(Some(deadline), |millis| {
            // SAFETY: this value's own event; INFINITE is never asked for with a deadline.
            unsafe { WaitForSingleObject(self.event, millis) }
        }) == WAIT_OBJECT_0
    }
}

impl Drop for MarksChanged {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe { CloseHandle(self.event) };
    }
}

/// When `name` happened, as the window `hwnd` says, on the host clock.
pub fn read_time(hwnd: isize, name: &str) -> Option<Duration> {
    let value = get(hwnd, name);
    (value > 0).then(|| Duration::from_micros(value as u64 - 1))
}

/// The windows of every task window host of this desktop, with the task each shows.
pub fn task_windows_of(names: &WindowNames) -> Vec<(isize, i32)> {
    let class = wide(names.task_window_class);
    let mut found = Vec::new();
    let mut after: *mut c_void = std::ptr::null_mut();
    loop {
        // SAFETY: the class name lives through the call; `after` is the last window found.
        let hwnd = unsafe {
            FindWindowExW(
                std::ptr::null_mut(),
                after,
                class.as_ptr(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            break;
        }
        let task = get(hwnd as isize, names.task_property);
        if task > 0 {
            found.push((hwnd as isize, (task - 1) as i32));
        }
        after = hwnd;
    }
    found
}

/// The window of task `task_id`, when one is open.
pub fn task_window_of(names: &WindowNames, task_id: i32) -> Option<isize> {
    task_windows_of(names)
        .into_iter()
        .find(|(_, task)| *task == task_id)
        .map(|(hwnd, _)| hwnd)
}

/// Where the window of task `task_id` is on the desktop, while the user can see it.
pub fn seen_at_of(names: &WindowNames, task_id: i32) -> Option<ScreenRect> {
    let window = task_window_of(names, task_id)? as *mut c_void;
    let mut rect = RECT::default();
    // SAFETY: writes the local, and asks about a window that may be gone meanwhile, which fails.
    let is_seen = unsafe {
        IsWindowVisible(window) != 0
            && IsIconic(window) == 0
            && GetWindowRect(window, &mut rect) != 0
    };
    is_seen.then_some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Tells the window of task `task_id` that a press is coming at `point` in guest pixels.
/// Returns whether the window took it; a window whose input trace is off does not.
pub fn trace_press_of(names: &WindowNames, task_id: i32, point: (u32, u32)) -> bool {
    let Some(hwnd) = task_window_of(names, task_id) else {
        return false;
    };
    let mut answer: usize = 0;
    // SAFETY: a message to a window of another process, which only the subsystem's task
    // windows handle; `answer` is a local. The window is not one of any other program's.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd as *mut c_void,
            trace_press_message_of(names),
            task_id as usize,
            pack_point(point),
            SMTO_ABORTIFHUNG,
            1000,
            &mut answer,
        )
    };
    sent != 0 && answer == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr5_a_press_point_survives_the_message() {
        assert_eq!(unpack_point(pack_point((640, 400))), (640, 400));
        assert_eq!(unpack_point(pack_point((0, 0))), (0, 0));
        assert_eq!(unpack_point(pack_point((70000, 3))), (0xffff, 3));
    }

    const SETS: &str = "DSX_TEST_SETS_MARK";

    #[test]
    #[ignore = "run by the test below, with the user's ordinary rights"]
    fn sets_a_mark() {
        announce(&std::env::var(SETS).unwrap());
    }

    /// Where this runs as an administrator, a program of the user's that does not still wakes it.
    #[test]
    fn nfr3_a_mark_of_a_program_with_ordinary_rights_wakes_an_administrators_wait() {
        use dsx_base::background_process::{spawn, Background};
        let Some(token) = dsx_base::user::ordinary_token().unwrap() else {
            // This one has the ordinary rights itself.
            return;
        };
        let name = format!(r"Local\window-marks-rights-{}", std::process::id());
        let marks = MarksChanged::named(&name).unwrap();
        marks.arm();
        let mut start = Background::new(std::env::current_exe().unwrap());
        start.args = ["--ignored", "sets_a_mark"].map(str::to_owned).to_vec();
        start.env = vec![(SETS.to_owned(), name)];
        start.token = Some(token);
        let _setter = spawn(&start).unwrap();
        assert!(marks.wait_until(Instant::now() + Duration::from_secs(60)));
    }

    #[test]
    fn nfr3_a_wait_for_a_window_mark_wakes_once_per_mark_and_has_only_its_deadline() {
        // A name of this test's own, so marks of real windows do not wake it.
        let name = format!(r"Local\window-marks-test-{}", std::process::id());
        let marks = MarksChanged::named(&name).unwrap();
        let far = Instant::now() + Duration::from_secs(60);
        for _ in 0..3 {
            marks.arm();
            let setter = {
                let name = name.clone();
                std::thread::spawn(move || announce(&name))
            };
            let started = Instant::now();
            assert!(marks.wait_until(far), "a mark wakes the wait");
            assert!(started.elapsed() < Duration::from_secs(30));
            setter.join().unwrap();
        }
        // Armed again with no mark: nothing wakes it before its deadline.
        marks.arm();
        let deadline = Instant::now() + Duration::from_millis(50);
        assert!(!marks.wait_until(deadline));
        assert!(Instant::now() >= deadline);
    }
}
