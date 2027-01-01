//! The compositor's program: its loop, its state, and the Wayland protocols that only need
//! their state kept. What windows, input, text and clips do is in the modules below.

#[path = "server/clips.linux.rs"]
pub mod clips;
#[path = "server/devices.linux.rs"]
pub mod devices;
#[path = "server/direct.linux.rs"]
pub mod direct;
#[path = "server/drawn.linux.rs"]
mod drawn;
#[path = "server/frames.linux.rs"]
pub mod frames;
#[path = "server/input.linux.rs"]
pub mod input;
#[path = "server/link.linux.rs"]
pub mod link;
#[path = "server/memory.linux.rs"]
pub mod memory;
#[path = "server/mixed.linux.rs"]
pub mod mixed;
#[path = "server/pen.linux.rs"]
pub mod pen;
#[path = "server/pictures.linux.rs"]
pub mod pictures;
#[path = "server/text_input.linux.rs"]
pub mod text_input;
#[path = "server/windows.linux.rs"]
pub mod windows;
#[path = "server/x11_over.linux.rs"]
pub mod x11_over;
#[path = "server/xdnd.linux.rs"]
pub mod xdnd;
#[path = "server/xwayland.linux.rs"]
pub mod xwayland;

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{BufferFormats, Monitors};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::input::keyboard::{KeyboardHandle, XkbConfig};
use smithay::input::pointer::PointerHandle;
use smithay::input::touch::TouchHandle;
use smithay::input::{Seat, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{channel, EventLoop, Interest, LoopHandle, LoopSignal, PostAction};
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeDefault;
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, GlobalId, ObjectId,
};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, Resource};
use smithay::utils::Transform;
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    add_blocker, add_pre_commit_hook, get_parent, with_states, BufferAssignment,
    CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes,
};
use smithay::wayland::content_type::ContentTypeState;
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{
    get_dmabuf, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
};
use smithay::wayland::fractional_scale::{
    with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState,
};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::presentation::PresentationState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::kde::decoration::KdeDecorationState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::dialog::XdgDialogState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::tablet_manager::TabletManagerState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::XWaylandClientData;

use self::frames::{buffer_image, KeptSurfaces, SHM_FORMATS};
use self::link::{Host, Key, Link, LinkEvent};
use self::pictures::{Pictures, Screen};
use self::windows::Window;
use crate::clock::{period_of, Clock};
use crate::units::X11_FOLDER;

/// A monitor of the host, as the apps see it.
pub struct Screenful {
    pub output: Output,
    global: GlobalId,
    pub about: dsx_guest_windows::types::Monitor,
}

/// The globals that only have to live.
#[allow(dead_code)]
struct Globals {
    activation: XdgActivationState,
    dialogs: XdgDialogState,
    decoration: XdgDecorationState,
    viewporter: ViewporterState,
    fractional_scale: FractionalScaleManagerState,
    single_pixel: SinglePixelBufferState,
    content_type: ContentTypeState,
    presentation: PresentationState,
    relative_pointer: RelativePointerManagerState,
    pointer_constraints: PointerConstraintsState,
    cursor_shape: CursorShapeManagerState,
    tablets: TabletManagerState,
    icons: XdgToplevelIconManager,
    text_input: GlobalId,
    x11_over: GlobalId,
}

pub struct State {
    pub handle: LoopHandle<'static, State>,
    signal: LoopSignal,
    pub display: DisplayHandle,

    /// The host's window manager, while one answers.
    pub host: Option<Host>,
    /// Keeps the connection to it while there are apps.
    link: Link,
    linked: bool,
    /// An app was there, so this program ends when none is.
    has_served: bool,
    /// The host said how its monitors are, or has nobody to say it.
    answered: bool,
    /// How many apps are connected, and those that wait to be until the host answered: an app
    /// asks once, at its start, what it draws for.
    apps_connected: Arc<AtomicUsize>,
    apps_waiting: Vec<UnixStream>,
    /// It reads the apps' own memory, which it is lent with this.
    pub loans: Option<Key>,
    /// The host's desktop shows buffers of the GPU, or did not say yet.
    pub host_takes_gpu: bool,
    pub pictures: Option<Pictures>,
    pub kept: KeptSurfaces,
    /// The apps' GPU buffers, with the images they are.
    pub buffers: HashMap<ObjectId, (u32, Dmabuf)>,
    pub clock: Clock,
    pub ticking: bool,
    pub refreshes: u64,

    pub windows: BTreeMap<i32, Window>,
    pub next_window: i32,
    pub monitors: Vec<Screenful>,
    /// The host puts the popups on the screen itself, and never says where a window is.
    pub host_places_popups: bool,
    pub apps: crate::apps::Apps,
    /// The apps that the kernel was told the user sees no window of.
    away: crate::away::Away,

    compositor: CompositorState,
    shm: ShmState,
    dmabuf: DmabufState,
    dmabuf_global: Option<DmabufGlobal>,
    _outputs: OutputManagerState,
    xdg_shell: XdgShellState,
    kde_decoration: KdeDecorationState,
    data_device: DataDeviceState,
    primary: PrimarySelectionState,
    xwayland_shell: XWaylandShellState,
    globals: Globals,

    seats: SeatState<State>,
    pub seat: Seat<State>,
    pub keyboard: KeyboardHandle<State>,
    pub pointer: PointerHandle<State>,
    pub touch: TouchHandle<State>,
    pub input: input::Input,
    /// Where the maximize button is in the title bars the apps draw.
    maximize: crate::maximize::Buttons,
    pub text: text_input::TextInputs,
    pub clips: clips::Clips,
    pub pen: pen::Pen,
    pub x11: xwayland::X11,
    /// What apps of X11 draw with the GPU.
    pub overs: x11_over::Overs,
}

/// What this program keeps of an app's connection.
struct AppClient {
    compositor: CompositorClientState,
    /// One less of these with the connection.
    connected: Arc<AtomicUsize>,
}

impl ClientData for AppClient {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        self.connected.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The distribution this program runs in, by its id: the host knows the apps of its start menu by that.
/// Its host name may be another's too. The guest's first program writes the file.
fn distribution() -> String {
    let id = std::fs::read_to_string("/run/dsl/id").unwrap_or_default();
    id.trim().to_owned()
}

/// The Wayland display and the X display that apps connect to. systemd listens there for as long as the
/// distribution runs, and hands over both sockets when an app connects.
fn displays() -> Result<(UnixListener, UnixListener), Box<dyn Error>> {
    let count = std::env::var("LISTEN_FDS").unwrap_or_default();
    let count: RawFd = (count.parse()).map_err(|_| "systemd gave no display to serve")?;
    let (mut wayland, mut x11) = (None, None);
    // The first descriptor that systemd passes is 3.
    for fd in 3..3 + count {
        // SAFETY: a descriptor that systemd passed, which nothing else in this program has.
        let socket = unsafe { UnixListener::from_raw_fd(fd) };
        // The X server is given the one that is its own, and no program any other.
        // SAFETY: a plain call on an open descriptor.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        socket.set_nonblocking(true)?;
        let place = socket.local_addr()?;
        let is_x11 = (place.as_pathname()).is_some_and(|path| path.starts_with(X11_FOLDER));
        *(if is_x11 { &mut x11 } else { &mut wayland }) = Some(socket);
    }
    let missing = "systemd gave only one of the two displays";
    Ok((wayland.ok_or(missing)?, x11.ok_or(missing)?))
}

/// Turns away the apps that wait, whom nobody will serve. Otherwise systemd would start this program for
/// them again and again.
fn refuse(displays: [&UnixListener; 2]) {
    for display in displays {
        while display.accept().is_ok() {}
    }
}

impl State {
    /// What apps find, with a monitor of its own until the host says which there are.
    fn new(
        events: &EventLoop<'static, State>,
        display: &Display<State>,
        link: link::Link,
    ) -> Result<State, Box<dyn Error>> {
        let dh = display.handle();
        let mut seats = SeatState::new();
        let mut seat: Seat<State> = seats.new_wl_seat(&dh, "host");
        // The host says which keys there are; until then they are a plain keyboard's.
        let keyboard = seat.add_keyboard(XkbConfig::default(), 500, 30)?;
        let pointer = seat.add_pointer();
        let touch = seat.add_touch();

        let globals = Globals {
            activation: XdgActivationState::new::<State>(&dh),
            dialogs: XdgDialogState::new::<State>(&dh),
            decoration: XdgDecorationState::new::<State>(&dh),
            viewporter: ViewporterState::new::<State>(&dh),
            fractional_scale: FractionalScaleManagerState::new::<State>(&dh),
            single_pixel: SinglePixelBufferState::new::<State>(&dh),
            content_type: ContentTypeState::new::<State>(&dh),
            presentation: PresentationState::new::<State>(&dh, libc::CLOCK_MONOTONIC as u32),
            relative_pointer: RelativePointerManagerState::new::<State>(&dh),
            pointer_constraints: PointerConstraintsState::new::<State>(&dh),
            cursor_shape: CursorShapeManagerState::new::<State>(&dh),
            tablets: TabletManagerState::new::<State>(&dh),
            icons: XdgToplevelIconManager::new::<State>(&dh),
            text_input: text_input::global(&dh),
            x11_over: x11_over::global(&dh),
        };
        let mut state = State {
            handle: events.handle(),
            signal: events.get_signal(),
            display: dh.clone(),
            host: None,
            link,
            linked: false,
            has_served: false,
            answered: false,
            apps_connected: Arc::default(),
            apps_waiting: Vec::new(),
            loans: None,
            host_takes_gpu: true,
            pictures: None,
            kept: HashMap::new(),
            buffers: HashMap::new(),
            clock: Clock::new(Instant::now()),
            ticking: false,
            refreshes: 0,
            windows: BTreeMap::new(),
            next_window: 1,
            monitors: Vec::new(),
            host_places_popups: false,
            apps: crate::apps::Apps::of_this_system(),
            away: crate::away::Away::default(),
            maximize: crate::maximize::Buttons::kept(),
            compositor: CompositorState::new_v6::<State>(&dh),
            shm: ShmState::new::<State>(&dh, SHM_FORMATS),
            dmabuf: DmabufState::new(),
            dmabuf_global: None,
            _outputs: OutputManagerState::new_with_xdg_output::<State>(&dh),
            xdg_shell: XdgShellState::new::<State>(&dh),
            kde_decoration: KdeDecorationState::new::<State>(&dh, KdeDefault::Server),
            data_device: DataDeviceState::new::<State>(&dh),
            primary: PrimarySelectionState::new::<State>(&dh),
            xwayland_shell: XWaylandShellState::new::<State>(&dh),
            globals,
            seats,
            seat,
            keyboard,
            pointer,
            touch,
            input: input::Input::default(),
            text: text_input::TextInputs::default(),
            clips: clips::Clips::default(),
            pen: pen::Pen::default(),
            x11: xwayland::X11::default(),
            overs: x11_over::Overs::default(),
        };
        state.set_layout(crate::keymap::plain_layout());
        // An app that starts before the host said what monitors it has finds one all the same.
        state.set_monitors(Monitors {
            host_places_popups: false,
            monitors: vec![dsx_guest_windows::types::Monitor {
                name: "host".to_owned(),
                area: Some(windows::rect(0, 0, 1920, 1080)),
                work_area: Some(windows::rect(0, 0, 1920, 1080)),
                scale_120: 120,
                refresh_mhz: 60_000,
                main: true,
            }],
        });
        Ok(state)
    }
}

/// Runs as the user `uid` until the last app has gone. systemd has the displays then, and starts this
/// program again for the next app, also for one that connected meanwhile.
pub fn run(uid: u32) -> Result<(), Box<dyn Error>> {
    let (wayland, x11) = displays()?;
    let ready = devices::hold().and_then(|()| devices::become_user(uid));
    ready.inspect_err(|_| refuse([&wayland, &x11]))?;
    let mut events: EventLoop<'static, State> = EventLoop::try_new()?;
    let handle = events.handle();
    let display: Display<State> = Display::new()?;
    let (sender, receiver) = channel::channel();
    let link = link::start(distribution(), sender)?;
    let mut state = State::new(&events, &display, link)?;

    handle.insert_source(
        Generic::new(
            wayland,
            Interest::READ,
            smithay::reexports::calloop::Mode::Level,
        ),
        |_, socket, state| {
            while let Ok((stream, _)) = socket.accept() {
                state.apps_waiting.push(stream);
            }
            state.let_apps_in();
            Ok(PostAction::Continue)
        },
    )?;
    handle.insert_source(
        Generic::new(
            display,
            Interest::READ,
            smithay::reexports::calloop::Mode::Level,
        ),
        |_, display, state| {
            // SAFETY: the display is not dropped while the loop has it.
            unsafe { display.get_mut() }.dispatch_clients(state)?;
            Ok(PostAction::Continue)
        },
    )?;
    handle.insert_source(receiver, |event, _, state| {
        if let channel::Event::Msg(event) = event {
            state.link_event(event);
        }
    })?;
    state.listen_for_x11(x11);
    systemd_ready();

    events.run(None, &mut state, |state| {
        state.check_lock();
        state.follow_apps();
        if let Err(error) = state.display.flush_clients() {
            eprintln!("dsl-compositor: {error}");
        }
        // Here every app that connected this time is counted.
        if state.has_served && !state.linked {
            state.signal.stop();
        }
    })?;
    Ok(())
}

/// Tells systemd, when it started this program so, that apps can connect.
fn systemd_ready() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let Some(place) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(place.as_os_str());
    let address = match bytes.strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name),
        None => SocketAddr::from_pathname(&place),
    };
    let told =
        address.and_then(|address| UnixDatagram::unbound()?.send_to_addr(b"READY=1", &address));
    if let Err(error) = told {
        eprintln!("dsl-compositor: systemd is not told that it runs: {error}");
    }
}

impl State {
    /// Sends to the host, when there is one.
    pub fn tell(&mut self, body: Body) {
        if let Some(host) = &self.host {
            host.send(body);
        }
    }

    /// Lets the apps that wait connect, X11's too, once the host answered.
    fn let_apps_in(&mut self) {
        self.follow_apps();
        if !self.answered {
            return;
        }
        for app in std::mem::take(&mut self.apps_waiting) {
            let connected = Arc::clone(&self.apps_connected);
            connected.fetch_add(1, Ordering::Relaxed);
            let data = Arc::new(AppClient {
                compositor: CompositorClientState::default(),
                connected,
            });
            if let Err(error) = self.display.insert_client(app, data) {
                self.apps_connected.fetch_sub(1, Ordering::Relaxed);
                eprintln!("dsl-compositor: an app does not connect: {error}");
            }
        }
        self.start_x11();
    }

    /// Has the link to the host be there while there are apps.
    fn follow_apps(&mut self) {
        let wanted = !self.apps_waiting.is_empty()
            || self.apps_connected.load(Ordering::Relaxed) > 0
            || self.x11.is_used();
        if wanted != self.linked {
            self.linked = wanted;
            self.answered = false;
            self.link.want(wanted);
            self.has_served |= wanted;
        }
    }

    fn host_answered(&mut self) {
        // An answer that was on its way when the last app left is none for the next.
        if self.linked {
            self.answered = true;
            self.let_apps_in();
        }
    }

    fn link_event(&mut self, event: LinkEvent) {
        match event {
            LinkEvent::Up(host) => {
                self.host = Some(host);
                self.loans = None;
                self.apps.told_nobody();
                self.input_restarted();
                self.clips_restarted();
                for window in self.windows.values_mut() {
                    window.host_restarted();
                }
                self.tell_away();
                self.open_graphics();
                for id in self.windows.keys().copied().collect::<Vec<_>>() {
                    self.announce(id);
                }
            }
            LinkEvent::Down => {
                self.host = None;
                if self.loans.take().is_some() {
                    self.lose_graphics();
                }
                self.input_restarted();
                self.clips_restarted();
            }
            LinkEvent::Message(body) => self.message(*body),
            LinkEvent::Nobody => self.host_answered(),
        }
    }

    fn message(&mut self, body: Body) {
        match body {
            Body::WindowConfigure(configure) => self.configure(configure),
            Body::CloseWindow(close) => self.close(close.task_id),
            Body::Pointer(event) => self.pointer_event(event),
            Body::CapturedPointer(event) => self.captured_pointer(event),
            Body::Key(key) => self.key(key),
            Body::KeyboardLayout(layout) => self.set_layout(layout),
            Body::ImeComposition(composition) => self.ime_composition(composition),
            Body::ImeCommit(commit) => self.ime_commit(commit),
            Body::ImeDeleteSurrounding(deletion) => self.ime_delete(deletion),
            Body::DisplayVsync(vsync) => {
                let rates = self.monitors.iter().map(|one| one.about.refresh_mhz);
                let screens: Vec<Duration> =
                    rates.filter(|rate| *rate > 0).map(period_of).collect();
                let (since, period) = (vsync.since_vblank_ns, vsync.period_ns);
                self.clock.told(Instant::now(), since, period, &screens)
            }
            Body::Monitors(monitors) => {
                self.set_monitors(monitors);
                self.host_answered();
            }
            Body::RequestFrame(request) => {
                if let Some(window) = self.windows.get_mut(&request.task_id) {
                    window.frames.send_again();
                }
                self.draw(request.task_id);
            }
            Body::BufferReleased(released) => {
                self.buffer_released(released.display_id, released.image)
            }
            Body::BufferFormats(told) => self.host_shows(told),
            Body::MemoryLoans(loans) => {
                self.loans = Some([loans.key_high, loans.key_low]);
                self.open_graphics();
            }
            Body::LentBufferTaken(taken) => {
                if let Some(pictures) = self.pictures.as_mut() {
                    pictures.screen.lent(taken.image);
                }
            }
            Body::MemoryFrameTaken(taken) => self.frame_read(taken.display_id, taken.frame),
            Body::ClipOffer(offer) => self.host_offers(offer),
            Body::ClipRead(read) => self.host_reads(read),
            Body::ClipData(data) => self.host_data(data),
            Body::DragStep(step) => self.host_drags(step),
            // The rest is what this side says.
            _ => {}
        }
    }

    /// The host's desktop says what buffers it shows as they are.
    fn host_shows(&mut self, told: BufferFormats) {
        let formats: Vec<Format> = (told.formats.iter())
            .filter_map(|format| {
                Some(Format {
                    code: Fourcc::try_from(format.fourcc).ok()?,
                    modifier: Modifier::from(format.modifier),
                })
            })
            .collect();
        let takes_gpu = !formats.is_empty();
        if std::mem::replace(&mut self.host_takes_gpu, takes_gpu) != takes_gpu {
            self.open_graphics();
        }
        let Some(mut pictures) = self.pictures.take() else {
            return;
        };
        pictures.screen.host_shows(&formats);
        self.offer_buffers(&*pictures.screen);
        self.pictures = Some(pictures);
    }

    /// Offers the apps the formats of what draws now, when they are others than before.
    pub fn offer_buffers(&mut self, screen: &dyn Screen) {
        let formats = screen.formats();
        if let Some(global) = self.dmabuf_global.take() {
            self.dmabuf.destroy_global::<State>(&self.display, global);
        }
        if formats.is_empty() {
            // An app that finds no GPU buffers draws into shared memory.
            return;
        }
        self.dmabuf_global = Some(match screen.device() {
            Some(device) => match DmabufFeedbackBuilder::new(device, formats.clone()).build() {
                Ok(feedback) => self
                    .dmabuf
                    .create_global_with_default_feedback::<State>(&self.display, &feedback),
                Err(_) => self.dmabuf.create_global::<State>(&self.display, formats),
            },
            None => self.dmabuf.create_global::<State>(&self.display, formats),
        });
    }

    /// The host's monitors are the apps' outputs.
    fn set_monitors(&mut self, told: Monitors) {
        self.host_places_popups = told.host_places_popups;
        let mut before = std::mem::take(&mut self.monitors);
        for about in told.monitors {
            let old = before
                .iter()
                .position(|screenful| screenful.about.name == about.name)
                .map(|at| before.remove(at));
            let (output, global) = match old {
                Some(old) => (old.output, old.global),
                None => {
                    let output = Output::new(
                        about.name.clone(),
                        PhysicalProperties {
                            size: (0, 0).into(),
                            subpixel: Subpixel::Unknown,
                            make: "DSL".to_owned(),
                            model: "Host monitor".to_owned(),
                        },
                    );
                    let global = output.create_global::<State>(&self.display);
                    (output, global)
                }
            };
            let area = about.area.unwrap_or_default();
            let scale = windows::scale_of(about.scale_120);
            let mode = Mode {
                size: (area.right - area.left, area.bottom - area.top).into(),
                refresh: about.refresh_mhz as i32,
            };
            for old in output.modes() {
                if old != mode {
                    output.delete_mode(old);
                }
            }
            output.change_current_state(
                Some(mode),
                Some(Transform::Normal),
                Some(Scale::Fractional(scale)),
                Some(
                    (
                        (f64::from(area.left) / scale) as i32,
                        (f64::from(area.top) / scale) as i32,
                    )
                        .into(),
                ),
            );
            output.set_preferred(mode);
            self.monitors.push(Screenful {
                output,
                global,
                about,
            });
        }
        for gone in before {
            self.display.remove_global::<State>(gone.global);
        }
        self.scale_x11();
        for id in self.windows.keys().copied().collect::<Vec<_>>() {
            self.enter_output(id);
        }
    }

    /// The main monitor; the first when none is said to be.
    pub fn main_monitor(&self) -> Option<&Screenful> {
        self.monitors
            .iter()
            .find(|screenful| screenful.about.main)
            .or_else(|| self.monitors.first())
    }

    /// The GPU buffer the apps' image `image` is, closed when no buffer is it any more.
    fn forget_buffer(&mut self, buffer: &WlBuffer) {
        if let Some(pictures) = self.pictures.as_mut() {
            pictures.screen.buffer_gone(&buffer.id());
        }
        if let Some((image, _)) = self.buffers.remove(&buffer.id()) {
            if let Some(pictures) = self.pictures.as_mut() {
                pictures.close(image);
                // The last one's end ends the renderer, so it does not wait for a next frame.
                if let Err(error) = pictures.close_unused() {
                    eprintln!("dsl-compositor: an app's buffer is not let go of: {error}");
                }
            }
        }
    }
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(app) = client.get_data::<AppClient>() {
            return &app.compositor;
        }
        &client
            .get_data::<XWaylandClientData>()
            .expect("every connection is an app's or the X server's")
            .compositor_state
    }

    /// A buffer that the GPU still draws in is the surface's once the GPU is done, which the buffer
    /// itself says: the app's driver put the fence of its work into it.
    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<State, _>(surface, |state, _, surface| {
            let buffer = with_states(surface, |states| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                match &attributes.pending().buffer {
                    Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).cloned().ok(),
                    _ => None,
                }
            });
            let waits = buffer.and_then(|buffer| buffer.generate_blocker(Interest::READ).ok());
            let (Some((blocker, ready)), Some(client)) = (waits, surface.client()) else {
                return;
            };
            let waited = state.handle.insert_source(ready, move |_, _, state| {
                let display = state.display.clone();
                let client = state.client_compositor_state(&client);
                client.blocker_cleared(state, &display);
                Ok(())
            });
            if waited.is_ok() {
                add_blocker(surface, blocker);
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<State>(surface);
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.committed(&root);
        if *surface != root {
            return;
        }
        self.icon_committed(&root);
        self.cursor_committed(&root);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.surface_gone(&surface.id());
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, buffer: &WlBuffer) {
        self.forget_buffer(buffer);
    }
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        let image = buffer_image(&dmabuf);
        let (Some(image), Some(pictures)) = (image, self.pictures.as_mut()) else {
            notifier.failed();
            return;
        };
        if !pictures.screen.takes(&dmabuf) {
            notifier.failed();
            return;
        }
        if let Err(error) = pictures.open(image, &dmabuf) {
            eprintln!("dsl-compositor: an app's buffer is not shown: {error}");
            notifier.failed();
            return;
        }
        match notifier.successful::<State>() {
            Ok(buffer) => {
                self.buffers.insert(buffer.id(), (image, dmabuf));
            }
            // The app is gone already.
            Err(_) => pictures.close(image),
        }
    }
}

impl OutputHandler for State {}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let scale = self
            .window_of(&root)
            .and_then(|id| self.windows.get(&id))
            .map(|window| window.scale)
            .or_else(|| {
                self.main_monitor()
                    .map(|screenful| windows::scale_of(screenful.about.scale_120))
            })
            .unwrap_or(1.0);
        with_states(&surface, |states| {
            with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale));
        });
    }
}

smithay::delegate_compositor!(State);
smithay::delegate_shm!(State);
smithay::delegate_dmabuf!(State);
smithay::delegate_output!(State);
smithay::delegate_seat!(State);
smithay::delegate_xdg_shell!(State);
smithay::delegate_xdg_dialog!(State);
smithay::delegate_xdg_decoration!(State);
smithay::delegate_kde_decoration!(State);
smithay::delegate_xdg_activation!(State);
smithay::delegate_xdg_toplevel_icon!(State);
smithay::delegate_viewporter!(State);
smithay::delegate_fractional_scale!(State);
smithay::delegate_single_pixel_buffer!(State);
smithay::delegate_content_type!(State);
smithay::delegate_presentation!(State);
smithay::delegate_relative_pointer!(State);
smithay::delegate_pointer_constraints!(State);
smithay::delegate_cursor_shape!(State);
smithay::delegate_data_device!(State);
smithay::delegate_primary_selection!(State);
smithay::delegate_xwayland_shell!(State);

#[cfg(test)]
#[path = "server/tests.linux.rs"]
mod tests;
