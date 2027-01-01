//! The apps' windows and the host's: what a window of an app is, what the host is told of it,
//! and what the host's user did to it. The host moves, sizes and stacks windows; nothing of
//! that is decided here.

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{
    window_call::Call, AppDescribed, Edge, MenuPlace, Popup, WindowCall, WindowConfigure,
    WindowUpdated,
};
use dsx_protocol::control;
use smithay::desktop::utils::bbox_from_surface_tree;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{
    ResizeEdge, State as TopState, XdgToplevel,
};
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
    Mode as KdeMode, OrgKdeKwinServerDecoration,
};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Resource, WEnum};
use smithay::utils::{Logical, Point, Rectangle, Serial, Size};
use smithay::wayland::compositor::{send_surface_state, with_states, with_surface_tree_downward, TraversalAction};
use smithay::wayland::fractional_scale::with_fractional_scale;
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::dialog::XdgDialogHandler;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use smithay::wayland::xdg_toplevel_icon::{ToplevelIconCachedState, XdgToplevelIconHandler};
use smithay::xwayland::X11Surface;

use dsx_base::process_states::Said;

use super::frames::Frames;
use super::State;
use crate::frame::units;
use crate::maximize::Button;

/// What an app calls its window.
#[derive(Debug, Clone, PartialEq)]
pub enum Role {
    Toplevel(ToplevelSurface),
    Popup(PopupSurface),
    X11(X11Surface),
}

pub struct Window {
    pub role: Role,
    /// The renderer's display its frames go to, which the host gives; 0 until then.
    pub display: u32,
    /// The renderer's own number for that; 0 where it has none.
    pub renderer_display: u32,
    /// The host's pixels for one of the window's units.
    pub scale: f64,
    /// The size the host's window has, when the host decides it.
    pub asked: Option<(u32, u32)>,
    /// Where the window's client area is on the host's desktop, in its pixels.
    pub place: (i32, i32),
    pub maximized: bool,
    pub full_screen: bool,
    pub activated: bool,
    /// The host's window is minimized: the app draws nothing for it.
    pub suspended: bool,
    /// The app draws the title bar and the buttons itself.
    pub draws_frame: bool,
    /// The app asked for the pointer and the keyboard for its menu.
    pub grabs: bool,
    /// The parent's window; 0 for none.
    pub parent: i32,
    /// The app gave its window a picture that the host was not told of.
    new_icon: bool,
    /// What the host was last told.
    told: Option<WindowUpdated>,
    /// What the app asked before the host had the window.
    waiting: Vec<Call>,
    pub frames: Frames,
}

impl Window {
    pub fn new(role: Role, scale: f64) -> Window {
        Window {
            role,
            display: 0,
            renderer_display: 0,
            scale,
            asked: None,
            place: (0, 0),
            maximized: false,
            full_screen: false,
            activated: false,
            suspended: false,
            draws_frame: true,
            grabs: false,
            parent: 0,
            new_icon: true,
            told: None,
            waiting: Vec::new(),
            frames: Frames::default(),
        }
    }

    pub fn surface(&self) -> Option<WlSurface> {
        match &self.role {
            Role::Toplevel(toplevel) => Some(toplevel.wl_surface().clone()),
            Role::Popup(popup) => Some(popup.wl_surface().clone()),
            Role::X11(window) => window.wl_surface(),
        }
    }

    pub fn is_popup(&self) -> bool {
        match &self.role {
            Role::Toplevel(_) => false,
            Role::Popup(_) => true,
            Role::X11(window) => window.is_override_redirect(),
        }
    }

    /// Another window manager answers, which knows nothing of the window.
    pub fn host_restarted(&mut self) {
        self.told = None;
        self.new_icon = true;
        self.display = 0;
        self.suspended = false;
    }
}

pub fn rect(left: i32, top: i32, right: i32, bottom: i32) -> control::Rect {
    control::Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// The scale the host counts in 120ths.
pub fn scale_of(scale_120: u32) -> f64 {
    f64::from(scale_120.clamp(60, 1200)) / 120.0
}

/// What a window always is. The host's window has the frame's edges, its round corners and its shadow,
/// so an app that draws its own title bar is to fill its window to the corners and to draw no shadow
/// around it: what an app leaves clear at a corner is black on the host.
const FRAMED: [TopState; 4] = [
    TopState::TiledLeft,
    TopState::TiledRight,
    TopState::TiledTop,
    TopState::TiledBottom,
];

/// A side or a corner as an app's menu names it (xdg_positioner's numbers).
fn side(positioner: u32) -> Edge {
    match positioner {
        1 => Edge::Top,
        2 => Edge::Bottom,
        3 => Edge::Left,
        4 => Edge::Right,
        5 => Edge::TopLeft,
        6 => Edge::BottomLeft,
        7 => Edge::TopRight,
        8 => Edge::BottomRight,
        _ => Edge::Unspecified,
    }
}

/// The app ID of a window's app; empty when it says none.
fn app_of(toplevel: &ToplevelSurface) -> String {
    with_states(toplevel.wl_surface(), |states| {
        let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
        data.lock().ok()?.app_id.clone()
    })
    .unwrap_or_default()
}

fn pixels(units: i32, scale: f64) -> u32 {
    (f64::from(units.max(0)) * scale).round() as u32
}

/// The size of a window whose app has drawn all that it was told, `drawn`: the app may have chosen
/// it itself since. None while the app is still to follow what it was told last.
fn size_chosen(role: &Role, drawn: Option<Size<i32, Logical>>) -> Option<Size<i32, Logical>> {
    let Role::Toplevel(toplevel) = role else {
        return None;
    };
    let told = toplevel.with_pending_state(|state| state.size);
    let followed = toplevel.is_initial_configure_sent() && toplevel.current_state().size == told;
    drawn.filter(|_| followed)
}

impl State {
    pub fn window_of(&self, surface: &WlSurface) -> Option<i32> {
        self.windows
            .iter()
            .find(|(_, window)| window.surface().as_ref() == Some(surface))
            .map(|(id, _)| *id)
    }

    fn id_of(&self, role: &Role) -> Option<i32> {
        self.windows
            .iter()
            .find(|(_, window)| window.role == *role)
            .map(|(id, _)| *id)
    }

    pub fn x11_window(&self, window: &X11Surface) -> Option<i32> {
        self.id_of(&Role::X11(window.clone()))
    }

    pub fn main_scale(&self) -> f64 {
        self.main_monitor()
            .map_or(1.0, |screenful| scale_of(screenful.about.scale_120))
    }

    pub fn add_window(&mut self, window: Window) -> i32 {
        let id = self.next_window;
        // The upper numbers are the host's own windows'.
        self.next_window = if id >= 0x3fff_ffff { 1 } else { id + 1 };
        self.windows.insert(id, window);
        id
    }

    pub fn remove_window(&mut self, id: i32) {
        let Some(window) = self.windows.remove(&id) else {
            return;
        };
        if window.told.is_some() {
            self.tell(Body::WindowRemoved(control::TaskRemoved { task_id: id }));
        }
        window.frames.end(self.pictures.as_mut(), window.display);
        self.input_window_gone(id);
        self.tell_away();
    }

    /// The process of the app that a window is of, 0 when it is not known.
    fn process_of(&self, role: &Role) -> u32 {
        let toplevel = match role {
            Role::Toplevel(toplevel) => toplevel,
            Role::Popup(_) => return 0,
            Role::X11(x11) => return x11.pid().unwrap_or(0),
        };
        let client = toplevel.wl_surface().client();
        let program = client.and_then(|one| one.get_credentials(&self.display).ok());
        program.map_or(0, |one| one.pid as u32)
    }

    /// Tells the kernel of the apps that the user sees no window of any more, or one again.
    pub(super) fn tell_away(&mut self) {
        let Some(states) = super::devices::states() else {
            return;
        };
        let windows: Vec<(u32, bool)> = (self.windows.values())
            .filter(|window| !window.is_popup())
            .map(|window| (self.process_of(&window.role), window.suspended))
            .collect();
        for (process, away) in self.away.now(windows) {
            let said = if away { Said::Away } else { Said::Shown };
            if let Err(why) = states.say(said, process) {
                eprintln!(
                    "dsl-compositor: the kernel does not take that {process} is {said:?}: {why}"
                );
            }
        }
    }

    /// The part of a window's surface that is the window, in its units: without the shadow an
    /// app draws around itself.
    pub fn geometry(&self, id: i32) -> Option<Rectangle<i32, Logical>> {
        let window = self.windows.get(&id)?;
        let surface = window.surface()?;
        let drawn = bbox_from_surface_tree(&surface, (0, 0));
        // An app of X11 that draws with the GPU alone gives the X server nothing to show.
        let is_over = matches!(&window.role, Role::X11(window) if {
            let mut overs = self.overs.of(window.window_id());
            overs.any(|(over, _)| !bbox_from_surface_tree(over, (0, 0)).is_empty())
        });
        if drawn.is_empty() && !is_over {
            return None;
        }
        if let Role::X11(window) = &window.role {
            let size = window.geometry().size;
            return Some(Rectangle::from_size(size)).filter(|all| !all.is_empty());
        }
        let said = with_states(&surface, |states| {
            states
                .cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry
        });
        said.and_then(|said| said.intersection(drawn))
            .or(Some(drawn))
            .filter(|geometry| !geometry.is_empty())
    }

    /// The part of a window's surface that the host shows, in its units. A popup has no frame of
    /// the host's, so the shadow its app draws around it is all it has: everything it drew is
    /// shown, while only the popup itself ([`State::geometry`]) says where it is.
    pub fn picture(&self, id: i32) -> Option<Rectangle<i32, Logical>> {
        let window = self.windows.get(&id)?;
        let Role::Popup(popup) = &window.role else {
            return self.geometry(id);
        };
        let drawn = bbox_from_surface_tree(popup.wl_surface(), (0, 0));
        Some(drawn).filter(|drawn| !drawn.is_empty())
    }

    /// Where the corner of what the host shows of a window is from the window's own, in its
    /// units: up and to the left by the shadow a popup draws there.
    pub fn around(&self, id: i32) -> Point<i32, Logical> {
        match (self.picture(id), self.geometry(id)) {
            (Some(picture), Some(own)) => picture.loc - own.loc,
            _ => Point::default(),
        }
    }

    /// The monitor a window is on.
    pub fn output_of(&self, id: i32) -> Option<Output> {
        let mut place = self.windows.get(&id).map(|window| (id, window))?;
        while place.1.is_popup() {
            match self.windows.get(&place.1.parent) {
                Some(parent) => place = (place.1.parent, parent),
                None => break,
            }
        }
        let window = place.1;
        let (width, height) = window.asked.or(window.frames.size).unwrap_or((1, 1));
        let middle = (
            window.place.0 + width as i32 / 2,
            window.place.1 + height as i32 / 2,
        );
        self.monitors
            .iter()
            .find(|screenful| {
                screenful.about.area.as_ref().is_some_and(|area| {
                    (area.left..area.right).contains(&middle.0)
                        && (area.top..area.bottom).contains(&middle.1)
                })
            })
            .or_else(|| self.main_monitor())
            .map(|screenful| screenful.output.clone())
    }

    /// Tells the surfaces of a window which monitor they are on, and its scale.
    pub fn enter_output(&self, id: i32) {
        let (Some(window), Some(output)) = (self.windows.get(&id), self.output_of(id)) else {
            return;
        };
        let Some(surface) = window.surface() else {
            return;
        };
        let scale = window.scale;
        with_surface_tree_downward(
            &surface,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, states, _| {
                for other in &self.monitors {
                    if other.output != output {
                        other.output.leave(surface);
                    }
                }
                output.enter(surface);
                send_surface_state(
                    surface,
                    states,
                    scale.ceil() as i32,
                    smithay::utils::Transform::Normal,
                );
                with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale));
            },
            |_, _, _| true,
        );
    }

    /// Something was committed on the window's surfaces.
    pub fn committed(&mut self, root: &WlSurface) {
        let window = self.window_of(root).or_else(|| self.window_below(root));
        let Some(id) = window else {
            return;
        };
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        match &window.role {
            Role::Toplevel(toplevel) => {
                if !toplevel.is_initial_configure_sent() {
                    // The app may choose its size; the host answers what its window became.
                    if let Some((width, height)) = window.asked {
                        let size = units((width, height), window.scale);
                        toplevel.with_pending_state(|state| state.size = Some(size.into()));
                    }
                    toplevel.send_configure();
                    self.enter_output(id);
                    return;
                }
            }
            Role::Popup(popup) => {
                if !popup.is_initial_configure_sent() {
                    if let Err(error) = popup.send_configure() {
                        eprintln!("dsl-compositor: a menu is not placed: {error:?}");
                    }
                    self.enter_output(id);
                    return;
                }
            }
            Role::X11(_) => {}
        }
        if self.geometry(id).is_none() {
            // The app took its content away: the window is not there until it draws again.
            if let Some(window) = self.windows.get_mut(&id) {
                if window.told.take().is_some() {
                    window.host_restarted();
                    let display = window.display;
                    let frames = std::mem::take(&mut window.frames);
                    frames.end(self.pictures.as_mut(), display);
                    self.tell(Body::WindowRemoved(control::TaskRemoved { task_id: id }));
                    self.input_window_gone(id);
                    if let Some(Window {
                        role: Role::Toplevel(toplevel),
                        ..
                    }) = self.windows.get(&id)
                    {
                        toplevel.reset_initial_configure_sent();
                    }
                    self.tell_away();
                }
            }
            return;
        }
        self.announce(id);
        self.draw(id);
    }

    /// The window as the host is told of it.
    pub(super) fn described(&self, id: i32) -> Option<WindowUpdated> {
        let window = self.windows.get(&id)?;
        let picture = self.picture(id)?;
        let scale = window.scale;
        let (width, height) = window.frames.size.unwrap_or((
            pixels(picture.size.w, scale).max(1),
            pixels(picture.size.h, scale).max(1),
        ));
        let (left, top) = window.place;
        let mut told = WindowUpdated {
            window: Some(control::TaskUpdated {
                task_id: id,
                bounds: Some(rect(left, top, left + width as i32, top + height as i32)),
                focused: window.activated,
                fullscreen: window.full_screen,
                density_dpi: (96.0 * scale).round() as u32,
                ..Default::default()
            }),
            app_draws_frame: window.draws_frame,
            parent_id: window.parent,
            ..Default::default()
        };
        let about = told.window.as_mut()?;
        let mut limits = |least: Size<i32, Logical>, most: Size<i32, Logical>| {
            about.min_width = pixels(least.w, scale);
            about.min_height = pixels(least.h, scale);
            about.max_width = pixels(most.w, scale);
            about.max_height = pixels(most.h, scale);
            about.non_resizeable = !least.is_empty() && least == most;
        };
        match &window.role {
            Role::Toplevel(toplevel) => {
                let (least, most) = with_states(toplevel.wl_surface(), |states| {
                    let mut cached = states.cached_state.get::<SurfaceCachedState>();
                    let now = cached.current();
                    (now.min_size, now.max_size)
                });
                limits(least, most);
                about.package_name = app_of(toplevel);
                told.process_id = self.process_of(&window.role);
                with_states(toplevel.wl_surface(), |states| {
                    if let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() {
                        if let Ok(data) = data.lock() {
                            about.label = data.title.clone().unwrap_or_default();
                        }
                    }
                });
            }
            Role::Popup(popup) => {
                let (place, wanted) =
                    popup.with_pending_state(|state| (state.geometry, state.positioner));
                let host = |units: i32| (f64::from(units) * scale).round() as i32;
                // From corner to corner of what the host shows of the two: the parent may be a
                // popup with a shadow as well.
                let around = self.around(id);
                let from = place.loc + around - self.around(window.parent);
                let mut popup = Popup {
                    left: host(from.x),
                    top: host(from.y),
                    touchable: true,
                    ..Default::default()
                };
                if self.host_places_popups {
                    // Where it ended up does not change where the app wants it.
                    let asked = wanted.get_geometry().loc;
                    popup.left = host(asked.x);
                    popup.top = host(asked.y);
                    let part = wanted.anchor_rect;
                    popup.beside = Some(rect(
                        host(part.loc.x),
                        host(part.loc.y),
                        host(part.loc.x + part.size.w),
                        host(part.loc.y + part.size.h),
                    ));
                    popup.anchor = side(wanted.anchor_edges as u32) as i32;
                    popup.gravity = side(wanted.gravity as u32) as i32;
                    popup.offset_x = host(wanted.offset.x);
                    popup.offset_y = host(wanted.offset.y);
                    popup.adjust = wanted.constraint_adjustment.bits();
                    // It places the popup itself, and the shadow lies where it falls.
                    let own = self.geometry(id)?.size;
                    popup.body = Some(rect(
                        host(-around.x),
                        host(-around.y),
                        host(own.w - around.x),
                        host(own.h - around.y),
                    ));
                }
                told.popup = Some(popup.into());
            }
            Role::X11(x11) => {
                limits(
                    x11.min_size().unwrap_or_default(),
                    x11.max_size().unwrap_or_default(),
                );
                told.process_id = self.process_of(&window.role);
                about.label = x11.title();
                about.package_name = x11.class();
                if window.is_popup() {
                    let at = x11.geometry().loc;
                    let parent = self.windows.get(&window.parent);
                    let (left, top) = parent.map_or((0, 0), |parent| parent.place);
                    told.popup = Some(
                        Popup {
                            left: (f64::from(at.x) * scale).round() as i32 - left,
                            top: (f64::from(at.y) * scale).round() as i32 - top,
                            touchable: !self.passes_input(x11),
                            ..Default::default()
                        }
                        .into(),
                    );
                }
            }
        }
        if let Some(button) = (told.window.as_ref())
            .filter(|about| window.draws_frame && !window.is_popup() && !about.non_resizeable)
            .and_then(|about| self.maximize.of(&about.package_name))
        {
            let [left, top, right, bottom] = button
                .area(f64::from(width) / scale)
                .map(|side| (side * scale).round() as i32);
            told.maximize_button = Some(rect(left, top, right, bottom));
        }
        Some(told)
    }

    /// The app asks to maximize its window, or to restore it: when the user just clicked in its
    /// title bar, that was its button.
    pub fn learn_maximize(&mut self, id: i32) {
        let Some(window) = self.windows.get(&id).filter(|window| window.draws_frame) else {
            return;
        };
        let app = match &window.role {
            Role::Toplevel(toplevel) => app_of(toplevel),
            Role::X11(x11) => x11.class(),
            Role::Popup(_) => return,
        };
        let units = |pixels: f64| pixels / window.scale;
        let button = self
            .clicked(id)
            .zip(window.frames.size)
            .and_then(|((x, y), (width, _))| {
                Button::clicked(units(f64::from(width)), (units(x), units(y)))
            });
        if button.is_some_and(|button| self.maximize.learn(&app, button)) {
            for id in self.windows.keys().copied().collect::<Vec<_>>() {
                self.announce(id);
            }
        }
    }

    /// Tells the host of the window when something about it is new.
    pub fn announce(&mut self, id: i32) {
        if self.host.is_none() {
            return;
        }
        let Some(now) = self.described(id) else {
            return;
        };
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        if window.told.as_ref() == Some(&now) {
            return;
        }
        let first = window.told.replace(now.clone()).is_none();
        let calls = std::mem::take(&mut window.waiting);
        if first {
            let app = now
                .window
                .as_ref()
                .map(|window| window.package_name.clone())
                .unwrap_or_default();
            if let Some(described) = self.apps.describe(&app) {
                self.tell(Body::AppDescribed(described));
            }
        }
        self.tell(Body::WindowUpdated(now));
        if first {
            self.icon_of(id);
        }
        for call in calls {
            self.call(id, call);
        }
    }

    /// Asks the host's window system for something, once it has the window.
    pub fn call(&mut self, id: i32, call: Call) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        if window.told.is_none() {
            window.waiting.push(call);
            return;
        }
        self.tell(Body::WindowCall(WindowCall {
            window_id: id,
            call: Some(call),
        }));
    }

    /// The host's window is this now.
    pub fn configure(&mut self, now: WindowConfigure) {
        let id = now.window_id;
        let drawn = self.geometry(id).map(|geometry| geometry.size);
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let first = window.display != now.display_id;
        if first && window.display != 0 {
            let display = window.display;
            let mut before = std::mem::take(&mut window.frames);
            // The app still waits for them, and draws nothing until they come.
            window.frames.callbacks = std::mem::take(&mut before.callbacks);
            before.end(self.pictures.as_mut(), display);
        }
        let shown_again = window.suspended && !now.suspended;
        let hidden_or_not = window.suspended != now.suspended;
        let activated = !window.activated && now.activated;
        let deactivated = window.activated && !now.activated;
        let moved = window.place != (now.left, now.top);
        window.display = now.display_id;
        if let Some(pictures) = self.pictures.as_mut() {
            (pictures.screen).numbered(now.display_id, now.renderer_display);
        }
        window.renderer_display = now.renderer_display;
        if !now.keeps_size {
            window.asked = (now.width > 0 && now.height > 0).then_some((now.width, now.height));
        }
        window.place = (now.left, now.top);
        window.maximized = now.maximized;
        window.full_screen = now.full_screen;
        window.activated = now.activated;
        window.suspended = now.suspended;
        let scale = scale_of(now.scale_120);
        let mut rescaled = false;
        let chosen = (now.keeps_size).then(|| size_chosen(&window.role, drawn));
        match &window.role {
            Role::Toplevel(toplevel) => {
                rescaled = window.scale != scale;
                window.scale = scale;
                let size = match chosen.flatten() {
                    Some(size) => Some(size),
                    None => window.asked.map(|asked| units(asked, scale).into()),
                };
                toplevel.with_pending_state(|state| {
                    state.size = size;
                    for (state_of, on) in [
                        (TopState::Maximized, now.maximized),
                        (TopState::Fullscreen, now.full_screen),
                        (TopState::Activated, now.activated),
                        (TopState::Resizing, now.resizing),
                        (TopState::Suspended, now.suspended),
                    ] {
                        if on {
                            state.states.set(state_of);
                        } else {
                            state.states.unset(state_of);
                        }
                    }
                });
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
            Role::Popup(popup) => {
                rescaled = window.scale != scale;
                window.scale = scale;
                if self.host_places_popups && popup.is_initial_configure_sent() {
                    let at = Point::<i32, Logical>::from((
                        (f64::from(now.left) / scale).round() as i32,
                        (f64::from(now.top) / scale).round() as i32,
                    ));
                    let elsewhere = popup.with_pending_state(|state| {
                        std::mem::replace(&mut state.geometry.loc, at) != at
                    });
                    if elsewhere {
                        // An app that placed its menu once and for all is not told it moved.
                        let _ = popup.send_configure();
                    }
                }
            }
            Role::X11(x11) => {
                let x11 = x11.clone();
                if !x11.is_override_redirect() {
                    let scale = window.scale;
                    // An X11 window has the size it was last given, by the host or by its app.
                    let size = (window.asked)
                        .filter(|_| !now.keeps_size)
                        .map_or(x11.geometry().size, |asked| units(asked, scale).into());
                    let at = Point::from((
                        (f64::from(now.left) / scale).round() as i32,
                        (f64::from(now.top) / scale).round() as i32,
                    ));
                    let done = [
                        x11.configure(Rectangle::new(at, size))
                            .map_err(|e| e.to_string()),
                        x11.set_maximized(now.maximized).map_err(|e| e.to_string()),
                        x11.set_fullscreen(now.full_screen)
                            .map_err(|e| e.to_string()),
                        x11.set_suspended(now.suspended).map_err(|e| e.to_string()),
                        x11.set_activated(now.activated).map_err(|e| e.to_string()),
                    ];
                    if let Some(Err(error)) = done.into_iter().find(Result::is_err) {
                        eprintln!("dsl-compositor: an X11 window is not told its size: {error}");
                    }
                }
            }
        }
        if hidden_or_not {
            self.tell_away();
        }
        if rescaled || moved {
            self.enter_output(id);
        }
        if activated {
            self.focus_window(Some(id));
        } else if deactivated && self.input.focus == Some(id) {
            self.focus_window(None);
        }
        if deactivated {
            self.dismiss_popups_unless(None);
        }
        if first || shown_again {
            self.draw(id);
        }
    }

    pub fn close(&mut self, id: i32) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        match &window.role {
            Role::Toplevel(toplevel) => toplevel.send_close(),
            Role::Popup(popup) => popup.send_popup_done(),
            Role::X11(window) => {
                if let Err(error) = window.close() {
                    eprintln!("dsl-compositor: an X11 window is not asked to close: {error}");
                }
            }
        }
    }

    /// Ends the menus that hold the input, but for those `kept` is in (a press in a menu keeps
    /// it and the ones it came from).
    pub fn dismiss_popups_unless(&mut self, kept: Option<i32>) {
        let mut keep = Vec::new();
        let mut at = kept;
        while let Some(window) = at.and_then(|id| self.windows.get(&id)) {
            if !window.is_popup() {
                break;
            }
            keep.extend(at);
            at = Some(window.parent);
        }
        let ended: Vec<PopupSurface> = self
            .windows
            .iter()
            .rev()
            .filter(|(id, window)| window.grabs && !keep.contains(id))
            .filter_map(|(_, window)| match &window.role {
                Role::Popup(popup) => Some(popup.clone()),
                _ => None,
            })
            .collect();
        for popup in ended {
            popup.send_popup_done();
        }
    }

    /// A menu's place: where the app wants it, moved or turned to stay on the monitor.
    fn place_popup(&self, popup: &PopupSurface, positioner: PositionerState) {
        let wanted = positioner.get_geometry();
        let geometry = popup
            .get_parent_surface()
            .filter(|_| !self.host_places_popups)
            .and_then(|parent| self.window_of(&parent))
            .and_then(|parent| {
                // The parents' places add up to the window's own on the host's desktop.
                let mut offset = Point::<i32, Logical>::default();
                let mut id = parent;
                let mut window = self.windows.get(&id)?;
                while let Role::Popup(popup) = &window.role {
                    offset += popup.with_pending_state(|state| state.geometry.loc);
                    id = window.parent;
                    window = self.windows.get(&id)?;
                }
                let output = self.output_of(id)?;
                let area = self
                    .monitors
                    .iter()
                    .find(|screenful| screenful.output == output)?
                    .about
                    .work_area
                    .as_ref()?;
                let unit = |pixels: i32| (f64::from(pixels) / window.scale).round() as i32;
                let room = Rectangle::<i32, Logical>::new(
                    Point::from((
                        unit(area.left - window.place.0) - offset.x,
                        unit(area.top - window.place.1) - offset.y,
                    )),
                    Size::from((unit(area.right - area.left), unit(area.bottom - area.top))),
                );
                Some(positioner.get_unconstrained_geometry(room))
            })
            .unwrap_or(wanted);
        popup.with_pending_state(|state| {
            state.positioner = positioner;
            state.geometry = geometry;
        });
    }

    fn app_draws_frame(&mut self, id: i32, draws: bool) {
        if let Some(window) = self.windows.get_mut(&id) {
            window.draws_frame = draws;
        }
        self.announce(id);
    }

    /// The picture an app gave its window itself.
    pub fn icon_committed(&mut self, root: &WlSurface) {
        // It comes with the window's own commit.
        if let Some(id) = self.window_of(root) {
            self.icon_of(id);
        }
    }

    fn icon_of(&mut self, id: i32) {
        let Some(window) = self.windows.get_mut(&id).filter(|w| w.told.is_some()) else {
            return;
        };
        if !std::mem::take(&mut window.new_icon) {
            return;
        }
        let toplevel = match &window.role {
            Role::Toplevel(toplevel) => toplevel,
            Role::Popup(_) => return,
            Role::X11(x11) => {
                let x11 = x11.clone();
                return self.x11_icon(&x11, x11.class());
            }
        };
        let picture = with_states(toplevel.wl_surface(), |states| {
            let mut cached = states.cached_state.get::<ToplevelIconCachedState>();
            let buffers = cached.current().buffers();
            buffers
                .iter()
                .filter_map(|(buffer, _)| super::input::picture(buffer))
                .max_by_key(|picture| picture.width)
        });
        let Some(picture) = picture else {
            return;
        };
        let Some(app) = window
            .told
            .as_ref()
            .and_then(|told| told.window.as_ref())
            .map(|window| window.package_name.clone())
        else {
            return;
        };
        self.tell(Body::AppDescribed(AppDescribed {
            app_id: app,
            name: String::new(),
            icon_png: picture.png(),
        }));
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        // Before its first frame, which stays for as long as the app draws no other.
        surface.with_pending_state(|state| {
            for side in FRAMED {
                state.states.set(side);
            }
        });
        let window = Window::new(Role::Toplevel(surface), self.main_scale());
        self.add_window(window);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.place_popup(&surface, positioner);
        let parent = surface
            .get_parent_surface()
            .and_then(|parent| self.window_of(&parent));
        let scale = parent
            .and_then(|parent| self.windows.get(&parent))
            .map_or_else(|| self.main_scale(), |parent| parent.scale);
        let mut window = Window::new(Role::Popup(surface), scale);
        window.parent = parent.unwrap_or(0);
        self.add_window(window);
    }

    fn grab(&mut self, surface: PopupSurface, _: WlSeat, _: Serial) {
        let Some(id) = self.id_of(&Role::Popup(surface)) else {
            return;
        };
        if let Some(window) = self.windows.get_mut(&id) {
            window.grabs = true;
        }
        // The keys go to the menu while it is open.
        self.focus_surface_of(id);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.place_popup(&surface, positioner);
        surface.send_repositioned(token);
        if let Some(id) = self.id_of(&Role::Popup(surface)) {
            self.announce(id);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _: WlSeat, _: Serial) {
        if let Some(id) = self.id_of(&Role::Toplevel(surface)) {
            self.release_buttons();
            self.call(id, Call::Move(true));
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _: WlSeat,
        _: Serial,
        edges: ResizeEdge,
    ) {
        let edge = match edges {
            ResizeEdge::Top => Edge::Top,
            ResizeEdge::Bottom => Edge::Bottom,
            ResizeEdge::Left => Edge::Left,
            ResizeEdge::TopLeft => Edge::TopLeft,
            ResizeEdge::BottomLeft => Edge::BottomLeft,
            ResizeEdge::Right => Edge::Right,
            ResizeEdge::TopRight => Edge::TopRight,
            ResizeEdge::BottomRight => Edge::BottomRight,
            _ => return,
        };
        if let Some(id) = self.id_of(&Role::Toplevel(surface)) {
            self.release_buttons();
            self.call(id, Call::Resize(edge as i32));
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.id_of(&Role::Toplevel(surface.clone())) {
            self.learn_maximize(id);
        }
        self.state_request(surface, Call::Maximize(true), |window| window.maximized);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.id_of(&Role::Toplevel(surface.clone())) {
            self.learn_maximize(id);
        }
        self.state_request(surface, Call::Maximize(false), |window| !window.maximized);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
        self.state_request(surface, Call::FullScreen(true), |window| window.full_screen);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.state_request(surface, Call::FullScreen(false), |window| {
            !window.full_screen
        });
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.id_of(&Role::Toplevel(surface)) {
            self.call(id, Call::Minimize(true));
        }
    }

    fn show_window_menu(
        &mut self,
        surface: ToplevelSurface,
        _: WlSeat,
        _: Serial,
        location: Point<i32, Logical>,
    ) {
        let Some(id) = self.id_of(&Role::Toplevel(surface)) else {
            return;
        };
        let scale = self.windows.get(&id).map_or(1.0, |window| window.scale);
        // The place is counted from the window's corner, without the app's shadow.
        self.release_buttons();
        self.call(
            id,
            Call::Menu(MenuPlace {
                x: (f64::from(location.x) * scale).round() as i32,
                y: (f64::from(location.y) * scale).round() as i32,
            }),
        );
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.id_of(&Role::Toplevel(surface)) {
            self.remove_window(id);
        }
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        if let Some(id) = self.id_of(&Role::Popup(surface)) {
            let parent = self
                .windows
                .get(&id)
                .filter(|window| window.grabs)
                .map(|window| window.parent);
            self.remove_window(id);
            // The keys go back to where the menu came from.
            if let Some(parent) = parent {
                self.focus_surface_of(parent);
            }
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.changed(surface);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.changed(surface);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        let parent = surface
            .parent()
            .and_then(|parent| self.window_of(&parent))
            .unwrap_or(0);
        if let Some(id) = self.id_of(&Role::Toplevel(surface)) {
            if let Some(window) = self.windows.get_mut(&id) {
                window.parent = parent;
            }
            self.announce(id);
        }
    }
}

impl State {
    fn changed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.id_of(&Role::Toplevel(surface)) {
            self.announce(id);
        }
    }

    fn state_request(
        &mut self,
        surface: ToplevelSurface,
        call: Call,
        already: impl Fn(&Window) -> bool,
    ) {
        let Some(id) = self.id_of(&Role::Toplevel(surface.clone())) else {
            return;
        };
        if self.windows.get(&id).is_some_and(already) {
            // Every request is answered, also one that changes nothing.
            if surface.is_initial_configure_sent() {
                surface.send_configure();
            }
            return;
        }
        self.call(id, call);
    }
}

impl XdgDialogHandler for State {}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // An app that asks who draws the frame lets the host do it.
        self.decorate(toplevel, Mode::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        self.decorate(toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.decorate(toplevel, Mode::ServerSide);
    }
}

impl State {
    fn decorate(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(mode));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        if let Some(id) = self.id_of(&Role::Toplevel(toplevel)) {
            self.app_draws_frame(id, mode == Mode::ClientSide);
        }
    }
}

impl KdeDecorationHandler for State {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration
    }

    fn new_decoration(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration) {
        decoration.mode(KdeMode::Server);
        if let Some(id) = self.window_of(surface) {
            self.app_draws_frame(id, false);
        }
    }

    fn request_mode(
        &mut self,
        surface: &WlSurface,
        decoration: &OrgKdeKwinServerDecoration,
        mode: WEnum<KdeMode>,
    ) {
        let Ok(mode) = mode.into_result() else {
            return;
        };
        decoration.mode(mode);
        if let Some(id) = self.window_of(surface) {
            self.app_draws_frame(id, mode != KdeMode::Server);
        }
    }

    fn release(&mut self, _: &OrgKdeKwinServerDecoration, surface: &WlSurface) {
        if let Some(id) = self.window_of(surface) {
            self.app_draws_frame(id, true);
        }
    }
}

impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.globals.activation
    }

    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        // Only an app the user just acted in may bring a window to the front.
        data.serial.is_some()
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        _: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.globals.activation.remove_token(&token);
        if let Some(id) = self.window_of(&surface) {
            self.call(id, Call::Activate(true));
        }
    }
}

impl XdgToplevelIconHandler for State {
    fn set_icon(&mut self, _: XdgToplevel, surface: WlSurface) {
        if let Some(id) = self.window_of(&surface) {
            if let Some(window) = self.windows.get_mut(&id) {
                window.new_icon = true;
            }
        }
    }
}
