//! The graphics renderer's program on Windows: a subsystem's `main` calls [`run`].
//!
//! It dials the window manager that started it (`--window-manager <place>`), starts the
//! gfxstream renderer linked into it on the GPU the window manager's `Start` asks for, and
//! serves the guest's graphics streams the window manager takes and hands over. Each display's
//! frame is copied on the GPU into the texture the window manager hands over (its NT handle
//! duplicated into this process), and the window manager is told once the copy is done. Where the
//! Vulkan driver refuses those textures, each frame is read back to memory and written into a
//! section the window manager hands over instead.
//!
//! A window manager that stops the renderer, or says the guest it served is gone, ends it at once.
//! One that ends without a word (it crashed, or was ended from outside) leaves it waiting where
//! [`Program::adopted`] listens for the next window manager, for [`ADOPTION_WAIT`]: the guest's
//! streams and everything its processes made here stay, so the guest's apps keep drawing their
//! text, images and icons after the window manager restarts. When no window manager takes it over
//! in that time, or the subsystem has no such place, it ends, so a renderer is never left holding
//! the guest's graphics streams for nobody.
//!
//! [`ADOPTION_WAIT`]: crate::supervise::ADOPTION_WAIT

use std::collections::HashMap;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsx_base::loaded_modules::host::loaded as loaded_modules;
use dsx_base::loaded_modules::ModuleWatch;
use dsx_gfx_sys::EntryPoints;
use dsx_hal::render_gpu::request::GpuRequest;
use dsx_process::link_listener::{handed, Carries};
use dsx_protocol::renderer::types::{
    envelope::Body, FrameDone, FramePath, GuestStream, GuestStreamEnded, GuestStreamTaken, Note,
    Start, Started,
};
use dsx_protocol::renderer::{decode_body, send};
use dsx_transport::{Connection, Listener, TransportError};
use dsx_window::compositor::frame_display::task_display;
use dsx_window::compositor::frame_section::FrameView;
use dsx_window::compositor::log::renderer_log_through;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use crate::adapter::{DisplayPresenter, DisplaySink, GfxstreamAdapter};
use crate::names::names;
use crate::supervise::{
    address_from, adopted_started, adoption_refusal, adoption_wait, device_costs_line,
    follow_device_state, kind_told, open_renderer, parse_device_costs, renderer_memory_line,
    spare_given_back_line, HeldTargets, RendererProcessMemory, ServedVm, WindowManagerLeft,
    WindowManagerLink, WINDOW_MANAGER_ARGUMENT,
};
use crate::vulkan_driver::{self, DriverOutcome};
use crate::words::{report_gpu, report_vulkan_driver, request_of, vulkan_driver_of};
use crate::{GraphicsRenderer, GraphicsStreamKind};

/// Listens for a window manager that takes this renderer over.
pub type Adopted = fn() -> Option<Box<dyn Listener>>;

/// What a subsystem's renderer program is.
pub struct Program {
    /// What it calls itself in its handshake, with its version.
    pub build: String,
    /// The gfxstream renderer linked into it (`dsx_gfx_sys::linked!`). A program built without it
    /// passes `None`, and its windows show no frames.
    pub renderer: Option<&'static EntryPoints>,
    /// Calls the window manager at the place it was started with.
    pub connect: fn(&str) -> Result<Box<dyn Connection>, String>,
    /// Listens for the next window manager, where one takes over the renderer of one that ended
    /// without a word.
    pub adopted: Option<Adopted>,
    /// The most graphics memory the user's settings let the guest have, 0 for no such limit.
    pub cap: fn() -> u64,
    /// Where the list of every live color buffer goes at each of the window manager's memory
    /// requests, for a subsystem whose diagnostics take it.
    pub color_buffers: fn() -> Option<PathBuf>,
}

/// Ends this process at once with `code`, without running the libraries' shutdown: a driver
/// that hangs or crashes in its teardown must not keep a renderer whose window manager is
/// gone.
fn end_now(code: u32) -> ! {
    // SAFETY: ends this process.
    unsafe {
        TerminateProcess(GetCurrentProcess(), code);
    }
    std::process::exit(code as i32)
}

/// Where each display's frames go: asks the window manager for the texture, and tells it
/// once the frame is there.
pub struct RemoteSink {
    link: Arc<WindowManagerLink>,
    held: Mutex<HeldTargets<isize>>,
    /// The sections read-back frames go into, by their handle, mapped once while held.
    views: Mutex<HashMap<isize, FrameView>>,
    /// The rows each display's frames start below the top of its textures, where there are any.
    tops: Mutex<HashMap<u32, u32>>,
    /// Told of each display's handle just before it is closed: what the renderer imported from
    /// it goes then, and the handle's value may name another texture afterwards.
    let_go: LetGo,
}

/// What [`RemoteSink`] tells the renderer of: a display, and the handle of a texture it held.
pub type LetGo = Box<dyn Fn(u32, isize) + Send + Sync>;

fn close(handle: isize) {
    // SAFETY: a handle the window manager duplicated into this process, closed once.
    unsafe { CloseHandle(handle as HANDLE) };
}

impl RemoteSink {
    pub fn new(link: Arc<WindowManagerLink>, let_go: LetGo) -> RemoteSink {
        RemoteSink {
            link,
            // Every texture the window has now, since its frames take turns between them. The
            // first of a new set (a resize) closes those before it, once it is open.
            held: Mutex::new(HeldTargets::new()),
            views: Mutex::new(HashMap::new()),
            tops: Mutex::new(HashMap::new()),
            let_go,
        }
    }

    /// Lets go of a texture's or a section's handle, of what the renderer imported from it for
    /// `display_id`, and of this process's view of a section.
    fn release(&self, display_id: u32, handle: isize) {
        (self.let_go)(display_id, handle);
        self.views
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle);
        close(handle);
    }

    /// The window manager that gave the textures is gone: every display lets go of its texture,
    /// in `presenter` first and then here. The next window manager numbers its textures from 1
    /// again and makes new ones, and a texture kept under an old number, or an old handle value
    /// a new handle took, would have the frames written where nothing shows them.
    pub fn release_all(&self, presenter: &dyn DisplayPresenter) {
        let displays = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .displays();
        for display_id in displays {
            presenter.forget_display(display_id);
            self.forget(display_id);
        }
    }

    /// How many displays (task windows) hold a texture of the window manager's now.
    pub fn windows(&self) -> usize {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .displays()
            .len()
    }

    /// The frames of `display_id` start `rows` rows below the top of its textures from now on.
    pub fn set_top(&self, display_id: u32, rows: u32) {
        let mut tops = self.tops.lock().unwrap_or_else(|e| e.into_inner());
        tops.insert(display_id, rows);
    }

    /// No window shows `display_id` now: its textures' handles go.
    pub fn forget(&self, display_id: u32) {
        (self.tops.lock().unwrap_or_else(|e| e.into_inner())).remove(&display_id);
        let released = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forget(display_id);
        for handle in released {
            self.release(display_id, handle);
        }
    }
}

impl DisplaySink for RemoteSink {
    fn target(&self, display_id: u32, width: u32, height: u32) -> Option<isize> {
        let display = task_display(display_id);
        let held = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .held(display);
        // No answer in time: this frame is dropped, and the texture held stays for the next.
        let target = self.link.target(display_id, width, height, true, held)?;
        let (write, release) =
            self.held
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(display, &target, |target| {
                    (target.handle != 0).then_some(target.handle as usize as isize)
                });
        for old in release {
            self.release(display_id, old);
        }
        write
    }

    fn set(&self, display_id: u32) -> u32 {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set(display_id)
    }

    fn frame(&self, display_id: u32, content: (u32, u32)) {
        let display_id = task_display(display_id);
        let current = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current(display_id);
        if let Some((texture_id, _)) = current {
            self.link.send(Body::FrameDone(FrameDone {
                display_id,
                texture_id,
                width: content.0,
                height: content.1,
            }));
        }
    }

    fn pixels(&self, display_id: u32, width: u32, height: u32, rgba: &[u8]) {
        let display = task_display(display_id);
        let above = (self.tops.lock().unwrap_or_else(|e| e.into_inner()))
            .get(&display)
            .copied()
            .unwrap_or(0);
        let height = height + above;
        let held = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .held(display);
        // No answer in time: this frame is dropped, and the section held stays for the next.
        let Some(target) = self.link.target(display_id, width, height, false, held) else {
            return;
        };
        let (write, release) =
            self.held
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(display, &target, |target| {
                    (target.handle != 0).then_some(target.handle as usize as isize)
                });
        for old in release {
            self.release(display_id, old);
        }
        let Some(section) = write else {
            return;
        };
        let written = {
            let mut views = self.views.lock().unwrap_or_else(|e| e.into_inner());
            let view = match views.entry(section) {
                std::collections::hash_map::Entry::Occupied(view) => view.into_mut(),
                std::collections::hash_map::Entry::Vacant(slot) => match FrameView::map(section) {
                    Ok(view) => slot.insert(view),
                    Err(why) => {
                        self.link
                            .note(&format!("display {display}'s read-back frame: {why}"));
                        return;
                    }
                },
            };
            view.write_below(above as usize * width as usize * 4, rgba)
        };
        if written {
            self.frame(display_id, (width, height));
        }
    }

    /// `None`: the rows are here, in `pixels`, which writes them into the window manager's
    /// section itself.
    fn pixel_target(&self, _display_id: u32, _width: u32, _height: u32) -> Option<isize> {
        None
    }
}

/// This process's working set and private commit, in KiB.
fn own_memory_kb() -> (Option<u64>, Option<u64>) {
    // SAFETY: plain counters, zero until filled.
    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    counters.cb = size;
    // SAFETY: our own process's pseudo handle, and counters of the size given; the extended
    // counters start with the plain ones.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            size,
        )
    };
    if ok == 0 {
        return (None, None);
    }
    (
        Some(counters.WorkingSetSize as u64 / 1024),
        Some(counters.PrivateUsage as u64 / 1024),
    )
}

/// Writes every live color buffer, as the renderer lists it, to `path`. It is rewritten at each of
/// the window manager's memory requests, and its first line says when.
fn save_color_buffers(adapter: &GfxstreamAdapter, path: Option<PathBuf>) -> Result<(), String> {
    let Some((path, list)) = path.zip(adapter.color_buffer_list()) else {
        return Ok(());
    };
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let text = format!(
        "# The graphics renderer's color buffers (pid {}), at {seconds} seconds after 1970 UTC.
{list}",
        std::process::id()
    );
    let temporary = path.with_extension("txt.new");
    std::fs::write(&temporary, text).map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|e| e.to_string())
}

/// What this process holds, with the renderer's own count.
fn memory(adapter: &GfxstreamAdapter) -> RendererProcessMemory {
    let (working_set_kb, private_kb) = own_memory_kb();
    RendererProcessMemory::of_this_process(working_set_kb, private_kb, adapter.counted_memory())
}

/// The log line that says whose this renderer's memory is: its GPU memory by the device it is
/// on, and its committed memory by owner (heaps, the driver's write-combined pools, thread
/// stacks, the loaded modules' data), headed by whether a guest process or a task window is
/// there. With neither, it is what the renderer costs at rest.
fn memory_by_owner(
    adapter: &GfxstreamAdapter,
    sink: &RemoteSink,
    held: &RendererProcessMemory,
) -> String {
    let floor = crate::committed::floor(held.held.private_kb);
    let guest_processes = held.counted.map_or(0, |counted| counted.guest_processes);
    renderer_memory_line(
        adapter.counted_owners().as_ref(),
        &floor,
        guest_processes,
        sink.windows(),
    )
}

/// Gives back the memory the renderer is not using: when no task window is shown, once the
/// start of the windows shown has settled, and when they are still. The guest's surfaces stay,
/// so a window shows at once; pages its next frame touches come back from the standby list,
/// and what only an app's start touched (its new Vulkan device, the pipelines its driver
/// compiled) stays out. First the backend trims what its command pool's buffers grew to and
/// compacts every heap (the driver's own heaps too); returns the line that says what that gave
/// back, when the backend can.
fn give_back(adapter: &GfxstreamAdapter) -> Option<String> {
    let spare = adapter.give_back_spare();
    dsx_base::heap::compact();
    // SAFETY: our own process's pseudo handle.
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
    spare.map(|(before, after)| spare_given_back_line(before, after))
}

/// The line that names what the guest processes' Vulkan devices cost beside their allocations,
/// when the backend can say and a guest process has a device.
fn device_costs(adapter: &GfxstreamAdapter) -> Option<String> {
    let text = adapter.device_costs()?;
    device_costs_line(&parse_device_costs(&text))
}

/// Serves a connection of the guest's that the window manager took and gave to this process.
fn serve_given(
    renderer: &Arc<GfxstreamAdapter>,
    given: GuestStream,
    link: &Arc<WindowManagerLink>,
) {
    if given.handle == 0 {
        return;
    }
    // SAFETY: the window manager duplicated the handle into this process for it to own.
    let pipe = unsafe { OwnedHandle::from_raw_handle(given.handle as usize as _) };
    let (kind, stream) = (kind_told(given.kind()), given.stream);
    let (renderer, noting) = (Arc::clone(renderer), Arc::clone(link));
    let serve = move || match kind {
        GraphicsStreamKind::Memory => renderer.take_memory(pipe),
        GraphicsStreamKind::Command | GraphicsStreamKind::App | GraphicsStreamKind::ProcessPipe => {
            let stream = handed(pipe, Carries::Bytes).map_err(|why| why.to_string())?;
            renderer.serve_stream(kind, stream)
        }
    };
    let served = thread::Builder::new()
        .name(names().thread("stream"))
        .spawn(move || {
            if let Err(why) = serve() {
                noting.note(&format!("a stream of the guest's ended: {why}"));
            }
            noting.send(Body::GuestStreamEnded(GuestStreamEnded { stream }));
        });
    match served {
        Ok(_) => {
            link.send(Body::GuestStreamTaken(GuestStreamTaken {
                stream: given.stream,
            }));
        }
        Err(why) => link.note(&format!("a stream of the guest's has no thread: {why}")),
    }
}

/// Runs the renderer `program` for the window manager `args` names. Never returns: the process
/// ends when its window manager does.
pub fn run(program: &Program, args: &[String]) -> ! {
    let began = Instant::now();
    let own = names().program;
    let Some(place) = address_from(args) else {
        eprintln!(
            "{own} draws the graphics of the guest's apps; the window manager starts it \
             ({WINDOW_MANAGER_ARGUMENT} <place>)"
        );
        end_now(2);
    };
    let mut connection = match (program.connect)(&place) {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("{own}: the window manager at {place} cannot be reached: {error}");
            end_now(3);
        }
    };
    let start = match open_renderer(&mut *connection, &program.build) {
        Ok(start) => start,
        Err(why) => {
            eprintln!("{own}: {why}");
            end_now(4);
        }
    };
    let Some(sender) = connection.try_clone_sender() else {
        end_now(5);
    };
    let link = WindowManagerLink::new(sender);
    // gfxstream's lines, and a panic in this process, go to the window manager's log, so the
    // reason a renderer ended is there even when the process then ends.
    let forward = Arc::clone(&link);
    renderer_log_through(Box::new(move |severity: u8, message: &str| {
        forward.renderer_log(severity, message);
    }));
    let panics = Arc::clone(&link);
    std::panic::set_hook(Box::new(move |info| {
        let thread = thread::current();
        let location = info
            .location()
            .map(|at| format!(" at {}:{}", at.file(), at.line()))
            .unwrap_or_default();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|text| text.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic".to_string());
        panics.note(&format!(
            "panic in thread '{}'{location}: {message}",
            thread.name().unwrap_or("unnamed")
        ));
    }));
    // The renderer's threads carry every frame.
    if let Err(why) = dsx_window::scheduling::raise_this_process() {
        link.note(&why);
    }

    // Which libraries each stage of the start loads, so the log shows what brought in a
    // driver the renderer does not render with.
    let mut modules = ModuleWatch::new(loaded_modules());

    let greeted = began.elapsed();
    // Which Vulkan: a native driver, or Dozen from the Compatibility Pack where no GPU has
    // one. What the choice needs of the Vulkan loader goes into this process's environment
    // before gfxstream loads the loader, and nowhere else. The loader is kept to the GPU's own
    // driver where that finds the GPU, so another GPU's driver is never loaded here.
    let vulkan = vulkan_driver_of(&start);
    let asked = request_of(&start);
    let (found, select, drivers) = vulkan_driver::look_for(vulkan, &asked);
    let mut plan = vulkan_driver::plan(vulkan, &found, &asked);
    if let (Some(select), GpuRequest::Luid(luid)) = (select.as_deref(), &asked) {
        if vulkan_driver::keep_only(&mut plan, select) {
            link.note(&vulkan_driver::narrowed_note(&found, select, *luid));
        }
    }
    for (name, value) in &plan.env {
        std::env::set_var(name, value);
    }
    if let Some(line) = modules.note("looking at the Vulkan drivers", loaded_modules()) {
        link.note(&line);
    }
    let request = plan.request.clone().unwrap_or_else(|| request_of(&start));
    let looked = began.elapsed();
    let adapter = Arc::new(match program.renderer {
        // Nothing to run on: gfxstream would only fail, or settle on a device that cannot
        // take the windows' textures.
        _ if plan.outcome == DriverOutcome::None => {
            GfxstreamAdapter::without_backend(plan.reason.clone())
        }
        Some(renderer) => {
            GfxstreamAdapter::on_gpu_with(renderer, &request, &plan.features, (program.cap)())
        }
        None => {
            GfxstreamAdapter::without_backend("this renderer was built without gfxstream".into())
        }
    });
    // gfxstream has an instance of its own now, which keeps the driver it renders with loaded;
    // any other driver the look loaded goes.
    drop(drivers);
    if let Some(line) = modules.note("gfxstream started on its device", loaded_modules()) {
        link.note(&line);
    }
    let made = began.elapsed();
    let mut started = Started {
        process_id: std::process::id(),
        notes: adapter.notes().to_vec(),
        ..Started::default()
    };
    let gpu = adapter.renderer_gpu();
    report_gpu(&mut started, gpu.as_ref());
    let (outcome, reason) = if adapter.is_available() {
        let outcome = vulkan_driver::outcome_for(
            &plan,
            &found,
            gpu.as_ref().map(|gpu| gpu.name.as_str()),
            gpu.as_ref().and_then(|gpu| gpu.luid),
        );
        let reason = if outcome == plan.outcome {
            plan.reason.clone()
        } else {
            format!(
                "{}; but gfxstream took {}, so it renders there",
                plan.reason,
                gpu.as_ref()
                    .map_or("another device", |gpu| gpu.name.as_str())
            )
        };
        (outcome, reason)
    } else if plan.outcome == DriverOutcome::None {
        (DriverOutcome::None, plan.reason.clone())
    } else {
        (
            DriverOutcome::None,
            format!(
                "{}; but gfxstream could not start on it ({}); {}",
                plan.reason,
                adapter.notes().join("; "),
                vulkan_driver::install_guidance()
            ),
        )
    };
    report_vulkan_driver(&mut started, outcome, &reason);
    let renderer = Arc::downgrade(&adapter);
    let sink = Arc::new(RemoteSink::new(
        Arc::clone(&link),
        Box::new(move |display_id, texture| {
            if let Some(renderer) = renderer.upgrade() {
                renderer.let_go_texture(display_id, texture);
            }
        }),
    ));
    let frame_path = if adapter.is_available() {
        let sink = Arc::clone(&sink) as Arc<dyn DisplaySink>;
        let presenting = if start.frames_on_gpu {
            adapter
                .present_displays(Some(sink))
                .map(|()| FramePath::Gpu)
        } else {
            adapter
                .present_read_back(sink)
                .map(|()| FramePath::ReadBack)
        };
        match presenting {
            Ok(path) => path,
            Err(why) => {
                started.notes.push(why);
                FramePath::Nowhere
            }
        }
    } else {
        FramePath::Nowhere
    };
    started.frame_path = frame_path as i32;
    if let Some(line) = modules.note("the frame presentation started", loaded_modules()) {
        link.note(&line);
    }
    started.adapter_luid = DisplayPresenter::adapter_luid(&*adapter)
        .map(|luid| luid.to_vec())
        .unwrap_or_default();
    // What a window manager that takes this renderer over is told it runs on.
    let first_started = started.clone();
    let ready = began.elapsed();
    if send(&mut *connection, Body::Started(started)).is_err() {
        end_now(6);
    }
    // A lost device reaches the window manager the moment the renderer finds it, not when the
    // window manager's own Direct3D device fails, which on the owner's PC was 13 s later.
    let watched = Arc::clone(&adapter);
    let holding = Arc::clone(&adapter);
    if let Err(why) = follow_device_state(
        Arc::clone(&link),
        Box::new(move || (watched.device_losses(), watched.device_generation())),
        Box::new(move || holding.guest_holders()),
        |changed| adapter.on_device_state(changed),
    ) {
        link.note(&format!(
            "the renderer's device state cannot be followed, so the window manager learns of \
             a GPU reset only from its own device: {why}"
        ));
    }

    // Starting left freed memory committed in the heap: the Vulkan probe's instance and
    // drivers, which it unloaded, and what gfxstream and the driver used while they made the
    // device and compiled its pipelines. It goes back now, rather than at the window manager's
    // first idle give-back, and the log says what the renderer holds at rest, by owner.
    dsx_base::heap::compact();
    link.note(&format!(
        "started in {} ms (its window manager answered after {} ms, the Vulkan drivers were \
         looked at after {} ms, gfxstream had its device after {} ms); {}",
        ready.as_millis(),
        greeted.as_millis(),
        looked.as_millis(),
        made.as_millis(),
        memory_by_owner(&adapter, &sink, &memory(&adapter))
    ));

    let mut served = ServedVm::new();

    // Only the installed renderer, which its window manager names on the command line, waits
    // to be taken over: one a test runs inside its own program ends with the test's window
    // manager.
    let adopted =
        (program.adopted).filter(|_| args.iter().any(|arg| arg == WINDOW_MANAGER_ARGUMENT));
    loop {
        let left = serve_window_manager(
            program,
            &mut *connection,
            &link,
            &adapter,
            &sink,
            &mut served,
            &mut modules,
        );
        let Some((wait, listen)) = adoption_wait(left).zip(adopted) else {
            break;
        };
        // The window manager crashed or was ended. The guest's streams, and everything its
        // processes made here, stay; the next window manager takes this renderer over.
        link.lost();
        sink.release_all(&*adapter);
        connection.close();
        match wait_to_be_taken_over(program, listen, wait, &start, &first_started) {
            Some(next) => {
                let Some(sender) = next.try_clone_sender() else {
                    break;
                };
                connection = next;
                link.attach(sender);
                served.adopted();
            }
            None => break,
        }
    }
    link.close();
    end_now(0)
}

/// Waits up to `wait` for the next window manager in this session to take this renderer over,
/// at `listen`: its handshake, and its `Start`, which must ask for what `first` did.
/// Returns its connection once it was told what the renderer runs on (`first_started`), or
/// `None` when none came, or one asks for something else; the renderer then ends, and that
/// window manager starts a fresh one.
fn wait_to_be_taken_over(
    program: &Program,
    listen: Adopted,
    wait: Duration,
    first: &Start,
    first_started: &Started,
) -> Option<Box<dyn Connection>> {
    let mut listener = listen()?;
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let mut connection = match listener.accept(Some(left)) {
            Ok(connection) => connection,
            Err(TransportError::Timeout) => continue,
            Err(_) => return None,
        };
        let Ok(asked) = open_renderer(&mut *connection, &program.build) else {
            continue;
        };
        if let Some(why) = adoption_refusal(first, &asked) {
            let _ = send(
                &mut *connection,
                Body::Note(Note {
                    text: format!(
                        "the renderer that kept running after the last window manager ended \
                         ends instead of serving this one ({why}); a fresh one starts"
                    ),
                }),
            );
            return None;
        }
        if send(
            &mut *connection,
            Body::Started(adopted_started(first_started)),
        )
        .is_ok()
        {
            return Some(connection);
        }
    }
}

/// Serves one window manager's messages on `connection` until it leaves, and says how.
fn serve_window_manager(
    program: &Program,
    connection: &mut dyn Connection,
    link: &Arc<WindowManagerLink>,
    adapter: &Arc<GfxstreamAdapter>,
    sink: &Arc<RemoteSink>,
    served: &mut ServedVm,
    modules: &mut ModuleWatch,
) -> WindowManagerLeft {
    loop {
        let frame = match connection.recv(None) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => continue,
            Err(_) => return WindowManagerLeft::Lost,
        };
        let Ok(body) = decode_body(&frame) else {
            link.note("the window manager sent something that is not a message; ending");
            return WindowManagerLeft::Stopped;
        };
        let Some(body) = link.take(body) else {
            continue;
        };
        match body {
            Body::GuestVm(guest) => {
                // The kernel this renderer served is gone: a fresh renderer, which the window
                // manager starts at once, serves the next one without what this one kept.
                let told = (!guest.vm_id.is_empty()).then_some(guest.vm_id.as_str());
                if told.is_none() && served.awaits_vm() {
                    // A window manager that took this renderer over and has not looked at
                    // the kernel yet: the guest's streams stay with the kernel served.
                    continue;
                }
                if served.told(told) {
                    let held = memory(adapter);
                    link.note(&format!(
                        "the guest this renderer served is gone; it ends so that the window \
                         manager starts a fresh one for the next one, without the {} MiB of \
                         private memory this one holds; {}",
                        held.held
                            .private_kb
                            .map_or("?".to_string(), |kb| (kb / 1024).to_string()),
                        memory_by_owner(adapter, sink, &held)
                    ));
                    return WindowManagerLeft::VmGone;
                }
            }
            Body::GuestStream(given) => serve_given(adapter, given, link),
            Body::DisplayTop(top) => {
                adapter.set_display_top(top.display_id, top.rows);
                sink.set_top(top.display_id, top.rows);
            }
            Body::ForgetDisplay(forget) => {
                DisplayPresenter::forget_display(&**adapter, forget.display_id);
                sink.forget(forget.display_id);
            }
            Body::MemoryRequest(asked) => {
                if asked.give_back {
                    if let Some(line) = give_back(adapter) {
                        link.note(&line);
                    }
                } else {
                    // Windows are shown, so the working set stays, but what the heap keeps
                    // committed after a freed allocation goes: the window manager asks at its
                    // spare give-backs (a few seconds after a video's decoder closed, and every
                    // five minutes), and a video's uploads left their buffers' worth there.
                    dsx_base::heap::compact();
                }
                let held = memory(adapter);
                link.send(Body::MemoryReport(held.to_report(asked.request)));
                // Whose the GPU memory is and whose the committed memory is, for the window
                // manager's log beside the report, and what the guests' devices cost beside
                // their allocations.
                link.note(&memory_by_owner(adapter, sink, &held));
                if let Some(line) = device_costs(adapter) {
                    link.note(&line);
                }
                // Every color buffer, for the memory snapshot and the diagnostics archive.
                if let Err(why) = save_color_buffers(adapter, (program.color_buffers)()) {
                    link.note(&format!("could not save the color buffer list: {why}"));
                }
                // Libraries the guest's work brought in since the start (a driver's video or
                // Direct3D parts that the first app's frames needed).
                if let Some(line) = modules.note("serving the guest", loaded_modules()) {
                    link.note(&line);
                }
            }
            Body::Stop(_) => return WindowManagerLeft::Stopped,
            _ => {}
        }
    }
}
