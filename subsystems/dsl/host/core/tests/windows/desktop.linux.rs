//! A desktop that the test plays, on Linux: a Wayland compositor without a screen, which shows windows
//! as any other does as far as DSL can tell, and keeps what each of them has. It has no GPU, as a server
//! or a virtual machine, so the apps' pictures come to it in shared memory.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use wayland_protocols::wp::viewporter::server::wp_viewport::{self, WpViewport};
use wayland_protocols::wp::viewporter::server::wp_viewporter::{self, WpViewporter};
use wayland_protocols::xdg::shell::server::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::server::xdg_positioner::{self, XdgPositioner};
use wayland_protocols::xdg::shell::server::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::server::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::server::xdg_wm_base::{self, XdgWmBase};
use wayland_server::backend::{ClientData, ClientId};
use wayland_server::protocol::wl_buffer::{self, WlBuffer};
use wayland_server::protocol::wl_callback::{self, WlCallback};
use wayland_server::protocol::wl_compositor::{self, WlCompositor};
use wayland_server::protocol::wl_output::{self, WlOutput};
use wayland_server::protocol::wl_region::{self, WlRegion};
use wayland_server::protocol::wl_shm::{self, WlShm};
use wayland_server::protocol::wl_shm_pool::{self, WlShmPool};
use wayland_server::protocol::wl_subcompositor::{self, WlSubcompositor};
use wayland_server::protocol::wl_subsurface::{self, WlSubsurface};
use wayland_server::protocol::wl_surface::{self, WlSurface};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, ListeningSocket, New,
    Resource, WEnum,
};

use super::{Shell, SHOWN};

/// The size of its one monitor.
const MONITOR: (i32, i32) = (1920, 1080);

/// A picture of an app is at least this high. The title bar DSL draws over one is not.
const LEAST_HEIGHT: usize = 100;

/// What the desktop knows of a window.
struct Shown {
    toplevel: XdgToplevel,
    title: String,
    /// It has a picture of its app's, with more in it than one color.
    drawn: bool,
}

/// The windows there are, in the order they opened, and who waits for others.
#[derive(Default)]
struct Windows {
    all: Mutex<Vec<(u32, Shown)>>,
    changed: Condvar,
}

impl Windows {
    fn all(&self) -> MutexGuard<'_, Vec<(u32, Shown)>> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change<T>(&self, change: impl FnOnce(&mut Vec<(u32, Shown)>) -> T) -> T {
        let done = change(&mut self.all());
        self.changed.notify_all();
        done
    }

    /// Waits until the windows are as `are` says.
    fn wait(&self, what: &str, are: impl Fn(&[(u32, Shown)]) -> bool) {
        let (all, waited) = (self.changed)
            .wait_timeout_while(self.all(), SHOWN, |all| !are(all))
            .unwrap_or_else(PoisonError::into_inner);
        if waited.timed_out() {
            let there: Vec<_> = all
                .iter()
                .map(|(number, window)| (number, &window.title, window.drawn))
                .collect();
            let there = format!("{there:?}");
            drop(all);
            panic!("{what}: {there}");
        }
    }
}

pub struct Desktop {
    windows: Arc<Windows>,
    handle: DisplayHandle,
    place: PathBuf,
}

impl Desktop {
    /// Starts it, and has DSL find it as it finds any other.
    pub fn begin() -> Desktop {
        let place = std::env::temp_dir().join(format!("dsl-desktop-{}", std::process::id()));
        let socket = ListeningSocket::bind_absolute(place.clone()).unwrap();
        let mut display = Display::<State>::new().unwrap();
        let handle = display.handle();
        handle.create_global::<State, WlCompositor, ()>(6, ());
        handle.create_global::<State, WlSubcompositor, ()>(1, ());
        handle.create_global::<State, WlShm, ()>(1, ());
        handle.create_global::<State, WlOutput, ()>(4, ());
        handle.create_global::<State, WpViewporter, ()>(1, ());
        handle.create_global::<State, XdgWmBase, ()>(6, ());
        let windows = Arc::new(Windows::default());
        let mut state = State {
            windows: Arc::clone(&windows),
            last: 0,
        };
        std::thread::Builder::new()
            .name("test-desktop".into())
            .spawn(move || run(&mut display, &socket, &mut state))
            .unwrap();
        std::env::set_var("WAYLAND_DISPLAY", &place);
        Desktop {
            windows,
            handle,
            place,
        }
    }

    /// The windows of the apps, by numbers that are given once.
    pub fn windows(&self) -> Vec<u32> {
        let all = self.windows.all();
        all.iter().map(|(number, _)| *number).collect()
    }

    /// Waits until `count` windows show what their apps drew, and gives them.
    pub fn shown(&self, count: usize) -> Vec<u32> {
        let what = format!("{count} windows do not show what their apps drew");
        self.windows.wait(&what, |all| {
            all.len() == count && all.iter().all(|(_, window)| window.drawn)
        });
        self.windows()
    }

    pub fn title(&self, window: u32) -> String {
        let all = self.windows.all();
        let window = all.iter().find(|(number, _)| *number == window);
        window.map(|(_, about)| about.title.clone()).unwrap()
    }

    /// Asks for the windows' end, as their close buttons do, and waits until they are gone.
    pub fn close(&self, windows: &[u32]) {
        for (_, window) in (self.windows.all().iter()).filter(|(one, _)| windows.contains(one)) {
            window.toplevel.close();
        }
        self.handle.clone().flush_clients().unwrap();
        self.windows.wait("the windows do not close", |all| {
            !all.iter().any(|(number, _)| windows.contains(number))
        });
    }

    /// The app gives each picture its size here, and DSL draws the title bar above it: there is no size
    /// that is known only once the window opened.
    pub fn has_a_size_from_the_start(&self, _shell: &Shell) {}

    /// DSL's service shows every window here itself, and starts no program for one.
    pub fn has_a_program_for_each(&self, _windows: &[u32]) {}

    pub fn starts(&self) -> Vec<(&'static str, SystemTime)> {
        Vec::new()
    }

    /// Says what the windows are when the test fails. What DSL says of them is in its own log.
    pub fn log(&self, _shell: &Shell) -> Log {
        Log(Arc::clone(&self.windows))
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.place);
        let _ = std::fs::remove_file(self.place.with_extension("lock"));
    }
}

pub struct Log(Arc<Windows>);

impl Drop for Log {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for (number, window) in self.0.all().iter() {
                let (title, drawn) = (&window.title, window.drawn);
                println!("== window {number}: {title:?}, with a picture: {drawn}");
            }
        }
    }
}

/// Serves the programs that connect, until the test's end.
fn run(display: &mut Display<State>, socket: &ListeningSocket, state: &mut State) {
    let clients = display.backend().poll_fd().as_raw_fd();
    loop {
        let mut waits = [socket.as_raw_fd(), clients].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: two entries, which outlive the call.
        unsafe { libc::poll(waits.as_mut_ptr(), 2, -1) };
        if let Ok(Some(stream)) = socket.accept() {
            let _ = display.handle().insert_client(stream, Arc::new(Program));
        }
        display.dispatch_clients(state).unwrap();
        display.flush_clients().unwrap();
    }
}

struct Program;

impl ClientData for Program {}

struct State {
    windows: Arc<Windows>,
    /// The last number that was given.
    last: u32,
}

impl State {
    fn number(&mut self) -> u32 {
        self.last += 1;
        self.last
    }
}

/// A picture in a program's memory.
struct Picture {
    memory: Arc<File>,
    offset: u64,
    width: usize,
    height: usize,
    stride: usize,
    format: WEnum<wl_shm::Format>,
}

impl Picture {
    /// Whether it is one an app drew, and shows something: what DSL draws itself has no alpha, or is the
    /// title bar.
    fn is_drawn(&self) -> bool {
        if self.format != WEnum::Value(wl_shm::Format::Argb8888) || self.height < LEAST_HEIGHT {
            return false;
        }
        let mut row = vec![0; self.width * 4];
        let mut first = None;
        (0..self.height).any(|y| {
            let at = self.offset + (y * self.stride) as u64;
            self.memory.read_exact_at(&mut row, at).unwrap();
            let first = *first.get_or_insert([row[0], row[1], row[2], row[3]]);
            row.chunks_exact(4).any(|pixel| pixel != first)
        })
    }
}

/// What a surface has, and what its next commit gives it.
#[derive(Default)]
struct Surface {
    /// The window it is, or the surface it is on.
    window: Option<(u32, XdgSurface, XdgToplevel)>,
    parent: Option<WlSurface>,
    configured: bool,
    next: Option<Option<WlBuffer>>,
    now: Option<WlBuffer>,
    callbacks: Vec<WlCallback>,
}

type SurfaceData = Mutex<Surface>;

fn with<T>(surface: &WlSurface, what: impl FnOnce(&mut Surface) -> T) -> T {
    let data = surface.data::<SurfaceData>().unwrap();
    what(&mut data.lock().unwrap())
}

/// The window that `surface` is a part of.
fn window_of(surface: &WlSurface) -> Option<u32> {
    let mut surface = surface.clone();
    loop {
        let (window, parent) = with(&surface, |one| {
            let window = one.window.as_ref().map(|(number, ..)| *number);
            (window, one.parent.clone())
        });
        if window.is_some() {
            return window;
        }
        surface = parent?;
    }
}

impl State {
    fn commit(&mut self, surface: &WlSurface) {
        let (new, configure) = with(surface, |one| {
            let new = one.next.take();
            if let Some(new) = &new {
                let old = std::mem::replace(&mut one.now, new.clone());
                if let Some(old) = old.filter(|old| Some(old) != new.as_ref() && old.is_alive()) {
                    old.release();
                }
            }
            // The first commit asks for a size, before there is a picture.
            let asks = one.window.is_some() && !std::mem::replace(&mut one.configured, true);
            (new.flatten(), one.window.clone().filter(|_| asks))
        });
        if let Some((_, window, toplevel)) = configure {
            toplevel.configure(0, 0, Vec::new());
            window.configure(self.number());
        }
        let drawn = new.is_some_and(|buffer| {
            let picture = buffer.data::<Picture>();
            picture.is_some_and(Picture::is_drawn)
        });
        if let Some(number) = window_of(surface).filter(|_| drawn) {
            self.windows.change(|all| {
                for (_, window) in all.iter_mut().filter(|(one, _)| *one == number) {
                    window.drawn = true;
                }
            });
        }
        // There is no screen to wait for.
        for callback in with(surface, |one| std::mem::take(&mut one.callbacks)) {
            callback.done(0);
        }
    }
}

impl GlobalDispatch<WlCompositor, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlCompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ());
    }
}

impl Dispatch<WlCompositor, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlCompositor,
        request: wl_compositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                init.init(id, SurfaceData::default());
            }
            wl_compositor::Request::CreateRegion { id } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, SurfaceData> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        surface: &WlSurface,
        request: wl_surface::Request,
        _: &SurfaceData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_surface::Request::Attach { buffer, .. } => {
                with(surface, |one| one.next = Some(buffer));
            }
            wl_surface::Request::Frame { callback } => {
                let callback = init.init(callback, ());
                with(surface, |one| one.callbacks.push(callback));
            }
            wl_surface::Request::Commit => state.commit(surface),
            _ => {}
        }
    }
}

impl GlobalDispatch<WlShm, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlShm>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let shm = init.init(new, ());
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

impl Dispatch<WlShm, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlShm,
        request: wl_shm::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, .. } = request {
            init.init(id, Arc::new(File::from(fd)));
        }
    }
}

impl Dispatch<WlShmPool, Arc<File>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlShmPool,
        request: wl_shm_pool::Request,
        memory: &Arc<File>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm_pool::Request::CreateBuffer {
            id,
            offset,
            width,
            height,
            stride,
            format,
        } = request
        {
            let [offset, width, height, stride] =
                [offset, width, height, stride].map(|side| usize::try_from(side).unwrap());
            assert!(width > 0 && stride >= width * 4, "{width} in {stride}");
            let picture = Picture {
                memory: Arc::clone(memory),
                offset: offset as u64,
                width,
                height,
                stride,
                format,
            };
            init.init(id, picture);
        }
    }
}

impl GlobalDispatch<WlOutput, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlOutput>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let output = init.init(new, ());
        output.geometry(
            0,
            0,
            520,
            290,
            wl_output::Subpixel::None,
            "DSL".to_owned(),
            "test".to_owned(),
            wl_output::Transform::Normal,
        );
        let mode = wl_output::Mode::Current | wl_output::Mode::Preferred;
        output.mode(mode, MONITOR.0, MONITOR.1, 60_000);
        if output.version() >= wl_output::EVT_SCALE_SINCE {
            output.scale(1);
        }
        if output.version() >= wl_output::EVT_NAME_SINCE {
            output.name("TEST-1".to_owned());
        }
        if output.version() >= wl_output::EVT_DONE_SINCE {
            output.done();
        }
    }
}

impl GlobalDispatch<XdgWmBase, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<XdgWmBase>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ());
    }
}

impl Dispatch<XdgWmBase, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &XdgWmBase,
        request: xdg_wm_base::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_base::Request::CreatePositioner { id } => {
                init.init(id, ());
            }
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                init.init(id, surface);
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgSurface, WlSurface> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        window: &XdgSurface,
        request: xdg_surface::Request,
        surface: &WlSurface,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_surface::Request::GetToplevel { id } => {
                let number = state.number();
                let toplevel = init.init(id, number);
                with(surface, |one| {
                    one.window = Some((number, window.clone(), toplevel.clone()));
                });
                let shown = Shown {
                    toplevel,
                    title: String::new(),
                    drawn: false,
                };
                state.windows.change(|all| all.push((number, shown)));
            }
            xdg_surface::Request::GetPopup { id, .. } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevel, u32> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &XdgToplevel,
        request: xdg_toplevel::Request,
        number: &u32,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let xdg_toplevel::Request::SetTitle { title } = request {
            state.windows.change(|all| {
                for (_, window) in all.iter_mut().filter(|(one, _)| one == number) {
                    window.title.clone_from(&title);
                }
            });
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, _: &XdgToplevel, number: &u32) {
        state
            .windows
            .change(|all| all.retain(|(one, _)| one != number));
    }
}

impl GlobalDispatch<WlSubcompositor, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlSubcompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ());
    }
}

impl Dispatch<WlSubcompositor, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlSubcompositor,
        request: wl_subcompositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_subcompositor::Request::GetSubsurface {
            id,
            surface,
            parent,
        } = request
        {
            init.init(id, ());
            with(&surface, |one| one.parent = Some(parent));
        }
    }
}

impl GlobalDispatch<WpViewporter, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WpViewporter>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ());
    }
}

impl Dispatch<WpViewporter, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpViewporter,
        request: wp_viewporter::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewporter::Request::GetViewport { id, .. } = request {
            init.init(id, ());
        }
    }
}

/// What a program asks of these changes nothing the test looks at.
macro_rules! passes_over {
    ($($object:ty, $request:ty, $data:ty;)*) => {$(
        impl Dispatch<$object, $data> for State {
            fn request(
                _: &mut Self,
                _: &Client,
                _: &$object,
                _: $request,
                _: &$data,
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
            }
        }
    )*};
}

passes_over! {
    WlRegion, wl_region::Request, ();
    WlCallback, wl_callback::Request, ();
    WlBuffer, wl_buffer::Request, Picture;
    WlOutput, wl_output::Request, ();
    WlSubsurface, wl_subsurface::Request, ();
    WpViewport, wp_viewport::Request, ();
    XdgPositioner, xdg_positioner::Request, ();
    XdgPopup, xdg_popup::Request, ();
}
