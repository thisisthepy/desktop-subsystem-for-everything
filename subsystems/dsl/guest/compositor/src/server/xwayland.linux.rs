//! X11 apps, through Xwayland without a root window: one window of the
//! host for each X window, and the window manager's side of X here.
//!
//! The X server runs only while an X11 app does. This program has the display's socket from systemd,
//! starts the server when an app connects, hands it the socket, and ends it with the last app.
//!
//! The server is the distribution's own where that can draw with the GPU, which takes the libraries of the
//! same distribution. Everywhere else it is DSL's ([`OWN`], `guest/x11/`), so an app opens its window
//! whether or not the user installed an X server, and none meets one that lacks its libraries.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use dsl_base_protocol::{X_SERVER, X_SERVER_FOLDER};
use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{window_call::Call, AppDescribed, Edge};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{Logical, Rectangle, Size};
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::settings::Value;
use smithay::xwayland::xwm::{Reorder, ResizeEdge, WmWindowProperty, XwmId};
use smithay::xwayland::{X11Surface, X11Wm, XWayland, XWaylandClientData, XwmHandler};
use x11rb::connection::Connection;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::mixed::has_renderer;
use super::windows::{scale_of, Role, Window};
use super::xdnd::Drags;
use super::State;

/// The name the X server is started by, and which smithay looks for.
const SERVER: &str = "Xwayland";
/// Says to the starter which descriptor is the display's socket.
const SOCKET: &str = "DSL_X11_SOCKET";
/// Says to the starter that the distribution's own server is not to be used.
const NOT_THE_DISTRIBUTIONS: &str = "DSL_X11_OWN";
/// Where the folder of the X server that DSL brings is, which the host shows the guest.
const OWN: &str = "/run/dsl/parts/x11";
/// What Xwayland draws with the GPU through, by the names it has them loaded by when it first needs
/// them, and in place of the second the third. No package of it asks for them, and without them it
/// aborts at its start.
const GPU_LIBRARIES: [&str; 3] = ["libEGL.so.1", "libGL.so.1", "libOpenGL.so.0"];
/// The largest picture of a window read, in pixels.
const ICON: u32 = 256 * 256;

/// This program as the X server's starter: smithay starts `Xwayland` with sockets of its own,
/// and the display's own are added here. Returns only when it is not that, or on an error.
pub fn start_as_server() -> Option<io::Error> {
    let mut args = std::env::args_os();
    let name = args.next()?;
    if Path::new(&name).file_name()? != SERVER {
        return None;
    }
    let socket = std::env::var(SOCKET).unwrap_or_default();
    let distributions = match std::env::var_os(NOT_THE_DISTRIBUTIONS) {
        Some(_) => None,
        None => distributions_server(),
    };
    let own = Some(own_server()).filter(|own| own.is_file());
    // Where the host draws, the apps' own driver shows what they draw with the GPU (`x11_over`). The
    // server then never starts the host's renderer for windows that apps draw with the CPU.
    let may_draw = |server: &Path| !has_renderer() && draws_with_the_gpu(server);
    let Some((server, gpu)) = choose(distributions, own, may_draw) else {
        return Some(io::ErrorKind::NotFound.into());
    };
    let mut command = Command::new(server);
    command.args(args.filter(|arg| arg != "-verbose"));
    if !gpu {
        command.arg("-shm");
    }
    if !socket.is_empty() {
        command.arg("-listenfd").arg(socket);
    }
    // The kernel lets only the display's user and root reach its sockets, and `sudo` runs an app as root.
    // By itself the server would turn root away.
    command.arg("-ac");
    command.env_remove(SOCKET).env_remove(NOT_THE_DISTRIBUTIONS);
    Some(command.exec())
}

/// Which server runs, and whether it may draw with the GPU: the distribution's when it can, then DSL's, and
/// the distribution's without the GPU where DSL's is not there.
fn choose(
    distributions: Option<PathBuf>,
    own: Option<PathBuf>,
    draws_with_the_gpu: impl Fn(&Path) -> bool,
) -> Option<(PathBuf, bool)> {
    if let Some(server) = (distributions.as_ref()).filter(|server| draws_with_the_gpu(server)) {
        return Some((server.clone(), true));
    }
    own.or(distributions).map(|server| (server, false))
}

/// The X server that DSL brings, for a distribution that has none.
fn own_server() -> PathBuf {
    Path::new(OWN).join(X_SERVER_FOLDER).join(X_SERVER)
}

/// Whether the distribution has what `server` draws with the GPU through. Otherwise it is to draw into
/// shared memory, which its windows show as well.
fn draws_with_the_gpu(server: &Path) -> bool {
    has_the_gpus(&what_is_loaded(server, &GPU_LIBRARIES))
}

fn has_the_gpus(loaded: &str) -> bool {
    let [egl, gl, other_gl] = GPU_LIBRARIES.map(|library| is_loaded(loaded, library));
    egl && (gl || other_gl)
}

/// What the distribution's own loader loads for `program` with `libraries` beside what it has. It is
/// asked to say so in place of running it. A loader that knows no such question, as musl's, runs the
/// program, which then says its version and ends.
fn what_is_loaded(program: &Path, libraries: &[&str]) -> String {
    let said = Command::new(program)
        .arg("-version")
        .env("LD_TRACE_LOADED_OBJECTS", "1")
        .env("LD_PRELOAD", libraries.join(" "))
        .env_remove(SOCKET)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let said = said.map(|done| done.stdout).unwrap_or_default();
    String::from_utf8_lossy(&said).into_owned()
}

/// Whether a line of `loaded` is of `library`: `<name> => <file> (<address>)`, or
/// `<file> (<address>)`.
fn is_loaded(loaded: &str, library: &str) -> bool {
    loaded.lines().any(|line| {
        let mut words = line.split_whitespace();
        let is_it = words.next().and_then(|name| name.rsplit('/').next()) == Some(library);
        is_it && words.last().is_some_and(|last| last.starts_with("(0x"))
    })
}

/// The distribution's Xwayland, which is any but this program under that name.
fn distributions_server() -> Option<PathBuf> {
    let own = fs::canonicalize("/proc/self/exe").ok();
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|folder| folder.join(SERVER))
        .find(|file| {
            fs::metadata(file)
                .is_ok_and(|about| about.is_file() && about.permissions().mode() & 0o111 != 0)
                && fs::canonicalize(file).ok() != own
        })
}

/// The display that X11 apps are given, on which systemd listened before this program ran.
struct Display {
    number: u32,
    socket: UnixListener,
}

impl Display {
    /// Turns away the apps that wait, as there is no server for them, and tells each `why`: a library of X11
    /// writes that where the user started the app.
    fn refuse(&self, why: &str) {
        while let Ok((mut app, _)) = self.socket.accept() {
            if let Err(error) = tell_why(&mut app, why) {
                eprintln!("dsl-compositor: an X11 app is not told why it cannot connect: {error}");
            }
        }
    }
}

/// How long an app may take to say its first words, which its library writes as it connects.
const FIRST_WORDS: Duration = Duration::from_secs(1);

/// Answers the first words of an app as an X server does that does not take it.
fn tell_why(app: &mut UnixStream, why: &str) -> io::Result<()> {
    app.set_read_timeout(Some(FIRST_WORDS))?;
    let mut words = [0; 4096];
    let read = app.read(&mut words)?;
    match words[..read].first() {
        Some(order) => app.write_all(&refusal(*order, why)),
        None => Ok(()),
    }
}

/// The answer of an X server to an app that may not connect. `order` is the app's first byte, which says in
/// which order it reads numbers.
fn refusal(order: u8, why: &str) -> Vec<u8> {
    // The length is said in one byte. The library writes the text as it is.
    let mut text = format!("DSL: {why}\n").into_bytes();
    text.truncate(usize::from(u8::MAX));
    let length = text.len() as u8;
    text.resize(text.len().next_multiple_of(4), 0);
    let number = |number: u16| match order {
        b'B' => number.to_be_bytes(),
        _ => number.to_le_bytes(),
    };
    let mut answer = vec![0, length];
    // The version of the protocol, and how long the text is in units of four bytes.
    for word in [11, 0, (text.len() / 4) as u16] {
        answer.extend(number(word));
    }
    answer.extend(text);
    answer
}

/// This program's own connection to the X server, for what the window manager does not ask.
struct Asker {
    connection: RustConnection,
    root: u32,
    icon: u32,
}

impl Asker {
    fn connect(display: u32) -> Result<Asker, Box<dyn std::error::Error>> {
        let (connection, screen) = x11rb::connect(Some(&format!(":{display}")))?;
        let root = connection.setup().roots[screen].root;
        let icon = connection
            .intern_atom(false, b"_NET_WM_ICON")?
            .reply()?
            .atom;
        connection.res_query_version(1, 2)?.reply()?;
        connection.shape_query_version()?.reply()?;
        Ok(Asker {
            connection,
            root,
            icon,
        })
    }

    /// The processes that are connected, but for this one; `None` for one that is not known.
    fn others(&self) -> Result<Vec<Option<u32>>, Box<dyn std::error::Error>> {
        let ids = self
            .connection
            .res_query_client_ids(&[ClientIdSpec {
                client: 0,
                mask: ClientIdMask::LOCAL_CLIENT_PID,
            }])?
            .reply()?;
        Ok(ids
            .ids
            .into_iter()
            // The server's own.
            .filter(|id| id.spec.client != 0)
            .map(|id| id.value.first().copied().filter(|pid| *pid != 0))
            .filter(|pid| *pid != Some(std::process::id()))
            .collect())
    }

    /// Whether the pointer goes through the window: an app's picture of what it drags does so.
    fn passes_input(&self, window: u32) -> Result<bool, Box<dyn std::error::Error>> {
        let shape = self
            .connection
            .shape_get_rectangles(window, shape::SK::INPUT)?
            .reply()?;
        Ok(shape.rectangles.is_empty())
    }

    /// The largest picture a window has for itself.
    fn icon(&self, window: u32) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error>> {
        let property = self
            .connection
            .get_property(false, window, self.icon, AtomEnum::CARDINAL, 0, 4 * ICON)?
            .reply()?;
        let words: Vec<u32> = property
            .value32()
            .map(Iterator::collect)
            .unwrap_or_default();
        Ok(largest_icon(&words))
    }

    /// The apps that take their scale from the server's resources and not from its settings.
    fn tell_scale(&self, scale: f64) -> Result<(), Box<dyn std::error::Error>> {
        self.connection.change_property8(
            PropMode::REPLACE,
            self.root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            resources(scale).as_bytes(),
        )?;
        self.connection.flush()?;
        Ok(())
    }
}

fn resources(scale: f64) -> String {
    format!(
        "Xft.dpi:\t{}\nXft.antialias:\t1\nXft.hinting:\t1\n",
        (96.0 * scale).round()
    )
}

/// The largest of the pictures in `_NET_WM_ICON`: each its width, its height and its pixels.
fn largest_icon(mut words: &[u32]) -> Option<Vec<u8>> {
    let mut best: Option<(u32, u32, &[u32])> = None;
    while let [width, height, rest @ ..] = words {
        let (width, height) = (*width, *height);
        let count = width.checked_mul(height).filter(|count| *count > 0)? as usize;
        if count > rest.len() {
            break;
        }
        let (pixels, after) = rest.split_at(count);
        if best.is_none_or(|best| best.0 < width) && count <= ICON as usize {
            best = Some((width, height, pixels));
        }
        words = after;
    }
    let (width, height, pixels) = best?;
    let pixels = pixels
        .iter()
        .flat_map(|argb| {
            let [blue, green, red, alpha] = argb.to_le_bytes();
            [red, green, blue, alpha]
        })
        .collect();
    Some(dsx_base::png::encode(
        &dsx_base::png::Rgba {
            width,
            height,
            pixels,
        },
        true,
    ))
}

/// The running X server.
struct Server {
    /// Its connection to this compositor ends with it, and the server with that.
    process: XWayland,
    client: Client,
    ready: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct X11 {
    display: Option<Display>,
    listening: Option<RegistrationToken>,
    /// An app connected, and the server starts once the host said how its monitors are.
    called: bool,
    server: Option<Server>,
    /// The distribution's own server ended before it was ready, so DSL's is started from now on.
    not_the_distributions: bool,
    pub wm: Option<X11Wm>,
    /// Those of the servers before, until each has heard that its connection ended.
    ended: Vec<X11Wm>,
    asker: Option<Asker>,
    pub drags: Option<Drags>,
    drag_events: Option<RegistrationToken>,
    /// The windows the pointer goes through.
    through: HashSet<u32>,
    /// Apps without a window that are still connected.
    leaving: Vec<RegistrationToken>,
}

impl X11 {
    /// Whether an X11 app is there, or was a moment ago.
    pub fn is_used(&self) -> bool {
        self.called || self.server.is_some()
    }
}

/// Whether the other end of a pipe is gone.
fn hung_up(pipe: RawFd) -> bool {
    let mut asked = libc::pollfd {
        fd: pipe,
        events: 0,
        revents: 0,
    };
    // SAFETY: one entry, as the count says; it returns at once.
    unsafe { libc::poll(&mut asked, 1, 0) > 0 && asked.revents & libc::POLLHUP != 0 }
}

fn kept_open(socket: &UnixListener, kept: bool) {
    // SAFETY: a plain call on an open descriptor.
    unsafe {
        libc::fcntl(
            socket.as_raw_fd(),
            libc::F_SETFD,
            if kept { 0 } else { libc::FD_CLOEXEC },
        );
    }
}

/// Starts the X server through the starter in `path`, which hands it the open `socket` too. smithay has
/// the server listen at a display of smithay's choice as well, and removes the socket there is at any
/// that has no lock. So it is told which one: never the first, a name of the user's own display.
fn spawn_server(
    display: &DisplayHandle,
    path: &OsStr,
    socket: RawFd,
    not_the_distributions: bool,
) -> io::Result<(XWayland, Client)> {
    let socket = socket.to_string();
    let own_alone = not_the_distributions.then_some((NOT_THE_DISTRIBUTIONS, OsStr::new("1")));
    let spawn = |own: u32| {
        XWayland::spawn(
            display,
            own,
            [("PATH", path), (SOCKET, OsStr::new(&socket))]
                .into_iter()
                .chain(own_alone),
            false,
            Stdio::null(),
            Stdio::inherit(),
            |_| {},
        )
    };
    let is_taken = |tried: &io::Result<_>| {
        (tried.as_ref()).is_err_and(|error: &io::Error| error.kind() == io::ErrorKind::AddrInUse)
    };
    (1..33)
        .map(spawn)
        .find(|tried| !is_taken(tried))
        .unwrap_or_else(|| Err(io::ErrorKind::AddrInUse.into()))
}

fn process_handle(pid: u32) -> Option<OwnedFd> {
    // SAFETY: the call takes numbers only and returns a new descriptor or an error.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    // SAFETY: made just now and nobody else's.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Where smithay finds this program under the X server's name.
fn starter() -> io::Result<PathBuf> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?
        .join("dsl-x11");
    fs::create_dir_all(&folder)?;
    let link = folder.join(SERVER);
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(std::env::current_exe()?, link)?;
    Ok(folder)
}

impl State {
    /// Waits for the first X11 app on `socket`, the display that apps are given (`DISPLAY`).
    pub fn listen_for_x11(&mut self, socket: UnixListener) {
        let name = std::env::var("DISPLAY").unwrap_or_default();
        let Ok(number) = name.trim_start_matches(':').parse() else {
            eprintln!("dsl-compositor: X11 apps cannot connect: {name:?} is no display");
            return;
        };
        self.x11.display = Some(Display { number, socket });
        self.wait_for_x11_app();
    }

    fn wait_for_x11_app(&mut self) {
        let Some(display) = &self.x11.display else {
            return;
        };
        let waits = display.socket.try_clone().map(|socket| {
            self.handle.insert_source(
                Generic::new(socket, Interest::READ, Mode::Level),
                |_, _, state| {
                    state.x11_called();
                    Ok(PostAction::Continue)
                },
            )
        });
        match waits {
            Ok(Ok(token)) => self.x11.listening = Some(token),
            Ok(Err(error)) => eprintln!("dsl-compositor: X11 apps cannot connect: {error}"),
            Err(error) => eprintln!("dsl-compositor: X11 apps cannot connect: {error}"),
        }
    }

    /// The first X11 app connected. It waits in the display's own queue.
    fn x11_called(&mut self) {
        if let Some(token) = self.x11.listening.take() {
            self.handle.remove(token);
        }
        self.x11.called = true;
        // The host answered long ago when another app is there already.
        self.let_apps_in();
    }

    /// Starts the server for the app that called.
    pub fn start_x11(&mut self) {
        if !std::mem::take(&mut self.x11.called) || self.x11.server.is_some() {
            return;
        }
        let started = self.spawn_x11();
        match started {
            // The apps that connect from now on are the server's.
            Ok(server) => self.x11.server = Some(server),
            Err(error) => {
                eprintln!("dsl-compositor: the X server does not start: {error}");
                self.refuse_x11(&format!("the X server does not start: {error}"));
                self.wait_for_x11_app();
            }
        }
    }

    fn refuse_x11(&self, why: &str) {
        if let Some(display) = &self.x11.display {
            display.refuse(why);
        }
    }

    fn spawn_x11(&mut self) -> io::Result<Server> {
        if !own_server().is_file() && distributions_server().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "DSL is not completely installed. Repair it, or install the package xwayland here",
            ));
        }
        let display = self
            .x11
            .display
            .as_ref()
            .ok_or_else(|| io::Error::other("no display"))?;
        let mut path = std::ffi::OsString::from(starter()?);
        if let Some(rest) = std::env::var_os("PATH") {
            path.push(":");
            path.push(rest);
        }
        kept_open(&display.socket, true);
        let started = spawn_server(
            &self.display,
            &path,
            display.socket.as_raw_fd(),
            self.x11.not_the_distributions,
        );
        kept_open(&display.socket, false);
        let (process, client) = started?;
        // smithay's own source would turn without end for a server that ended before it was
        // ready, so the pipe is watched here.
        let pipe = process.poll_fd().try_clone_to_owned()?;
        let ready = self
            .handle
            .insert_source(
                Generic::new(pipe, Interest::READ, Mode::Level),
                |_, pipe, state| Ok(state.x11_ready(pipe.as_raw_fd())),
            )
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Server {
            process,
            client,
            ready: Some(ready),
        })
    }

    fn x11_ready(&mut self, pipe: RawFd) -> PostAction {
        let Some(server) = self.x11.server.as_mut() else {
            return PostAction::Remove;
        };
        let stream = match server.process.take_socket() {
            Ok(Some(stream)) => stream,
            Ok(None) if !hung_up(pipe) => return PostAction::Continue,
            Ok(None) | Err(_) => {
                eprintln!("dsl-compositor: the X server ended before it was ready");
                server.ready = None;
                let may_be_the_distributions =
                    !self.x11.not_the_distributions && distributions_server().is_some();
                if may_be_the_distributions && own_server().is_file() {
                    // The apps that wait are let in by DSL's own.
                    self.x11.not_the_distributions = true;
                } else {
                    // SAFETY: takes nothing and cannot fail.
                    let unit = crate::units::compositor(unsafe { libc::getuid() });
                    self.refuse_x11(&format!(
                        "the X server ended at its start. `sudo journalctl -u {unit}` says why"
                    ));
                }
                self.end_x11();
                return PostAction::Remove;
            }
        };
        server.ready = None;
        let client = server.client.clone();
        match X11Wm::start_wm(self.handle.clone(), stream, client) {
            Ok(wm) => self.x11.wm = Some(wm),
            Err(error) => {
                eprintln!("dsl-compositor: X11 windows are not managed: {error}");
                self.end_x11();
                return PostAction::Remove;
            }
        }
        if let Some(display) = &self.x11.display {
            match Asker::connect(display.number) {
                Ok(asker) => self.x11.asker = Some(asker),
                Err(error) => eprintln!("dsl-compositor: the X server does not answer: {error}"),
            }
            let number = display.number;
            self.x11.drag_events = self.follow_x11_drags(number);
        }
        self.scale_x11();
        self.clips_for_x11();
        // An app that never opens a window has the server end too.
        self.end_x11_unless_used();
        PostAction::Remove
    }

    /// X11 has one scale for all monitors: the main one's. Its apps draw in the host's pixels,
    /// so nothing of them is blurred.
    pub fn scale_x11(&mut self) {
        let Some(server) = &self.x11.server else {
            return;
        };
        let scale = self
            .main_monitor()
            .map_or(1.0, |screenful| scale_of(screenful.about.scale_120));
        if let Some(data) = server.client.get_data::<XWaylandClientData>() {
            data.compositor_state.set_client_scale(scale);
        }
        if let Some(wm) = self.x11.wm.as_mut() {
            let whole = scale.floor().max(1.0);
            let settings = [
                ("Xft/DPI", (96.0 * 1024.0 * scale).round() as i32),
                (
                    "Gdk/UnscaledDPI",
                    (96.0 * 1024.0 * scale / whole).round() as i32,
                ),
                ("Gdk/WindowScalingFactor", whole as i32),
            ];
            let told = wm.set_xsettings(
                settings
                    .into_iter()
                    .map(|(name, value)| (name.to_owned(), Value::Integer(value))),
            );
            if let Err(error) = told {
                eprintln!("dsl-compositor: X11 apps are not told the scale: {error}");
            }
        }
        if let Some(asker) = &self.x11.asker {
            if let Err(error) = asker.tell_scale(scale) {
                eprintln!("dsl-compositor: X11 apps are not told the scale: {error}");
            }
        }
        for window in self.windows.values_mut() {
            if matches!(window.role, Role::X11(_)) {
                window.scale = scale;
            }
        }
    }

    /// Whether `xwm` manages the windows of the X server that runs, and not of one before it.
    fn manages_x11(&self, xwm: XwmId) -> bool {
        self.x11.wm.as_ref().is_some_and(|one| one.id() == xwm)
    }

    pub fn passes_input(&self, window: &X11Surface) -> bool {
        self.x11.through.contains(&window.window_id())
    }

    /// The pointer is in a window of an X11 app.
    pub fn pointer_in_x11(&self) -> bool {
        let focus = self.pointer.current_focus();
        let client = focus.and_then(|surface| surface.client());
        (self.x11.server.as_ref())
            .is_some_and(|server| client.is_some_and(|client| client.id() == server.client.id()))
    }

    /// Takes the picture of a drag that just began from the windows, if it is there already.
    pub fn take_x11_drag_icon(&mut self) {
        let shown = self.windows.iter().find_map(|(id, window)| {
            let Role::X11(x11) = &window.role else {
                return None;
            };
            self.passes_input(x11).then(|| (*id, x11.wl_surface()))
        });
        if let Some((id, surface)) = shown {
            self.remove_window(id);
            self.x11_drag_icon(surface);
        }
    }

    pub fn raise_x11(&mut self, window: &X11Surface) {
        if let Some(wm) = self.x11.wm.as_mut() {
            if let Err(error) = wm.raise_window(window) {
                eprintln!("dsl-compositor: an X11 window is not raised: {error}");
            }
        }
    }

    /// Ends the X server and waits for the next app.
    fn end_x11(&mut self) {
        for token in self.x11.leaving.drain(..) {
            self.handle.remove(token);
        }
        let windows: Vec<i32> = self
            .windows
            .iter()
            .filter(|(_, window)| matches!(window.role, Role::X11(_)))
            .map(|(id, _)| *id)
            .collect();
        for id in windows {
            self.remove_window(id);
        }
        for target in [SelectionTarget::Clipboard, SelectionTarget::Primary] {
            self.x11_cleared(target);
        }
        self.x11_drags_end();
        if let Some(token) = self.x11.drag_events.take() {
            self.handle.remove(token);
        }
        self.x11.asker = None;
        // It may be called from what it was told of just now, and what it still hears before its
        // connection is seen to end asks for it.
        self.x11.ended.extend(self.x11.wm.take());
        self.x11.through.clear();
        if let Some(server) = self.x11.server.take() {
            if let Some(token) = server.ready {
                self.handle.remove(token);
            }
            self.wait_for_x11_app();
        }
    }

    /// Ends the X server when no app uses it: called when a window went, and when an app that
    /// has no window ended.
    fn end_x11_unless_used(&mut self) {
        for token in self.x11.leaving.drain(..) {
            self.handle.remove(token);
        }
        if self
            .windows
            .values()
            .any(|window| matches!(window.role, Role::X11(_)))
        {
            return;
        }
        let Some(asker) = &self.x11.asker else {
            return;
        };
        let others = match asker.others() {
            Ok(others) => others,
            Err(error) => {
                eprintln!("dsl-compositor: the X server does not say who uses it: {error}");
                return;
            }
        };
        if others.is_empty() {
            self.end_x11();
            return;
        }
        for process in others.into_iter().flatten().filter_map(process_handle) {
            let waits = self.handle.insert_source(
                Generic::new(process, Interest::READ, Mode::OneShot),
                |_, _, state| {
                    // The list this wait is in is taken apart outside of it.
                    state.handle.insert_idle(State::end_x11_unless_used);
                    Ok(PostAction::Disable)
                },
            );
            if let Ok(token) = waits {
                self.x11.leaving.push(token);
            }
        }
    }

    fn x11_shown(&mut self, window: X11Surface) {
        if self.x11_window(&window).is_some() || self.is_own_x11(window.window_id()) {
            return;
        }
        let scale = self
            .main_monitor()
            .map_or(1.0, |screenful| scale_of(screenful.about.scale_120));
        let menu = window.is_override_redirect();
        let id = window.window_id();
        if menu {
            match self.x11.asker.as_ref().map(|asker| asker.passes_input(id)) {
                Some(Ok(true)) => {
                    self.x11.through.insert(id);
                    if self.x11_app_drags() {
                        // What the app shows of its drag; the host moves it with the pointer.
                        self.x11_drag_icon(window.wl_surface());
                        return;
                    }
                }
                Some(Err(error)) => {
                    eprintln!("dsl-compositor: an X11 window's shape is not known: {error}")
                }
                _ => {}
            }
        }
        let mut shown = Window::new(Role::X11(window.clone()), scale);
        shown.draws_frame = window.is_decorated();
        shown.parent = self.x11_parent(&window);
        let shown = self.add_window(shown);
        if window.is_maximized() {
            self.call(shown, Call::Maximize(true));
        }
        if window.is_fullscreen() {
            self.call(shown, Call::FullScreen(true));
        }
        if let Some(surface) = window.wl_surface() {
            self.committed(&surface);
        }
    }

    /// The window an X window belongs to. A menu often does not say; it is the one's that has
    /// the keys then.
    fn x11_parent(&self, window: &X11Surface) -> i32 {
        let said = window.is_transient_for().and_then(|parent| {
            self.windows.iter().find_map(|(id, other)| {
                matches!(&other.role, Role::X11(other) if other.window_id() == parent)
                    .then_some(*id)
            })
        });
        let mut parent = match said {
            Some(said) => said,
            None if window.is_override_redirect() => self.input.focus.unwrap_or(0),
            None => 0,
        };
        // Its place is counted from a window of the host's, never from another menu.
        while let Some(menu) = self.windows.get(&parent).filter(|w| w.is_popup()) {
            parent = menu.parent;
        }
        parent
    }

    fn x11_gone(&mut self, window: &X11Surface) {
        self.x11.through.remove(&window.window_id());
        if let Some(id) = self.x11_window(window) {
            self.remove_window(id);
        }
        self.end_x11_unless_used();
    }

    fn x11_call(&mut self, window: &X11Surface, call: Call) {
        if let Some(id) = self.x11_window(window) {
            if matches!(call, Call::Maximize(_)) {
                self.learn_maximize(id);
            }
            self.call(id, call);
        }
    }

    /// The picture an X11 window has for itself, told with its app.
    pub fn x11_icon(&mut self, window: &X11Surface, app: String) {
        let icon = match self
            .x11
            .asker
            .as_ref()
            .map(|asker| asker.icon(window.window_id()))
        {
            Some(Ok(Some(icon))) => icon,
            Some(Err(error)) => {
                eprintln!("dsl-compositor: an X11 window's picture is not read: {error}");
                return;
            }
            _ => return,
        };
        self.tell(Body::AppDescribed(AppDescribed {
            app_id: app,
            name: String::new(),
            icon_png: icon,
        }));
    }
}

impl XWaylandShellHandler for State {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell
    }

    fn surface_associated(&mut self, _: XwmId, surface: WlSurface, _: X11Surface) {
        // What it already drew was for a window not known then.
        self.handle
            .insert_idle(move |state| state.committed(&surface));
    }
}

impl XwmHandler for State {
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        (self.x11.wm.iter_mut())
            .chain(&mut self.x11.ended)
            .find(|one| one.id() == xwm)
            .expect("only a window manager whose connection is open calls this")
    }

    fn new_window(&mut self, _: XwmId, _: X11Surface) {}

    fn new_override_redirect_window(&mut self, _: XwmId, _: X11Surface) {}

    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        if !self.manages_x11(xwm) {
            return;
        }
        if let Err(error) = window.set_mapped(true) {
            eprintln!("dsl-compositor: an X11 window is not shown: {error}");
            return;
        }
        // It hears its place before the host gives it one, as X11 has it.
        let _ = window.configure(None);
        self.x11_shown(window);
    }

    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        if self.manages_x11(xwm) {
            self.x11_shown(window);
        }
    }

    fn unmapped_window(&mut self, _: XwmId, window: X11Surface) {
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        self.x11_gone(&window);
    }

    fn destroyed_window(&mut self, _: XwmId, window: X11Surface) {
        self.x11_gone(&window);
    }

    fn configure_request(
        &mut self,
        _: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
        _: Option<Reorder>,
    ) {
        let mut now = window.geometry();
        let shown = self
            .x11_window(&window)
            .and_then(|id| self.windows.get(&id));
        match shown {
            // The host places its windows; an app's wish counts until it has one.
            None => {
                now.loc = (x.unwrap_or(now.loc.x), y.unwrap_or(now.loc.y)).into();
            }
            // And it sizes those that fill something.
            Some(shown) if shown.maximized || shown.full_screen => {
                let _ = window.configure(None);
                return;
            }
            Some(_) => {}
        }
        now.size = wanted_size(now.size, width, height);
        if let Err(error) = window.configure(now) {
            eprintln!("dsl-compositor: an X11 window does not get its size: {error}");
        }
    }

    fn configure_notify(
        &mut self,
        _: XwmId,
        window: X11Surface,
        now: Rectangle<i32, Logical>,
        _: Option<u32>,
    ) {
        self.overs.sized(window.window_id(), now.size);
        if window.is_override_redirect() {
            if let Some(id) = self.x11_window(&window) {
                self.announce(id);
            }
        }
    }

    fn property_notify(&mut self, _: XwmId, window: X11Surface, property: WmWindowProperty) {
        let Some(id) = self.x11_window(&window) else {
            return;
        };
        match property {
            WmWindowProperty::TransientFor => {
                let parent = self.x11_parent(&window);
                if let Some(shown) = self.windows.get_mut(&id) {
                    shown.parent = parent;
                }
            }
            WmWindowProperty::MotifHints => {
                if let Some(shown) = self.windows.get_mut(&id) {
                    shown.draws_frame = window.is_decorated();
                }
            }
            WmWindowProperty::Title | WmWindowProperty::Class | WmWindowProperty::NormalHints => {}
            _ => return,
        }
        self.announce(id);
    }

    fn maximize_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_call(&window, Call::Maximize(true));
    }

    fn unmaximize_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_call(&window, Call::Maximize(false));
    }

    fn fullscreen_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_call(&window, Call::FullScreen(true));
    }

    fn unfullscreen_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_call(&window, Call::FullScreen(false));
    }

    fn minimize_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_call(&window, Call::Minimize(true));
    }

    fn unminimize_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_call(&window, Call::Activate(true));
    }

    fn resize_request(&mut self, _: XwmId, window: X11Surface, _: u32, edge: ResizeEdge) {
        let edge = match edge {
            ResizeEdge::Top => Edge::Top,
            ResizeEdge::Bottom => Edge::Bottom,
            ResizeEdge::Left => Edge::Left,
            ResizeEdge::TopLeft => Edge::TopLeft,
            ResizeEdge::BottomLeft => Edge::BottomLeft,
            ResizeEdge::Right => Edge::Right,
            ResizeEdge::TopRight => Edge::TopRight,
            ResizeEdge::BottomRight => Edge::BottomRight,
        };
        self.release_buttons();
        self.x11_call(&window, Call::Resize(edge as i32));
    }

    fn move_request(&mut self, _: XwmId, window: X11Surface, _: u32) {
        self.release_buttons();
        self.x11_call(&window, Call::Move(true));
    }

    fn allow_selection_access(&mut self, _: XwmId, _: SelectionTarget) -> bool {
        true
    }

    fn send_selection(&mut self, _: XwmId, target: SelectionTarget, name: String, pipe: OwnedFd) {
        self.x11_pastes(target, name, pipe);
    }

    fn new_selection(&mut self, _: XwmId, target: SelectionTarget, names: Vec<String>) {
        self.x11_copied(target, names);
    }

    fn cleared_selection(&mut self, _: XwmId, target: SelectionTarget) {
        self.x11_cleared(target);
    }

    fn disconnected(&mut self, xwm: XwmId) {
        // The window manager that calls this is not dropped under itself.
        self.handle.insert_idle(move |state| {
            if state.manages_x11(xwm) {
                state.end_x11();
            }
            state.x11.ended.retain(|one| one.id() != xwm);
        });
    }
}

fn wanted_size(
    now: Size<i32, Logical>,
    width: Option<u32>,
    height: Option<u32>,
) -> Size<i32, Logical> {
    let side =
        |wanted: Option<u32>, now: i32| wanted.map_or(now, |wanted| wanted.clamp(1, 32_767) as i32);
    (side(width, now.w), side(height, now.h)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr4_the_largest_picture_of_an_x11_window_is_its_icon() {
        let mut words = vec![1, 1, 0xff00_00ff, 2, 1, 0x80ff_0000, 0xff00_ff00];
        let icon = dsx_base::png::decode(&largest_icon(&words).unwrap()).unwrap();
        assert_eq!((icon.width, icon.height), (2, 1));
        assert_eq!(icon.pixels, [255, 0, 0, 0x80, 0, 255, 0, 255]);
        // One that says more than it has is left out.
        words.extend([9, 9, 0]);
        assert!(largest_icon(&words).is_some());
        assert!(largest_icon(&[0, 5]).is_none());
    }

    #[test]
    fn lfr4_an_x11_window_gets_the_size_it_asks_for() {
        assert_eq!(
            wanted_size((10, 20).into(), Some(30), None),
            (30, 20).into()
        );
        assert_eq!(
            wanted_size((10, 20).into(), Some(0), Some(90_000)),
            (1, 32_767).into()
        );
    }

    #[test]
    fn l_fr4_a_distribution_without_an_x_server_uses_dsls() {
        let place = |name: &str| Some(PathBuf::from(name));
        let of = |distributions, own, gpu| choose(distributions, own, |_: &Path| gpu);
        let own = Some((PathBuf::from("own"), false));
        assert_eq!(of(None, place("own"), true), own);
        // The distribution's only for what DSL's cannot do.
        assert_eq!(of(place("theirs"), place("own"), false), own);
        let theirs = |gpu| Some((PathBuf::from("theirs"), gpu));
        assert_eq!(of(place("theirs"), place("own"), true), theirs(true));
        assert_eq!(of(place("theirs"), None, false), theirs(false));
        assert_eq!(of(None, None, true), None);
        assert!(own_server().ends_with("x-server/Xwayland"));
    }

    #[test]
    fn l_fr4_an_x11_app_that_cannot_connect_is_told_why() {
        let folder = std::env::temp_dir().join(format!("dsl-refuse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir(&folder).unwrap();
        let socket = UnixListener::bind(folder.join("X")).unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut app = UnixStream::connect(folder.join("X")).unwrap();
        app.write_all(b"l\0\x0b\0\0\0\0\0\0\0\0\0").unwrap();
        Display { number: 9, socket }.refuse("no server");
        let mut answer = Vec::new();
        app.read_to_end(&mut answer).unwrap();
        assert_eq!(answer[..8], [0, 15, 11, 0, 0, 0, 4, 0]);
        assert_eq!(&answer[8..], b"DSL: no server\n\0");
        assert_eq!(refusal(b'B', "no server")[2..8], [0, 11, 0, 0, 0, 4]);
        // One that is longer than can be said is cut.
        let long = refusal(b'l', &"x".repeat(999));
        assert_eq!((long[1], long.len()), (255, 8 + 256));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn lfr4_an_x_server_without_the_gpus_libraries_draws_into_shared_memory() {
        let line = |name: &str| format!("\t{name} => /usr/lib/{name} (0x00007f5759e7b000)\n");
        let [egl, gl, other] = GPU_LIBRARIES.map(line);
        // As a distribution has it with the server's package alone.
        let alone = line("libepoxy.so.0");
        assert!(!has_the_gpus(&alone));
        assert!(!has_the_gpus(&format!("{alone}{egl}")));
        assert!(!has_the_gpus(&format!("{gl}{other}{alone}")));
        assert!(has_the_gpus(&format!("{egl}{gl}{alone}")));
        assert!(has_the_gpus(&format!("{egl}{other}{alone}")));
        assert!(has_the_gpus(&format!(
            "\t/opt/gl/libEGL.so.1 (0x1000)\n{gl}"
        )));
        assert!(!has_the_gpus(&format!("\tlibEGL.so.1 => not found\n{gl}")));
        // One whose loader runs it, and one that is not there.
        assert!(!has_the_gpus(
            "The X.Org Foundation Xwayland Version 24.1.6"
        ));
        assert!(!draws_with_the_gpu(Path::new("/nothing/Xwayland")));
    }

    #[test]
    #[cfg_attr(
        target_env = "musl",
        ignore = "looks at the loader of the build's own C library"
    )]
    fn lfr4_the_loader_says_which_libraries_it_finds() {
        // A program of the GNU C library's, whose loader the distribution's is.
        let program = std::env::current_exe().unwrap();
        let [there, not_there] = ["libdl.so.2", "libEGL-of-nobody.so.1"];
        let loaded = what_is_loaded(&program, &[there, not_there]);
        assert!(is_loaded(&loaded, there), "{loaded}");
        assert!(!is_loaded(&loaded, not_there), "{loaded}");
    }

    #[test]
    fn lfr4_x11_apps_draw_at_the_hosts_scale() {
        assert!(resources(1.5).starts_with("Xft.dpi:\t144\n"));
    }
}
