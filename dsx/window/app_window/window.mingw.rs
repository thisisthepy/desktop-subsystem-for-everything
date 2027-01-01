//! The app window host's task windows: native top-level windows, one per task of the app.
//!
//! All the windows live on one UI thread, which runs a message loop. The connection thread
//! reaches it through a [`UiHandle`] with what the window manager says. A hidden message-only
//! window receives the wake-ups, so they arrive even while Windows runs its own loop for a
//! live resize. What the user does to a window goes back to the window manager as a
//! [`FromHost`] report; even a close only reports, and the window closes when the window
//! manager says so. Each window hands its mouse, touch and pen messages to its
//! `PointerWindow` ([`super::pointer`]), which sends the task's pointer events on, its key
//! messages to its `KeyWindow` ([`super::keys`]), which sends its key events on the same way,
//! and its typed characters to its `ImeWindow` ([`super::ime`]), whose text services document
//! the input method composes in: it sends the task's text on and places the input method's
//! windows at the cursor the guest reports.
//!
//! A window reports its client size, its monitor's scale (once when it opens, then on every
//! move to another monitor) and the start and end of a drag; the window manager turns them
//! into the task's size and density. It never grows past the size the window manager says
//! The guest can draw, not even when maximised: on a monitor larger than that, a maximised
//! window takes that size, centred on the work area, so the task stays 1:1, and it never
//! shrinks below the smallest size a guest task is given. Its size changes only together
//! with a frame of that size: a size the user drags to goes to the guest, the window keeps the
//! size of the frame it shows until the app has drawn a new one, and then takes that frame's
//! size and shows it in the same commit. It follows the mouse as fast as the app draws, and a
//! frame is never stretched, and never cropped or shown with a margin while the user resizes.
//! The one size it takes before a frame of it is the one Windows suggests when the window
//! moves to a monitor of another scale: kept at the old size, the window would be moved back
//! to the monitor it came from, and its scale and size would flap. Until the app draws the new
//! size, it shows its last frame 1:1.
//!
//! A window also follows how its app asks to be shown ([`ModeState`]): an app that fills the
//! screen gets a window that covers its monitor with no title bar, and one in
//! picture-in-picture a small window in the corner of the work area that stays above the
//! others. F11 and the window menu's Full screen turn full screen on and off. A window that fills
//! its monitor hides its title bar. Where the user's settings for the app turn the top edge reveal
//! on, the bar shows while the pointer is at the monitor's top edge
//! ([`pointer_reveals_caption`]); off, the default, the pointer never brings it out, as a game
//! keeps the pointer there. Its middle button leaves full screen. The keyboard always reaches
//! it: Alt pressed and released alone brings the title bar
//! out and keeps it out ([`AltTap`], [`keyboard_reveal`]), and Alt again, Esc or a press in the
//! app takes it away. Alt still reaches the app, and Alt with another key stays a shortcut.
//! Each change of mode proposes the new size like any
//! other, so the window takes it together with a frame of that size. A window the user's
//! settings for the app make fixed in size cannot be resized or maximized by the user; it
//! still takes the sizes the guest gives it.
//!
//! Each window's system menu carries the guest's window menu after Windows' own items
//! ([`super::system_menu`]), and is shown as a Windows 11 menu rather than the classic one
//! ([`super::window_menu`]). Its Screenshot is taken here ([`super::screenshot`]); every other
//! item is reported to the window manager, which carries it out.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::compositor::aspect::{corner_rect, fit_in_area, grab_resizes, Aspect, Grab};
use crate::compositor::caption::BandSample;
use crate::compositor::grown_window::ScreenRect;
use crate::compositor::resize_split::{self, timed, Part, SPLIT_STAGE};
use crate::compositor::task_windows::fit_within;
use crate::compositor::window_hosts::{FromHost, MenuAction, ToHost};
use crate::compositor::window_mode::{
    caption_on_screen, picture_in_picture_place, pointer_reveals_caption, ModeState, WindowMode,
};
use crate::compositor::window_monitor::{placed_on, Area, DesktopMonitor};
use crate::compositor::window_sizing::{
    edge_drag_proposal, frame_rect, is_edge_drag, kept_frame_action, maximized_outer,
    maximized_position, rescaled_rect, size_is_held, to_task_size, turned_rect, FrameRectRequest,
    KeptFrame, LoopKind, MoveLoop, SizeProposal,
};
use crate::compositor::window_tasks::WindowTasks;
use crate::ime::{ImeCursor, ImeEditor};
use crate::input::InputEvent;
use crate::key_map::MapEnd;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, MonitorFromRect, MonitorFromWindow,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, VK_ESCAPE, VK_F11, VK_LBUTTON, VK_RBUTTON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsZoomed, KillTimer, LoadCursorW, LoadIconW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, CREATESTRUCTW, CW_USEDEFAULT, GWLP_USERDATA, HWND_MESSAGE,
    IDC_ARROW, MINMAXINFO, MSG, SIZE_MINIMIZED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_SHOW, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, WA_INACTIVE, WINDOWPOS,
    WINDOW_EX_STYLE, WINDOW_STYLE, WMSZ_BOTTOMLEFT, WMSZ_LEFT, WMSZ_TOP, WMSZ_TOPLEFT,
    WMSZ_TOPRIGHT, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND,
    WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_GETOBJECT, WM_MOVING, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_SIZING, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMER,
    WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WNDCLASSEXW, WS_EX_APPWINDOW,
    WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowPlacement, SetWindowPlacement, GWL_STYLE, HTBORDER, HTBOTTOMRIGHT,
    HTLEFT, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SC_MAXIMIZE, SC_MOVE, SC_SIZE,
    SWP_FRAMECHANGED, SWP_NOOWNERZORDER, SW_RESTORE, WINDOWPLACEMENT, WM_COMMAND, WM_KEYDOWN,
    WM_KEYUP, WM_NCHITTEST, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_POPUP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HTCAPTION, HTMAXBUTTON, HTNOWHERE, SC_RESTORE, WM_MOUSEMOVE, WM_NCCALCSIZE,
    WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SETCURSOR, WS_SYSMENU,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_CAPTURECHANGED, WM_ENTERMENULOOP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_MOUSEWHEEL, WM_NCLBUTTONDOWN, WM_NCRBUTTONDOWN, WM_POINTERDOWN, WM_RBUTTONDOWN,
};

use crate::compositor::log::{
    input_trace, input_trace_on, trace_detailed, trace_move_ended, trace_moving, trace_place,
    trace_stage,
};
use crate::compositor::log::{note, CompositorLogger};
use crate::compositor::present::{self, SurfaceLink, WindowPresenter};
use crate::compositor::window_marks;
use crate::window_words::{WindowCall, WindowEdges, WindowPlace, WindowWord};
use std::fmt::Write as _;
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowArranged;

use super::accessibility::{
    AccessibilityWindow, CaptionCells, WM_APP_ACCESSIBILITY, WM_APP_KEY_MAP_CELL,
};
use super::caption::{task_frame, CaptionWindow};
use super::drag_source::{self, DragStarter, WM_APP_DRAG_OUT};
use super::drop_target::{self, DropHandler};
use super::ime::ImeWindow;
use super::keys::{other_modifiers_held, AltTap, KeyWindow};
use super::pointer::PointerWindow;
use super::system_menu::{self, MenuCommand, SystemMenuItem};
use super::tsf;
use super::window_menu::{self, MenuMessage};
use crate::app_window::AppWindowLooks;
use crate::key_map::KeyMapModel;
use crate::key_map_follow::KeyMapFeed;
use crate::records::AppPlaces;
use crate::screenshot::WindowPicture;
use crate::ui_automation::AppTrees;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, SendMessageW, SetForegroundWindow, SC_CLOSE,
    SC_MINIMIZE, SM_SWAPBUTTON, SW_SHOWMAXIMIZED, WMSZ_BOTTOM, WMSZ_BOTTOMRIGHT, WMSZ_RIGHT,
};

/// A task window that is open, as tests and logs see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindow {
    pub task_id: i32,
    /// The window's handle, as an integer.
    pub hwnd: isize,
    /// Where the window places the input method's windows: the cursor of the task's focused
    /// editor, as the guest last reported it.
    pub ime_cursor: Option<crate::ime::ImeCursor>,
    /// The guest's focused editor as the window's input method reads it, as the guest last
    /// described it.
    pub ime_editor: Option<crate::ime::ImeEditor>,
}

/// Where a report about a window goes: to the window manager.
pub type Report = Arc<dyn Fn(FromHost) + Send + Sync>;

/// The windows' presenters by task, which the connection thread shows frames through.
pub type Presenters = Arc<PresenterMap>;

/// The presenters by task behind one lock, and what tells a thread waiting for a window's
/// presenter that one was added ([`PresenterMap::wait_for`]). Generic over the presenter only
/// so that its waits can be shown without a GPU.
pub struct PresenterMap<P = WindowPresenter> {
    map: Mutex<HashMap<i32, Arc<P>>>,
    added: std::sync::Condvar,
    /// Set by [`PresenterMap::stop`]: every wait ends, and no later one begins.
    stopped: std::sync::atomic::AtomicBool,
}

impl<P> Default for PresenterMap<P> {
    fn default() -> Self {
        PresenterMap {
            map: Mutex::new(HashMap::new()),
            added: std::sync::Condvar::new(),
            stopped: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl<P> PresenterMap<P> {
    pub fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, HashMap<i32, Arc<P>>>> {
        self.map.lock()
    }

    /// Adds task `task_id`'s presenter and wakes whoever waits for it.
    pub fn insert(&self, task_id: i32, presenter: Arc<P>) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id, presenter);
        self.added.notify_all();
    }

    /// Ends every wait for a presenter, now and from now on: the program is ending, and no
    /// window opens any more.
    pub fn stop(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // Under the lock, so a waiter that has just looked at the flag is already asleep and
        // is woken, rather than going to sleep after this.
        let _map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        self.added.notify_all();
    }

    /// Task `task_id`'s presenter, waiting at most `timeout` for its window, which opens on
    /// the UI thread, to add it. The wait wakes when a presenter is added or the map is
    /// stopped, never on a timer. `None` when the time passed or the map was stopped first.
    pub fn wait_for(&self, task_id: i32, timeout: Duration) -> Option<Arc<P>> {
        let deadline = Instant::now() + timeout;
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(presenter) = map.get(&task_id) {
                return Some(Arc::clone(presenter));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            map = self
                .added
                .wait_timeout(map, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// The looks of this program's windows, as [`start`] was given them.
static LOOKS: std::sync::OnceLock<&'static AppWindowLooks> = std::sync::OnceLock::new();

/// The looks of this program's windows. The windows exist only after [`start`], which sets them.
pub(super) fn looks() -> &'static AppWindowLooks {
    LOOKS
        .get()
        .expect("the window thread starts with the looks of its windows")
}

/// What gives the process's idle memory back when a window is minimized, as [`start`] was
/// given it.
static GIVE_BACK_MINIMIZED: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

const WM_APP_COMMANDS: u32 = WM_APP + 1;
const WM_APP_QUIT: u32 = WM_APP + 2;
/// Sent to a task window when a frame of another size than the window's is kept for it.
const WM_APP_FRAME_READY: u32 = WM_APP + 4;
/// Sent to a task window when what its presenter reads from the app's frame under the title
/// bar changes ([`pack_band_sample`]).
const WM_APP_BAND_COLOUR: u32 = WM_APP + 5;

/// A band sample as the parameters of [`WM_APP_BAND_COLOUR`]: the fill color in the low half
/// of `wparam` and the band's own color in its high half, and in `lparam` bit 0 set when
/// there is a fill, bit 1 set when the band's luminance was read, bit 2 set when its darkest
/// and lightest samples were, bit 3 set when the band is one color, the luminance itself
/// from bit 16, the darkest sample's from bit 32 and the lightest's from bit 48 (each at most
/// 1000).
fn pack_band_sample(sample: BandSample) -> (WPARAM, LPARAM) {
    let colors = u64::from(sample.fill.unwrap_or(0)) | u64::from(sample.band.unwrap_or(0)) << 32;
    let wparam = colors as WPARAM;
    let mut lparam = LPARAM::from(sample.fill.is_some());
    if sample.band.is_some() {
        lparam |= 8;
    }
    if let Some(luminance) = sample.luminance {
        lparam |= 2 | (luminance.min(1000) as LPARAM) << 16;
    }
    if let Some((darkest, lightest)) = sample.range {
        lparam |= 4 | (darkest.min(1000) as LPARAM) << 32 | (lightest.min(1000) as LPARAM) << 48;
    }
    (wparam, lparam)
}

/// The band sample [`pack_band_sample`] put in a message's parameters.
fn unpack_band_sample(wparam: WPARAM, lparam: LPARAM) -> BandSample {
    let field = |shift: u32| ((lparam >> shift) & 0xFFFF) as u16;
    BandSample {
        fill: (lparam & 1 != 0).then_some(wparam as u32),
        luminance: (lparam & 2 != 0).then_some(field(16)),
        range: (lparam & 4 != 0).then_some((field(32), field(48))),
        band: (lparam & 8 != 0).then_some((wparam as u64 >> 32) as u32),
    }
}

/// The message window's timer, set to fire once when something of the windows is due next
/// (a read of the band, a still swapchain's buffer, a window left waiting for a frame of its
/// size, a quiet accessibility watch), and not set while nothing is due.
const TICK_TIMER: usize = 1;

/// Sent to the message window when something of the windows came due sooner than its timer:
/// it does what is due and sets the timer for what comes next.
const WM_APP_TICK: u32 = WM_APP + 6;

/// Rings the UI thread whose message window is `message_window` for a tick.
pub fn ring_tick(message_window: isize) {
    // SAFETY: posting to a window of any thread; a stale handle only fails.
    unsafe { PostMessageW(message_window as HWND, WM_APP_TICK, 0, 0) };
}

/// How long the one-shot timer waits from `now` for something due at `at`: at least one
/// millisecond (0 would be no timer at all) and at most what a timer takes.
fn timer_delay(at: Instant, now: Instant) -> u32 {
    let millis = at.saturating_duration_since(now).as_millis();
    // Rounded up, so the timer never fires before the time and finds nothing due yet.
    let millis = if at > now + Duration::from_millis(millis as u64) {
        millis + 1
    } else {
        millis
    };
    u32::try_from(millis)
        .unwrap_or(0x7FFF_FFFF)
        .clamp(1, 0x7FFF_FFFF)
}

/// Whether something due at `at` rings for a tick while one is coming at `coming`: only
/// when it comes due sooner, so a burst of events rings once.
pub fn rings_for(coming: Option<Instant>, at: Instant) -> bool {
    coming.is_none_or(|coming| at < coming)
}

thread_local! {
    /// The UI thread's message window, for what on this thread rings a tick.
    static MESSAGE_WINDOW: Cell<isize> = const { Cell::new(0) };
}

/// Rings this UI thread for a tick.
fn ring_this_tick() {
    let window = MESSAGE_WINDOW.with(Cell::get);
    if window != 0 {
        ring_tick(window);
    }
}

/// Does what of the windows is due now and sets the message window `hwnd`'s timer, once, for
/// what is due next. While the UI's state is in use (the message came from inside its own
/// work) it rings again for once that is done.
///
/// # Safety
/// `hwnd` is this thread's message window.
unsafe fn run_ticks(hwnd: HWND) {
    // SAFETY: as the caller promises.
    unsafe { KillTimer(hwnd, TICK_TIMER) };
    let next = UI.with(|ui| match ui.try_borrow() {
        Ok(ui) => Some(ui.as_ref().and_then(|ui| ui.tick())),
        Err(_) => None,
    });
    match next {
        // SAFETY: as the caller promises.
        Some(Some(at)) => unsafe {
            SetTimer(hwnd, TICK_TIMER, timer_delay(at, Instant::now()), None);
        },
        Some(None) => {}
        None => ring_tick(hwnd as isize),
    }
}

/// What the class of the window host's message window ends in, after the class prefix.
const MESSAGE_CLASS: &str = "AppWindowMessages";
const TASK_STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
// Without a redirection surface, everything in the client area comes from the visual.
const TASK_EX_STYLE: WINDOW_EX_STYLE = WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW;

/// The resource ID of the program's icon, which the windows show.
pub(super) const ICON_ID: usize = 1;

/// The title bar band a task window shows on a monitor of `dpi` (96 is 100%), in its pixels,
/// with its height over an app that draws its own title bar: the band a window there reports
/// when it opens ([`super::caption::CaptionWindow::report_height`]), which the window manager
/// tells the guest for each monitor before any window opens on it, by the guest's `model`.
pub fn caption_band_at(
    dpi: u32,
    model: &crate::compositor::display_model::DisplayModel,
) -> crate::compositor::caption::CaptionBand {
    let dpi = dpi.max(96);
    let height = super::caption::title_bar_height(TASK_STYLE, TASK_EX_STYLE, dpi);
    crate::compositor::caption::window_band(height, dpi, false, model)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .filter(|unit| *unit != 0)
        .chain(std::iter::once(0))
        .collect()
}

/// Wakes the UI thread whose message window is `message_window` to take its commands: a
/// posted message, or, when its queue takes no more, a sent notification.
fn wake_for_commands(message_window: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SendNotifyMessageW;
    // SAFETY: posting to a window of another thread; a stale handle only fails.
    if unsafe { PostMessageW(message_window as HWND, WM_APP_COMMANDS, 0, 0) } != 0 {
        return;
    }
    // SAFETY: as above; for a window of another thread it returns at once.
    unsafe { SendNotifyMessageW(message_window as HWND, WM_APP_COMMANDS, 0, 0) };
}

/// How the connection thread reaches the UI thread, and how to stop it.
pub struct UiHandle {
    message_window: isize,
    commands: Sender<ToHost>,
    thread: Option<JoinHandle<()>>,
}

impl UiHandle {
    /// Hands `command` to the UI thread. Returns false once the UI thread has ended.
    ///
    /// Only the end of the UI thread ends the program. A wake-up that cannot be posted (the
    /// UI thread's queue is full while it is busy, serving a UI Automation client, say) does
    /// not: the command waits in the channel, and the wake-up goes as a sent notification,
    /// which the queue's limit on posted messages does not hold back. Ending here would close
    /// every window of the app, and the guest would end their tasks.
    pub fn send(&self, command: ToHost) -> bool {
        if self.commands.send(command).is_err() {
            return false;
        }
        wake_for_commands(self.message_window);
        true
    }

    /// Closes every window and ends the UI thread.
    pub fn stop(mut self) {
        self.stop_thread();
    }

    fn stop_thread(&mut self) {
        // SAFETY: posting to a window of another thread; a stale handle only fails.
        unsafe {
            PostMessageW(self.message_window as HWND, WM_APP_QUIT, 0, 0);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for UiHandle {
    fn drop(&mut self) {
        self.stop_thread();
    }
}

/// What is done once the app's first window has opened, such as closing the window shown
/// while the guest started.
pub type FirstWindow = Box<dyn FnOnce() + Send>;

/// Told on the UI thread each time it has listed the windows that are open
/// ([`UiSetup::listing`]), for tests that wait for a window to open, close or change.
pub type Listed = Box<dyn Fn() + Send>;

/// What the UI thread is given to start.
pub struct UiSetup {
    /// Where reports about the windows go.
    pub report: Report,
    /// Where the pointer, key and text input in every task window goes.
    pub input: Sender<InputEvent>,
    /// The window manager's GPU, which the windows' frames, caption and splash are drawn with
    /// (this process makes no Direct3D device).
    pub surfaces: Arc<SurfaceLink>,
    /// Where the UI thread keeps each window's presenter.
    pub presenters: Presenters,
    pub logger: Option<Arc<CompositorLogger>>,
    /// Where the UI thread lists the windows that are open, in task ID order.
    pub listing: Arc<Mutex<Vec<OpenWindow>>>,
    /// Called on the UI thread after each listing, once the window manager's word that came
    /// before it is carried out. It must not block.
    pub listed: Option<Listed>,
    /// Called once, on the UI thread, when the app's first window has opened. It must not
    /// block: the window's messages wait for it.
    pub first_window: Option<FirstWindow>,
    /// Watches a task's accessibility tree, while a UI Automation client reads its window.
    /// `None` answers clients with an empty tree.
    pub trees: Option<AppTrees>,
    /// Follows the app's key map and saves its changes. `None` maps no keys.
    pub key_maps: Option<Box<dyn KeyMapFeed>>,
    /// The key maps of the program's subsystem: their names and the limits a map must meet.
    pub key_map_model: &'static KeyMapModel,
    /// The names, looks and icons of the program's windows.
    pub looks: &'static AppWindowLooks,
    /// Gives the process's idle memory back, called when a window is minimized.
    pub give_back_minimized: fn(),
    /// The task each window shows, which a window's accessibility tree is watched for.
    pub tasks: WindowTasks,
    /// What happens to files dropped on a task window. `None` takes no drops.
    pub drops: Option<DropHandler>,
    /// Asks whether an app drags out of a task window a press has left. `None` starts no
    /// drags on the host.
    pub drags: Option<DragStarter>,
    /// The app's package, which the place of its overlay windows is remembered under.
    pub package: String,
    /// Where the app's overlay windows were left and the monitor its last window closed on are
    /// remembered. `None` remembers none.
    pub places: Option<Arc<dyn AppPlaces>>,
}

/// Starts the UI thread. Returns once its message window exists.
pub fn start(setup: UiSetup) -> Result<UiHandle, String> {
    let _ = LOOKS.set(setup.looks);
    let _ = GIVE_BACK_MINIMIZED.set(setup.give_back_minimized);
    let (ready_tx, ready_rx) = mpsc::channel();
    let (commands_tx, commands_rx) = mpsc::channel();
    let thread = thread::Builder::new()
        .name(setup.looks.window.names.thread("app-window-ui"))
        .spawn(move || run(setup, commands_rx, ready_tx))
        .map_err(|e| format!("could not start the window thread: {e}"))?;
    match ready_rx.recv() {
        Ok(Ok(message_window)) => Ok(UiHandle {
            message_window,
            commands: commands_tx,
            thread: Some(thread),
        }),
        Ok(Err(why)) => {
            let _ = thread.join();
            Err(why)
        }
        Err(_) => {
            let _ = thread.join();
            Err("the window thread ended before it was ready".into())
        }
    }
}

/// Kept in each task window's GWLP_USERDATA.
struct WindowData {
    task_id: i32,
    report: Report,
    presenter: RefCell<Option<Arc<WindowPresenter>>>,
    pointer: PointerWindow,
    keys: KeyWindow,
    ime: ImeWindow,
    /// The task's UI Automation tree, for screen readers and other accessibility clients.
    accessibility: RefCell<AccessibilityWindow>,
    /// When the tree is next due to look whether its watch has gone quiet, as it last said;
    /// the tick takes it from here while the tree is in use.
    accessibility_due: Cell<Option<Instant>>,
    /// The title bar the window draws over the app's top, and its buttons.
    caption: CaptionWindow,
    /// The largest client area the guest can draw for the task, as the window manager last
    /// said, for WM_GETMINMAXINFO.
    max_client: Cell<Option<(u32, u32)>>,
    /// The smallest size the guest gives the task, as the window manager last said, for
    /// WM_GETMINMAXINFO.
    min_client: Cell<Option<(u32, u32)>>,
    /// How large the window shows each of its task's pixels (window pixels per task pixels),
    /// as the window manager last said: 1:1 unless the task keeps its density on a monitor of
    /// another scale.
    scale: Cell<(u32, u32)>,
    /// The task whose window this one is a dialog of, as its app said, open or not.
    owned_by: Cell<Option<i32>>,
    /// Whether the window reports its size: not until it has been given the task's.
    reporting: Cell<bool>,
    /// The largest client area the window can have within its monitor's work area, as the
    /// window manager was last told ([`report_room`]); 0 by 0 until it has been.
    reported_room: Cell<(u32, u32)>,
    /// Whether the window is minimized, so a restore is reported once.
    minimized: Cell<bool>,
    /// Which edges the user drags (left, top), so a window that takes the size of a frame
    /// keeps the other edges where they are.
    drag_edges: Cell<(bool, bool)>,
    /// The rectangle the pointer last asked for in an edge drag (WM_SIZING); `None` outside one.
    drag_pointer: Cell<Option<(i32, i32, i32, i32)>>,
    /// Where the client area was on the screen after the window last changed place or size,
    /// while it is not minimized: a window that grows shows its last frame there.
    client_on_screen: Cell<Option<ScreenRect>>,
    /// Whether the move loop has moved the window or dragged an edge yet: only then is the
    /// user dragging it.
    move_loop: Cell<MoveLoop>,
    /// Whether the window is in its move or size loop, for the resize trace: plain moves
    /// there are logged a few a second (`win.move_loop`), not each.
    in_move_loop: Cell<bool>,
    /// How the running move or size loop started (`WM_SYSCOMMAND`).
    loop_kind: Cell<LoopKind>,
    /// The window size the trace last logged, so a drag logs a change of size.
    traced_size: Cell<(u32, u32)>,
    /// Whether the user is dragging one of the window's edges now.
    sizing: Cell<bool>,
    /// Whether the window holds the size the desktop gave it (maximised, snapped, full
    /// screen) and shows a frame of another size in its middle, rather than take the size of
    /// the frames the guest draws for it ([`size_is_held`]).
    held: Cell<bool>,
    /// Whether the window manager was last told the window keeps its size ([`report_held`]).
    reported_held: Cell<bool>,
    /// Where the window is and how it is shown, as the window manager was last told, for a
    /// guest that follows it ([`report_place`]).
    reported_place: Cell<Option<WindowPlace>>,
    /// The cursor of the editor focused in the task, as the window manager last said, in the
    /// window's pixels at its scale; the input method gets it where the window shows it.
    ime_cursor: Cell<Option<ImeCursor>>,
    /// Whether the window is taking the size of a frame, which the guest is not asked for.
    following: Cell<bool>,
    /// What the app asked for and the user's F11 over it.
    mode: Cell<ModeState>,
    /// The mode the window is shown in now.
    shown_mode: Cell<WindowMode>,
    /// Whether a window that fills its monitor shows its title bar now: the pointer came to
    /// the top edge, or Alt brought it out.
    revealed: Cell<bool>,
    /// Whether the keyboard brought the title bar out (Alt alone), or a touch or pen dragged
    /// down from the top edge did as Alt does, which keeps it out until Alt again, Esc or a
    /// press in the app, wherever the pointer goes.
    revealed_by_keys: Cell<bool>,
    /// Whether Alt is being pressed alone, which brings a full screen window's title bar out.
    alt_tap: Cell<AltTap>,
    /// Whether the user may resize the window, as the user's settings for the app say.
    resizable: Cell<bool>,
    /// The shape the client area keeps while the task's app cannot be resized, as the window
    /// manager last said: the window then resizes only from its corners, at this ratio.
    aspect: Cell<Option<Aspect>>,
    /// Whether the pointer at the top edge brings out the title bar of the window while it
    /// fills its monitor, as the user's settings for the app say. Off until the window manager
    /// says otherwise.
    top_edge_reveal: Cell<bool>,
    /// Where an ordinary window was before it filled its monitor or went into
    /// picture-in-picture, for when it comes back.
    restore: Cell<Option<WINDOWPLACEMENT>>,
    /// Whether the window is sizing itself (for the guest, or for a change of mode) rather than
    /// being sized by the user.
    self_sizing: Cell<bool>,
    /// Whether the window is taking the size the desktop suggests for its monitor's new scale,
    /// which it takes at once rather than wait for a frame of it.
    rescaling: Cell<bool>,
    /// Where a screenshot that failed says why.
    logger: Option<Arc<CompositorLogger>>,
    /// The icons the window shows in place of its program's, once the window manager sent
    /// the app's new icon; kept while the window shows them.
    icons: RefCell<Option<super::live_icon::WindowIcons>>,
    /// The media buttons in the window's taskbar preview, while the app has a media session.
    thumb_bar: super::thumb_bar::ThumbBar,
}

/// Shows the app's media session on the media buttons of `hwnd`'s taskbar preview, and logs
/// why when the taskbar does not take them.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn sync_thumb_bar(hwnd: HWND, data: &WindowData, step: ThumbBarStep) {
    let result = match step {
        ThumbBarStep::Created => data.thumb_bar.button_created(hwnd as isize),
        ThumbBarStep::Changed => data.thumb_bar.update(hwnd as isize),
        ThumbBarStep::Restyled => data.thumb_bar.restyle(hwnd as isize),
    };
    if let Err(why) = result {
        note(data.logger.as_deref(), &why);
    }
}

/// What the media buttons of a window's taskbar preview follow.
#[derive(Clone, Copy)]
enum ThumbBarStep {
    /// The taskbar made the window's button.
    Created,
    /// The app's media session changed.
    Changed,
    /// The window's DPI or the theme changed.
    Restyled,
}

/// Gives the window the app's icon the window manager sent, if it sent one, at the sizes of
/// the window's DPI, and with `repaint` draws its title bar again with it (a window that is
/// still opening draws it when it first paints).
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn take_live_icon(hwnd: HWND, data: &WindowData, repaint: bool) {
    let Some(icon) = super::live_icon::current() else {
        return;
    };
    if let Some(icons) = super::live_icon::apply(hwnd, &icon.icon_png) {
        // The icons the window showed until now are destroyed only after it let go of them.
        data.icons.replace(Some(icons));
    }
    if repaint {
        let presenter = data.presenter.borrow().clone();
        data.caption.repaint(hwnd, presenter.as_deref());
    }
}

/// The UI thread's state, reached from the message window's procedure.
struct Ui {
    open: HashMap<i32, HWND>,
    commands: Receiver<ToHost>,
    setup: UiSetup,
    /// Whether the windows' system menu offers New window, as the window manager last said.
    new_window: bool,
    /// What is done when the first window has opened, until it is done.
    first_window: Cell<Option<FirstWindow>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn register_class(
    name: &str,
    procedure: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> Result<(), String> {
    let name = wide(name);
    // SAFETY: the class structure and its name live through the call.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        // The program's own icon: the app's, in an app's copy of this program.
        let icon = LoadIconW(module, ICON_ID as *const u16);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(procedure),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: icon,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: name.as_ptr(),
            hIconSm: icon,
        };
        if RegisterClassExW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!(
                "could not register the window class: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

fn run(mut setup: UiSetup, commands: Receiver<ToHost>, ready: Sender<Result<isize, String>>) {
    // SAFETY: plain Win32 calls on this thread's own windows.
    unsafe {
        // Sizes are in real pixels on every monitor; a window that moves to a monitor of
        // another scale is told so (WM_DPICHANGED) instead of being stretched by Windows.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let names = setup.looks.window.names;
        let message_class = format!("{}{MESSAGE_CLASS}", names.class_prefix);
        if let Err(why) = register_class(names.task_window_class, task_window_proc)
            .and_then(|()| register_class(&message_class, message_window_proc))
        {
            let _ = ready.send(Err(why));
            return;
        }
        let class = wide(&message_class);
        let message_window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        );
        if message_window.is_null() {
            let _ = ready.send(Err(format!(
                "could not create the window host's message window: {}",
                std::io::Error::last_os_error()
            )));
            return;
        }
        // The app's key map, which the task windows turn keys into touches by.
        super::key_mapping::start(
            &setup.package,
            setup.key_maps.take(),
            setup.input.clone(),
            key_map_frame,
            key_map_view_lock,
            view_has_mouse,
            key_map_caption,
            message_window as isize,
            setup.logger.clone(),
            setup.looks.window.names,
            setup.key_map_model,
        );
        UI.with(|ui| {
            *ui.borrow_mut() = Some(Ui {
                open: HashMap::new(),
                commands,
                first_window: Cell::new(setup.first_window.take()),
                setup,
                new_window: false,
            });
        });
        let _ = ready.send(Ok(message_window as isize));
        MESSAGE_WINDOW.with(|window| window.set(message_window as isize));
        let takes_drops = UI.with(|ui| {
            ui.borrow()
                .as_ref()
                .is_some_and(|ui| ui.setup.drops.is_some() || drop_target::are_drags_heard())
        });
        if takes_drops {
            if let Err(why) = drop_target::prepare_thread() {
                UI.with(|ui| {
                    if let Some(ui) = ui.borrow_mut().as_mut() {
                        ui.setup.drops = None;
                        ui.log(&why);
                    }
                });
            }
        }
        // The input methods compose in the windows through the text services framework, which
        // runs on this thread, started when a window first needs it (`ime`).

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            // A key or button the app's key map takes is neither translated into a
            // character nor seen by the window.
            super::keys::follow_character(&message);
            if super::key_mapping::intercept(&message) {
                continue;
            }
            // A key that goes to the app as a key event makes no character either.
            super::keys::translate(&message);
            DispatchMessageW(&message);
        }

        let ui = UI.with(|ui| ui.borrow_mut().take());
        if let Some(mut ui) = ui {
            // First, so no dialog loses its owner and comes to the taskbar on the way out.
            super::overlay::close_all(&ui.setup);
            let open: Vec<i32> = ui.open.keys().copied().collect();
            for task_id in open {
                ui.close(task_id);
            }
            ui.publish();
        }
        tsf::end_thread();
        KillTimer(message_window, TICK_TIMER);
        DestroyWindow(message_window);
    }
}

unsafe extern "system" fn message_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_APP_COMMANDS => {
            let handled = UI.with(|ui| match ui.try_borrow_mut() {
                Ok(mut ui) => {
                    if let Some(ui) = ui.as_mut() {
                        ui.drain_commands();
                    }
                    true
                }
                Err(_) => false,
            });
            if !handled {
                // Reached from inside the UI's own work; try again once it is done.
                PostMessageW(hwnd, message, wparam, lparam);
            }
            0
        }
        WM_APP_QUIT => {
            PostQuitMessage(0);
            0
        }
        _ if message == super::key_mapping::map_changed_message(looks().window.names) => {
            super::key_mapping::map_arrived();
            0
        }
        WM_TIMER | WM_APP_TICK => {
            run_ticks(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// Lets the tree of the window `hwnd` do what is due (a watch gone quiet stops, a watch that
/// ended by itself is let go, a client is told the window no longer loads), and returns when
/// it is due next. While the tree is in use (this runs from inside its own work) what it
/// said last stands, when that is still to come; a time already past waits for the tree's
/// next message ([`WM_APP_ACCESSIBILITY`]), which looks again.
fn check_tree(hwnd: HWND, data: &WindowData) -> Option<Instant> {
    match data.accessibility.try_borrow_mut() {
        Ok(mut tree) => {
            let due = tree.tick(hwnd as isize);
            data.accessibility_due.set(due);
            due
        }
        Err(_) => data
            .accessibility_due
            .get()
            .filter(|at| *at > Instant::now()),
    }
}

/// Something the tree of the window `hwnd` waits on happened: it looks now, and the UI
/// thread is rung when that makes it due sooner than it said before.
fn tree_may_be_due(hwnd: HWND, data: &WindowData) {
    let before = data.accessibility_due.get();
    if let Some(at) = check_tree(hwnd, data) {
        if rings_for(before, at) {
            ring_this_tick();
        }
    }
}

unsafe fn window_data<'a>(hwnd: HWND) -> Option<&'a WindowData> {
    let data = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowData;
    data.as_ref()
}

/// Whether a task window's pointer is locked for its key map's mouse view now, which the left
/// button's control needs.
///
/// # Safety
///
/// `hwnd` is a window of this thread.
pub unsafe fn view_has_mouse(hwnd: HWND) -> bool {
    window_data(hwnd).is_some_and(|data| data.pointer.view_has_mouse())
}

/// Where a task window's task frame is, for its key map.
///
/// # Safety
///
/// `hwnd` is a task window of this thread.
unsafe fn key_map_frame(hwnd: HWND) -> Option<super::key_mapping::TaskFrame> {
    let data = window_data(hwnd)?;
    let (task_size, in_client) = data.pointer.frame_in(super::pointer::client_size(hwnd));
    Some(super::key_mapping::TaskFrame {
        task_size,
        in_client,
        title_bar: data.caption.bar_height(hwnd) as f32,
    })
}

/// Locks the pointer of a task window for its key map's mouse view, or lets it go.
///
/// # Safety
///
/// `hwnd` is a task window of this thread.
unsafe fn key_map_view_lock(hwnd: HWND, on: bool) {
    if let Some(data) = window_data(hwnd) {
        data.pointer.mouse_view(hwnd, on);
    }
}

/// The registered message the window manager sends the task window in front before it opens
/// a focused window in another window host.
fn pass_foreground_message() -> u32 {
    thread_local! {
        static MESSAGE: u32 = crate::foreground::pass_to_window_manager_message_of(looks().window.names);
    }
    MESSAGE.with(|message| *message)
}

/// Draws a task window's title bar again for its key map cells.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread.
unsafe fn key_map_caption(hwnd: HWND) {
    if let Some(data) = window_data(hwnd) {
        data.caption.paint(hwnd, data.presenter.borrow().as_deref());
        // The key map cells came, went or changed: UI Automation hears of it too.
        sync_caption_buttons(hwnd, data);
    }
}

/// The registered message a tap tool sends before a press it injects through the local API.
fn trace_press_message() -> u32 {
    thread_local! {
        static MESSAGE: u32 = window_marks::trace_press_message_of(looks().window.names);
    }
    MESSAGE.with(|message| *message)
}

/// A press is coming at the point in lparam, in guest pixels, for the task in wparam.
/// While the input trace is on, the press is traced as one that came through the window, and
/// the window watches the pixels around it. Answers 1 when the window is the task's and
/// traces it.
unsafe fn trace_press(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(data) = window_data(hwnd) else {
        return 0;
    };
    if wparam as i32 != data.task_id || !input_trace_on() {
        return 0;
    }
    let (x, y) = window_marks::unpack_point(lparam);
    input_trace(
        "app.pointer",
        data.task_id,
        &format!(
            "phase=Down source={} x={x} y={y}",
            looks().window.names.thread("tap")
        ),
    );
    present::pressed(data.task_id, (x as f32, y as f32));
    1
}

unsafe extern "system" fn task_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(data) = window_data(hwnd) {
        // The taskbar made the window's button: its preview gets the media buttons.
        let created = super::thumb_bar::button_created_message();
        if created != 0 && message == created {
            sync_thumb_bar(hwnd, data, ThumbBarStep::Created);
            return 0;
        }
        // A click on a media button of the preview goes to the app's media session.
        if message == WM_COMMAND {
            if let Some(id) = super::thumb_bar::clicked(wparam) {
                let media = super::thumb_bar::current();
                if let Some(button) = super::thumb_bar::pressed(id, media.as_ref()) {
                    (data.report)(FromHost::MediaButton {
                        task_id: data.task_id,
                        button,
                    });
                }
                return 0;
            }
        }
        // The key map's touches lift when the window can no longer hear the releases of the
        // keys and buttons that hold them: it loses the keyboard, a loop of the system's own
        // (moving or sizing the window, its menu) takes the keys before the map sees them, or
        // another window takes the mouse from it.
        match message {
            WM_KILLFOCUS => super::key_mapping::ended(hwnd as isize, MapEnd::FocusLost),
            WM_ENTERSIZEMOVE | WM_ENTERMENULOOP => {
                super::key_mapping::ended(hwnd as isize, MapEnd::SystemLoop)
            }
            WM_CAPTURECHANGED if lparam as HWND != hwnd => {
                super::key_mapping::ended(hwnd as isize, MapEnd::MouseLost)
            }
            _ => {}
        }
        // The guest's items of the system menu; Windows' own commands go on below.
        if message == WM_SYSCOMMAND {
            // How the move or size loop that may follow starts: an edge drag is the size
            // command only, whatever WM_SIZING Windows sends inside a title bar move.
            let command = (wparam & 0xfff0) as u32;
            if let Some(kind) = LoopKind::started_by(command == SC_SIZE, command == SC_MOVE) {
                data.loop_kind.set(kind);
            }
            if let Some(item) = system_menu::chosen(wparam) {
                menu_chosen(hwnd, data, item);
                return 0;
            }
            match MenuCommand::chosen(wparam) {
                Some(MenuCommand::KeyMapping) => {
                    super::key_mapping::toggle_editor(hwnd as isize);
                    return 0;
                }
                // The window manager turns a window that keeps its shape.
                Some(MenuCommand::Turn) => {
                    (data.report)(FromHost::MenuChosen {
                        task_id: data.task_id,
                        action: MenuAction::Turn,
                    });
                    return 0;
                }
                _ => {}
            }
        }
        // While the pointer is locked for an app's pointer capture or the key map's mouse
        // view, the mouse is theirs alone: nothing of the window's own (its title bar, its
        // edges, a revealed band) takes it, and the pointer stays hidden.
        if let Some(result) = data.pointer.locked_message(hwnd, message, wparam, lparam) {
            return result;
        }
        // A window that fills its monitor shows its title bar on Alt alone too, and hides it
        // on Esc or a press in the app. It sees every key first, F11 too, so Alt+F11 is never
        // taken for Alt alone.
        if let Some(result) = reveal_message(hwnd, data, message, wparam, lparam) {
            return result;
        }
        if let Some(result) = mode_message(hwnd, data, message, wparam, lparam) {
            return result;
        }
        let presenter = data.presenter.borrow().clone();
        // A window that fills its monitor shows its title bar while the pointer is at the top
        // edge, and takes it away once the pointer goes below it or out of the window.
        if !titled(data) {
            follow_reveal(hwnd, data, message, lparam, presenter.as_deref());
        }
        // The window menu: a click on the icon, a right click on the title bar, Alt+Space. A
        // window that fills its monitor keeps it, for Alt+Space and its revealed title bar.
        let hit = |x: i32, y: i32| {
            let at = ((y as u16 as LPARAM) << 16) | (x as u16 as LPARAM);
            SendMessageW(hwnd, WM_NCHITTEST, 0, at) as u32
        };
        if let Some(what) = window_menu::menu_message(message, wparam, lparam, &hit) {
            match what {
                MenuMessage::Open(opening) => open_window_menu(hwnd, data, opening),
                // Posted, as Windows posts it for a double click on a window's icon.
                MenuMessage::Close => {
                    PostMessageW(hwnd, WM_SYSCOMMAND, SC_CLOSE as WPARAM, 0);
                }
                MenuMessage::Swallow => {}
            }
            return 0;
        }
        // The maximise button an app draws itself is the app's, and the desktop's too.
        if data.caption.is_the_apps()
            && (wparam as u32 == HTMAXBUTTON || message == WM_NCMOUSELEAVE)
            && data.pointer.over_app_button(hwnd, message, lparam)
        {
            data.caption.follow_leave(hwnd, message);
            // The desktop opens its layouts from the hover, and would act on a press itself.
            return if matches!(message, WM_NCMOUSEMOVE | WM_NCMOUSELEAVE) {
                DefWindowProcW(hwnd, message, wparam, lparam)
            } else {
                0
            };
        }
        if data.caption.is_the_apps()
            && message == WM_SETCURSOR
            && lparam as u32 & 0xffff == HTMAXBUTTON
            && data.pointer.show_look()
        {
            return 1;
        }
        // The title bar first: what lies in it is the window's, never the app's. A window that
        // fills its monitor has one only while it is revealed, and lays out no frame for it.
        let revealed = !titled(data) && data.revealed.get() && message != WM_NCCALCSIZE;
        if titled(data) || revealed {
            if let Some(result) =
                data.caption
                    .handle(hwnd, message, wparam, lparam, presenter.as_deref())
            {
                // Its band neither drags nor resizes a window that fills its monitor.
                if revealed && message == WM_NCHITTEST {
                    return full_screen_hit(result);
                }
                return result;
            }
        }
        if let Some(result) = data.pointer.handle(hwnd, message, wparam, lparam) {
            // A touch or pen dragged down from the top edge of a window that fills its monitor
            // does what Alt does, for a computer without a keyboard. The pointer has already
            // cancelled the app's contact.
            if data.pointer.take_edge_swipe() {
                edge_swipe_reveal(hwnd, data);
            }
            return result;
        }
        if let Some(result) = data.keys.handle(hwnd, message, wparam, lparam) {
            return result;
        }
        if let Some(result) = data.ime.handle(hwnd, message, wparam, lparam) {
            return result;
        }
    }
    if message == trace_press_message() {
        return trace_press(hwnd, wparam, lparam);
    }
    if message == pass_foreground_message() {
        // The window manager is about to open, in another window host, a window that input
        // here asked for (an app this one opened). This window, in front, passes its right to
        // take the foreground to the window manager, which passes it to that window host.
        return crate::foreground::pass_to_window_manager_of(looks().window.names) as LRESULT;
    }
    if message == WM_APP_DRAG_OUT {
        // An app's drag out of this window: the host's drag runs here until it is dropped.
        drag_source::run_pending(lparam);
        return 0;
    }
    match message {
        WM_NCCREATE => {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_SIZE => {
            // Minimizing hides the window, and restoring it shows it again: the window manager
            // lets the guest sleep once no window is shown.
            if let Some(data) = window_data(hwnd) {
                let minimized = wparam as u32 == SIZE_MINIMIZED;
                // A minimized window lets a pointer capture go, and holds the pointer for one
                // again once it is shown.
                data.pointer.minimized(hwnd, minimized);
                // The key map's mouse view turns off with it, and its touches lift.
                if minimized {
                    super::key_mapping::ended(hwnd as isize, MapEnd::Minimized);
                }
                // A minimized window lets its swapchain go, and a restored one shows its
                // newest frame again before the frame of its size goes up below.
                if let Some(presenter) = data.presenter.borrow().clone() {
                    if minimized {
                        presenter.hide();
                    } else {
                        presenter.show();
                    }
                }
                if data.reporting.get() && data.minimized.replace(minimized) != minimized {
                    (data.report)(FromHost::Shown {
                        task_id: data.task_id,
                        shown: !minimized,
                    });
                    if minimized {
                        if let Some(give_back) = GIVE_BACK_MINIMIZED.get() {
                            give_back();
                        }
                    }
                }
            }
            if wparam as u32 != SIZE_MINIMIZED {
                let width = (lparam & 0xffff) as u32;
                let height = ((lparam >> 16) & 0xffff) as u32;
                if let Some(data) = window_data(hwnd) {
                    if let Some(presenter) = data.presenter.borrow().clone() {
                        // The frame of this size goes up with it, in the same commit. The size
                        // was reported when it was proposed (WM_WINDOWPOSCHANGING). A window
                        // that grew shows its last frame where it was on the screen until
                        // then, and one that shrank shows it from its top left, cropped; one
                        // taking a new monitor scale has no place to keep it in.
                        let now = client_on_screen(hwnd, (width, height));
                        let before = data
                            .client_on_screen
                            .get()
                            .filter(|_| !data.rescaling.get());
                        presenter.view_resized_on_screen(before, now);
                    }
                    // A window that holds its size shows its frame in its new middle.
                    if data.held.get() {
                        place_ime_cursor(hwnd, data);
                    }
                    // A maximise or a restore changes whether the window keeps its size.
                    report_held(hwnd, data);
                    // The buttons reached the new right end above, in the commit that showed the
                    // content at this size, with Restore in the middle once the window is
                    // maximized; nothing ahead of it draws or waits. The band is drawn again
                    // here for its new width. A window taking the rectangle of a new monitor scale
                    // has its title bar drawn once its SetWindowPos returns (WM_DPICHANGED):
                    // drawn here as well, the title at the new scale and the call to the window
                    // manager held up the desktop's move of the window.
                    if titled(data) && !data.rescaling.get() {
                        timed(Part::Caption, || {
                            data.caption.paint(hwnd, data.presenter.borrow().as_deref())
                        });
                    }
                    // The buttons move with the right edge, the middle one is Restore while
                    // the window is maximized, and a narrow window has no icon's cell.
                    timed(Part::Buttons, || sync_caption_buttons(hwnd, data));
                }
            }
            0
        }
        WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE => {
            if let Some(data) = window_data(hwnd) {
                if message == WM_ENTERSIZEMOVE {
                    data.drag_edges.set((false, false));
                }
                data.drag_pointer.set(None);
                // WM_SIZING says when the drag is of an edge.
                data.sizing.set(false);
                if let Some(presenter) = data.presenter.borrow().as_deref() {
                    presenter.set_edge_drag(false);
                }
                if message == WM_EXITSIZEMOVE {
                    data.loop_kind.set(LoopKind::None);
                }
                // A click on the title bar enters the loop whether or not it moves the window,
                // as the first click of a double click does: the drag is reported only once
                // the window moves (WM_MOVING) or an edge is dragged (WM_SIZING).
                let mut move_loop = data.move_loop.get();
                let report = if message == WM_ENTERSIZEMOVE {
                    move_loop.entered();
                    None
                } else {
                    move_loop.exited()
                };
                data.move_loop.set(move_loop);
                let entered = message == WM_ENTERSIZEMOVE;
                data.in_move_loop.set(entered);
                if trace_detailed() {
                    if !entered {
                        trace_move_ended(data.logger.as_deref(), data.task_id);
                    }
                    let event = if entered { "enter" } else { "exit" };
                    let detail = format!("event={event} {}", placement_words(hwnd));
                    trace_window(data, "win.move_loop", window_rect(hwnd), &detail);
                }
                if let Some(dragging) = report {
                    (data.report)(FromHost::Dragging {
                        task_id: data.task_id,
                        dragging,
                    });
                }
                // The drop may have snapped the window: it keeps that rectangle (held), and the
                // guest is asked for its client size, instead of the window taking the size of
                // the frame it still shows.
                if !entered {
                    take_kept_frame(hwnd, data);
                    report_place(hwnd, data, None);
                }
            }
            0
        }
        WM_MOVING => {
            if let Some(data) = window_data(hwnd) {
                report_drag_started(data);
                if trace_detailed() {
                    let (pos, size) = rect_parts(&*(lparam as *const RECT));
                    trace_moving(data.logger.as_deref(), data.task_id, pos, size);
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_SIZING => {
            // Which edge the user drags, for when the window later takes the size of a frame.
            if let Some(data) = window_data(hwnd) {
                let edge = wparam as u32;
                report_drag_started(data);
                // Inside a title bar move loop Windows sends WM_SIZING when it changes the
                // size itself (the restore as the drag starts, a snap preview, the drop on a
                // snap zone): those sizes are taken as they are.
                if is_edge_drag(data.loop_kind.get(), true) {
                    data.sizing.set(true);
                    if let Some(presenter) = data.presenter.borrow().as_deref() {
                        presenter.set_edge_drag(true);
                    }
                    let left = matches!(edge, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT);
                    let top = matches!(edge, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT);
                    data.drag_edges.set((left, top));
                    // A window that keeps its shape takes the size of its ratio that follows
                    // the pointer, with the corner opposite the one dragged where it was.
                    if let Some(aspect) = data.aspect.get() {
                        keep_aspect(hwnd, data, aspect, &mut *(lparam as *mut RECT), left, top);
                    }
                }
            }
            let result = DefWindowProcW(hwnd, message, wparam, lparam);
            // Where the pointer has the window now: the size loop's last proposal may come from
            // an older rectangle (edge_drag_proposal).
            if let Some(data) = window_data(hwnd).filter(|data| data.sizing.get()) {
                let (pos, size) = rect_parts(&*(lparam as *const RECT));
                data.drag_pointer
                    .set(Some((pos.0, pos.1, size.0 as i32, size.1 as i32)));
            }
            result
        }
        WM_APP_FRAME_READY => {
            if let Some(data) = window_data(hwnd) {
                take_kept_frame(hwnd, data);
            }
            0
        }
        WM_APP_BAND_COLOUR => {
            // The app's frames show whether it leaves the title bar's band empty, and how
            // light the band is.
            if let Some(data) = window_data(hwnd) {
                let sample = unpack_band_sample(wparam, lparam);
                let presenter = data.presenter.borrow().clone();
                data.caption.set_sample(hwnd, sample, presenter.as_deref());
            }
            0
        }
        WM_GETMINMAXINFO => {
            let Some(data) = window_data(hwnd) else {
                return DefWindowProcW(hwnd, message, wparam, lparam);
            };
            let dpi = GetDpiForWindow(hwnd).max(96);
            let info = &mut *(lparam as *mut MINMAXINFO);
            let max = data.max_client.get();
            // No largest size: a maximised, snapped or full screen window takes the size the
            // desktop gives it on its own monitor, and shows the largest frame the guest draws in
            // its middle when the guest's display holds less (size_is_held, frame_placement).
            // Windows keeps every size it applies within the tracking sizes, a maximised
            // window's too, so a largest tracking size would keep it from filling its monitor.
            // A window the user drags larger than the guest can draw keeps the size of the
            // largest frame the guest draws instead (keep_to_frame).
            //
            // A maximised window fills its own monitor's work area and no more: left to
            // Windows, its client area, which reaches under the title bar, could be the whole
            // monitor, under the taskbar, and the guest would be asked for the monitor's size
            // (maximized_outer). WM_WINDOWPOSCHANGING keeps it to that size as well.
            if titled(data) {
                if let Some(outer) = maximized_window_outer(hwnd, None) {
                    info.ptMaxSize = POINT {
                        x: outer.0,
                        y: outer.1,
                    };
                    info.ptMaxTrackSize = POINT {
                        x: info.ptMaxTrackSize.x.max(outer.0),
                        y: info.ptMaxTrackSize.y.max(outer.1),
                    };
                }
            }
            // Never smaller than the guest gives this task, which its app may declare: the guest
            // would keep the task larger than the window, and no frame could show 1:1.
            let min = crate::compositor::window_sizing::min_client_size(
                looks().window.model,
                dpi,
                max,
                data.min_client.get(),
            );
            let (width, height) = window_outer(hwnd, min, dpi);
            info.ptMinTrackSize = POINT {
                x: width.max(info.ptMinTrackSize.x),
                y: height.max(info.ptMinTrackSize.y),
            };
            0
        }
        WM_WINDOWPOSCHANGING => {
            // What Windows asks for, and each step below that changes it, for the trace.
            let snap = |pos: &WINDOWPOS| (pos.x, pos.y, pos.cx, pos.cy, pos.flags);
            let asked = snap(&*(lparam as *const WINDOWPOS));
            let mut why: Vec<&str> = Vec::new();
            let result = DefWindowProcW(hwnd, message, wparam, lparam);
            let pos = &mut *(lparam as *mut WINDOWPOS);
            let mut step = |pos: &WINDOWPOS, last: &mut (i32, i32, i32, i32, u32), word| {
                if snap(pos) != *last {
                    why.push(word);
                    *last = snap(pos);
                }
            };
            let mut last = asked;
            step(pos, &mut last, "min_max");
            // A window fixed in size takes no size the user proposes (a snap, say); the sizes
            // it gives itself, for the guest or for a change of mode, still apply.
            if let Some(data) = window_data(hwnd) {
                let user = !data.self_sizing.get() && !data.following.get();
                let normal = data.shown_mode.get() == WindowMode::Normal;
                if !data.resizable.get() && user && normal {
                    pos.flags |= SWP_NOSIZE;
                }
            }
            step(pos, &mut last, "fixed_size");
            // A maximised window's client area is its own monitor's work area, whatever size
            // was proposed, before the guest is asked for it below: never the whole monitor,
            // under the taskbar, and never a size measured on another monitor.
            if IsZoomed(hwnd) != 0
                && IsIconic(hwnd) == 0
                && pos.flags & SWP_NOSIZE == 0
                && window_data(hwnd).is_some_and(titled)
            {
                let proposed = RECT {
                    left: pos.x,
                    top: pos.y,
                    right: pos.x + pos.cx,
                    bottom: pos.y + pos.cy,
                };
                let on = (pos.flags & SWP_NOMOVE == 0).then_some(&proposed);
                if let Some((width, height)) = maximized_window_outer(hwnd, on) {
                    pos.cx = width;
                    pos.cy = height;
                }
            }
            step(pos, &mut last, "max_work_area");
            // A window that keeps its shape takes the largest size of its ratio inside the
            // area the desktop proposes (a maximise, a snap), in that area's middle. The user's
            // corner drag was kept to the ratio already (keep_aspect), and the sizes the window
            // gives itself, for the guest or a turn, have it.
            if let Some(data) = window_data(hwnd) {
                if let Some(aspect) = data.aspect.get() {
                    let desktop = !data.sizing.get()
                        && !data.self_sizing.get()
                        && !data.following.get()
                        && !data.rescaling.get()
                        && data.shown_mode.get() == WindowMode::Normal;
                    // A move keeps the size it has, whatever pixel its ratio rounds to.
                    let mut now: RECT = std::mem::zeroed();
                    GetWindowRect(hwnd, &mut now);
                    let resized = (now.right - now.left, now.bottom - now.top) != (pos.cx, pos.cy);
                    if desktop && resized && pos.flags & SWP_NOSIZE == 0 && IsIconic(hwnd) == 0 {
                        let (x, y, width, height) = fit_in_area(
                            aspect,
                            (pos.x, pos.y, pos.cx.max(1) as u32, pos.cy.max(1) as u32),
                            frame_of(hwnd),
                        );
                        if pos.flags & SWP_NOMOVE == 0 {
                            pos.x = x;
                            pos.y = y;
                        }
                        pos.cx = width as i32;
                        pos.cy = height as i32;
                    }
                }
            }
            step(pos, &mut last, "aspect");
            // DefWindowProc above has already kept the proposed size to WM_GETMINMAXINFO.
            if pos.flags & SWP_NOSIZE == 0 && IsIconic(hwnd) == 0 {
                if let Some(data) = window_data(hwnd) {
                    // A maximised, snapped or full screen window keeps the size proposed,
                    // whatever size the guest gives its task. A new monitor scale changes
                    // nothing about that.
                    // In the user's edge drag the window goes where the pointer has it, the
                    // size loop's closing proposal included, which Windows may build from a
                    // rectangle the window was held to earlier in the drag.
                    let user_drag = data.sizing.get()
                        && !data.self_sizing.get()
                        && !data.following.get()
                        && !data.rescaling.get();
                    let (x, y, cx, cy) = edge_drag_proposal(
                        data.drag_pointer.get(),
                        (pos.x, pos.y, pos.cx, pos.cy),
                        user_drag,
                    );
                    if pos.flags & SWP_NOMOVE == 0 {
                        pos.x = x;
                        pos.y = y;
                    }
                    pos.cx = cx;
                    pos.cy = cy;
                    if !data.rescaling.get() {
                        set_held(hwnd, data, holds_proposed_size(hwnd, data, pos));
                    }
                    keep_to_frame(hwnd, data, pos);
                }
            }
            step(pos, &mut last, "keep_to_frame");
            // A maximised window fills its work area, and has its client area at the work
            // area's corner, whatever position was proposed. One smaller than the work area
            // is centred on it rather than left in its top left corner.
            if IsZoomed(hwnd) != 0 && pos.flags & (SWP_NOMOVE | SWP_NOSIZE) == 0 {
                let proposed = RECT {
                    left: pos.x,
                    top: pos.y,
                    right: pos.x + pos.cx,
                    bottom: pos.y + pos.cy,
                };
                if let Some(work) = work_area(&proposed) {
                    let (left, top) = maximized_border(hwnd);
                    pos.x = maximized_position(work.left, work.right - work.left, pos.cx, left);
                    pos.y = maximized_position(work.top, work.bottom - work.top, pos.cy, top);
                }
            }
            step(pos, &mut last, "max_position");
            if let Some(data) = window_data(hwnd).filter(|_| trace_detailed()) {
                trace_pos_changing(hwnd, data, asked, snap(pos), &why);
            }
            result
        }
        WM_WINDOWPOSCHANGED => {
            // Sends WM_SIZE, where the window takes a new size with its frame. A size it chose
            // and did not get no longer holds frames back.
            let result = DefWindowProcW(hwnd, message, wparam, lparam);
            note_full_screen_off_monitor(hwnd, &*(lparam as *const WINDOWPOS));
            // The key map's hints and editor follow the window.
            super::key_mapping::window_moved(hwnd as isize);
            // So do the menus the app has open over it.
            super::overlay::owner_moved(hwnd);
            // A pointer held for a pointer capture stays inside the client area where it is now.
            if let Some(data) = window_data(hwnd) {
                data.pointer.placed(hwnd);
            }
            if let Some(data) = window_data(hwnd).filter(|_| trace_detailed()) {
                let pos = &*(lparam as *const WINDOWPOS);
                let rect = window_rect(hwnd);
                let flags = pos.flags;
                if placement_worth_tracing(data, flags, rect.1) {
                    let detail = format!("{} {}", swp_words(flags), placement_words(hwnd));
                    trace_window(data, "win.pos_changed", rect, &detail);
                }
            }
            if let Some(presenter) =
                window_data(hwnd).and_then(|data| data.presenter.borrow().clone())
            {
                presenter.release_claim();
            }
            // Where the client area is now, for the next change of size (WM_SIZE above ran
            // with the place before). A minimized window is off every screen and keeps the
            // place it had.
            if let Some(data) = window_data(hwnd) {
                if IsIconic(hwnd) == 0 {
                    // A move to another monitor, or a new scale, changes how large the window
                    // can turn there.
                    report_room(hwnd, data);
                    let mut client: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut client);
                    let (_, size) = rect_parts(&client);
                    data.client_on_screen
                        .set(Some(client_on_screen(hwnd, size)));
                    report_place(hwnd, data, None);
                }
            }
            result
        }
        WM_DPICHANGED => {
            // The scale goes first, so the core shows the task at the new scale before the
            // resize below reports the window's new size. A task that follows its monitor
            // takes the monitor's density only when the move ends, at the size the window has
            // then, so the window keeps that size.
            let dpi = (wparam & 0xffff) as u32;
            let data = window_data(hwnd);
            if let Some(data) = data {
                (data.report)(FromHost::Dpi {
                    task_id: data.task_id,
                    dpi,
                });
                // The title bar's height follows the scale, and the task's inset with it.
                if titled(data) {
                    data.caption.report_height(hwnd, &*data.report);
                }
                // A splash still up keeps its icon sharp and its size on the new monitor.
                if let Some(presenter) = data.presenter.borrow().as_deref() {
                    presenter.splash_dpi_changed(dpi.max(96));
                }
                // The preview's media buttons are drawn again at the new scale.
                sync_thumb_bar(hwnd, data, ThumbBarStep::Restyled);
                // The app's icon the window manager sent is drawn again at the new scale.
                if data.icons.borrow().is_some() {
                    if let Some(icon) = super::live_icon::current() {
                        if let Some(icons) = super::live_icon::apply(hwnd, &icon.icon_png) {
                            data.icons.replace(Some(icons));
                        }
                    }
                }
            }
            // A per-monitor aware window is handed the rectangle that keeps its size in
            // points on the new monitor, and takes it at once (keep_to_frame), within what
            // the guest can draw and the new monitor's work area. The guest's display can be
            // larger than any monitor, and a window larger than its monitor reaches onto the
            // next one, which can change its scale again.
            let suggested = &*(lparam as *const RECT);
            let zoomed = IsZoomed(hwnd) != 0;
            let mut limit = (i32::MAX, i32::MAX);
            // A window that holds the size the desktop gives it (maximised, snapped, full
            // screen) takes the suggested size whole, and shows the largest frame the guest draws
            // in its middle.
            let held = zoomed || data.is_some_and(|data| data.held.get());
            if let Some(max) = data
                .and_then(|data| data.max_client.get())
                .filter(|_| !held)
            {
                limit = outer_size(max, dpi.max(96), zoomed);
            }
            // A maximized window is kept to its monitor by Windows, and one that fills its
            // monitor covers more than the work area.
            //
            // While the user drags the window, it keeps the size the desktop suggests up to the
            // whole monitor, as a native window does: cut to the work area, it would come out
            // shorter than the desktop's size to the eye (the taskbar's height), take another
            // shape under the user's hand, and come back a different size when dragged back.
            // Only a window larger than the monitor is cut, so it cannot reach the next one.
            let dragged = data.is_some_and(|data| data.in_move_loop.get());
            if !zoomed && data.is_some_and(titled) {
                if let Some(work) = area_near(suggested, !dragged) {
                    limit = (
                        limit.0.min(work.right - work.left),
                        limit.1.min(work.bottom - work.top),
                    );
                }
            }
            let (x, y, width, height) = rescaled_rect(
                (
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                ),
                limit,
            );
            if let Some(data) = data {
                data.self_sizing.set(true);
                data.rescaling.set(true);
            }
            if let Some(data) = data {
                let ((sx, sy), (sw, sh)) = rect_parts(suggested);
                trace_window(
                    data,
                    "win.dpi_changed",
                    window_rect(hwnd),
                    &format!(
                        "dpi={dpi} suggested={sx},{sy},{sw}x{sh} limit={}x{} held={held} \
                         dragged={dragged}",
                        limit.0.min(99_999),
                        limit.1.min(99_999)
                    ),
                );
            }
            set_pos_traced(
                hwnd,
                std::ptr::null_mut(),
                (x, y, width, height),
                SWP_NOZORDER | SWP_NOACTIVATE,
                data,
                "dpi_changed",
            );
            if let Some(data) = data {
                data.rescaling.set(false);
                data.self_sizing.set(false);
                if titled(data) {
                    data.caption.paint(hwnd, data.presenter.borrow().as_deref());
                }
                // The title bar's cells follow the scale.
                sync_caption_buttons(hwnd, data);
            }
            0
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
            // The taskbar's theme or high contrast may have changed: the preview's media
            // buttons take their colour.
            if let Some(data) = window_data(hwnd) {
                sync_thumb_bar(hwnd, data, ThumbBarStep::Restyled);
            }
            // The caption's size, high contrast and the system colors may have changed.
            if let Some(data) = window_data(hwnd).filter(|data| titled(data)) {
                data.caption.report_height(hwnd, &*data.report);
                data.caption
                    .repaint(hwnd, data.presenter.borrow().as_deref());
                sync_caption_buttons(hwnd, data);
            }
            // A screen reader may have been turned on or off, and the work area may have
            // changed (the taskbar moved or resized).
            if message == WM_SETTINGCHANGE {
                if let Some(data) = window_data(hwnd) {
                    tree_may_be_due(hwnd, data);
                    report_room(hwnd, data);
                }
                // The animations setting and the accent the key map draws with.
                super::key_mapping::settings_changed();
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_ACTIVATE => {
            // Any other window that takes the foreground, the window menu's too, takes the
            // pointer back from a pointer capture.
            if let Some(data) = window_data(hwnd) {
                data.pointer
                    .activated(hwnd, (wparam & 0xffff) as u32 != WA_INACTIVE);
            }
            // The window menu takes the foreground while it is open; the window stays the
            // user's, and the app keeps its focus, as under Windows' own menu.
            let menu_took_it = (wparam & 0xffff) as u32 == WA_INACTIVE
                && window_data(hwnd).is_some_and(|data| data.caption.menu_open());
            if menu_took_it {
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
            if let Some(data) = window_data(hwnd) {
                if titled(data) {
                    data.caption.activated(
                        hwnd,
                        (wparam & 0xffff) as u32 != WA_INACTIVE,
                        data.presenter.borrow().as_deref(),
                    );
                }
                (data.report)(FromHost::Focus {
                    task_id: data.task_id,
                    focused: (wparam & 0xffff) as u32 != WA_INACTIVE,
                });
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        // Never painted white between frames: the visual covers the client area.
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            BeginPaint(hwnd, &mut paint);
            EndPaint(hwnd, &paint);
            0
        }
        WM_CLOSE => {
            // The window manager asks the guest to end the task and closes the window.
            if let Some(data) = window_data(hwnd) {
                data.pointer.close_requested(hwnd);
                (data.report)(FromHost::Closed {
                    task_id: data.task_id,
                });
            }
            0
        }
        WM_GETOBJECT => {
            let answered = window_data(hwnd).and_then(|data| {
                let mut tree = data.accessibility.try_borrow_mut().ok()?;
                tree.get_object(hwnd as isize, wparam, lparam)
            });
            match answered {
                Some(result) => result,
                None => DefWindowProcW(hwnd, message, wparam, lparam),
            }
        }
        WM_APP_KEY_MAP_CELL => {
            // A screen reader pressed a key map cell of the title bar.
            if let Some(cell) = crate::key_map_hud::KeyMapCell::from_index(wparam) {
                super::key_mapping::caption_click(hwnd as isize, cell);
            }
            0
        }
        WM_APP_ACCESSIBILITY => {
            // Taken out of the tree first: UI Automation may call back into the window.
            let target =
                window_data(hwnd).and_then(|data| data.accessibility.try_borrow().ok()?.events());
            if let Some(target) = target {
                target.raise(hwnd as isize);
            }
            // A client that is no screen reader read the tree or acted on it: the window
            // reads the task's tree once for it.
            if let Some(data) = window_data(hwnd) {
                if let Ok(mut tree) = data.accessibility.try_borrow_mut() {
                    tree.serve(hwnd as isize);
                }
                // What came may move when the tree is next due: a client that stopped
                // listening, a watch that ended, the first frame.
                tree_may_be_due(hwnd, data);
            }
            0
        }
        WM_NCDESTROY => {
            drop_target::revoke(hwnd as isize);
            if let Some(data) = window_data(hwnd) {
                // The window is really gone: it never holds the pointer again.
                data.pointer.closed(hwnd);
                data.ime.detach();
                data.keys.detach(hwnd);
                if let Ok(mut tree) = data.accessibility.try_borrow_mut() {
                    tree.close(hwnd as isize);
                }
            }
            super::pointer::forget_contacts(hwnd);
            // The screen's edges go back to Windows before the window goes, as the shell asks
            // of the properties it keeps for a window.
            let _ = super::pointer::take_edge_touches(hwnd, false);
            let data = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WindowData;
            if !data.is_null() {
                drop(Box::from_raw(data));
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// Shows `hwnd`'s window menu for `opening` ([`window_menu::show`]), under the icon's cell
/// for a click on the icon or Alt+Space. Once it closes, the title bar and the app's focus
/// follow whichever window has the foreground then.
unsafe fn open_window_menu(hwnd: HWND, data: &WindowData, opening: window_menu::Opening) {
    let layout = data.caption.layout(hwnd);
    let cell = layout.icon_cell().unwrap_or((0, 0, 0, layout.height));
    data.caption.set_menu_open(true);
    let turn = crate::compositor::window_menu::turn_item(data.aspect.get())
        .filter(|_| data.shown_mode.get() == WindowMode::Normal && IsZoomed(hwnd) == 0);
    window_menu::show(hwnd, opening, cell, data.resizable.get(), turn);
    data.caption.set_menu_open(false);
    let active = GetForegroundWindow() == hwnd;
    let presenter = data.presenter.borrow().clone();
    data.caption.activated(hwnd, active, presenter.as_deref());
    if !active {
        (data.report)(FromHost::Focus {
            task_id: data.task_id,
            focused: false,
        });
    }
}

/// The user chose `item` in `hwnd`'s system menu. The screenshot is taken here; the window
/// manager carries out the rest.
unsafe fn menu_chosen(hwnd: HWND, data: &WindowData, item: SystemMenuItem) {
    if item == SystemMenuItem::FullScreen {
        toggle_full_screen(hwnd, data, "the window menu's Full screen");
        return;
    }
    if item == SystemMenuItem::Screenshot {
        match data.presenter.borrow().clone() {
            Some(presenter) => super::screenshot::take(
                presenter,
                hwnd as isize,
                system_menu::display_text().screenshot_file,
                data.logger.clone(),
            ),
            None => note(
                data.logger.as_deref(),
                "the screenshot was not taken: the window shows no frames",
            ),
        }
        return;
    }
    if let Some(action) = system_menu::action(item) {
        // Each of these opens a window in another program (the app's new task, the guest's
        // settings, the subsystem's settings), which the window manager opens or starts. The user asked
        // for it here, so this window passes its right to take the foreground to the window
        // manager, which passes it to the program that opens the window.
        crate::foreground::pass_to_window_manager_of(looks().window.names);
        (data.report)(FromHost::MenuChosen {
            task_id: data.task_id,
            action,
        });
    }
}

/// A size is proposed for `hwnd` (`pos`, a step of a drag, a maximise, a move to another
/// monitor): the guest is asked for it, and the window takes the size of a frame instead, so
/// it is never shown at a size other than the frame in it. The edges the size change did not
/// move stay where they are.
unsafe fn keep_to_frame(hwnd: HWND, data: &WindowData, pos: &mut WINDOWPOS) {
    let dpi = GetDpiForWindow(hwnd).max(96);
    // The client area this outer size gives, as WM_NCCALCSIZE will lay it out within the same
    // move: a maximized window has a top border too.
    let (frame_width, frame_height) = window_outer(hwnd, (0, 0), dpi);
    let proposed = (
        (pos.cx - frame_width).max(0) as u32,
        (pos.cy - frame_height).max(0) as u32,
    );
    if proposed.0 == 0 || proposed.1 == 0 {
        return;
    }
    // A position change that keeps the window's outer size (a frame or style change, such as
    // the switch to maximized) proposes nothing new: only the client area it implies is kept
    // to the frame below, and the guest is not asked for it.
    let mut current: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut current);
    let same_outer =
        (pos.cx, pos.cy) == (current.right - current.left, current.bottom - current.top);
    // Not the size of a frame the window takes: the guest drew that one already.
    if data.reporting.get() && !data.following.get() && !same_outer {
        // A window that holds its size takes this one when the desktop applies it (WM_SIZE),
        // and the guest's frame for it can come first. The presenter is told before the ask
        // goes out, so it tells that frame from the app's old drawing in either order.
        if data.held.get() && !data.rescaling.get() {
            if let Some(presenter) = data.presenter.borrow().as_deref() {
                presenter.held_size_asked(proposed);
            }
        }
        // How the window is shown goes first, so the app draws this size as what it is.
        report_place(hwnd, data, Some(proposed));
        (data.report)(FromHost::Resized {
            task_id: data.task_id,
            width: proposed.0,
            height: proposed.1,
        });
    }
    let Some(presenter) = data.presenter.borrow().clone() else {
        return;
    };
    // The size the desktop suggests for a new monitor scale is taken at once. Kept at the old
    // frame's size, the window would be too large or too small for the new monitor by the
    // ratio of the scales, the desktop would find it on the monitor it came from, change its
    // scale back and suggest the size scaled the other way, and the window and its task would
    // flap between the two sizes.
    if data.rescaling.get() {
        presenter.scale_changed(proposed);
        return;
    }
    // Only the user's live drag of an edge holds the window to the frame it shows. Every other
    // size is the desktop placing the window (the end of a move loop that snaps, a snap layout,
    // Win+arrow, a maximise or restore): its rectangle is taken as it is, never replaced by
    // the old frame's size or moved to fit it. The guest was asked for the size above, the last
    // frame is shown 1:1 until the frame of the new size arrives, and a frame of another
    // size does not resize an arranged window (take_kept_frame).
    if !data.sizing.get() {
        return;
    }
    let Some(size) = presenter.size_for(proposed) else {
        return;
    };
    if size == proposed {
        return;
    }
    let (width, height) = window_outer(hwnd, size, dpi);
    // The edges the user drags, as WM_SIZING reported them. Comparing the proposal with the
    // current rectangle would miss a left or top edge drag that does not move that edge yet.
    let movable = pos.flags & SWP_NOMOVE == 0;
    let (left_edge, top_edge) = data.drag_edges.get();
    let (left_moved, top_moved) = (movable && left_edge, movable && top_edge);
    let (x, y, width, height) = frame_rect(FrameRectRequest {
        requested: (pos.x, pos.y, pos.cx, pos.cy),
        frame_outer: Some((width, height)),
        edge_drag: true,
        moves: (left_moved, top_moved),
    });
    if pos.flags & SWP_NOMOVE == 0 {
        pos.x = x;
        pos.y = y;
    }
    pos.cx = width;
    pos.cy = height;
}

/// Whether `hwnd` keeps the size `pos` proposes for it whatever size the guest gives its task:
/// it is maximised, full screen, or snapped by the desktop to a part of its monitor (a size
/// other than its restored one that neither the user's drag of an edge nor the window itself
/// chose).
unsafe fn holds_proposed_size(hwnd: HWND, data: &WindowData, pos: &WINDOWPOS) -> bool {
    let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
    placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    let off_normal_size = GetWindowPlacement(hwnd, &mut placement) != 0 && {
        let normal = placement.rcNormalPosition;
        (normal.right - normal.left, normal.bottom - normal.top) != (pos.cx, pos.cy)
    };
    size_is_held(SizeProposal {
        maximized: IsZoomed(hwnd) != 0,
        fills_monitor: !titled(data),
        user_sizing: data.sizing.get(),
        host_sizing: data.self_sizing.get() || data.following.get() || data.rescaling.get(),
        off_normal_size,
    })
}

/// The window holds the size the desktop gave it from now on (`held`), or takes the size of
/// its frames again: its frames, its pointer input, its UI Automation tree and its input
/// method's cursor all follow where the frame is in it.
unsafe fn set_held(hwnd: HWND, data: &WindowData, held: bool) {
    if data.held.replace(held) == held {
        return;
    }
    data.pointer.set_held(held);
    if let Ok(mut tree) = data.accessibility.try_borrow_mut() {
        tree.set_held(held);
    }
    if let Some(presenter) = data.presenter.borrow().as_deref() {
        presenter.set_held(held);
    }
    place_ime_cursor(hwnd, data);
    report_held(hwnd, data);
}

/// Tells the window manager whether the window keeps the size the desktop gave it, when that
/// changed: maximised or holding its size ([`apply_size`] ignores the sizes it is given then).
/// The window manager then asks the guest for the window's size once more when the task did not
/// take it in time, rather than give the window the task's size.
unsafe fn report_held(hwnd: HWND, data: &WindowData) {
    if !data.reporting.get() {
        return;
    }
    let held = IsZoomed(hwnd) != 0 || data.held.get();
    if data.reported_held.replace(held) != held {
        (data.report)(FromHost::Held {
            task_id: data.task_id,
            held,
        });
    }
}

/// Tells the window manager where the window is and how it is shown, when that changed since it
/// was last told and its guest follows it. `size` is the client area a change under way gives
/// the window, whose place is not known yet; `None` once the desktop has placed the window. A
/// window the user moves or sizes keeps its last place until the user lets go.
unsafe fn report_place(hwnd: HWND, data: &WindowData, size: Option<(u32, u32)>) {
    if !looks().guest.follows_windows || !data.reporting.get() || IsIconic(hwnd) != 0 {
        return;
    }
    let told = data.reported_place.get();
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    let now = client_on_screen(hwnd, rect_parts(&client).1);
    let (left, top) = match told {
        Some(told) if size.is_some() || data.in_move_loop.get() => (told.left, told.top),
        _ => now.origin,
    };
    let (width, height) = size.unwrap_or(now.size);
    let maximized = IsZoomed(hwnd) != 0;
    let full_screen = data.shown_mode.get() == WindowMode::Fullscreen;
    let place = WindowPlace {
        left,
        top,
        width,
        height,
        maximized,
        snapped: data.held.get() && !maximized && !full_screen,
        full_screen,
        resizing: data.sizing.get(),
    };
    if place.is_news(told.as_ref()) {
        data.reported_place.set(Some(place));
        (data.report)(FromHost::Placed {
            task_id: data.task_id,
            place,
        });
    }
}

/// Gives the input method the editor's cursor where the window shows it. The window manager
/// sends it in the window's pixels at the window's scale; a window that holds its size shows
/// its frame in its middle, at the scale that fits it there.
/// The key map editor over the window types a control's name (`editor`, its caret at
/// `caret` in client pixels), or stopped (`None`): the input method composes there instead of
/// in the app's editor, and goes back to the app's after.
///
/// # Safety
///
/// `hwnd` is a live task window of this thread.
pub(super) unsafe fn name_input(hwnd: HWND, editor: Option<ImeEditor>, caret: Option<ImeCursor>) {
    if let Some(data) = window_data(hwnd) {
        data.ime.name_input(editor, caret);
    }
}

unsafe fn place_ime_cursor(hwnd: HWND, data: &WindowData) {
    let Some(cursor) = data.ime_cursor.get() else {
        return;
    };
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    let view = (
        (client.right - client.left).max(0) as u32,
        (client.bottom - client.top).max(0) as u32,
    );
    let placed = match data.pointer.placement(view) {
        Some(placement) => placement.cursor(cursor, data.scale.get()),
        None => cursor,
    };
    data.ime.cursor_moved(placed);
}

/// A frame of another size than the window's is kept for it: the window takes its size, and
/// the frame is shown with it (WM_SIZE). The edges the user is not dragging stay put.
unsafe fn take_kept_frame(hwnd: HWND, data: &WindowData) {
    // A window that holds the size the desktop gave it shows every frame in it instead.
    if IsIconic(hwnd) != 0 || data.held.get() {
        return;
    }
    // The window the user moves by its title bar keeps the size Windows gives it until the
    // drop; the frame is taken once the loop ends (WM_EXITSIZEMOVE).
    if data.in_move_loop.get() && data.loop_kind.get() != LoopKind::Size {
        return;
    }
    let Some(presenter) = data.presenter.borrow().clone() else {
        return;
    };
    let Some(size) = presenter.kept_size() else {
        return;
    };
    // A window the desktop arranged (snapped) keeps its rectangle: the frame is shown in it and
    // the guest is asked for the window's size instead of the window taking the frame's.
    if kept_frame_action(false, IsWindowArranged(hwnd) != 0) == KeptFrame::HoldAndAsk {
        set_held(hwnd, data, true);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let (frame_width, frame_height) = window_outer(hwnd, (0, 0), dpi);
        let (_, (width, height)) = window_rect(hwnd);
        let client = (
            (width as i32 - frame_width).max(0) as u32,
            (height as i32 - frame_height).max(0) as u32,
        );
        if data.reporting.get() && client.0 > 0 && client.1 > 0 && client != size {
            (data.report)(FromHost::Resized {
                task_id: data.task_id,
                width: client.0,
                height: client.1,
            });
        }
        return;
    }
    let (width, height) = window_outer(hwnd, size, GetDpiForWindow(hwnd).max(96));
    let mut current: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut current);
    let (left_edge, top_edge) = data.drag_edges.get();
    let (mut x, mut y) = (
        if left_edge {
            current.right - width
        } else {
            current.left
        },
        if top_edge {
            current.bottom - height
        } else {
            current.top
        },
    );
    // A window that fills its monitor is centred on it when the guest cannot draw that much.
    if !titled(data) {
        if let Some(monitor) = monitor_rect(hwnd) {
            (x, y) = centred(&monitor, (width as u32, height as u32));
        }
    } else if IsZoomed(hwnd) != 0 {
        // A maximised window goes where a maximised window of the frame's size belongs on
        // its own monitor, not where its last frame was: that one was smaller and centred,
        // so a frame the size of the work area would start at its corner and run off the
        // screen. WM_WINDOWPOSCHANGING places it the same way; this keeps the rectangle
        // it measures on the window's own monitor.
        if let Some(work) = window_work_area(hwnd) {
            let (left, top) = maximized_border(hwnd);
            x = maximized_position(work.left, work.right - work.left, width, left);
            y = maximized_position(work.top, work.bottom - work.top, height, top);
        }
    }
    data.following.set(true);
    set_pos_traced(
        hwnd,
        std::ptr::null_mut(),
        (x, y, width, height),
        SWP_NOZORDER | SWP_NOACTIVATE,
        Some(data),
        "frame_arrived",
    );
    data.following.set(false);
}

/// The outer size of a window whose client area is `client` pixels at `dpi`. The client
/// area reaches the window's top edge, under the title bar, so only the side and bottom
/// borders are added, and a top border as well when the window is `maximized`.
unsafe fn outer_size(client: (u32, u32), dpi: u32, maximized: bool) -> (i32, i32) {
    let (left, top, right, bottom) = task_frame(TASK_STYLE, TASK_EX_STYLE, dpi, maximized);
    (
        client.0 as i32 + left + right,
        client.1 as i32 + top + bottom,
    )
}

/// The outer size of `hwnd` with a client area of `client` pixels at `dpi`: the client area
/// itself while the window fills its monitor, which it does with no frame.
unsafe fn window_outer(hwnd: HWND, client: (u32, u32), dpi: u32) -> (i32, i32) {
    if window_data(hwnd).is_some_and(|data| !titled(data)) {
        return (client.0 as i32, client.1 as i32);
    }
    outer_size(client, dpi, IsZoomed(hwnd) != 0)
}

/// Where a window of `size` goes to be centred on `monitor`; at its top left when it is as
/// large.
fn centred(monitor: &RECT, size: (u32, u32)) -> (i32, i32) {
    let (width, height) = (size.0 as i32, size.1 as i32);
    (
        maximized_position(monitor.left, monitor.right - monitor.left, width, 0),
        maximized_position(monitor.top, monitor.bottom - monitor.top, height, 0),
    )
}

/// The outer size `hwnd` takes maximised: its client area is the work area of the monitor
/// nearest `on` (where Windows proposes to put it), or of its own monitor without one, and its
/// borders hang off the work area's edges. `None` when the monitor does not say.
unsafe fn maximized_window_outer(hwnd: HWND, on: Option<&RECT>) -> Option<(i32, i32)> {
    let work = match on {
        Some(rect) => work_area(rect),
        None => window_work_area(hwnd),
    }?;
    let dpi = GetDpiForWindow(hwnd).max(96);
    Some(maximized_outer(
        (work.right - work.left, work.bottom - work.top),
        outer_size((0, 0), dpi, true),
    ))
}

/// The borders (left, top) a maximised `hwnd` hangs off its work area's edges: those of its
/// frame at its scale, and none while it fills its monitor without a frame.
unsafe fn maximized_border(hwnd: HWND) -> (i32, i32) {
    if window_data(hwnd).is_some_and(|data| !titled(data)) {
        return (0, 0);
    }
    let dpi = GetDpiForWindow(hwnd).max(96);
    let (left, top, _, _) = task_frame(TASK_STYLE, TASK_EX_STYLE, dpi, true);
    (left, top)
}

/// Follows the pointer over a window that fills its monitor: where the top edge reveal is on, the
/// title bar comes out when the pointer reaches the top edge, and goes once the pointer is below
/// its band or out of the window. Off, the pointer brings nothing out. While it shows, the band's points are the title bar's (`WM_NCHITTEST`), so the
/// window hears the pointer over it as non-client moves, and a move in the client area below
/// is the pointer leaving it.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn follow_reveal(
    hwnd: HWND,
    data: &WindowData,
    message: u32,
    lparam: LPARAM,
    presenter: Option<&WindowPresenter>,
) {
    // A title bar the keyboard brought out stays until the keyboard or a press takes it away.
    // A window whose app draws its own has none to bring out.
    if data.revealed_by_keys.get() || data.caption.is_the_apps() {
        return;
    }
    let pointer_y = match message {
        WM_MOUSEMOVE => Some(((lparam >> 16) & 0xffff) as i16 as i32),
        WM_NCMOUSEMOVE | WM_NCMOUSELEAVE => {
            let mut point: POINT = std::mem::zeroed();
            GetCursorPos(&mut point);
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut client);
            ScreenToClient(hwnd, &mut point);
            let inside = point.x >= client.left
                && point.x < client.right
                && point.y >= client.top
                && point.y < client.bottom;
            inside.then_some(point.y)
        }
        _ => return,
    };
    let dpi = GetDpiForWindow(hwnd).max(96);
    let band = data.caption.layout(hwnd).height;
    let now = pointer_reveals_caption(
        data.top_edge_reveal.get(),
        data.revealed.get(),
        pointer_y,
        band,
        dpi,
    );
    show_revealed(hwnd, data, now, presenter);
}

/// Shows a full screen window's title bar (`revealed`) or takes it away, and tells the
/// window's UI Automation tree its buttons are on the screen or off it.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn show_revealed(
    hwnd: HWND,
    data: &WindowData,
    revealed: bool,
    presenter: Option<&WindowPresenter>,
) {
    if data.revealed.replace(revealed) == revealed {
        return;
    }
    arm_edge_swipe(data);
    data.caption
        .set_on_screen(caption_on_screen(data.shown_mode.get(), revealed));
    // The key map's HUD starts below the title bar, so it moves when the bar comes or goes.
    super::key_mapping::window_moved(hwnd as isize);
    if revealed {
        data.caption.paint(hwnd, presenter);
    } else {
        data.caption.hide(presenter);
    }
    sync_caption_buttons(hwnd, data);
}

/// What a message does to a full screen window's hidden title bar, from the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RevealInput {
    /// Alt was pressed and released alone.
    AltTapped,
    /// Esc was pressed.
    Escape,
    /// The pointer pressed the app, below the title bar.
    PressInApp,
    /// A touch or pen was dragged down from the top edge, which does what Alt does on a
    /// computer without a keyboard ([`crate::compositor::window_mode::EdgeSwipe`]).
    EdgeSwipe,
}

/// The title bar of a full screen window after `input`, as (whether it shows, whether the
/// keyboard brought it out), from whether it shows now (`revealed`) and whether the keyboard
/// brought it out (`by_keys`); `None` when the input changes nothing. Alt alone brings it out
/// and keeps it out, as Alt shows a menu bar; Alt again, Esc or a press in the app takes away
/// what the keyboard brought out. The pointer's reveal follows the pointer instead
/// ([`pointer_reveals_caption`]), so Esc and presses leave it to the app.
fn keyboard_reveal(revealed: bool, by_keys: bool, input: RevealInput) -> Option<(bool, bool)> {
    let held = revealed && by_keys;
    match input {
        RevealInput::AltTapped if held => Some((false, false)),
        RevealInput::AltTapped => Some((true, true)),
        // Brings it out as Alt does; taking it away is the keyboard's and a press's, since the
        // swipe can only start while the title bar is hidden.
        RevealInput::EdgeSwipe => Some((true, true)),
        RevealInput::Escape | RevealInput::PressInApp if held => Some((false, false)),
        RevealInput::Escape | RevealInput::PressInApp => None,
    }
}

/// Follows the keys and presses that bring a full screen window's title bar out from the
/// keyboard or take it away. Alt goes on to the guest as it always does; only the Esc that
/// hides the title bar is taken (`Some`), as Esc closes a menu without reaching the app.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn reveal_message(
    hwnd: HWND,
    data: &WindowData,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    let mut tap = data.alt_tap.get();
    let input = match message {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let vk = wparam as u16;
            let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
            let repeat = down && (lparam >> 30) & 1 != 0;
            if tap.key(vk, down, repeat, other_modifiers_held()) {
                Some(RevealInput::AltTapped)
            } else if down && vk == VK_ESCAPE {
                Some(RevealInput::Escape)
            } else {
                None
            }
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_POINTERDOWN => {
            tap.interrupt();
            Some(RevealInput::PressInApp)
        }
        // Alt with a click on the title bar, a turn of the wheel, or the focus going (Alt+Tab
        // takes it) is not Alt alone.
        WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_MOUSEWHEEL | WM_KILLFOCUS => {
            tap.interrupt();
            None
        }
        _ => None,
    };
    data.alt_tap.set(tap);
    let input = input?;
    if titled(data) || data.caption.is_the_apps() {
        return None;
    }
    let (revealed, by_keys) =
        keyboard_reveal(data.revealed.get(), data.revealed_by_keys.get(), input)?;
    data.revealed_by_keys.set(by_keys);
    let presenter = data.presenter.borrow().clone();
    show_revealed(hwnd, data, revealed, presenter.as_deref());
    (input == RevealInput::Escape).then_some(0)
}

/// Brings a full screen window's title bar out after a touch or pen was dragged down from its
/// top edge, as Alt alone does, so it goes again as Alt's does.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn edge_swipe_reveal(hwnd: HWND, data: &WindowData) {
    if titled(data) || data.caption.is_the_apps() {
        return;
    }
    let Some((revealed, by_keys)) = keyboard_reveal(
        data.revealed.get(),
        data.revealed_by_keys.get(),
        RevealInput::EdgeSwipe,
    ) else {
        return;
    };
    data.revealed_by_keys.set(by_keys);
    let presenter = data.presenter.borrow().clone();
    show_revealed(hwnd, data, revealed, presenter.as_deref());
}

/// Lets a touch or pen dragged down from the top edge bring the title bar out while the
/// window fills its monitor with the bar hidden, and nowhere else: in an ordinary window, or
/// with the bar out, a drag from the top is the app's or the bar's.
fn arm_edge_swipe(data: &WindowData) {
    data.pointer.set_edge_swipe(
        data.shown_mode.get() == WindowMode::Fullscreen
            && !data.revealed.get()
            && !data.caption.is_the_apps(),
    );
}

/// Readies a new task window for touch and pen: contacts come at once, and while the window
/// fills its monitor a contact from the screen's edge is the window's, not Windows' own edge
/// gesture, so the edge swipe can bring the hidden title bar out.
///
/// # Safety
///
/// `hwnd` is a live top-level window of this thread.
unsafe fn take_contacts(hwnd: HWND) -> Result<(), String> {
    super::pointer::deliver_contacts_at_once(hwnd);
    super::pointer::take_edge_touches(hwnd, true)
}

/// What a point of a full screen window's revealed band is: the band's buttons and its icon as
/// in any window, and nothing elsewhere, where an ordinary window would drag or resize.
fn full_screen_hit(code: LRESULT) -> LRESULT {
    let code = code as u32;
    if code == HTCAPTION || (HTLEFT..=HTBOTTOMRIGHT).contains(&code) {
        HTNOWHERE as LRESULT
    } else {
        code as LRESULT
    }
}

/// Turns full screen on or off over what the app asked for, as F11 and the window menu's Full
/// screen do, whatever the user's setting for the app's full screen.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn toggle_full_screen(hwnd: HWND, data: &WindowData, caller: &str) {
    let mut mode = data.mode.get();
    let shown = mode.toggle_fullscreen();
    data.mode.set(mode);
    apply_mode(hwnd, data, shown, caller);
    sync_caption_buttons(hwnd, data);
}

/// Whether the window has its title bar for good: not while it fills its monitor, where it
/// shows one only while the pointer is at the top edge.
fn titled(data: &WindowData) -> bool {
    data.shown_mode.get() != WindowMode::Fullscreen
}

/// Tells the window's UI Automation tree where the title bar's buttons are now and what they
/// say: the icon's cell (the back arrow in it while the task can go back), minimize, maximize
/// (Restore while the window is maximized or fills its monitor) and close, off the screen
/// while a window that fills its monitor hides its title bar. Its buttons come, go, move and
/// are renamed with the title bar.
unsafe fn sync_caption_buttons(hwnd: HWND, data: &WindowData) {
    let full_screen = !titled(data);
    let layout = data.caption.layout(hwnd);
    let key_map = super::key_mapping::caption_cell_rects(
        hwnd as isize,
        &layout,
        GetDpiForWindow(hwnd).max(96),
    );
    let cells = CaptionCells::of(
        &layout,
        data.caption.shows_back(),
        full_screen || IsZoomed(hwnd) != 0,
        // A window that fills its monitor can always leave it from its middle button.
        full_screen || data.resizable.get(),
        full_screen && !data.revealed.get(),
    )
    .with_key_map(&key_map);
    // The app's own title bar is in the app's own tree.
    let cells = if data.caption.is_the_apps() {
        CaptionCells::default()
    } else {
        cells
    };
    if let Ok(mut tree) = data.accessibility.try_borrow_mut() {
        tree.set_caption(hwnd as isize, cells);
    }
}

/// The whole of the monitor `hwnd` is on, when the monitor says.
unsafe fn monitor_rect(hwnd: HWND) -> Option<RECT> {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcMonitor)
}

/// The work area of the monitor `hwnd` is on, when the monitor says.
unsafe fn window_work_area(hwnd: HWND) -> Option<RECT> {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
}

/// The placement changes the window's maximised, minimised or restored state. Windows sets it
/// in WM_WINDOWPOSCHANGING and WM_WINDOWPOSCHANGED; windows-sys leaves it out.
const SWP_STATECHANGED: u32 = 0x8000;

/// How large the task window `hwnd` shows each of its task's pixels.
pub(super) unsafe fn shown_scale(hwnd: HWND) -> crate::compositor::window_sizing::Scale {
    window_data(hwnd).map_or((1, 1), |data| data.pointer.scale())
}

/// The client area of `hwnd`, `size` pixels, on the screen.
unsafe fn client_on_screen(hwnd: HWND, size: (u32, u32)) -> ScreenRect {
    let mut origin = POINT { x: 0, y: 0 };
    ClientToScreen(hwnd, &mut origin);
    ScreenRect {
        origin: (origin.x, origin.y),
        size,
    }
}

/// `hwnd`'s window rectangle as position and size.
unsafe fn window_rect(hwnd: HWND) -> ((i32, i32), (u32, u32)) {
    let mut rect: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut rect);
    rect_parts(&rect)
}

fn rect_parts(rect: &RECT) -> ((i32, i32), (u32, u32)) {
    (
        (rect.left, rect.top),
        (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        ),
    )
}

/// The `SWP_` flags of `flags` a placement trace cares about, as `flags=nomove|nosize`.
fn swp_words(flags: u32) -> String {
    let words: Vec<&str> = [
        (SWP_NOMOVE, "nomove"),
        (SWP_NOSIZE, "nosize"),
        (SWP_FRAMECHANGED, "framechanged"),
        (SWP_STATECHANGED, "statechanged"),
    ]
    .iter()
    .filter(|(flag, _)| flags & flag != 0)
    .map(|(_, word)| *word)
    .collect();
    if words.is_empty() {
        "flags=-".to_string()
    } else {
        format!("flags={}", words.join("|"))
    }
}

/// Logs a resize trace placement line for `hwnd`'s task.
fn trace_window(
    data: &WindowData,
    stage: &'static str,
    (pos, size): ((i32, i32), (u32, u32)),
    detail: &str,
) {
    trace_place(
        data.logger.as_deref(),
        data.task_id,
        stage,
        pos,
        size,
        detail,
    );
}

/// Whether a placement with `flags` that leaves the window `size` belongs in the trace: not
/// a change of Z order or activation alone, and not a plain move during a drag, which
/// `win.move_loop` already samples.
unsafe fn placement_worth_tracing(data: &WindowData, flags: u32, size: (u32, u32)) -> bool {
    if flags & (SWP_FRAMECHANGED | SWP_STATECHANGED) != 0 {
        return true;
    }
    if flags & SWP_NOMOVE != 0 && flags & SWP_NOSIZE != 0 {
        return false;
    }
    let resized = flags & SWP_NOSIZE == 0 && data.traced_size.replace(size) != size;
    resized || !data.in_move_loop.get()
}

/// Logs `win.pos_changing`: the rectangle Windows `asked` for and, when the window host changed it,
/// the one it lets through (`gave`) and the steps that changed it.
unsafe fn trace_pos_changing(
    hwnd: HWND,
    data: &WindowData,
    asked: (i32, i32, i32, i32, u32),
    gave: (i32, i32, i32, i32, u32),
    why: &[&str],
) {
    let (x, y, w, h, flags) = asked;
    let size = (w.max(0) as u32, h.max(0) as u32);
    // Z order or activation alone, or a plain move during a drag, says nothing new.
    let plain = flags & (SWP_FRAMECHANGED | SWP_STATECHANGED) == 0;
    let idle = flags & SWP_NOMOVE != 0 && flags & SWP_NOSIZE != 0;
    let same_size = flags & SWP_NOSIZE != 0 || window_rect(hwnd).1 == size;
    if plain && asked == gave && (idle || (data.in_move_loop.get() && same_size)) {
        return;
    }
    let mut detail = swp_words(flags);
    if asked != gave {
        let (gx, gy, gw, gh, gflags) = gave;
        let _ = write!(
            detail,
            " gave={gx},{gy},{gw}x{gh} gave_{} why={}",
            swp_words(gflags),
            why.join("+")
        );
    }
    trace_window(data, "win.pos_changing", ((x, y), size), &detail);
}

/// Where `hwnd` is and in what state, for the `win.pos_changed` line: its visible frame,
/// its monitor's origin and scale, and whether it is maximised, arranged (snapped) or
/// restored.
unsafe fn placement_words(hwnd: HWND) -> String {
    let mut frame: RECT = std::mem::zeroed();
    let framed = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
        &mut frame as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    ) >= 0;
    let visible = if framed {
        let ((x, y), (w, h)) = rect_parts(&frame);
        format!("vis={x},{y},{w}x{h}")
    } else {
        "vis=-".to_string()
    };
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let screen = if GetMonitorInfoW(monitor, &mut info) != 0 {
        let ((x, y), (w, h)) = rect_parts(&info.rcMonitor);
        format!("mon={x},{y},{w}x{h}")
    } else {
        "mon=-".to_string()
    };
    let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
    placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    let show = if GetWindowPlacement(hwnd, &mut placement) != 0 {
        placement.showCmd as i32
    } else {
        -1
    };
    format!(
        "{visible} {screen} dpi={} zoomed={} arranged={} show={show}",
        GetDpiForWindow(hwnd),
        IsZoomed(hwnd) != 0,
        IsWindowArranged(hwnd) != 0,
    )
}

/// `SetWindowPos` by the window host itself, with the window's rectangle before and after in the resize
/// trace (`wm.set_pos`) and `why` it was placed.
unsafe fn set_pos_traced(
    hwnd: HWND,
    after: HWND,
    rect: (i32, i32, i32, i32),
    flags: u32,
    data: Option<&WindowData>,
    why: &str,
) {
    let traced = data.filter(|_| trace_detailed());
    let before = window_rect(hwnd);
    let split = traced.map(|_| resize_split::begin());
    SetWindowPos(hwnd, after, rect.0, rect.1, rect.2, rect.3, flags);
    if let (Some(data), Some(split)) = (traced, split) {
        let detail = split.end();
        let after = window_rect(hwnd).1;
        if after != before.1 {
            trace_stage(
                data.logger.as_deref(),
                data.task_id,
                SPLIT_STAGE,
                after,
                &format!("why={why} {detail}"),
            );
        }
    }
    // Every size the window host gives a window itself is logged with its reason, trace or no trace: a
    // window that changes size without the user is the first thing a report asks about.
    if let Some(data) = data {
        let after_size = window_rect(hwnd).1;
        if after_size != before.1 {
            note(
                data.logger.as_deref(),
                &format!(
                    "task {}: the window was resized from {}x{} to {}x{}: {}",
                    data.task_id,
                    before.1 .0,
                    before.1 .1,
                    after_size.0,
                    after_size.1,
                    size_change_reason(why)
                ),
            );
        }
    }
    if let Some(data) = traced {
        let ((bx, by), (bw, bh)) = before;
        let detail = format!(
            "why={why} asked={},{},{}x{} {} before={bx},{by},{bw}x{bh}",
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            swp_words(flags)
        );
        trace_window(data, "wm.set_pos", window_rect(hwnd), &detail);
    }
}

/// Why the window host gave a window a size itself, in words, for the `why` [`set_pos_traced`] is called
/// with. The tag itself follows, so the line can be matched with the resize trace.
fn size_change_reason(why: &str) -> String {
    let words = match why {
        "dpi_changed" => {
            "the window moved onto a monitor of another scale and took the size Windows \
             suggests there, which keeps it the same size to the eye"
        }
        "frame_arrived" => "the app drew a frame of another size, and the window took its size",
        "guest_size" => "The guest gave the task another size",
        "guest_size_fullscreen" => "The guest gave the task another size in full screen",
        "turn" => {
            "the activity on top of the task declares another orientation, or the one that did \
             finished, and the window turned about its centre"
        }
        "mode_titled" => "the window got its title bar back",
        "mode_untopmost" => "the window left picture in picture",
        "mode_pip" => "the window went to picture in picture",
        _ => "the window host placed the window",
    };
    format!("{words} ({why})")
}

/// Sizes and places `hwnd` for itself, not as the user: a fixed-size window takes it too.
unsafe fn place_self(hwnd: HWND, after: HWND, rect: (i32, i32, i32, i32), flags: u32, why: &str) {
    let data = window_data(hwnd);
    if let Some(data) = data {
        data.self_sizing.set(true);
    }
    set_pos_traced(hwnd, after, rect, flags, data, why);
    if let Some(data) = data {
        data.self_sizing.set(false);
    }
}

/// The messages a window's mode decides: F11, and the resizing a window fixed in size
/// refuses. `None` leaves the message to the window's other handlers.
unsafe fn mode_message(
    hwnd: HWND,
    data: &WindowData,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    match message {
        WM_KEYDOWN | WM_SYSKEYDOWN if wparam as u16 == VK_F11 && !looks().guest.types_itself => {
            // Held down, the key repeats; only the press counts.
            let repeat = (lparam >> 30) & 1 != 0;
            if !repeat {
                toggle_full_screen(hwnd, data, "the F11 key");
            }
            Some(0)
        }
        // The middle button of a full screen window's revealed title bar, and Restore or
        // Maximize from its menu, leave full screen.
        WM_SYSCOMMAND
            if data.shown_mode.get() == WindowMode::Fullscreen
                && matches!((wparam & 0xfff0) as u32, SC_MAXIMIZE | SC_RESTORE) =>
        {
            toggle_full_screen(hwnd, data, "SC_MAXIMIZE or SC_RESTORE (the revealed title bar's middle button, or Restore or Maximize from its menu)");
            Some(0)
        }
        WM_KEYUP | WM_SYSKEYUP if wparam as u16 == VK_F11 && !looks().guest.types_itself => Some(0),
        WM_SYSCOMMAND if !data.resizable.get() => {
            let command = (wparam & 0xfff0) as u32;
            (command == SC_MAXIMIZE || command == SC_SIZE).then_some(0)
        }
        WM_NCHITTEST if !data.resizable.get() => {
            let presenter = data.presenter.borrow().clone();
            let code = if data.shown_mode.get() == WindowMode::Fullscreen {
                DefWindowProcW(hwnd, message, wparam, lparam)
            } else {
                data.caption
                    .handle(hwnd, message, wparam, lparam, presenter.as_deref())
                    .unwrap_or_else(|| DefWindowProcW(hwnd, message, wparam, lparam))
            };
            // The edges and corners that would resize the window are its border.
            let code = if (HTLEFT as isize..=HTBOTTOMRIGHT as isize).contains(&code) {
                HTBORDER as LRESULT
            } else {
                code
            };
            Some(code)
        }
        // A window that keeps its shape resizes only from its corners: its edges are its
        // border, with no resize cursor.
        WM_NCHITTEST
            if data.aspect.get().is_some() && data.shown_mode.get() == WindowMode::Normal =>
        {
            let presenter = data.presenter.borrow().clone();
            let code = data
                .caption
                .handle(hwnd, message, wparam, lparam, presenter.as_deref())
                .unwrap_or_else(|| DefWindowProcW(hwnd, message, wparam, lparam));
            let keeps = match hit_grab(code) {
                Some(grab) => grab_resizes(data.aspect.get(), grab),
                None => true,
            };
            Some(if keeps { code } else { HTBORDER as LRESULT })
        }
        _ => None,
    }
}

/// Logs a window that fills its monitor taking a size that is not its monitor's, with the
/// flags of the change and whether DSA's own SetWindowPos made it. Only such a change is
/// logged, so the line costs nothing otherwise.
///
/// # Safety
///
/// `hwnd` is a live task window of this thread.
unsafe fn note_full_screen_off_monitor(hwnd: HWND, pos: &WINDOWPOS) {
    let Some(data) = window_data(hwnd) else {
        return;
    };
    if data.shown_mode.get() != WindowMode::Fullscreen || pos.flags & SWP_NOSIZE != 0 {
        return;
    }
    let Some(monitor) = monitor_rect(hwnd) else {
        return;
    };
    let size = (monitor.right - monitor.left, monitor.bottom - monitor.top);
    if (pos.cx, pos.cy) == size {
        return;
    }
    note(
        data.logger.as_deref(),
        &format!(
            "task {}: the full screen window took {},{} {}x{}, not its monitor's {}x{}: flags \
             {:#x} ({}), {} (held={}, zoomed={}, arranged={})",
            data.task_id,
            pos.x,
            pos.y,
            pos.cx,
            pos.cy,
            size.0,
            size.1,
            pos.flags,
            swp_words(pos.flags),
            if data.self_sizing.get() {
                "inside DSA's own SetWindowPos"
            } else {
                "not from DSA's own SetWindowPos (Windows or another program)"
            },
            data.held.get(),
            IsZoomed(hwnd) != 0,
            IsWindowArranged(hwnd) != 0,
        ),
    );
}

/// Does what the task's app asks of its window. The moves, sizes and states are the desktop's
/// own, asked for as the window's title bar and edges do, so a window behaves the same whichever
/// of them the user took.
///
/// # Safety
///
/// `hwnd` is a live task window of the calling thread, and `data` its data.
unsafe fn call_window(hwnd: HWND, data: &WindowData, call: WindowCall) {
    let full_screen = data.shown_mode.get() == WindowMode::Fullscreen;
    match call {
        // A drag the user has let go of meanwhile would follow the pointer until a click.
        WindowCall::Move if !full_screen && data.pointer.touched() => {
            data.pointer.carry(hwnd, || {
                if IsZoomed(hwnd) == 0 {
                    return None;
                }
                ShowWindow(hwnd, SW_RESTORE);
                let (_, (width, height)) = window_rect(hwnd);
                Some((width as i32, height as i32))
            });
        }
        WindowCall::Move if !full_screen && main_button_down() => {
            // The app's press ends here: the button's release is the desktop's.
            ReleaseCapture();
            PostMessageW(hwnd, WM_SYSCOMMAND, (SC_MOVE | HTCAPTION) as WPARAM, 0);
        }
        WindowCall::Resize(edges) if !full_screen && data.resizable.get() && main_button_down() => {
            if let Some(edge) = size_edge(edges) {
                ReleaseCapture();
                PostMessageW(hwnd, WM_SYSCOMMAND, (SC_SIZE | edge) as WPARAM, 0);
            }
        }
        WindowCall::Move | WindowCall::Resize(_) => {}
        // A window that fills its monitor takes the state once it leaves full screen.
        WindowCall::Maximize(on) if full_screen => {
            if let Some(mut placement) = data.restore.take() {
                placement.showCmd = if on { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL } as u32;
                data.restore.set(Some(placement));
            }
        }
        WindowCall::Maximize(on) => {
            if on != (IsZoomed(hwnd) != 0) && (!on || data.resizable.get()) {
                let command = if on { SC_MAXIMIZE } else { SC_RESTORE };
                PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0);
            }
        }
        WindowCall::Minimize => {
            PostMessageW(hwnd, WM_SYSCOMMAND, SC_MINIMIZE as WPARAM, 0);
        }
        WindowCall::Menu { x, y } => {
            let mut point = POINT { x, y };
            ClientToScreen(hwnd, &mut point);
            open_window_menu(
                hwnd,
                data,
                window_menu::Opening::Pointer {
                    x: point.x,
                    y: point.y,
                },
            );
        }
        WindowCall::Activate => {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }
}

/// Whether the button the user drags with is down now, the right one of a mouse whose buttons
/// are swapped.
unsafe fn main_button_down() -> bool {
    let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
        VK_RBUTTON
    } else {
        VK_LBUTTON
    };
    GetAsyncKeyState(i32::from(button)) < 0
}

/// Which edge a size command (`SC_SIZE`) drags, in its low bits; `None` for edges that are not
/// one or two that meet.
fn size_edge(edges: WindowEdges) -> Option<u32> {
    let WindowEdges {
        left,
        top,
        right,
        bottom,
    } = edges;
    Some(match (left, top, right, bottom) {
        (true, false, false, false) => WMSZ_LEFT,
        (false, false, true, false) => WMSZ_RIGHT,
        (false, true, false, false) => WMSZ_TOP,
        (true, true, false, false) => WMSZ_TOPLEFT,
        (false, true, true, false) => WMSZ_TOPRIGHT,
        (false, false, false, true) => WMSZ_BOTTOM,
        (true, false, false, true) => WMSZ_BOTTOMLEFT,
        (false, false, true, true) => WMSZ_BOTTOMRIGHT,
        _ => return None,
    })
}

/// Which edges a hit test's resize code grabs; `None` for a code that does not resize.
fn hit_grab(code: LRESULT) -> Option<Grab> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HTBOTTOM, HTBOTTOMLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    };
    let code = u32::try_from(code).ok()?;
    let grab = |horizontal, vertical| Grab {
        horizontal,
        vertical,
    };
    Some(match code {
        HTLEFT | HTRIGHT => grab(true, false),
        HTTOP | HTBOTTOM => grab(false, true),
        HTTOPLEFT | HTTOPRIGHT | HTBOTTOMLEFT | HTBOTTOMRIGHT => grab(true, true),
        _ => return None,
    })
}

/// Keeps the rectangle a corner drag of `hwnd` proposes (`rect`, WM_SIZING's) to the shape the
/// window keeps: the client area of `aspect` that follows the pointer
/// ([`Aspect::corner_drag`]), no smaller than the guest gives the task, with the corner
/// opposite the one dragged (`left`, `top` say which is dragged) where it was. A larger window
/// than the guest can draw is left to the frame's size, as for any window ([`keep_to_frame`]).
///
/// # Safety
///
/// `hwnd` is a live window of the calling thread.
unsafe fn keep_aspect(
    hwnd: HWND,
    data: &WindowData,
    aspect: Aspect,
    rect: &mut RECT,
    left: bool,
    top: bool,
) {
    let frame = frame_of(hwnd);
    let outer = (
        (rect.right - rect.left).max(1) as u32,
        (rect.bottom - rect.top).max(1) as u32,
    );
    let client = (
        outer.0.saturating_sub(frame.0).max(1),
        outer.1.saturating_sub(frame.1).max(1),
    );
    let dpi = GetDpiForWindow(hwnd).max(96);
    let min = crate::compositor::window_sizing::min_client_size(
        looks().window.model,
        dpi,
        data.max_client.get(),
        data.min_client.get(),
    );
    let size = aspect.corner_drag(client, min, None);
    let (x, y, width, height) = corner_rect(
        (rect.left, rect.top, outer.0, outer.1),
        (size.0 + frame.0, size.1 + frame.1),
        left,
        top,
    );
    *rect = RECT {
        left: x,
        top: y,
        right: x + width as i32,
        bottom: y + height as i32,
    };
}

/// How much `hwnd`'s frame adds to its client area, width by height.
///
/// # Safety
///
/// `hwnd` is a live window.
unsafe fn frame_of(hwnd: HWND) -> (u32, u32) {
    let mut outer: RECT = std::mem::zeroed();
    let mut client: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut outer);
    GetClientRect(hwnd, &mut client);
    (
        ((outer.right - outer.left) - (client.right - client.left)).max(0) as u32,
        ((outer.bottom - outer.top) - (client.bottom - client.top)).max(0) as u32,
    )
}

/// Shows `hwnd` in `mode`. The size each mode needs is proposed like any other, so the window
/// takes it together with a frame of that size.
unsafe fn apply_mode(hwnd: HWND, data: &WindowData, mode: WindowMode, caller: &str) {
    let previous = data.shown_mode.get();
    if previous == mode {
        return;
    }
    // Every change of mode is logged with what asked for it: a window that loses its title
    // bar without the user is the first thing a report asks about.
    note(
        data.logger.as_deref(),
        &format!(
            "task {}: the window's mode goes from {previous:?} to {mode:?}, asked by {caller}",
            data.task_id
        ),
    );
    if previous == WindowMode::Normal {
        let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
        placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(hwnd, &mut placement) != 0 {
            data.restore.set(Some(placement));
        }
        if IsZoomed(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
    }
    data.shown_mode.set(mode);
    // A window that fills its monitor starts with its title bar hidden.
    data.revealed.set(false);
    data.revealed_by_keys.set(false);
    arm_edge_swipe(data);
    data.caption.set_full_screen(mode == WindowMode::Fullscreen);
    // Hidden, nothing that comes after (the first frame's band colour, a new tone or title,
    // the window's activation) draws the bar again, however the window came to fill its
    // monitor: F11, or the app asking for it as its window opens.
    data.caption.set_on_screen(caption_on_screen(mode, false));
    super::key_mapping::window_moved(hwnd as isize);
    let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    match previous {
        WindowMode::Fullscreen => {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            let style = (style & !WS_POPUP) | TASK_STYLE;
            SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
            let flags = keep | SWP_NOZORDER | SWP_FRAMECHANGED;
            place_self(
                hwnd,
                std::ptr::null_mut(),
                (0, 0, 0, 0),
                flags,
                "mode_titled",
            );
            // The title bar is back, and the app's top inset with it.
            data.caption.report_height(hwnd, &*data.report);
            data.caption
                .repaint(hwnd, data.presenter.borrow().as_deref());
        }
        WindowMode::PictureInPicture => {
            place_self(hwnd, HWND_NOTOPMOST, (0, 0, 0, 0), keep, "mode_untopmost");
        }
        // A task's window is never an overlay's (`super::overlay`).
        WindowMode::Normal | WindowMode::Overlay => {}
    }
    match mode {
        WindowMode::Normal | WindowMode::Overlay => {
            if let Some(placement) = data.restore.take() {
                data.self_sizing.set(true);
                let before = window_rect(hwnd);
                SetWindowPlacement(hwnd, &placement);
                data.self_sizing.set(false);
                if trace_detailed() {
                    let ((bx, by), (bw, bh)) = before;
                    let ((nx, ny), (nw, nh)) = rect_parts(&placement.rcNormalPosition);
                    let detail = format!(
                        "why=mode_restore placement=1 normal={nx},{ny},{nw}x{nh} show={} \
                         before={bx},{by},{bw}x{bh}",
                        placement.showCmd
                    );
                    trace_window(data, "wm.set_pos", window_rect(hwnd), &detail);
                }
            }
        }
        WindowMode::Fullscreen => {
            let Some(monitor) = monitor_rect(hwnd) else {
                return;
            };
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            // It keeps its system menu, for Alt+Space and its revealed title bar's icon.
            let style = (style & !TASK_STYLE) | WS_POPUP | WS_SYSMENU;
            SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
            // No title bar, so no top inset: the app draws to the monitor's top edge. The band
            // is forgotten with it, so the title bar's return reports it again.
            data.caption.report_none(&*data.report);
            data.caption.hide(data.presenter.borrow().as_deref());
            place_self(
                hwnd,
                HWND_TOP,
                (
                    monitor.left,
                    monitor.top,
                    monitor.right - monitor.left,
                    monitor.bottom - monitor.top,
                ),
                SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                "mode_fullscreen",
            );
        }
        WindowMode::PictureInPicture => {
            let Some(work) = window_work_area(hwnd) else {
                return;
            };
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut client);
            let task = (
                (client.right - client.left).max(1) as u32,
                (client.bottom - client.top).max(1) as u32,
            );
            let dpi = GetDpiForWindow(hwnd).max(96);
            let margin = (16 * dpi / 96) as i32;
            let area = (work.left, work.top, work.right, work.bottom);
            let (_, _, width, height) = picture_in_picture_place(task, area, margin);
            // The window's frame, not only its client area, keeps the margin from the corner.
            let (outer_width, outer_height) = outer_size((width, height), dpi, false);
            let x = (work.right - margin - outer_width).max(work.left);
            let y = (work.bottom - margin - outer_height).max(work.top);
            let rect = (x, y, outer_width, outer_height);
            place_self(hwnd, HWND_TOPMOST, rect, SWP_NOACTIVATE, "mode_pip");
        }
    }
}

/// The work area of the monitor nearest `rect`, when the monitor says.
unsafe fn work_area(rect: &RECT) -> Option<RECT> {
    let monitor = MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
}

/// The work area (`work`) or the whole of the monitor nearest `rect`.
unsafe fn area_near(rect: &RECT, work: bool) -> Option<RECT> {
    let monitor = MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    (GetMonitorInfoW(monitor, &mut info) != 0).then_some(if work {
        info.rcWork
    } else {
        info.rcMonitor
    })
}

/// The largest client area a window can have on its monitor's work area.
unsafe fn usable_client_area(hwnd: HWND, dpi: u32) -> (u32, u32) {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return (u32::MAX, u32::MAX);
    }
    let (frame_width, frame_height) = outer_size((0, 0), dpi, false);
    let work = info.rcWork;
    (
        (work.right - work.left - frame_width).max(1) as u32,
        (work.bottom - work.top - frame_height).max(1) as u32,
    )
}

/// Tells the window manager the largest client area `hwnd` can have within its monitor's work
/// area with its title bar's frame around it, when that changed since it last said: a window
/// that turns ([`apply_turn`]) takes no more, so the size the guest is told in advance for a turn
/// is the size the window takes. Nothing is said before the window reports its size.
unsafe fn report_room(hwnd: HWND, data: &WindowData) {
    if !data.reporting.get() {
        return;
    }
    let Some(work) = window_work_area(hwnd) else {
        return;
    };
    let frame = outer_size((0, 0), GetDpiForWindow(hwnd).max(96), false);
    let room = (
        (work.right - work.left - frame.0).max(1) as u32,
        (work.bottom - work.top - frame.1).max(1) as u32,
    );
    if data.reported_room.replace(room) != room {
        (data.report)(FromHost::Room {
            task_id: data.task_id,
            width: room.0,
            height: room.1,
        });
    }
}

/// Turns `hwnd` to a client area of `size` pixels, the orientation its task's top activity
/// declares or back from it: the window keeps its centre and fits its monitor's work area
/// ([`turned_rect`]). It reports the size it takes as any size it gives itself, which asks
/// the guest for it. A maximized, snapped or full screen window keeps the size the desktop gave
/// it; the window manager does not turn one, and one that became so meanwhile stays as it is.
unsafe fn apply_turn(hwnd: HWND, size: (u32, u32)) {
    if IsZoomed(hwnd) != 0 || window_data(hwnd).is_some_and(|data| data.held.get() || !titled(data))
    {
        return;
    }
    let Some(work) = window_work_area(hwnd) else {
        apply_size(hwnd, size);
        return;
    };
    let dpi = GetDpiForWindow(hwnd).max(96);
    let frame = outer_size((0, 0), dpi, false);
    let ((x, y), (width, height)) = window_rect(hwnd);
    let (rect, _) = turned_rect(
        (x, y, width as i32, height as i32),
        size,
        frame,
        (
            work.left,
            work.top,
            work.right - work.left,
            work.bottom - work.top,
        ),
    );
    place_self(
        hwnd,
        std::ptr::null_mut(),
        rect,
        SWP_NOZORDER | SWP_NOACTIVATE,
        "turn",
    );
}

/// Sizes `hwnd` so its client area is `size` pixels, or the largest of that shape that fits
/// its monitor. Returns the client area it got.
unsafe fn apply_size(hwnd: HWND, size: (u32, u32)) -> (u32, u32) {
    // The task's size is in the guest's pixels, which are the window's pixels.
    let dpi = GetDpiForWindow(hwnd).max(96);
    let client = fit_within(size, usable_client_area(hwnd, dpi));
    // A maximized, snapped or full screen window keeps the size the desktop gave it: resizing
    // it would shrink it inside its place on the monitor, and the guest would be asked for a
    // size nobody chose. A size the guest gives its task is shown in it instead.
    if IsZoomed(hwnd) != 0 || window_data(hwnd).is_some_and(|data| data.held.get()) {
        return client;
    }
    // A window that fills its monitor has no frame, and stays centred on the monitor.
    if window_data(hwnd).is_some_and(|data| !titled(data)) {
        if let Some(monitor) = monitor_rect(hwnd) {
            let area = (
                (monitor.right - monitor.left).max(1) as u32,
                (monitor.bottom - monitor.top).max(1) as u32,
            );
            let client = fit_within(size, area);
            let (x, y) = centred(&monitor, client);
            let rect = (x, y, client.0 as i32, client.1 as i32);
            place_self(
                hwnd,
                std::ptr::null_mut(),
                rect,
                SWP_NOZORDER | SWP_NOACTIVATE,
                "guest_size_fullscreen",
            );
            return client;
        }
    }
    let (outer_width, outer_height) = outer_size(client, dpi, false);
    place_self(
        hwnd,
        std::ptr::null_mut(),
        (0, 0, outer_width, outer_height),
        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        "guest_size",
    );
    client
}

impl Ui {
    fn log(&self, message: &str) {
        note(self.setup.logger.as_deref(), message);
    }

    fn drain_commands(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            // An app overlay window is a window of another kind (`super::overlay`): no title
            // bar, no close button, above the others, placed where its app has it.
            if command.task_id().is_some_and(super::overlay::is_overlay) {
                // SAFETY: on the windows' thread.
                unsafe { super::overlay::command(&self.setup, &self.open, command) };
                continue;
            }
            // SAFETY: plain Win32 calls on this thread's own windows.
            unsafe {
                match command {
                    ToHost::Show {
                        task_id,
                        title,
                        width,
                        height,
                        focused,
                    } => self.open_window(task_id, &title, (width, height), focused),
                    ToHost::Retitle { task_id, title } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            SetWindowTextW(*hwnd, wide(&title).as_ptr());
                            // The title bar shows the name too.
                            if let Some(data) = window_data(*hwnd) {
                                let presenter = data.presenter.borrow().clone();
                                data.caption.set_title(*hwnd, &title, presenter.as_deref());
                            }
                        }
                    }
                    ToHost::Resize {
                        task_id,
                        width,
                        height,
                    } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                // The window's size; the task's is that at the window's scale.
                                let task = to_task_size((width, height), data.scale.get());
                                data.pointer.task_resized(task);
                                if let Ok(mut tree) = data.accessibility.try_borrow_mut() {
                                    tree.task_resized(task);
                                }
                            }
                            apply_size(*hwnd, (width, height));
                        }
                    }
                    ToHost::Turn {
                        task_id,
                        width,
                        height,
                    } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                let task = to_task_size((width, height), data.scale.get());
                                data.pointer.task_resized(task);
                                if let Ok(mut tree) = data.accessibility.try_borrow_mut() {
                                    tree.task_resized(task);
                                }
                            }
                            apply_turn(*hwnd, (width, height));
                        }
                    }
                    ToHost::Close { task_id } => self.close(task_id),
                    ToHost::TaskSize {
                        task_id,
                        width,
                        height,
                        max,
                        min,
                        scale,
                    } => {
                        let hwnd = self.open.get(&task_id).copied();
                        if let Some((hwnd, data)) =
                            hwnd.and_then(|hwnd| Some((hwnd, window_data(hwnd)?)))
                        {
                            data.pointer.task_resized((width, height));
                            // A point in the window is a task pixel at the window's scale.
                            data.pointer.set_scale(scale);
                            // So is a node's place on the screen, and a screen point in a hit
                            // test.
                            if let Ok(mut tree) = data.accessibility.try_borrow_mut() {
                                tree.task_resized((width, height));
                                tree.set_scale(scale);
                            }
                            data.max_client.set(max);
                            data.min_client.set(min);
                            if data.scale.replace(scale) != scale {
                                if let Some(presenter) = data.presenter.borrow().as_deref() {
                                    presenter.set_scale(scale);
                                }
                            }
                            if let Some(presenter) = data.presenter.borrow().as_deref() {
                                presenter.set_limit(max);
                            }
                            // A window that holds its size shows a frame of the new size
                            // elsewhere in it.
                            if data.held.get() {
                                place_ime_cursor(hwnd, data);
                            }
                        }
                    }
                    ToHost::ImeCursor { task_id, cursor } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                data.ime_cursor.set(Some(cursor));
                                place_ime_cursor(*hwnd, data);
                            }
                        }
                    }
                    ToHost::ImeEditor { task_id, editor } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            let takes_text = editor.kind.takes_text();
                            if let Some(data) = window_data(*hwnd) {
                                data.keys.set_editor_takes_text(takes_text);
                                data.ime.editor_changed(editor);
                            }
                            // Typing into a text field of the game turns its key map off until
                            // the field loses the focus.
                            super::key_mapping::text_field(*hwnd as isize, takes_text);
                        }
                    }
                    ToHost::Mode {
                        task_id,
                        mode,
                        resizable,
                        top_edge_reveal,
                    } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                data.resizable.set(resizable);
                                data.top_edge_reveal.set(top_edge_reveal);
                                let mut state = data.mode.get();
                                let shown = state.app_asks(mode);
                                data.mode.set(state);
                                apply_mode(
                                    *hwnd,
                                    data,
                                    shown,
                                    "the window manager's mode for the task",
                                );
                                sync_caption_buttons(*hwnd, data);
                            }
                        }
                    }
                    ToHost::Aspect { task_id, aspect } => {
                        if let Some(data) = self.open.get(&task_id).and_then(|h| window_data(*h)) {
                            data.aspect.set(aspect);
                        }
                    }
                    ToHost::CaptionTone { task_id, tone } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                let presenter = data.presenter.borrow().clone();
                                data.caption.set_tone(*hwnd, tone, presenter.as_deref());
                            }
                        }
                    }
                    ToHost::CaptionMode {
                        task_id,
                        app_drawn,
                        interactive,
                        below,
                        forced,
                    } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                let presenter = data.presenter.borrow().clone();
                                data.caption.set_mode(
                                    *hwnd,
                                    app_drawn,
                                    interactive,
                                    below,
                                    forced,
                                    presenter.as_deref(),
                                    &*data.report,
                                );
                                // The band's height follows the app: the buttons' visual and
                                // their accessibility take the new layout.
                                sync_caption_buttons(*hwnd, data);
                            }
                        }
                    }
                    ToHost::CaptionBack { task_id, back } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                let presenter = data.presenter.borrow().clone();
                                data.caption.set_back(*hwnd, back, presenter.as_deref());
                                sync_caption_buttons(*hwnd, data);
                            }
                        }
                    }
                    ToHost::AppColor { color, .. } => super::key_mapping::app_color(color),
                    ToHost::PointerCapture { task_id, captured } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                data.pointer.pointer_capture(*hwnd, captured);
                            }
                        }
                    }
                    ToHost::Word {
                        task_id,
                        word: WindowWord::OwnedBy(owner),
                    } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                data.owned_by.set(owner);
                            }
                        }
                        self.follow_owners();
                    }
                    ToHost::Word { task_id, word } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            if let Some(data) = window_data(*hwnd) {
                                match word {
                                    WindowWord::Call(call) => call_window(*hwnd, data, call),
                                    // Only an overlay is a popup.
                                    WindowWord::PopupOf(_) => {}
                                    // Answered above, for all the app's windows.
                                    WindowWord::OwnedBy(_) => {}
                                    WindowWord::Pointer(look) => {
                                        data.pointer.set_look(*hwnd, &look)
                                    }
                                    WindowWord::OwnFrame(own) => {
                                        let presenter = data.presenter.borrow().clone();
                                        if own.is_some() {
                                            data.revealed.set(false);
                                            data.revealed_by_keys.set(false);
                                        }
                                        data.caption.set_own_frame(
                                            *hwnd,
                                            own,
                                            presenter.as_deref(),
                                            &*data.report,
                                        );
                                        arm_edge_swipe(data);
                                        sync_caption_buttons(*hwnd, data);
                                    }
                                }
                            }
                        }
                    }
                    // a key tool: the window's key map takes the keys as the keyboard's, and the
                    // window is neither activated nor focused for them.
                    ToHost::Keys {
                        task_id,
                        key_codes,
                        down,
                        press_id,
                    } => {
                        use crate::keys::{KeysOutcome, PressedKeys};
                        let outcome = match self.open.get(&task_id) {
                            None => KeysOutcome::NoWindow,
                            Some(hwnd) => {
                                match super::key_mapping::press_keys(
                                    *hwnd as isize,
                                    &key_codes,
                                    down,
                                ) {
                                    Some(outcome) => outcome,
                                    // No key map runs: the keys go to the app as key events.
                                    None => match window_data(*hwnd) {
                                        Some(data) => {
                                            data.keys.press_chord(data.task_id, &key_codes, down);
                                            KeysOutcome::Pressed(PressedKeys {
                                                mapped: 0,
                                                key_events: key_codes.len() as u32,
                                            })
                                        }
                                        None => KeysOutcome::NoWindow,
                                    },
                                }
                            }
                        };
                        // The press is answered at once with how the window took it.
                        if down {
                            (self.setup.report)(FromHost::KeysAnswered {
                                task_id,
                                press_id,
                                outcome,
                            });
                        }
                    }
                    // A picture of the app: the frame the window shows, read on a
                    // thread of its own; the window is neither activated nor shown for it.
                    ToHost::Capture {
                        task_id,
                        capture_id,
                        picture: WindowPicture::Shown,
                    } => {
                        let presenter = self
                            .open
                            .get(&task_id)
                            .and_then(|hwnd| window_data(*hwnd))
                            .and_then(|data| data.presenter.borrow().clone());
                        match presenter {
                            Some(presenter) => super::screenshot::capture(
                                presenter,
                                task_id,
                                capture_id,
                                Arc::clone(&self.setup.report),
                            ),
                            None => (self.setup.report)(FromHost::FrameCaptured {
                                task_id,
                                capture: crate::screenshot::FrameCapture::no_window(capture_id),
                            }),
                        }
                    }
                    // The connection's thread takes the others: the frame comes to it too.
                    ToHost::Capture { .. } => {}
                    // The window host's `WindowTasks` takes it, before it reaches this thread;
                    // the window itself shows the same.
                    ToHost::ShownTask { .. } => {}
                    // Only an overlay's window is placed by its app, and those are taken
                    // above.
                    ToHost::Overlay { .. } => {}
                    // A game controller changed while the window has the keyboard focus: its
                    // key map works the controls bound to it.
                    ToHost::Pad {
                        task_id,
                        pad_id,
                        connected,
                        buttons,
                        left,
                        right,
                    } => {
                        if let Some(hwnd) = self.open.get(&task_id) {
                            super::key_mapping::pad(
                                *hwnd as isize,
                                crate::key_map::PadInput::of(pad_id, buttons, left, right),
                                connected,
                            );
                        }
                    }
                    ToHost::AppMenu { new_window } => {
                        // Every window of the app has the same menu, and the next ones too.
                        self.new_window = new_window;
                        for hwnd in self.open.values() {
                            system_menu::apply(*hwnd, new_window);
                        }
                    }
                    ToHost::AppIcon {
                        icon_png,
                        caption_icon_png,
                    } => {
                        // Every window of the app shows the new icon at once, and the next ones
                        // too.
                        if super::live_icon::set(&looks().icons, icon_png, caption_icon_png) {
                            for hwnd in self.open.values() {
                                if let Some(data) = window_data(*hwnd) {
                                    take_live_icon(*hwnd, data, true);
                                }
                            }
                            super::overlay::icon_changed();
                        } else {
                            self.log("the app's new icon is not an image; its windows keep theirs");
                        }
                    }
                    ToHost::AppMedia { media } => {
                        // Every window's preview follows the app's media session, and the next
                        // windows' too.
                        if super::thumb_bar::set(media) {
                            for hwnd in self.open.values() {
                                if let Some(data) = window_data(*hwnd) {
                                    sync_thumb_bar(*hwnd, data, ThumbBarStep::Changed);
                                }
                            }
                        }
                    }
                }
            }
        }
        self.publish();
    }

    /// Does what of the windows is due now, and says when something is due next: the
    /// earliest of what each window's presenter and tree say. `None` while nothing is due
    /// until an event rings.
    fn tick(&self) -> Option<Instant> {
        let presenters: Vec<Arc<WindowPresenter>> = self
            .setup
            .presenters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let mut next: Option<Instant> = None;
        let mut due = |at: Option<Instant>| {
            if let Some(at) = at {
                next = Some(next.map_or(at, |next| next.min(at)));
            }
        };
        for presenter in presenters {
            due(presenter.tick());
        }
        // Each window's tree stops being watched once no client reads it.
        for hwnd in self.open.values() {
            // SAFETY: a window of this thread.
            if let Some(data) = unsafe { window_data(*hwnd) } {
                due(check_tree(*hwnd, data));
            }
        }
        next
    }

    /// Lists the windows that are open, and does what waits for the first of them once one is.
    fn publish(&self) {
        if !self.open.is_empty() {
            if let Some(first_window) = self.first_window.take() {
                first_window();
            }
        }
        let mut listing: Vec<OpenWindow> = self
            .open
            .iter()
            .map(|(task_id, hwnd)| OpenWindow {
                task_id: *task_id,
                hwnd: *hwnd as isize,
                // SAFETY: a window of this thread.
                ime_cursor: unsafe { window_data(*hwnd) }.and_then(|data| data.ime.cursor()),
                // SAFETY: as above.
                ime_editor: unsafe { window_data(*hwnd) }.and_then(|data| data.ime.editor()),
            })
            .collect();
        listing.sort_by_key(|window| window.task_id);
        *self.setup.listing.lock().unwrap_or_else(|e| e.into_inner()) = listing;
        if let Some(listed) = &self.setup.listed {
            listed();
        }
    }

    fn close(&mut self, task_id: i32) {
        // The app's next window opens on the monitor this one closes on.
        if let (Some(hwnd), Some(places)) = (
            self.open.get(&task_id).copied(),
            self.setup.places.as_deref(),
        ) {
            if let Some(monitor) = crate::window_monitors::monitor_of_window(hwnd as isize) {
                if let Err(why) = places.remember_monitor(&self.setup.package, &monitor.id) {
                    self.log(&format!("the monitor of task {task_id}'s window: {why}"));
                }
            }
        }
        let presenter = self
            .setup
            .presenters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&task_id);
        let hwnd = self.open.remove(&task_id);
        if let Some(hwnd) = hwnd {
            super::key_mapping::window_closed(hwnd as isize);
            // A dialog of the system about the task outlives its window.
            // SAFETY: on the windows' thread, before the window goes.
            unsafe {
                super::overlay::follow_tasks(&self.open);
                self.follow_owners();
            }
        }
        close_whole(&mut ClosingTask { presenter, hwnd });
    }

    unsafe fn open_window(&mut self, task_id: i32, title: &str, size: (u32, u32), focused: bool) {
        if self.open.contains_key(&task_id) {
            return;
        }
        let data = Box::into_raw(Box::new(WindowData {
            task_id,
            report: Arc::clone(&self.setup.report),
            presenter: RefCell::new(None),
            pointer: PointerWindow::new(
                task_id,
                size,
                self.setup.input.clone(),
                self.setup.drags.clone(),
            ),
            keys: KeyWindow::new(task_id, self.setup.input.clone()),
            ime: ImeWindow::new(
                task_id,
                self.setup.input.clone(),
                self.setup.logger.clone(),
                self.setup.looks.window.names,
            ),
            accessibility: RefCell::new(AccessibilityWindow::new(
                task_id,
                size,
                self.setup.input.clone(),
                self.setup.tasks.clone(),
                self.setup.trees.clone(),
                self.setup.logger.clone(),
                self.setup.looks.tree,
            )),
            accessibility_due: Cell::new(None),
            max_client: Cell::new(None),
            min_client: Cell::new(None),
            scale: Cell::new((1, 1)),
            owned_by: Cell::new(None),
            reporting: Cell::new(false),
            reported_room: Cell::new((0, 0)),
            minimized: Cell::new(false),
            caption: CaptionWindow::new(
                task_id,
                TASK_STYLE,
                TASK_EX_STYLE,
                ICON_ID,
                self.setup.input.clone(),
                self.setup.looks,
            ),
            drag_edges: Cell::new((false, false)),
            drag_pointer: Cell::new(None),
            client_on_screen: Cell::new(None),
            move_loop: Cell::new(MoveLoop::default()),
            in_move_loop: Cell::new(false),
            loop_kind: Cell::new(LoopKind::None),
            traced_size: Cell::new((0, 0)),
            sizing: Cell::new(false),
            held: Cell::new(false),
            reported_held: Cell::new(false),
            reported_place: Cell::new(None),
            ime_cursor: Cell::new(None),
            following: Cell::new(false),
            mode: Cell::new(ModeState::new()),
            shown_mode: Cell::new(WindowMode::Normal),
            revealed: Cell::new(false),
            revealed_by_keys: Cell::new(false),
            alt_tap: Cell::new(AltTap::default()),
            resizable: Cell::new(true),
            aspect: Cell::new(None),
            top_edge_reveal: Cell::new(false),
            restore: Cell::new(None),
            self_sizing: Cell::new(false),
            rescaling: Cell::new(false),
            logger: self.setup.logger.clone(),
            icons: RefCell::new(None),
            thumb_bar: super::thumb_bar::ThumbBar::new(),
        }));
        let class = wide(self.setup.looks.window.names.task_window_class);
        let hwnd = CreateWindowExW(
            TASK_EX_STYLE,
            class.as_ptr(),
            wide(title).as_ptr(),
            TASK_STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            data as *const std::ffi::c_void,
        );
        if hwnd.is_null() {
            // The window never took the data.
            drop(Box::from_raw(data));
            self.log(&format!(
                "could not open the window of task {task_id}: {}",
                std::io::Error::last_os_error()
            ));
            return;
        }
        if let Err(why) = take_contacts(hwnd) {
            self.log(&format!("task {task_id}'s window: {why}"));
        }
        // The input method composes in the window's own document, made once the guest reports
        // an editor that takes text.
        if let Some(data) = window_data(hwnd) {
            data.ime.attach(hwnd);
            data.keys.attach(hwnd);
        }
        window_marks::mark_task_of(self.setup.looks.window.names, hwnd as isize, task_id);
        super::key_mapping::window_opened(hwnd as isize, task_id);
        // The guest's window menu, under Windows' own items.
        system_menu::apply(hwnd, self.new_window);
        // The app's icon, when it changed after the program was made.
        if let Some(data) = window_data(hwnd) {
            take_live_icon(hwnd, data, false);
            // The tone the title bar's glyphs take, and why, once per change.
            let logger = self.setup.logger.clone();
            data.caption
                .set_log(Box::new(move |line| note(logger.as_deref(), line)));
        }
        // Files dropped from Explorer go to the task's app.
        if let Some(handler) = &self.setup.drops {
            if let Err(why) = drop_target::register(hwnd as isize, task_id, Arc::clone(handler)) {
                self.log(&why);
            }
        } else if let Err(why) = drop_target::register_heard(hwnd as isize, task_id) {
            self.log(&why);
        }
        // The window goes onto the monitor the window manager sized it for, before it takes
        // its size there and before anything is shown.
        // That is the monitor the app's last window closed on, while it is connected.
        let last = self
            .setup
            .places
            .as_deref()
            .and_then(|places| places.monitor(&self.setup.package));
        let target = crate::window_monitors::opening_monitor_now(last.as_deref());
        if let Some(target) = &target {
            put_on_monitor(hwnd, target);
        }
        let client = apply_size(hwnd, size);
        if let Some(target) = &target {
            keep_inside(hwnd, target.work);
        }
        let presenter = match WindowPresenter::new(
            task_id,
            Arc::clone(&self.setup.surfaces),
            hwnd as isize,
            client,
            self.setup.logger.clone(),
            *self.setup.looks.window,
        ) {
            Ok(presenter) => Some(presenter),
            Err(why) => {
                self.log(&format!(
                    "task {task_id}'s window cannot show frames: {why}"
                ));
                None
            }
        };
        if let Some(data) = window_data(hwnd) {
            *data.presenter.borrow_mut() = presenter.clone();
            if let Some(presenter) = presenter.as_deref() {
                presenter.set_held(data.held.get());
                presenter.set_limit(data.max_client.get());
            }
        }
        if let Some(presenter) = presenter {
            let window = hwnd as isize;
            presenter.on_frame_ready(Box::new(move || {
                // SAFETY: posting to a window is safe from any thread; one that has closed
                // drops the message.
                unsafe { PostMessageW(window as HWND, WM_APP_FRAME_READY, 0, 0) };
            }));
            presenter.on_band_colour(Box::new(move |sample| {
                let (wparam, lparam) = pack_band_sample(sample);
                // SAFETY: as above.
                unsafe { PostMessageW(window as HWND, WM_APP_BAND_COLOUR, wparam, lparam) };
            }));
            let message_window = MESSAGE_WINDOW.with(Cell::get);
            presenter.on_tick_due(Box::new(move || ring_tick(message_window)));
            self.setup.presenters.insert(task_id, presenter);
        }
        // From here on the window reports its size. First the scale of the monitor it opened
        // on, which the window manager may answer with the size that keeps the app the same
        // size to the eye there, then the size it has.
        if let Some(data) = window_data(hwnd) {
            data.reporting.set(true);
        }
        (self.setup.report)(FromHost::Dpi {
            task_id,
            dpi: GetDpiForWindow(hwnd).max(96),
        });
        // Then the title bar's height, which becomes the task's top inset.
        if let Some(data) = window_data(hwnd) {
            // And how large the window can turn on its monitor, and where it is.
            report_room(hwnd, data);
            report_place(hwnd, data, None);
            data.caption.extend_frame(hwnd);
            data.caption.report_height(hwnd, &*self.setup.report);
            data.caption
                .set_title(hwnd, title, data.presenter.borrow().as_deref());
            // Until the app's first frame the window shows the app's icon on a splash
            // background, never the desktop through an empty window. It is on the screen
            // before the window is shown.
            if let Some(presenter) = data.presenter.borrow().as_deref() {
                let dpi = GetDpiForWindow(hwnd).max(96);
                presenter.show_splash(super::splash::image(
                    self.setup.looks.window,
                    &self.setup.looks.icons,
                    ICON_ID,
                    dpi,
                ));
            }
        }
        (self.setup.report)(FromHost::Resized {
            task_id,
            width: client.0,
            height: client.1,
        });
        ShowWindow(hwnd, if focused { SW_SHOW } else { SW_SHOWNOACTIVATE });
        // The first window a program shows takes the show state its launcher asked for (a
        // shortcut set to open maximized or minimized), whatever is passed above. A task
        // window opens at its task's size, so it is shown normally again.
        if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 {
            ShowWindow(
                hwnd,
                if focused {
                    SW_SHOWNORMAL
                } else {
                    SW_SHOWNOACTIVATE
                },
            );
        }
        if focused {
            SetForegroundWindow(hwnd);
        }
        self.open.insert(task_id, hwnd);
        // A dialog of the system about the task that was there first is this window's now.
        super::overlay::follow_tasks(&self.open);
        // So is a dialog of its app's that was.
        self.follow_owners();
    }

    /// Each window its app said is a dialog of another is owned by that one while it is open.
    unsafe fn follow_owners(&self) {
        let said = |task_id: i32| {
            let hwnd = self.open.get(&task_id)?;
            window_data(*hwnd)?.owned_by.get()
        };
        if let Err(why) = super::window_owner::follow(&self.open, said) {
            self.log(&why);
        }
    }
}

/// Moves the window `hwnd`, which the desktop has just placed and not shown, onto `target`
/// when the desktop put it on another monitor: as far in from `target`'s work area as the
/// desktop put it in its own. A window the desktop put on `target` stays where it is, as in 1.0.
/// Crossing to a monitor of another scale, the window hears the new DPI before it is sized.
unsafe fn put_on_monitor(hwnd: HWND, target: &DesktopMonitor) {
    let Some(current) = crate::window_monitors::monitor_of_window(hwnd as isize) else {
        return;
    };
    if current.id == target.id {
        return;
    }
    let ((x, y), (width, height)) = window_rect(hwnd);
    let (x, y) = placed_on(
        (x, y),
        (width as i32, height as i32),
        current.work,
        target.work,
    );
    place_self(
        hwnd,
        std::ptr::null_mut(),
        (x, y, 0, 0),
        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        "opening_monitor",
    );
}

/// Moves the window `hwnd` back inside the work area `work` where its size took it past an edge.
unsafe fn keep_inside(hwnd: HWND, work: Area) {
    let ((x, y), (width, height)) = window_rect(hwnd);
    let inside = placed_on((x, y), (width as i32, height as i32), work, work);
    if inside != (x, y) {
        place_self(
            hwnd,
            std::ptr::null_mut(),
            (inside.0, inside.1, 0, 0),
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            "opening_monitor",
        );
    }
}

/// The steps of closing a task window, which [`close_whole`] takes in order.
trait ClosingWindow {
    /// No more frames are shown in the window; the one it shows stays in it.
    fn stop_frames(&mut self);
    /// The window leaves the screen. Windows plays its close animation on the window as it
    /// is now, with its content still in it.
    fn destroy(&mut self);
    /// What the window showed is let go: its swapchain, its surfaces and the newest frame.
    fn release_content(&mut self);
}

/// Closes a task window as one piece, as Windows closes its own: the window is destroyed
/// with its last frame still in it, and what it showed is let go only once it is gone.
/// Letting the content go first left an empty frame on the screen, and only that frame
/// played the close animation.
fn close_whole(window: &mut impl ClosingWindow) {
    window.stop_frames();
    window.destroy();
    window.release_content();
}

/// A task window being closed: its presenter and its window, either of which may be missing
/// (a window that could not show frames has no presenter).
struct ClosingTask {
    presenter: Option<Arc<WindowPresenter>>,
    hwnd: Option<HWND>,
}

impl ClosingWindow for ClosingTask {
    fn stop_frames(&mut self) {
        if let Some(presenter) = &self.presenter {
            presenter.close();
        }
    }

    fn destroy(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            // SAFETY: a window of this thread.
            unsafe { DestroyWindow(hwnd) };
        }
    }

    fn release_content(&mut self) {
        if let Some(presenter) = self.presenter.take() {
            presenter.release();
        }
    }
}

/// The move loop moved the window or dragged an edge: the first time, the user's drag starts.
fn report_drag_started(data: &WindowData) {
    let mut move_loop = data.move_loop.get();
    let started = move_loop.moved();
    data.move_loop.set(move_loop);
    if let Some(dragging) = started {
        (data.report)(FromHost::Dragging {
            task_id: data.task_id,
            dragging,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_an_app_sizes_its_window_by_one_edge_or_a_corner_and_nothing_else() {
        let edges = |left, top, right, bottom| WindowEdges {
            left,
            top,
            right,
            bottom,
        };
        assert_eq!(size_edge(edges(true, false, false, false)), Some(WMSZ_LEFT));
        assert_eq!(
            size_edge(edges(false, true, true, false)),
            Some(WMSZ_TOPRIGHT)
        );
        assert_eq!(
            size_edge(edges(false, false, true, true)),
            Some(WMSZ_BOTTOMRIGHT)
        );
        assert_eq!(size_edge(edges(false, false, false, false)), None);
        assert_eq!(size_edge(edges(true, false, true, false)), None);
        assert_eq!(size_edge(edges(true, true, true, false)), None);
    }

    /// How long a test lets a thread that should stay asleep go on waiting, to see it does.
    const STAYS_ASLEEP: Duration = Duration::from_millis(300);

    /// Starts a thread that waits for task `task_id`'s presenter in `map`, with a limit far
    /// past the test's, and sends what the wait returned.
    fn waiter(
        map: &Arc<PresenterMap<u32>>,
        task_id: i32,
    ) -> std::sync::mpsc::Receiver<Option<Arc<u32>>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let map = Arc::clone(map);
        std::thread::spawn(move || {
            let _ = tx.send(map.wait_for(task_id, Duration::from_secs(600)));
        });
        rx
    }

    #[test]
    fn nfr3_a_frame_waits_for_its_windows_presenter_only_until_it_is_added() {
        let map: Arc<PresenterMap<u32>> = Arc::default();
        let mine = waiter(&map, 7);
        let other = waiter(&map, 8);
        // Nothing is added yet: both sleep.
        assert!(mine.recv_timeout(STAYS_ASLEEP).is_err());
        map.insert(7, Arc::new(70));
        // The waiter for task 7 wakes with its presenter, well before its limit.
        assert_eq!(
            mine.recv_timeout(Duration::from_secs(10))
                .unwrap()
                .as_deref(),
            Some(&70)
        );
        // The waiter for task 8 was woken by the same notice, found nothing of its own and
        // sleeps on.
        assert!(other.recv_timeout(STAYS_ASLEEP).is_err());
        map.insert(8, Arc::new(80));
        assert_eq!(
            other
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .as_deref(),
            Some(&80)
        );
        // A presenter that is there already is returned without a wait.
        assert_eq!(map.wait_for(7, Duration::ZERO).as_deref(), Some(&70));
    }

    #[test]
    fn nfr3_a_stop_ends_the_wait_for_a_presenter() {
        let map: Arc<PresenterMap<u32>> = Arc::default();
        let waiting = waiter(&map, 3);
        assert!(waiting.recv_timeout(STAYS_ASLEEP).is_err());
        map.stop();
        // The stop wakes it at once, with nothing, though its limit is minutes away.
        assert_eq!(waiting.recv_timeout(Duration::from_secs(10)).unwrap(), None);
        // A wait that begins after the stop does not sleep at all.
        let started = Instant::now();
        assert_eq!(map.wait_for(4, Duration::from_secs(600)), None);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A task window that records what is done to it, and what it showed when it left the
    /// screen.
    struct FakeWindow {
        steps: Vec<&'static str>,
        content_attached: bool,
        frames_flowing: bool,
        /// Whether the content was attached, and frames still came, when it was destroyed.
        destroyed: Option<(bool, bool)>,
    }

    impl ClosingWindow for FakeWindow {
        fn stop_frames(&mut self) {
            self.steps.push("stop_frames");
            self.frames_flowing = false;
        }

        fn destroy(&mut self) {
            self.steps.push("destroy");
            self.destroyed = Some((self.content_attached, self.frames_flowing));
        }

        fn release_content(&mut self) {
            self.steps.push("release_content");
            self.content_attached = false;
        }
    }

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        VK_F4, VK_LMENU, VK_MENU, VK_RMENU, VK_SPACE, VK_TAB, VK_X,
    };

    /// Alt pressed and released with `between` pressed and released in the middle; whether
    /// the release of Alt was Alt alone.
    fn alt_around(tap: &mut AltTap, alt: u16, between: &[u16]) -> bool {
        assert!(!tap.key(alt, true, false, false));
        for key in between {
            assert!(!tap.key(*key, true, false, false));
            assert!(!tap.key(*key, false, false, false));
        }
        tap.key(alt, false, false, false)
    }

    #[test]
    fn fr18_alt_alone_reveals_the_full_screen_caption() {
        let mut tap = AltTap::default();
        for alt in [VK_MENU, VK_LMENU, VK_RMENU] {
            assert!(alt_around(&mut tap, alt, &[]), "alt {alt:#x}");
        }
        // Held down, Alt repeats; it is still Alt alone.
        assert!(!tap.key(VK_MENU, true, false, false));
        assert!(!tap.key(VK_MENU, true, true, false));
        assert!(!tap.key(VK_MENU, true, true, false));
        assert!(tap.key(VK_MENU, false, false, false));
        // The release brings a hidden title bar out, held by the keyboard.
        assert_eq!(
            keyboard_reveal(false, false, RevealInput::AltTapped),
            Some((true, true))
        );
        // Over a title bar the pointer brought out, the keyboard now holds it.
        assert_eq!(
            keyboard_reveal(true, false, RevealInput::AltTapped),
            Some((true, true))
        );
        // Alt alone again takes it away, as it closes a menu bar.
        assert_eq!(
            keyboard_reveal(true, true, RevealInput::AltTapped),
            Some((false, false))
        );
    }

    #[test]
    fn fr18_alt_with_another_key_does_not_reveal() {
        let mut tap = AltTap::default();
        // Alt+Space opens the window menu, Alt+F4 closes the window, Alt+Tab switches
        // windows, and Alt+X is the app's shortcut: none of them is Alt alone.
        for key in [VK_SPACE, VK_F4, VK_TAB, VK_X] {
            assert!(!alt_around(&mut tap, VK_MENU, &[key]), "key {key:#x}");
        }
        // Alt with Ctrl, Shift or a Windows key held is a shortcut too, whichever went first.
        assert!(!tap.key(VK_MENU, true, false, true));
        assert!(!tap.key(VK_MENU, false, false, true));
        assert!(!tap.key(VK_MENU, true, false, false));
        assert!(!tap.key(VK_MENU, false, false, true));
        // A press of the pointer, or the focus going, while Alt is down.
        assert!(!tap.key(VK_MENU, true, false, false));
        tap.interrupt();
        assert!(!tap.key(VK_MENU, false, false, false));
        // A key released while Alt is down (pressed before it) is not Alt alone either.
        assert!(!tap.key(VK_MENU, true, false, false));
        assert!(!tap.key(VK_X, false, false, false));
        assert!(!tap.key(VK_MENU, false, false, false));
        // A release of Alt with no press of it (pressed in another window) is nothing.
        assert!(!tap.key(VK_MENU, false, false, false));
        // And alone again, it still works.
        assert!(alt_around(&mut tap, VK_MENU, &[]));
    }

    #[test]
    fn fr18_escape_or_a_press_in_the_app_hides_the_revealed_caption() {
        for input in [RevealInput::Escape, RevealInput::PressInApp] {
            // What the keyboard brought out, Esc and a press take away.
            assert_eq!(keyboard_reveal(true, true, input), Some((false, false)));
            // A hidden title bar stays hidden, and Esc goes to the app.
            assert_eq!(keyboard_reveal(false, false, input), None);
            // The pointer's reveal follows the pointer; Esc and presses are the app's.
            assert_eq!(keyboard_reveal(true, false, input), None);
        }
    }

    #[test]
    fn fr30_a_task_window_takes_touches_from_the_screen_edge_while_full_screen() {
        // Without the property Windows keeps every contact that starts at the screen's edge
        // for its own gestures, and the edge swipe never reaches the window.
        unsafe {
            let class = wide("STATIC");
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            assert!(!hwnd.is_null(), "a hidden window to test with");
            assert!(!super::super::pointer::takes_edge_touches(hwnd));
            take_contacts(hwnd).expect("the window takes edge contacts");
            assert!(super::super::pointer::takes_edge_touches(hwnd));
            super::super::pointer::take_edge_touches(hwnd, false).expect("edges given back");
            assert!(!super::super::pointer::takes_edge_touches(hwnd));
            super::super::pointer::forget_contacts(hwnd);
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn fr30_the_edge_swipe_reveal_hides_like_alt() {
        // A touch dragged down from the top edge brings the hidden title bar out, held as
        // Alt holds it.
        assert_eq!(
            keyboard_reveal(false, false, RevealInput::EdgeSwipe),
            Some((true, true))
        );
        // Then Alt, Esc and a press in the app take it away, as they take Alt's.
        for input in [
            RevealInput::AltTapped,
            RevealInput::Escape,
            RevealInput::PressInApp,
        ] {
            assert_eq!(keyboard_reveal(true, true, input), Some((false, false)));
        }
    }

    #[test]
    fn fr3_content_stays_attached_until_the_window_is_gone() {
        let mut window = FakeWindow {
            steps: Vec::new(),
            content_attached: true,
            frames_flowing: true,
            destroyed: None,
        };
        close_whole(&mut window);
        // The window left the screen with its last frame still in it and no newer frame on
        // the way, so the close animation shows the whole window; its content went after.
        assert_eq!(window.destroyed, Some((true, false)));
        assert_eq!(
            window.steps,
            vec!["stop_frames", "destroy", "release_content"]
        );
        assert!(!window.content_attached);
    }

    #[test]
    fn fr22_a_band_sample_reaches_the_window_whole() {
        for sample in [
            BandSample::default(),
            BandSample {
                fill: Some(0xFFFF_FFFF),
                luminance: None,
                range: None,
                band: None,
            },
            BandSample {
                fill: None,
                luminance: Some(0),
                range: Some((0, 0)),
                band: None,
            },
            BandSample {
                fill: Some(0xFF00_0000),
                luminance: Some(1000),
                range: Some((1000, 1000)),
                band: None,
            },
            // A light grey bar with a darker part: what turns an app's light glyphs dark.
            BandSample {
                fill: None,
                luminance: Some(745),
                range: Some((402, 913)),
                band: None,
            },
            // A bar of one color, which the band of an app below the title bar takes.
            BandSample {
                fill: None,
                luminance: Some(745),
                range: Some((745, 745)),
                band: Some(0xFFE0_E0E0),
            },
            BandSample {
                fill: Some(0xFF3F_51B5),
                luminance: Some(0),
                range: Some((0, 0)),
                band: Some(0xFF00_0000),
            },
        ] {
            let (wparam, lparam) = pack_band_sample(sample);
            assert_eq!(unpack_band_sample(wparam, lparam), sample);
        }
    }

    #[test]
    fn fr22_a_still_window_whose_only_frame_has_a_light_band_ends_with_dark_glyphs() {
        use crate::compositor::caption::{frame_band_sample, CaptionTone};
        // MX Player's settings screen in R51's window: 1439 task pixels wide, a band of 58, a
        // light grey bar (#E0E0E0) over the first 105 rows, and an app that never asks for
        // dark status bar icons, which is read as a dark bar.
        let (width, height, band) = (1439u32, 1166u32, 58u32);
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            let color = if y < 105 {
                [0xE0, 0xE0, 0xE0, 0xFF]
            } else {
                [0xFF, 0xFF, 0xFF, 0xFF]
            };
            for _ in 0..width {
                rgba.extend_from_slice(&color);
            }
        }
        let (input, _guest) = std::sync::mpsc::channel();
        let caption = CaptionWindow::new(
            7,
            TASK_STYLE,
            TASK_EX_STYLE,
            ICON_ID,
            input,
            &crate::app_window::test_looks::LOOKS,
        );
        let lines = std::rc::Rc::new(RefCell::new(Vec::<String>::new()));
        let told = std::rc::Rc::clone(&lines);
        caption.set_log(Box::new(move |line| {
            told.borrow_mut().push(line.to_string())
        }));
        let hwnd: HWND = std::ptr::null_mut();
        // SAFETY: with no presenter the window draws nothing; the frame's mode is asked of a
        // null window, which Windows refuses and changes nothing.
        unsafe {
            caption.set_tone(hwnd, Some(CaptionTone::LightGlyphs), None);
        }
        assert_eq!(caption.glyph_tone(), CaptionTone::LightGlyphs);
        // The window is still: the presenter reads the band of its one frame, the window is
        // told it in a message, and that is all that ever comes.
        let sample = frame_band_sample(&rgba, width, height, band);
        let (wparam, lparam) = pack_band_sample(sample);
        // SAFETY: as above.
        unsafe {
            caption.set_sample(hwnd, unpack_band_sample(wparam, lparam), None);
        }
        assert_eq!(caption.glyph_tone(), CaptionTone::DarkGlyphs, "{sample:?}");
        // Said once each time the tone changes, with the rule and the numbers.
        let said = lines.borrow().clone();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("take light glyphs"), "{said:?}");
        assert!(said[1].starts_with("task 7: "), "{said:?}");
        assert!(said[1].contains("take dark glyphs"), "{said:?}");
        assert!(
            said[1].contains("cannot be read anywhere on the band (darkest 745, lightest 745"),
            "{said:?}"
        );
        // Read again, the same band changes nothing and says nothing.
        // SAFETY: as above.
        unsafe {
            caption.set_sample(hwnd, sample, None);
            caption.set_tone(hwnd, Some(CaptionTone::LightGlyphs), None);
        }
        assert_eq!(caption.glyph_tone(), CaptionTone::DarkGlyphs);
        assert_eq!(lines.borrow().len(), 2);
    }

    #[test]
    fn fr3_a_command_whose_wake_up_cannot_be_posted_does_not_end_the_windows() {
        // A message window that cannot be posted to stands for a UI thread whose queue is
        // full. The command still waits for the UI thread, and the program goes on, so the
        // app's windows stay open and the guest does not end their tasks.
        let (commands, received) = std::sync::mpsc::channel();
        let handle = UiHandle {
            message_window: 1,
            commands,
            thread: None,
        };
        assert!(handle.send(ToHost::Close { task_id: 5 }));
        assert_eq!(received.try_recv().ok(), Some(ToHost::Close { task_id: 5 }));

        // Only a UI thread that has ended ends the program.
        drop(received);
        assert!(!handle.send(ToHost::Close { task_id: 5 }));
    }

    #[test]
    fn nfr3_events_that_come_due_ring_the_ui_thread_once_per_tick() {
        // Sixty frames in a second, each due for a read 200 ms after the last one: the UI
        // thread is rung when nothing is coming, and again only for what is due sooner than
        // the tick it has coming, so it is rung once for each read, not for each frame.
        let start = Instant::now();
        let every = Duration::from_millis(200);
        let mut coming: Option<Instant> = None;
        let mut last_read: Option<Instant> = None;
        let mut rings = 0;
        let mut reads = 0;
        for frame in 0..60u64 {
            let now = start + Duration::from_millis(frame * 1000 / 60);
            // The tick that was coming runs first when it is due.
            if coming.is_some_and(|at| at <= now) {
                reads += 1;
                last_read = coming;
                coming = None;
            }
            let at = last_read.map_or(now, |read| (read + every).max(now));
            if rings_for(coming, at) {
                rings += 1;
                if at <= now {
                    // Rung for now: the tick runs at once and reads.
                    reads += 1;
                    last_read = Some(now);
                    coming = Some(now + every);
                } else {
                    coming = Some(at);
                }
            }
        }
        assert_eq!(rings, reads);
        assert!(reads <= 6, "{reads} reads in a second");
        // Nothing coming: the first event rings.
        assert!(rings_for(None, start));
        // Something due no sooner than the tick coming rings nothing.
        assert!(!rings_for(Some(start + every), start + every));
        assert!(rings_for(Some(start + every), start));
    }

    #[test]
    fn nfr3_the_ui_timer_fires_once_at_the_deadline_and_never_before() {
        let now = Instant::now();
        assert_eq!(timer_delay(now + Duration::from_millis(200), now), 200);
        // Part of a millisecond is waited out in full.
        assert_eq!(timer_delay(now + Duration::from_micros(1500), now), 2);
        // Something due now or already past still sets the timer, for the next turn.
        assert_eq!(timer_delay(now, now), 1);
        assert_eq!(
            timer_delay(now, now + Duration::from_secs(1)),
            1,
            "a time already past fires at once"
        );
    }
}
