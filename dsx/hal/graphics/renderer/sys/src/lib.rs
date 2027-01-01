//! The host graphics renderer's entry points, as `dsx/hal/graphics/renderer/dsx_gfx_backend.h`
//! declares them, for every host.
//!
//! The renderer (gfxstream with the shared core's entry points) is one static library linked into
//! the subsystem's renderer program; nothing is loaded at run time. Its entry points reach the platform crates as an
//! [`EntryPoints`] table: the renderer program makes it with [`linked!`] (built with the `link` feature) and
//! hands it to the renderer's start. The platform crates' own code never names a renderer symbol,
//! so the other programs built from the same crate (the service, the window manager) link none of
//! the renderer and run none of its static initialisers.
//!
//! What the renderer's counts mean in the host's terms (its memory by kind and by owner, the
//! text it lists its allocations in) is read here once, for every host.

use std::ffi::{c_char, c_int, c_void};

use dsx_hal::renderer_memory::{
    Allocations, GuestDevice, GuestHolder, RendererMemory, RendererOwners,
};

/// `dsx_stream_read_fn`: reads up to `count` bytes of a guest stream; -1 once it has ended.
pub type StreamReadFn = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> c_int;
/// `dsx_stream_write_fn`: writes `count` bytes to the guest; a write of nothing from a null
/// buffer closes the stream.
pub type StreamWriteFn = unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> c_int;
/// `dsx_display_target_fn`: the Direct3D 11 texture's shared handle to copy a display's frame
/// into, or null to drop the frame (Windows).
pub type DisplayTargetFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32) -> *mut c_void;
/// `dsx_display_frame_fn`: the frame is in the texture, filling its top-left pixels.
pub type DisplayFrameFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32);
/// `dsx_display_pixels_fn`: a display's frame read back as RGBA rows from the top.
pub type PixelsFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u8);
/// `dsx_display_dmabuf_fn`: one image of a display's ring, exported as a dmabuf (Linux).
pub type DmabufFn =
    unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, c_int, u32, u32, u32, u64) -> c_int;
/// `dsx_display_dmabuf_frame_fn`: a frame is in one image of the ring.
pub type DmabufFrameFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32);
/// `dsx_display_iosurface_fn`: the IOSurface to copy a display's frame into (macOS).
pub type IosurfaceFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32) -> *mut c_void;
/// `dsx_display_iosurface_frame_fn`: the frame is in the surface.
pub type IosurfaceFrameFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32);
/// `dsx_gfx_log_fn`: one of the renderer's warning, error or fatal lines.
pub type LogFn = unsafe extern "C" fn(*mut c_void, c_char, *const c_char);
/// `dsx_gfx_device_state_fn`: the renderer's device was found lost or made again.
pub type DeviceStateFn = unsafe extern "C" fn(*mut c_void);
/// `dsx_gfx_grow_piece_fn`: backs a piece of the shared graphics memory's window.
pub type GrowPieceFn = unsafe extern "C" fn(*mut c_void, u64, u64) -> c_int;
/// `dsx_gfx_shrink_piece_fn`: drops a piece of the window.
pub type ShrinkPieceFn = unsafe extern "C" fn(*mut c_void, u64, c_int);
/// `dsx_gfx_grow_table_fn`: backs a unit of the grants table.
pub type GrowTableFn = unsafe extern "C" fn(*mut c_void, u64) -> c_int;
/// `dsx_gfx_shrink_table_fn`: drops a unit of the grants table.
pub type ShrinkTableFn = unsafe extern "C" fn(*mut c_void, u64, c_int);
/// `dsx_gfx_describe_*`: a text the renderer writes into a buffer, and the bytes it needs.
pub type DescribeFn = unsafe extern "C" fn(*mut c_char, usize) -> usize;

/// The rules for choosing the GPU (`DSX_GFX_GPU_*`).
pub const GPU_RANKING: u32 = 0;
pub const GPU_LUID: u32 = 1;
pub const GPU_INTEGRATED: u32 = 2;
pub const GPU_DISCRETE: u32 = 3;
pub const GPU_NAME: u32 = 4;

/// `dsx_gfx_gpu_info`: the GPU the renderer runs on, and whether it is the one asked for.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GpuInfo {
    pub name: [u8; 256],
    pub device_type: u32,
    pub luid: [u8; 8],
    pub luid_valid: i32,
    /// 1: the GPU asked for; 0: none matched, so ranked; -1: none asked.
    pub preference_matched: i32,
}

impl Default for GpuInfo {
    fn default() -> Self {
        GpuInfo {
            name: [0; 256],
            device_type: 0,
            luid: [0; 8],
            luid_valid: 0,
            preference_matched: -1,
        }
    }
}

impl GpuInfo {
    /// The GPU's name, up to its NUL.
    pub fn name(&self) -> String {
        let len = self
            .name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(self.name.len());
        String::from_utf8_lossy(&self.name[..len]).into_owned()
    }

    /// Whether it is the GPU asked for: `None` when none was asked.
    pub fn matched(&self) -> Option<bool> {
        match self.preference_matched {
            1 => Some(true),
            0 => Some(false),
            _ => None,
        }
    }
}

/// `dsx_gfx_memory_stats`: the renderer's live Vulkan allocations by kind.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct MemoryStats {
    pub device_local_bytes: u64,
    pub host_visible_bytes: u64,
    pub imported_bytes: u64,
    pub largest_bytes: u64,
    pub device_local_count: u32,
    pub host_visible_count: u32,
    pub imported_count: u32,
    pub guest_processes: i32,
}

/// `dsx_gfx_memory_owners`: the same allocations by whose device they are on.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct MemoryOwners {
    pub renderer_bytes: [u64; 3],
    pub guest_bytes: [u64; 3],
    pub largest_guest_device_bytes: [u64; 4],
    pub renderer_count: [u32; 3],
    pub guest_count: [u32; 3],
    pub guest_devices: u32,
    /// Keeps the layout of the backend's struct; never read.
    pub reserved: u32,
}

/// `dsx_gfx_guest_device`: one guest device's allocations.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GuestDeviceCounts {
    pub bytes: [u64; 3],
    pub color_buffer_import_bytes: u64,
    pub grant_bytes: u64,
    /// The renderer's number for the guest process; the name says more.
    pub process: u64,
    pub count: [u32; 3],
    pub color_buffer_imports: u32,
    pub grants: u32,
    pub pid: u32,
    pub name: [u8; 56],
}

impl Default for GuestDeviceCounts {
    fn default() -> Self {
        GuestDeviceCounts {
            bytes: [0; 3],
            color_buffer_import_bytes: 0,
            grant_bytes: 0,
            process: 0,
            count: [0; 3],
            color_buffer_imports: 0,
            grants: 0,
            pid: 0,
            name: [0; 56],
        }
    }
}

/// `dsx_gfx_guest_holder`: a guest process that has something in the renderer.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GuestHolderEntry {
    pub pid: u32,
    pub uid: u32,
    pub device: i32,
    pub color_buffers: i32,
    pub name: [u8; 52],
}

impl Default for GuestHolderEntry {
    fn default() -> Self {
        GuestHolderEntry {
            pid: 0,
            uid: 0,
            device: 0,
            color_buffers: 0,
            name: [0; 52],
        }
    }
}

/// `dsx_gfx_get_guest_holders`.
pub type GuestHoldersFn = unsafe extern "C" fn(*mut GuestHolderEntry, u32, *mut u32) -> c_int;

/// `dsx_gfx_set_shared_graphics_memory4`: the grants table's and the release slots'
/// reservations, how many units of them are backed now, the window's reservation, the cap the
/// settings set on what the window holds (0 for none), the pieces backed now (offsets and
/// lengths), how to back and drop a piece, and how to back and drop a unit of the table.
pub type SetSharedGraphicsMemoryFn = unsafe extern "C" fn(
    *mut u8,
    u64,
    *mut u8,
    u64,
    u64,
    *mut u8,
    u64,
    u64,
    *const u64,
    *const u64,
    u32,
    Option<GrowPieceFn>,
    Option<ShrinkPieceFn>,
    Option<GrowTableFn>,
    Option<ShrinkTableFn>,
    *mut c_void,
) -> c_int;

/// The renderer's entry points. Each field is the linked function itself; what each does is in
/// `dsx_gfx_backend.h`.
#[derive(Clone, Copy)]
pub struct EntryPoints {
    pub select_gpu: unsafe extern "C" fn(u32, *const u8, *const c_char) -> c_int,
    pub get_gpu_info: unsafe extern "C" fn(*mut GpuInfo) -> c_int,
    pub set_log_callback: unsafe extern "C" fn(Option<LogFn>, *mut c_void),
    pub set_program_name: unsafe extern "C" fn(*const c_char),
    pub simulate_device_loss: unsafe extern "C" fn() -> c_int,
    pub device_generation: unsafe extern "C" fn() -> u64,
    pub device_losses: unsafe extern "C" fn() -> u64,
    pub set_device_state_callback: unsafe extern "C" fn(Option<DeviceStateFn>, *mut c_void),
    pub set_renderer_features: unsafe extern "C" fn(*const c_char) -> c_int,
    pub init: unsafe extern "C" fn(u32, u32) -> c_int,
    pub teardown: unsafe extern "C" fn(),
    pub serve_stream: unsafe extern "C" fn(StreamReadFn, StreamWriteFn, *mut c_void) -> c_int,
    pub serve_app_stream: unsafe extern "C" fn(StreamReadFn, StreamWriteFn, *mut c_void) -> c_int,
    pub process_pipe: unsafe extern "C" fn(StreamReadFn, StreamWriteFn, *mut c_void) -> c_int,
    pub on_process_create: unsafe extern "C" fn() -> u64,
    pub on_process_destroy: unsafe extern "C" fn(u64),
    pub set_display_callbacks:
        unsafe extern "C" fn(Option<DisplayTargetFn>, Option<DisplayFrameFn>, *mut c_void) -> c_int,
    pub set_display_pixels_callback: unsafe extern "C" fn(Option<PixelsFn>, *mut c_void) -> c_int,
    pub set_display_dmabuf_callbacks: unsafe extern "C" fn(
        Option<DmabufFn>,
        Option<DmabufFrameFn>,
        Option<PixelsFn>,
        *mut c_void,
    ) -> c_int,
    pub set_display_iosurface_callbacks: unsafe extern "C" fn(
        Option<IosurfaceFn>,
        Option<IosurfaceFrameFn>,
        Option<PixelsFn>,
        *mut c_void,
    ) -> c_int,
    pub forget_display: unsafe extern "C" fn(u32),
    pub set_display_top: unsafe extern "C" fn(u32, u32) -> c_int,
    /// The embedder is about to close a texture's handle it gave for a display.
    pub let_go_texture: unsafe extern "C" fn(u32, *mut c_void),
    pub get_adapter_luid: unsafe extern "C" fn(*mut u8) -> c_int,
    pub get_memory_stats: unsafe extern "C" fn(*mut MemoryStats) -> c_int,
    pub get_memory_owners: unsafe extern "C" fn(*mut MemoryOwners) -> c_int,
    pub get_guest_devices: unsafe extern "C" fn(*mut GuestDeviceCounts, u32, *mut u32) -> c_int,
    pub get_guest_holders: GuestHoldersFn,
    pub describe_color_buffers: DescribeFn,
    pub describe_guest_allocations: DescribeFn,
    pub describe_device_costs: DescribeFn,
    pub give_back_spare: unsafe extern "C" fn(*mut u64, *mut u64) -> c_int,
    pub set_shared_graphics_memory: SetSharedGraphicsMemoryFn,
    /// Where the frame whose display callback is running differs from the frame posted to
    /// that display before it: left, top, right, bottom from the frame's top left. Nonzero when
    /// the guest said; zero when the whole frame may differ. Called only from inside a frame
    /// callback (`DisplayFrameFn`, `DmabufFrameFn`, `IosurfaceFrameFn`).
    pub frame_damage: unsafe extern "C" fn(*mut i32) -> c_int,
}

/// What [`EntryPoints::on_device_state`] calls. One renderer runs in a process, so one call is
/// kept, and the renderer is given no pointer into Rust's memory.
static DEVICE_STATE_CHANGED: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>> =
    std::sync::Mutex::new(None);

unsafe extern "C" fn device_state_trampoline(_context: *mut c_void) {
    // Runs on a renderer thread: it must not unwind into C++.
    let _ = std::panic::catch_unwind(|| {
        let changed = DEVICE_STATE_CHANGED
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(changed) = changed.as_ref() {
            changed();
        }
    });
}

impl EntryPoints {
    /// Names the program the renderer runs in, as the subsystem calls it: the renderer's own
    /// threads are named after it and its lines on standard error start with it. Called before
    /// `init`; a name with a NUL in it leaves the renderer's own.
    pub fn set_program_name(&self, program: &str) {
        let Ok(program) = std::ffi::CString::new(program) else {
            return;
        };
        // SAFETY: the renderer copies the string before the call returns.
        unsafe { (self.set_program_name)(program.as_ptr()) }
    }

    /// Calls `changed` each time the renderer finds its device lost or has made it again, or
    /// [`guest_holders`](Self::guest_holders) lists something else, on the renderer thread that
    /// changed it; `changed` must return at once. Replaces the call given
    /// before.
    pub fn on_device_state(&self, changed: Box<dyn Fn() + Send + Sync>) {
        *DEVICE_STATE_CHANGED
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(changed);
        // SAFETY: the trampoline takes no context and lives as long as the program.
        unsafe {
            (self.set_device_state_callback)(Some(device_state_trampoline), std::ptr::null_mut())
        }
    }

    /// What the renderer holds, as it counts it; `None` when it is not running.
    pub fn memory(&self) -> Option<RendererMemory> {
        let mut stats = MemoryStats::default();
        // SAFETY: `stats` has the layout the renderer fills.
        if unsafe { (self.get_memory_stats)(&mut stats) } != 0 {
            return None;
        }
        Some(renderer_memory(&stats))
    }

    /// The same memory by whose device it is on, with the guest devices that hold the most;
    /// `None` when the renderer is not running.
    pub fn memory_owners(&self) -> Option<RendererOwners> {
        let mut owners = MemoryOwners::default();
        // SAFETY: `owners` has the layout the renderer fills.
        if unsafe { (self.get_memory_owners)(&mut owners) } != 0 {
            return None;
        }
        let mut read = renderer_owners(&owners);
        let mut devices = [GuestDeviceCounts::default(); 4];
        let mut total = 0u32;
        // SAFETY: `devices` holds the 4 entries the call is told it may fill.
        if unsafe { (self.get_guest_devices)(devices.as_mut_ptr(), 4, &mut total) } == 0 {
            read.largest_guest_devices = devices
                .iter()
                .take(total.min(4) as usize)
                .map(guest_device)
                .collect();
        }
        Some(read)
    }

    /// The guest's processes that have something in the renderer.
    pub fn guest_holders(&self) -> Vec<GuestHolder> {
        guest_holders(self.get_guest_holders)
    }

    /// Every live color buffer as text, followed by each allocation on the guests' devices
    /// and why it is not shared; `None` when the renderer is not running.
    pub fn color_buffers(&self) -> Option<String> {
        let colors = describe_text(self.describe_color_buffers)?;
        let allocations = describe_text(self.describe_guest_allocations);
        Some(color_buffers_with_allocations(colors, allocations))
    }

    /// What each guest process's Vulkan device cost beside its allocations, as text; `None`
    /// when the renderer is not running.
    pub fn device_costs(&self) -> Option<String> {
        describe_text(self.describe_device_costs)
    }

    /// The GPU the renderer runs on; `None` when it is not running.
    pub fn gpu_info(&self) -> Option<GpuInfo> {
        let mut info = GpuInfo::default();
        // SAFETY: `info` has the layout the renderer fills.
        (unsafe { (self.get_gpu_info)(&mut info) } == 0).then_some(info)
    }
}

/// The renderer linked into this program, as `&'static EntryPoints`.
///
/// A macro rather than a function: the table it makes names every renderer entry point, so it
/// is compiled into the program that expands it (the renderer program and the tests that play it), which
/// are the only programs given the renderer's archive. Compiled into this crate, the table
/// would share an object file with the code the service and the window manager use from here,
/// and the linker, taking that object for them, would then need every renderer symbol in their
/// links too.
#[cfg(feature = "link")]
#[macro_export]
macro_rules! linked {
    () => {{
        use ::std::ffi::{c_char, c_int, c_void};

        extern "C" {
            fn dsx_gfx_select_gpu(rule: u32, luid: *const u8, name: *const c_char) -> c_int;
            fn dsx_gfx_get_gpu_info(info: *mut $crate::GpuInfo) -> c_int;
            fn dsx_gfx_set_log_callback(cb: Option<$crate::LogFn>, context: *mut c_void);
            fn dsx_gfx_set_program_name(program: *const c_char);
            fn dsx_gfx_simulate_device_loss() -> c_int;
            fn dsx_gfx_device_generation() -> u64;
            fn dsx_gfx_device_losses() -> u64;
            fn dsx_gfx_set_device_state_callback(
                cb: Option<$crate::DeviceStateFn>,
                context: *mut c_void,
            );
            fn dsx_gfx_set_renderer_features(features: *const c_char) -> c_int;
            fn dsx_gfx_init(width: u32, height: u32) -> c_int;
            fn dsx_gfx_teardown();
            fn dsx_gfx_serve_stream(
                read: $crate::StreamReadFn,
                write: $crate::StreamWriteFn,
                user: *mut c_void,
            ) -> c_int;
            fn dsx_gfx_serve_app_stream(
                read: $crate::StreamReadFn,
                write: $crate::StreamWriteFn,
                user: *mut c_void,
            ) -> c_int;
            fn dsx_gfx_process_pipe(
                read: $crate::StreamReadFn,
                write: $crate::StreamWriteFn,
                user: *mut c_void,
            ) -> c_int;
            fn dsx_gfx_on_process_create() -> u64;
            fn dsx_gfx_on_process_destroy(puid: u64);
            fn dsx_gfx_set_display_callbacks2(
                target: Option<$crate::DisplayTargetFn>,
                frame: Option<$crate::DisplayFrameFn>,
                context: *mut c_void,
            ) -> c_int;
            fn dsx_gfx_set_display_pixels_callback(
                pixels: Option<$crate::PixelsFn>,
                context: *mut c_void,
            ) -> c_int;
            fn dsx_gfx_set_display_dmabuf_callbacks(
                dmabuf: Option<$crate::DmabufFn>,
                frame: Option<$crate::DmabufFrameFn>,
                fallback: Option<$crate::PixelsFn>,
                context: *mut c_void,
            ) -> c_int;
            fn dsx_gfx_set_display_iosurface_callbacks(
                target: Option<$crate::IosurfaceFn>,
                frame: Option<$crate::IosurfaceFrameFn>,
                fallback: Option<$crate::PixelsFn>,
                context: *mut c_void,
            ) -> c_int;
            fn dsx_gfx_forget_display(display_id: u32);
            fn dsx_gfx_set_display_top(display_id: u32, rows: u32) -> c_int;
            fn dsx_gfx_let_go_texture(display_id: u32, texture: *mut c_void);
            fn dsx_gfx_get_adapter_luid(luid: *mut u8) -> c_int;
            fn dsx_gfx_get_memory_stats(stats: *mut $crate::MemoryStats) -> c_int;
            fn dsx_gfx_get_memory_owners(owners: *mut $crate::MemoryOwners) -> c_int;
            fn dsx_gfx_get_guest_devices(
                devices: *mut $crate::GuestDeviceCounts,
                capacity: u32,
                total: *mut u32,
            ) -> c_int;
            fn dsx_gfx_get_guest_holders(
                holders: *mut $crate::GuestHolderEntry,
                capacity: u32,
                total: *mut u32,
            ) -> c_int;
            fn dsx_gfx_describe_color_buffers(out: *mut c_char, capacity: usize) -> usize;
            fn dsx_gfx_describe_guest_allocations(out: *mut c_char, capacity: usize) -> usize;
            fn dsx_gfx_describe_device_costs(out: *mut c_char, capacity: usize) -> usize;
            fn dsx_gfx_give_back_spare(before: *mut u64, after: *mut u64) -> c_int;
            #[allow(clippy::too_many_arguments)]
            fn dsx_gfx_frame_damage(rect: *mut i32) -> c_int;
            fn dsx_gfx_set_shared_graphics_memory4(
                grants: *mut u8,
                grants_length: u64,
                slots: *mut u8,
                slots_length: u64,
                table_units: u64,
                window: *mut u8,
                window_length: u64,
                cap: u64,
                piece_offsets: *const u64,
                piece_lengths: *const u64,
                piece_count: u32,
                grow: Option<$crate::GrowPieceFn>,
                shrink: Option<$crate::ShrinkPieceFn>,
                grow_table: Option<$crate::GrowTableFn>,
                shrink_table: Option<$crate::ShrinkTableFn>,
                context: *mut c_void,
            ) -> c_int;
        }

        static ENTRY_POINTS: $crate::EntryPoints = $crate::EntryPoints {
            select_gpu: dsx_gfx_select_gpu,
            get_gpu_info: dsx_gfx_get_gpu_info,
            set_log_callback: dsx_gfx_set_log_callback,
            set_program_name: dsx_gfx_set_program_name,
            simulate_device_loss: dsx_gfx_simulate_device_loss,
            device_generation: dsx_gfx_device_generation,
            device_losses: dsx_gfx_device_losses,
            set_device_state_callback: dsx_gfx_set_device_state_callback,
            set_renderer_features: dsx_gfx_set_renderer_features,
            init: dsx_gfx_init,
            teardown: dsx_gfx_teardown,
            serve_stream: dsx_gfx_serve_stream,
            serve_app_stream: dsx_gfx_serve_app_stream,
            process_pipe: dsx_gfx_process_pipe,
            on_process_create: dsx_gfx_on_process_create,
            on_process_destroy: dsx_gfx_on_process_destroy,
            set_display_callbacks: dsx_gfx_set_display_callbacks2,
            set_display_pixels_callback: dsx_gfx_set_display_pixels_callback,
            set_display_dmabuf_callbacks: dsx_gfx_set_display_dmabuf_callbacks,
            set_display_iosurface_callbacks: dsx_gfx_set_display_iosurface_callbacks,
            forget_display: dsx_gfx_forget_display,
            set_display_top: dsx_gfx_set_display_top,
            let_go_texture: dsx_gfx_let_go_texture,
            get_adapter_luid: dsx_gfx_get_adapter_luid,
            get_memory_stats: dsx_gfx_get_memory_stats,
            get_memory_owners: dsx_gfx_get_memory_owners,
            get_guest_devices: dsx_gfx_get_guest_devices,
            get_guest_holders: dsx_gfx_get_guest_holders,
            describe_color_buffers: dsx_gfx_describe_color_buffers,
            describe_guest_allocations: dsx_gfx_describe_guest_allocations,
            describe_device_costs: dsx_gfx_describe_device_costs,
            give_back_spare: dsx_gfx_give_back_spare,
            set_shared_graphics_memory: dsx_gfx_set_shared_graphics_memory4,
            frame_damage: dsx_gfx_frame_damage,
        };
        &ENTRY_POINTS
    }};
}

/// The text one of the renderer's `dsx_gfx_describe_*` calls writes, or `None` when the
/// renderer is not running.
pub fn describe_text(describe: DescribeFn) -> Option<String> {
    // SAFETY: a null buffer of no bytes only asks for the size.
    let mut needed = unsafe { describe(std::ptr::null_mut(), 0) };
    // What it lists may grow between the two calls: room for a few more lines.
    for _ in 0..3 {
        if needed == 0 {
            return None;
        }
        let mut text = vec![0u8; needed + 4096];
        // SAFETY: `text` has the length the call is given.
        needed = unsafe { describe(text.as_mut_ptr().cast(), text.len()) };
        if needed <= text.len() {
            text.truncate(needed.saturating_sub(1));
            return Some(String::from_utf8_lossy(&text).into_owned());
        }
    }
    None
}

/// The renderer's list of ColorBuffers, followed by each allocation on the guests' devices
/// and why it is not shared, when there are any: the memory snapshot takes the one file.
pub fn color_buffers_with_allocations(colors: String, allocations: Option<String>) -> String {
    match allocations {
        Some(allocations) => {
            format!("{colors}\n# The guest devices' Vulkan allocations.\n{allocations}")
        }
        None => colors,
    }
}

/// A process's name in a fixed field, which ends at its first 0.
fn name_in(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// Every process `list` lists, asked again with room for more while there are more.
fn guest_holders(list: GuestHoldersFn) -> Vec<GuestHolder> {
    let mut entries = vec![GuestHolderEntry::default(); 32];
    loop {
        let mut total = 0u32;
        // SAFETY: `entries` holds as many entries as the call is told it may fill.
        if unsafe { list(entries.as_mut_ptr(), entries.len() as u32, &mut total) } != 0 {
            return Vec::new();
        }
        let total = total as usize;
        if total > entries.len() {
            entries.resize(total, GuestHolderEntry::default());
            continue;
        }
        return entries[..total]
            .iter()
            .map(|entry| GuestHolder {
                name: name_in(&entry.name),
                pid: entry.pid,
                uid: entry.uid,
                device: entry.device != 0,
                color_buffers: entry.color_buffers != 0,
            })
            .collect();
    }
}

/// One guest device as the host's memory report names it.
pub fn guest_device(raw: &GuestDeviceCounts) -> GuestDevice {
    GuestDevice {
        name: name_in(&raw.name),
        pid: raw.pid,
        kb: raw.bytes.iter().sum::<u64>() / 1024,
        color_buffers: Allocations {
            kb: raw.color_buffer_import_bytes / 1024,
            count: raw.color_buffer_imports,
        },
        grants: Allocations {
            kb: raw.grant_bytes / 1024,
            count: raw.grants,
        },
    }
}

/// The renderer's memory by owner, in KiB.
pub fn renderer_owners(owners: &MemoryOwners) -> RendererOwners {
    let kinds = |bytes: &[u64; 3], counts: &[u32; 3]| {
        std::array::from_fn(|kind| Allocations {
            kb: bytes[kind] / 1024,
            count: counts[kind],
        })
    };
    RendererOwners {
        renderer: kinds(&owners.renderer_bytes, &owners.renderer_count),
        guests: kinds(&owners.guest_bytes, &owners.guest_count),
        guest_devices: owners.guest_devices,
        largest_guest_devices_kb: owners
            .largest_guest_device_bytes
            .iter()
            .map(|bytes| bytes / 1024)
            .collect(),
        largest_guest_devices: Vec::new(),
    }
}

/// The renderer's memory by kind, in KiB.
pub fn renderer_memory(stats: &MemoryStats) -> RendererMemory {
    RendererMemory {
        device_local_kb: stats.device_local_bytes / 1024,
        device_local_count: stats.device_local_count,
        host_visible_kb: stats.host_visible_bytes / 1024,
        host_visible_count: stats.host_visible_count,
        imported_kb: stats.imported_bytes / 1024,
        imported_count: stats.imported_count,
        largest_kb: stats.largest_bytes / 1024,
        guest_processes: stats.guest_processes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A renderer's `dsx_gfx_describe_*` that writes one allocation line, as the C side does:
    /// at most `capacity` bytes ended with a 0, and the bytes the whole text needs.
    unsafe extern "C" fn fake_describe_allocations(out: *mut c_char, capacity: usize) -> usize {
        let text = b"device\tprocess\tkind\tbytes\n0x1\tcom.android.settings (pid 981)\t\
                     CPU-mapped\t6684672\n";
        if !out.is_null() && capacity > 0 {
            let n = text.len().min(capacity - 1);
            // SAFETY: `out` holds `capacity` bytes, and at most `capacity` are written.
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), out.cast::<u8>(), n);
                *out.add(n) = 0;
            }
        }
        text.len() + 1
    }

    unsafe extern "C" fn fake_describe_nothing(_out: *mut c_char, _capacity: usize) -> usize {
        0
    }

    #[test]
    fn nfr1_the_guest_allocations_follow_the_color_buffers_in_the_snapshot_file() {
        let allocations = describe_text(fake_describe_allocations).expect("a list");
        assert!(allocations.ends_with("CPU-mapped\t6684672\n"));
        assert_eq!(describe_text(fake_describe_nothing), None);
        let file = color_buffers_with_allocations("# 3 ColorBuffers\n".into(), Some(allocations));
        assert!(file.starts_with("# 3 ColorBuffers\n\n# The guest devices' Vulkan allocations.\n"));
        assert!(file.contains("com.android.settings (pid 981)"));
        // A renderer with no guest allocations leaves the ColorBuffers as they were.
        assert_eq!(
            color_buffers_with_allocations("# 3 ColorBuffers\n".into(), None),
            "# 3 ColorBuffers\n"
        );
    }

    /// A renderer with 40 processes that have something in it.
    unsafe extern "C" fn fake_holders(
        out: *mut GuestHolderEntry,
        capacity: u32,
        total: *mut u32,
    ) -> c_int {
        for i in 0..capacity.min(40) {
            let mut entry = GuestHolderEntry {
                pid: 100 + i,
                uid: 10_000 + i,
                device: 1,
                color_buffers: (i % 2) as i32,
                ..Default::default()
            };
            entry.name[..5].copy_from_slice(b"a.b.c");
            // SAFETY: `out` holds `capacity` entries, and `total` is one number.
            unsafe { out.add(i as usize).write(entry) };
        }
        // SAFETY: as above.
        unsafe { total.write(40) };
        0
    }

    #[test]
    fn nfr5_every_process_with_something_in_the_renderer_is_listed() {
        let holders = guest_holders(fake_holders);
        assert_eq!(holders.len(), 40);
        assert_eq!(
            holders[39],
            GuestHolder {
                name: "a.b.c".into(),
                pid: 139,
                uid: 10_039,
                device: true,
                color_buffers: true,
            }
        );
        assert!(!holders[38].color_buffers);
        assert_eq!(std::mem::size_of::<GuestHolderEntry>(), 68);
    }

    #[test]
    fn pr3_the_renderers_gpu_is_read_with_whether_it_was_asked_for() {
        let mut info = GpuInfo {
            device_type: 1,
            luid: [0x8a, 0x4e, 0x01, 0, 0, 0, 0, 0],
            luid_valid: 1,
            preference_matched: 1,
            ..GpuInfo::default()
        };
        let name = b"Intel(R) Arc(TM) Graphics";
        info.name[..name.len()].copy_from_slice(name);
        assert_eq!(info.name(), "Intel(R) Arc(TM) Graphics");
        assert_eq!(info.matched(), Some(true));
        info.preference_matched = 0;
        assert_eq!(info.matched(), Some(false));
        info.preference_matched = -1;
        assert_eq!(info.matched(), None);
        // The layout matches the backend's `dsx_gfx_gpu_info`.
        assert_eq!(std::mem::size_of::<GpuInfo>(), 256 + 4 + 8 + 4 + 4);
    }

    #[test]
    fn nfr2_the_renderers_memory_count_is_read_by_kind() {
        let stats = MemoryStats {
            device_local_bytes: 64 << 20,
            host_visible_bytes: 8 << 20,
            imported_bytes: 2 << 20,
            largest_bytes: 16 << 20,
            device_local_count: 9,
            host_visible_count: 2,
            imported_count: 1,
            guest_processes: 5,
        };
        let memory = renderer_memory(&stats);
        assert_eq!(memory.device_local_kb, 64 * 1024);
        assert_eq!(memory.host_visible_kb, 8 * 1024);
        assert_eq!(memory.imported_kb, 2 * 1024);
        assert_eq!(memory.largest_kb, 16 * 1024);
        assert_eq!(
            (
                memory.device_local_count,
                memory.host_visible_count,
                memory.imported_count
            ),
            (9, 2, 1)
        );
        assert_eq!(memory.guest_processes, 5);
        // The layout matches the backend's `dsx_gfx_memory_stats`: four 64-bit sizes, then
        // three counts and the process count.
        assert_eq!(std::mem::size_of::<MemoryStats>(), 48);
    }

    #[test]
    fn nfr1_the_renderers_memory_is_read_by_owner() {
        let owners = MemoryOwners {
            renderer_bytes: [300 << 20, 0, 159 << 20],
            guest_bytes: [104 << 20, 116 << 20, 0],
            largest_guest_device_bytes: [60 << 20, 40 << 20, 0, 0],
            renderer_count: [120, 0, 126],
            guest_count: [49, 56, 0],
            guest_devices: 10,
            reserved: 0,
        };
        let read = renderer_owners(&owners);
        assert_eq!(read.renderer[0].kb, 300 * 1024);
        assert_eq!(read.renderer[2].count, 126);
        assert_eq!(read.guests[1].kb, 116 * 1024);
        assert_eq!(read.guest_devices, 10);
        assert_eq!(read.largest_guest_devices_kb, [60 * 1024, 40 * 1024, 0, 0]);
        // The layout matches the backend's `dsx_gfx_memory_owners`: ten 64-bit sizes, then
        // six counts, the device count and a spare.
        assert_eq!(std::mem::size_of::<MemoryOwners>(), 112);
    }

    #[test]
    fn nfr1_a_guest_device_is_read_with_its_process_and_imports() {
        let mut raw = GuestDeviceCounts {
            bytes: [10 << 20, 20 << 20, 30 << 20],
            color_buffer_import_bytes: 12 << 20,
            grant_bytes: 18 << 20,
            color_buffer_imports: 3,
            grants: 5,
            pid: 4321,
            ..Default::default()
        };
        raw.name[..11].copy_from_slice(b"com.example");
        let device = guest_device(&raw);
        assert_eq!(device.name, "com.example");
        assert_eq!(device.pid, 4321);
        assert_eq!(device.kb, 60 * 1024);
        assert_eq!(device.color_buffers.count, 3);
        assert_eq!(device.grants.kb, 18 * 1024);
        // The layout matches the backend's `dsx_gfx_guest_device`: six 64-bit values, six
        // 32-bit values and a 56-byte name.
        assert_eq!(std::mem::size_of::<GuestDeviceCounts>(), 128);
    }
}
