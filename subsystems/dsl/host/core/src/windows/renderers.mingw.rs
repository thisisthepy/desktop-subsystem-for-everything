//! The renderers of what the distributions' apps draw with the GPU: a program of its own for each
//! kernel that has such apps ([`names::RENDERER`]), which runs while there is one and no longer.
//!
//! An app's connections come from the service ([`super::handed`]) and go on to its kernel's
//! renderer, which copies each frame into a texture of the app's window. The renderer numbers the
//! windows by itself, from a few ([`Tasks::renderer_displays`]): here is which window each is.
//!
//! [`Tasks::renderer_displays`]: super::tasks::Tasks::renderer_displays

use std::collections::HashMap;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use dsx_hal::graphics_state::GraphicsState;
use dsx_hal::render_gpu::host::display_sources;
use dsx_hal::render_gpu::request::{choose, GpuRequest, Luid};
use dsx_hal::render_gpu::RenderGpu;
use dsx_process::link_listener::Carries;
use dsx_protocol::renderer::types::{envelope::Body, Start, Started};
use dsx_renderer::adapter::DisplayPresenter;
use dsx_renderer::client::{ProgramLauncher, RendererClient, RendererProcess, Ways};
use dsx_renderer::names::{use_names, Names};
use dsx_renderer::supervise::{
    spawn_supervisor_while, RendererHandler, RendererLink, RendererWanted,
};
use dsx_renderer::words::graphics_state_of;
use dsx_renderer::GraphicsStreamKind;
use dsx_transport::{Listener, Stop};
use dsx_window::compositor::frame_display::{holds_no_secure_layer, task_display};
use dsx_window::compositor::frames::{DisplaySink, FrameRouter};
use dsx_window::compositor::hosts::RemoteWindow;

use super::names::{self, RENDERER};
use super::tasks::RendererDisplay;
use crate::channels::{self, Caller};

static NAMES: Names = Names { program: "dsl-gfx" };

/// The way of a renderer's frames to the windows.
type Router = Arc<FrameRouter<RemoteWindow>>;

/// The windows by the numbers a renderer has for them: the display each is known by here.
#[derive(Default)]
struct Shows(Mutex<HashMap<u32, u32>>);

impl Shows {
    fn all(&self) -> MutexGuard<'_, HashMap<u32, u32>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn display(&self, own: u32) -> Option<u32> {
        self.all().get(&task_display(own)).copied()
    }
}

/// Takes the frames of one renderer to the windows.
struct ToWindows {
    shows: Arc<Shows>,
    router: Router,
}

impl DisplaySink for ToWindows {
    fn target(&self, own: u32, width: u32, height: u32) -> Option<isize> {
        let open = holds_no_secure_layer(own);
        let display = self.shows.display(own)?;
        self.router.target_of(display, open, width, height)
    }

    fn set(&self, own: u32) -> u32 {
        let display = self.shows.display(own);
        display.map_or(0, |display| self.router.set_of(display))
    }

    fn frame(&self, own: u32, content: (u32, u32)) {
        if let Some(display) = self.shows.display(own) {
            self.router.frame_of(display, content);
        }
    }

    /// Never called: the renderer is another process, and writes the rows where
    /// [`DisplaySink::pixel_target`] says.
    fn pixels(&self, _: u32, _: u32, _: u32, _: &[u8]) {}

    fn pixel_target(&self, own: u32, width: u32, height: u32) -> Option<isize> {
        let open = holds_no_secure_layer(own);
        let display = self.shows.display(own)?;
        self.router.pixel_target_of(display, open, width, height)
    }
}

/// Told when a program that a renderer draws for may be gone.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// The client, for the one that starts the renderer. When none can be started the apps are told by
/// the end of their connections, and draw without a GPU.
struct OrNone {
    client: Arc<RendererClient>,
    /// Set once a renderer said that this computer has no Vulkan it can use.
    none: Arc<AtomicBool>,
    changed: Changed,
}

impl RendererHandler for OrNone {
    fn start(&self) -> Start {
        self.client.start()
    }
    fn connected(&self, started: &Started, link: &RendererLink) {
        if let GraphicsState::Unavailable(_) = graphics_state_of(started) {
            // Before it is given any: it would answer nothing on them.
            self.none.store(true, Ordering::Relaxed);
            self.client.forget_streams();
            (self.changed)();
        }
        self.client.connected(started, link);
    }
    fn message(&self, body: Body, link: &RendererLink) {
        let ended = matches!(body, Body::GuestStreamEnded(_));
        self.client.message(body, link);
        if ended {
            (self.changed)();
        }
    }
    fn disconnected(&self) {
        self.client.disconnected();
        (self.changed)();
    }
    fn log(&self, line: &str) {
        self.client.log(line);
    }
    fn start_failed(&self) {
        self.client.start_failed();
        self.client.forget_streams();
        (self.changed)();
    }
}

/// One kernel's renderer, whether it runs now or not.
struct Renderer {
    client: Arc<RendererClient>,
    none: Arc<AtomicBool>,
    shows: Arc<Shows>,
    stop: Stop,
    supervisor: Option<JoinHandle<()>>,
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

impl Renderer {
    fn new(
        state: &Path,
        router: &Router,
        kernel: &str,
        changed: &Changed,
    ) -> Result<Renderer, String> {
        use_names(&NAMES);
        let program = std::env::current_exe().map_err(|why| why.to_string())?;
        let process = RendererProcess::default();
        let client = RendererClient::new(gpu(), (0, 0), Arc::clone(&process), None);
        let shows = Arc::<Shows>::default();
        client.present_displays(Some(Arc::new(ToWindows {
            shows: Arc::clone(&shows),
            router: Arc::clone(router),
        })))?;
        client.follow_guest(Some(kernel.to_owned()));
        let state = state.to_owned();
        let launcher = ProgramLauncher::new(
            program.with_file_name(RENDERER),
            process,
            Ways {
                listen: Box::new(move || listen(&state)),
                adopt: None,
            },
        );
        let stop = Stop::new();
        let none = Arc::<AtomicBool>::default();
        let supervisor = spawn_supervisor_while(
            Box::new(launcher),
            Arc::new(OrNone {
                client: Arc::clone(&client),
                none: Arc::clone(&none),
                changed: Arc::clone(changed),
            }),
            concat!("dsl-wm ", env!("CARGO_PKG_VERSION")).to_owned(),
            stop.clone(),
            Arc::clone(&client) as _,
        )
        .map_err(|why| why.to_string())?;
        Ok(Renderer {
            client,
            none,
            shows,
            stop,
            supervisor: Some(supervisor),
        })
    }
}

/// Listens for the next renderer that is started.
fn listen(state: &Path) -> Result<(Box<dyn Listener>, String), String> {
    static STARTS: AtomicU64 = AtomicU64::new(0);
    let place = names::renderer(state, STARTS.fetch_add(1, Ordering::Relaxed));
    let listener = channels::bind(&place, Carries::Frames, Caller::User)?;
    Ok((Box::new(listener), place))
}

/// The GPU that drives the primary monitor, where the windows' textures are made too.
fn gpu() -> GpuRequest {
    let sources = display_sources().unwrap_or_default();
    choose(&RenderGpu::Display, &sources)
}

/// That GPU's number, for whoever makes the textures.
pub fn textures_on() -> Option<[u8; 8]> {
    match gpu() {
        GpuRequest::Luid(Luid(number)) => Some(number),
        _ => None,
    }
}

/// The renderers, by the kernel each draws for.
pub struct Renderers {
    state: PathBuf,
    router: Router,
    changed: Changed,
    by_kernel: HashMap<String, Renderer>,
}

impl Renderers {
    pub fn new(state: &Path, router: &Router, changed: Changed) -> Renderers {
        Renderers {
            state: state.to_owned(),
            router: Arc::clone(router),
            changed,
            by_kernel: HashMap::new(),
        }
    }

    /// A program on `kernel`, or the kernel itself, connected for `kind`.
    pub fn stream_came(
        &mut self,
        kernel: &str,
        kind: GraphicsStreamKind,
        pipe: OwnedHandle,
    ) -> Result<(), String> {
        if !self.by_kernel.contains_key(kernel) {
            let made = Renderer::new(&self.state, &self.router, kernel, &self.changed)?;
            self.by_kernel.insert(kernel.to_owned(), made);
        }
        let renderer = self.by_kernel.get(kernel);
        // Where there is no Vulkan the pipe ends here, and the app looks for another way to draw.
        if let Some(renderer) = renderer.filter(|one| !one.none.load(Ordering::Relaxed)) {
            renderer.client.stream_came(kind, pipe);
        }
        Ok(())
    }

    /// Whether any kernel has an app that draws with the GPU.
    pub fn are_used(&self) -> bool {
        (self.by_kernel.values()).any(|renderer| renderer.client.wanted())
    }

    /// The window of `display` is no more.
    pub fn forget(&self, display: u32) {
        for renderer in self.by_kernel.values() {
            let mut shows = renderer.shows.all();
            let own = shows.iter().find(|(_, shown)| **shown == display);
            if let Some(own) = own.map(|(own, _)| *own) {
                shows.remove(&own);
                drop(shows);
                renderer.client.forget_display(own);
            }
        }
    }

    /// The windows there are now, and the host's title bars over them.
    pub fn windows<'a>(&self, all: impl Iterator<Item = RendererDisplay<'a>>) {
        let mut now: HashMap<&str, Vec<RendererDisplay<'a>>> = HashMap::new();
        for one in all {
            now.entry(one.kernel).or_default().push(one);
        }
        for (kernel, renderer) in &self.by_kernel {
            let its = now.get(kernel.as_str()).map_or(&[][..], Vec::as_slice);
            let shows: HashMap<u32, u32> = its.iter().map(|one| (one.own, one.display)).collect();
            let before = std::mem::replace(&mut *renderer.shows.all(), shows.clone());
            // A number that is another window's now begins anew.
            for (own, display) in before {
                if shows.get(&own) != Some(&display) {
                    renderer.client.forget_display(own);
                }
            }
            for one in its {
                renderer.client.set_display_top(one.own, one.band);
            }
        }
    }
}
