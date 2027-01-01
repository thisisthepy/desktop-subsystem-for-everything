//! How the service hands the distributions' connections to the window manager.
//!
//! The guest's kernel reaches the service's places alone, and the windows are another program's,
//! so that a graphics driver that crashes takes no distribution with it. The service gives that
//! program the connected pipe itself, and the kernel's process beside it, and is in the way of
//! nothing said over it. What the distributions' apps draw with the GPU goes the same way: that
//! program has the renderer that takes it. That program says whether a window is open, which keeps the guest from
//! letting go of what nothing uses.

use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dsl_base_protocol::{GRAPHICS_LINK, GRAPHICS_PROCESS_LINK, GRAPHICS_WINDOWS_LINK};
use dsx_base::background_process::{spawn, Background, BackgroundChild};
use dsx_hal::graphics_link::LINK_NAME;
use dsx_process::link_listener::{accept_any, handed, Carries, LinkListener};
use dsx_protocol::queue::Receiver;
use dsx_renderer::GraphicsStreamKind;
use dsx_transport::accept_wait::accept_each;
use dsx_transport::{Closer, Connection, FrameSender, Listener, Stop, TransportError};
use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};

use super::names::{FROM_ARGUMENT, MANAGER, STATE_ARGUMENT};
use crate::channels::{self, Caller};
use crate::looking::Looking;

/// How long the window manager may take to start, and to be gone once it said nothing more.
const STARTS: Duration = Duration::from_secs(30);
const ENDS: Duration = Duration::from_secs(10);

/// The two handles in what is handed over, by their numbers in the program that gets them.
const HANDLES: usize = 16;

/// What a guest connected for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Calls {
    /// Its compositor, to have its windows shown.
    Windows,
    /// An app that draws with the GPU, its thread's commands or its process as a whole; its
    /// compositor, to show what apps drew; or the kernel, to lend memory for them.
    Graphics(GraphicsStreamKind),
}

impl Calls {
    const ALL: [Calls; 5] = [
        Calls::Windows,
        Calls::Graphics(GraphicsStreamKind::Command),
        Calls::Graphics(GraphicsStreamKind::ProcessPipe),
        Calls::Graphics(GraphicsStreamKind::Memory),
        Calls::Graphics(GraphicsStreamKind::App),
    ];
}

/// The places of one kernel that lead to the renderer, by the name the guest knows each by.
pub const GRAPHICS: [(&str, GraphicsStreamKind); 4] = [
    (GRAPHICS_LINK, GraphicsStreamKind::App),
    (GRAPHICS_WINDOWS_LINK, GraphicsStreamKind::Command),
    (GRAPHICS_PROCESS_LINK, GraphicsStreamKind::ProcessPipe),
    (LINK_NAME, GraphicsStreamKind::Memory),
];

/// The process that connected to `pipe`, by its number `client`, held open.
fn connected(pipe: &OwnedHandle, client: u32) -> io::Result<OwnedHandle> {
    let rights = PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(rights, 0, client) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: opened just now, and nobody else has it.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    // It has the pipe open still, so the number was not given to another since.
    let none = std::ptr::null_mut();
    let (pipe, buffer) = (pipe.as_raw_handle(), std::ptr::null_mut());
    // SAFETY: an open pipe, of which nothing is asked but whether it is connected.
    if unsafe { PeekNamedPipe(pipe, buffer, 0, none, none, none) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(process)
}

/// `handle` as the process `to` has it from now on.
fn give(handle: &OwnedHandle, to: RawHandle) -> io::Result<u64> {
    let mut there = std::ptr::null_mut();
    // SAFETY: two open handles, and a local the call writes.
    let done = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle.as_raw_handle(),
            to,
            &mut there,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(there as u64)
}

/// What the window manager says when the first window of a kernel's distributions opens, and when the
/// last one is gone. The kernel's name follows.
const OPEN: u8 = 1;
const NONE_OPEN: u8 = 0;

/// `is_open` of the distributions of `kernel`, as the window manager says it to the service.
pub fn windows_open(kernel: &str, is_open: bool) -> Vec<u8> {
    let first = if is_open { OPEN } else { NONE_OPEN };
    [&[first], kernel.as_bytes()].concat()
}

/// Counts the windows of the window manager at `link` as one that looks at each kernel's distributions,
/// while it has any of them. One that crashed has none.
fn follow(mut link: Box<dyn Connection>, looking: &Arc<Looking>) {
    let mut looks = BTreeMap::new();
    while let Ok(frame) = link.recv(None) {
        let Some((first, kernel)) = frame.split_first() else {
            continue;
        };
        let kernel = String::from_utf8_lossy(kernel).into_owned();
        if *first == OPEN {
            let opened = |kernel: &String| looking.windows(kernel);
            looks.entry(kernel).or_insert_with_key(opened);
        } else {
            looks.remove(&kernel);
        }
    }
}

/// The window manager that runs.
struct Manager {
    program: BackgroundChild,
    link: Box<dyn FrameSender>,
    closer: Closer,
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.closer.close();
    }
}

impl Manager {
    fn start(
        program: &Path,
        state: &Path,
        stop: &Stop,
        looking: &Arc<Looking>,
    ) -> Result<Manager, String> {
        let said = |what: &str, why: &dyn std::fmt::Display| format!("{what}: {why}");
        // Of this start alone, so that no other program of the user's is taken for it.
        let mut name = [0u8; 16];
        getrandom::getrandom(&mut name).map_err(|why| said("no name for its place", &why))?;
        let name = format!("window-manager.{:032x}", u128::from_ne_bytes(name));
        let place = channels::place(state, &name);
        let mut listener = channels::bind(&place, Carries::Frames, Caller::User)?;
        let _stopping = stop.close_on_stop(listener.closer());
        let mut start = Background::new(program);
        start.args = vec![
            STATE_ARGUMENT.to_owned(),
            state.to_string_lossy().into_owned(),
            FROM_ARGUMENT.to_owned(),
            place,
        ];
        let program = spawn(&start).map_err(|why| said("it does not start", &why))?;
        let linked = (listener.accept(Some(STARTS)))
            .map_err(|why| said("it does not answer", &why))
            .and_then(|link| Self::followed(link, looking));
        match linked {
            Ok((link, closer)) => Ok(Manager {
                program,
                link,
                closer,
            }),
            Err(why) => {
                let _ = program.kill();
                Err(why)
            }
        }
    }

    /// The way to say something at `link` and to close it, while what comes there is heard.
    fn followed(
        link: Box<dyn Connection>,
        looking: &Arc<Looking>,
    ) -> Result<(Box<dyn FrameSender>, Closer), String> {
        let both = "its connection cannot be read and written at once";
        let sender = link.try_clone_sender().ok_or(both)?;
        let closer = link.closer().map_err(|why| why.to_string())?;
        let looking = Arc::clone(looking);
        std::thread::Builder::new()
            .name("dsl-windows-open".into())
            .spawn(move || follow(link, &looking))
            .map_err(|why| why.to_string())?;
        Ok((sender, closer))
    }

    fn hand(
        &mut self,
        what: Calls,
        pipe: &OwnedHandle,
        kernel: &OwnedHandle,
        name: &str,
    ) -> Result<(), String> {
        let to = self.program.raw_handle();
        let failed = |why: io::Error| why.to_string();
        let numbers = [
            give(pipe, to).map_err(failed)?,
            give(kernel, to).map_err(failed)?,
        ];
        let frame = frame_of(what, numbers, name);
        self.link.send(&frame).map_err(|why| why.to_string())
    }

    /// It takes nothing more: it is ending, as nothing was left to show, or it crashed.
    fn ended(self) {
        self.closer.close();
        if !matches!(self.program.wait_for(Some(ENDS)), Ok(Some(_))) {
            let _ = self.program.kill();
        }
    }
}

fn frame_of(what: Calls, handles: [u64; 2], kernel: &str) -> Vec<u8> {
    let number = Calls::ALL.iter().position(|one| *one == what);
    let mut frame = vec![number.expect("every one is in the list") as u8];
    frame.extend(handles.into_iter().flat_map(u64::to_le_bytes));
    frame.extend(kernel.as_bytes());
    frame
}

/// The way to the window manager, which is started when something comes for it and none runs.
pub struct Hands {
    program: PathBuf,
    state: PathBuf,
    stop: Stop,
    looking: Arc<Looking>,
    manager: Mutex<Option<Manager>>,
}

impl Hands {
    pub fn new(state: &Path, looking: &Arc<Looking>) -> Result<Hands, String> {
        Ok(Hands {
            program: beside(MANAGER)?,
            state: state.to_owned(),
            stop: Stop::new(),
            looking: Arc::clone(looking),
            manager: Mutex::new(None),
        })
    }

    /// Ends what is under way; nothing is handed over from here on.
    pub fn stop(&self) {
        self.stop.stop();
    }

    /// Hands `pipe` over, which the kernel's process `client` opened. `kernel` is that kernel's name
    /// where the place is its own.
    fn hand(
        &self,
        what: Calls,
        pipe: OwnedHandle,
        client: u32,
        kernel: &str,
    ) -> Result<(), String> {
        let process = connected(&pipe, client).map_err(|why| why.to_string())?;
        let mut manager = self.manager.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut runs) = manager.take() {
            if runs.hand(what, &pipe, &process, kernel).is_ok() {
                *manager = Some(runs);
                return Ok(());
            }
            runs.ended();
        }
        let mut started = Manager::start(&self.program, &self.state, &self.stop, &self.looking)?;
        started.hand(what, &pipe, &process, kernel)?;
        *manager = Some(started);
        Ok(())
    }
}

/// Hands every compositor that connects to `guests` to the window manager, until [`Hands::stop`].
pub fn hand_windows(guests: &mut LinkListener, hands: &Hands) {
    let say = |why: &dyn std::fmt::Display| {
        eprintln!("dsl-hostd: a distribution's apps have no windows: {why}")
    };
    let ended = accept_each(
        guests,
        |guests| guests.accept_pipe(),
        &hands.stop,
        |why| say(why),
        |(pipe, client), _| {
            // The guest's compositor sees its connection end, and calls again.
            if let Err(why) = hands.hand(Calls::Windows, pipe, client, "") {
                say(&why);
            }
        },
    );
    if let Err(why) = ended {
        say(&why);
    }
}

/// Hands what the apps on `kernel` draw with the GPU to the window manager, from `places`, which
/// are [`GRAPHICS`] in their order, until one of them is closed.
pub fn hand_graphics(places: &mut [LinkListener], hands: &Hands, kernel: &str) {
    let say = |why: &dyn std::fmt::Display| {
        eprintln!("dsl-hostd: an app of {kernel} does not draw with the GPU: {why}")
    };
    loop {
        match accept_any(places) {
            Ok((at, pipe, client)) => {
                // The app's driver sees its connection end, and the app draws without the GPU.
                if let Err(why) = hands.hand(Calls::Graphics(GRAPHICS[at].1), pipe, client, kernel)
                {
                    say(&why);
                }
            }
            Err(TransportError::Closed) => return,
            Err(why) => return say(&why),
        }
    }
}

/// DSL's file `name`, beside this program.
pub fn beside(name: &str) -> Result<PathBuf, String> {
    let own = std::env::current_exe().map_err(|why| why.to_string())?;
    Ok(own.with_file_name(name))
}

/// What the service handed over.
pub struct Taken {
    pub what: Calls,
    pub pipe: OwnedHandle,
    /// The kernel's process.
    pub process: OwnedHandle,
    /// The kernel's name, where it is known.
    pub kernel: String,
}

/// What the service handed to this process in `frame`.
///
/// # Safety
///
/// `frame` came from the service, which made the two handles in this process for whoever reads it.
pub unsafe fn taken(frame: &[u8]) -> Option<Taken> {
    let (what, rest) = frame.split_first()?;
    let what = *Calls::ALL.get(usize::from(*what))?;
    let (handles, kernel) = rest.split_at_checked(HANDLES)?;
    let handle = |at: usize| {
        let mut number = [0; 8];
        number.copy_from_slice(&handles[at..at + 8]);
        let handle = u64::from_le_bytes(number) as usize as RawHandle;
        // SAFETY: as the caller says.
        (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
    };
    let (pipe, process) = handle(0).zip(handle(8))?;
    Some(Taken {
        what,
        pipe,
        process,
        kernel: String::from_utf8_lossy(kernel).into_owned(),
    })
}

/// The connections that were handed to this process, as a listener gives them.
pub struct Handed {
    pipes: Mutex<Receiver<OwnedHandle>>,
}

impl Handed {
    pub fn new(pipes: Receiver<OwnedHandle>) -> Handed {
        Handed {
            pipes: Mutex::new(pipes),
        }
    }
}

impl Listener for Handed {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let pipes = self.pipes.get_mut().unwrap_or_else(PoisonError::into_inner);
        let pipe = match timeout {
            None => pipes.recv().map_err(|_| TransportError::Closed)?,
            Some(timeout) => pipes.recv_timeout(timeout).map_err(|why| match why {
                std::sync::mpsc::RecvTimeoutError::Timeout => TransportError::Timeout,
                std::sync::mpsc::RecvTimeoutError::Disconnected => TransportError::Closed,
            })?,
        };
        Ok(handed(pipe, Carries::Frames)?)
    }

    fn closer(&self) -> Closer {
        (self.pipes.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .closer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::looking::tests::{counting, removed, up, updated, Shows};
    use crate::looking::Counted;
    use crate::windows::guests::Hears;
    use dsx_transport::Connector;
    use std::os::windows::io::AsHandle;
    use std::sync::atomic::Ordering;

    #[test]
    fn l_fr4_a_connection_goes_on_in_the_program_it_is_handed_to() {
        let place = format!(r"\\.\pipe\dsl-handed-{}", std::process::id());
        let mut listener = LinkListener::bind(&place, Carries::Frames, None).unwrap();
        let mut guest = dsx_process::link_listener::connect(&place).unwrap();
        let (pipe, client) = listener.accept_pipe().unwrap();
        let kernel = connected(&pipe, client).unwrap();

        // This process is both the service and the window manager here.
        // SAFETY: a handle that is always there, which is duplicated.
        let me = unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(GetCurrentProcess()) }
            .try_clone_to_owned()
            .unwrap();
        let numbers = [&pipe, &kernel].map(|handle| give(handle, me.as_raw_handle()).unwrap());
        drop((pipe, kernel));
        let memory = Calls::Graphics(GraphicsStreamKind::Memory);
        let frame = frame_of(memory, numbers, "ubuntu-26.04");
        // SAFETY: made for this just now.
        let taken = unsafe { taken(&frame) }.unwrap();
        assert_eq!((taken.what, &*taken.kernel), (memory, "ubuntu-26.04"));
        assert!(taken.process.as_handle().try_clone_to_owned().is_ok());
        let pipe = taken.pipe;

        let (hand, pipes) = dsx_protocol::queue::channel();
        hand.send(pipe).unwrap();
        let mut here = Handed::new(pipes).accept(None).unwrap();
        guest.send(b"window").unwrap();
        assert_eq!(here.recv(None).unwrap(), b"window");
        here.send(b"shown").unwrap();
        assert_eq!(guest.recv(None).unwrap(), b"shown");
    }

    #[test]
    fn l_fr4_only_the_way_that_is_no_apps_shows_pictures() {
        let of = |link: &str| GRAPHICS.iter().find(|(name, _)| *name == link).unwrap().1;
        assert_eq!(of(GRAPHICS_LINK), GraphicsStreamKind::App);
        assert_eq!(of(GRAPHICS_WINDOWS_LINK), GraphicsStreamKind::Command);
        for (_, kind) in GRAPHICS {
            let what = Calls::Graphics(kind);
            assert_eq!(Calls::ALL[usize::from(frame_of(what, [0; 2], "")[0])], what);
        }
    }

    #[test]
    fn l_nfr1_the_window_managers_open_windows_keep_the_guest_from_letting_go() {
        // As the window manager counts its windows, and says it.
        let (say, said) = std::sync::mpsc::channel();
        let say = Mutex::new(say);
        let windows = Counted {
            looking: Arc::new(Looking::telling(move |kernel, open| {
                say.lock()
                    .unwrap()
                    .send(windows_open(kernel, open))
                    .unwrap();
            })),
            shows: Shows(Mutex::default()),
        };
        let (looking, asked) = counting();
        // The service hears it until the window manager ends.
        let hears = |said: Vec<Vec<u8>>| {
            let wait = Duration::from_secs(20);
            let (mut listener, mut connector) = dsx_transport::memory::pair();
            let mut manager = connector.connect(wait).unwrap();
            let service = listener.accept(Some(wait)).unwrap();
            for open in said {
                manager.send(&open).unwrap();
            }
            drop(manager);
            follow(service, &looking);
        };

        windows.hear(up(1, "a"));
        windows.hear(up(2, "a"));
        for event in [updated(1, 1), updated(2, 1), removed(1, 1), removed(2, 1)] {
            windows.hear(event);
        }
        let told: Vec<Vec<u8>> = said.try_iter().collect();
        assert_eq!(told, [windows_open("a", true), windows_open("a", false)]);
        hears(told);
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the last window is gone");

        // One that crashed has no window any more.
        windows.hear(updated(2, 2));
        hears(said.try_iter().collect());
        assert_eq!(asked.load(Ordering::SeqCst), 2);

        let open = looking.windows("a");
        drop(looking.shell("a"));
        assert_eq!(asked.load(Ordering::SeqCst), 2, "a window is open");
        drop(open);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn l_fr4_what_is_no_connection_is_not_taken() {
        // SAFETY: none of these names a handle.
        unsafe {
            assert!(taken(&[]).is_none());
            assert!(taken(&[1; 9]).is_none());
            assert!(taken(&[9; HANDLES + 1]).is_none());
            assert!(taken(&frame_of(Calls::Windows, [0, 0], "")).is_none());
        }
    }

    #[test]
    fn l_fr4_a_caller_that_left_is_nobody() {
        let place = format!(r"\\.\pipe\dsl-left-{}", std::process::id());
        let mut listener = LinkListener::bind(&place, Carries::Frames, None).unwrap();
        let guest = dsx_process::link_listener::connect(&place).unwrap();
        let (pipe, client) = listener.accept_pipe().unwrap();
        drop(guest);
        assert!(connected(&pipe, client).is_err());
    }
}
