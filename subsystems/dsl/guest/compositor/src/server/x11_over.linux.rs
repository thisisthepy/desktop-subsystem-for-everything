//! What an app of X11 draws with the GPU, on a surface over its window (`dsl-x11-window-v1.xml`).
//!
//! The X server has no GPU, so DSL's Vulkan driver gives the pictures to the compositor itself. The
//! window stays the X server's: a frame of it has these surfaces on top.

use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Logical, Size};

use super::windows::Role;
use super::State;

#[allow(non_snake_case, non_upper_case_globals, non_camel_case_types)]
#[allow(
    dead_code,
    unused_imports,
    unused_unsafe,
    unused_variables,
    missing_docs
)]
#[allow(clippy::all)]
mod protocol {
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;

    pub mod __interfaces {
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../graphics/dsl-x11-window-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("../graphics/dsl-x11-window-v1.xml");
}

use protocol::dsl_x11_window_manager_v1::{self, DslX11WindowManagerV1};
use protocol::dsl_x11_window_v1::{self, DslX11WindowV1};

/// One surface over a window.
struct Over {
    object: DslX11WindowV1,
    surface: WlSurface,
    /// The app's window, as the X server numbers it.
    window: u32,
    /// Where it lies in the window, in the X server's pixels.
    place: (i32, i32),
    /// The size the window had when the driver last heard of it.
    size: Option<Size<i32, Logical>>,
}

/// The surfaces over windows of X11, each above those before it.
#[derive(Default)]
pub struct Overs(Vec<Over>);

pub fn global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<State, DslX11WindowManagerV1, ()>(1, ())
}

impl Overs {
    /// The surfaces over the window `window`, and where each lies in it.
    pub fn of(&self, window: u32) -> impl Iterator<Item = (&WlSurface, (i32, i32))> {
        (self.0.iter())
            .filter(move |over| over.window == window && over.surface.is_alive())
            .map(|over| (&over.surface, over.place))
    }

    /// The window that `surface` lies over.
    fn under(&self, surface: &WlSurface) -> Option<u32> {
        let over = self.0.iter().find(|over| over.surface == *surface)?;
        Some(over.window)
    }

    /// The window `window` has this size.
    pub fn sized(&mut self, window: u32, size: Size<i32, Logical>) {
        for over in self.0.iter_mut().filter(|over| over.window == window) {
            if over.size.replace(size) != Some(size) {
                over.object.resized();
            }
        }
    }
}

impl State {
    /// The window of the desktop that `surface` lies over, for one of [`Overs`].
    pub fn window_below(&self, surface: &WlSurface) -> Option<i32> {
        let under = self.overs.under(surface)?;
        self.window_of_x11(under)
    }

    fn window_of_x11(&self, number: u32) -> Option<i32> {
        let mut windows = self.windows.iter();
        let is_it = |role: &Role| matches!(role, Role::X11(window) if window.window_id() == number);
        windows
            .find(|(_, window)| is_it(&window.role))
            .map(|(id, _)| *id)
    }

    /// Something of what lies over the window `number` changed that no commit tells.
    fn draw_x11(&mut self, number: u32) {
        if let Some(id) = self.window_of_x11(number) {
            self.draw_whole(id);
        }
    }
}

impl GlobalDispatch<DslX11WindowManagerV1, ()> for State {
    fn bind(
        _: &mut State,
        _: &DisplayHandle,
        _: &Client,
        manager: New<DslX11WindowManagerV1>,
        _: &(),
        init: &mut DataInit<'_, State>,
    ) {
        init.init(manager, ());
    }
}

impl Dispatch<DslX11WindowManagerV1, ()> for State {
    fn request(
        state: &mut State,
        _: &Client,
        _: &DslX11WindowManagerV1,
        request: dsl_x11_window_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, State>,
    ) {
        if let dsl_x11_window_manager_v1::Request::ShowOver {
            id,
            surface,
            window,
            x,
            y,
        } = request
        {
            // The window manager put the app's window into one of its own when it was shown.
            let of_the_app = state.windows.values().find_map(|shown| match &shown.role {
                Role::X11(shown) if shown.mapped_window_id() == Some(window) => {
                    Some(shown.window_id())
                }
                _ => None,
            });
            let window = of_the_app.unwrap_or(window);
            state.overs.0.push(Over {
                object: init.init(id, ()),
                surface,
                window,
                place: (x, y),
                size: None,
            });
        }
    }
}

impl Dispatch<DslX11WindowV1, ()> for State {
    fn request(
        state: &mut State,
        _: &Client,
        object: &DslX11WindowV1,
        request: dsl_x11_window_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        if let dsl_x11_window_v1::Request::Move { x, y } = request {
            let mut overs = state.overs.0.iter_mut();
            let Some(over) = overs.find(|over| over.object == *object) else {
                return;
            };
            if std::mem::replace(&mut over.place, (x, y)) != (x, y) {
                let window = over.window;
                state.draw_x11(window);
            }
        }
    }

    fn destroyed(state: &mut State, _: ClientId, object: &DslX11WindowV1, _: &()) {
        let overs = &mut state.overs.0;
        let Some(at) = overs.iter().position(|over| over.object == *object) else {
            return;
        };
        let window = overs.remove(at).window;
        state.draw_x11(window);
    }
}
