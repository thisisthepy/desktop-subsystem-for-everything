//! The user's clipboard, for a program of the user's session that shares it with the guest.
//!
//! [`ClipboardWindow`] listens for changes to the clipboard and passes on new text and images,
//! and [`UserClipboard`] reads it and puts what the guest copied on it.
//!
//! Images cross as PNG. The window reads the registered "PNG" format when a program put one
//! there, and otherwise turns `CF_DIBV5` or `CF_DIB` into PNG; it puts an image from the guest
//! there as `CF_DIBV5`, from which the system makes `CF_DIB` and `CF_BITMAP`, and as "PNG",
//! which keeps it exact in the programs that take one.
//!
//! What a program put on the clipboard itself is not passed back: the window ignores the changes
//! it made.
//!
//! A guest whose apps are desktop apps has more than text and pictures ([`HostFormat`]). Its window
//! ([`ClipboardWindow::open_formats`]) says only which formats there are, and each is read when a
//! guest pastes it. What such a guest copied is on the clipboard by name, and is made when a
//! program pastes it ([`UserClipboard::offer`]).

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use dsx_protocol::queue::Receiver;

use crate::clipboard::{Clip, HostClipboard};
use crate::clipboard_formats::HostFormat;

/// Makes a format that was offered by its name alone, in the guests' form. It is called on the
/// clipboard's thread while a program waits for it, so it gives up by itself.
pub type Render = Box<dyn Fn(HostFormat) -> Option<Vec<u8>> + Send>;

/// A message-only window that listens for changes to the user's clipboard, reads its text and
/// images, and puts text and images on it.
pub struct ClipboardWindow {
    /// The window, as an integer so it crosses threads.
    hwnd: Arc<AtomicIsize>,
    thread: Option<thread::JoinHandle<()>>,
    render: Arc<Mutex<Option<Render>>>,
}

/// `CF_UNICODETEXT`: UTF-16 text ending in a zero.
const CF_UNICODETEXT: u32 = 13;
/// `CF_DIB`: a device independent bitmap with a `BITMAPINFOHEADER`.
const CF_DIB: u32 = 8;
/// `CF_DIBV5`: a device independent bitmap with a `BITMAPV5HEADER`.
const CF_DIBV5: u32 = 17;
/// `CF_HDROP`: a list of files.
const CF_HDROP: u32 = 15;

impl ClipboardWindow {
    /// Opens the window on a thread of its own. Each text or image the user copies afterwards
    /// goes to the returned receiver. An error says why the clipboard cannot be followed.
    /// `class` names the window, with this process' number, and `thread` its thread.
    pub fn open(
        class: &'static str,
        thread: &str,
    ) -> Result<(ClipboardWindow, Receiver<Clip>), String> {
        let (tell, changes) = dsx_protocol::queue::channel();
        let window = Self::start(class, thread, window::Hearer::Clips(tell))?;
        Ok((window, changes))
    }

    /// As [`open`](Self::open), for a guest whose apps are desktop apps: the receiver gets the
    /// formats of what the user copied, and none of its content.
    pub fn open_formats(
        class: &'static str,
        thread: &str,
    ) -> Result<(ClipboardWindow, Receiver<Vec<HostFormat>>), String> {
        let (tell, changes) = dsx_protocol::queue::channel();
        let window = Self::start(class, thread, window::Hearer::Formats(tell))?;
        Ok((window, changes))
    }

    fn start(
        class: &'static str,
        thread: &str,
        hearer: window::Hearer,
    ) -> Result<ClipboardWindow, String> {
        let (ready_tx, ready) = std::sync::mpsc::channel();
        let render = Arc::<Mutex<Option<Render>>>::default();
        let renders = Arc::clone(&render);
        let hwnd = Arc::new(AtomicIsize::new(0));
        let slot = Arc::clone(&hwnd);
        let thread = thread::Builder::new()
            .name(thread.into())
            .spawn(move || window::run(class, slot, hearer, renders, ready_tx))
            .map_err(|e| format!("could not start the clipboard's thread: {e}"))?;
        match ready.recv() {
            Ok(Ok(())) => Ok(ClipboardWindow {
                hwnd,
                thread: Some(thread),
                render,
            }),
            Ok(Err(why)) => {
                let _ = thread.join();
                Err(why)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the clipboard's thread ended before its window opened".into())
            }
        }
    }

    /// The user's clipboard, through this window.
    pub fn clipboard(&self) -> UserClipboard {
        UserClipboard {
            hwnd: Arc::clone(&self.hwnd),
            render: Arc::clone(&self.render),
        }
    }
}

/// The numbers Windows programs have `format` under, on the clipboard and in a drag, the best
/// first.
pub fn numbers_of(format: HostFormat) -> Vec<u32> {
    window::numbers(format)
}

/// The numbers a guest's `format` is given to Windows programs under.
pub fn given_as(format: HostFormat) -> Vec<u32> {
    window::given(format)
}

/// What a Windows program has as `format` under `number`, in the guests' form.
pub fn from_windows(format: HostFormat, number: u32, bytes: Vec<u8>) -> Option<Vec<u8>> {
    window::out_of_form(format, number, bytes)
}

/// `content` of a guest's as Windows programs have it under `number`.
pub fn to_windows(format: HostFormat, number: u32, content: &[u8]) -> Option<Vec<u8>> {
    window::in_form(format, number, content)
}

impl Drop for ClipboardWindow {
    fn drop(&mut self) {
        window::close(self.hwnd.load(Ordering::SeqCst));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The user's clipboard, read and written through a [`ClipboardWindow`].
pub struct UserClipboard {
    hwnd: Arc<AtomicIsize>,
    render: Arc<Mutex<Option<Render>>>,
}

impl UserClipboard {
    fn window(&self) -> isize {
        self.hwnd.load(Ordering::SeqCst)
    }

    /// The formats of what the clipboard holds now.
    pub fn formats(&self) -> Vec<HostFormat> {
        window::formats()
    }

    /// The files the user copied.
    pub fn files(&self) -> Vec<PathBuf> {
        window::read_files(self.window())
    }

    /// What the clipboard holds in `format`, in the guests' form. Files are said by
    /// [`files`](Self::files).
    pub fn read_as(&self, format: HostFormat) -> Option<Vec<u8>> {
        window::read_as(self.window(), format)
    }

    /// Puts what a guest copied on the clipboard: `now` with its content, and `later` by its name,
    /// which `render` makes when a program asks for it. Both are in the guests' form, but for the
    /// list of files, whose paths are the host's ([`crate::clipboard_formats::files_to_windows`]).
    pub fn offer(
        &self,
        now: &[(HostFormat, Vec<u8>)],
        later: &[HostFormat],
        render: Render,
    ) -> Result<(), String> {
        window::offer(self.window(), now, later, &self.render, render)
    }

    /// The guest cannot make what it offered any more: what is there already stays, and the rest
    /// goes. Nothing happens when another program's clip is there.
    pub fn end_offer(&self) -> Result<(), String> {
        window::end_offer(self.window(), &self.render)
    }
}

impl HostClipboard for UserClipboard {
    fn read(&mut self) -> Option<Clip> {
        window::read_clip(self.hwnd.load(Ordering::SeqCst))
    }

    fn write(&mut self, clip: &Clip) -> Result<(), String> {
        let hwnd = self.hwnd.load(Ordering::SeqCst);
        match clip {
            Clip::Text(text) => window::write_text(hwnd, text),
            Clip::Image(png) => window::write_image(hwnd, png),
        }
    }
}

mod window {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use crate::clipboard::{self, Clip};
    use crate::clipboard_formats::{self, HostFormat};
    use windows_sys::Win32::Foundation::{
        GetLastError, GlobalFree, SetLastError, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows_sys::Win32::System::DataExchange::{
        AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
        GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
        RemoveClipboardFormatListener, SetClipboardData,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostMessageW, PostQuitMessage, RegisterClassExW, TranslateMessage, HWND_MESSAGE, MSG,
        WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS,
        WM_RENDERFORMAT, WNDCLASSEXW,
    };

    use super::{Render, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};

    /// Who hears what the user copies.
    pub(super) enum Hearer {
        Clips(dsx_protocol::queue::Sender<Clip>),
        Formats(dsx_protocol::queue::Sender<Vec<HostFormat>>),
    }

    type Renders = Arc<Mutex<Option<Render>>>;

    thread_local! {
        /// Where the window's thread sends what the user copies.
        static CHANGES: RefCell<Option<Hearer>> = const { RefCell::new(None) };
        /// What makes the formats that are on the clipboard by their names.
        static RENDERS: RefCell<Option<Renders>> = const { RefCell::new(None) };
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn registered(name: &str) -> u32 {
        let name = wide(name);
        // SAFETY: the name lives through the call.
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    /// The registered "PNG" clipboard format, which programs that copy images put a PNG
    /// under; 0 when it cannot be registered.
    fn png_format() -> u32 {
        registered("PNG")
    }

    /// What Windows programs have `format` under, the best first. A 0 is one that cannot be
    /// registered.
    pub(super) fn numbers(format: HostFormat) -> Vec<u32> {
        let numbers = match format {
            HostFormat::Files => vec![CF_HDROP],
            HostFormat::Html => vec![registered("HTML Format")],
            HostFormat::Rtf => vec![registered("Rich Text Format")],
            HostFormat::Text => vec![CF_UNICODETEXT],
            HostFormat::Picture => vec![png_format(), CF_DIBV5, CF_DIB],
        };
        numbers.into_iter().filter(|number| *number != 0).collect()
    }

    fn is_there(number: u32) -> bool {
        // SAFETY: asks only whether the format is there.
        unsafe { IsClipboardFormatAvailable(number) != 0 }
    }

    pub(super) fn formats() -> Vec<HostFormat> {
        let mut all = HostFormat::ALL.to_vec();
        all.retain(|format| numbers(*format).into_iter().any(is_there));
        all
    }

    /// Does `work` with the clipboard open. `None` when it does not open.
    fn opened<T>(hwnd: isize, work: impl FnOnce() -> T) -> Option<T> {
        if hwnd == 0 || !open(hwnd) {
            return None;
        }
        let done = work();
        // SAFETY: closes what `open` opened.
        unsafe { CloseClipboard() };
        Some(done)
    }

    pub(super) fn read_files(hwnd: isize) -> Vec<PathBuf> {
        if !is_there(CF_HDROP) {
            return Vec::new();
        }
        // SAFETY: the clipboard is open.
        let list = opened(hwnd, || unsafe { data(CF_HDROP) }).flatten();
        list.map_or_else(Vec::new, |list| {
            clipboard_formats::files_from_windows(&list)
        })
    }

    pub(super) fn read_as(hwnd: isize, format: HostFormat) -> Option<Vec<u8>> {
        let (number, bytes) = opened(hwnd, || {
            let mut there = numbers(format)
                .into_iter()
                .filter(|number| is_there(*number));
            // SAFETY: the clipboard is open.
            there.find_map(|number| Some((number, unsafe { data(number) }?)))
        })??;
        out_of_form(format, number, bytes)
    }

    pub(super) fn out_of_form(format: HostFormat, number: u32, bytes: Vec<u8>) -> Option<Vec<u8>> {
        // The block it came in may be longer than what is in it.
        let ends_at_zero = |mut bytes: Vec<u8>| {
            let end = bytes.iter().position(|byte| *byte == 0);
            bytes.truncate(end.unwrap_or(bytes.len()));
            bytes
        };
        match format {
            HostFormat::Files => None,
            HostFormat::Html => clipboard_formats::html_from_windows(&bytes),
            HostFormat::Rtf => Some(ends_at_zero(bytes)),
            HostFormat::Text => Some(clipboard_formats::text_from_windows(&bytes)),
            HostFormat::Picture if number == CF_DIBV5 || number == CF_DIB => {
                clipboard::dib_to_png(&bytes)
                    .map_err(|why| eprintln!("clipboard: a bitmap cannot be pasted: {why}"))
                    .ok()
            }
            HostFormat::Picture => Some(bytes),
        }
    }

    fn lock(renders: &Renders) -> std::sync::MutexGuard<'_, Option<Render>> {
        renders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The numbers a guest's `format` is put on the clipboard under.
    pub(super) fn given(format: HostFormat) -> Vec<u32> {
        let mut numbers = numbers(format);
        // Windows makes this one from the other.
        numbers.retain(|number| *number != CF_DIB);
        numbers
    }

    pub(super) fn offer(
        hwnd: isize,
        now: &[(HostFormat, Vec<u8>)],
        later: &[HostFormat],
        renders: &Renders,
        render: Render,
    ) -> Result<(), String> {
        let busy = || "another program holds the clipboard".to_owned();
        opened(hwnd, || {
            // SAFETY: the clipboard is open. This has the window let go of what made the last offer,
            // so nothing is locked here.
            unsafe { EmptyClipboard() };
            *lock(renders) = Some(render);
            for (format, content) in now {
                for number in given(*format) {
                    let bytes = in_form(*format, number, content)
                        .ok_or("what was copied is not what the app says it is")?;
                    // SAFETY: the clipboard is open and was emptied here.
                    unsafe { set_data(number, &bytes) }?;
                }
            }
            for number in later.iter().flat_map(|format| given(*format)) {
                // SAFETY: as above. No content: the window is asked for it (WM_RENDERFORMAT).
                let failed = unsafe {
                    SetLastError(0);
                    SetClipboardData(number, null_mut()).is_null() && GetLastError() != 0
                };
                if failed {
                    let why = std::io::Error::last_os_error();
                    return Err(format!("the clipboard did not take a name: {why}"));
                }
            }
            Ok(())
        })
        .unwrap_or_else(|| Err(busy()))
    }

    pub(super) fn end_offer(hwnd: isize, renders: &Renders) -> Result<(), String> {
        // From here on nothing is made, so what follows reads only what is there.
        *lock(renders) = None;
        opened(hwnd, || {
            // SAFETY: asks who last put something on the clipboard.
            if unsafe { GetClipboardOwner() } as isize != hwnd {
                return Ok(());
            }
            let there = |format: &HostFormat| {
                let numbers = given(*format).into_iter();
                // SAFETY: the clipboard is open.
                let there = numbers.filter_map(|number| Some((number, unsafe { data(number) }?)));
                there.collect::<Vec<_>>()
            };
            let kept: Vec<(u32, Vec<u8>)> = HostFormat::ALL.iter().flat_map(there).collect();
            // SAFETY: the clipboard is open, and emptied here.
            unsafe {
                EmptyClipboard();
                (kept.iter()).try_for_each(|(number, bytes)| set_data(*number, bytes))
            }
        })
        .unwrap_or_else(|| Err("another program holds the clipboard".to_owned()))
    }

    /// `content` of a guest's as the clipboard has it under `number`.
    pub(super) fn in_form(format: HostFormat, number: u32, content: &[u8]) -> Option<Vec<u8>> {
        match format {
            HostFormat::Files => Some(content.to_vec()),
            HostFormat::Picture if number != CF_DIBV5 => {
                (clipboard::check_image(content).ok()).map(|()| content.to_vec())
            }
            _ => clipboard_formats::to_windows(format, content),
        }
    }

    /// Makes the format `number` for the program that asks for it, on the open clipboard.
    fn make(number: u32) {
        let format = (HostFormat::ALL.into_iter()).find(|format| given(*format).contains(&number));
        let renders = RENDERS.with(|renders| renders.borrow().clone());
        let (Some(format), Some(renders)) = (format, renders) else {
            return;
        };
        let content = lock(&renders).as_ref().and_then(|render| render(format));
        let bytes = content.and_then(|content| in_form(format, number, &content));
        // Nothing is put there when there is nothing: the program sees that it failed.
        if let Some(bytes) = bytes {
            // SAFETY: the clipboard is open for this window, which has what is on it.
            if let Err(why) = unsafe { set_data(number, &bytes) } {
                eprintln!("clipboard: what a guest copied is not pasted: {why}");
            }
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLIPBOARDUPDATE => {
                // SAFETY: asks who last put something on the clipboard.
                let owner = unsafe { GetClipboardOwner() };
                // What this window put there came from the guest; it does not go back.
                if owner != hwnd {
                    CHANGES.with(|changes| match &*changes.borrow() {
                        Some(Hearer::Clips(changes)) => {
                            if let Some(clip) = read_clip(hwnd as isize) {
                                let _ = changes.send(clip);
                            }
                        }
                        Some(Hearer::Formats(changes)) => {
                            let _ = changes.send(formats());
                        }
                        None => {}
                    });
                }
                0
            }
            WM_RENDERFORMAT => {
                make(wparam as u32);
                0
            }
            WM_RENDERALLFORMATS => {
                // The window goes, and what it only named with it: its guests are gone already.
                0
            }
            WM_DESTROYCLIPBOARD => {
                // Something else is copied, so nothing of this window's is asked for any more.
                if let Some(renders) = RENDERS.with(|renders| renders.borrow().clone()) {
                    *lock(&renders) = None;
                }
                0
            }
            WM_CLOSE => {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                // SAFETY: the window belongs to this thread and is going away.
                unsafe {
                    RemoveClipboardFormatListener(hwnd);
                    PostQuitMessage(0);
                }
                0
            }
            // SAFETY: the default handling of every other message.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// Opens the window, says whether it did, and runs its messages until it is closed.
    pub(super) fn run(
        class: &str,
        slot: Arc<AtomicIsize>,
        changes: Hearer,
        renders: Renders,
        ready: Sender<Result<(), String>>,
    ) {
        RENDERS.with(|slot| *slot.borrow_mut() = Some(renders));
        CHANGES.with(|slot| *slot.borrow_mut() = Some(changes));
        let class_name = wide(&format!("{class}_{}", std::process::id()));
        // SAFETY: the module handle of this process.
        let instance = unsafe { GetModuleHandleW(null()) };
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: null_mut(),
        };
        // SAFETY: registers the class of the message-only window; the names outlive it.
        unsafe { RegisterClassExW(&class) };
        // SAFETY: a message-only window, which is never shown and receives no broadcasts.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                instance,
                null(),
            )
        };
        if hwnd.is_null() {
            let _ = ready.send(Err(format!(
                "could not open the clipboard's window: {}",
                std::io::Error::last_os_error()
            )));
            return;
        }
        // SAFETY: the window is this thread's.
        if unsafe { AddClipboardFormatListener(hwnd) } == 0 {
            let why = std::io::Error::last_os_error();
            // SAFETY: the window is this thread's.
            unsafe { DestroyWindow(hwnd) };
            let _ = ready.send(Err(format!(
                "could not listen for changes to the clipboard: {why}"
            )));
            return;
        }
        slot.store(hwnd as isize, Ordering::SeqCst);
        let _ = ready.send(Ok(()));
        // SAFETY: an all-zero MSG is valid to receive into.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: the message loop of this thread's window.
            let result = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            if result <= 0 {
                break;
            }
            // SAFETY: dispatches the message just received.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        slot.store(0, Ordering::SeqCst);
    }

    /// Asks the window to close; its thread then ends.
    pub(super) fn close(hwnd: isize) {
        if hwnd != 0 {
            // SAFETY: posting to a window that may already be gone only fails.
            unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
        }
    }

    /// Opens the clipboard for `hwnd`, waiting a little while another program holds it.
    fn open(hwnd: isize) -> bool {
        for _ in 0..20 {
            // SAFETY: opening the clipboard for a window of this process.
            if unsafe { OpenClipboard(hwnd as HWND) } != 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// The bytes of `format` on the open clipboard, if it holds that format.
    ///
    /// # Safety
    ///
    /// The clipboard is open.
    unsafe fn data(format: u32) -> Option<Vec<u8>> {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let data = GlobalLock(handle) as *const u8;
        if data.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(data, GlobalSize(handle)).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    }

    /// Puts `bytes` on the open clipboard as `format`.
    ///
    /// # Safety
    ///
    /// The clipboard is open and was emptied by this process.
    unsafe fn set_data(format: u32, bytes: &[u8]) -> Result<(), String> {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if memory.is_null() {
            return Err("no memory for the clipboard".to_string());
        }
        let data = GlobalLock(memory) as *mut u8;
        if data.is_null() {
            GlobalFree(memory);
            return Err("could not fill the clipboard".to_string());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        GlobalUnlock(memory);
        // The clipboard owns the memory once it takes it; it is freed here only if not.
        if SetClipboardData(format, memory).is_null() {
            let why = std::io::Error::last_os_error();
            GlobalFree(memory);
            return Err(format!("the clipboard did not take it: {why}"));
        }
        Ok(())
    }

    /// What the clipboard holds, if it holds text or an image and can be opened: text when
    /// there is text, otherwise the "PNG" format, otherwise a bitmap turned into PNG.
    pub(super) fn read_clip(hwnd: isize) -> Option<Clip> {
        if hwnd == 0 {
            return None;
        }
        let png = png_format();
        // SAFETY: asks only whether formats are there.
        let (has_text, has_png, has_dib) = unsafe {
            (
                IsClipboardFormatAvailable(CF_UNICODETEXT) != 0,
                png != 0 && IsClipboardFormatAvailable(png) != 0,
                IsClipboardFormatAvailable(CF_DIBV5) != 0
                    || IsClipboardFormatAvailable(CF_DIB) != 0,
            )
        };
        if !has_text && !has_png && !has_dib {
            return None;
        }
        if !open(hwnd) {
            return None;
        }
        // SAFETY: the clipboard is open; each handle stays the clipboard's, and is read only
        // between its lock and unlock, within its size.
        let (text, image) = unsafe {
            let text = if has_text {
                data(CF_UNICODETEXT).map(|bytes| {
                    let units: Vec<u16> = bytes
                        .chunks_exact(2)
                        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
                        .collect();
                    let len = units
                        .iter()
                        .position(|&unit| unit == 0)
                        .unwrap_or(units.len());
                    String::from_utf16_lossy(&units[..len])
                })
            } else {
                None
            };
            let image = if text.is_some() {
                None
            } else if has_png {
                data(png).map(Ok)
            } else {
                data(CF_DIBV5)
                    .or_else(|| data(CF_DIB))
                    .map(|dib| clipboard::dib_to_png(&dib))
            };
            (text, image)
        };
        // SAFETY: closes what `open` opened.
        unsafe { CloseClipboard() };
        clipboard::choose(text, || match image? {
            Ok(png) => Some(png),
            Err(why) => {
                eprintln!("clipboard: a bitmap copied on the host cannot cross: {why}");
                None
            }
        })
    }

    /// Puts `text` on the clipboard, owned by `hwnd`.
    pub(super) fn write_text(hwnd: isize, text: &str) -> Result<(), String> {
        let units = wide(text);
        let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
        write(hwnd, &[(CF_UNICODETEXT, &bytes)])
    }

    /// Puts the image `png` on the clipboard, owned by `hwnd`: as `CF_DIBV5`, which every
    /// program pastes, and as "PNG".
    pub(super) fn write_image(hwnd: isize, png: &[u8]) -> Result<(), String> {
        let dib = clipboard::png_to_dib(png)?;
        let format = png_format();
        if format == 0 {
            return write(hwnd, &[(CF_DIBV5, &dib)]);
        }
        write(hwnd, &[(CF_DIBV5, &dib), (format, png)])
    }

    /// Empties the clipboard and puts each format on it, owned by `hwnd`. The first must go
    /// on; the others are extras.
    fn write(hwnd: isize, formats: &[(u32, &[u8])]) -> Result<(), String> {
        if hwnd == 0 {
            return Err("the clipboard's window is closed".into());
        }
        if !open(hwnd) {
            return Err("another program holds the clipboard".into());
        }
        // SAFETY: the clipboard is open and emptied here.
        let result = unsafe {
            EmptyClipboard();
            let mut result = Ok(());
            for (index, (format, bytes)) in formats.iter().enumerate() {
                let put = set_data(*format, bytes);
                if index == 0 {
                    result = put;
                }
            }
            result
        };
        // SAFETY: closes what `open` opened.
        unsafe { CloseClipboard() };
        result
    }
}
