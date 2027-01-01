//! DSL's window manager on Windows: the guests' windows as windows of the user's desktop.
//!
//! The service hands it each distribution's connection ([`super::handed`]). What a guest says of
//! its windows goes to the shared window manager ([`super::tasks`]), whose window programs have
//! the windows, and what the user does in them goes back. The apps' pixels are read where they
//! are ([`super::loans`], [`super::memory`]): they are copied once, into the window's texture. What
//! an app drew with the GPU a renderer copies there, on the GPU ([`super::renderers`]).
//!
//! One thread decides everything; the others wait for one thing each and tell it. The program
//! runs while a distribution has a window to show or may have one, and no longer.

use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor, Read};
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dsl_base_protocol::WINDOWS_LINK;
use dsx_base::background_process::{spawn, Background};
use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{
    clip_read::What, drag_step::Step, ClipFile, ClipKind, ClipOffer, ClipRead, DragAction,
    DragOver, DragStep, LentBufferTaken, MemoryFrameTaken, MemoryLoans, Monitors,
};
use dsx_guest_windows::{decode, encode};
use dsx_hal::clipboard_formats::{files_to_windows, HostFormat, MOST_BYTES};
use dsx_hal::clipboard_window::{given_as, ClipboardWindow, UserClipboard};
use dsx_process::link_listener::{connect, Carries, LinkListener};
use dsx_protocol::queue::{Bell, Bells};
use dsx_renderer::GraphicsStreamKind;
use dsx_transport::accept_wait::accept_until_stopped;
use dsx_transport::{FrameSender, Stop};
use dsx_window::app_windows::AppWindows;
use dsx_window::compositor::frames::FrameRouter;
use dsx_window::compositor::hosts::{
    monitors_changed, HostLauncher, HostsLooks, ManagerEventOf, ProgramIcon, RemoteWindow,
};
use dsx_window::compositor::log::use_log_names;
use dsx_window::compositor::manager_start::{
    start_manager, ManagerFrames, ManagerStart, StartedManager,
};
use dsx_window::compositor::memory_frames::MemoryFrame;
use dsx_window::compositor::resize_queue::{next_batch, DrawnFrames, ResizeQueue};
use dsx_window::compositor::window_hosts::PACKAGE_ARGUMENT;
use dsx_window::input::seat_keys::SeatInput;
use dsx_window::input::{InputEvent, PointerAction};
use dsx_window::scheduling;
use dsx_window::tasks::TaskRequest;
use dsx_window::window_monitors::{desktop_screens, monitors_may_have_changed, MonitorWindows};
use dsx_window::window_words::{PointerLook, WindowWord};
use windows_sys::Win32::Foundation::{POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowExW, GetCursorPos, GetMessageW, GetPropW, GetWindow,
    GetWindowThreadProcessId, PostThreadMessageW, RemovePropW, SetPropW, TranslateMessage,
    WindowFromPoint, GW_OWNER, MSG, WM_QUIT,
};

use super::clips::{self, ClipReader, Clips, Gives, HostRead, Offer};
use super::drag::{Drag, Place, Told};
use super::drags::{answer, Content, PATIENCE};
use super::guests::{self, Guest, GuestEvent, Hears};
use super::handed::{taken, windows_open, Calls, Handed, Taken};
use super::input_link;
use super::loans::{Kernels, Loan, Loans};
use super::memory::{self, Frame, Pictures};
use super::names::{self, MANAGER_LOG, STATE_ARGUMENT, WINDOW_NAMES};
use super::paths::Paths;
use super::renderers::{textures_on, Renderers};
use super::tasks::{self, App, Tasks, GUEST};
use crate::channels::{self, Caller};
use crate::looking::{Counted, Looking};

/// How long the frames are quiet before the window code calls them so. Nothing here waits for it.
const QUIET: Duration = Duration::from_secs(5);

/// The key that gives a drag up, as evdev numbers it.
const ESCAPE: u32 = 1;

/// What the user's clipboard holds that a guest can paste. Only what it is: each format is read
/// when a guest pastes it.
#[derive(Debug, Default)]
struct Holds {
    formats: Vec<HostFormat>,
    files: Vec<PathBuf>,
}

impl Holds {
    fn of(clipboard: &UserClipboard, formats: Vec<HostFormat>) -> Holds {
        let files = if formats.contains(&HostFormat::Files) {
            clipboard.files()
        } else {
            Vec::new()
        };
        Holds { formats, files }
    }

    /// The names the guests know it by.
    fn names(&self) -> Vec<String> {
        (self.formats.iter())
            .filter(|format| **format != HostFormat::Files || !self.files.is_empty())
            .flat_map(|format| format.names())
            .map(|name| (*name).to_owned())
            .collect()
    }
}

/// What a program that has an app's windows says of the drags over and out of them.
enum FromProgram {
    /// It connected, and is told what it asks for here.
    Came(dsx_protocol::queue::Sender<Body>),
    Said(Body),
    Gone,
}

/// A drag of a guest's app that left its windows: the desktop has the pointer.
struct Out {
    /// The connection of the program whose window it left.
    link: u32,
    /// The host's number of what is dragged.
    offer: u32,
}

enum Event {
    /// The service handed a connection over, or will hand none over any more.
    Handed,
    /// An app that draws with the GPU connected, or its kernel for it; and one may be gone.
    Graphics(GraphicsStreamKind, OwnedHandle, String),
    GraphicsEnded,
    ServiceGone,
    /// The first window of a kernel's distributions opened, or the last one is gone.
    Open(String, bool),
    Guest(GuestEvent),
    Lent(u32, Loan),
    /// The window manager's list of windows changed.
    Listed,
    Requests(Vec<TaskRequest>),
    Input(InputEvent),
    Monitors(Monitors),
    /// The user copied something, or what a guest held is gone and this is there again.
    Copied(Holds),
    Drags(u32, FromProgram),
    Drawn {
        display: u32,
        frame: u64,
        shown: bool,
    },
}

/// The way to the thread that decides.
#[derive(Clone)]
struct Door(mpsc::Sender<Event>);

impl Door {
    fn tell(&self, event: Event) {
        // Nobody hears it once the program ends.
        let _ = self.0.send(event);
    }
}

/// The way of the guests' threads in, which share it.
struct Ear(Mutex<Door>);

impl Hears for Ear {
    fn hear(&self, event: GuestEvent) {
        let door = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        door.tell(Event::Guest(event));
    }
}

/// Starts each app's window program.
struct Launcher {
    program: PathBuf,
    state: PathBuf,
}

impl HostLauncher<App> for Launcher {
    fn start(&mut self, package: &str, _app: Option<&App>) -> Result<(), String> {
        let mut start = Background::new(&self.program);
        start.args = vec![
            STATE_ARGUMENT.to_owned(),
            self.state.to_string_lossy().into_owned(),
            PACKAGE_ARGUMENT.to_owned(),
            package.to_owned(),
        ];
        spawn(&start)
            .map(drop)
            .map_err(|why| format!("{}: {why}", self.program.display()))
    }

    fn start_showing(&mut self, package: &str, app: Option<&App>) -> Result<ProgramIcon, String> {
        // The program is the same for every app: it is told the app's name and icon.
        self.start(package, app).map(|()| ProgramIcon::Older)
    }

    // The program's file is every app's, so nothing waits for its end.
    fn ended(&mut self, _package: &str, _app: Option<&App>) {}
    fn exited(&mut self, _package: &str) {}
}

/// One distribution's compositor.
struct Peer {
    guest: Guest,
    pictures: Pictures<Loan>,
    _loans: Option<Loans>,
}

/// The thread that draws one window's frames, which waits for the window's own program: another
/// app's window waits for none of it.
type Drawer = mpsc::Sender<(Frame<Loan>, u32)>;

struct Manager {
    door: Door,
    link: String,
    kernels: Arc<Kernels>,
    events: mpsc::Sender<ManagerEventOf<App>>,
    router: Arc<FrameRouter<RemoteWindow>>,
    listing: Arc<Mutex<Vec<i32>>>,
    tasks: Tasks,
    peers: HashMap<u32, Peer>,
    drawers: HashMap<u32, Drawer>,
    renderers: Renderers,
    clips: Clips,
    gives: Gives,
    clipboard: Option<ClipboardWindow>,
    /// Counts what was copied, so that a clip that is still on its way does not replace a newer.
    copied: Arc<AtomicU32>,
    /// Held by whoever changes the clipboard, from the look at that count on.
    copying: Arc<Mutex<()>>,
    paths: Paths,
    drag: Option<Drag>,
    /// The programs that said something of a drag.
    programs_of_drags: HashMap<u32, dsx_protocol::queue::Sender<Body>>,
    /// Where the drag is over a window: the program that has it, and its number of the drag.
    dragged_at: Option<(u32, u32)>,
    /// What another program of the desktop drags.
    content: Option<Arc<Content>>,
    out: Option<Out>,
    /// A press left this window, and its program waits to hear whether an app drags.
    asks_drag: Option<(u32, i32)>,
    /// The window a button is down in, and how each window's pointer looks.
    pressed: Option<i32>,
    looks: HashMap<i32, PointerLook>,
    /// The windows whose program is noted ([`set_program`]).
    programs: HashSet<i32>,
    /// The connections that were handed over and have not said who they are.
    waiting: usize,
    /// One was handed over since the start.
    came: bool,
    service_gone: bool,
    /// The way to the service, which is told whether a window is open.
    service: Box<dyn FrameSender>,
}

/// Runs the window manager of the state `state`, whose service hands connections over at `from`,
/// until nothing is left to show.
pub fn run(state: &Path, from: &str) -> Result<(), String> {
    use_log_names(&MANAGER_LOG);
    if let Err(why) = scheduling::raise_this_process() {
        eprintln!("dsl-wm: {why}");
    }
    // Places on the desktop are its pixels.
    // SAFETY: takes no pointers, and is this thread's own.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let hosts = channels::bind(&names::hosts(state), Carries::Frames, Caller::User)?;
    let input = channels::bind(&names::input(state), Carries::Frames, Caller::User)?;
    let drags = channels::bind(&names::drags(state), Carries::Frames, Caller::User)?;
    let program = std::env::current_exe().map_err(|why| why.to_string())?;
    // Last of what may fail: from here on the service counts on this program.
    let mut service = connect(from).map_err(|why| format!("the service is not there: {why}"))?;
    let leave = (service.closer()).map_err(|why| format!("the service cannot be left: {why}"))?;
    let to_service = (service.try_clone_sender()).ok_or("the service cannot be told anything")?;

    let (to, events) = mpsc::channel();
    let door = Door(to);
    let stop = Stop::new();
    let kernels = Arc::<Kernels>::default();
    let listing = Arc::<Mutex<Vec<i32>>>::default();
    let listed = Arc::<Bells>::default();
    let bell = Bell::new();
    listed.add(bell.clone());
    let drawn = DrawnFrames::default();
    let StartedManager {
        events: to_windows,
        requests,
        router,
        threads: windows,
        ..
    } = start_manager::<App>(ManagerStart {
        frames: Some(ManagerFrames {
            // The renderers come and go with the apps that draw with the GPU, and have a way to the
            // windows of their own.
            present: Arc::new(|_| Ok(())),
            luid: Arc::new(textures_on),
            forget: Box::new(|_| {}),
            generation: Box::new(|| 0),
            on_device_change: Box::new(|_| {}),
        }),
        lazy_devices: true,
        quiet: QUIET,
        launcher: Box::new(Launcher {
            program: program.with_file_name(names::APP_WINDOW),
            state: state.to_owned(),
        }),
        listener: Box::new(hosts),
        stop: stop.clone(),
        logger: None,
        listing: Arc::clone(&listing),
        listed,
        gpu_resets_seen: Arc::default(),
        sized: None,
        shown: Box::new(|_| {}),
        looks: HostsLooks {
            build: "dsl-wm",
            names: &WINDOW_NAMES,
            model: &GUEST.display,
        },
        names: &WINDOW_NAMES,
        places: None,
        open_app_page: |_| Err("DSL has no page for an app".to_owned()),
        trim_wake: Arc::default(),
        fronts: None,
        media_pressed: None,
        recover: None,
        drawn: drawn.clone(),
    });

    let mut manager = Manager {
        door: door.clone(),
        link: channels::link(state, WINDOWS_LINK),
        kernels: Arc::clone(&kernels),
        events: to_windows,
        renderers: Renderers::new(state, &router, {
            let door = Mutex::new(door.clone());
            Arc::new(move || {
                let door = door.lock().unwrap_or_else(PoisonError::into_inner);
                door.tell(Event::GraphicsEnded);
            })
        }),
        router,
        listing,
        tasks: Tasks::default(),
        peers: HashMap::new(),
        drawers: HashMap::new(),
        clips: Clips::reaching(Paths::new(state)),
        gives: Gives::default(),
        clipboard: None,
        copied: Arc::default(),
        copying: Arc::default(),
        paths: Paths::new(state),
        drag: None,
        programs_of_drags: HashMap::new(),
        dragged_at: None,
        content: None,
        out: None,
        asks_drag: None,
        pressed: None,
        looks: HashMap::new(),
        programs: HashSet::new(),
        waiting: 0,
        came: false,
        service_gone: false,
        service: to_service,
    };
    // There is no guest yet, and no settings of the windows but the window manager's own.
    manager.tell_windows(ManagerEventOf::<App>::Sync(Vec::new()));
    manager.tell_windows(ManagerEventOf::<App>::AppWindows(AppWindows::default()));
    // It says how high its title bar is with this, before any window opens. A first window would open
    // without the title bar otherwise, and change its size twice once the app has drawn.
    manager.tell_windows(ManagerEventOf::<App>::MonitorsChanged);

    let mut threads = Threads(windows);
    threads.start("dsl-wm-listed", {
        let (door, stop) = (door.clone(), stop.clone());
        move || {
            let _ends = stop.close_on_stop(bell.closer());
            let mut seen = 0;
            while bell.wait(&mut seen) {
                door.tell(Event::Listed);
            }
        }
    })?;
    threads.start("dsl-wm-requests", {
        let door = door.clone();
        move || {
            let mut queue = ResizeQueue::new(drawn).woken_through(&requests);
            while let Some(incoming) = next_batch(&requests, queue.patience_left(Instant::now())) {
                let go = queue.step(incoming, Instant::now());
                if !go.is_empty() {
                    door.tell(Event::Requests(go));
                }
            }
        }
    })?;
    threads.start("dsl-wm-input", {
        let (door, stop) = (door.clone(), stop.clone());
        move || serve_input(input, &stop, &door)
    })?;
    threads.start("dsl-wm-drags", {
        let (door, stop) = (door.clone(), stop.clone());
        move || serve_drags(drags, &stop, &door)
    })?;
    let desktop = Desktop::follow(&door, &mut threads)?;
    manager.follow_clipboard();

    let (hand, handed) = dsx_protocol::queue::channel();
    threads.start("dsl-wm-guests", {
        let (door, stop) = (door.clone(), stop.clone());
        move || {
            let opens = Mutex::new(door.clone());
            let looking = Looking::telling(move |kernel, open| {
                let door = opens.lock().unwrap_or_else(PoisonError::into_inner);
                door.tell(Event::Open(kernel.to_owned(), open));
            });
            let hears: Arc<dyn Hears> = Arc::new(Counted {
                looking: Arc::new(looking),
                shows: Ear(Mutex::new(door)),
            });
            guests::serve(&mut Handed::new(handed), &stop, &hears);
        }
    })?;
    threads.start("dsl-wm-service", move || {
        while let Ok(frame) = service.recv(None) {
            // SAFETY: the service made the handles in this process for this alone.
            let Some(Taken {
                what,
                pipe,
                process,
                kernel,
            }) = (unsafe { taken(&frame) })
            else {
                eprintln!("dsl-wm: the service handed over no connection");
                continue;
            };
            match what {
                Calls::Windows => {
                    kernels.add(process);
                    door.tell(Event::Handed);
                    let _ = hand.send(pipe);
                }
                Calls::Graphics(kind) => door.tell(Event::Graphics(kind, pipe, kernel)),
            }
        }
        door.tell(Event::ServiceGone);
    })?;

    while !manager.is_done() {
        match events.recv() {
            Ok(event) => manager.hear(event),
            Err(_) => break,
        }
    }
    // Before anything else: the service starts another for a connection that comes from here on.
    leave.close();
    stop.stop();
    drop(desktop);
    drop(manager);
    for thread in threads.0 {
        let _ = thread.join();
    }
    Ok(())
}

/// The threads this program waits for at its end.
struct Threads(Vec<JoinHandle<()>>);

impl Threads {
    fn start(&mut self, name: &str, work: impl FnOnce() + Send + 'static) -> Result<(), String> {
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(work)
            .map_err(|why| format!("{name}: {why}"))?;
        self.0.push(thread);
        Ok(())
    }
}

/// Runs `work` on a thread nobody waits for. False, and said, when there is no more room for one.
fn aside(name: &str, work: impl FnOnce() + Send + 'static) -> bool {
    let started = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work);
    if let Err(why) = &started {
        eprintln!("dsl-wm: {name}: {why}");
    }
    started.is_ok()
}

/// Takes what the user does in the windows from the apps' window programs.
fn serve_input(mut listener: LinkListener, stop: &Stop, door: &Door) {
    let ended = accept_until_stopped(
        &mut listener,
        stop,
        |why| eprintln!("dsl-wm: a window's input does not come: {why}"),
        |mut connection, hold| {
            let (door, stop) = (door.clone(), stop.clone());
            aside("dsl-wm-input", move || {
                let _hold = hold;
                let Ok(closer) = connection.closer() else {
                    return;
                };
                let _closing = stop.close_on_stop(closer);
                scheduling::raise_this_thread();
                while let Ok(frame) = connection.recv(None) {
                    match input_link::decode(&frame) {
                        Ok(event) => door.tell(Event::Input(event)),
                        Err(why) => eprintln!("dsl-wm: a window's input is not clear: {why}"),
                    }
                }
            });
        },
    );
    if let Err(why) = ended {
        eprintln!("dsl-wm: no more input is taken: {why}");
    }
}

/// Hears of the drags over the windows and out of them from the apps' window programs.
fn serve_drags(mut listener: LinkListener, stop: &Stop, door: &Door) {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let ended = accept_until_stopped(
        &mut listener,
        stop,
        |why| eprintln!("dsl-wm: nothing is heard of a drag: {why}"),
        |mut connection, hold| {
            let (door, stop) = (door.clone(), stop.clone());
            aside("dsl-wm-drags", move || {
                let _hold = hold;
                let (Some(mut sender), Ok(closer)) =
                    (connection.try_clone_sender(), connection.closer())
                else {
                    return;
                };
                let _closing = stop.close_on_stop(closer.clone());
                let (link, queued) = dsx_protocol::queue::channel::<Body>();
                // A program that takes nothing holds up nobody but this.
                let writes = aside("dsl-wm-drags-tell", move || {
                    while let Ok(body) = queued.recv() {
                        if sender.send(&encode(body)).is_err() {
                            break;
                        }
                    }
                    closer.close();
                });
                if !writes {
                    return;
                }
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                door.tell(Event::Drags(id, FromProgram::Came(link)));
                while let Ok(frame) = connection.recv(None) {
                    match decode(&frame) {
                        Ok(body) => door.tell(Event::Drags(id, FromProgram::Said(body))),
                        Err(why) => {
                            eprintln!("dsl-wm: a drag is not understood: {why}");
                            break;
                        }
                    }
                }
                door.tell(Event::Drags(id, FromProgram::Gone));
            });
        },
    );
    if let Err(why) = ended {
        eprintln!("dsl-wm: no more drags are heard of: {why}");
    }
}

thread_local! {
    /// The way of the hidden windows' thread in.
    static HEARING: std::cell::RefCell<Option<Door>> = const { std::cell::RefCell::new(None) };
}

fn say_monitors() {
    HEARING.with(|door| {
        if let Some(door) = &*door.borrow() {
            // The guests place their menus: this host says where every window is.
            let told = tasks::told_monitors(&desktop_screens(), false);
            door.tell(Event::Monitors(told));
        }
    });
}

fn heard(message: u32, wparam: WPARAM) {
    if monitors_may_have_changed(message, wparam) {
        monitors_changed();
        say_monitors();
    }
}

/// The hidden windows that hear of the monitors. Another program finds this one by them, to pass
/// it the right to bring a window to the front.
struct Desktop(u32);

impl Desktop {
    fn follow(door: &Door, threads: &mut Threads) -> Result<Desktop, String> {
        let door = door.clone();
        let (ready, is_ready) = mpsc::channel();
        threads.start("dsl-wm-desktop", move || {
            HEARING.with(|hearing| *hearing.borrow_mut() = Some(door));
            let mut windows = MonitorWindows::open(WINDOW_NAMES.window_manager_class, heard);
            // As they are now: a change before the windows were there was heard by none.
            say_monitors();
            // The windows made this thread's queue, which a message to the thread needs.
            // SAFETY: takes nothing.
            let _ = ready.send((unsafe { GetCurrentThreadId() }, windows.is_some()));
            if windows.is_none() {
                return;
            }
            // SAFETY: plain data, for which zero is the start.
            let mut message: MSG = unsafe { std::mem::zeroed() };
            // SAFETY: this thread's own messages, into the local.
            while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                // SAFETY: a message that just came.
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                if let Some(windows) = &mut windows {
                    windows.follow_monitors();
                }
            }
        })?;
        match is_ready.recv() {
            Ok((thread, true)) => Ok(Desktop(thread)),
            _ => Err("no window hears of the monitors".to_owned()),
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: takes no pointers. The thread has a queue, as it has windows.
        unsafe { PostThreadMessageW(self.0, WM_QUIT, 0, 0) };
    }
}

/// Notes which program the window `number` is of ([`names::program_property`]), or that it is gone.
fn set_program(number: i32, mark: Option<isize>) {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let class = wide(WINDOW_NAMES.window_manager_class);
    let property = wide(&names::program_property(number));
    let mut window = std::ptr::null_mut();
    loop {
        let mut process = 0;
        // SAFETY: the names live through the calls, which write the local at the most. A window that is gone
        // fails them.
        unsafe {
            window = FindWindowExW(
                std::ptr::null_mut(),
                window,
                class.as_ptr(),
                std::ptr::null(),
            );
            if window.is_null() {
                return;
            }
            GetWindowThreadProcessId(window, &mut process);
            if process != std::process::id() {
                continue;
            }
            match mark {
                Some(mark) => {
                    SetPropW(window, property.as_ptr(), mark as *mut _);
                }
                None => {
                    RemovePropW(window, property.as_ptr());
                }
            }
        }
        return;
    }
}

/// The window of a guest's app under the pointer, and the place in it.
fn under_pointer() -> Option<(i32, (i32, i32))> {
    let property: Vec<u16> = (WINDOW_NAMES.task_property.encode_utf16())
        .chain(std::iter::once(0))
        .collect();
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: writes the local, and asks about windows that may be gone meanwhile, which fails.
    unsafe {
        if GetCursorPos(&mut at) == 0 {
            return None;
        }
        let mut window = WindowFromPoint(at);
        // A window that carries no number stands for the one it belongs to.
        while !window.is_null() {
            let number = GetPropW(window, property.as_ptr()) as isize;
            if number > 0 {
                let known = ScreenToClient(window, &mut at) != 0;
                return known.then_some(((number - 1) as i32, (at.x, at.y)));
            }
            window = GetWindow(window, GW_OWNER);
        }
    }
    None
}

/// Draws the frames of `display` until its window is gone.
fn draw(
    display: u32,
    frames: mpsc::Receiver<(Frame<Loan>, u32)>,
    router: &FrameRouter<RemoteWindow>,
    door: &Door,
) {
    scheduling::raise_this_thread();
    for (frame, band) in frames {
        let layers = frame.layers(band);
        let (width, height) = frame.size;
        let whole = MemoryFrame {
            size: (width, height.saturating_add(band)),
            background: 0,
            layers: &layers,
            changed: frame.changed(band),
        };
        // SAFETY: the pages of every layer stay readable while `frame` is there.
        let shown = unsafe { router.draw(display, &whole) };
        let number = frame.number;
        // The app may have its buffers back from here on.
        drop(layers);
        drop(frame);
        door.tell(Event::Drawn {
            display,
            frame: number,
            shown,
        });
    }
}

/// All that `content` gives, unless it is more than crosses.
fn whole(content: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    // One byte more than may cross, which says that it is too long.
    (content.take(MOST_BYTES as u64 + 1).read_to_end(&mut bytes)).map_err(|why| why.to_string())?;
    if bytes.len() > MOST_BYTES {
        return Err("it is too long".to_owned());
    }
    Ok(bytes)
}

/// What an app's offer is to the desktop's programs: the format whose content goes on the clipboard
/// at once, so that it stays when the app closes, and those that are made when they are pasted.
/// Files are there by their paths, and need neither.
fn split(offered: &[String], has_files: bool) -> (Option<HostFormat>, Vec<HostFormat>) {
    let mut formats = HostFormat::ALL.to_vec();
    formats.retain(|format| *format != HostFormat::Files && format.offered(offered).is_some());
    let now = [HostFormat::Text, HostFormat::Picture].into_iter();
    let now = now
        .filter(|_| !has_files)
        .find(|format| formats.contains(format));
    formats.retain(|format| Some(*format) != now);
    (now, formats)
}

impl Manager {
    /// Whether nothing is left to show, and nothing may come.
    fn is_done(&self) -> bool {
        let ended = self.peers.is_empty() && self.waiting == 0;
        let used = !self.shown().is_empty() || self.renderers.are_used();
        ended && (self.came || self.service_gone) && !used
    }

    /// The windows that are open.
    fn shown(&self) -> Vec<i32> {
        let listing = self.listing.lock();
        listing.unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn tell_windows(&self, event: ManagerEventOf<App>) {
        // It ends only with this program.
        let _ = self.events.send(event);
    }

    fn follow_clipboard(&mut self) {
        match ClipboardWindow::open_formats("DslClipboard", "dsl-wm-clipboard") {
            Ok((window, changes)) => {
                let clipboard = window.clipboard();
                self.clipboard = Some(window);
                let door = self.door.clone();
                aside("dsl-wm-copied", move || {
                    while let Ok(formats) = changes.recv() {
                        door.tell(Event::Copied(Holds::of(&clipboard, formats)));
                    }
                });
                self.look_at_clipboard();
            }
            Err(why) => eprintln!("dsl-wm: nothing is copied to or from the apps: {why}"),
        }
    }

    /// Finds out what the user's clipboard holds, on a thread of its own, as another program may
    /// take its time over what it copied.
    fn look_at_clipboard(&self) {
        let Some(window) = &self.clipboard else {
            return;
        };
        let (clipboard, door) = (window.clipboard(), self.door.clone());
        let (copied, copying) = (Arc::clone(&self.copied), Arc::clone(&self.copying));
        let now = copied.load(Ordering::Relaxed);
        aside("dsl-wm-clip-look", move || {
            let _turn = copying.lock().unwrap_or_else(PoisonError::into_inner);
            if copied.load(Ordering::Relaxed) != now {
                return;
            }
            // Of what a guest copied only that stays which the clipboard has already.
            if let Err(why) = clipboard.end_offer() {
                eprintln!("dsl-wm: what was copied before stays on the clipboard: {why}");
            }
            let there = Holds::of(&clipboard, clipboard.formats());
            if copied.load(Ordering::Relaxed) == now {
                door.tell(Event::Copied(there));
            }
        });
    }

    fn hear(&mut self, event: Event) {
        match event {
            Event::Handed => {
                self.came = true;
                self.waiting += 1;
            }
            Event::Graphics(kind, pipe, kernel) => {
                self.came = true;
                if let Err(why) = self.renderers.stream_came(&kernel, kind, pipe) {
                    eprintln!("dsl-wm: an app of {kernel} does not draw with the GPU: {why}");
                }
                self.follow_windows();
            }
            // Whether that was the last one is looked at after each of these.
            Event::GraphicsEnded => {}
            Event::ServiceGone => {
                // The kernels end with the service, and every distribution on them.
                self.service_gone = true;
                for peer in self.peers.values() {
                    peer.guest.close();
                }
            }
            Event::Open(kernel, is_open) => {
                // A service that is gone has no guest left to keep.
                let _ = self.service.send(&windows_open(&kernel, is_open));
            }
            Event::Guest(GuestEvent::Refused) => self.waiting = self.waiting.saturating_sub(1),
            Event::Guest(GuestEvent::Up(guest)) => {
                self.waiting = self.waiting.saturating_sub(1);
                self.guest_up(guest);
            }
            Event::Guest(GuestEvent::Said(guest, body)) => self.said(guest, body),
            Event::Guest(GuestEvent::Gone(guest)) => self.guest_gone(guest),
            Event::Lent(guest, loan) => self.pictures(guest, |pictures| pictures.arrived(loan)),
            Event::Listed => {
                let done = self.tasks.listed(&self.shown());
                self.carry_out(done);
            }
            Event::Requests(requests) => {
                let done = self.tasks.requests(requests, Instant::now());
                self.carry_out(done);
            }
            Event::Input(event) => self.input(event),
            Event::Monitors(monitors) => {
                let done = self.tasks.monitors(monitors);
                self.carry_out(done);
            }
            Event::Copied(there) => {
                self.copied.fetch_add(1, Ordering::Relaxed);
                (self.clips).host_offers(ClipKind::Clipboard, there.names(), there.files);
            }
            Event::Drags(link, FromProgram::Came(program)) => {
                self.programs_of_drags.insert(link, program);
            }
            Event::Drags(link, FromProgram::Said(body)) => self.dragged(link, body),
            Event::Drags(link, FromProgram::Gone) => {
                self.programs_of_drags.remove(&link);
                self.asks_drag = self.asks_drag.filter(|(asks, _)| *asks != link);
                if self.out.as_ref().is_some_and(|out| out.link == link) {
                    self.out_ended(DragAction::None);
                }
                if self.dragged_at.is_some_and(|(at, _)| at == link) {
                    self.drag_left();
                }
            }
            Event::Drawn {
                display,
                frame,
                shown,
            } => {
                if let Some(guest) = self.tasks.whose(display) {
                    self.pictures(guest, |pictures| pictures.drawn(display, frame, shown));
                }
            }
        }
    }

    fn guest_up(&mut self, guest: Guest) {
        if self.service_gone {
            guest.close();
        }
        let id = guest.id;
        let distribution = guest.distribution.clone();
        let loans = self.take_loans(&guest).map_err(|why| {
            eprintln!("dsl-wm: the windows of {distribution} stay empty: {why}");
        });
        self.clips.guest_up(guest.clone());
        let peer = Peer {
            guest,
            pictures: Pictures::default(),
            _loans: loans.ok(),
        };
        self.peers.insert(id, peer);
        let done = self.tasks.guest_up(id, &distribution, Instant::now());
        self.carry_out(done);
    }

    /// Listens for the pages the guest lends, and then tells it where.
    fn take_loans(&self, guest: &Guest) -> Result<Loans, String> {
        let mut key = [0u8; 16];
        getrandom::getrandom(&mut key).map_err(|why| why.to_string())?;
        let key = u128::from_ne_bytes(key);
        let (key_high, key_low) = ((key >> 64) as u64, key as u64);
        let (door, id) = (self.door.clone(), guest.id);
        let loans = Loans::listen(
            &self.link,
            (key_high, key_low),
            Arc::clone(&self.kernels),
            move |loan| door.tell(Event::Lent(id, loan)),
        )?;
        guest.tell(Body::MemoryLoans(MemoryLoans { key_high, key_low }));
        Ok(loans)
    }

    fn guest_gone(&mut self, guest: u32) {
        let done = self.tasks.guest_gone(guest);
        self.carry_out(done);
        self.peers.remove(&guest);
        self.gives.guest_gone(guest);
        if (self.clips.guest_gone(guest)).contains(&ClipKind::Clipboard) {
            self.look_at_clipboard();
        }
        if let Some(drag) = &mut self.drag {
            let told = drag.guest_gone(guest);
            self.drag_tells(told);
        }
    }

    fn tell(&self, guest: u32, body: Body) {
        if let Some(peer) = self.peers.get(&guest) {
            peer.guest.tell(body);
        }
    }

    fn said(&mut self, guest: u32, body: Body) {
        match body {
            Body::LentBuffer(told) => self.pictures(guest, |pictures| pictures.lent(told)),
            Body::LentBufferGone(gone) => self.pictures(guest, |pictures| pictures.gone(gone)),
            Body::MemoryFrame(frame) if self.tasks.whose(frame.display_id) == Some(guest) => {
                self.pictures(guest, |pictures| pictures.frame(frame));
            }
            Body::MemoryFrame(frame) => {
                // Its window is gone already.
                let taken = MemoryFrameTaken {
                    display_id: frame.display_id,
                    frame: frame.frame,
                };
                self.tell(guest, Body::MemoryFrameTaken(taken));
            }
            Body::ClipOffer(offer) => self.guest_copies(guest, offer),
            Body::ClipRead(read) => self.guest_pastes(guest, read),
            Body::ClipData(data) => self.clips.guest_gives(guest, data),
            Body::DragStep(DragStep { offer_id, step }) => {
                if let Some((drag, step)) = self.drag.as_mut().zip(step) {
                    if let (Step::Accepts(action), true) = (step, drag.is_at(guest, offer_id)) {
                        self.tell_window(Step::Accepts(action));
                        return;
                    }
                    let told = drag.said(guest, offer_id, &step);
                    self.drag_tells(told);
                }
            }
            Body::WindowUpdated(told) => {
                let id = told.window.as_ref().map(|window| window.task_id);
                let program = told.process_id;
                let done = self.tasks.said(guest, Body::WindowUpdated(told));
                self.carry_out(done.unwrap_or_default());
                self.mark_program(guest, id, program);
            }
            body => match self.tasks.said(guest, body) {
                Some(done) => self.carry_out(done),
                None => eprintln!("dsl-wm: a distribution said something that is not for a host"),
            },
        }
    }

    /// Says on this program's own window which program a guest's window is of, for a notice about it.
    fn mark_program(&mut self, guest: u32, id: Option<i32>, program: u32) {
        let number = id.and_then(|id| self.tasks.number(guest, id));
        let (Some(number), Some(peer)) = (number, self.peers.get(&guest)) else {
            return;
        };
        if program != 0 && self.programs.insert(number) {
            let mark = names::program_mark(&peer.guest.distribution, program);
            set_program(number, Some(mark));
        }
    }

    fn carry_out(&mut self, done: Vec<tasks::Do>) {
        let changed = !done.is_empty();
        for one in done {
            match one {
                tasks::Do::Change(change) => {
                    self.tell_windows(ManagerEventOf::<App>::Task(Box::new(change)));
                }
                tasks::Do::Word(number, word) => {
                    if let WindowWord::Pointer(look) = &word {
                        self.looks.insert(number, look.clone());
                    }
                    self.word(number, word);
                }
                // Never here: the guests place their menus.
                tasks::Do::Place(..) => {}
                tasks::Do::Tell(guest, body) => self.tell(guest, body),
                tasks::Do::Opened(display) => self.opened(display),
                tasks::Do::Ended(display) => {
                    self.renderers.forget(display);
                    self.drawers.remove(&display);
                    self.looks.remove(&(display as i32));
                    if self.programs.remove(&(display as i32)) {
                        set_program(display as i32, None);
                    }
                    for peer in self.peers.values_mut() {
                        peer.pictures.close(display);
                    }
                }
            }
        }
        if changed {
            self.follow_windows();
        }
    }

    /// The renderers know which windows there are, and how high the title bars are over them.
    fn follow_windows(&self) {
        self.renderers.windows(self.tasks.renderer_displays());
    }

    fn word(&self, task_id: i32, word: WindowWord) {
        self.tell_windows(ManagerEventOf::<App>::Word { task_id, word });
    }

    fn opened(&mut self, display: u32) {
        let Some(guest) = self.tasks.whose(display) else {
            return;
        };
        let (drawer, frames) = mpsc::channel();
        let (router, door) = (Arc::clone(&self.router), self.door.clone());
        if aside("dsl-wm-draw", move || draw(display, frames, &router, &door)) {
            self.drawers.insert(display, drawer);
            self.pictures(guest, |pictures| pictures.open(display));
        }
    }

    /// Changes the pictures of `guest`, and does what comes of it.
    fn pictures(
        &mut self,
        guest: u32,
        change: impl FnOnce(&mut Pictures<Loan>) -> Vec<memory::Do<Loan>>,
    ) {
        let Some(peer) = self.peers.get_mut(&guest) else {
            return;
        };
        for one in change(&mut peer.pictures) {
            match one {
                memory::Do::Taken(image) => {
                    (peer.guest).tell(Body::LentBufferTaken(LentBufferTaken { image }));
                }
                memory::Do::Read { display, frame } => {
                    let taken = MemoryFrameTaken {
                        display_id: display,
                        frame,
                    };
                    peer.guest.tell(Body::MemoryFrameTaken(taken));
                }
                memory::Do::Draw(frame) => {
                    let window = self.tasks.place(frame.display as i32);
                    let band = window.map_or(0, |(_, _, band)| band);
                    if let Some(drawer) = self.drawers.get(&frame.display) {
                        let _ = drawer.send((frame, band));
                    }
                }
                memory::Do::Say(what) => {
                    eprintln!("dsl-wm: {}: {what}", peer.guest.distribution);
                }
            }
        }
    }

    fn input(&mut self, event: InputEvent) {
        if let InputEvent::Pointer(pointer) = &event {
            match pointer.action {
                PointerAction::Down => self.pressed = Some(pointer.task_id),
                // The desktop took the pointer for the app's own drag, which goes on.
                PointerAction::Cancel if self.out.is_some() => return,
                PointerAction::Up | PointerAction::Cancel => {
                    self.pressed = None;
                    self.answer_ask(None);
                }
                _ => {}
            }
        }
        if self.drags(&event) {
            return;
        }
        let done = self.tasks.input(event);
        self.carry_out(done);
    }

    /// The drag has the pointer, and the key that ends it. True when `event` was for it.
    fn drags(&mut self, event: &InputEvent) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };
        if self.out.is_some() || self.content.is_some() {
            // It is the desktop's, which says where it is.
            return matches!(event, InputEvent::Pointer(_));
        }
        let told = match event {
            InputEvent::Pointer(pointer) => match pointer.action {
                PointerAction::Up => drag.let_go(),
                PointerAction::Cancel => drag.cancelled(),
                PointerAction::Move | PointerAction::HoverMove => {
                    let place = under_pointer().and_then(|(number, (x, y))| {
                        let (guest, id, band) = self.tasks.place(number)?;
                        Some::<Place>((guest, id, (x as f32, y as f32 - band as f32)))
                    });
                    let clips = &self.clips;
                    drag.moved(place, |guest| clips.show(ClipKind::Drag, guest))
                }
                _ => Vec::new(),
            },
            InputEvent::Seat(SeatInput::Key {
                code: ESCAPE,
                down: true,
                ..
            }) => drag.cancelled(),
            _ => return false,
        };
        self.drag_tells(told);
        true
    }

    fn drag_tells(&mut self, told: Vec<Told>) {
        for (guest, offer_id, step) in told {
            let step = Some(step);
            self.tell(guest, Body::DragStep(DragStep { offer_id, step }));
        }
        if self.drag.as_ref().is_some_and(Drag::is_over) {
            self.drag = None;
            self.end_content();
            // Each window's pointer looks as its app last said.
            for number in self.shown() {
                let look = self.looks.get(&number).cloned().unwrap_or_default();
                self.word(number, WindowWord::Pointer(look));
            }
        }
    }

    /// An app of `guest` holds something to paste, or began a drag.
    fn guest_copies(&mut self, guest: u32, offer: ClipOffer) {
        match self.clips.guest_offers(guest, offer) {
            clips::Do::Offer(ClipKind::Clipboard, number, offer) => {
                let now = self.copied.fetch_add(1, Ordering::Relaxed) + 1;
                self.put_on_clipboard(guest, number, &offer, now);
            }
            clips::Do::Offer(ClipKind::Drag, _, offer) => {
                let Some(holder) = self.clips.holder(ClipKind::Drag) else {
                    return;
                };
                if let Some(before) = &mut self.drag {
                    let told = before.cancelled();
                    self.drag_tells(told);
                }
                self.end_content();
                let from = (self.pressed).filter(|number| {
                    (self.tasks.place(*number)).is_some_and(|(of, _, _)| of == guest)
                });
                let drag = self.drag.insert(Drag::begun(holder));
                let Some(from) = from else {
                    // The user let go before the app knew that it is a drag.
                    let told = drag.cancelled();
                    return self.drag_tells(told);
                };
                if let Some(picture) = offer.icon.and_then(tasks::picture_of) {
                    let look = PointerLook::Image(picture.into());
                    self.word(from, WindowWord::Pointer(look));
                }
                // The press may have left the window before the app knew that it is a drag.
                self.answer_ask(Some(from));
            }
            clips::Do::Clear(ClipKind::Clipboard) => self.look_at_clipboard(),
            clips::Do::Clear(ClipKind::Drag) => {
                if let Some(drag) = &mut self.drag {
                    let told = drag.cancelled();
                    self.drag_tells(told);
                }
            }
            // The primary selection is the guests' own.
            _ => {}
        }
    }

    /// Puts what a guest's app copied on the user's clipboard, unless something else was copied
    /// by then.
    fn put_on_clipboard(&mut self, guest: u32, number: u32, offer: &Offer, now: u32) {
        let Some(window) = &self.clipboard else {
            return;
        };
        let clipboard = window.clipboard();
        let files = self.on_host(guest, offer);
        let (first, later) = split(&offer.mime_types, !files.is_empty());
        if files.is_empty() && first.is_none() && later.is_empty() {
            return;
        }
        let mut reader = |format: HostFormat| {
            let name = format.offered(&offer.mime_types)?;
            let asked = What::MimeType(name.to_owned());
            (self.clips).host_reads(ClipKind::Clipboard, number, asked)
        };
        let first = first.and_then(|format| Some((format, reader(format)?)));
        // One for each form a program may ask for it in.
        let readers: Vec<(HostFormat, ClipReader)> = (later.iter())
            .flat_map(|format| given_as(*format).into_iter().map(|_| *format))
            .filter_map(|format| Some((format, reader(format)?.within(PATIENCE))))
            .collect();
        let (copied, copying) = (Arc::clone(&self.copied), Arc::clone(&self.copying));
        aside("dsl-wm-clip-take", move || {
            let mut there = Vec::new();
            if !files.is_empty() {
                there.push((HostFormat::Files, files_to_windows(&files)));
            }
            let read = first.map(|(format, content)| Ok((format, whole(content)?)));
            let put = read.transpose().and_then(|first| {
                there.extend(first);
                let _turn = copying.lock().unwrap_or_else(PoisonError::into_inner);
                if copied.load(Ordering::Relaxed) != now {
                    return Ok(());
                }
                let readers = Mutex::new(readers);
                let render = move |format: HostFormat| {
                    let mut readers = readers.lock().unwrap_or_else(PoisonError::into_inner);
                    let at = readers.iter().position(|(of, _)| *of == format)?;
                    let (_, reader) = readers.swap_remove(at);
                    (whole(reader))
                        .map_err(|why| eprintln!("dsl-wm: nothing is pasted: {why}"))
                        .ok()
                };
                clipboard.offer(&there, &later, Box::new(render))
            });
            if let Err(why) = put {
                eprintln!("dsl-wm: what was copied in a distribution stays there: {why}");
            }
        });
    }

    /// Where the desktop's programs find the files of what an app of `guest` offers.
    fn on_host(&self, guest: u32, offer: &Offer) -> Vec<String> {
        let Some(peer) = self.peers.get(&guest) else {
            return Vec::new();
        };
        let files = (self.paths).on_host(&peer.guest.distribution, &offer.files);
        files.into_iter().flatten().collect()
    }

    fn guest_pastes(&mut self, guest: u32, read: ClipRead) {
        if self.gives.goes_on(guest, &read) {
            return;
        }
        let of_drag = read.kind == ClipKind::Drag as i32;
        let clips::Do::Read { guest, read, what } = self.clips.guest_reads(guest, read) else {
            return;
        };
        let Some(reader) = self.peers.get(&guest).map(|peer| peer.guest.clone()) else {
            return;
        };
        let name = match what {
            HostRead::File(path) => {
                return self.gives.start(reader, &read, move || clips::open(&path))
            }
            HostRead::Format(name) => name,
        };
        let content = self.content.clone().filter(|_| of_drag);
        let clipboard = self.clipboard.as_ref().map(ClipboardWindow::clipboard);
        self.gives.start(reader, &read, move || {
            let bytes = HostFormat::of(&name).and_then(|format| match (of_drag, content) {
                (true, content) => content?.read(format),
                (false, _) => clipboard?.read_as(format),
            });
            (bytes.map(Cursor::new)).ok_or_else(|| io::Error::other("it is not there any more"))
        });
    }

    fn tell_program(&self, link: u32, body: Body) {
        if let Some(program) = self.programs_of_drags.get(&link) {
            let _ = program.send(body);
        }
    }

    /// Tells the program whose window the drag is over.
    fn tell_window(&self, step: Step) {
        if let Some((link, offer_id)) = self.dragged_at {
            let step = Some(step);
            self.tell_program(link, Body::DragStep(DragStep { offer_id, step }));
        }
    }

    /// A program that has an app's windows says something of a drag.
    fn dragged(&mut self, link: u32, body: Body) {
        match body {
            // It asks whether an app drags out of its window.
            Body::DragStep(DragStep {
                offer_id: 0,
                step: Some(Step::Over(over)),
            }) => {
                self.asks_drag = Some((link, over.window_id));
                let drags = self.drag.is_some() && self.content.is_none() && self.out.is_none();
                if drags {
                    self.answer_ask(self.pressed);
                } else if self.pressed != Some(over.window_id) {
                    self.answer_ask(None);
                }
            }
            Body::DragStep(DragStep {
                offer_id: 0,
                step: Some(Step::Finished(action)),
            }) if self.out.as_ref().is_some_and(|out| out.link == link) => {
                self.out_ended(DragAction::try_from(action).unwrap_or_default());
            }
            Body::ClipRead(read) => self.program_reads(link, read),
            Body::ClipOffer(offer) => self.drag_came(link, offer),
            Body::DragStep(DragStep {
                offer_id,
                step: Some(step),
            }) if self.dragged_at == Some((link, offer_id)) => match step {
                Step::Over(over) => self.drag_over(&over),
                Step::Left(_) => self.drag_left(),
                Step::Dropped(_) => {
                    if let Some(content) = &self.content {
                        content.is_over();
                    }
                    let told = self.drag.as_mut().map(Drag::let_go).unwrap_or_default();
                    self.drag_tells(told);
                    // The program waits for this, so that what follows comes after it.
                    self.tell_window(Step::Dropped(true));
                    self.dragged_at = None;
                }
                Step::Accepts(_) | Step::Finished(_) => {}
            },
            Body::ClipData(data) if self.dragged_at.is_some_and(|(at, _)| at == link) => {
                if let Some(content) = &self.content {
                    content.add(&data);
                }
            }
            _ => {}
        }
    }

    /// Answers the program whose window a press left: an app drags out of `from`, or none does.
    fn answer_ask(&mut self, from: Option<i32>) {
        let Some((link, window)) = self.asks_drag.take() else {
            return;
        };
        let mut answer = ClipOffer {
            kind: ClipKind::Drag as i32,
            ..ClipOffer::default()
        };
        let holder = self.clips.holder(ClipKind::Drag);
        let held = (self.clips.held(ClipKind::Drag)).map(|(number, offer)| (number, offer.clone()));
        if let (true, Some((guest, _)), Some((number, offer))) =
            (from == Some(window), holder, held)
        {
            let file = |path| ClipFile {
                path,
                ..ClipFile::default()
            };
            answer.files = (self.on_host(guest, &offer).into_iter())
                .map(file)
                .collect();
            answer.mime_types = (HostFormat::ALL.into_iter())
                .filter(|format| *format != HostFormat::Files)
                .filter_map(|format| format.offered(&offer.mime_types))
                .map(str::to_owned)
                .collect();
            if !answer.files.is_empty() || !answer.mime_types.is_empty() {
                self.out = Some(Out {
                    link,
                    offer: number,
                });
            }
        }
        self.tell_program(link, Body::ClipOffer(answer));
        if self.out.is_some() {
            // The app it was over last hears that it left, wherever it goes from here.
            let told = self.drag.as_mut().map(|drag| drag.moved(None, |_| None));
            self.drag_tells(told.unwrap_or_default());
        }
    }

    /// Another program of the desktop wants a part of what an app drags.
    fn program_reads(&mut self, link: u32, read: ClipRead) {
        let request = read.request_id;
        let offer = (self.out.as_ref()).filter(|out| out.link == link);
        let reader = offer
            .map(|out| out.offer)
            .zip(read.what)
            .and_then(|(number, what)| (self.clips).host_reads(ClipKind::Drag, number, what));
        let Some(program) = self.programs_of_drags.get(&link).cloned() else {
            return;
        };
        aside("dsl-wm-drag-give", move || {
            let content = reader.and_then(|reader| whole(reader.within(PATIENCE)).ok());
            answer(request, content, |body| {
                let _ = program.send(body);
            });
        });
    }

    /// A drag came over a window of the program `link`.
    fn drag_came(&mut self, link: u32, offer: ClipOffer) {
        self.dragged_at = Some((link, offer.offer_id));
        if self.out.is_some() {
            // An app's own, which went around outside.
            return;
        }
        if let Some(before) = &mut self.drag {
            let told = before.cancelled();
            self.drag_tells(told);
        }
        let holds = Holds {
            formats: (HostFormat::ALL.into_iter())
                .filter(|format| format.offered(&offer.mime_types).is_some())
                .collect(),
            files: (offer.files.into_iter())
                .map(|file| PathBuf::from(file.path))
                .collect(),
        };
        let names = holds.names();
        if names.is_empty() {
            return;
        }
        self.clips.host_offers(ClipKind::Drag, names, holds.files);
        self.content = Some(Arc::default());
        self.drag = Some(Drag::begun(Drag::HOSTS).that_copies());
    }

    fn drag_over(&mut self, over: &DragOver) {
        let place = self
            .tasks
            .place(over.window_id)
            .map(|(guest, id, band)| (guest, id, (over.x, over.y - band as f32)));
        let Some(drag) = &mut self.drag else {
            return;
        };
        let clips = &self.clips;
        let told = drag.moved(place, |guest| clips.show(ClipKind::Drag, guest));
        // Over its own distribution the app and its compositor know what a drop does, and say so
        // to nobody.
        let at_home = drag.is_at_home();
        self.drag_tells(told);
        if at_home {
            self.tell_window(Step::Accepts(DragAction::Copy as i32));
        }
    }

    /// Nothing more comes of what another program dragged. Who reads what came goes on.
    fn end_content(&mut self) {
        if let Some(content) = self.content.take() {
            content.is_over();
        }
    }

    /// The drag is over no window of a guest any more.
    fn drag_left(&mut self) {
        self.dragged_at = None;
        let Some(drag) = &mut self.drag else {
            return;
        };
        if self.out.is_some() {
            let told = drag.moved(None, |_| None);
            return self.drag_tells(told);
        }
        // It goes on over other programs, so nobody hears of an end.
        let mut told = drag.cancelled();
        told.retain(|(_, _, step)| !matches!(step, Step::Finished(_)));
        self.drag_tells(told);
    }

    /// The drag that left an app's windows ended there, and this was done with it.
    fn out_ended(&mut self, action: DragAction) {
        self.out = None;
        self.pressed = None;
        let ended = self.drag.as_mut().map(|drag| drag.ended_at_host(action));
        self.drag_tells(ended.unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn l_fr5_text_is_there_at_once_and_its_looks_when_they_are_pasted() {
        use HostFormat::{Html, Picture, Rtf, Text};
        let offered = names(&["image/png", "text/html", "text/plain", "text/rtf", "x/own"]);
        let looks = vec![Html, Rtf, Picture];
        assert_eq!(split(&offered, false), (Some(Text), looks));
        assert_eq!(split(&offered[..1], false), (Some(Picture), Vec::new()));
        assert_eq!(split(&offered[1..2], false), (None, vec![Html]));
        assert_eq!(split(&offered[4..], false), (None, Vec::new()));
        // Of files their paths are there at once.
        let files = names(&["text/uri-list", "text/plain"]);
        assert_eq!(split(&files, true), (None, vec![Text]));
    }

    #[test]
    fn l_fr5_what_the_user_copied_has_every_name_an_app_looks_for() {
        let mut holds = Holds {
            formats: vec![HostFormat::Files, HostFormat::Text, HostFormat::Picture],
            files: Vec::new(),
        };
        let without_files = names(&[
            "text/plain;charset=utf-8",
            "UTF8_STRING",
            "text/plain",
            "image/png",
        ]);
        assert_eq!(holds.names(), without_files);
        holds.files = vec![PathBuf::from(r"C:\Users\me\a.txt")];
        assert_eq!(holds.names()[0], "text/uri-list");
    }

    #[test]
    fn l_fr5_a_long_text_crosses() {
        let long = vec![b'a'; 3 * 1024 * 1024];
        assert_eq!(whole(&long[..]), Ok(long));
    }
}
