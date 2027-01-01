//! What an app is told, by an app that the test plays on a connection of its own.

use std::fs::File;
use std::os::fd::{AsFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;

use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};

use dsx_guest_windows::types::Monitor;
use dsx_protocol::control::{self, PointerAction, PointerEvent, PointerTool};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use super::*;

/// An app with one window.
#[derive(Default)]
struct App {
    compositor: Option<wl_compositor::WlCompositor>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    /// What the window was told to be, before what it was told next.
    states: Option<Vec<u32>>,
    configured: bool,
    window: Option<xdg_surface::XdgSurface>,
    /// How many of its menus it was told to close.
    dismissed: u32,
    /// How often it was told to draw its next frame.
    called: u32,
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        app: &mut App,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<App>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            if interface == wl_compositor::WlCompositor::interface().name {
                app.compositor = Some(registry.bind(name, 4, queue, ()));
            } else if interface == xdg_wm_base::XdgWmBase::interface().name {
                app.shell = Some(registry.bind(name, 2, queue, ()));
            } else if interface == wl_shm::WlShm::interface().name {
                app.shm = Some(registry.bind(name, 1, queue, ()));
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for App {
    fn event(
        app: &mut App,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let xdg_toplevel::Event::Configure { states, .. } = event {
            let states = states.chunks_exact(4);
            let states = states.map(|state| u32::from_ne_bytes(state.try_into().unwrap()));
            app.states.get_or_insert(states.collect());
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(
        app: &mut App,
        window: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            window.ack_configure(serial);
            app.configured = true;
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for App {
    fn event(
        app: &mut App,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        app.dismissed += u32::from(matches!(event, xdg_popup::Event::PopupDone));
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for App {
    fn event(
        app: &mut App,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        app.called += u32::from(matches!(event, wl_callback::Event::Done { .. }));
    }
}

wayland_client::delegate_noop!(App: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(App: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(App: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(App: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(App: ignore xdg_positioner::XdgPositioner);
wayland_client::delegate_noop!(App: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(App: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(App: ignore wl_buffer::WlBuffer);

/// An app on the connection `stream`, whose new window was told what it is.
fn opened(stream: UnixStream) -> (EventQueue<App>, App, wl_surface::WlSurface) {
    let connection = Connection::from_socket(stream).unwrap();
    let mut events = connection.new_event_queue::<App>();
    let queue = events.handle();
    let mut app = App::default();
    connection.display().get_registry(&queue, ());
    events.roundtrip(&mut app).unwrap();
    let surface = (app.compositor.as_ref().unwrap()).create_surface(&queue, ());
    let shell = app.shell.clone().unwrap();
    let window = shell.get_xdg_surface(&surface, &queue, ());
    window.get_toplevel(&queue, ());
    surface.commit();
    while !app.configured {
        events.blocking_dispatch(&mut app).unwrap();
    }
    app.window = Some(window);
    (events, app, surface)
}

/// A buffer of the CPU's of `width` by `height` pixels.
fn buffer(app: &App, queue: &QueueHandle<App>, width: i32, height: i32) -> wl_buffer::WlBuffer {
    // SAFETY: a string that ends with a zero; the descriptor is this function's own.
    let memory = unsafe {
        let memory = libc::memfd_create(c"frame".as_ptr(), libc::MFD_CLOEXEC);
        assert!(memory >= 0);
        File::from_raw_fd(memory)
    };
    let bytes = width * height * 4;
    memory.set_len(bytes as u64).unwrap();
    let pool = (app.shm.as_ref().unwrap()).create_pool(memory.as_fd(), bytes, queue, ());
    let format = wl_shm::Format::Argb8888;
    pool.create_buffer(0, width, height, width * 4, format, queue, ())
}

/// Serves `app` until it is done, and gives what it saw. The host said `told` before; no host answers
/// meanwhile, and nothing here waits for one.
fn serve<T: Send + 'static>(
    told: Vec<Body>,
    app: impl FnOnce(UnixStream) -> T + Send + 'static,
) -> T {
    serve_and(told, app, |_| {})
}

/// [`serve`], where `look` sees the compositor each time it has heard something.
fn serve_and<T: Send + 'static>(
    told: Vec<Body>,
    app: impl FnOnce(UnixStream) -> T + Send + 'static,
    mut look: impl FnMut(&mut State),
) -> T {
    /// Far more than it takes, for a test that fails and does not stand still.
    const MOST: Duration = Duration::from_secs(20);
    let mut events: EventLoop<'static, State> = EventLoop::try_new().unwrap();
    let mut display: Display<State> = Display::new().unwrap();
    let mut state = State::new(&events, &display, link::Link::default()).unwrap();
    for body in told {
        state.message(body);
    }
    let (own, theirs) = UnixStream::pair().unwrap();
    let data = Arc::new(AppClient {
        compositor: CompositorClientState::default(),
        connected: Arc::new(AtomicUsize::new(1)),
    });
    let connected = Arc::clone(&data.connected);
    display.handle().insert_client(own, data).unwrap();
    let ready = display.backend().poll_fd().try_clone_to_owned().unwrap();
    let mode = smithay::reexports::calloop::Mode::Level;
    (events.handle())
        .insert_source(Generic::new(ready, Interest::READ, mode), |_, _, _| {
            Ok(PostAction::Continue)
        })
        .unwrap();
    // The app's connection ends with its thread.
    let app = std::thread::spawn(move || app(theirs));
    let end = Instant::now() + MOST;
    while connected.load(Ordering::Relaxed) > 0 {
        let left = end.checked_duration_since(Instant::now());
        let left = left.expect("the app still waits for the compositor");
        events.dispatch(Some(left), &mut state).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        look(&mut state);
        display.flush_clients().unwrap();
    }
    app.join().unwrap()
}

/// GTK leaves the corners of a window clear that is not said to be in a frame, and they are black on
/// the host. An app that hangs after its first frame never draws another, so the first has to be right.
#[test]
fn l_fr4_an_app_fills_its_window_to_the_corners_from_its_first_frame_on() {
    let told = serve(Vec::new(), |stream| opened(stream).1.states.unwrap());
    for side in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        assert!(told.contains(&(side as u32)), "{side:?} is not in {told:?}");
    }
}

/// Draws `count` frames, each once the one before is shown, and says how long that took.
fn draw(stream: UnixStream, count: u32) -> Duration {
    const SIDE: i32 = 8;
    let (mut events, mut app, surface) = opened(stream);
    let queue = events.handle();
    let buffer = buffer(&app, &queue, SIDE, SIDE);
    let started = Instant::now();
    for frame in 1..=count {
        surface.frame(&queue, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, SIDE, SIDE);
        surface.commit();
        while app.called < frame {
            events.blocking_dispatch(&mut app).unwrap();
        }
    }
    started.elapsed()
}

/// A window showed its first frame, was covered for more than six minutes and showed the next. The host
/// took the time between them for how often its screen refreshes, and no window of any app was told to
/// draw again for as long.
#[test]
fn l_fr4_apps_draw_on_after_one_window_showed_nothing_new_for_minutes() {
    let paused = Body::DisplayVsync(control::DisplayVsync {
        since_vblank_ns: 0,
        period_ns: 398_725_000_000,
    });
    let took = serve(vec![paused], |stream| draw(stream, 5));
    assert!(took < Duration::from_secs(5), "five frames took {took:?}");
}

/// How wide the shadow around the menus of the app below is.
const SHADOW: i32 = 10;

/// A menu below a part of its window that is `beside` from the top: 40 by 30 units, with a shadow
/// around it that takes no input, as GTK's popovers have.
fn menu(
    (events, app): (&mut EventQueue<App>, &mut App),
    parent: &xdg_surface::XdgSurface,
    beside: (i32, i32),
) -> xdg_surface::XdgSurface {
    const BODY: (i32, i32) = (40, 30);
    let queue = events.handle();
    let compositor = app.compositor.clone().unwrap();
    let shell = app.shell.clone().unwrap();
    let place = shell.create_positioner(&queue, ());
    place.set_size(BODY.0, BODY.1);
    place.set_anchor_rect(beside.0, beside.1 - 1, 1, 1);
    place.set_anchor(xdg_positioner::Anchor::BottomLeft);
    place.set_gravity(xdg_positioner::Gravity::BottomRight);
    place.set_constraint_adjustment(xdg_positioner::ConstraintAdjustment::FlipY);
    let surface = compositor.create_surface(&queue, ());
    let own = shell.get_xdg_surface(&surface, &queue, ());
    own.get_popup(Some(parent), &place, &queue, ());
    app.configured = false;
    surface.commit();
    while !app.configured {
        events.blocking_dispatch(app).unwrap();
    }
    own.set_window_geometry(SHADOW, SHADOW, BODY.0, BODY.1);
    let region = compositor.create_region(&queue, ());
    region.add(SHADOW, SHADOW, BODY.0, BODY.1);
    surface.set_input_region(Some(&region));
    let (width, height) = (BODY.0 + 2 * SHADOW, BODY.1 + 2 * SHADOW);
    let buffer = buffer(app, &queue, width, height);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    own
}

/// An app whose window of 200 by 100 has a menu at each of `places`, every one but the first in the
/// one before. `check` sees the compositor once they are drawn; the app ends with `dismissed` of
/// its menus closed.
fn with_menus(
    told: Vec<Body>,
    places: &'static [(i32, i32)],
    dismissed: u32,
    mut check: impl FnMut(&mut State, &[i32]),
) {
    let (done, checked) = mpsc::channel();
    let mut done = Some(done);
    serve_and(
        told,
        move |stream| {
            let (mut events, mut app, surface) = opened(stream);
            let queue = events.handle();
            let buffer = buffer(&app, &queue, 200, 100);
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            let mut parent = app.window.clone().unwrap();
            for place in places {
                parent = menu((&mut events, &mut app), &parent, *place);
            }
            events.roundtrip(&mut app).unwrap();
            // Until the test has seen it, or failed.
            let _ = checked.recv();
            while app.dismissed < dismissed {
                events.blocking_dispatch(&mut app).unwrap();
            }
            events.roundtrip(&mut app).unwrap();
            assert_eq!(app.dismissed, dismissed);
        },
        |state| {
            let ids: Vec<i32> = state.windows.keys().copied().collect();
            let drawn = ids.iter().all(|id| state.picture(*id).is_some());
            if ids.len() == places.len() + 1 && drawn {
                if let Some(done) = done.take() {
                    check(state, &ids);
                    let _ = done.send(());
                }
            }
        },
    );
    assert!(done.is_none(), "the menus were never there");
}

/// Where the host is told that a menu is, and how large.
fn told_of(state: &State, id: i32) -> ((i32, i32), (i32, i32)) {
    let told = state.described(id).unwrap();
    let bounds = told.window.unwrap().bounds.unwrap();
    let popup = told.popup.unwrap();
    let size = (bounds.right - bounds.left, bounds.bottom - bounds.top);
    ((popup.left, popup.top), size)
}

/// GTK's popover was cut off at its window geometry, and its shadow ended in a rectangle.
#[test]
fn l_fr4_a_menu_is_shown_with_the_shadow_its_app_draws_around_it() {
    with_menus(Vec::new(), &[(20, 40)], 0, |state, ids| {
        // Everything it drew, and the menu itself where the app wants it.
        assert_eq!(told_of(state, ids[1]), ((10, 30), (60, 50)));
        // A window's own shadow is the host's.
        assert_eq!(state.picture(ids[0]), state.geometry(ids[0]));
    });
}

#[test]
fn l_fr4_a_menu_of_a_menu_is_beside_it_and_not_beside_its_shadow() {
    with_menus(Vec::new(), &[(20, 40), (40, 5)], 0, |state, ids| {
        assert_eq!(told_of(state, ids[1]).0, (10, 30));
        // Both pictures begin as far outside of their menus.
        assert_eq!(told_of(state, ids[2]), ((40, 5), (60, 50)));
    });
}

/// A monitor of 300 by 100 pixels.
fn low_monitor() -> Body {
    let area = control::Rect {
        left: 0,
        top: 0,
        right: 300,
        bottom: 100,
    };
    Body::Monitors(Monitors {
        monitors: vec![Monitor {
            name: "one".to_owned(),
            area: Some(area),
            work_area: Some(area),
            scale_120: 120,
            refresh_mhz: 60_000,
            main: true,
        }],
        host_places_popups: false,
    })
}

#[test]
fn l_fr4_a_menu_turns_at_the_edge_of_the_monitor_and_its_shadow_does_not_count() {
    // The menu ends at the last row; its shadow reaches past it.
    with_menus(vec![low_monitor()], &[(20, 70)], 0, |state, ids| {
        assert_eq!(told_of(state, ids[1]).0, (10, 60));
    });
    // One row further down there is no room for the menu: it goes above, and ends where the part
    // it is beside begins.
    with_menus(vec![low_monitor()], &[(20, 71)], 0, |state, ids| {
        assert_eq!(told_of(state, ids[1]).0, (10, 70 - 30 - SHADOW));
    });
}

fn mouse(id: i32, (x, y): (i32, i32), action: PointerAction, buttons: u32) -> PointerEvent {
    PointerEvent {
        task_id: id,
        x: x as f32,
        y: y as f32,
        tool: PointerTool::Mouse as i32,
        action: action as i32,
        buttons,
        ..PointerEvent::default()
    }
}

#[test]
fn l_fr4_the_pointer_goes_through_the_shadow_of_a_menu_to_what_lies_below() {
    with_menus(Vec::new(), &[(20, 40)], 0, |state, ids| {
        let (window, menu) = (ids[0], ids[1]);
        let surface = |state: &State, id: i32| state.windows[&id].surface();
        // The host names the menu's window for all of it. The pointer goes into the menu, over its
        // left edge at 10, and back out.
        for (x, over) in [
            (5, window),
            (9, window),
            (10, menu),
            (30, menu),
            (9, window),
        ] {
            state.pointer_event(mouse(menu, (x, 25), PointerAction::HoverMove, 0));
            let focus = state.pointer.current_focus();
            assert_eq!(focus, surface(state, over), "at {x}");
        }
        // Its place there: the menu's picture begins at 10, 30 in the window.
        let at = state.pointer.current_location();
        assert_eq!((at.x, at.y), (19.0, 55.0));
        // A press there is the window's until it ends, wherever the pointer is.
        state.pointer_event(mouse(menu, (5, 25), PointerAction::Down, 1));
        state.pointer_event(mouse(menu, (-30, 25), PointerAction::Move, 1));
        assert_eq!(state.pointer.current_focus(), surface(state, window));
        let at = state.pointer.current_location();
        assert_eq!((at.x, at.y), (-20.0, 55.0));
        state.pointer_event(mouse(menu, (5, 25), PointerAction::Up, 0));
    });
}

#[test]
fn l_fr4_a_press_in_the_shadow_of_a_menu_closes_it_as_one_outside() {
    // Below the window, so nothing of the app's is under the shadow.
    with_menus(Vec::new(), &[(20, 90)], 1, |state, ids| {
        let menu = ids[1];
        state.windows.get_mut(&menu).unwrap().grabs = true;
        state.pointer_event(mouse(menu, (30, 20), PointerAction::Down, 1));
        state.pointer_event(mouse(menu, (30, 20), PointerAction::Up, 0));
        state.pointer_event(mouse(menu, (30, 45), PointerAction::Down, 1));
    });
}

/// The host opens its layouts over the button of an app's own title bar, which only the app knows.
#[test]
fn x_fr9_a_click_that_an_app_maximizes_on_tells_where_its_button_is() {
    with_menus(Vec::new(), &[], 0, |state, ids| {
        let window = ids[0];
        // Nothing of the user's own state is read or written here.
        state.maximize = Default::default();
        state.windows.get_mut(&window).unwrap().frames.size = Some((200, 100));
        let click = |state: &mut State, at: (i32, i32)| {
            state.pointer_event(mouse(window, at, PointerAction::HoverMove, 0));
            state.pointer_event(mouse(window, at, PointerAction::Down, 1));
            state.pointer_event(mouse(window, at, PointerAction::Up, 0));
        };
        let known = |state: &State| {
            let app = "org.example.App";
            state.maximize.of(app).map(|button| button.area(200.0))
        };
        let app = state.windows[&window].surface().unwrap();
        smithay::wayland::compositor::with_states(&app, |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>().unwrap();
            data.lock().unwrap().app_id = Some("org.example.App".to_owned());
        });
        // Two clicks on the bar itself maximize too, and say nothing of a button.
        click(state, (60, 20));
        click(state, (60, 20));
        state.learn_maximize(window);
        assert_eq!(known(state), None);
        click(state, (150, 20));
        state.learn_maximize(window);
        assert_eq!(known(state), Some([138.0, 8.0, 162.0, 32.0]));
        let told = state.described(window).unwrap().maximize_button.unwrap();
        assert_eq!(
            (told.left, told.top, told.right, told.bottom),
            (138, 8, 162, 32)
        );
    });
}
