//! The popups of a window as an app says them ([`WindowWord::PopupOf`]): a menu, a list or a tip
//! is an `xdg_popup` of its parent's window, so the desktop places it, keeps it on the screen and
//! moves it with that window. It is in no window list, and takes no focus.
//!
//! [`WindowWord::PopupOf`]: crate::window_words::WindowWord::PopupOf

use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::{Anchor, ConstraintAdjustment, Gravity, XdgPositioner},
    xdg_surface::{self, XdgSurface},
};

use super::pip::Pip;
use super::{State, Window};
use crate::compositor::popup_place::{body_units, placed_popup, PlacedPopup, PopupPlace};
use crate::compositor::window_hosts::FromHost;
use crate::window_words::WindowPlace;

/// The popup a window is shown in.
pub struct AppPopup {
    pub(super) surface: WlSurface,
    pub(super) xdg_surface: XdgSurface,
    popup: XdgPopup,
    pub(super) viewport: Option<WpViewport>,
    fractional: Option<WpFractionalScaleV1>,
    pub(super) configured: bool,
    /// The window it opened from.
    pub(super) parent: i32,
    /// What the desktop was asked last.
    asked: PlacedPopup,
}

impl AppPopup {
    /// Tells the desktop which part of the surface is the popup, with the surface's next commit.
    fn say_body(&self) {
        if let Some((left, top, width, height)) = self.asked.body {
            (self.xdg_surface).set_window_geometry(left, top, width, height);
        }
    }

    pub(super) fn destroy(self) {
        if let Some(fractional) = self.fractional {
            fractional.destroy();
        }
        if let Some(viewport) = self.viewport {
            viewport.destroy();
        }
        self.popup.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

/// The popup of the window its surface shows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PopupOf(i32);

impl Window {
    /// The surface a popup of this window opens from, once this window is on the screen.
    fn popup_parent(&self) -> Option<XdgSurface> {
        match &self.pip {
            Some(Pip::Popup(popup)) => popup.configured.then(|| popup.xdg_surface.clone()),
            Some(_) => None,
            None => {
                (self.configured && self.popup_of.is_none()).then(|| self.xdg_surface().clone())
            }
        }
    }
}

impl State {
    /// How the app of the popup `task_id` wants it placed. Without this the popup is where its
    /// overlay is said to be. It is said before the popup opens, and again when it changes.
    pub fn place_popup(&mut self, task_id: i32, place: PopupPlace) {
        if self.popup_places.insert(task_id, place) != Some(place) {
            self.follow_popup(task_id);
        }
    }

    /// The window of `task_id` is a popup of `parent`'s from now on.
    pub(crate) fn popup_of(&mut self, task_id: i32, parent: i32) {
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        if window.popup_of.replace(parent) == Some(parent) {
            return;
        }
        self.follow_popup(task_id);
    }

    /// What the desktop is asked for the popup `task_id` now.
    fn placed(&self, task_id: i32) -> Option<(i32, PlacedPopup)> {
        let window = self.windows.get(&task_id)?;
        let from = window.popup_of?;
        let overlay = window.overlay?;
        let parent = self.windows.get(&from)?;
        // A menu that opened from another one is placed from that one and not from its shadow.
        let (across, down) = (self.popup_places.get(&from))
            .and_then(|above| above.body)
            .map(|body| body_units(body, parent.model.scale_120()))
            .map_or_else(
                || parent.model.to_logical(parent.model.shown),
                |(_, _, width, height)| (width, height),
            );
        let band = parent.content_top;
        let place = self.popup_places.get(&task_id).copied().unwrap_or_else(|| {
            // Said from the window's corner, over its title bar.
            let above = parent.model.point_to_pixels((0.0, f64::from(band))).1 as i32;
            PopupPlace::at((overlay.at.0, overlay.at.1.saturating_sub(above)))
        });
        let size = (parent.model).to_logical(window.model.frame_in_window(window.model.task));
        let content = (across, down - band);
        let scale = parent.model.scale_120();
        Some((from, placed_popup(&place, size, content, band, scale)))
    }

    /// Shows the popup `task_id` where its app wants it now: opens it once its parent is on the
    /// screen, and moves one that is open.
    pub(crate) fn follow_popup(&mut self, task_id: i32) {
        let Some((from, asked)) = self.placed(task_id) else {
            return;
        };
        let Some(window) = self.windows.get(&task_id) else {
            return;
        };
        if let Some(Pip::Popup(popup)) = &window.pip {
            // An older desktop has no way to move one that is open.
            if popup.asked != asked && popup.popup.version() >= xdg_popup::REQ_REPOSITION_SINCE {
                let positioner = self.positioner(&asked);
                popup.popup.reposition(&positioner, 0);
                positioner.destroy();
                if let Some(Window {
                    pip: Some(Pip::Popup(popup)),
                    ..
                }) = self.windows.get_mut(&task_id)
                {
                    popup.asked = asked;
                    popup.say_body();
                }
            }
            return;
        }
        let Some((above, scale)) = (self.windows.get(&from))
            .and_then(|parent| Some((parent.popup_parent()?, parent.model.scale_120())))
        else {
            return;
        };
        let touchable = window.overlay.is_none_or(|overlay| overlay.touchable);
        let surface = self.compositor.create_surface(&self.qh, task_id);
        let xdg_surface = (self.wm_base).get_xdg_surface(&surface, &self.qh, PopupOf(task_id));
        let positioner = self.positioner(&asked);
        let popup = xdg_surface.get_popup(Some(&above), &positioner, &self.qh, PopupOf(task_id));
        positioner.destroy();
        if !touchable {
            let nowhere = self.compositor.create_region(&self.qh, ());
            surface.set_input_region(Some(&nowhere));
            nowhere.destroy();
        }
        let fractional = self.watch_scale(&surface, task_id);
        let popup = AppPopup {
            surface,
            xdg_surface,
            popup,
            viewport: None,
            fractional,
            configured: false,
            parent: from,
            asked,
        };
        popup.say_body();
        // Without a buffer: the desktop answers with where the popup is.
        popup.surface.commit();
        if let Some(window) = self.windows.get_mut(&task_id) {
            window.unmap();
            window.pip = Some(Pip::Popup(popup));
        }
        // It is on the parent's monitor before the desktop says so.
        self.rescaled(task_id, |model| model.rescale_120(scale));
    }

    fn positioner(&self, asked: &PlacedPopup) -> XdgPositioner {
        let positioner = self.wm_base.create_positioner(&self.qh, ());
        positioner.set_size(asked.size.0, asked.size.1);
        let (left, top, width, height) = asked.beside;
        positioner.set_anchor_rect(left, top, width, height);
        if let Ok(anchor) = Anchor::try_from(asked.anchor as u32) {
            positioner.set_anchor(anchor);
        }
        if let Ok(gravity) = Gravity::try_from(asked.gravity as u32) {
            positioner.set_gravity(gravity);
        }
        positioner.set_offset(asked.offset.0, asked.offset.1);
        positioner
            .set_constraint_adjustment(ConstraintAdjustment::from_bits_truncate(asked.adjust));
        if positioner.version() >= 3 {
            positioner.set_reactive();
        }
        positioner
    }

    /// The window of `parent` is on the screen now: its popups that were said
    /// before open.
    pub(crate) fn follow_popups(&mut self, parent: i32) {
        let its: Vec<i32> = (self.windows.iter())
            .filter(|(_, window)| window.popup_of == Some(parent))
            .map(|(task_id, _)| *task_id)
            .collect();
        for task_id in its {
            self.follow_popup(task_id);
        }
    }

    /// The window of `parent` goes: the popups that opened from it leave the screen first, the
    /// last one before the one it opened from, as the desktop requires. Their app closes them.
    pub(crate) fn drop_popups(&mut self, parent: i32) {
        let its: Vec<i32> = (self.windows.iter())
            .filter(|(_, window)| {
                matches!(&window.pip, Some(Pip::Popup(popup)) if popup.parent == parent)
            })
            .map(|(task_id, _)| *task_id)
            .collect();
        for task_id in its {
            self.drop_popups(task_id);
            if let Some(Pip::Popup(popup)) =
                (self.windows.get_mut(&task_id)).and_then(|window| window.pip.take())
            {
                popup.destroy();
            }
        }
    }
}

impl Dispatch<XdgSurface, PopupOf> for State {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        PopupOf(task_id): &PopupOf,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        xdg_surface.ack_configure(serial);
        let Some(Window {
            pip: Some(Pip::Popup(popup)),
            ..
        }) = state.windows.get_mut(task_id)
        else {
            return;
        };
        let first = !std::mem::replace(&mut popup.configured, true);
        state.redraw(*task_id);
        if first {
            // A menu of this menu may have been said first.
            state.follow_popups(*task_id);
        }
    }
}

impl Dispatch<XdgPopup, PopupOf> for State {
    fn event(
        state: &mut Self,
        _: &XdgPopup,
        event: xdg_popup::Event,
        PopupOf(task_id): &PopupOf,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let task_id = *task_id;
        match event {
            xdg_popup::Event::Configure { x, y, .. } => {
                let above = (state.windows.get(&task_id))
                    .and_then(|window| state.windows.get(&window.popup_of?))
                    .map_or(0, |parent| parent.content_top);
                let Some(window) = state.windows.get_mut(&task_id) else {
                    return;
                };
                let at = (f64::from(x), f64::from(y - above));
                let (left, top) = window.model.point_to_pixels(at);
                let (width, height) = window.model.shown;
                let place = WindowPlace {
                    left: left.round() as i32,
                    top: top.round() as i32,
                    width,
                    height,
                    ..WindowPlace::default()
                };
                if place.is_news(window.place_told.as_ref()) {
                    window.place_told = Some(place);
                    state.report(FromHost::Placed { task_id, place });
                }
            }
            // The user left it, or the desktop has no place for it.
            xdg_popup::Event::PopupDone => state.report(FromHost::Closed { task_id }),
            _ => {}
        }
    }
}
