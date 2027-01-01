//! The host's pointer, touch and keyboard for the apps, and the apps' cursors for the host.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{
    CursorImage, CursorShape, DragAction, KeyPressed, KeyboardLayout, WindowCursor,
};
use dsx_protocol::control::{self, PointerAction, PointerTool};
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState, TouchSlot};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::utils::under_from_surface_tree;
use smithay::desktop::WindowSurfaceType;
use smithay::input::keyboard::{FilterResult, KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageAttributes, CursorImageStatus, MotionEvent,
    PointerHandle, RelativeMotionEvent,
};
use smithay::input::touch::{DownEvent, MotionEvent as TouchMotion, UpEvent};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Clock, IsAlive, Logical, Monotonic, Point, Serial, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;
use smithay::wayland::pointer_constraints::{
    with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::set_data_device_focus;
use smithay::wayland::selection::primary_selection::set_primary_focus;
use smithay::wayland::shm::with_buffer_contents;
use smithay::xwayland::X11Surface;

use super::windows::Role;
use super::State;
use crate::keymap::{keymap, XKB_OFFSET};
use crate::picture::Picture;

/// The largest cursor and icon read.
const MOST: i32 = 1024;

/// The buttons of the host's pointer, as Linux numbers them, by their bit.
const BUTTONS: [(u32, u32); 5] = [(1, 0x110), (2, 0x111), (4, 0x112), (8, 0x113), (16, 0x114)];

/// What the keys go to. An X11 window is told by the X server's window manager.
#[derive(Debug, Clone, PartialEq)]
pub enum Focus {
    Surface(WlSurface),
    X11(X11Surface),
}

impl IsAlive for Focus {
    fn alive(&self) -> bool {
        match self {
            Focus::Surface(surface) => surface.alive(),
            Focus::X11(window) => window.alive(),
        }
    }
}

impl WaylandFocus for Focus {
    fn wl_surface(&self) -> Option<std::borrow::Cow<'_, WlSurface>> {
        match self {
            Focus::Surface(surface) => Some(std::borrow::Cow::Borrowed(surface)),
            Focus::X11(window) => window.wl_surface().map(std::borrow::Cow::Owned),
        }
    }
}

impl KeyboardTarget<State> for Focus {
    fn enter(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        match self {
            Focus::Surface(surface) => {
                KeyboardTarget::<State>::enter(surface, seat, data, keys, serial)
            }
            Focus::X11(window) => KeyboardTarget::<State>::enter(window, seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<State>, data: &mut State, serial: Serial) {
        match self {
            Focus::Surface(surface) => KeyboardTarget::<State>::leave(surface, seat, data, serial),
            Focus::X11(window) => KeyboardTarget::<State>::leave(window, seat, data, serial),
        }
    }

    fn key(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        match self {
            Focus::Surface(surface) => {
                KeyboardTarget::<State>::key(surface, seat, data, key, state, serial, time)
            }
            Focus::X11(window) => {
                KeyboardTarget::<State>::key(window, seat, data, key, state, serial, time)
            }
        }
    }

    fn modifiers(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        match self {
            Focus::Surface(surface) => {
                KeyboardTarget::<State>::modifiers(surface, seat, data, modifiers, serial)
            }
            Focus::X11(window) => {
                KeyboardTarget::<State>::modifiers(window, seat, data, modifiers, serial)
            }
        }
    }
}

/// How soon a second press makes a double click of two, and how far from the first, in pixels.
const DOUBLE: Duration = Duration::from_millis(500);
const NEAR: f64 = 16.0;

/// The last press of the first button.
struct Click {
    at: At,
    since: Instant,
    /// It is the second one of a double click.
    again: bool,
    /// The button came up where it went down, and nothing was done since.
    done: bool,
}

impl Click {
    fn is_near(&self, (id, x, y): At) -> bool {
        self.at.0 == id && (self.at.1 - x).abs() < NEAR && (self.at.2 - y).abs() < NEAR
    }
}

/// What is kept of the input between two of the host's messages.
#[derive(Default)]
pub struct Input {
    /// The window the keys go to.
    pub focus: Option<i32>,
    /// The window the pointer is in.
    over: Option<i32>,
    /// The window the buttons that are down were pressed in, or the pointer was in last.
    pressed: Option<i32>,
    click: Option<Click>,
    /// The window each finger was put down in.
    touched: HashMap<u32, i32>,
    /// The buttons down, as the host says them.
    pub buttons: u32,
    /// The cursor an app draws itself.
    cursor: Option<WlSurface>,
    /// The window whose app has the pointer locked.
    locked: Option<i32>,
    /// The keys down now.
    keys: Vec<u32>,
    pub layout: Option<KeyboardLayout>,
}

/// The time events are told at, in milliseconds.
pub fn now() -> u32 {
    Duration::from(Clock::<Monotonic>::new().now()).as_millis() as u32
}

/// What an app drew in a small buffer of the CPU's, premultiplied.
pub fn picture(buffer: &WlBuffer) -> Option<Picture> {
    with_buffer_contents(buffer, |start, length, about| {
        if !(1..=MOST).contains(&about.width) || !(1..=MOST).contains(&about.height) {
            return None;
        }
        let (swapped, opaque) = match about.format {
            wl_shm::Format::Argb8888 => (true, false),
            wl_shm::Format::Xrgb8888 => (true, true),
            wl_shm::Format::Abgr8888 => (false, false),
            wl_shm::Format::Xbgr8888 => (false, true),
            _ => return None,
        };
        let row = about.width as usize * 4;
        let mut rgba = vec![0u8; row * about.height as usize];
        for (y, out) in rgba.chunks_exact_mut(row).enumerate() {
            let at = about.offset as usize + y * about.stride as usize;
            if at + row > length {
                return None;
            }
            // SAFETY: the row lies in the pool, which stays mapped while this runs.
            unsafe { std::ptr::copy_nonoverlapping(start.add(at), out.as_mut_ptr(), row) };
        }
        for pixel in rgba.chunks_exact_mut(4) {
            if swapped {
                pixel.swap(0, 2);
            }
            if opaque {
                pixel[3] = 255;
            }
        }
        Some(Picture {
            width: about.width as u32,
            height: about.height as u32,
            rgba,
        })
    })
    .ok()
    .flatten()
}

fn shape(icon: CursorIcon) -> CursorShape {
    match icon {
        CursorIcon::ContextMenu => CursorShape::ContextMenu,
        CursorIcon::Help => CursorShape::Help,
        CursorIcon::Pointer => CursorShape::Pointer,
        CursorIcon::Progress => CursorShape::Progress,
        CursorIcon::Wait => CursorShape::Wait,
        CursorIcon::Cell => CursorShape::Cell,
        CursorIcon::Crosshair => CursorShape::Crosshair,
        CursorIcon::Text => CursorShape::Text,
        CursorIcon::VerticalText => CursorShape::VerticalText,
        CursorIcon::Alias => CursorShape::Alias,
        CursorIcon::Copy => CursorShape::Copy,
        CursorIcon::Move => CursorShape::Move,
        CursorIcon::NoDrop => CursorShape::NoDrop,
        CursorIcon::NotAllowed => CursorShape::NotAllowed,
        CursorIcon::Grab => CursorShape::Grab,
        CursorIcon::Grabbing => CursorShape::Grabbing,
        CursorIcon::EResize => CursorShape::EResize,
        CursorIcon::NResize => CursorShape::NResize,
        CursorIcon::NeResize => CursorShape::NeResize,
        CursorIcon::NwResize => CursorShape::NwResize,
        CursorIcon::SResize => CursorShape::SResize,
        CursorIcon::SeResize => CursorShape::SeResize,
        CursorIcon::SwResize => CursorShape::SwResize,
        CursorIcon::WResize => CursorShape::WResize,
        CursorIcon::EwResize => CursorShape::EwResize,
        CursorIcon::NsResize => CursorShape::NsResize,
        CursorIcon::NeswResize => CursorShape::NeswResize,
        CursorIcon::NwseResize => CursorShape::NwseResize,
        CursorIcon::ColResize => CursorShape::ColResize,
        CursorIcon::RowResize => CursorShape::RowResize,
        CursorIcon::AllScroll => CursorShape::AllScroll,
        CursorIcon::ZoomIn => CursorShape::ZoomIn,
        CursorIcon::ZoomOut => CursorShape::ZoomOut,
        _ => CursorShape::Default,
    }
}

/// A surface under the pointer, where it is, and where the pointer is, in one window's units.
pub type Under = (
    Option<(WlSurface, Point<f64, Logical>)>,
    Point<f64, Logical>,
);

/// A place in a window, in the pixels of what the host shows of it.
type At = (i32, f64, f64);

impl State {
    /// Where the corner of what the host shows of a window is on its desktop, in its pixels.
    fn corner(&self, id: i32) -> (f64, f64) {
        let around = self.around(id);
        let scale = self.windows.get(&id).map_or(1.0, |window| window.scale);
        let mut corner = (f64::from(around.x) * scale, f64::from(around.y) * scale);
        let mut at = Some(id);
        while let Some(window) = at.and_then(|id| self.windows.get(&id)) {
            match &window.role {
                Role::Popup(popup) => {
                    let place = popup.with_pending_state(|state| state.geometry.loc);
                    corner.0 += f64::from(place.x) * window.scale;
                    corner.1 += f64::from(place.y) * window.scale;
                    at = Some(window.parent);
                }
                Role::X11(x11) if x11.is_override_redirect() => {
                    let place = x11.geometry().loc;
                    corner.0 += f64::from(place.x) * window.scale;
                    corner.1 += f64::from(place.y) * window.scale;
                    break;
                }
                _ => {
                    corner.0 += f64::from(window.place.0);
                    corner.1 += f64::from(window.place.1);
                    break;
                }
            }
        }
        corner
    }

    /// The same place of the host's desktop, in the window `to`.
    fn seen_from(&self, (id, x, y): At, to: i32) -> At {
        let (from, into) = (self.corner(id), self.corner(to));
        (to, x + from.0 - into.0, y + from.1 - into.1)
    }

    /// Whether an app takes the pointer there: not in the shadow around its menu.
    fn takes(&self, (id, x, y): At) -> bool {
        self.under(id, x, y).0.is_some()
    }

    /// The window the pointer is in, for a place in the window the host says. While a button is
    /// down (`held`) the host goes on naming the window it was pressed in, though the pointer may
    /// be in a menu that opened from it. And the host's window of a menu has the menu's shadow:
    /// there the pointer is in what lies below.
    pub fn window_under(&self, at: At, held: bool) -> At {
        let is_popup = (self.windows.get(&at.0)).is_some_and(|window| window.is_popup());
        if !held && (!is_popup || self.takes(at)) {
            return at;
        }
        let menu = (self.windows.iter().rev())
            .filter(|(_, window)| window.is_popup() && window.frames.size.is_some())
            .map(|(id, _)| self.seen_from(at, *id))
            .find(|at| self.takes(*at));
        if let Some(menu) = menu {
            return menu;
        }
        if held {
            return self.where_pressed(at, self.input.pressed);
        }
        let mut below = at.0;
        while let Some(window) = self.windows.get(&below).filter(|window| window.is_popup()) {
            below = window.parent;
        }
        let below = self.seen_from(at, below);
        if self.takes(below) {
            below
        } else {
            at
        }
    }

    /// A place in the window a press began in (`pressed`), which hears of it until it ends.
    fn where_pressed(&self, at: At, pressed: Option<i32>) -> At {
        match pressed.filter(|id| self.windows.contains_key(id)) {
            Some(id) if id != at.0 => self.seen_from(at, id),
            _ => at,
        }
    }

    pub fn under(&self, id: i32, x: f64, y: f64) -> Under {
        let none = (None, Point::from((x, y)));
        let Some(window) = self.windows.get(&id) else {
            return none;
        };
        let (Some(surface), Some(picture)) = (window.surface(), self.picture(id)) else {
            return none;
        };
        let at = Point::<f64, Logical>::from((x / window.scale, y / window.scale))
            + picture.loc.to_f64();
        let found = under_from_surface_tree(&surface, at, (0, 0), WindowSurfaceType::ALL)
            .map(|(surface, place)| (surface, place.to_f64()));
        (found, at)
    }

    pub fn pointer_event(&mut self, event: control::PointerEvent) {
        if event.buttons != 0 && self.x11_takes_drop() {
            // The app never said what it did with the last one, and the user goes on.
            self.drag_off_x11();
            self.x11_drop_done(DragAction::None);
        }
        let tool = PointerTool::try_from(event.tool).unwrap_or_default();
        let action = PointerAction::try_from(event.action).unwrap_or_default();
        if tool == PointerTool::Touch {
            return self.touched(&event, action);
        }
        if matches!(tool, PointerTool::Pen | PointerTool::Eraser) {
            let at = (event.task_id, f64::from(event.x), f64::from(event.y));
            let (id, x, y) = if matches!(action, PointerAction::Move | PointerAction::Up) {
                self.where_pressed(at, self.input.pressed)
            } else {
                self.window_under(at, false)
            };
            self.input.pressed = Some(id);
            let under = self.under(id, x, y);
            if action == PointerAction::Down {
                self.dismiss_popups_unless(under.0.is_some().then_some(id));
            }
            // The cursor the app asks for is shown in the window the host's pointer is in.
            self.input.over = Some(event.task_id);
            if self.pen_event(&event, tool, action, under) {
                return;
            }
        }
        // To an app that knows no pens, it is a pointer whose tip is the first button.
        let buttons = match (tool, action) {
            (PointerTool::Mouse, _) => event.buttons,
            (_, PointerAction::Down | PointerAction::Move) => {
                1 | (event.buttons & 32) >> 4 | (event.buttons & 64) >> 4
            }
            _ => 0,
        };
        let (x, y) = (f64::from(event.x), f64::from(event.y));
        let time = now();
        let pointer = self.pointer.clone();
        match action {
            PointerAction::HoverExit => {
                self.input.over = None;
                pointer.motion(
                    self,
                    None,
                    &MotionEvent {
                        location: (x, y).into(),
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                pointer.frame(self);
                return;
            }
            PointerAction::Cancel => {
                self.release_buttons();
                return;
            }
            PointerAction::Unspecified => return,
            _ => {}
        }
        let held = self.input.buttons != 0;
        let (id, x, y) = self.window_under((event.task_id, x, y), held);
        if !held {
            self.input.pressed = Some(id);
        }
        // The cursor is shown in the window the host's pointer is in, also over a menu's shadow.
        let over = if self.input.pressed == Some(id) {
            event.task_id
        } else {
            id
        };
        let came = self.input.over.replace(over) != Some(over);
        let (focus, location) = self.under(id, x, y);
        if action == PointerAction::Down {
            // A press outside a menu closes it, as on every desktop: its shadow is outside.
            self.dismiss_popups_unless(focus.is_some().then_some(id));
        }
        pointer.motion(
            self,
            focus,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        self.lock_pointer(id);
        if action == PointerAction::Scroll {
            // A notch is 15 of the units apps scroll by, and 120 of the finer ones.
            let mut frame = AxisFrame::new(time).source(AxisSource::Wheel);
            for (axis, notches) in [
                (Axis::Horizontal, f64::from(event.scroll_x)),
                (Axis::Vertical, -f64::from(event.scroll_y)),
            ] {
                if notches != 0.0 {
                    frame = frame
                        .value(axis, notches * 15.0)
                        .v120(axis, (notches * 120.0).round() as i32);
                }
            }
            pointer.axis(self, frame);
        } else {
            self.follow_click((id, x, y), buttons);
            self.buttons(buttons, time);
        }
        pointer.frame(self);
        if came {
            // The host asks for the cursor of a window the pointer came into.
            self.cursor_again();
        }
    }

    /// Keeps where the first button was pressed, before the buttons down are `now_down`.
    fn follow_click(&mut self, at: At, now_down: u32) {
        let down = |buttons: u32| buttons & 1 != 0;
        match (down(self.input.buttons), down(now_down)) {
            (false, true) => {
                let again = (self.input.click.as_ref())
                    .is_some_and(|before| before.is_near(at) && before.since.elapsed() < DOUBLE);
                self.input.click = Some(Click {
                    at,
                    since: Instant::now(),
                    again,
                    done: false,
                });
                // The input method's windows go there in an app that says no place for them.
                self.tell_field();
            }
            (true, false) => {
                if let Some(click) = &mut self.input.click {
                    click.done = !click.again && click.is_near(at);
                }
            }
            _ => {}
        }
    }

    /// Where the user just clicked once in the window `id`, in pixels: what its app asks for now is
    /// what is there.
    pub fn clicked(&self, id: i32) -> Option<(f64, f64)> {
        let click = self.input.click.as_ref().filter(|click| click.done)?;
        (click.at.0 == id).then_some((click.at.1, click.at.2))
    }

    /// Where the user pressed last in the window `id`, in pixels.
    pub fn pressed_at(&self, id: i32) -> Option<(f64, f64)> {
        let at = self.input.click.as_ref()?.at;
        (at.0 == id).then_some((at.1, at.2))
    }

    /// Presses and releases what differs from the buttons down before.
    fn buttons(&mut self, now_down: u32, time: u32) {
        let before = std::mem::replace(&mut self.input.buttons, now_down);
        let pointer = self.pointer.clone();
        for (bit, button) in BUTTONS {
            if (before ^ now_down) & bit != 0 {
                pointer.button(
                    self,
                    &ButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                        button,
                        state: if now_down & bit != 0 {
                            ButtonState::Pressed
                        } else {
                            ButtonState::Released
                        },
                    },
                );
            }
        }
    }

    /// The host has the buttons now (its window moves, or a drag of the host's began), and will
    /// not say when they come up.
    pub fn release_buttons(&mut self) {
        let pointer = self.pointer.clone();
        self.buttons(0, now());
        pointer.frame(self);
        let touch = self.touch.clone();
        touch.cancel(self);
        self.pen_taken();
    }

    /// Lets go of the button a drag is held with.
    pub fn let_go(&mut self) {
        self.input.buttons = 0;
        let pointer = self.pointer.clone();
        pointer.button(
            self,
            &ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time: now(),
                button: 0x110,
                state: ButtonState::Released,
            },
        );
        pointer.frame(self);
    }

    fn touched(&mut self, event: &control::PointerEvent, action: PointerAction) {
        let slot = TouchSlot::from(Some(event.pointer_id));
        let touch = self.touch.clone();
        let time = now();
        let at = (event.task_id, f64::from(event.x), f64::from(event.y));
        let (id, x, y) = if action == PointerAction::Down {
            let at = self.window_under(at, false);
            self.input.touched.insert(event.pointer_id, at.0);
            at
        } else {
            let pressed = match action {
                PointerAction::Move => self.input.touched.get(&event.pointer_id).copied(),
                _ => self.input.touched.remove(&event.pointer_id),
            };
            self.where_pressed(at, pressed)
        };
        let (focus, location) = self.under(id, x, y);
        let serial = SERIAL_COUNTER.next_serial();
        match action {
            PointerAction::Down => {
                self.dismiss_popups_unless(focus.is_some().then_some(id));
                touch.down(
                    self,
                    focus,
                    &DownEvent {
                        slot,
                        location,
                        serial,
                        time,
                    },
                );
            }
            PointerAction::Move => touch.motion(
                self,
                focus,
                &TouchMotion {
                    slot,
                    location,
                    time,
                },
            ),
            PointerAction::Up => touch.up(self, &UpEvent { slot, serial, time }),
            PointerAction::Cancel => {
                touch.cancel(self);
                return;
            }
            _ => return,
        }
        touch.frame(self);
    }

    /// The host's pointer moved while an app has it locked.
    pub fn captured_pointer(&mut self, event: control::CapturedPointer) {
        let scale = self
            .windows
            .get(&event.task_id)
            .map_or(1.0, |window| window.scale);
        let pointer = self.pointer.clone();
        let time = Duration::from(Clock::<Monotonic>::new().now());
        let focus = pointer
            .current_focus()
            .map(|surface| (surface, Point::from((0.0, 0.0))));
        if event.dx != 0.0 || event.dy != 0.0 {
            let delta = Point::from((f64::from(event.dx) / scale, f64::from(event.dy) / scale));
            pointer.relative_motion(
                self,
                focus,
                &RelativeMotionEvent {
                    delta,
                    delta_unaccel: delta,
                    utime: time.as_micros() as u64,
                },
            );
        }
        let millis = time.as_millis() as u32;
        if event.scroll_x != 0.0 || event.scroll_y != 0.0 {
            let mut frame = AxisFrame::new(millis).source(AxisSource::Wheel);
            for (axis, notches) in [
                (Axis::Horizontal, f64::from(event.scroll_x)),
                (Axis::Vertical, -f64::from(event.scroll_y)),
            ] {
                if notches != 0.0 {
                    frame = frame
                        .value(axis, notches * 15.0)
                        .v120(axis, (notches * 120.0).round() as i32);
                }
            }
            pointer.axis(self, frame);
        }
        self.buttons(event.buttons, millis);
        pointer.frame(self);
    }

    /// Locks the pointer for the app under it that asked for it.
    fn lock_pointer(&mut self, id: i32) {
        let Some(surface) = self.pointer.current_focus() else {
            return;
        };
        if self.input.focus != Some(id) {
            return;
        }
        let locks = with_pointer_constraint(&surface, &self.pointer, |constraint| {
            let Some(constraint) = constraint else {
                return false;
            };
            let locks = matches!(&*constraint, PointerConstraint::Locked(_));
            if locks && !constraint.is_active() {
                constraint.activate();
            }
            locks
        });
        if locks && self.input.locked.replace(id) != Some(id) {
            self.tell(Body::PointerCapture(control::PointerCapture {
                task_id: id,
                captured: true,
            }));
        }
    }

    /// An app that destroys its lock says nothing else: the host gets its pointer back once the
    /// lock is not there any more.
    pub fn check_lock(&mut self) {
        if self.input.locked.is_none() {
            return;
        }
        let still = self.pointer.current_focus().is_some_and(|surface| {
            with_pointer_constraint(&surface, &self.pointer, |constraint| {
                constraint.is_some_and(|constraint| {
                    constraint.is_active() && matches!(&*constraint, PointerConstraint::Locked(_))
                })
            })
        });
        if !still {
            self.unlock_pointer();
        }
    }

    /// Gives the host its pointer back.
    pub fn unlock_pointer(&mut self) {
        let Some(id) = self.input.locked.take() else {
            return;
        };
        if let Some(surface) = self.pointer.current_focus() {
            with_pointer_constraint(&surface, &self.pointer, |constraint| {
                if let Some(constraint) = constraint.filter(|constraint| constraint.is_active()) {
                    constraint.deactivate();
                }
            });
        }
        self.tell(Body::PointerCapture(control::PointerCapture {
            task_id: id,
            captured: false,
        }));
    }

    pub fn key(&mut self, key: KeyPressed) {
        self.lights(key.caps_lock, key.num_lock);
        if key.down {
            if self.input.keys.contains(&key.code) {
                return;
            }
            // What the app asks for from here on may be the key's doing.
            if let Some(click) = &mut self.input.click {
                click.done = false;
            }
            self.input.keys.push(key.code);
        } else {
            self.input.keys.retain(|code| *code != key.code);
        }
        self.press(key.code, key.down);
    }

    pub fn press(&mut self, code: u32, down: bool) {
        let keyboard = self.keyboard.clone();
        let state = if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        keyboard.input::<(), _>(
            self,
            (code + XKB_OFFSET).into(),
            state,
            SERIAL_COUNTER.next_serial(),
            now(),
            |_, _, _| FilterResult::Forward,
        );
    }

    /// The locks are the host's: a lock key pressed in another window counts here too.
    fn lights(&mut self, caps: bool, num: bool) {
        let mut state = self.keyboard.modifier_state();
        if (state.caps_lock, state.num_lock) == (caps, num) {
            return;
        }
        state.caps_lock = caps;
        state.num_lock = num;
        self.keyboard.set_modifier_state(state);
        let keyboard = self.keyboard.clone();
        if let Some(focus) = keyboard.current_focus() {
            let seat = self.seat.clone();
            focus.modifiers(&seat, self, state, SERIAL_COUNTER.next_serial());
        }
    }

    pub fn set_layout(&mut self, layout: KeyboardLayout) {
        self.release_keys();
        self.keyboard
            .change_repeat_info(layout.repeat_rate as i32, layout.repeat_delay_ms as i32);
        self.input.layout = Some(layout);
        self.use_keymap(&[]);
    }

    /// Gives the apps the host's layout, with `spare` on keys no keyboard has.
    pub fn use_keymap(&mut self, spare: &[char]) {
        let Some(layout) = &self.input.layout else {
            return;
        };
        let text = keymap(layout, spare);
        let keyboard = self.keyboard.clone();
        if let Err(error) = keyboard.set_keymap_from_string(self, text) {
            eprintln!("dsl-compositor: the host's keyboard layout is not used: {error}");
        }
    }

    fn release_keys(&mut self) {
        for code in std::mem::take(&mut self.input.keys) {
            self.press(code, false);
        }
    }

    /// The keys go to this window from now on, or to none.
    pub fn focus_window(&mut self, id: Option<i32>) {
        if self.input.focus == id {
            return;
        }
        self.release_keys();
        self.unlock_pointer();
        self.input.focus = id;
        match id {
            Some(id) => self.focus_surface_of(id),
            None => {
                let keyboard = self.keyboard.clone();
                keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
        if let (Some(id), Some(Role::X11(window))) = (
            id,
            id.and_then(|id| self.windows.get(&id))
                .map(|window| window.role.clone()),
        ) {
            let _ = id;
            self.raise_x11(&window);
        }
    }

    /// The keys go to this window's surface: a menu has them while its window has the focus.
    pub fn focus_surface_of(&mut self, id: i32) {
        let focus = self.windows.get(&id).and_then(|window| match &window.role {
            Role::X11(window) => Some(Focus::X11(window.clone())),
            _ => window.surface().map(Focus::Surface),
        });
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
    }

    pub fn input_window_gone(&mut self, id: i32) {
        if self.input.over == Some(id) {
            self.input.over = None;
        }
        if self.input.pressed == Some(id) {
            self.input.pressed = None;
        }
        self.input.touched.retain(|_, window| *window != id);
        if self.input.locked == Some(id) {
            self.unlock_pointer();
        }
        if self.input.focus == Some(id) {
            self.input.focus = None;
            self.release_keys();
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
    }

    /// The host is another one, which holds nothing of what the last one said.
    pub fn input_restarted(&mut self) {
        self.release_buttons();
        self.unlock_pointer();
        self.focus_window(None);
        for window in self.windows.values_mut() {
            window.activated = false;
        }
    }

    fn tell_cursor(&mut self, shape: CursorShape, image: Option<CursorImage>) {
        if let Some(id) = self.input.over {
            self.tell(Body::WindowCursor(WindowCursor {
                window_id: id,
                shape: shape as i32,
                image,
            }));
        }
    }

    fn cursor_again(&mut self) {
        if let Some(surface) = self.input.cursor.clone() {
            self.cursor_committed(&surface);
        }
    }

    /// An app drew its cursor.
    pub fn cursor_committed(&mut self, surface: &WlSurface) {
        if self.input.cursor.as_ref() != Some(surface) {
            return;
        }
        let scale = self
            .input
            .over
            .and_then(|id| self.windows.get(&id))
            .map_or(1.0, |window| window.scale);
        match drawn(surface, scale) {
            Some(image) => self.tell_cursor(CursorShape::Image, Some(image)),
            None => self.tell_cursor(CursorShape::Hidden, None),
        }
    }
}

/// What an app drew on a small surface that goes with the pointer (a cursor, the look of what it
/// drags), in the host's pixels.
pub fn drawn(surface: &WlSurface, scale: f64) -> Option<CursorImage> {
    with_states(surface, |states| {
        let hot = states
            .data_map
            .get::<Mutex<CursorImageAttributes>>()
            .and_then(|about| Some(about.lock().ok()?.hotspot))
            .unwrap_or_default();
        let state = states.data_map.get::<RendererSurfaceStateUserData>()?;
        let state = state.lock().ok()?;
        let size = state.view()?.dst;
        let image = picture(state.buffer()?)?;
        let sized = |units: i32| (f64::from(units) * scale).round().max(1.0) as u32;
        let image = image.sized(sized(size.w), sized(size.h));
        Some(CursorImage {
            width: image.width,
            height: image.height,
            hot_x: (f64::from(hot.x) * scale).round() as i32,
            hot_y: (f64::from(hot.y) * scale).round() as i32,
            rgba: image.rgba.into(),
        })
    })
}

impl SeatHandler for State {
    type KeyboardFocus = Focus;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seats
    }

    fn focus_changed(&mut self, seat: &Seat<State>, focused: Option<&Focus>) {
        let surface = focused.and_then(|focus| focus.wl_surface().map(|s| s.into_owned()));
        let client = surface.as_ref().and_then(|surface| surface.client());
        set_data_device_focus(&self.display, seat, client.clone());
        set_primary_focus(&self.display, seat, client);
        self.text_focus(surface);
    }

    fn cursor_image(&mut self, _: &Seat<State>, image: CursorImageStatus) {
        self.input.cursor = None;
        match image {
            CursorImageStatus::Hidden => self.tell_cursor(CursorShape::Hidden, None),
            CursorImageStatus::Named(icon) => self.tell_cursor(shape(icon), None),
            CursorImageStatus::Surface(surface) => {
                self.input.cursor = Some(surface.clone());
                self.cursor_committed(&surface);
            }
        }
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<State>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            if let Some(id) = self.input.over {
                self.lock_pointer(id);
            }
        }
    }

    fn cursor_position_hint(
        &mut self,
        _: &WlSurface,
        _: &PointerHandle<State>,
        _: Point<f64, Logical>,
    ) {
        // The host's pointer stays where it was locked.
    }
}
