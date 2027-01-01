//! Integration adapter point for the native gfxstream host renderer backend.
//!
//! The gfxstream host renderer remotes guest Vulkan and OpenGL ES calls onto the host Vulkan
//! driver. It is a static library linked into the renderer process (see [`crate::process`]),
//! alone, so a crash in it leaves the window manager and the app windows
//! running; its entry points reach this adapter as the [`EntryPoints`] table that program hands
//! over. This adapter implements [`GraphicsRenderer`] and serves as the integration point
//! between the guest's connections and the native graphics backend.
//!
//! It also hands each display's frames to a [`DisplaySink`]: the renderer asks the sink for
//! a Direct3D 11 texture to copy a display's newest frame into, copies it on the GPU, and
//! tells the sink when it is there. A driver that refuses those textures has the frames read
//! back to memory instead and handed to the sink as pixels ([`DisplaySink::pixels`]).
//!
//! Before the renderer starts, the adapter asks it for the GPU to run on (see
//! [`dsx_hal::render_gpu`]), and afterwards reports which GPU it runs on.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::windows::io::OwnedHandle;
use std::sync::{Arc, Mutex};

use dsx_gfx_sys::EntryPoints;
pub use dsx_gfx_sys::{DisplayFrameFn, DisplayTargetFn, PixelsFn, StreamReadFn, StreamWriteFn};
use dsx_hal::render_gpu::request::{GpuRequest, Luid, RendererGpu};
use dsx_hal::renderer_memory::{GuestHolder, RendererMemory, RendererOwners};
use dsx_protocol::renderer::types::DeviceState;
use dsx_transport::{Closer, Connection, FrameSender};

use crate::lent::{self, KernelGraphics};
use crate::names::names;
use crate::supervise::{device_resets, RendererProcessMemory};
use crate::{GraphicsRenderer, GraphicsStreamKind};

/// Function pointer type for framebuffer post notifications.
pub type PostCallbackFn = unsafe extern "C" fn(
    context: *mut c_void,
    display_id: u32,
    width: c_int,
    height: c_int,
    ydir: c_int,
    format: c_int,
    pixel_type: c_int,
    pixels: *mut u8,
);

/// Function pointer type for color buffer post notifications.
pub type ColorBufferPostFn = unsafe extern "C" fn(context: *mut c_void, color_buffer_id: u32);

pub use dsx_window::compositor::frames::DisplaySink;
use dsx_window::compositor::log::renderer_log;

/// What can hand display frames to a [`DisplaySink`].
pub trait DisplayPresenter: Send + Sync {
    /// Starts handing every display's frames to `sink`, or stops with `None`.
    fn present_displays(&self, sink: Option<Arc<dyn DisplaySink>>) -> Result<(), String>;

    /// The LUID of the GPU the frames are on, so the sink's textures are made on the same one.
    fn adapter_luid(&self) -> Option<[u8; 8]>;

    /// `display_id` lost its window: the renderer lets go of the texture it copies that
    /// display's frames into now, instead of keeping it until a frame that never comes.
    fn forget_display(&self, display_id: u32);

    /// A count that goes up the moment the renderer finds its Vulkan device lost (a GPU
    /// reset) and again once it has made it again; 0 when it cannot say. A change is a GPU
    /// reset.
    fn device_generation(&self) -> u64;

    /// Calls `changed` each time [`device_generation`](Self::device_generation) changes, as
    /// the renderer says so, so the window manager looks then. A presenter that cannot say
    /// calls nothing: its count is read at the window manager's looks, which its own device's
    /// removal and every event bring.
    fn on_device_change(&self, changed: Arc<dyn Fn() + Send + Sync>);

    /// What the renderer's process holds in memory, with the renderer's own count; `None`
    /// when it cannot say.
    fn memory(&self) -> Option<RendererProcessMemory>;

    /// No task window is shown: the renderer gives back the memory it is not using, and says
    /// what it holds after.
    fn give_back(&self) -> Option<RendererProcessMemory>;
}

/// The sink registered with the native backend, kept alive while it is registered.
type SinkBox = Box<Arc<dyn DisplaySink>>;

unsafe extern "C" fn display_target_trampoline(
    context: *mut c_void,
    display_id: u32,
    width: u32,
    height: u32,
) -> *mut c_void {
    if context.is_null() {
        return std::ptr::null_mut();
    }
    let sink = &*(context as *const Arc<dyn DisplaySink>);
    // This is the renderer's presentation thread, which only this callback reaches.
    thread_local!(static RAISED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !RAISED.with(|raised| raised.replace(true)) {
        dsx_window::scheduling::raise_this_thread();
    }
    // A panic must not cross into the renderer; the frame is dropped instead.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sink.target(display_id, width, height)
    }))
    .ok()
    .flatten()
    .map_or(std::ptr::null_mut(), |handle| handle as *mut c_void)
}

unsafe extern "C" fn display_frame_trampoline(
    context: *mut c_void,
    display_id: u32,
    width: u32,
    height: u32,
) {
    if context.is_null() {
        return;
    }
    let sink = &*(context as *const Arc<dyn DisplaySink>);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sink.frame(display_id, (width, height))
    }));
}

unsafe extern "C" fn display_pixels_trampoline(
    context: *mut c_void,
    display_id: u32,
    width: u32,
    height: u32,
    rgba: *const u8,
) {
    if context.is_null() || rgba.is_null() {
        return;
    }
    let sink = &*(context as *const Arc<dyn DisplaySink>);
    let len = width as usize * height as usize * 4;
    // SAFETY: the renderer hands `width` x `height` RGBA pixels, valid during the call.
    let rgba = std::slice::from_raw_parts(rgba, len);
    // A panic must not cross into the renderer; the frame is dropped instead.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sink.pixels(display_id, width, height, rgba)
    }));
}

/// Abstract backend interface to support real native and fake testing backends.
pub trait GfxBackend: Send + Sync {
    /// Serves a connection the guest's kernel lends the renderer memory on, until it ends.
    fn take_memory(&self, pipe: OwnedHandle) -> Result<(), String>;

    /// Serves an accepted command stream (port 5566), an app's where `of_app` says so.
    ///
    /// # Safety
    /// `user_data` must remain valid for the duration of the call.
    unsafe fn serve_stream(
        &self,
        of_app: bool,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String>;

    /// Serves a process pipe connection (port 5567).
    ///
    /// # Safety
    /// `user_data` must remain valid for the duration of the call.
    unsafe fn process_pipe(
        &self,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String>;

    /// Generates a unique process identifier and notifies the backend.
    fn on_process_create(&self) -> u64;

    /// Cleans up graphics objects for the given process identifier.
    fn on_process_destroy(&self, puid: u64);

    /// Registers the per-display presentation callbacks, or stops presenting with `None`.
    ///
    /// # Safety
    /// `context` must stay valid until the callbacks are replaced or removed.
    unsafe fn set_display_callbacks(
        &self,
        callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
        context: *mut c_void,
    ) -> Result<(), String>;

    /// Registers where frames go when the Vulkan driver refuses the textures the presentation
    /// callbacks give: read back to memory and handed to `pixels`. Called after
    /// [`set_display_callbacks`](Self::set_display_callbacks), for the presentation it started.
    ///
    /// # Safety
    /// `context` must stay valid until the callbacks are replaced or removed.
    unsafe fn set_display_fallback(
        &self,
        pixels: Option<PixelsFn>,
        context: *mut c_void,
    ) -> Result<(), String>;

    /// The LUID of the GPU the renderer runs on.
    fn adapter_luid(&self) -> Option<[u8; 8]>;

    /// The GPU the renderer runs on, and whether it is the one asked for.
    fn gpu(&self) -> Option<RendererGpu>;

    /// Lets go of the textures the renderer copies `display_id`'s frames into.
    fn forget_display(&self, display_id: u32);

    /// `display_id`'s frames start `rows` rows below the top of its textures from now on.
    fn set_display_top(&self, display_id: u32, rows: u32);

    /// `texture`, a handle a sink gave for `display_id`, is about to be closed: the renderer
    /// lets go of what it imported from it.
    fn let_go_texture(&self, display_id: u32, texture: isize);

    /// What the renderer holds in memory, as it counts it.
    fn memory(&self) -> Option<RendererMemory>;

    /// The same memory by whose device it is on. `None` from a backend that cannot say.
    fn memory_owners(&self) -> Option<RendererOwners>;

    /// Every live color buffer as tab-separated text, one moment's. `None` from a backend
    /// that cannot say.
    fn color_buffers(&self) -> Option<String>;

    /// What each guest process's Vulkan device cost the renderer beside its allocations, as
    /// tab-separated text ([`crate::supervise::parse_device_costs`]). `None` from a backend
    /// that cannot say.
    fn device_costs(&self) -> Option<String>;

    /// Trims the renderer's command pool and gives back the free memory of every heap, and
    /// returns its private bytes before and after. `None` from a backend that cannot.
    fn give_back_spare(&self) -> Option<(u64, u64)>;

    /// Makes every Vulkan device of the renderer act lost, as a GPU reset leaves them, for a
    /// test. Returns whether the backend could.
    fn simulate_device_loss(&self) -> bool;

    /// How many times the renderer has made its own Vulkan device again after losing it.
    fn device_generation(&self) -> u64;

    /// How many times the renderer found its own Vulkan device lost: it counts up the moment
    /// it does, before the device is made again.
    fn device_losses(&self) -> u64;

    /// Calls `changed` each time [`device_losses`](Self::device_losses) or
    /// [`device_generation`](Self::device_generation) changes. False from a backend that
    /// cannot say.
    fn on_device_state(&self, changed: Box<dyn Fn() + Send + Sync>) -> bool;

    /// The guest's processes that have something in the renderer. A backend that calls
    /// [`on_device_state`](Self::on_device_state)'s `changed` calls it when these change too.
    fn guest_holders(&self) -> Vec<GuestHolder>;
}

/// Writes one of the renderer's lines to the window manager's log. Runs on any renderer
/// thread, and must not unwind into the renderer.
unsafe extern "C" fn renderer_log_trampoline(
    _context: *mut c_void,
    severity: c_char,
    message: *const c_char,
) {
    if message.is_null() {
        return;
    }
    // The renderer passes a NUL-terminated line that lives for the call.
    let message = CStr::from_ptr(message).to_string_lossy();
    let _ = std::panic::catch_unwind(|| {
        renderer_log(severity as u8, &message);
    });
}

/// The renderer linked into this program, started.
pub struct NativeBackend {
    /// The renderer's entry points.
    entry: &'static EntryPoints,
    /// The graphics memory the guest's kernel lends ([`crate::lent`]).
    memory: Arc<KernelGraphics>,
}

/// The renderer this process started, for [`frame_damage`].
static RENDERER_ENTRY: std::sync::OnceLock<&'static EntryPoints> = std::sync::OnceLock::new();

/// Where the frame the renderer is handing over on this thread changed, as the guest said.
fn frame_damage() -> Option<[i32; 4]> {
    let entry = RENDERER_ENTRY.get()?;
    let mut rect = [0i32; 4];
    // SAFETY: called only from inside the renderer's frame callback, on its thread; the
    // renderer writes four integers.
    (unsafe { (entry.frame_damage)(rect.as_mut_ptr()) } != 0).then_some(rect)
}

impl NativeBackend {
    /// Starts the renderer `entry` points at, letting it rank the GPUs itself.
    pub fn start(entry: &'static EntryPoints) -> Result<NativeBackend, String> {
        Self::start_with(entry, &GpuRequest::Ranking, &[], 0).map(|(backend, _)| backend)
    }

    /// Starts the renderer on the GPU `request` asks for, with gfxstream renderer features to
    /// turn on or off (`Name:enabled` or `Name:disabled`) beside the backend's own. Also
    /// returns why the request or the features could not be passed on, when they could not.
    /// `cap` is the most graphics memory the settings let the guest have, 0 for no such limit.
    pub fn start_with(
        entry: &'static EntryPoints,
        request: &GpuRequest,
        features: &[String],
        cap: u64,
    ) -> Result<(NativeBackend, Option<String>), String> {
        // Each frame handed to a window says where it changed, for the desktop's compositor.
        let _ = RENDERER_ENTRY.set(entry);
        dsx_window::compositor::frames::set_frame_damage_source(frame_damage);
        // The renderer's threads and its lines on standard error go by the program's name.
        entry.set_program_name(names().program);
        // SAFETY: each entry point is called as dsx_gfx_backend.h describes it: the log
        // callback and the GPU and features before the start.
        unsafe {
            // Before the start, so what the start says reaches the log too.
            (entry.set_log_callback)(Some(renderer_log_trampoline), std::ptr::null_mut());

            let mut note = select_gpu(entry.select_gpu, request);
            if !features.is_empty() {
                let joined = features.join(",");
                let set = CString::new(joined.as_str())
                    .ok()
                    .map(|text| (entry.set_renderer_features)(text.as_ptr()));
                if set != Some(0) {
                    let why =
                        format!("the renderer could not be given the renderer features {joined}");
                    note = Some(match note {
                        Some(before) => format!("{before}; {why}"),
                        None => why,
                    });
                }
            }

            let ret = (entry.init)(1280, 720);
            if ret != 0 {
                return Err(format!("dsx_gfx_init failed with code {ret}"));
            }

            let backend = NativeBackend {
                entry,
                memory: lent::memory(entry, cap, Arc::new(|line: &str| renderer_log(b'W', line))),
            };
            Ok((backend, note))
        }
    }
}

/// `dsx_gfx_select_gpu`.
type SelectGpuFn = unsafe extern "C" fn(u32, *const u8, *const c_char) -> c_int;

/// Passes `request` to the backend before it starts. Returns why it could not, if it could
/// not; the renderer then ranks the GPUs itself.
///
/// # Safety
/// `select` must be the backend's `dsx_gfx_select_gpu`, called before `dsx_gfx_init`.
unsafe fn select_gpu(select: SelectGpuFn, request: &GpuRequest) -> Option<String> {
    let (no_luid, no_name) = (std::ptr::null(), std::ptr::null());
    let name;
    let (rule, luid, name_ptr) = match request {
        GpuRequest::Ranking => return None,
        GpuRequest::Luid(Luid(bytes)) => (dsx_gfx_sys::GPU_LUID, bytes.as_ptr(), no_name),
        GpuRequest::Integrated => (dsx_gfx_sys::GPU_INTEGRATED, no_luid, no_name),
        GpuRequest::Discrete => (dsx_gfx_sys::GPU_DISCRETE, no_luid, no_name),
        GpuRequest::Named(text) => match CString::new(text.as_str()) {
            Ok(text) => {
                name = text;
                (dsx_gfx_sys::GPU_NAME, no_luid, name.as_ptr())
            }
            Err(_) => return Some(format!("the GPU name {text:?} holds a NUL character")),
        },
    };
    match select(rule, luid, name_ptr) {
        0 => None,
        code => Some(format!(
            "the graphics backend refused the GPU request (dsx_gfx_select_gpu returned              {code}); the renderer ranks the GPUs itself"
        )),
    }
}

impl Drop for NativeBackend {
    fn drop(&mut self) {
        // SAFETY: the renderer was started, and nothing calls it once its backend is dropped.
        unsafe { (self.entry.teardown)() }
    }
}

impl GfxBackend for NativeBackend {
    fn take_memory(&self, pipe: OwnedHandle) -> Result<(), String> {
        lent::connection(&self.memory, pipe)
    }

    unsafe fn serve_stream(
        &self,
        of_app: bool,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String> {
        let serve = match of_app {
            true => self.entry.serve_app_stream,
            false => self.entry.serve_stream,
        };
        let ret = serve(read_cb, write_cb, user_data);
        if ret == 0 {
            Ok(())
        } else {
            Err(format!("dsx_gfx_serve_stream returned code {ret}"))
        }
    }

    unsafe fn process_pipe(
        &self,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String> {
        let ret = (self.entry.process_pipe)(read_cb, write_cb, user_data);
        if ret == 0 {
            Ok(())
        } else {
            Err(format!("dsx_gfx_process_pipe returned code {ret}"))
        }
    }

    fn on_process_create(&self) -> u64 {
        // SAFETY: takes nothing; the renderer is running while its backend lives.
        unsafe { (self.entry.on_process_create)() }
    }

    fn on_process_destroy(&self, puid: u64) {
        // SAFETY: the renderer takes any process ID; one it does not know is ignored.
        unsafe { (self.entry.on_process_destroy)(puid) }
    }

    unsafe fn set_display_callbacks(
        &self,
        callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
        context: *mut c_void,
    ) -> Result<(), String> {
        let (target, frame) = match callbacks {
            Some((target, frame)) => (Some(target), Some(frame)),
            None => (None, None),
        };
        match (self.entry.set_display_callbacks)(target, frame, context) {
            0 => Ok(()),
            code => Err(format!(
                "the graphics backend cannot present displays (dsx_gfx_set_display_callbacks2 \
                 returned {code}); task windows stay empty"
            )),
        }
    }

    unsafe fn set_display_fallback(
        &self,
        pixels: Option<PixelsFn>,
        context: *mut c_void,
    ) -> Result<(), String> {
        match (self.entry.set_display_pixels_callback)(pixels, context) {
            0 => Ok(()),
            code => Err(format!(
                "the graphics backend cannot read frames back (dsx_gfx_set_display_pixels_callback \
                 returned {code}); a driver that refuses the windows' textures leaves them empty"
            )),
        }
    }

    fn adapter_luid(&self) -> Option<[u8; 8]> {
        let mut luid = [0u8; 8];
        // SAFETY: the backend writes at most 8 bytes into `luid`.
        (unsafe { (self.entry.get_adapter_luid)(luid.as_mut_ptr()) } == 0).then_some(luid)
    }

    fn gpu(&self) -> Option<RendererGpu> {
        self.entry.gpu_info().map(|info| renderer_gpu(&info))
    }

    fn forget_display(&self, display_id: u32) {
        // SAFETY: the backend takes any display ID; one it does not know is ignored.
        unsafe { (self.entry.forget_display)(display_id) }
    }

    fn set_display_top(&self, display_id: u32, rows: u32) {
        // SAFETY: the backend takes any display ID.
        if unsafe { (self.entry.set_display_top)(display_id, rows) } != 0 {
            renderer_log(
                b'W',
                "a window's frames start at its top: nothing presents them",
            );
        }
    }

    fn let_go_texture(&self, display_id: u32, texture: isize) {
        // SAFETY: the backend only looks the value up; one it did not import is ignored.
        unsafe { (self.entry.let_go_texture)(display_id, texture as *mut c_void) }
    }

    fn memory(&self) -> Option<RendererMemory> {
        self.entry.memory()
    }

    fn memory_owners(&self) -> Option<RendererOwners> {
        self.entry.memory_owners()
    }

    fn color_buffers(&self) -> Option<String> {
        self.entry.color_buffers()
    }

    fn device_costs(&self) -> Option<String> {
        self.entry.device_costs()
    }

    fn give_back_spare(&self) -> Option<(u64, u64)> {
        let (mut before, mut after) = (0u64, 0u64);
        // SAFETY: two integers the call writes; the renderer is running while its backend
        // lives.
        (unsafe { (self.entry.give_back_spare)(&mut before, &mut after) } == 0)
            .then_some((before, after))
    }

    fn simulate_device_loss(&self) -> bool {
        // SAFETY: takes nothing; the renderer is running while its backend lives.
        unsafe { (self.entry.simulate_device_loss)() == 0 }
    }

    fn device_generation(&self) -> u64 {
        // SAFETY: takes nothing.
        unsafe { (self.entry.device_generation)() }
    }

    fn device_losses(&self) -> u64 {
        // SAFETY: takes nothing.
        unsafe { (self.entry.device_losses)() }
    }

    fn on_device_state(&self, changed: Box<dyn Fn() + Send + Sync>) -> bool {
        self.entry.on_device_state(changed);
        true
    }

    fn guest_holders(&self) -> Vec<GuestHolder> {
        self.entry.guest_holders()
    }
}

fn renderer_gpu(info: &dsx_gfx_sys::GpuInfo) -> RendererGpu {
    RendererGpu {
        name: info.name(),
        luid: (info.luid_valid == 1).then_some(Luid(info.luid)),
        matched: info.matched(),
    }
}

/// What a guest stream's read and write callbacks get as their `user_data`.
///
/// The reader waits for the guest with no time limit, holding `connection`, so an idle stream
/// wakes nothing. A command stream's replies go out on another thread meanwhile, so they go
/// through `sender`, a second handle on the connection; and the renderer ends a stream itself
/// (a write of nothing) through `closer`, which ends the reader's wait.
struct StreamContext<'a> {
    connection: Mutex<&'a mut dyn Connection>,
    sender: Option<Mutex<Box<dyn FrameSender>>>,
    closer: Option<Closer>,
    pending: Mutex<Vec<u8>>,
}

impl<'a> StreamContext<'a> {
    fn new(connection: &'a mut dyn Connection) -> Self {
        let sender = connection.try_clone_sender().map(Mutex::new);
        let closer = connection.closer().ok();
        StreamContext {
            connection: Mutex::new(connection),
            sender,
            closer,
            pending: Mutex::new(Vec::new()),
        }
    }

    /// Why a command stream cannot be served, whose replies come from another thread than
    /// the one that waits for the guest: without a second handle the replies would wait for
    /// the guest's next bytes, and without a closer the renderer could not end the stream.
    fn cannot_serve_replies(&self) -> Option<&'static str> {
        if self.sender.is_none() {
            Some("the connection gives no second handle to send the renderer's replies on")
        } else if self.closer.is_none() {
            Some("the connection cannot be closed from the renderer's reply thread")
        } else {
            None
        }
    }
}

unsafe extern "C" fn stream_read_trampoline(
    user_data: *mut c_void,
    buf: *mut c_void,
    count: usize,
) -> c_int {
    if user_data.is_null() || buf.is_null() || count == 0 {
        return 0;
    }
    let ctx = &*(user_data as *const StreamContext);
    let mut pending = match ctx.pending.lock() {
        Ok(guard) => guard,
        Err(_) => return -1,
    };

    if !pending.is_empty() {
        let n = pending.len().min(count);
        std::ptr::copy_nonoverlapping(pending.as_ptr(), buf as *mut u8, n);
        pending.drain(..n);
        return n as c_int;
    }

    let mut conn = match ctx.connection.lock() {
        Ok(guard) => guard,
        Err(_) => return -1,
    };

    // With no time limit: the thread sleeps until the guest sends, closes the stream, or the
    // renderer closes it (a write of nothing, below). Straight into the renderer's buffer where
    // the transport reads raw bytes: no allocation and no second copy for each read.
    let target = std::slice::from_raw_parts_mut(buf as *mut u8, count);
    if let Some(read) = conn.recv_into(target) {
        return match read {
            Ok(n) if n > 0 => n.min(c_int::MAX as usize) as c_int,
            _ => -1,
        };
    }
    match conn.recv(None) {
        Ok(bytes) => {
            if bytes.is_empty() {
                return -1;
            }
            let n = bytes.len().min(count);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, n);
            if bytes.len() > n {
                pending.extend_from_slice(&bytes[n..]);
            }
            n as c_int
        }
        Err(_) => -1,
    }
}

unsafe extern "C" fn stream_write_trampoline(
    user_data: *mut c_void,
    buf: *const c_void,
    count: usize,
) -> c_int {
    if user_data.is_null() {
        return -1;
    }
    let ctx = &*(user_data as *const StreamContext);
    if buf.is_null() && count == 0 {
        // The renderer ends the stream: a read waiting on it ends at once.
        if let Some(closer) = &ctx.closer {
            closer.close();
        }
        return 0;
    }
    if buf.is_null() || count == 0 {
        return 0;
    }
    let slice = std::slice::from_raw_parts(buf as *const u8, count);
    let sent = if let Some(sender) = &ctx.sender {
        match sender.lock() {
            Ok(mut sender) => sender.send(slice),
            Err(_) => return -1,
        }
    } else {
        match ctx.connection.lock() {
            Ok(mut conn) => conn.send(slice),
            Err(_) => return -1,
        }
    };
    match sent {
        Ok(()) => count as c_int,
        Err(_) => -1,
    }
}

/// Adapter connecting guest graphics streams to the native gfxstream host renderer.
pub struct GfxstreamAdapter {
    backend: Option<Arc<dyn GfxBackend>>,
    /// The sink the backend presents to, boxed so its address stays put while registered.
    sink: Mutex<Option<SinkBox>>,
    /// Why the backend could not be started, or the GPU request not passed on.
    notes: Vec<String>,
}

impl GfxstreamAdapter {
    /// Starts the renderer `entry` points at (the one linked into this program,
    /// `dsx_gfx_sys::linked!`), letting it rank the GPUs itself.
    pub fn new(entry: &'static EntryPoints) -> GfxstreamAdapter {
        Self::on_gpu(entry, &GpuRequest::Ranking)
    }

    /// Like [`new`](Self::new), starting the renderer on the GPU `request` asks for.
    pub fn on_gpu(entry: &'static EntryPoints, request: &GpuRequest) -> GfxstreamAdapter {
        Self::on_gpu_with(entry, request, &[], 0)
    }

    /// An adapter with no backend, for a renderer with nothing to run on: `note` says why.
    pub fn without_backend(note: String) -> GfxstreamAdapter {
        GfxstreamAdapter {
            backend: None,
            sink: Mutex::new(None),
            notes: vec![note],
        }
    }

    /// Like [`on_gpu`](Self::on_gpu), with gfxstream renderer `features` (`Name:disabled`) and
    /// the `cap` of the settings on the guest's graphics memory (0 for none).
    pub fn on_gpu_with(
        entry: &'static EntryPoints,
        request: &GpuRequest,
        features: &[String],
        cap: u64,
    ) -> GfxstreamAdapter {
        let mut notes = Vec::new();
        let backend = match NativeBackend::start_with(entry, request, features, cap) {
            Ok((backend, note)) => {
                notes.extend(note);
                Some(Arc::new(backend) as Arc<dyn GfxBackend>)
            }
            Err(err) => {
                notes.push(format!("the gfxstream renderer did not start: {err}"));
                None
            }
        };
        GfxstreamAdapter {
            backend,
            sink: Mutex::new(None),
            notes,
        }
    }

    /// Creates an adapter configured with a custom or fake backend for testing.
    pub fn with_backend(backend: Arc<dyn GfxBackend>) -> GfxstreamAdapter {
        GfxstreamAdapter {
            backend: Some(backend),
            sink: Mutex::new(None),
            notes: Vec::new(),
        }
    }

    /// Why the backend could not be loaded, or the GPU request not passed on, for the log.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The GPU the renderer runs on, and whether it is the one asked for.
    pub fn renderer_gpu(&self) -> Option<RendererGpu> {
        self.backend.as_ref().and_then(|backend| backend.gpu())
    }

    /// Makes every Vulkan device of the renderer act lost, as a GPU reset leaves them: the
    /// renderer's tests use it. Returns whether the backend could.
    pub fn simulate_device_loss(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.simulate_device_loss())
    }

    /// How many times the renderer has made its own Vulkan device again after losing it.
    pub fn device_generation(&self) -> u64 {
        self.backend
            .as_ref()
            .map_or(0, |backend| backend.device_generation())
    }

    /// How many times the renderer found its own Vulkan device lost.
    pub fn device_losses(&self) -> u64 {
        self.backend
            .as_ref()
            .map_or(0, |backend| backend.device_losses())
    }

    /// Calls `changed` each time the renderer finds its device lost or has made it again.
    /// False when no backend runs or it cannot say.
    pub fn on_device_state(&self, changed: Box<dyn Fn() + Send + Sync>) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.on_device_state(changed))
    }

    /// The guest's processes that have something in the renderer.
    pub fn guest_holders(&self) -> Vec<GuestHolder> {
        self.backend
            .as_ref()
            .map_or_else(Vec::new, |backend| backend.guest_holders())
    }

    /// What the renderer holds in memory, as it counts it; `None` when it cannot say.
    pub fn counted_memory(&self) -> Option<RendererMemory> {
        self.backend.as_ref().and_then(|backend| backend.memory())
    }

    /// The same memory by whose device it is on; `None` when it cannot say.
    pub fn counted_owners(&self) -> Option<RendererOwners> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.memory_owners())
    }

    /// Every live color buffer as text; `None` when it cannot say.
    pub fn color_buffer_list(&self) -> Option<String> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.color_buffers())
    }

    /// What each guest process's Vulkan device cost beside its allocations, as the backend
    /// lists it; `None` when it cannot say.
    pub fn device_costs(&self) -> Option<String> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.device_costs())
    }

    /// Trims the renderer's command pool and gives back the free memory of every heap; its
    /// private bytes before and after, or `None` when the backend cannot.
    pub fn give_back_spare(&self) -> Option<(u64, u64)> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.give_back_spare())
    }

    /// Serves `pipe`, a connection the guest's kernel lends the renderer memory on, until it
    /// ends. Without a backend it ends at once, and the guest's programs send their memory's
    /// content over their streams.
    pub fn take_memory(&self, pipe: OwnedHandle) -> Result<(), String> {
        match &self.backend {
            Some(backend) => backend.take_memory(pipe),
            None => Ok(()),
        }
    }

    /// Whether the graphics backend is available and ready to serve streams.
    pub fn is_available(&self) -> bool {
        self.backend.is_some()
    }
}

impl GfxstreamAdapter {
    /// `display_id`'s frames start `rows` rows below the top of its textures from now on.
    pub fn set_display_top(&self, display_id: u32, rows: u32) {
        if let Some(backend) = &self.backend {
            backend.set_display_top(display_id, rows);
        }
    }

    /// `texture`, a handle a sink gave for `display_id`, is about to be closed: the renderer
    /// lets go of what it imported from it.
    pub fn let_go_texture(&self, display_id: u32, texture: isize) {
        if let Some(backend) = &self.backend {
            backend.let_go_texture(display_id, texture);
        }
    }
}

impl GfxstreamAdapter {
    /// [`present_displays`](DisplayPresenter::present_displays), with every frame read back to
    /// memory, for a driver that is known not to copy into the windows' textures.
    pub fn present_read_back(&self, sink: Arc<dyn DisplaySink>) -> Result<(), String> {
        self.present_displays(None)?;
        let Some(backend) = &self.backend else {
            return Err("the graphics backend is not loaded; task windows stay empty".into());
        };
        let boxed: SinkBox = Box::new(sink);
        let context = &*boxed as *const Arc<dyn DisplaySink> as *mut c_void;
        let mut registered = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `context` points into `boxed`, which `self.sink` keeps until the callbacks
        // are replaced or removed.
        unsafe { backend.set_display_fallback(Some(display_pixels_trampoline), context)? };
        *registered = Some(boxed);
        Ok(())
    }
}

impl DisplayPresenter for GfxstreamAdapter {
    fn present_displays(&self, sink: Option<Arc<dyn DisplaySink>>) -> Result<(), String> {
        let Some(backend) = &self.backend else {
            return Err("the graphics backend is not loaded; task windows stay empty".into());
        };
        let mut registered = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        // The old sink stays alive until the backend has stopped calling it.
        // SAFETY: a null context with no callbacks is always valid.
        let stopped = unsafe { backend.set_display_callbacks(None, std::ptr::null_mut()) };
        *registered = None;
        let Some(sink) = sink else {
            return stopped;
        };
        let boxed: SinkBox = Box::new(sink);
        let context = &*boxed as *const Arc<dyn DisplaySink> as *mut c_void;
        // SAFETY: `context` points into `boxed`, which `self.sink` keeps until the callbacks
        // are replaced or removed.
        unsafe {
            backend.set_display_callbacks(
                Some((display_target_trampoline, display_frame_trampoline)),
                context,
            )?;
        }
        // Frames reach the sink as pixels when the driver refuses its textures. A backend that
        // cannot read back still presents on a driver that takes them, so its refusal does not
        // stop the presentation; the renderer says in the log when a texture is refused.
        // SAFETY: the same context, kept as long as the callbacks above.
        let _ = unsafe { backend.set_display_fallback(Some(display_pixels_trampoline), context) };
        *registered = Some(boxed);
        Ok(())
    }

    fn adapter_luid(&self) -> Option<[u8; 8]> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.adapter_luid())
    }

    fn forget_display(&self, display_id: u32) {
        if let Some(backend) = &self.backend {
            backend.forget_display(display_id);
        }
    }

    fn device_generation(&self) -> u64 {
        // The loss counts at once, the new device again once it is made.
        device_resets(&DeviceState {
            losses: self.device_losses(),
            generation: GfxstreamAdapter::device_generation(self),
        })
    }

    fn memory(&self) -> Option<RendererProcessMemory> {
        Some(RendererProcessMemory {
            process_id: std::process::id(),
            held: Default::default(),
            counted: self.counted_memory(),
        })
    }

    /// Calls nothing: a renderer in the window manager's own process has its count read at
    /// the window manager's looks. The renderer the guest's windows use is a process of its own
    /// ([`crate::client::RendererClient`]), which says so at once.
    fn on_device_change(&self, _changed: Arc<dyn Fn() + Send + Sync>) {}

    /// Only says what it holds: `RendererClient` is the one that gives memory back.
    fn give_back(&self) -> Option<RendererProcessMemory> {
        self.memory()
    }
}

impl Drop for GfxstreamAdapter {
    fn drop(&mut self) {
        if let Some(backend) = &self.backend {
            // SAFETY: removing the callbacks is always valid.
            let _ = unsafe { backend.set_display_callbacks(None, std::ptr::null_mut()) };
        }
    }
}

/// The IDs a renderer without a backend hands out; never 0, which the guest takes as none.
static NEXT_PUID_WITHOUT_BACKEND: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Reads the guest's 4-byte confirmation (100) on a process pipe and answers with a process
/// ID, as gfxstream does, for a renderer that has no backend.
fn answer_process_pipe_without_backend(connection: &mut dyn Connection) -> Result<(), String> {
    let mut confirm = Vec::with_capacity(4);
    while confirm.len() < 4 {
        match connection.recv(None) {
            Ok(bytes) if bytes.is_empty() => {
                return Err("the guest closed its process pipe before confirming".into())
            }
            Ok(bytes) => confirm.extend_from_slice(&bytes),
            Err(error) => return Err(format!("the guest's process pipe failed: {error}")),
        }
    }
    let value = i32::from_le_bytes([confirm[0], confirm[1], confirm[2], confirm[3]]);
    if value != 100 {
        return Err(format!(
            "the guest's process pipe began with {value}, not the confirmation 100"
        ));
    }
    let puid = NEXT_PUID_WITHOUT_BACKEND.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    connection
        .send(&puid.to_le_bytes())
        .map_err(|error| format!("the process ID cannot be sent to the guest: {error}"))
}

impl GraphicsRenderer for GfxstreamAdapter {
    fn serve_stream(
        &self,
        kind: GraphicsStreamKind,
        mut connection: Box<dyn Connection>,
    ) -> Result<(), String> {
        if let Some(backend) = &self.backend {
            match kind {
                GraphicsStreamKind::ProcessPipe => {
                    let mut ctx = StreamContext::new(&mut *connection);
                    let user_data = &mut ctx as *mut StreamContext as *mut c_void;
                    // SAFETY: user_data points to a valid StreamContext on the current stack frame.
                    unsafe {
                        backend.process_pipe(
                            stream_read_trampoline,
                            stream_write_trampoline,
                            user_data,
                        )
                    }
                }
                GraphicsStreamKind::Memory => {
                    Err("the guest's memory is taken as a pipe, not as a stream".into())
                }
                GraphicsStreamKind::Command | GraphicsStreamKind::App => {
                    let mut ctx = StreamContext::new(&mut *connection);
                    if let Some(why) = ctx.cannot_serve_replies() {
                        return Err(format!("a guest's command stream cannot be served: {why}"));
                    }
                    let user_data = &mut ctx as *mut StreamContext as *mut c_void;
                    // SAFETY: user_data points to a valid StreamContext on the current stack frame.
                    unsafe {
                        backend.serve_stream(
                            kind == GraphicsStreamKind::App,
                            stream_read_trampoline,
                            stream_write_trampoline,
                            user_data,
                        )
                    }
                }
            }
        } else {
            // No backend (no Vulkan device, or a renderer that did not start): a guest process still
            // gets its ID at once, as the guest's driver waits for it with nothing else to go
            // on. Its streams are then kept open and drained; nothing is drawn.
            if kind == GraphicsStreamKind::ProcessPipe {
                answer_process_pipe_without_backend(&mut *connection)?;
            }
            while let Ok(n) = connection.recv(None) {
                if n.is_empty() {
                    break;
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_transport::memory;
    use dsx_transport::{Connector, Listener};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    struct TestFakeBackend {
        process_created: AtomicU64,
        process_destroyed: AtomicU64,
        serve_stream_calls: AtomicUsize,
        app_streams: AtomicUsize,
    }

    impl TestFakeBackend {
        fn new() -> Self {
            TestFakeBackend {
                process_created: AtomicU64::new(0),
                process_destroyed: AtomicU64::new(0),
                serve_stream_calls: AtomicUsize::new(0),
                app_streams: AtomicUsize::new(0),
            }
        }
    }

    impl GfxBackend for TestFakeBackend {
        fn let_go_texture(&self, _: u32, _: isize) {
            // This backend presents no displays, so it imports no texture.
        }

        unsafe fn serve_stream(
            &self,
            of_app: bool,
            read_cb: StreamReadFn,
            write_cb: StreamWriteFn,
            user_data: *mut c_void,
        ) -> Result<(), String> {
            self.serve_stream_calls.fetch_add(1, Ordering::Relaxed);
            self.app_streams.fetch_add(of_app.into(), Ordering::Relaxed);
            let mut buf = [0u8; 64];
            let n = read_cb(user_data, buf.as_mut_ptr() as *mut c_void, buf.len());
            if n > 0 {
                let resp = b"pong";
                write_cb(user_data, resp.as_ptr() as *const c_void, resp.len());
            }
            Ok(())
        }

        unsafe fn process_pipe(
            &self,
            read_cb: StreamReadFn,
            write_cb: StreamWriteFn,
            user_data: *mut c_void,
        ) -> Result<(), String> {
            let mut confirm = 0i32;
            let n = unsafe {
                read_cb(
                    user_data,
                    &mut confirm as *mut i32 as *mut c_void,
                    std::mem::size_of::<i32>(),
                )
            };
            if n != std::mem::size_of::<i32>() as c_int || confirm != 100 {
                return Err("invalid confirm code".into());
            }

            let puid = self.on_process_create();
            let sent = unsafe {
                write_cb(
                    user_data,
                    &puid as *const u64 as *const c_void,
                    std::mem::size_of::<u64>(),
                )
            };
            if sent != std::mem::size_of::<u64>() as c_int {
                self.on_process_destroy(puid);
                return Err("failed to send puid".into());
            }

            let mut dummy = [0u8; 8];
            loop {
                let n =
                    unsafe { read_cb(user_data, dummy.as_mut_ptr() as *mut c_void, dummy.len()) };
                if n < 0 {
                    break;
                }
            }

            self.on_process_destroy(puid);
            Ok(())
        }

        fn on_process_create(&self) -> u64 {
            self.process_created.fetch_add(1, Ordering::Relaxed);
            42
        }

        fn on_process_destroy(&self, _puid: u64) {
            self.process_destroyed.fetch_add(1, Ordering::Relaxed);
        }

        fn set_display_top(&self, _: u32, _: u32) {}

        fn take_memory(&self, _pipe: OwnedHandle) -> Result<(), String> {
            Ok(())
        }

        unsafe fn set_display_callbacks(
            &self,
            callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
            context: *mut c_void,
        ) -> Result<(), String> {
            let _ = (callbacks, context);
            Err("this graphics backend does not present displays".into())
        }

        unsafe fn set_display_fallback(
            &self,
            pixels: Option<PixelsFn>,
            context: *mut c_void,
        ) -> Result<(), String> {
            let _ = (pixels, context);
            Err("this graphics backend cannot read frames back".into())
        }

        fn gpu(&self) -> Option<RendererGpu> {
            None
        }

        fn forget_display(&self, display_id: u32) {
            let _ = display_id;
        }

        fn memory(&self) -> Option<RendererMemory> {
            None
        }

        fn memory_owners(&self) -> Option<RendererOwners> {
            None
        }

        fn color_buffers(&self) -> Option<String> {
            None
        }

        fn device_costs(&self) -> Option<String> {
            None
        }

        fn give_back_spare(&self) -> Option<(u64, u64)> {
            None
        }

        fn simulate_device_loss(&self) -> bool {
            false
        }

        fn device_generation(&self) -> u64 {
            0
        }

        fn device_losses(&self) -> u64 {
            0
        }

        fn guest_holders(&self) -> Vec<GuestHolder> {
            Vec::new()
        }

        fn on_device_state(&self, changed: Box<dyn Fn() + Send + Sync>) -> bool {
            let _ = changed;
            false
        }

        fn adapter_luid(&self) -> Option<[u8; 8]> {
            None
        }
    }

    /// A backend that presents one frame for each display it is told to, as the native
    /// backend does when the guest sets a display's color buffer.
    #[derive(Default)]
    struct PresentingBackend {
        callbacks: Mutex<Option<(DisplayTargetFn, DisplayFrameFn, usize)>>,
        forgotten: Mutex<Vec<u32>>,
        let_go: Mutex<Vec<(u32, isize)>>,
    }

    impl PresentingBackend {
        fn post(&self, display_id: u32, width: u32, height: u32) -> Option<isize> {
            self.post_content(display_id, (width, height), (width, height))
        }

        /// A frame of `content` pixels in a ColorBuffer of `buffer` pixels.
        fn post_content(
            &self,
            display_id: u32,
            buffer: (u32, u32),
            content: (u32, u32),
        ) -> Option<isize> {
            let (target, frame, context) = (*self.callbacks.lock().unwrap())?;
            let context = context as *mut c_void;
            let handle = unsafe { target(context, display_id, buffer.0, buffer.1) };
            if handle.is_null() {
                return None;
            }
            unsafe { frame(context, display_id, content.0, content.1) };
            Some(handle as isize)
        }
    }

    impl GfxBackend for PresentingBackend {
        unsafe fn serve_stream(
            &self,
            _: bool,
            _: StreamReadFn,
            _: StreamWriteFn,
            _: *mut c_void,
        ) -> Result<(), String> {
            Ok(())
        }
        unsafe fn process_pipe(
            &self,
            _: StreamReadFn,
            _: StreamWriteFn,
            _: *mut c_void,
        ) -> Result<(), String> {
            Ok(())
        }
        fn on_process_create(&self) -> u64 {
            1
        }
        fn on_process_destroy(&self, _: u64) {}
        unsafe fn set_display_callbacks(
            &self,
            callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
            context: *mut c_void,
        ) -> Result<(), String> {
            *self.callbacks.lock().unwrap() =
                callbacks.map(|(target, frame)| (target, frame, context as usize));
            Ok(())
        }
        fn adapter_luid(&self) -> Option<[u8; 8]> {
            Some([1, 2, 3, 4, 5, 6, 7, 8])
        }
        fn forget_display(&self, display_id: u32) {
            self.forgotten.lock().unwrap().push(display_id);
        }
        fn let_go_texture(&self, display_id: u32, texture: isize) {
            self.let_go.lock().unwrap().push((display_id, texture));
        }

        fn set_display_top(&self, _: u32, _: u32) {}

        fn take_memory(&self, _pipe: OwnedHandle) -> Result<(), String> {
            Ok(())
        }

        unsafe fn set_display_fallback(
            &self,
            pixels: Option<PixelsFn>,
            context: *mut c_void,
        ) -> Result<(), String> {
            let _ = (pixels, context);
            Err("this graphics backend cannot read frames back".into())
        }

        fn gpu(&self) -> Option<RendererGpu> {
            None
        }

        fn memory(&self) -> Option<RendererMemory> {
            None
        }

        fn memory_owners(&self) -> Option<RendererOwners> {
            None
        }

        fn color_buffers(&self) -> Option<String> {
            None
        }

        fn device_costs(&self) -> Option<String> {
            None
        }

        fn give_back_spare(&self) -> Option<(u64, u64)> {
            None
        }

        fn simulate_device_loss(&self) -> bool {
            false
        }

        fn device_generation(&self) -> u64 {
            0
        }

        fn device_losses(&self) -> u64 {
            0
        }

        fn guest_holders(&self) -> Vec<GuestHolder> {
            Vec::new()
        }

        fn on_device_state(&self, changed: Box<dyn Fn() + Send + Sync>) -> bool {
            let _ = changed;
            false
        }
    }

    #[test]
    fn nfr2_a_display_that_lost_its_window_is_forgotten_by_the_renderer() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        DisplayPresenter::forget_display(&adapter, 7);
        assert_eq!(*backend.forgotten.lock().unwrap(), vec![7]);
        // Without a backend there is nothing to forget, and nothing goes wrong.
        let none = GfxstreamAdapter::without_backend("no renderer in this test".into());
        DisplayPresenter::forget_display(&none, 7);
    }

    #[test]
    fn fr58_the_renderer_is_told_of_each_texture_that_is_closed() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        adapter.let_go_texture(7, 0x40);
        assert_eq!(*backend.let_go.lock().unwrap(), vec![(7, 0x40)]);
        GfxstreamAdapter::without_backend("no renderer in this test".into())
            .let_go_texture(7, 0x40);
    }

    /// A sink that shows display 3 only, and records what it was shown.
    #[derive(Default)]
    struct RecordingSink {
        shown: Mutex<Vec<(u32, u32, u32)>>,
        framed: Mutex<Vec<(u32, (u32, u32))>>,
        panic_on: Option<u32>,
    }

    impl DisplaySink for RecordingSink {
        fn target(&self, display_id: u32, width: u32, height: u32) -> Option<isize> {
            if Some(display_id) == self.panic_on {
                panic!("a broken sink");
            }
            self.shown.lock().unwrap().push((display_id, width, height));
            (display_id == 3).then_some(0x1234)
        }
        fn set(&self, display_id: u32) -> u32 {
            // One texture for as long as the sink is there.
            u32::from(display_id == 3)
        }
        fn frame(&self, display_id: u32, content: (u32, u32)) {
            self.framed.lock().unwrap().push((display_id, content));
        }

        fn pixels(&self, display_id: u32, width: u32, height: u32, rgba: &[u8]) {
            let _ = (display_id, width, height, rgba);
        }

        fn pixel_target(&self, display_id: u32, width: u32, height: u32) -> Option<isize> {
            let _ = (display_id, width, height);
            None
        }
    }

    #[test]
    fn fr3_display_frames_reach_the_sink_and_unrouted_ones_are_dropped() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        let sink = Arc::new(RecordingSink::default());
        adapter
            .present_displays(Some(sink.clone() as Arc<dyn DisplaySink>))
            .unwrap();
        assert_eq!(
            DisplayPresenter::adapter_luid(&adapter),
            Some([1, 2, 3, 4, 5, 6, 7, 8])
        );

        assert_eq!(backend.post(3, 720, 1280), Some(0x1234));
        assert_eq!(backend.post(0, 1920, 1080), None);
        assert_eq!(
            *sink.shown.lock().unwrap(),
            vec![(3, 720, 1280), (0, 1920, 1080)]
        );
        assert_eq!(*sink.framed.lock().unwrap(), vec![(3, (720, 1280))]);

        adapter.present_displays(None).unwrap();
        assert_eq!(backend.post(3, 720, 1280), None);
    }

    #[test]
    fn fr4_a_frame_reaches_the_sink_with_its_content_size() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        let sink = Arc::new(RecordingSink::default());
        adapter
            .present_displays(Some(sink.clone() as Arc<dyn DisplaySink>))
            .unwrap();
        // The ColorBuffer stays at the display's size while the task is resized.
        assert_eq!(
            backend.post_content(3, (1920, 1080), (800, 600)),
            Some(0x1234)
        );
        assert_eq!(
            backend.post_content(3, (1920, 1080), (820, 610)),
            Some(0x1234)
        );
        assert_eq!(
            *sink.shown.lock().unwrap(),
            vec![(3, 1920, 1080), (3, 1920, 1080)]
        );
        assert_eq!(
            *sink.framed.lock().unwrap(),
            vec![(3, (800, 600)), (3, (820, 610))]
        );
    }

    #[test]
    fn nfr5_a_panicking_sink_drops_the_frame_instead_of_crossing_into_the_renderer() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        let sink = Arc::new(RecordingSink {
            panic_on: Some(3),
            ..RecordingSink::default()
        });
        adapter
            .present_displays(Some(sink.clone() as Arc<dyn DisplaySink>))
            .unwrap();
        assert_eq!(backend.post(3, 10, 10), None);
        assert!(sink.framed.lock().unwrap().is_empty());
    }

    #[test]
    fn fr3_without_a_backend_there_is_nothing_to_present() {
        let adapter = GfxstreamAdapter::without_backend("no renderer in this test".into());
        let sink = Arc::new(RecordingSink::default());
        assert!(adapter
            .present_displays(Some(sink as Arc<dyn DisplaySink>))
            .is_err());
    }

    #[test]
    fn fr3_a_renderer_that_did_not_start_drains_the_guest_and_does_not_panic() {
        let adapter = GfxstreamAdapter::without_backend("no renderer in this test".into());
        assert!(!adapter.is_available());

        let (mut server, mut client) = memory::pair();
        std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            let _ = conn.send(b"hello");
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::Command, conn);
        assert!(result.is_ok());
    }

    #[test]
    fn pr3_fake_backend_serves_process_pipe() {
        let fake = Arc::new(TestFakeBackend::new());
        let adapter = GfxstreamAdapter::with_backend(fake.clone());
        assert!(adapter.is_available());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            conn.send(&100i32.to_le_bytes()).expect("send confirm");
            let puid_bytes = conn.recv(Some(Duration::from_secs(1))).expect("recv puid");
            assert_eq!(puid_bytes.len(), 8);
            let puid = u64::from_le_bytes(puid_bytes.try_into().unwrap());
            assert_eq!(puid, 42);
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::ProcessPipe, conn);
        assert!(result.is_ok());

        client_thread.join().expect("client thread join");
        assert_eq!(fake.process_created.load(Ordering::Relaxed), 1);
        assert_eq!(fake.process_destroyed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn nfr5_a_renderer_without_a_device_still_gives_a_guest_process_its_id() {
        let adapter = GfxstreamAdapter::without_backend("no Vulkan device".into());
        assert!(!adapter.is_available());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            conn.send(&100i32.to_le_bytes()).expect("send confirm");
            let puid_bytes = conn
                .recv(Some(Duration::from_secs(1)))
                .expect("the renderer answers with the process ID at once");
            assert_eq!(puid_bytes.len(), 8);
            assert_ne!(u64::from_le_bytes(puid_bytes.try_into().unwrap()), 0);
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::ProcessPipe, conn);
        assert!(result.is_ok(), "{result:?}");
        client_thread.join().expect("client thread join");
    }

    #[test]
    fn pr3_fake_backend_serves_command_stream() {
        let fake = Arc::new(TestFakeBackend::new());
        let adapter = GfxstreamAdapter::with_backend(fake.clone());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            conn.send(b"ping").expect("send ping");
            let reply = conn.recv(Some(Duration::from_secs(1))).expect("recv reply");
            assert_eq!(reply, b"pong");
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::Command, conn);
        assert!(result.is_ok());

        client_thread.join().expect("client thread join");
        assert_eq!(fake.serve_stream_calls.load(Ordering::Relaxed), 1);
        assert_eq!(fake.app_streams.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn xfr8_the_renderer_is_told_which_stream_is_an_apps() {
        let fake = Arc::new(TestFakeBackend::new());
        let adapter = GfxstreamAdapter::with_backend(fake.clone());
        for (kind, apps) in [
            (GraphicsStreamKind::App, 1),
            (GraphicsStreamKind::Command, 1),
        ] {
            let (mut server, mut client) = memory::pair();
            // It ends before it says anything.
            let gone = std::thread::spawn(move || {
                client.connect(Duration::from_secs(1)).unwrap().close();
            });
            let conn = server.accept(Some(Duration::from_secs(1))).unwrap();
            gone.join().unwrap();
            adapter.serve_stream(kind, conn).unwrap();
            assert_eq!(fake.app_streams.load(Ordering::Relaxed), apps);
        }
    }

    /// A backend whose command stream counts every read it makes and what each returned,
    /// answers "pong" to the guest's bytes, and, when `ends_itself`, ends the stream itself from
    /// another thread a moment after it starts, as the renderer does when its channel stops.
    #[derive(Default)]
    struct ReadCountingBackend {
        reads: Mutex<Vec<c_int>>,
        ends_itself: bool,
    }

    impl GfxBackend for ReadCountingBackend {
        fn let_go_texture(&self, _: u32, _: isize) {
            // This backend presents no displays, so it imports no texture.
        }

        unsafe fn serve_stream(
            &self,
            _: bool,
            read_cb: StreamReadFn,
            write_cb: StreamWriteFn,
            user_data: *mut c_void,
        ) -> Result<(), String> {
            let ender = self.ends_itself.then(|| {
                let user = user_data as usize;
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(200));
                    // SAFETY: the stream's context lives until this thread is joined below.
                    unsafe { write_cb(user as *mut c_void, std::ptr::null(), 0) }
                })
            });
            let mut buf = [0u8; 64];
            loop {
                let n = read_cb(user_data, buf.as_mut_ptr() as *mut c_void, buf.len());
                self.reads.lock().unwrap().push(n);
                if n < 0 {
                    break;
                }
                if n > 0 {
                    let resp = b"pong";
                    write_cb(user_data, resp.as_ptr() as *const c_void, resp.len());
                }
            }
            if let Some(ender) = ender {
                assert_eq!(ender.join().unwrap(), 0);
            }
            Ok(())
        }

        unsafe fn process_pipe(
            &self,
            _: StreamReadFn,
            _: StreamWriteFn,
            _: *mut c_void,
        ) -> Result<(), String> {
            Ok(())
        }

        fn on_process_create(&self) -> u64 {
            1
        }

        fn on_process_destroy(&self, _: u64) {}

        fn set_display_top(&self, _: u32, _: u32) {}

        fn take_memory(&self, _pipe: OwnedHandle) -> Result<(), String> {
            Ok(())
        }

        unsafe fn set_display_callbacks(
            &self,
            callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
            context: *mut c_void,
        ) -> Result<(), String> {
            let _ = (callbacks, context);
            Err("this graphics backend does not present displays".into())
        }

        unsafe fn set_display_fallback(
            &self,
            pixels: Option<PixelsFn>,
            context: *mut c_void,
        ) -> Result<(), String> {
            let _ = (pixels, context);
            Err("this graphics backend cannot read frames back".into())
        }

        fn gpu(&self) -> Option<RendererGpu> {
            None
        }

        fn forget_display(&self, display_id: u32) {
            let _ = display_id;
        }

        fn memory(&self) -> Option<RendererMemory> {
            None
        }

        fn memory_owners(&self) -> Option<RendererOwners> {
            None
        }

        fn color_buffers(&self) -> Option<String> {
            None
        }

        fn device_costs(&self) -> Option<String> {
            None
        }

        fn give_back_spare(&self) -> Option<(u64, u64)> {
            None
        }

        fn simulate_device_loss(&self) -> bool {
            false
        }

        fn device_generation(&self) -> u64 {
            0
        }

        fn device_losses(&self) -> u64 {
            0
        }

        fn guest_holders(&self) -> Vec<GuestHolder> {
            Vec::new()
        }

        fn on_device_state(&self, changed: Box<dyn Fn() + Send + Sync>) -> bool {
            let _ = changed;
            false
        }

        fn adapter_luid(&self) -> Option<[u8; 8]> {
            None
        }
    }

    #[test]
    fn nfr3_an_idle_guest_stream_wakes_no_read_until_the_guest_sends() {
        let backend = Arc::new(ReadCountingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            // The guest says nothing for a while, as a dozing guest's processes do.
            std::thread::sleep(Duration::from_millis(400));
            conn.send(b"ping").expect("send ping");
            let reply = conn.recv(Some(Duration::from_secs(5))).expect("recv reply");
            assert_eq!(reply, b"pong");
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        adapter
            .serve_stream(GraphicsStreamKind::Command, conn)
            .unwrap();
        client_thread.join().expect("client thread join");
        // One read waited the whole silence and got the guest's bytes; the next ended with the
        // stream. No read came back empty-handed to be asked again.
        assert_eq!(*backend.reads.lock().unwrap(), vec![4, -1]);
    }

    #[test]
    fn nfr3_the_renderer_ending_a_stream_ends_the_read_that_waits_for_the_guest() {
        let backend = Arc::new(ReadCountingBackend {
            ends_itself: true,
            ..Default::default()
        });
        let adapter = GfxstreamAdapter::with_backend(backend.clone());

        let (mut server, mut client) = memory::pair();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let client_thread = std::thread::spawn(move || {
            let _conn = client.connect(Duration::from_secs(1)).expect("connect");
            // The guest sends nothing and keeps its end open until the test is over.
            let _ = done_rx.recv();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let started = Instant::now();
        adapter
            .serve_stream(GraphicsStreamKind::Command, conn)
            .unwrap();
        // The read the renderer's write of nothing ended is the only one.
        assert_eq!(*backend.reads.lock().unwrap(), vec![-1]);
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = done_tx.send(());
        client_thread.join().expect("client thread join");
    }

    /// What the fake `dsx_gfx_select_gpu` was last called with.
    type Selected = (u32, Option<[u8; 8]>, Option<String>);
    static SELECTED: Mutex<Option<Selected>> = Mutex::new(None);

    unsafe extern "C" fn fake_select_gpu(rule: u32, luid: *const u8, name: *const c_char) -> c_int {
        let luid = (!luid.is_null()).then(|| {
            let mut bytes = [0u8; 8];
            std::ptr::copy_nonoverlapping(luid, bytes.as_mut_ptr(), 8);
            bytes
        });
        let name = (!name.is_null()).then(|| CStr::from_ptr(name).to_string_lossy().into_owned());
        *SELECTED.lock().unwrap() = Some((rule, luid, name));
        0
    }

    #[test]
    fn pr3_the_render_gpu_request_reaches_the_backend() {
        let luid = Luid([1, 2, 3, 4, 5, 6, 7, 8]);
        let cases = [
            (
                GpuRequest::Luid(luid),
                (dsx_gfx_sys::GPU_LUID, Some(luid.0), None),
            ),
            (
                GpuRequest::Integrated,
                (dsx_gfx_sys::GPU_INTEGRATED, None, None),
            ),
            (
                GpuRequest::Discrete,
                (dsx_gfx_sys::GPU_DISCRETE, None, None),
            ),
            (
                GpuRequest::Named("RTX".into()),
                (dsx_gfx_sys::GPU_NAME, None, Some("RTX".to_string())),
            ),
        ];
        for (request, expected) in cases {
            *SELECTED.lock().unwrap() = None;
            assert_eq!(unsafe { select_gpu(fake_select_gpu, &request) }, None);
            assert_eq!(SELECTED.lock().unwrap().clone(), Some(expected));
        }

        // Nothing asked: the backend is not called.
        *SELECTED.lock().unwrap() = None;
        assert_eq!(
            unsafe { select_gpu(fake_select_gpu, &GpuRequest::Ranking) },
            None
        );
        assert_eq!(*SELECTED.lock().unwrap(), None);
    }

    #[test]
    fn pr3_the_renderer_reports_its_gpu_and_whether_it_was_asked_for() {
        let mut info = dsx_gfx_sys::GpuInfo {
            device_type: 1,
            luid: [0x8a, 0x4e, 0x01, 0, 0, 0, 0, 0],
            luid_valid: 1,
            preference_matched: 1,
            ..Default::default()
        };
        let name = b"Intel(R) Arc(TM) Graphics";
        info.name[..name.len()].copy_from_slice(name);
        let gpu = renderer_gpu(&info);
        assert_eq!(gpu.name, "Intel(R) Arc(TM) Graphics");
        assert_eq!(gpu.luid, Some(Luid::from_parts(0x0001_4e8a, 0)));
        assert_eq!(gpu.matched, Some(true));

        info.luid_valid = 0;
        info.preference_matched = 0;
        let gpu = renderer_gpu(&info);
        assert_eq!(gpu.luid, None);
        assert_eq!(gpu.matched, Some(false));

        info.preference_matched = -1;
        assert_eq!(renderer_gpu(&info).matched, None);
    }
}
