//! The window manager's side of the renderer process: starting it, giving it the guest's
//! connections, and handing it the textures its frames go into.
//!
//! A texture crosses as an NT handle: the window manager duplicates its handle into the
//! renderer's process (it started the process, so it holds a handle to it) and sends the
//! value. The renderer opens it once and copies every later frame of the display into it,
//! waiting on the GPU for each copy before it says the frame is there; nothing crosses the
//! CPU. When the renderer ends, the window manager and the app windows stay with their last
//! frame, and the window manager starts the renderer again ([`crate::supervise`]).

use std::collections::{HashMap, HashSet};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dsx_base::background_process::{Background, BackgroundChild};
use dsx_base::wait::{deadline_after, new_event, wait_until_deadline};
use dsx_hal::graphics_state::GraphicsState;
use dsx_hal::render_gpu::request::{describe_outcome, GpuRequest};
use dsx_protocol::queue::{Bell, Bells};
use dsx_protocol::renderer::types::{
    envelope::Body, DisplayTop, ForgetDisplay, GuestStream, GuestVm, MemoryReport, MemoryRequest,
    Start, Started, Target, TargetRequest,
};
use dsx_transport::{Closer, Connection, Listener, TransportError};
use dsx_window::compositor::frame_display::task_display;
use dsx_window::compositor::log::{note, renderer_line, CompositorLogger};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, SetEvent, TerminateProcess,
    WaitForMultipleObjects, WaitForSingleObject, INFINITE, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

use crate::adapter::{DisplayPresenter, DisplaySink};
use crate::copying::Copying;
use crate::names::names;
use crate::supervise::{
    describe_device_state, describe_exit_code, told_kind, Given, GuestStreams, Launched, Pending,
    RendererChild, RendererHandler, RendererLauncher, RendererLink, RendererProcessMemory,
    RendererWanted, TextureBook, ADDRESS_VARIABLE, HELLO_TIMEOUT, QUESTION_TIMEOUT,
    WINDOW_MANAGER_ARGUMENT,
};
use crate::vulkan_driver::VulkanDriverSetting;
use crate::words::{
    describe_frame_path, graphics_state_of, start_with, started_adapter, started_gpu,
};
use crate::GraphicsStreamKind;

/// A handle to a process, closed when dropped.
pub struct ProcessHandle(HANDLE);

// SAFETY: a kernel handle, usable from any thread.
unsafe impl Send for ProcessHandle {}
unsafe impl Sync for ProcessHandle {}

impl ProcessHandle {
    /// A handle of our own to `child`'s process, with the access it was started with (which
    /// includes duplicating handles into it).
    pub fn of(child: &BackgroundChild) -> Result<ProcessHandle, String> {
        let mut copy: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a handle of this process into this process.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                child.raw_handle() as HANDLE,
                GetCurrentProcess(),
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if duplicated == 0 {
            return Err(format!(
                "no handle to the renderer's process: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(ProcessHandle(copy))
    }

    /// A handle to the running process `pid`, with `access`.
    pub fn open(pid: u32, access: u32) -> Result<ProcessHandle, String> {
        // SAFETY: opens a process by its ID; the handle is closed on drop.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            return Err(format!(
                "the renderer's process {pid} cannot be opened: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(ProcessHandle(handle))
    }

    /// Duplicates `handle`, a handle of this process, into the process. Returns its value
    /// there; the process owns it from then on.
    pub fn give(&self, handle: isize) -> Result<u64, String> {
        let mut theirs: HANDLE = std::ptr::null_mut();
        // SAFETY: a handle of this process, duplicated into a process we hold a handle to.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle as HANDLE,
                self.0,
                &mut theirs,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if duplicated == 0 {
            return Err(format!(
                "a handle could not be given to the renderer: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(theirs as usize as u64)
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: our own handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The renderer the shared slot names, for the textures to go into.
pub type RendererProcess = Arc<Mutex<Option<ProcessHandle>>>;

/// A started renderer.
struct ProcessChild(BackgroundChild);

impl RendererChild for ProcessChild {
    fn id(&self) -> u32 {
        self.0.id()
    }

    fn exited(&mut self) -> Option<String> {
        match self.0.try_wait() {
            Ok(Some(code)) => Some(describe_exit_code(i64::from(code as i32))),
            Ok(None) => None,
            Err(error) => Some(format!("its state cannot be read: {error}")),
        }
    }

    fn kill(&mut self) {
        let _ = self.0.kill();
    }
}

impl Drop for ProcessChild {
    fn drop(&mut self) {
        // A renderer that is still running when the window manager lets go of it is ended:
        // it must never outlive the window manager that hands it its textures.
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait_for(None);
        }
    }
}

/// A renderer that the window manager before this one started, and this one took over.
/// It is no child of this process, so it is watched and ended through a handle to it.
struct AdoptedChild {
    pid: u32,
    process: ProcessHandle,
}

impl RendererChild for AdoptedChild {
    fn id(&self) -> u32 {
        self.pid
    }

    fn exited(&mut self) -> Option<String> {
        // SAFETY: a process handle of ours with SYNCHRONIZE, waited on without blocking.
        if unsafe { WaitForSingleObject(self.process.0, 0) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: a process handle of ours with query access, and a local to write to.
        if unsafe { GetExitCodeProcess(self.process.0, &mut code) } == 0 {
            return Some("it ended".to_string());
        }
        Some(describe_exit_code(i64::from(code as i32)))
    }

    fn kill(&mut self) {
        // SAFETY: a process handle of ours with PROCESS_TERMINATE.
        unsafe { TerminateProcess(self.process.0, 1) };
    }

    fn adopted(&self) -> bool {
        true
    }
}

impl Drop for AdoptedChild {
    fn drop(&mut self) {
        // As with a started one: a renderer this window manager lets go of while it still runs
        // is ended.
        if self.exited().is_none() {
            self.kill();
            let deadline = deadline_after(Some(Duration::from_secs(5)));
            wait_until_deadline(deadline, |millis| {
                // SAFETY: a process handle of ours with SYNCHRONIZE.
                unsafe { WaitForSingleObject(self.process.0, millis) }
            });
        }
    }
}

/// How long the launcher waits for a renderer waiting to be taken over to take the call. One
/// that waits answers at once; with none, the pipe does not exist and the call fails at once.
const ADOPTION_CALL: Duration = Duration::from_secs(2);

/// Listens at a new place: the listener, and the place as the renderer is told it.
pub type Listen = Box<dyn Fn() -> Result<(Box<dyn Listener>, String), String> + Send>;

/// Calls a renderer that waits for a window manager, for this long: its connection and process.
pub type Adopt = Box<dyn Fn(Duration) -> Option<(Box<dyn Connection>, u32)> + Send>;

/// How the window manager and its renderer reach each other, which is the subsystem's: who may
/// open the pipes, and how they are called.
pub struct Ways {
    /// Listens at a place of this start alone, which nobody but the user's own programs reach.
    pub listen: Listen,
    /// Calls the renderer that waits to be taken over, if one does. `None` where a renderer ends with its window manager.
    pub adopt: Option<Adopt>,
}

/// Starts the renderer's program.
pub struct ProgramLauncher {
    /// The renderer's program.
    pub program: PathBuf,
    /// Variables the renderer gets beside the window manager's own (tests name the backend
    /// library this way).
    pub env: Vec<(String, String)>,
    /// The renderer's arguments instead of `--window-manager <place>`, which then goes in
    /// the environment: a test runs the renderer inside its own test program this way.
    pub args: Option<Vec<String>>,
    /// Where the started renderer's process handle goes.
    pub process: RendererProcess,
    pub ways: Ways,
}

impl ProgramLauncher {
    /// Starts `program`, handing its process to `process`.
    pub fn new(program: PathBuf, process: RendererProcess, ways: Ways) -> ProgramLauncher {
        ProgramLauncher {
            program,
            env: Vec::new(),
            args: None,
            process,
            ways,
        }
    }

    /// Takes over the renderer that waits to be, if one does. `None` when none waits, or it
    /// cannot be taken over; a new one is then started.
    fn take_over(&mut self) -> Option<Launched> {
        let (mut connection, pid) = (self.ways.adopt.as_ref()?)(ADOPTION_CALL)?;
        let opened = ProcessHandle::open(
            pid,
            PROCESS_DUP_HANDLE
                | PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_SYNCHRONIZE
                | PROCESS_TERMINATE,
        )
        .and_then(|watched| {
            let textures = ProcessHandle::open(pid, PROCESS_DUP_HANDLE)?;
            Ok((watched, textures))
        });
        let (watched, textures) = match opened {
            Ok(handles) => handles,
            Err(_) => {
                // Without a handle the textures cannot reach it: it ends once its call breaks,
                // and a fresh one is started.
                connection.close();
                return None;
            }
        };
        *self.process.lock().unwrap_or_else(|e| e.into_inner()) = Some(textures);
        Some(Launched {
            process: Box::new(AdoptedChild {
                pid,
                process: watched,
            }),
            connection,
        })
    }
}

/// Closes a listener when a process ends, until this is dropped: the accept that waits for a
/// renderer to call ends with the renderer.
struct EndsWith {
    done: Arc<dsx_base::user::OwnedHandle>,
    waits: Option<std::thread::JoinHandle<()>>,
}

impl EndsWith {
    fn new(process: &ProcessHandle, closer: Closer) -> std::io::Result<EndsWith> {
        let done = Arc::new(new_event()?);
        let (own, ended) = (Arc::clone(&done), process.0 as usize);
        let waits = std::thread::Builder::new()
            .name(names().thread("starts"))
            .spawn(move || {
                let both = [ended as HANDLE, own.0];
                // SAFETY: the process's handle stays open until this thread is joined, and the
                // event is this thread's own.
                let first = unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, INFINITE) };
                if first == WAIT_OBJECT_0 {
                    closer.close();
                }
            })?;
        Ok(EndsWith {
            done,
            waits: Some(waits),
        })
    }
}

impl Drop for EndsWith {
    fn drop(&mut self) {
        // SAFETY: an event of this value's.
        unsafe { SetEvent(self.done.0) };
        if let Some(waits) = self.waits.take() {
            let _ = waits.join();
        }
    }
}

impl RendererLauncher for ProgramLauncher {
    fn launch(&mut self) -> Result<Launched, String> {
        if let Some(adopted) = self.take_over() {
            return Ok(adopted);
        }
        if !self.program.is_file() {
            return Err(format!("{} is not installed", self.program.display()));
        }
        let (mut listener, place) = (self.ways.listen)()?;
        let mut background = Background::new(&self.program);
        match &self.args {
            Some(args) => {
                background.args = args.clone();
                background.env.push((ADDRESS_VARIABLE.to_string(), place));
            }
            None => background.args = vec![WINDOW_MANAGER_ARGUMENT.to_string(), place],
        }
        background.env.extend(self.env.iter().cloned());
        let child = dsx_base::background_process::spawn(&background)
            .map_err(|e| format!("{} did not start: {e}", self.program.display()))?;
        let mut child = ProcessChild(child);
        let handle = ProcessHandle::of(&child.0)?;
        // The accept sleeps until the renderer connects, the time is up or the renderer ends.
        let ended = match EndsWith::new(&handle, listener.closer()) {
            Ok(ended) => ended,
            Err(why) => {
                child.kill();
                return Err(format!("its end cannot be followed: {why}"));
            }
        };
        let accepted = listener.accept(Some(HELLO_TIMEOUT));
        drop(ended);
        let connection = match accepted {
            Ok(connection) => connection,
            Err(TransportError::Timeout) => {
                child.kill();
                return Err(format!(
                    "it did not connect within {} s",
                    HELLO_TIMEOUT.as_secs()
                ));
            }
            Err(TransportError::Closed) if child.exited().is_some() => {
                let reason = child.exited().unwrap_or_default();
                return Err(format!("it ended before it connected: {reason}"));
            }
            Err(error) => {
                child.kill();
                return Err(format!("its connection could not be taken: {error}"));
            }
        };
        *self.process.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(Launched {
            process: Box::new(child),
            connection,
        })
    }
}

#[derive(Default)]
struct State {
    sink: Option<Arc<dyn DisplaySink>>,
    link: Option<RendererLink>,
    started: Option<Started>,
    book: TextureBook<isize>,
    /// How many renderers have started, and how many tries failed before one did.
    starts: u64,
    failures: u64,
    /// The rows each display's frames start below the top of its textures, where there are any.
    tops: HashMap<u32, u32>,
    /// The guest whose streams the renderer draws, by the subsystem's name for it.
    guest: Option<String>,
    /// The guest the current renderer was last told of; `None` until it is told.
    told: Option<Option<String>>,
    /// The guest's connections the renderer has not taken yet, where this process takes them.
    streams: GuestStreams<OwnedHandle>,
    /// The connections that programs of the guest keep open for as long as they live: those that
    /// are open here or in the renderer.
    programs: HashSet<u64>,
    /// Displays whose texture could not be handed over, logged once each.
    refused: HashSet<u32>,
    /// Whether the renderers' driver copies frames into the windows' textures.
    copying: Copying,
}

/// Told what each renderer that starts runs on: the window manager passes it to the service
/// and tells the user where they must act.
pub type GraphicsListener = Box<dyn Fn(&GraphicsState) + Send + Sync>;

/// The renderer process, as the compositor presents through it.
pub struct RendererClient {
    request: GpuRequest,
    vulkan: VulkanDriverSetting,
    on_graphics: Option<GraphicsListener>,
    ports: (u32, u32),
    state: Mutex<State>,
    changed: Condvar,
    memory: Pending<MemoryReport>,
    process: RendererProcess,
    logger: Option<Arc<CompositorLogger>>,
    /// How many times a renderer said its device was lost or made again: each DeviceState
    /// is a change. Kept across renderer restarts, whose counts start from zero again.
    device_changes: AtomicU64,
    /// Told of each DeviceState as it arrives.
    device_told: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    /// Told when a renderer ended: the guest's connections went with it.
    ended: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Rung when the first program of the guest came, and when the last is gone.
    used: Bells,
}

impl RendererClient {
    /// A client that starts the renderer on the GPU `request` asks for. `ports` are the numbers
    /// of the guest's command stream and process pipe the renderer's start names; the guest's
    /// streams themselves come to it through [`stream_came`](Self::stream_came).
    pub fn new(
        request: GpuRequest,
        ports: (u32, u32),
        process: RendererProcess,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RendererClient> {
        Self::with_vulkan(
            request,
            VulkanDriverSetting::Auto,
            None,
            ports,
            process,
            logger,
        )
    }

    /// [`new`](Self::new), with the user's Vulkan driver setting, and `on_graphics` told what
    /// each renderer runs on once it has started.
    pub fn with_vulkan(
        request: GpuRequest,
        vulkan: VulkanDriverSetting,
        on_graphics: Option<GraphicsListener>,
        ports: (u32, u32),
        process: RendererProcess,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RendererClient> {
        Arc::new(RendererClient {
            request,
            vulkan,
            on_graphics,
            ports,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            memory: Pending::new(),
            process,
            logger,
            device_changes: AtomicU64::new(0),
            device_told: Mutex::new(Vec::new()),
            ended: Mutex::new(None),
            used: Bells::default(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log_line(&self, line: &str) {
        note(self.logger.as_deref(), line);
    }

    /// Waits up to `timeout` for the first renderer to start, or for a try to fail. True
    /// when one started.
    pub fn wait_started(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            if state.starts > 0 {
                return true;
            }
            if state.failures > 0 {
                return false;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits up to `timeout` until `count` renderers have started in all, on the word each
    /// start gives (as [`RendererClient::wait_started`] does for the first). True when they
    /// have.
    pub fn wait_for_starts(&self, count: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        while state.starts < count {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// How many renderers have started so far.
    pub fn starts(&self) -> u64 {
        self.lock().starts
    }

    /// The process ID of the renderer running now.
    pub fn renderer_process_id(&self) -> Option<u32> {
        self.lock().link.as_ref().map(RendererLink::process_id)
    }

    /// Names the guest whose streams the renderers draw from now on, or says that it is gone. The
    /// renderer running now is told at once, and one that starts later as it connects. The
    /// connections of the guest before go.
    pub fn follow_guest(&self, guest: Option<String>) {
        {
            let mut state = self.lock();
            if state.guest == guest {
                return;
            }
            state.guest = guest;
        }
        self.forget_streams();
        self.tell_guest();
    }

    /// Calls `ended` each time a renderer ended, with whatever the guest had in it.
    pub fn on_end(&self, ended: Box<dyn Fn() + Send + Sync>) {
        *self.ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(ended);
    }

    /// Tells the renderer running now of the guest, when it has not been told of it.
    fn tell_guest(&self) {
        let mut state = self.lock();
        if state.told.as_ref() == Some(&state.guest) {
            return;
        }
        let Some(link) = state.link.clone() else {
            return;
        };
        let vm_id = state.guest.clone().unwrap_or_default();
        if link.send(Body::GuestVm(GuestVm { vm_id })) {
            state.told = Some(state.guest.clone());
        }
        drop(state);
        self.give_streams();
    }

    /// A program of the guest, or its kernel, connected for `kind`. The connection waits here
    /// while no renderer runs.
    pub fn stream_came(&self, kind: GraphicsStreamKind, pipe: OwnedHandle) {
        self.programs(|state| {
            let stream = state.streams.came(kind, pipe);
            if kind == GraphicsStreamKind::ProcessPipe {
                state.programs.insert(stream);
            }
        });
        self.give_streams();
    }

    /// Gives the renderer the guest's connections that wait, once it runs and knows the guest.
    fn give_streams(&self) {
        let mut refused = None;
        {
            let mut state = self.lock();
            let state = &mut *state;
            if !matches!(state.told, Some(Some(_))) {
                return;
            }
            let Some(link) = state.link.clone() else {
                return;
            };
            let process = self.process.lock().unwrap_or_else(|e| e.into_inner());
            let Some(process) = process.as_ref() else {
                return;
            };
            state.streams.give(|held| {
                let handle = match process.give(held.handle.as_raw_handle() as isize) {
                    Ok(handle) => handle,
                    Err(why) => {
                        refused = Some(why);
                        return false;
                    }
                };
                link.send(Body::GuestStream(GuestStream {
                    kind: told_kind(held.kind) as i32,
                    stream: held.stream,
                    handle,
                }))
            });
        }
        if let Some(why) = refused {
            self.log_line(&why);
        }
    }

    /// Lets go of the guest's connections that wait for a renderer: none can run, and whoever
    /// waits for an answer on one hears of it by its end.
    pub fn forget_streams(&self) {
        self.programs(|state| {
            state.streams.guest_ended();
            state.programs.clear();
        });
    }

    /// Changes which programs of the guest there are, and says so when there are some now and were
    /// none, or the other way.
    fn programs(&self, change: impl FnOnce(&mut State)) {
        let changed = {
            let mut state = self.lock();
            let before = state.programs.is_empty();
            change(&mut state);
            before != state.programs.is_empty()
        };
        if changed {
            self.used.ring();
        }
    }

    /// The frames of `display_id` start `rows` rows below the top of the textures the sink gives,
    /// for a window that has a title bar of the host's there. It holds for every renderer until
    /// the display is forgotten.
    pub fn set_display_top(&self, display_id: u32, rows: u32) {
        let link = {
            let mut state = self.lock();
            if state.tops.insert(display_id, rows) == Some(rows) {
                return;
            }
            state.link.clone()
        };
        if let Some(link) = link {
            link.send(Body::DisplayTop(DisplayTop { display_id, rows }));
        }
    }

    fn ask_memory(&self, give_back: bool) -> Option<RendererProcessMemory> {
        let link = self.lock().link.clone()?;
        let request = self.memory.begin();
        if !link.send(Body::MemoryRequest(MemoryRequest { request, give_back })) {
            return None;
        }
        self.memory
            .wait(request, QUESTION_TIMEOUT)
            .map(|report| RendererProcessMemory::from_report(&report))
    }

    /// Answers a frame's request: the texture the frame router gives for the display, handed
    /// over to the renderer when it does not hold it yet. A frame the renderer read back to
    /// memory (`exact` false: its driver refused the textures) gets a section to write into
    /// instead, which the router writes into the window's texture when the frame is there.
    fn answer(&self, request: TargetRequest, link: &RendererLink) {
        // The display the frame came on also says whether it holds a secure layer, which the
        // router reads; the textures a display was given are its task's whichever it says.
        let display = task_display(request.display_id);
        let sink = {
            let mut state = self.lock();
            state.copying.asked(request.exact);
            state.sink.clone()
        };
        // The router makes the texture outside the client's lock: it may wait on the GPU.
        let (handle, set) = sink.map_or((None, 0), |sink| {
            let handle = if request.exact {
                sink.target(request.display_id, request.width, request.height)
            } else {
                sink.pixel_target(request.display_id, request.width, request.height)
            };
            (handle, sink.set(request.display_id))
        });
        let mut target = Target {
            request: request.request,
            drop: true,
            texture_id: 0,
            handle: 0,
            width: request.width,
            height: request.height,
        };
        let mut refused = None;
        {
            let mut state = self.lock();
            match state
                .book
                .give_of_set(display, set, handle, &request.held_textures)
            {
                Given::Drop => {}
                Given::Same(texture_id) => {
                    target.drop = false;
                    target.texture_id = texture_id;
                }
                Given::New(texture_id) => {
                    let given = match (
                        handle,
                        self.process
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref(),
                    ) {
                        (Some(handle), Some(process)) => process.give(handle),
                        _ => Err("the renderer's process is not known".to_string()),
                    };
                    match given {
                        Ok(theirs) => {
                            target.drop = false;
                            target.texture_id = texture_id;
                            target.handle = theirs;
                            state.refused.remove(&display);
                        }
                        Err(why) => {
                            state.book.withdraw(display);
                            if state.refused.insert(display) {
                                refused = Some(why);
                            }
                        }
                    }
                }
            }
        }
        if let Some(why) = refused {
            self.log_line(&format!(
                "display {display}'s frames cannot reach its window: {why}"
            ));
        }
        link.send(Body::Target(target));
    }
}

/// The renderer runs while a program of the guest is connected to it, and no longer.
impl RendererWanted for RendererClient {
    fn wanted(&self) -> bool {
        !self.lock().programs.is_empty()
    }

    fn changes_at(&self) -> Option<Instant> {
        None
    }

    fn ring_on_want_change(&self, bell: &Bell) {
        self.used.add(bell.clone());
    }

    fn settle(&self) {}
}

impl RendererHandler for RendererClient {
    fn start(&self) -> Start {
        Start {
            frames_on_gpu: self.lock().copying.may_copy(),
            ..start_with(&self.request, self.vulkan, self.ports)
        }
    }

    fn connected(&self, started: &Started, link: &RendererLink) {
        // Every frame's request passes through this thread on its way to a window.
        dsx_window::scheduling::raise_this_thread();
        for line in &started.notes {
            self.log_line(line);
        }
        // Which Vulkan and why, once for each renderer that starts.
        let graphics = graphics_state_of(started);
        if !started.vulkan_driver_reason.is_empty() {
            self.log_line(&format!("Vulkan: {}", started.vulkan_driver_reason));
        }
        if let Some(listener) = &self.on_graphics {
            listener(&graphics);
        }
        match started_gpu(started) {
            Some(gpu) => self.log_line(&describe_outcome(&self.request, &gpu)),
            None => self.log_line("the graphics renderer does not say which GPU it renders on"),
        }
        let restarted = {
            let mut state = self.lock();
            let restarted = state.starts > 0;
            if restarted {
                let before = state.started.as_ref().and_then(started_adapter);
                if before.is_some() && before != started_adapter(started) {
                    self.log_line(
                        "the graphics renderer came back on another GPU; the windows' textures \
                         stay on the first one until the window manager restarts",
                    );
                }
            }
            for (&display_id, &rows) in &state.tops {
                link.send(Body::DisplayTop(DisplayTop { display_id, rows }));
            }
            state.link = Some(link.clone());
            state.started = Some(started.clone());
            state.book.clear();
            state.refused.clear();
            state.told = None;
            state.starts += 1;
            restarted
        };
        // The new renderer takes the guest's streams once it knows the guest.
        self.tell_guest();
        self.log_line(&format!(
            "the graphics renderer ({}, pid {}) is {}; {}",
            names().program,
            link.process_id(),
            if restarted {
                "running again"
            } else {
                "running"
            },
            describe_frame_path(started)
        ));
        self.changed.notify_all();
    }

    fn message(&self, body: Body, link: &RendererLink) {
        match body {
            Body::TargetRequest(request) => self.answer(request, link),
            Body::FrameDone(done) => {
                let (sink, current) = {
                    let mut state = self.lock();
                    state.copying.shown();
                    (state.sink.clone(), state.book.texture_of(done.display_id))
                };
                // A frame for a texture the display no longer has is not shown.
                if current == Some(done.texture_id) {
                    if let Some(sink) = sink {
                        sink.frame(done.display_id, (done.width, done.height));
                    }
                }
            }
            Body::GuestStreamTaken(taken) => self.lock().streams.taken(taken.stream),
            Body::GuestStreamEnded(ended) => self.programs(|state| {
                state.programs.remove(&ended.stream);
            }),
            Body::MemoryReport(report) => self.memory.complete(report.request, report),
            Body::DeviceState(state) => {
                // The window manager's thread is told, looks at this and takes the change as a
                // GPU reset, without waiting for its own device to fail.
                self.device_changes.fetch_add(1, Ordering::SeqCst);
                self.log_line(&describe_device_state(&state));
                if state.losses > state.generation && self.lock().copying.lost() {
                    self.log_line(
                        "the graphics renderer lost its GPU device before a frame of any window was \
                         copied into its texture: renderers read the frames back to memory from now \
                         on",
                    );
                }
                let told = self
                    .device_told
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                for changed in told {
                    changed();
                }
            }
            Body::RendererLog(line) => {
                let severity = u8::try_from(line.severity).unwrap_or(b'E');
                if let Some(line) = renderer_line(severity, &line.message) {
                    self.log_line(&line);
                }
            }
            Body::Note(line) => self.log_line(&format!("graphics renderer: {}", line.text)),
            _ => {}
        }
    }

    fn disconnected(&self) {
        self.programs(|state| {
            state.link = None;
            state.told = None;
            state.streams.renderer_ended();
            // Those the renderer had are gone with it: their programs call again.
            let streams = &state.streams;
            state.programs.retain(|stream| streams.waits(*stream));
            *self.process.lock().unwrap_or_else(|e| e.into_inner()) = None;
        });
        if let Some(ended) = &*self.ended.lock().unwrap_or_else(|e| e.into_inner()) {
            ended();
        }
    }

    fn log(&self, line: &str) {
        self.log_line(line);
    }

    fn start_failed(&self) {
        self.lock().failures += 1;
        self.changed.notify_all();
    }
}

impl DisplayPresenter for RendererClient {
    fn present_displays(&self, sink: Option<Arc<dyn DisplaySink>>) -> Result<(), String> {
        let mut state = self.lock();
        state.sink = sink;
        // Textures the router no longer knows go over again.
        state.book.clear();
        Ok(())
    }

    fn adapter_luid(&self) -> Option<[u8; 8]> {
        self.lock().started.as_ref().and_then(started_adapter)
    }

    fn forget_display(&self, display_id: u32) {
        let link = {
            let mut state = self.lock();
            state.book.withdraw(display_id);
            state.tops.remove(&display_id);
            state.link.clone()
        };
        if let Some(link) = link {
            link.send(Body::ForgetDisplay(ForgetDisplay { display_id }));
        }
    }

    fn memory(&self) -> Option<RendererProcessMemory> {
        self.ask_memory(false)
    }

    fn device_generation(&self) -> u64 {
        self.device_changes.load(Ordering::SeqCst)
    }

    fn on_device_change(&self, changed: Arc<dyn Fn() + Send + Sync>) {
        self.device_told
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(changed);
    }

    fn give_back(&self) -> Option<RendererProcessMemory> {
        self.ask_memory(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_protocol::renderer::types::{DeviceState, GuestStreamEnded, GuestStreamTaken};

    fn client() -> Arc<RendererClient> {
        RendererClient::new(GpuRequest::Ranking, (0, 0), Arc::default(), None)
    }

    #[test]
    fn pr3_each_started_renderer_says_what_it_runs_on_and_asks_with_the_setting() {
        let heard: Arc<Mutex<Vec<GraphicsState>>> = Arc::default();
        let into = Arc::clone(&heard);
        let client = RendererClient::with_vulkan(
            GpuRequest::Ranking,
            VulkanDriverSetting::Dozen,
            Some(Box::new(move |state: &GraphicsState| {
                into.lock().unwrap().push(state.clone())
            })),
            (0, 0),
            Arc::default(),
            None,
        );
        let start = RendererHandler::start(&*client);
        assert_eq!(
            crate::words::vulkan_driver_of(&start),
            VulkanDriverSetting::Dozen
        );
        let mut started = Started::default();
        crate::words::report_vulkan_driver(
            &mut started,
            crate::vulkan_driver::DriverOutcome::None,
            "install the pack",
        );
        RendererHandler::connected(&*client, &started, &RendererLink::detached());
        assert_eq!(
            *heard.lock().unwrap(),
            vec![GraphicsState::Unavailable("install the pack".into())]
        );
    }

    #[test]
    fn nfr5_the_renderers_lost_device_reaches_the_window_manager_across_the_processes() {
        let client = client();
        let link = RendererLink::detached();
        // Before, the window manager read 0 from a renderer in another process, whatever it did.
        assert_eq!(DisplayPresenter::device_generation(&*client), 0);
        let lost = DeviceState {
            losses: 1,
            generation: 0,
        };
        RendererHandler::message(&*client, Body::DeviceState(lost), &link);
        let at_loss = DisplayPresenter::device_generation(&*client);
        assert_ne!(at_loss, 0, "the loss is a change at once");
        let made = DeviceState {
            losses: 1,
            generation: 1,
        };
        RendererHandler::message(&*client, Body::DeviceState(made), &link);
        assert_ne!(DisplayPresenter::device_generation(&*client), at_loss);
    }

    #[test]
    fn nfr5_a_restarted_renderers_counts_from_zero_still_change_what_is_followed() {
        let client = client();
        let link = RendererLink::detached();
        let mut seen = vec![DisplayPresenter::device_generation(&*client)];
        for (losses, generation) in [(1, 0), (1, 1), (1, 0)] {
            let state = DeviceState { losses, generation };
            RendererHandler::message(&*client, Body::DeviceState(state), &link);
            seen.push(DisplayPresenter::device_generation(&*client));
        }
        assert!(seen.windows(2).all(|pair| pair[1] != pair[0]));
    }

    #[test]
    fn nfr5_the_log_says_whether_the_device_was_lost_or_made_again() {
        let lost = describe_device_state(&DeviceState {
            losses: 2,
            generation: 1,
        });
        assert!(lost.contains("lost (loss 2)"), "{lost}");
        let made = describe_device_state(&DeviceState {
            losses: 2,
            generation: 2,
        });
        assert!(
            made.contains("made its GPU device again (number 2"),
            "{made}"
        );
    }

    /// A connection as the window manager is given one, which nobody writes to.
    fn pipe() -> OwnedHandle {
        std::fs::File::open("NUL").unwrap().into()
    }

    #[test]
    fn l_fr4_a_renderer_is_wanted_while_a_program_of_the_guest_is_connected() {
        let client = client();
        let link = RendererLink::detached();
        let bell = Bell::new();
        client.ring_on_want_change(&bell);
        assert!(!client.wanted());
        // The commands of a program do not keep it: they end with the program.
        client.stream_came(GraphicsStreamKind::Command, pipe());
        assert!(!client.wanted());
        client.stream_came(GraphicsStreamKind::ProcessPipe, pipe());
        assert!(client.wanted());
        let ended = |stream| Body::GuestStreamEnded(GuestStreamEnded { stream });
        client.message(ended(1), &link);
        assert!(client.wanted());
        client.message(ended(2), &link);
        assert!(!client.wanted());
        let mut seen = 0;
        assert!(bell.wait(&mut seen), "nobody was told");
    }

    #[test]
    fn l_fr4_programs_that_wait_have_the_next_renderer_and_those_of_the_last_do_not() {
        let client = client();
        for _ in 0..2 {
            client.stream_came(GraphicsStreamKind::ProcessPipe, pipe());
        }
        // The renderer took the first and has not said so of the second.
        client.lock().streams.give(|_| true);
        client.message(
            Body::GuestStreamTaken(GuestStreamTaken { stream: 1 }),
            &RendererLink::detached(),
        );
        client.disconnected();
        assert_eq!(client.lock().programs, HashSet::from([2]));
        client.forget_streams();
        assert!(!client.wanted());
    }
}
