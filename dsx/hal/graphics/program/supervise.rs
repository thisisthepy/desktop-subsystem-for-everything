//! The graphics renderer in a process of its own, and the window manager that
//! starts it.
//!
//! The renderer (gfxstream) owns the guest's graphics streams and the render GPU, and puts
//! each task's frames into GPU shared textures. A crash in it, or in the GPU driver under it,
//! used to take the window manager and every app window with it. Now only the renderer
//! process ends: the window manager and the app windows stay, the windows keep their last
//! frame, and the window manager starts the renderer again. The guest sees its graphics
//! streams drop and connects again, and the windows draw again when new frames arrive.
//!
//! The other way round, a window manager that ends without stopping its renderer (it crashed,
//! or was ended from outside) leaves the renderer running for [`ADOPTION_WAIT`], and the next
//! window manager takes it over instead of starting a fresh one ([`RendererChild::adopted`],
//! [`WindowManagerLink::attach`]). The guest's streams, and everything the guest's apps made in
//! the renderer, stay as they were.
//!
//! This module holds what every host shares:
//!
//! - [`supervise`]: the window manager's side. It starts the renderer through a
//!   [`RendererLauncher`], checks its handshake, sends [`Start`], hands every message to a
//!   [`RendererHandler`], and starts it again when it ends, waiting longer after each quick
//!   failure ([`RestartBackoff`]). Each end is logged with its reason ([`restart_line`]).
//! - [`WindowManagerLink`]: the renderer's side: its requests for a frame's texture, which
//!   wait for the window manager's answer, and the messages it sends.
//! - [`TextureBook`] and [`HeldTargets`]: which texture each display was given, on each side,
//!   so a texture crosses between the processes once and not with every frame.
//!
//! How a texture crosses (a Direct3D handle, an IOSurface, a dmabuf) is the platform's, in
//! its launcher and handler.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsx_protocol::renderer::types::{
    envelope::Body, DeviceState, GraphicsHolder, GraphicsHolders, GuestStreamKind, MemoryReport,
    Note, RendererLog, Role, Start, Started, Stop, Target, TargetRequest,
};
use dsx_protocol::renderer::{
    decode_body, local_hello, renderer_connect, send_on, window_manager_accept,
};
use dsx_transport::{Closer, Connection, FrameSender, Stop as StopSignal, TransportError};

use crate::held::{floor_line, mib, FloorMemory, HeldMemory};
use crate::names::names;
use crate::GraphicsStreamKind;
use dsx_hal::renderer_memory::RendererMemory;
use dsx_protocol::queue::Bell;
use dsx_window::compositor::frame_ring::RING_MAX;

pub use dsx_hal::renderer_memory::{Allocations, GuestDevice, GuestHolder, RendererOwners};

/// The argument that tells the renderer where its window manager waits:
/// `--window-manager <address>`, where the address is a pipe name (Windows) or a socket's
/// descriptor or path (Linux, macOS).
pub const WINDOW_MANAGER_ARGUMENT: &str = "--window-manager";

/// Where the renderer finds its window manager's address when it is not given as an
/// argument: a test that runs the renderer inside its own test program passes it this way.
pub const ADDRESS_VARIABLE: &str = "DSX_RENDERER_ADDRESS";

/// The window manager's address from the renderer's arguments (`--window-manager
/// <address>`), else from [`ADDRESS_VARIABLE`].
pub fn address_from(args: &[String]) -> Option<String> {
    args.iter()
        .position(|arg| arg == WINDOW_MANAGER_ARGUMENT)
        .and_then(|at| args.get(at + 1).cloned())
        .or_else(|| std::env::var(ADDRESS_VARIABLE).ok())
        .filter(|address| !address.is_empty())
}

/// How long the window manager waits for a renderer it started to say hello.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the window manager waits for the renderer to load gfxstream and answer
/// `Start`. Software Vulkan on a slow machine takes seconds.
pub const START_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the renderer waits for the window manager to say where a frame goes before it
/// drops the frame.
pub const TARGET_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a question to the renderer (its memory) waits for the answer.
pub const QUESTION_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a renderer asked to stop has before it is ended.
pub const STOP_GRACE: Duration = Duration::from_secs(3);

/// How the restarts of a renderer that keeps ending are spaced: the first comes at once,
/// each quick failure after it waits twice as long as the one before, up to
/// [`RestartBackoff::LONGEST`], and a renderer that ran for [`RestartBackoff::STABLE`] starts
/// the count again. A renderer that cannot start at all (a broken driver) is then tried
/// twice a minute rather than in a busy loop, and one that crashes once a day restarts at
/// once each time.
#[derive(Debug, Clone)]
pub struct RestartBackoff {
    failures: u32,
    started: Option<Instant>,
    restarts: u64,
}

impl Default for RestartBackoff {
    fn default() -> Self {
        RestartBackoff::new()
    }
}

impl RestartBackoff {
    /// The wait before the second restart in a row.
    pub const FIRST: Duration = Duration::from_millis(250);
    /// The longest wait between restarts.
    pub const LONGEST: Duration = Duration::from_secs(30);
    /// How long a renderer must run for its next end to count as the first again.
    pub const STABLE: Duration = Duration::from_secs(60);

    pub fn new() -> RestartBackoff {
        RestartBackoff {
            failures: 0,
            started: None,
            restarts: 0,
        }
    }

    /// The renderer started at `now`.
    pub fn started(&mut self, now: Instant) {
        self.started = Some(now);
    }

    /// The renderer ended (or could not start) at `now`: how long to wait before starting
    /// it again.
    pub fn ended(&mut self, now: Instant) -> Duration {
        let ran = self
            .started
            .take()
            .map(|started| now.saturating_duration_since(started));
        if ran.is_some_and(|ran| ran >= Self::STABLE) {
            self.failures = 0;
        }
        let wait = match self.failures {
            0 => Duration::ZERO,
            n => Self::FIRST
                .saturating_mul(1u32 << (n - 1).min(16))
                .min(Self::LONGEST),
        };
        self.failures = self.failures.saturating_add(1);
        self.restarts += 1;
        wait
    }

    /// How many times the renderer has been started again.
    pub fn restarts(&self) -> u64 {
        self.restarts
    }
}

/// Why a process ended, from its exit code, in words a log reader can act on. On Windows the
/// code is the process's exit status, which an exception that ended it sets (an `NTSTATUS`).
pub fn describe_exit_code(code: i64) -> String {
    let status = code as u32;
    let named = match status {
        0 => return "it exited normally (exit code 0)".into(),
        1 => {
            return "it was ended from outside (exit code 1, as Task Manager's End task \
                    leaves it)"
                .into()
        }
        3 => Some("it aborted"),
        0xC000_0005 => Some("it crashed: an access violation"),
        0xC000_001D => Some("it crashed: an illegal instruction"),
        0xC000_0094 => Some("it crashed: an integer division by zero"),
        0xC000_00FD => Some("it crashed: a stack overflow"),
        0xC000_0374 => Some("it crashed: the heap was corrupted"),
        0xC000_0409 => Some("it stopped itself on a fatal error (a fail-fast or abort)"),
        0xC000_013A => Some("it was ended by Ctrl+C or a sign-out"),
        0xC000_0142 => Some("it could not start: a library failed to initialise"),
        0xC000_0135 => Some("it could not start: a library it needs is missing"),
        _ => None,
    };
    match named {
        Some(what) => format!("{what} (exit code 0x{status:08X})"),
        None if !(0..=255).contains(&code) => format!("it exited with code 0x{status:08X}"),
        None => format!("it exited with code {code}"),
    }
}

/// Why a process ended, from the signal that ended it.
pub fn describe_signal(signal: i32) -> String {
    let what = match signal {
        4 => "it crashed: an illegal instruction (SIGILL)",
        5 => "it stopped on a trap (SIGTRAP)",
        6 => "it aborted (SIGABRT)",
        8 => "it crashed: an arithmetic error (SIGFPE)",
        9 => "it was killed (SIGKILL)",
        11 => "it crashed: a segmentation fault (SIGSEGV)",
        15 => "it was asked to end (SIGTERM)",
        _ => return format!("it was ended by signal {signal}"),
    };
    what.to_string()
}

/// The log line for a renderer that ended: who, why, and when it starts again.
pub fn restart_line(process_id: u32, reason: &str, wait: Duration, restarts: u64) -> String {
    let when = if wait.is_zero() {
        "starting it again now".to_string()
    } else {
        format!("starting it again in {:.1} s", wait.as_secs_f64())
    };
    format!(
        "the graphics renderer ({}, pid {process_id}) ended: {reason}; the \
         windows stay and keep their last frame; {when} (restart {restarts})",
        names().program
    )
}

/// What a renderer process holds, as it reports itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RendererProcessMemory {
    pub process_id: u32,
    /// As the operating system counts the process.
    pub held: HeldMemory,
    /// The renderer's own count of its GPU allocations, when it gives one.
    pub counted: Option<RendererMemory>,
}

impl RendererProcessMemory {
    /// What this renderer process holds, as the operating system counts it (`working_set_kb`
    /// resident, `private_kb` committed to it alone; `None` for what could not be read), and
    /// the renderer's own count of its GPU allocations when it gives one.
    pub fn of_this_process(
        working_set_kb: Option<u64>,
        private_kb: Option<u64>,
        counted: Option<RendererMemory>,
    ) -> RendererProcessMemory {
        RendererProcessMemory {
            process_id: std::process::id(),
            held: HeldMemory {
                working_set_kb,
                private_kb,
                gpu_local_kb: None,
                gpu_non_local_kb: None,
            },
            counted,
        }
    }

    /// The memory a renderer's report gives.
    pub fn from_report(report: &MemoryReport) -> RendererProcessMemory {
        let known = |kb: u64| (kb > 0).then_some(kb);
        RendererProcessMemory {
            process_id: report.process_id,
            held: HeldMemory {
                working_set_kb: known(report.working_set_kb),
                private_kb: known(report.private_kb),
                gpu_local_kb: None,
                gpu_non_local_kb: None,
            },
            counted: report.counted.then_some(RendererMemory {
                device_local_kb: report.device_local_kb,
                device_local_count: report.device_local_count,
                host_visible_kb: report.host_visible_kb,
                host_visible_count: report.host_visible_count,
                imported_kb: report.imported_kb,
                imported_count: report.imported_count,
                largest_kb: report.largest_kb,
                guest_processes: report.guest_processes,
            }),
        }
    }

    /// The report the renderer sends for `request`.
    pub fn to_report(&self, request: u64) -> MemoryReport {
        let counted = self.counted.unwrap_or_default();
        MemoryReport {
            request,
            process_id: self.process_id,
            working_set_kb: self.held.working_set_kb.unwrap_or(0),
            private_kb: self.held.private_kb.unwrap_or(0),
            counted: self.counted.is_some(),
            device_local_kb: counted.device_local_kb,
            device_local_count: counted.device_local_count,
            host_visible_kb: counted.host_visible_kb,
            host_visible_count: counted.host_visible_count,
            imported_kb: counted.imported_kb,
            imported_count: counted.imported_count,
            largest_kb: counted.largest_kb,
            guest_processes: counted.guest_processes,
        }
    }
}

/// "name (pid N) X MiB: color buffers A MiB in a, shared grants B MiB in b".
fn describe_guest_device(device: &GuestDevice) -> String {
    let who = match (device.name.is_empty(), device.pid) {
        (true, 0) => "an unnamed process".to_string(),
        (true, pid) => format!("pid {pid}"),
        (false, 0) => device.name.clone(),
        (false, pid) => format!("{} (pid {pid})", device.name),
    };
    format!(
        "{who} {} MiB: color buffers {} MiB in {}, shared grants {} MiB in {}",
        mib(device.kb),
        mib(device.color_buffers.kb),
        device.color_buffers.count,
        mib(device.grants.kb),
        device.grants.count
    )
}

/// The log line that says whose the renderer's GPU memory is, in MiB: what the color buffers
/// and window textures take against what the guest processes allocate themselves, so a log
/// from a real machine says which of them to make smaller.
pub fn renderer_owners_line(owners: &RendererOwners) -> String {
    let kinds = |of: &[Allocations; 3]| {
        format!(
            "GPU-only {} MiB in {}, CPU-mapped {} MiB in {}, imported {} MiB in {}",
            mib(of[0].kb),
            of[0].count,
            mib(of[1].kb),
            of[1].count,
            mib(of[2].kb),
            of[2].count
        )
    };
    let largest: Vec<String> = owners
        .largest_guest_devices_kb
        .iter()
        .filter(|kb| **kb > 0)
        .map(|kb| mib(*kb).to_string())
        .collect();
    let named: Vec<String> = owners
        .largest_guest_devices
        .iter()
        .filter(|device| device.kb > 0)
        .map(describe_guest_device)
        .collect();
    let largest = if !named.is_empty() {
        format!("the largest: {}", named.join("; "))
    } else if largest.is_empty() {
        "none holds any".to_string()
    } else {
        format!("the largest hold {} MiB", largest.join(", "))
    };
    format!(
        "graphics renderer by owner: color buffers and window textures: {}; {} guest devices: \
         {} ({largest})",
        kinds(&owners.renderer),
        owners.guest_devices,
        kinds(&owners.guests),
    )
}

/// The renderer's memory log line: whose its GPU memory is (`owners`, when it can count it),
/// then its committed memory by owner (`floor`), headed by whether it is idle. With no guest
/// process connected and no task window it holds only what it starts with (its Vulkan instance
/// and device, gfxstream's own state, the driver's data, its threads), so that part of the line
/// says what the renderer costs at rest.
pub fn renderer_memory_line(
    owners: Option<&RendererOwners>,
    floor: &FloorMemory,
    guest_processes: i32,
    windows: usize,
) -> String {
    let state = if guest_processes <= 0 && windows == 0 {
        "idle, with no guest process and no task window".to_string()
    } else {
        format!("with {guest_processes} guest processes and {windows} task windows")
    };
    let committed = format!(
        "graphics renderer committed memory by owner, {state}: {}",
        floor_line(floor)
    );
    match owners {
        Some(owners) => format!("{}; {committed}", renderer_owners_line(owners)),
        None => committed,
    }
}

/// One guest process's Vulkan device and what it cost the renderer beside its allocations, as
/// the renderer lists it (`dsx_gfx_describe_device_costs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCost {
    pub pid: u32,
    pub name: String,
    pub devices: u32,
    /// How much the renderer's private memory grew from the process saying who it is to its
    /// first device being ready, in bytes: the GPU driver's instance and device for it. `None`
    /// when the renderer did not see both moments.
    pub start_growth: Option<u64>,
    pub pipelines: u32,
    /// How much the private memory grew while its pipelines were made, in bytes: what the
    /// driver's shader compiler keeps. Negative when more was given back meanwhile.
    pub pipeline_growth: i64,
    /// The bytes of its Vulkan allocations, which the renderer's other lines count already.
    pub allocated: u64,
}

/// The renderer's list of what each guest device cost, one tab-separated line per process
/// (number, pid, devices, whether the start growth is known, start growth, pipelines, pipeline
/// growth, allocated bytes, name). A line that does not read is left out.
pub fn parse_device_costs(text: &str) -> Vec<DeviceCost> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.splitn(9, '\t').collect();
            if fields.len() != 9 {
                return None;
            }
            let known = fields[3] == "1";
            let start: u64 = fields[4].parse().ok()?;
            Some(DeviceCost {
                pid: fields[1].parse().ok()?,
                devices: fields[2].parse().ok()?,
                start_growth: known.then_some(start),
                pipelines: fields[5].parse().ok()?,
                pipeline_growth: fields[6].parse().ok()?,
                allocated: fields[7].parse().ok()?,
                name: fields[8].to_string(),
            })
        })
        .collect()
}

/// How many guest processes the device cost line names, those that cost the most first.
const DEVICE_COSTS_NAMED: usize = 6;

/// The log line that names the renderer's memory that is not its buffers: for each guest
/// process with a Vulkan device, what the GPU driver took to make it and what the driver's
/// shader compiler kept after its pipelines, beside its Vulkan allocations. `None` when no guest
/// process has a device.
pub fn device_costs_line(costs: &[DeviceCost]) -> Option<String> {
    if costs.is_empty() {
        return None;
    }
    let mib = |bytes: f64| format!("{:.1}", bytes / (1024.0 * 1024.0));
    let beside =
        |cost: &DeviceCost| cost.start_growth.unwrap_or(0) as i64 + cost.pipeline_growth.max(0);
    let mut sorted: Vec<&DeviceCost> = costs.iter().collect();
    sorted.sort_by_key(|cost| std::cmp::Reverse(beside(cost)));
    let total: i64 = costs.iter().map(beside).sum();
    let named: Vec<String> = sorted
        .iter()
        .take(DEVICE_COSTS_NAMED)
        .map(|cost| {
            let who = match (cost.name.is_empty(), cost.pid) {
                (true, 0) => "an unnamed process".to_string(),
                (true, pid) => format!("pid {pid}"),
                (false, 0) => cost.name.clone(),
                (false, pid) => format!("{} (pid {pid})", cost.name),
            };
            let start = cost.start_growth.map_or("? MiB".to_string(), |bytes| {
                format!("{} MiB", mib(bytes as f64))
            });
            format!(
                "{who}: {} device{}, +{start} to make it, {} pipelines with {:+.1} MiB, Vulkan \
                 allocations {} MiB",
                cost.devices,
                if cost.devices == 1 { "" } else { "s" },
                cost.pipelines,
                cost.pipeline_growth as f64 / (1024.0 * 1024.0),
                mib(cost.allocated as f64),
            )
        })
        .collect();
    Some(format!(
        "what the guest processes' Vulkan devices cost beside their \
         allocations (the GPU driver's memory for each device, and what its shader compiler kept \
         after their pipelines, with what the renderer did meanwhile): {} MiB in all; {}",
        mib(total.max(0) as f64),
        named.join("; ")
    ))
}

/// The log line for the renderer's give-back of what its command pool and heaps keep, with its
/// private memory `before` and `after`, in bytes (0 where the system did not say).
pub fn spare_given_back_line(before: u64, after: u64) -> String {
    let mib = |bytes: u64| format!("{:.1}", bytes as f64 / (1024.0 * 1024.0));
    if before == 0 || after == 0 {
        return "trimmed its command pool and compacted every heap".to_string();
    }
    format!(
        "trimmed its command pool and compacted every heap; private memory \
         {} -> {} MiB ({} MiB given back)",
        mib(before),
        mib(after),
        mib(before.saturating_sub(after))
    )
}

/// The log line that says what the renderer process holds, beside the window manager's own
/// breakdown, in MiB.
pub fn renderer_line(memory: Option<&RendererProcessMemory>) -> String {
    let Some(memory) = memory else {
        return format!(
            "graphics renderer ({}): not running or not answering, so its \
             memory is not known",
            names().program
        );
    };
    let show = |kb: Option<u64>| kb.map_or("?".to_string(), |kb| mib(kb).to_string());
    let mut line = format!(
        "graphics renderer ({}, pid {}): working set {} MiB, private {} MiB",
        names().program,
        memory.process_id,
        show(memory.held.working_set_kb),
        show(memory.held.private_kb),
    );
    match &memory.counted {
        Some(r) => line.push_str(&format!(
            "; GPU-only {} MiB in {}, CPU-mapped {} MiB in {}, imported {} MiB in {}, largest {} \
             MiB, {} guest processes connected",
            mib(r.device_local_kb),
            r.device_local_count,
            mib(r.host_visible_kb),
            r.host_visible_count,
            mib(r.imported_kb),
            r.imported_count,
            mib(r.largest_kb),
            r.guest_processes,
        )),
        None => line.push_str("; its GPU allocations: no count"),
    }
    line
}

/// Answers that a thread waits for, by request number.
pub struct Pending<T> {
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, Option<T>>>,
    arrived: Condvar,
    closed: AtomicBool,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Pending {
            next: AtomicU64::new(1),
            waiting: Mutex::new(HashMap::new()),
            arrived: Condvar::new(),
            closed: AtomicBool::new(false),
        }
    }
}

impl<T> Pending<T> {
    pub fn new() -> Pending<T> {
        Pending::default()
    }

    /// A new request number, whose answer [`Pending::wait`] then waits for.
    pub fn begin(&self) -> u64 {
        let request = self.next.fetch_add(1, Ordering::Relaxed);
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request, None);
        request
    }

    /// The answer to `request`, or `None` when none came within `timeout` or the connection
    /// closed.
    pub fn wait(&self, request: u64, timeout: Duration) -> Option<T> {
        let deadline = Instant::now() + timeout;
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(Some(_)) = waiting.get(&request) {
                return waiting.remove(&request).flatten();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.closed.load(Ordering::Relaxed) {
                waiting.remove(&request);
                return None;
            }
            waiting = self
                .arrived
                .wait_timeout(waiting, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The answer to `request` arrived. An answer nobody waits for (it came too late) is
    /// dropped.
    pub fn complete(&self, request: u64, answer: T) {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = waiting.get_mut(&request) {
            *slot = Some(answer);
            self.arrived.notify_all();
        }
    }

    /// The connection closed: everyone waiting gets `None` now, and so does every later
    /// wait.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        self.arrived.notify_all();
    }

    /// A new connection took the closed one's place: later waits wait for answers again.
    pub fn reopen(&self) {
        let _waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        self.closed.store(false, Ordering::Relaxed);
    }
}

/// The window manager's sending half of its connection to the current renderer.
#[derive(Clone)]
pub struct RendererLink {
    sender: Arc<Mutex<Option<Box<dyn FrameSender>>>>,
    process_id: u32,
}

impl RendererLink {
    fn new(sender: Option<Box<dyn FrameSender>>, process_id: u32) -> RendererLink {
        RendererLink {
            sender: Arc::new(Mutex::new(sender)),
            process_id,
        }
    }

    /// A link to nothing, which drops everything sent on it.
    pub fn detached() -> RendererLink {
        RendererLink::new(None, 0)
    }

    /// Sends `body` to the renderer. False when it is gone.
    pub fn send(&self, body: Body) -> bool {
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        match sender.as_mut() {
            Some(sender) => send_on(&mut **sender, body).is_ok(),
            None => false,
        }
    }

    /// The renderer's process ID.
    pub fn process_id(&self) -> u32 {
        self.process_id
    }

    fn close(&self) {
        *self.sender.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// A renderer process the window manager started.
pub trait RendererChild: Send {
    /// Its process ID.
    fn id(&self) -> u32;
    /// Why it ended, once it has; `None` while it runs. Never blocks.
    fn exited(&mut self) -> Option<String>;
    /// Ends it now.
    fn kill(&mut self);
    /// Whether this window manager took over a renderer that kept running after the window
    /// manager before it ended, rather than starting one.
    fn adopted(&self) -> bool {
        false
    }
}

/// A started renderer and the connection it dialled back on.
pub struct Launched {
    pub process: Box<dyn RendererChild>,
    pub connection: Box<dyn Connection>,
}

/// Starts the renderer process: the platform's part.
pub trait RendererLauncher: Send {
    /// Starts a renderer and waits for it to dial back. An error says why it could not.
    fn launch(&mut self) -> Result<Launched, String>;
}

/// What the window manager does with its renderer: the platform's part.
pub trait RendererHandler: Send + Sync {
    /// How a new renderer starts.
    fn start(&self) -> Start;
    /// A renderer started and answered `Start`; `link` sends to it from now on.
    fn connected(&self, started: &Started, link: &RendererLink);
    /// One message from the renderer. Messages arrive in order on one thread; an answer
    /// sent from here reaches the renderer before the next message is read.
    fn message(&self, body: Body, link: &RendererLink);
    /// The renderer is gone (it ended, or its connection broke).
    fn disconnected(&self);
    /// A line for the window manager's log.
    fn log(&self, line: &str);
    /// A renderer could not be started, or ended before it answered `Start`.
    fn start_failed(&self) {}
}

/// What wakes the supervisor: one bell for its whole life, rung when the window manager stops,
/// when whether the renderer is wanted may have changed, and when a renderer's connection
/// ended. Nothing else wakes it, and it never looks on a timer.
struct Wakes<'a> {
    bell: Bell,
    stop: &'a StopSignal,
    wanted: &'a dyn RendererWanted,
}

impl Wakes<'_> {
    fn stopping(&self) -> bool {
        self.stop.is_stopped()
    }

    /// Sleeps until `deadline` (at most), the stop, or a change of whether the renderer is
    /// wanted; true when the stop came.
    fn sleep_until(&self, seen: &mut u64, deadline: Instant) -> bool {
        loop {
            if self.stopping() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            self.bell.wait_until(seen, Some(deadline));
        }
    }

    /// Sleeps until the renderer is wanted, or the stop; true when the stop came.
    fn sleep_until_wanted(&self, seen: &mut u64) -> bool {
        loop {
            if self.stopping() {
                return true;
            }
            if self.wanted.wanted() {
                return false;
            }
            self.bell.wait_until(seen, self.wanted.changes_at());
        }
    }
}

/// Whether the renderer should run, and when that may change: the supervisor sleeps until
/// it rings or until [`changes_at`](RendererWanted::changes_at), and never looks on a timer.
pub trait RendererWanted: Send + Sync {
    /// Whether the renderer should run now.
    fn wanted(&self) -> bool;
    /// When [`wanted`](RendererWanted::wanted) may change with nothing ringing (the end of a
    /// linger); `None` when only a ring changes it.
    fn changes_at(&self) -> Option<Instant>;
    /// Rings `bell` each time [`wanted`](RendererWanted::wanted) may have changed. A closed
    /// bell is let go.
    fn ring_on_want_change(&self, bell: &Bell);
    /// Called each time the thread that watches a running renderer looks, the moment
    /// [`changes_at`](RendererWanted::changes_at) gave among them: for what that moment
    /// changes besides whether the renderer is wanted.
    fn settle(&self);
}

/// A renderer that is always wanted: [`supervise`].
struct Always;

impl RendererWanted for Always {
    fn wanted(&self) -> bool {
        true
    }

    fn changes_at(&self) -> Option<Instant> {
        None
    }

    fn ring_on_want_change(&self, _bell: &Bell) {}

    fn settle(&self) {}
}

/// Waits up to `limit` for `child` to end; ends it when it does not. Returns why it ended.
fn reap(child: &mut dyn RendererChild, limit: Duration) -> String {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(reason) = child.exited() {
            return reason;
        }
        if Instant::now() >= deadline {
            child.kill();
            let killed = Instant::now() + Duration::from_secs(5);
            while Instant::now() < killed {
                if let Some(reason) = child.exited() {
                    return format!("it stopped answering and was ended ({reason})");
                }
                thread::sleep(Duration::from_millis(20));
            }
            return "it stopped answering and could not be ended".into();
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// How one renderer's life ended.
enum Ending {
    /// The window manager is stopping.
    Stopping,
    /// The guest stopped or rests: the renderer is not wanted now.
    Unwanted,
    /// The renderer ended or broke its connection.
    Ended,
}

/// What a renderer's watch shares with the thread that reads the renderer's messages: the link
/// once the renderer started, whether the watch asked the renderer to stop, and whether the
/// reading ended.
#[derive(Default)]
struct LifeShared {
    link: Mutex<Option<RendererLink>>,
    asked_to_stop: AtomicBool,
    ended: AtomicBool,
}

/// Watches one renderer's life on a thread of its own, which sleeps on the supervisor's bell:
/// when the window manager stops or the renderer is no longer wanted, it tells the renderer to
/// stop, and the renderer ending its connection ends the read that waits for it. A renderer
/// that does not end within [`STOP_GRACE`], or that has not started yet, has its connection
/// closed instead. The thread that reads the renderer's messages so waits with no time limit.
fn watch_life(wakes: &Wakes<'_>, shared: &LifeShared, closer: Option<Closer>) {
    let mut seen = 0;
    loop {
        if shared.ended.load(Ordering::SeqCst) {
            return;
        }
        wakes.wanted.settle();
        if wakes.stopping() || !wakes.wanted.wanted() {
            break;
        }
        wakes.bell.wait_until(&mut seen, wakes.wanted.changes_at());
    }
    shared.asked_to_stop.store(true, Ordering::SeqCst);
    let link = shared
        .link
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let told = link.is_some_and(|link| link.send(Body::Stop(Stop {})));
    if told {
        let deadline = Instant::now() + STOP_GRACE;
        while !shared.ended.load(Ordering::SeqCst) && Instant::now() < deadline {
            wakes.bell.wait_until(&mut seen, Some(deadline));
        }
    }
    if !shared.ended.load(Ordering::SeqCst) {
        if let Some(closer) = closer {
            closer.close();
        }
    }
}

/// Runs one started renderer: the handshake, `Start`, and its messages until it ends. The
/// thread waits for each message with no time limit; the renderer's watch ([`watch_life`])
/// ends the wait when the renderer should stop.
fn run_one(
    launched: &mut Launched,
    handler: &dyn RendererHandler,
    build: &str,
    wakes: &Wakes<'_>,
    backoff: &mut RestartBackoff,
) -> Result<Ending, String> {
    let shared = LifeShared::default();
    let closer = launched.connection.closer().ok();
    thread::scope(|scope| {
        let watched = &shared;
        let watch = thread::Builder::new()
            .name(names().thread("renderer-watch"))
            .spawn_scoped(scope, move || watch_life(wakes, watched, closer));
        if let Err(why) = &watch {
            handler.log(&format!(
                "the graphics renderer's stop cannot be watched ({why}); it is stopped when it \
                 ends by itself"
            ));
        }
        let outcome = serve_one(launched, handler, build, wakes, &shared, backoff);
        shared.ended.store(true, Ordering::SeqCst);
        wakes.bell.ring();
        outcome
    })
}

/// [`run_one`]'s reading of the renderer's messages, on the supervisor's thread.
fn serve_one(
    launched: &mut Launched,
    handler: &dyn RendererHandler,
    build: &str,
    wakes: &Wakes<'_>,
    shared: &LifeShared,
    backoff: &mut RestartBackoff,
) -> Result<Ending, String> {
    let ending = |shared: &LifeShared| {
        if wakes.stopping() {
            Ending::Stopping
        } else if !wakes.wanted.wanted() || shared.asked_to_stop.load(Ordering::SeqCst) {
            Ending::Unwanted
        } else {
            Ending::Ended
        }
    };
    let connection = &mut launched.connection;
    let process = &mut launched.process;
    let started = window_manager_accept(
        &mut **connection,
        &local_hello(Role::WindowManager, build),
        HELLO_TIMEOUT,
    )
    .map_err(|e| e.to_string())
    .and_then(|_| send(&mut **connection, Body::Start(handler.start())).map_err(|e| e.to_string()))
    .and_then(|_| wait_started(&mut **connection, &mut **process, handler));
    let started = match started {
        Ok(started) => started,
        // A start the watch cut short, because the window manager stops or the guest stopped.
        Err(_) if shared.asked_to_stop.load(Ordering::SeqCst) => {
            return Ok(ending(shared));
        }
        Err(why) => return Err(why),
    };
    if !started.error.is_empty() {
        return Err(format!("it could not start: {}", started.error));
    }
    backoff.started(Instant::now());
    let link = RendererLink::new(connection.try_clone_sender(), launched.process.id());
    *shared.link.lock().unwrap_or_else(|e| e.into_inner()) = Some(link.clone());
    // A stop that came while the renderer started is passed on now.
    wakes.bell.ring();
    handler.connected(&started, &link);
    if launched.process.adopted() {
        handler.log(&adopted_line(launched.process.id()));
    }
    loop {
        match connection.recv(None) {
            Ok(frame) => match decode_body(&frame) {
                Ok(body) => {
                    // A failure in the platform's part must not end the supervision; the
                    // message is lost.
                    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handler.message(body, &link)
                    }));
                    if handled.is_err() {
                        handler.log("a message from the graphics renderer could not be handled");
                    }
                }
                Err(why) => {
                    handler.log(&format!(
                        "the graphics renderer sent something that is not a message ({why}); \
                         it is ended"
                    ));
                    break;
                }
            },
            // A wait with no time limit does not time out; a transport that says so anyway is
            // read again.
            Err(TransportError::Timeout) => {}
            Err(_) => break,
        }
    }
    let ending = ending(shared);
    *shared.link.lock().unwrap_or_else(|e| e.into_inner()) = None;
    link.close();
    handler.disconnected();
    Ok(ending)
}

fn send(connection: &mut dyn Connection, body: Body) -> Result<(), TransportError> {
    dsx_protocol::renderer::send(connection, body)
}

/// Waits for the renderer's `Started`, up to [`START_TIMEOUT`], in one wait: log lines that come
/// meanwhile are passed on. The renderer ending, or its watch closing the connection (the window
/// manager stops, or the guest stopped), ends the wait at once.
fn wait_started(
    connection: &mut dyn Connection,
    child: &mut dyn RendererChild,
    handler: &dyn RendererHandler,
) -> Result<Started, String> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "it did not start within {} s",
                START_TIMEOUT.as_secs()
            ));
        }
        match connection.recv(Some(left)) {
            Ok(frame) => match decode_body(&frame) {
                Ok(Body::Started(started)) => return Ok(started),
                // Log lines may come while gfxstream starts; anything else is out of order.
                Ok(body @ (Body::RendererLog(_) | Body::Note(_))) => {
                    handler.message(body, &RendererLink::detached());
                }
                Ok(_) => return Err("it sent another message before Started".into()),
                Err(why) => return Err(format!("it sent something that is not a message: {why}")),
            },
            Err(TransportError::Timeout) => {}
            Err(_) if child.exited().is_some() => {
                return Err("it ended while it started".into());
            }
            Err(error) => return Err(format!("its connection broke while it started: {error}")),
        }
    }
}

/// Keeps a renderer running until `stop` comes: starts it through `launcher`, hands it to
/// `handler`, and starts it again whenever it ends, logging why. Returns once `stop` came and
/// the renderer has ended.
pub fn supervise(
    launcher: &mut dyn RendererLauncher,
    handler: &dyn RendererHandler,
    build: &str,
    stop: &StopSignal,
) {
    supervise_while(launcher, handler, build, stop, &Always)
}

/// [`supervise`], with the renderer running only while `wanted` says so: while it does not,
/// no renderer process runs; when it does again, one is started at once. A window manager
/// passes what knows whether the guest has anything to draw, so the renderer runs only while it
/// does.
///
/// The thread sleeps between events: the stop, a change of `wanted` (and the moment it says it
/// changes by itself), a renderer's message or the end of its connection, and the end of a
/// wait before a restart. Nothing wakes it on a timer.
pub fn supervise_while(
    launcher: &mut dyn RendererLauncher,
    handler: &dyn RendererHandler,
    build: &str,
    stop: &StopSignal,
    wanted: &dyn RendererWanted,
) {
    let wakes = Wakes {
        bell: Bell::new(),
        stop,
        wanted,
    };
    wanted.ring_on_want_change(&wakes.bell);
    let ringer = wakes.bell.clone();
    let _ringing = stop.close_on_stop(Closer::new(move || ringer.ring()));
    supervise_with(launcher, handler, build, &wakes);
    // Whoever rings the bell lets it go.
    wakes.bell.close();
}

fn supervise_with(
    launcher: &mut dyn RendererLauncher,
    handler: &dyn RendererHandler,
    build: &str,
    wakes: &Wakes<'_>,
) {
    let mut seen = 0;
    let mut backoff = RestartBackoff::new();
    while !wakes.stopping() {
        if wakes.sleep_until_wanted(&mut seen) {
            return;
        }
        let mut launched = match launcher.launch() {
            Ok(launched) => launched,
            Err(why) => {
                handler.start_failed();
                let wait = backoff.ended(Instant::now());
                handler.log(&format!(
                    "the graphics renderer ({}) could not be started: {why}; \
                     trying again in {:.1} s",
                    names().program,
                    wait.as_secs_f64()
                ));
                if wakes.sleep_until(&mut seen, Instant::now() + wait.max(RestartBackoff::FIRST)) {
                    return;
                }
                continue;
            }
        };
        let process_id = launched.process.id();
        let outcome = run_one(&mut launched, handler, build, wakes, &mut backoff);
        if matches!(outcome, Ok(Ending::Unwanted)) {
            launched.connection.close();
            let reason = reap(&mut *launched.process, STOP_GRACE);
            handler.log(&format!(
                "the graphics renderer ({}, pid {process_id}) stopped, with \
                 nothing to draw: {reason}; it starts again when the guest needs it",
                names().program
            ));
            // The next start is a fresh one, not a restart after a failure.
            backoff = RestartBackoff::new();
            continue;
        }
        if matches!(outcome, Ok(Ending::Stopping)) {
            launched.connection.close();
            let reason = reap(&mut *launched.process, STOP_GRACE);
            handler.log(&format!(
                "the graphics renderer ({}, pid {process_id}) stopped: {reason}",
                names().program
            ));
            return;
        }
        // The renderer may still be writing its last words; it gets a moment to end by itself
        // before it is ended.
        let reason = match outcome {
            Err(why) => {
                handler.start_failed();
                launched.connection.close();
                let ended = reap(&mut *launched.process, Duration::from_secs(1));
                format!("{why}; {ended}")
            }
            Ok(_) => {
                launched.connection.close();
                reap(&mut *launched.process, Duration::from_secs(2))
            }
        };
        let wait = backoff.ended(Instant::now());
        handler.log(&restart_line(process_id, &reason, wait, backoff.restarts()));
        if wakes.sleep_until(&mut seen, Instant::now() + wait) {
            return;
        }
    }
}

/// Runs [`supervise_while`] on a thread of its own, which ends after `stop` comes.
pub fn spawn_supervisor_while(
    mut launcher: Box<dyn RendererLauncher>,
    handler: Arc<dyn RendererHandler>,
    build: String,
    stop: StopSignal,
    wanted: Arc<dyn RendererWanted>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name(names().thread("renderer"))
        .spawn(move || supervise_while(&mut *launcher, &*handler, &build, &stop, &*wanted))
}

/// Runs [`supervise`] on a thread of its own, which ends after `stop` comes.
pub fn spawn_supervisor(
    mut launcher: Box<dyn RendererLauncher>,
    handler: Arc<dyn RendererHandler>,
    build: String,
    stop: StopSignal,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name(names().thread("renderer"))
        .spawn(move || supervise(&mut *launcher, &*handler, &build, &stop))
}

/// What the renderer is told a connection is for.
pub fn told_kind(kind: GraphicsStreamKind) -> GuestStreamKind {
    match kind {
        GraphicsStreamKind::Command => GuestStreamKind::Commands,
        GraphicsStreamKind::App => GuestStreamKind::App,
        GraphicsStreamKind::ProcessPipe => GuestStreamKind::Process,
        GraphicsStreamKind::Memory => GuestStreamKind::Memory,
    }
}

/// [`told_kind`], read back by the renderer.
pub fn kind_told(kind: GuestStreamKind) -> GraphicsStreamKind {
    match kind {
        GuestStreamKind::Commands => GraphicsStreamKind::Command,
        GuestStreamKind::App => GraphicsStreamKind::App,
        GuestStreamKind::Process => GraphicsStreamKind::ProcessPipe,
        GuestStreamKind::Memory => GraphicsStreamKind::Memory,
    }
}

/// The guest's graphics connections on their way to the renderer, on the window manager's side,
/// where the window manager takes them: they wait here while no renderer runs, and one that a
/// renderer was given but never took goes to the next. `H` is the platform's handle to a
/// connection, kept until the renderer says it took its own.
#[derive(Debug)]
pub struct GuestStreams<H> {
    next: u64,
    /// Given to the renderer that runs now, not taken yet.
    given: Vec<GuestStreamHeld<H>>,
    waiting: VecDeque<GuestStreamHeld<H>>,
}

/// One of [`GuestStreams`].
#[derive(Debug)]
pub struct GuestStreamHeld<H> {
    /// Names it between the window manager and the renderer.
    pub stream: u64,
    pub kind: GraphicsStreamKind,
    pub handle: H,
}

impl<H> Default for GuestStreams<H> {
    fn default() -> Self {
        GuestStreams {
            next: 1,
            given: Vec::new(),
            waiting: VecDeque::new(),
        }
    }
}

impl<H> GuestStreams<H> {
    /// A program of the guest connected. The number the connection goes by.
    pub fn came(&mut self, kind: GraphicsStreamKind, handle: H) -> u64 {
        let stream = self.next;
        self.waiting.push_back(GuestStreamHeld {
            stream,
            kind,
            handle,
        });
        self.next += 1;
        stream
    }

    /// Whether `stream` waits for a renderer.
    pub fn waits(&self, stream: u64) -> bool {
        self.waiting.iter().any(|held| held.stream == stream)
    }

    /// Gives what waits to the renderer through `give`, in the order it came, until `give` says
    /// that the renderer is gone.
    pub fn give(&mut self, mut give: impl FnMut(&GuestStreamHeld<H>) -> bool) {
        while let Some(held) = self.waiting.pop_front() {
            if !give(&held) {
                self.waiting.push_front(held);
                return;
            }
            self.given.push(held);
        }
    }

    /// The renderer took `stream`: the handle here is let go.
    pub fn taken(&mut self, stream: u64) {
        self.given.retain(|held| held.stream != stream);
    }

    /// The renderer ended. What it did not take waits for the next, before what came later.
    pub fn renderer_ended(&mut self) {
        while let Some(held) = self.given.pop() {
            self.waiting.push_front(held);
        }
    }

    /// The guest is gone, and its programs with it.
    pub fn guest_ended(&mut self) {
        self.given.clear();
        self.waiting.clear();
    }
}

/// The most textures one display keeps on each side: as many as a window's frames take turns
/// between ([`RING_MAX`]), and one more, for a host that does not say when a window's textures
/// are replaced ([`TextureBook::give`]) and whose resizes bring new ones.
///
/// Both sides take it from the ring's own number. A side that kept fewer than the ring has
/// would let go of a texture its next frames come back to, and import it again each time.
pub const TEXTURES_PER_DISPLAY: usize = RING_MAX + 1;

/// The set of a window's textures the texture `texture_id` belongs to
/// ([`TextureBook::give_of_set`]): the upper half of its ID. 0 when its host does not say.
fn set_of(texture_id: u64) -> u32 {
    (texture_id >> 32) as u32
}

/// Which textures each display was given, on the window manager's side: a texture crosses
/// to the renderer once, and a frame into the same texture names it by its ID. `H` is the
/// platform's texture handle in the window manager's process.
///
/// The textures a window has at one time are a set, and its frames take turns between them.
/// The upper 32 bits of an ID name the set, so the renderer reads from the first ID of a new
/// one that the window replaced its textures, and lets go of those it held
/// ([`HeldTargets::take`]) with that very frame.
#[derive(Debug)]
pub struct TextureBook<H> {
    given: HashMap<u32, Vec<(H, u64)>>,
    last: HashMap<u32, u64>,
    next: u64,
}

impl<H> Default for TextureBook<H> {
    fn default() -> Self {
        TextureBook {
            given: HashMap::new(),
            last: HashMap::new(),
            next: 1,
        }
    }
}

/// What a display's next frame goes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Given {
    /// No window shows the display: the frame is dropped.
    Drop,
    /// A texture the renderer holds, by its ID.
    Same(u64),
    /// A texture the renderer does not hold: it must be handed over, with this new ID.
    New(u64),
}

impl<H: PartialEq + Copy> TextureBook<H> {
    pub fn new() -> TextureBook<H> {
        TextureBook::default()
    }

    /// `display_id`'s next frame goes into `handle` (`None`: nowhere). `held` are the
    /// textures the renderer says it holds for the display: one it does not hold goes over
    /// again, under a new ID.
    ///
    /// For a host that does not say which set the texture is of: the oldest goes once a display
    /// has more than [`TEXTURES_PER_DISPLAY`].
    pub fn give(&mut self, display_id: u32, handle: Option<H>, held: &[u64]) -> Given {
        self.give_of_set(display_id, 0, handle, held)
    }

    /// [`give`](Self::give) for a texture of the window's set `set`. A handle given before in
    /// another set is not the same texture: that one was closed, and the system gave its
    /// handle's value to this one.
    pub fn give_of_set(
        &mut self,
        display_id: u32,
        set: u32,
        handle: Option<H>,
        held: &[u64],
    ) -> Given {
        let Some(handle) = handle else {
            self.withdraw(display_id);
            return Given::Drop;
        };
        let list = self.given.entry(display_id).or_default();
        list.retain(|(_, given)| set_of(*given) == set);
        if let Some(at) = list.iter().position(|(given, _)| *given == handle) {
            let texture_id = list[at].1;
            if held.contains(&texture_id) {
                self.last.insert(display_id, texture_id);
                return Given::Same(texture_id);
            }
            list.remove(at);
        }
        let texture_id = (u64::from(set) << 32) | self.next;
        self.next = self.next % u64::from(u32::MAX) + 1;
        list.push((handle, texture_id));
        if list.len() > TEXTURES_PER_DISPLAY {
            list.remove(0);
        }
        self.last.insert(display_id, texture_id);
        Given::New(texture_id)
    }

    /// The texture `display_id`'s last frame was given, by its ID.
    pub fn texture_of(&self, display_id: u32) -> Option<u64> {
        self.last.get(&display_id).copied()
    }

    /// `display_id` has no textures now (its window closed, or a handover failed).
    pub fn withdraw(&mut self, display_id: u32) {
        self.given.remove(&display_id);
        self.last.remove(&display_id);
    }

    /// A new renderer has none of the textures: each goes over again with its next frame.
    pub fn clear(&mut self) {
        self.given.clear();
        self.last.clear();
    }
}

/// The textures the renderer holds for each display, on the renderer's side. `H` is the
/// texture as the renderer opened it (a handle, a surface).
#[derive(Debug)]
pub struct HeldTargets<H> {
    held: HashMap<u32, Vec<(u64, H)>>,
    last: HashMap<u32, u64>,
}

impl<H> Default for HeldTargets<H> {
    fn default() -> Self {
        HeldTargets {
            held: HashMap::new(),
            last: HashMap::new(),
        }
    }
}

impl<H: Copy> HeldTargets<H> {
    pub fn new() -> HeldTargets<H> {
        HeldTargets::default()
    }

    /// The IDs of the textures held for `display_id`, for the next request.
    pub fn held(&self, display_id: u32) -> Vec<u64> {
        self.held
            .get(&display_id)
            .map(|list| list.iter().map(|(texture_id, _)| *texture_id).collect())
            .unwrap_or_default()
    }

    /// Takes the window manager's answer for `display_id`'s next frame. `open` opens a
    /// texture the renderer does not hold yet. Returns the texture to write into, if any, and
    /// those to let go of now (after the new one was opened, so two never share a handle
    /// value): every texture of another set, since the window replaced those. An older texture
    /// kept here would stay alive with nothing to use it, a whole buffer of the window's last
    /// size for every resize.
    pub fn take(
        &mut self,
        display_id: u32,
        target: &Target,
        open: impl FnOnce(&Target) -> Option<H>,
    ) -> (Option<H>, Vec<H>) {
        if target.drop {
            return (None, self.forget(display_id));
        }
        let list = self.held.entry(display_id).or_default();
        if let Some((_, held)) = list.iter().find(|(id, _)| *id == target.texture_id) {
            let held = *held;
            self.last.insert(display_id, target.texture_id);
            return (Some(held), Vec::new());
        }
        let Some(opened) = open(target) else {
            return (None, Vec::new());
        };
        let set = set_of(target.texture_id);
        let (kept, replaced): (Vec<_>, Vec<_>) = std::mem::take(list)
            .into_iter()
            .partition(|(held, _)| set_of(*held) == set);
        *list = kept;
        list.push((target.texture_id, opened));
        let mut released: Vec<H> = replaced.into_iter().map(|(_, held)| held).collect();
        while list.len() > TEXTURES_PER_DISPLAY {
            released.push(list.remove(0).1);
        }
        self.last.insert(display_id, target.texture_id);
        (Some(opened), released)
    }

    /// The texture `display_id`'s last frame went into, with its ID.
    pub fn current(&self, display_id: u32) -> Option<(u64, H)> {
        let last = *self.last.get(&display_id)?;
        self.held
            .get(&display_id)?
            .iter()
            .find(|(texture_id, _)| *texture_id == last)
            .copied()
    }

    /// The set the texture of `display_id`'s last frame belongs to, 0 when it has none.
    pub fn set(&self, display_id: u32) -> u32 {
        self.last.get(&display_id).copied().map_or(0, set_of)
    }

    /// `display_id` is shown nowhere now: its textures, to let go of.
    pub fn forget(&mut self, display_id: u32) -> Vec<H> {
        self.last.remove(&display_id);
        self.held
            .remove(&display_id)
            .map(|list| list.into_iter().map(|(_, held)| held).collect())
            .unwrap_or_default()
    }

    /// The displays a texture is held for.
    pub fn displays(&self) -> Vec<u32> {
        let mut displays: Vec<u32> = self.held.keys().copied().collect();
        displays.sort_unstable();
        displays
    }

    /// Every texture held, to let go of.
    pub fn drain(&mut self) -> Vec<H> {
        self.last.clear();
        self.held
            .drain()
            .flat_map(|(_, list)| list.into_iter().map(|(_, held)| held))
            .collect()
    }
}

/// The renderer's side of its connection to the window manager.
///
/// A window manager that ends without stopping its renderer (it crashed, or was ended) leaves
/// the link [gone](Self::is_gone) but not [ended](Self::is_ended): the renderer keeps the
/// guest's streams and everything the guest made in it, and the next window manager takes it
/// over on the same link ([`attach`](Self::attach)). Everything that holds the link (the frame
/// sink, the log, the device state) then sends to the new one.
pub struct WindowManagerLink {
    sender: Mutex<Box<dyn FrameSender>>,
    targets: Pending<Target>,
    gone: AtomicBool,
    ended: AtomicBool,
    /// How many times another window manager took the renderer over: each knows nothing yet.
    taken_over: AtomicU64,
    /// Set when the renderer's device state, what the guest's processes have in the renderer,
    /// or the link changed since the thread that tells the window manager last looked; that
    /// thread sleeps on `device_wake` until it is.
    device_changed: Mutex<bool>,
    device_wake: Condvar,
}

impl WindowManagerLink {
    /// The link that sends on `sender`.
    pub fn new(sender: Box<dyn FrameSender>) -> Arc<WindowManagerLink> {
        Arc::new(WindowManagerLink {
            sender: Mutex::new(sender),
            targets: Pending::new(),
            gone: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            taken_over: AtomicU64::new(0),
            device_changed: Mutex::new(false),
            device_wake: Condvar::new(),
        })
    }

    /// The renderer's device was found lost or made again, or what the guest's processes have
    /// in the renderer changed: wakes the thread [`follow_device_state`] started, which tells
    /// the window manager. Cheap and never blocks for long, so the renderer calls it on the
    /// thread that changed either.
    pub fn device_changed(&self) {
        let mut changed = self
            .device_changed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *changed = true;
        self.device_wake.notify_all();
    }

    /// Sleeps until [`device_changed`](Self::device_changed) is called, or the link is
    /// attached or closed, with no time limit: nothing else wakes the thread.
    fn wait_device_change(&self) {
        let mut changed = self
            .device_changed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while !*changed {
            changed = self
                .device_wake
                .wait(changed)
                .unwrap_or_else(|e| e.into_inner());
        }
        *changed = false;
    }

    /// The window manager's connection broke: nothing waits for it, and nothing is sent, until
    /// another window manager is [attached](Self::attach).
    pub fn lost(&self) {
        let _sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        self.gone.store(true, Ordering::Relaxed);
        self.targets.close();
    }

    /// Another window manager took the renderer over: everything goes to it on `sender` from
    /// now on. A link that [ended](Self::close) stays ended.
    pub fn attach(&self, sender: Box<dyn FrameSender>) {
        let mut current = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        if self.ended.load(Ordering::Relaxed) {
            return;
        }
        *current = sender;
        self.targets.reopen();
        self.gone.store(false, Ordering::Relaxed);
        self.taken_over.fetch_add(1, Ordering::Relaxed);
        drop(current);
        // A change while no window manager was connected goes to this one.
        self.device_changed();
    }

    /// Sends `body`. False when the window manager is gone.
    pub fn send(&self, body: Body) -> bool {
        if self.gone.load(Ordering::Relaxed) {
            return false;
        }
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        let sent = send_on(&mut **sender, body).is_ok();
        if !sent {
            self.gone.store(true, Ordering::Relaxed);
            self.targets.close();
        }
        sent
    }

    /// Asks where display `display_id`'s new frame of `width` x `height` goes, and waits for
    /// the answer. `None` when the window manager did not answer in time or is gone; the
    /// frame is then dropped.
    /// `held` are the textures the renderer holds for the display.
    pub fn target(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        exact: bool,
        held: Vec<u64>,
    ) -> Option<Target> {
        let request = self.targets.begin();
        let asked = self.send(Body::TargetRequest(TargetRequest {
            request,
            display_id,
            width,
            height,
            exact,
            held_textures: held,
        }));
        if !asked {
            return None;
        }
        self.targets.wait(request, TARGET_TIMEOUT)
    }

    /// A line for the window manager's log.
    pub fn note(&self, text: &str) {
        self.send(Body::Note(Note {
            text: text.to_string(),
        }));
    }

    /// One of gfxstream's lines, `severity` being its `W`, `E` or `F`.
    pub fn renderer_log(&self, severity: u8, message: &str) {
        self.send(Body::RendererLog(RendererLog {
            severity: u32::from(severity),
            message: message.to_string(),
        }));
    }

    /// Takes a message from the window manager: an answer to a frame's request goes to the
    /// thread that waits for it, and anything else comes back for the caller to act on.
    pub fn take(&self, body: Body) -> Option<Body> {
        match body {
            Body::Target(target) => {
                self.targets.complete(target.request, target);
                None
            }
            other => Some(other),
        }
    }

    /// The window manager is gone and no other takes its place: nothing waits for it any more.
    pub fn close(&self) {
        self.ended.store(true, Ordering::Relaxed);
        self.gone.store(true, Ordering::Relaxed);
        self.targets.close();
        // The device state's thread ends.
        self.device_changed();
    }

    /// Whether no window manager is connected now.
    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    /// Whether the link was [closed](Self::close) for good: the renderer is ending.
    pub fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }
}

/// How long a renderer whose window manager ended without stopping it waits for the next
/// window manager to take it over, before it ends too. The service starts a new window manager
/// within seconds of the old one ending.
///
/// The renderer holds every color buffer, texture and Vulkan object the guest's processes made
/// (an app's hardware bitmaps and icons, its glyph caches, SurfaceFlinger's buffers). A fresh
/// renderer has none of them, and the guest's apps do not make them again: on the owner's PC,
/// after the window manager alone was ended and started again, every app drew only its solid
/// shapes, with no text, no images and black icons, until the guest was started again. A
/// renderer that is taken over keeps all of it, and the apps never notice.
pub const ADOPTION_WAIT: Duration = Duration::from_secs(60);

/// How a renderer's window manager left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowManagerLeft {
    /// It said Stop: it is stopping, or the guest stopped.
    Stopped,
    /// It said the guest the renderer served is gone.
    VmGone,
    /// Its connection broke without a word: it crashed, or was ended from outside.
    Lost,
}

/// How long a renderer whose window manager left as `left` waits for the next one to take it
/// over; `None` when it ends at once. Only a window manager that was lost leaves work for the
/// next one: one that stopped the renderer, or whose guest is gone, wants no renderer kept.
pub fn adoption_wait(left: WindowManagerLeft) -> Option<Duration> {
    match left {
        WindowManagerLeft::Lost => Some(ADOPTION_WAIT),
        WindowManagerLeft::Stopped | WindowManagerLeft::VmGone => None,
    }
}

/// Why a renderer started with `first` cannot serve a window manager whose start is `asked`;
/// `None` when it can. A window manager that asks for another GPU, another Vulkan driver or
/// other ports (the user changed a setting before it started again) gets a fresh renderer.
pub fn adoption_refusal(first: &Start, asked: &Start) -> Option<String> {
    if (first.gpu_rule, &first.gpu_luid, &first.gpu_name)
        != (asked.gpu_rule, &asked.gpu_luid, &asked.gpu_name)
    {
        return Some("the new window manager asks for another render GPU".into());
    }
    if first.vulkan_driver != asked.vulkan_driver {
        return Some("the new window manager asks for another Vulkan driver".into());
    }
    if (first.command_port, first.process_pipe_port)
        != (asked.command_port, asked.process_pipe_port)
        || (&first.command_socket, &first.process_pipe_socket)
            != (&asked.command_socket, &asked.process_pipe_socket)
    {
        return Some("the new window manager takes the guest's streams elsewhere".into());
    }
    if first.frames_on_gpu != asked.frames_on_gpu {
        return Some("the new window manager takes the frames another way".into());
    }
    None
}

/// What a renderer that is taken over tells its new window manager: what it said when it
/// started (its GPU, its Vulkan driver, how frames reach the windows), with one note in place
/// of its start's notes, which the first window manager logged already.
pub fn adopted_started(first: &Started) -> Started {
    Started {
        notes: vec![
            "kept running while the window manager restarted; the guest's graphics and \
             everything its apps drew stay as they were"
                .into(),
        ],
        ..first.clone()
    }
}

/// The window manager's line for a renderer it took over.
pub fn adopted_line(process_id: u32) -> String {
    format!(
        "the graphics renderer ({}, pid {process_id}) kept running while the \
         window manager restarted, and this window manager took it over: the guest's apps keep \
         their text, images and icons",
        names().program
    )
}

/// Which guest a renderer serves, and whether it should end because that guest is gone.
///
/// A renderer that served a guest keeps what that guest's programs left behind after they are gone:
/// on the owner's PC (Intel Arc) its private memory read 336 and then 456 MiB with no guest
/// connected, where a fresh renderer starts at 199 MiB, and one renderer served two Android
/// boots in a row. When the window manager says the guest is gone (none, or another one), the
/// renderer ends and the window manager starts a fresh one, which the next guest's
/// programs connect to as they do after a renderer crash.
#[derive(Debug, Default)]
pub struct ServedVm {
    served: Option<String>,
    /// A new window manager took the renderer over and has not said which guest it sees yet.
    adopted: bool,
}

impl ServedVm {
    pub fn new() -> ServedVm {
        ServedVm::default()
    }

    /// A new window manager took the renderer over. It does not know the guest for its first
    /// moments, so until it names one, "no guest" is not taken as the guest being gone: the renderer
    /// would end, and the guest lose everything it made in it, for a window manager that only
    /// had not looked yet. A guest it names is taken as from the first one.
    pub fn adopted(&mut self) {
        self.adopted = true;
    }

    /// Whether a window manager took the renderer over and has not named a guest yet: until it
    /// does, the renderer keeps serving the guest it served.
    pub fn awaits_vm(&self) -> bool {
        self.adopted
    }

    /// The window manager says the guest is now `vm` (`None`: there is none). True when
    /// the guest this renderer served is gone, so it should end. A renderer that has not served
    /// a guest yet takes this one.
    pub fn told(&mut self, vm: Option<&str>) -> bool {
        if self.adopted {
            if vm.is_none() {
                return false;
            }
            self.adopted = false;
        }
        match (&self.served, vm) {
            (None, Some(id)) => {
                self.served = Some(id.to_string());
                false
            }
            (None, None) => false,
            (Some(served), Some(id)) => served != id,
            (Some(_), None) => true,
        }
    }
}

/// The guest a window manager tells its renderer of after it asked the service: `known` is
/// the one it told last, and `read` what the service said (`None`: the service could not be
/// asked, or did not answer in time). A service that does not answer says nothing about the
/// guest, so it stays: on the owner's PC the service timed out once, the window manager took
/// that as no guest, and the renderer, told its guest was gone, ended under one that still ran, and
/// with it everything the guest's apps had drawn.
pub fn vm_after_asking<T>(known: Option<T>, read: Option<Option<T>>) -> Option<T> {
    match read {
        Some(vm) => vm,
        None => known,
    }
}

/// What the window manager was last told of the renderer's device, so a change is sent once.
///
/// A GPU reset lost the renderer's device 13 s before the window manager's own Direct3D
/// device failed on the owner's PC: the window manager read the renderer's count only when
/// both ran in one process. The counts now cross to the window manager the moment the
/// renderer finds the loss.
#[derive(Debug, Default)]
pub struct DeviceWatch {
    told: (u64, u64),
}

impl DeviceWatch {
    pub fn new() -> DeviceWatch {
        DeviceWatch::default()
    }

    /// The renderer found its device lost `losses` times and made it again `generation`
    /// times: what to send, or `None` when the window manager knows it already. Nothing is
    /// sent for a renderer that never lost its device.
    pub fn look(&mut self, losses: u64, generation: u64) -> Option<DeviceState> {
        let now = (losses, generation);
        let before = std::mem::replace(&mut self.told, now);
        (now != before).then_some(DeviceState { losses, generation })
    }
}

/// What the window manager was last told the guest's processes have in the renderer.
#[derive(Debug, Default)]
struct HoldersWatch {
    told: Vec<GuestHolder>,
    /// The [`WindowManagerLink::taken_over`] of the window manager that was told.
    to: u64,
}

impl HoldersWatch {
    /// The processes `holders` have something, and the window manager is the `to`th to take the
    /// renderer over: what to send, or `None` when it knows. A new one takes no process to have
    /// anything.
    fn look(&mut self, holders: Vec<GuestHolder>, to: u64) -> Option<GraphicsHolders> {
        if self.to != to {
            *self = HoldersWatch {
                told: Vec::new(),
                to,
            };
        }
        if self.told == holders {
            return None;
        }
        self.told = holders;
        Some(GraphicsHolders {
            holders: (self.told.iter())
                .map(|holder| GraphicsHolder {
                    process_id: holder.pid,
                    process_name: holder.name.clone(),
                    uid: holder.uid,
                    device: holder.device,
                    color_buffers: holder.color_buffers,
                })
                .collect(),
        })
    }
}

/// The window manager's line for a renderer's DeviceState.
pub fn describe_device_state(state: &DeviceState) -> String {
    if state.losses > state.generation {
        format!(
            "the graphics renderer found its GPU device lost (loss {}); task windows are kept \
             while it makes a new one, and the guest's calls on the lost one fail at once",
            state.losses
        )
    } else {
        format!(
            "the graphics renderer made its GPU device again (number {} since it started)",
            state.generation
        )
    }
}

/// What a window manager keeps of its renderer's DeviceState messages: a count that changes
/// with each one, which the window manager follows as a GPU reset. It is kept across renderer
/// restarts, whose own counts start from zero again, so it never goes back to a value already
/// seen.
#[derive(Debug, Default)]
pub struct DeviceChanges(std::sync::atomic::AtomicU64);

impl DeviceChanges {
    pub fn new() -> DeviceChanges {
        DeviceChanges::default()
    }

    /// The renderer sent `state`: the count changes, and the line for the log is returned.
    pub fn told(&self, state: &DeviceState) -> String {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        describe_device_state(state)
    }

    /// The count: any change since the last look is a GPU reset.
    pub fn count(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// One number for the renderer's device that goes up the moment the renderer finds it lost
/// and again when it has made it again: the window manager takes any change as a GPU reset.
pub fn device_resets(state: &DeviceState) -> u64 {
    state.losses.saturating_add(state.generation)
}

/// Tells the window manager on `link` of the renderer's device, as `read` gives its counts
/// (losses, then generation), each time the renderer says they changed, until the link ends. A
/// change while no window manager is connected is told to the one that takes the renderer
/// over. It is told of the guest's processes that have something in the renderer the same way,
/// as `holders` lists them; the renderer makes the same call when they change.
///
/// `listen` hands the renderer the call it makes when it finds its device lost or has made it
/// again ([`WindowManagerLink::device_changed`]); it returns false when the renderer cannot
/// say, and then no thread is started. The thread sleeps until such a call, an attach or the
/// end of the link: a renderer whose device stays as it is never wakes it.
pub fn follow_device_state(
    link: Arc<WindowManagerLink>,
    read: Box<dyn Fn() -> (u64, u64) + Send>,
    holders: Box<dyn Fn() -> Vec<GuestHolder> + Send>,
    listen: impl FnOnce(Box<dyn Fn() + Send + Sync>) -> bool,
) -> std::io::Result<thread::JoinHandle<()>> {
    let woken = Arc::clone(&link);
    if !listen(Box::new(move || woken.device_changed())) {
        // Nothing would ever wake a thread for a change, so none is started.
        return Err(std::io::Error::other(
            "the renderer cannot say when its device is lost or made again",
        ));
    }
    // A call that comes before the thread first sleeps is kept in the link, not lost.
    let looking = link;
    thread::Builder::new()
        .name(names().thread("device-state"))
        .spawn(move || {
            let mut watch = DeviceWatch::new();
            let mut held = HoldersWatch::default();
            while !looking.is_ended() {
                if !looking.is_gone() {
                    let (losses, generation) = read();
                    if let Some(state) = watch.look(losses, generation) {
                        if !looking.send(Body::DeviceState(state)) {
                            // Not heard: told again once a window manager is back.
                            watch = DeviceWatch::new();
                        }
                    }
                    // Read before the list: a window manager that comes in between is told
                    // on the next look, which its coming wakes.
                    let to = looking.taken_over.load(Ordering::Relaxed);
                    if let Some(list) = held.look(holders(), to) {
                        // Not heard by a window manager that is gone: the next one is told
                        // from the start.
                        looking.send(Body::GraphicsHolders(list));
                    }
                }
                looking.wait_device_change();
            }
        })
}

/// The renderer's side of the handshake: says hello on `connection` as `build`, and waits for
/// the window manager's `Start`.
pub fn open_renderer(connection: &mut dyn Connection, build: &str) -> Result<Start, String> {
    renderer_connect(
        connection,
        &local_hello(Role::Renderer, build),
        HELLO_TIMEOUT,
    )
    .map_err(|e| e.to_string())?;
    loop {
        let frame = connection
            .recv(Some(START_TIMEOUT))
            .map_err(|e| format!("waiting for the window manager's Start: {e}"))?;
        match decode_body(&frame) {
            Ok(Body::Start(start)) => return Ok(start),
            Ok(Body::Stop(_)) => return Err("the window manager stopped before the start".into()),
            Ok(_) => {}
            Err(why) => return Err(format!("the window manager sent no Start: {why}")),
        }
    }
}

/// The window manager's GPU request, as `Start` carries it: the rule, the LUID (8 bytes) and
/// the name.
pub fn gpu_request_of(start: &Start) -> (i32, Option<[u8; 8]>, String) {
    let luid = <[u8; 8]>::try_from(start.gpu_luid.as_slice()).ok();
    (start.gpu_rule, luid, start.gpu_name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr1_a_renderer_reports_its_own_process_and_what_the_system_counts_for_it() {
        let own = RendererProcessMemory::of_this_process(Some(10), None, None);
        assert_eq!(own.process_id, std::process::id());
        assert_eq!(own.held.working_set_kb, Some(10));
        assert_eq!(own.held.private_kb, None);
        assert_eq!(own.held.gpu_local_kb, None);
        assert_eq!(own.counted, None);
    }

    #[test]
    fn nfr5_restarts_come_at_once_then_wait_longer_up_to_a_limit() {
        let mut backoff = RestartBackoff::new();
        let t = Instant::now();
        assert_eq!(backoff.ended(t), Duration::ZERO);
        assert_eq!(backoff.ended(t), RestartBackoff::FIRST);
        assert_eq!(backoff.ended(t), RestartBackoff::FIRST * 2);
        for _ in 0..20 {
            backoff.ended(t);
        }
        assert_eq!(backoff.ended(t), RestartBackoff::LONGEST);
        assert_eq!(backoff.restarts(), 24);
    }

    #[test]
    fn nfr5_the_window_manager_is_told_of_a_lost_device_at_once_and_once() {
        let mut watch = DeviceWatch::new();
        // A renderer that never lost its device says nothing.
        assert_eq!(watch.look(0, 0), None);
        assert_eq!(watch.look(0, 0), None);
        // The loss is told the moment the renderer finds it, before the device is made again.
        let lost = watch.look(1, 0).expect("the loss is told");
        assert_eq!((lost.losses, lost.generation), (1, 0));
        assert_eq!(watch.look(1, 0), None);
        // And the new device once it is made.
        let made = watch.look(1, 1).expect("the new device is told");
        assert_eq!((made.losses, made.generation), (1, 1));
        assert_eq!(watch.look(1, 1), None);
    }

    #[test]
    fn nfr5_each_loss_and_each_new_device_changes_what_the_window_manager_follows() {
        let counts = [(0, 0), (1, 0), (1, 1), (2, 1), (2, 2)];
        let resets: Vec<u64> = counts
            .iter()
            .map(|&(losses, generation)| device_resets(&DeviceState { losses, generation }))
            .collect();
        assert!(resets.windows(2).all(|pair| pair[1] > pair[0]));
    }

    #[test]
    fn nfr5_every_device_state_a_renderer_sends_is_a_change_the_window_manager_follows() {
        let changes = DeviceChanges::new();
        let mut seen = vec![changes.count()];
        // A loss, the new device, then a restarted renderer that counts from zero again.
        for (losses, generation) in [(1, 0), (1, 1), (1, 0), (1, 1)] {
            let line = changes.told(&DeviceState { losses, generation });
            assert!(line.starts_with("the graphics renderer "), "{line}");
            seen.push(changes.count());
        }
        assert!(seen.windows(2).all(|pair| pair[1] > pair[0]));
        let lost = describe_device_state(&DeviceState {
            losses: 3,
            generation: 2,
        });
        assert!(
            lost.contains("lost (loss 3); task windows are kept while"),
            "{lost}"
        );
    }

    /// The call the renderer is handed.
    type Changed = Box<dyn Fn() + Send + Sync>;

    /// Sends every frame on to the test.
    struct ToTest(std::sync::mpsc::Sender<Vec<u8>>);

    impl dsx_transport::FrameSender for ToTest {
        fn send(&mut self, frame: &[u8]) -> Result<(), dsx_transport::TransportError> {
            self.0
                .send(frame.to_vec())
                .map_err(|_| dsx_transport::TransportError::Closed)
        }
    }

    #[test]
    fn nfr5_the_device_state_is_told_the_moment_the_renderer_says_it_changed() {
        // Android ends an app whose input goes unanswered for five seconds; the window
        // manager must know of the reset long before, so the renderer's own call sends it.
        let (frames, sent) = std::sync::mpsc::channel();
        let link = WindowManagerLink::new(Box::new(ToTest(frames)));
        let counts = Arc::new(Mutex::new((0u64, 0u64)));
        let read_counts = Arc::clone(&counts);
        let heard: Arc<Mutex<Option<Changed>>> = Arc::new(Mutex::new(None));
        let listener = Arc::clone(&heard);
        let thread = follow_device_state(
            Arc::clone(&link),
            Box::new(move || *read_counts.lock().unwrap()),
            Box::new(Vec::new),
            move |changed| {
                *listener.lock().unwrap() = Some(changed);
                true
            },
        )
        .expect("the thread starts");
        *counts.lock().unwrap() = (1, 0);
        (heard
            .lock()
            .unwrap()
            .as_ref()
            .expect("the renderer was given the call"))();
        let frame = sent
            .recv_timeout(Duration::from_secs(5))
            .expect("the loss is told");
        match decode_body(&frame) {
            Ok(Body::DeviceState(state)) => assert_eq!((state.losses, state.generation), (1, 0)),
            other => panic!("expected the device state, got {other:?}"),
        }
        link.close();
        thread.join().expect("the thread ends with the link");
    }

    #[test]
    fn nfr5_who_holds_the_renderer_is_told_on_each_change_and_to_each_window_manager() {
        let (frames, sent) = std::sync::mpsc::channel();
        let link = WindowManagerLink::new(Box::new(ToTest(frames)));
        let app = GuestHolder {
            pid: 40,
            name: "com.example.app".into(),
            uid: 10_101,
            device: true,
            color_buffers: true,
        };
        let holding = Arc::new(Mutex::new(Vec::new()));
        let listed = Arc::clone(&holding);
        let thread = follow_device_state(
            Arc::clone(&link),
            Box::new(|| (0, 0)),
            Box::new(move || listed.lock().unwrap().clone()),
            |_| true,
        )
        .expect("the thread starts");
        let told = |sent: &std::sync::mpsc::Receiver<Vec<u8>>| {
            let frame = sent
                .recv_timeout(Duration::from_secs(5))
                .expect("the list is told");
            match decode_body(&frame) {
                Ok(Body::GraphicsHolders(list)) => (list.holders.into_iter())
                    .map(|holder| {
                        assert!(holder.device && holder.color_buffers);
                        (holder.process_id, holder.process_name, holder.uid)
                    })
                    .collect::<Vec<_>>(),
                other => panic!("expected the holders, got {other:?}"),
            }
        };
        let told_app = (40, "com.example.app".to_string(), 10_101);
        *holding.lock().unwrap() = vec![app];
        link.device_changed();
        assert_eq!(
            told(&sent),
            std::slice::from_ref(&told_app),
            "the first word: none held before"
        );

        // Another window manager takes the renderer over, and knows of nobody.
        link.lost();
        let (frames, next) = std::sync::mpsc::channel();
        link.attach(Box::new(ToTest(frames)));
        assert_eq!(told(&next), [told_app]);
        *holding.lock().unwrap() = Vec::new();
        link.device_changed();
        assert_eq!(told(&next), [], "the last one let go");
        assert!(sent.try_recv().is_err() && next.try_recv().is_err());
        link.close();
        thread.join().expect("the thread ends with the link");
    }

    #[test]
    fn nfr3_the_device_state_thread_reads_nothing_until_the_renderer_calls() {
        // A quiet renderer's device-state thread sleeps: it reads the counts once when it
        // starts and then only when woken.
        let (frames, _sent) = std::sync::mpsc::channel();
        let link = WindowManagerLink::new(Box::new(ToTest(frames)));
        let reads = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&reads);
        let thread = follow_device_state(
            Arc::clone(&link),
            Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                (0, 0)
            }),
            Box::new(Vec::new),
            |_| true,
        )
        .expect("the thread starts");
        let deadline = Instant::now() + Duration::from_secs(5);
        while reads.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::yield_now();
        }
        let first = reads.load(Ordering::SeqCst);
        assert_eq!(first, 1, "the counts are read once at the start");
        thread::sleep(Duration::from_millis(300));
        assert_eq!(reads.load(Ordering::SeqCst), 1, "nothing woke the thread");
        link.device_changed();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reads.load(Ordering::SeqCst) == 1 && Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(reads.load(Ordering::SeqCst), 2, "one call, one look");
        link.close();
        thread.join().expect("the thread ends with the link");
    }

    #[test]
    fn nfr5_a_renderer_that_cannot_say_starts_no_device_state_thread_for_nothing() {
        let (frames, _sent) = std::sync::mpsc::channel();
        let link = WindowManagerLink::new(Box::new(ToTest(frames)));
        let refused = follow_device_state(
            Arc::clone(&link),
            Box::new(|| (0, 0)),
            Box::new(Vec::new),
            |_| false,
        );
        assert!(refused.is_err());
        link.close();
    }

    #[test]
    fn nfr5_a_renderer_that_ran_long_restarts_at_once_again() {
        let mut backoff = RestartBackoff::new();
        let t = Instant::now();
        backoff.ended(t);
        backoff.ended(t);
        backoff.started(t);
        assert_eq!(
            backoff.ended(t + RestartBackoff::STABLE + Duration::from_secs(1)),
            Duration::ZERO
        );
    }
}
