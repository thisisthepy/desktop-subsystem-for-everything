//! The guests' windows as the shared window code knows them, and what it does to them as the
//! guests hear it.
//!
//! The window code numbers the windows of every program it shows, a guest those of its own apps.
//! [`Tasks`] keeps which is which. A window whose app draws no title bar has the host's above what
//! the app draws: there a window is higher than the guest knows by that band, and everything the
//! guest sees or says is measured from below it.
//!
//! What a guest says is checked here; a window code's number never comes from one.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use dsl_integration_protocol::desktop_id;
use dsx_base::sandbox::app_name;
use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{
    window_call::Call, AppDescribed, CursorImage, CursorShape, Edge, KeyPressed, KeyboardLayout,
    LayoutKey, Monitor, Monitors, Popup, WindowCall as Asked, WindowConfigure, WindowCursor,
    WindowUpdated,
};
use dsx_protocol::control;
use dsx_window::compositor::display_model::DisplayModel;
use dsx_window::compositor::popup_place::{PopupPlace, PopupSide};
use dsx_window::compositor::window_hosts::HostedApp;
use dsx_window::compositor::window_menu::{GuestItem, GuestMenu};
use dsx_window::compositor::window_monitor::MonitorScreen;
use dsx_window::guest_model::{AppModel, GuestModel};
use dsx_window::ime::{EditorText, ImeCursor, ImeEditor, ImeEvent};
use dsx_window::input::seat_keys::{SeatInput, SeatLayout};
use dsx_window::input::{CaptureInput, InputEvent};
use dsx_window::key_map::KeyMapModel;
use dsx_window::tasks::{
    AppLook, Bounds, DensityCaption, FullScreenRequest, OverlayWindow, PinShortcutRequest, Task,
    TaskEvent, TaskRequest, OVERLAY_ID_BASE,
};
use dsx_window::window_words::{
    OwnFrame, PointerImage, PointerLook, PointerShape, WindowCall, WindowEdges, WindowPlace,
    WindowWord,
};

use crate::integration::is_sandbox;
use crate::systems::kernel_of;

/// What a Linux app draws a window at a scale of 100% with, in dots per inch.
const BASE: u32 = 96;

/// The most pixels a window has on a side: no GPU has a larger texture.
const MOST_PIXELS: u32 = 16_384;

/// How many windows a renderer has numbers for (`DSX_MAX_TASK_DISPLAYS`, `dsx_display_id.h`).
const RENDERER_DISPLAYS: u32 = 63;

/// The most windows a distribution may have open. A window manager of a PC sees dozens.
const MOST_WINDOWS: usize = 4_096;

/// What a Linux distribution gives the window code: its scale, and that its apps are desktop apps,
/// which follow their windows, type by the keyboard's layout and decide whether they close.
pub const GUEST: GuestModel = GuestModel {
    name: "Linux",
    product: "Desktop Subsystem for Linux",
    // No distribution has an app that speaks for the system.
    system_app: "",
    display: DisplayModel {
        base_density: BASE,
        density_per_scale: BASE,
        density_at_base_dpi: BASE,
        // An app says the least size of its window itself.
        min_client_dp: 1,
        day_background: 0xFFFF_FFFF,
        night_background: 0xFF20_2124,
        icon_dp: 96,
        // No app draws in the host's band: it draws the whole title bar or none.
        app_drawn_band_dp: [0, 0],
    },
    apps: AppModel {
        is_package: is_app,
        system_scaled_by_default: &[],
        title_bar_contract_by_default: &[],
        desktop_caption_apps: &[],
        below_title_bar_by_default: &[],
        forced_density: false,
    },
    follows_windows: true,
    fractional_scales: true,
    apps_own_buffers: true,
    gives_icons: true,
    types_itself: true,
    apps_decide_to_close: true,
    menu: GuestMenu {
        items: &[GuestItem::FullScreen, GuestItem::Screenshot],
        key_map: false,
    },
};

/// Linux apps take the keyboard themselves, so no key is mapped to a touch.
pub static KEY_MAPS: KeyMapModel = KeyMapModel {
    guest: &GUEST,
    format: "DSL key map",
    product: "DSL",
    key_command: "dsl",
};

/// Whether `name` is one of [`desktop_id`]'s.
fn is_app(name: &str) -> bool {
    name.len() <= 128
        && name.starts_with(dsl_integration_protocol::DESKTOP_PREFIX)
        && name.split('.').count() >= 3
        && name.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// What the host knows of an app of a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// Its [`desktop_id`].
    pub id: String,
    pub name: String,
    pub icon_png: Vec<u8>,
    caption_icon_png: Vec<u8>,
}

impl AppLook for App {
    fn package_name(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.name
    }
    fn icon_png(&self) -> &[u8] {
        &self.icon_png
    }
    fn caption_icon_png(&self) -> &[u8] {
        &self.caption_icon_png
    }
    fn multiple_windows(&self) -> bool {
        // An app opens its windows itself.
        false
    }
}

impl HostedApp for App {
    fn guest() -> &'static GuestModel {
        &GUEST
    }
    fn set_caption_icon_png(&mut self, png: Vec<u8>) {
        self.caption_icon_png = png;
    }
}

/// What the window code is told of a window. No app here asks for a shortcut on the desktop: its
/// entry in the start menu is one.
pub type Change = TaskEvent<App, PinShortcutRequest>;

/// What has to be done after a guest or the window code said something, in this order.
#[derive(Debug, PartialEq)]
pub enum Do {
    /// For the window code.
    Change(Change),
    Word(i32, WindowWord),
    /// Where the desktop puts the popup of this number, where the desktop places popups
    /// ([`Monitors::host_places_popups`]).
    Place(i32, PopupPlace),
    /// For a guest, by its number.
    Tell(u32, Body),
    /// The window of this display takes frames, or is no more.
    Opened(u32),
    Ended(u32),
}

struct Window {
    guest: u32,
    /// The guest's own number of it.
    id: i32,
    package: String,
    popup: bool,
    told: WindowUpdated,
    /// The window it is a dialog of, as the window code last heard.
    owner: Option<i32>,
    own_frame: Option<OwnFrame>,
    /// How high the host's title bar is over the app's content, in the app's pixels, and whether
    /// its window said so itself.
    band: u32,
    band_said: bool,
    /// What the guest is told of it.
    now: WindowConfigure,
    /// The guest was told, and the frames have a window.
    open: bool,
    /// The text of its editor, as the host's input method last heard of it or changed it.
    editor: Option<EditorText>,
}

impl Window {
    /// The app's content, in its pixels.
    fn content(&self) -> (u32, u32) {
        let bounds = (self.told.window.as_ref()).and_then(|window| window.bounds);
        let side = |from: i32, to: i32| (i64::from(to) - i64::from(from)).clamp(1, 16_384) as u32;
        bounds.map_or((1, 1), |b| (side(b.left, b.right), side(b.top, b.bottom)))
    }

    /// Whether the host draws its title bar.
    fn has_band(&self) -> bool {
        !self.popup && self.own_frame.is_none()
    }

    fn band(&self) -> u32 {
        if self.has_band() {
            self.band
        } else {
            0
        }
    }
}

/// A window as the renderer of its kernel knows it. A Linux host has none: it lets the apps have the
/// GPU itself.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RendererDisplay<'a> {
    pub kernel: &'a str,
    /// The renderer's own number for it.
    pub own: u32,
    /// The display its frames are known by here.
    pub display: u32,
    /// How high the host's title bar is over the app's content, in the app's pixels.
    pub band: u32,
}

/// The windows of every guest.
#[derive(Default)]
pub struct Tasks {
    windows: BTreeMap<i32, Window>,
    /// The window code's number for each guest's window.
    numbers: HashMap<(u32, i32), i32>,
    /// The distributions whose compositors run, by number.
    guests: BTreeMap<u32, String>,
    last_window: i32,
    last_popup: i32,
    /// The names and pictures the guests gave of their apps.
    apps: HashMap<String, App>,
    active: Option<i32>,
    bands: Vec<DensityCaption>,
    layout: Option<SeatLayout>,
    monitors: Option<Monitors>,
    /// When the leading window's monitor drew last, and how often it does.
    refresh: Option<(Instant, Option<Duration>)>,
}

/// The guests' scale in 120ths at the window code's density.
pub(super) fn scale_120_of(density: u32) -> u32 {
    (density.clamp(BASE / 4, BASE * 16) * 120 + BASE / 2) / BASE
}

fn edges_of(edge: i32) -> Option<WindowEdges> {
    let edges = |left, top, right, bottom| {
        Some(WindowEdges {
            left,
            top,
            right,
            bottom,
        })
    };
    match Edge::try_from(edge).ok()? {
        Edge::Unspecified => None,
        Edge::Top => edges(false, true, false, false),
        Edge::Bottom => edges(false, false, false, true),
        Edge::Left => edges(true, false, false, false),
        Edge::TopLeft => edges(true, true, false, false),
        Edge::BottomLeft => edges(true, false, false, true),
        Edge::Right => edges(false, false, true, false),
        Edge::TopRight => edges(false, true, true, false),
        Edge::BottomRight => edges(false, false, true, true),
    }
}

/// The monitors as the guests are told of them. `host_places_popups` where the desktop puts popups
/// beside their windows and tells no app where a window is.
pub(super) fn told_monitors(screens: &[MonitorScreen], host_places_popups: bool) -> Monitors {
    let rect = |(left, top, right, bottom)| {
        Some(control::Rect {
            left,
            top,
            right,
            bottom,
        })
    };
    // Some desktops name no main monitor; the first is as good as any.
    let has_main = screens.iter().any(|screen| screen.monitor.main);
    let monitors = (screens.iter().enumerate()).map(|(at, screen)| Monitor {
        name: screen.monitor.id.clone(),
        area: rect(screen.area),
        work_area: rect(screen.monitor.work),
        scale_120: scale_120_of(screen.monitor.dpi),
        refresh_mhz: screen.refresh_mhz,
        main: screen.monitor.main || !has_main && at == 0,
    });
    Monitors {
        monitors: monitors.collect(),
        host_places_popups,
    }
}

/// How an app wants its popup placed.
fn place_of(popup: &Popup) -> PopupPlace {
    let Some(beside) = popup.beside else {
        return PopupPlace::at((popup.left, popup.top));
    };
    let side = |edge: i32| match Edge::try_from(edge).unwrap_or_default() {
        Edge::Unspecified => PopupSide::Middle,
        Edge::Top => PopupSide::Top,
        Edge::Bottom => PopupSide::Bottom,
        Edge::Left => PopupSide::Left,
        Edge::TopLeft => PopupSide::TopLeft,
        Edge::BottomLeft => PopupSide::BottomLeft,
        Edge::Right => PopupSide::Right,
        Edge::TopRight => PopupSide::TopRight,
        Edge::BottomRight => PopupSide::BottomRight,
    };
    let bounds = |rect: control::Rect| Bounds {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    PopupPlace {
        beside: bounds(beside),
        anchor: side(popup.anchor),
        gravity: side(popup.gravity),
        offset: (popup.offset_x, popup.offset_y),
        adjust: popup.adjust,
        body: popup.body.map(bounds),
    }
}

fn look_of(cursor: WindowCursor) -> Option<PointerLook> {
    Some(match CursorShape::try_from(cursor.shape).ok()? {
        CursorShape::Unspecified => PointerLook::default(),
        CursorShape::Hidden => PointerLook::Hidden,
        CursorShape::Image => PointerLook::Image(picture_of(cursor.image?)?.into()),
        shape => PointerLook::Shape(PointerShape::from_number(shape as u32)?),
    })
}

/// A picture of an app's, for the pointer or beside it.
pub(super) fn picture_of(image: CursorImage) -> Option<PointerImage> {
    let hot = (image.hot_x, image.hot_y);
    PointerImage::new(image.width, image.height, hot, image.rgba.to_vec())
}

pub(super) fn layout_body(layout: &SeatLayout) -> Body {
    Body::KeyboardLayout(KeyboardLayout {
        keys: (layout.keys.iter())
            .map(|key| LayoutKey {
                code: key.code,
                levels: key.levels.to_vec(),
                dead: key.dead,
                caps: key.caps,
            })
            .collect(),
        repeat_delay_ms: layout.repeat_delay_ms,
        repeat_rate: layout.repeat_rate,
        name: String::new(),
    })
}

fn vsync_body(since: Duration, period: Option<Duration>) -> Body {
    let nanos = |time: Duration| i64::try_from(time.as_nanos()).unwrap_or(i64::MAX);
    Body::DisplayVsync(control::DisplayVsync {
        since_vblank_ns: nanos(since),
        period_ns: period.map_or(0, nanos),
    })
}

impl Tasks {
    /// A distribution's compositor connected.
    pub fn guest_up(&mut self, guest: u32, distribution: &str, now: Instant) -> Vec<Do> {
        self.guests.insert(guest, distribution.to_owned());
        let monitors = self.monitors.clone().map(Body::Monitors);
        let layout = self.layout.as_ref().map(layout_body);
        let refresh = (self.refresh).map(|(at, period)| vsync_body(now - at, period));
        (monitors.into_iter().chain(layout).chain(refresh))
            .map(|body| Do::Tell(guest, body))
            .collect()
    }

    /// A distribution's compositor ended, and with it its windows.
    pub fn guest_gone(&mut self, guest: u32) -> Vec<Do> {
        self.guests.remove(&guest);
        let its: Vec<i32> = (self.windows.iter())
            .filter(|(_, window)| window.guest == guest)
            .map(|(number, _)| *number)
            .collect();
        its.into_iter()
            .flat_map(|number| self.end(number))
            .collect()
    }

    /// The lowest number that no window on the same kernel has at the renderer, which draws for all
    /// of them. 0 when every one is taken.
    fn free_renderer_display(&self, guest: u32) -> u32 {
        let kernel = |guest: u32| (self.guests.get(&guest)).map(|system| kernel_of(system));
        let taken: BTreeSet<u32> = (self.windows.values())
            .filter(|window| kernel(window.guest) == kernel(guest))
            .map(|window| window.now.renderer_display)
            .collect();
        (1..=RENDERER_DISPLAYS)
            .find(|free| !taken.contains(free))
            .unwrap_or(0)
    }

    /// The windows that have a number at the renderer of their kernel, with what their frames are
    /// known by here and how high the host's title bar is over them.
    #[cfg(any(windows, test))]
    pub fn renderer_displays(&self) -> impl Iterator<Item = RendererDisplay<'_>> {
        (self.windows.iter()).filter_map(|(number, window)| {
            let kernel = kernel_of(self.guests.get(&window.guest)?);
            let own = window.now.renderer_display;
            (own != 0).then_some(RendererDisplay {
                kernel,
                own,
                display: *number as u32,
                band: window.band(),
            })
        })
    }

    fn end(&mut self, number: i32) -> Vec<Do> {
        let Some(window) = self.windows.remove(&number) else {
            return Vec::new();
        };
        self.numbers.remove(&(window.guest, window.id));
        if self.active == Some(number) {
            self.active = None;
        }
        vec![
            Do::Change(TaskEvent::Removed { task_id: number }),
            Do::Ended(number as u32),
        ]
    }

    /// The host's monitors are these now.
    pub fn monitors(&mut self, monitors: Monitors) -> Vec<Do> {
        if self.monitors.as_ref() == Some(&monitors) {
            return Vec::new();
        }
        self.monitors = Some(monitors.clone());
        (self.guests.keys())
            .map(|guest| Do::Tell(*guest, Body::Monitors(monitors.clone())))
            .collect()
    }

    /// The guest whose window has the frames of `display`.
    pub fn whose(&self, display: u32) -> Option<u32> {
        let (guest, _, _) = self.place(i32::try_from(display).ok()?)?;
        Some(guest)
    }

    /// Whose the window `number` is, the guest's own number of it, and how high the host's title
    /// bar is over it in the pixels its app draws.
    pub fn place(&self, number: i32) -> Option<(u32, i32, u32)> {
        let window = self.windows.get(&number)?;
        Some((window.guest, window.id, window.band()))
    }

    fn number_of(&self, guest: u32, id: i32) -> Option<i32> {
        self.numbers.get(&(guest, id)).copied()
    }

    /// What a guest said of its windows. `None` for what is about something else.
    pub fn said(&mut self, guest: u32, body: Body) -> Option<Vec<Do>> {
        let word = |number: Option<i32>, word| {
            let done = number.map(|number| Do::Word(number, word));
            done.into_iter().collect()
        };
        Some(match body {
            Body::WindowUpdated(told) => self.updated(guest, told),
            Body::WindowRemoved(gone) => match self.number_of(guest, gone.task_id) {
                Some(number) => self.end(number),
                None => Vec::new(),
            },
            Body::WindowCall(asked) => self.asked(guest, asked),
            Body::WindowCursor(cursor) => {
                let number = self.number_of(guest, cursor.window_id);
                match look_of(cursor) {
                    Some(look) => word(number, WindowWord::Pointer(look)),
                    None => Vec::new(),
                }
            }
            Body::AppDescribed(app) => self.described(guest, app),
            Body::ImeCursor(cursor) => {
                let number = self.number_of(guest, cursor.task_id);
                let window = number.and_then(|number| self.windows.get(&number));
                match (number, window, cursor.cursor) {
                    (Some(task_id), Some(window), Some(at)) => {
                        let down = |y: i32| y.saturating_add(window.band() as i32);
                        let cursor = ImeCursor {
                            left: at.left,
                            top: down(at.top),
                            right: at.right,
                            bottom: down(at.bottom),
                        };
                        vec![Do::Change(TaskEvent::ImeCursor { task_id, cursor })]
                    }
                    _ => Vec::new(),
                }
            }
            Body::ImeEditor(editor) => {
                let number = self.number_of(guest, editor.task_id);
                match (number, ImeEditor::from_control(&editor)) {
                    (Some(task_id), Ok((_, editor))) => {
                        if let Some(window) = self.windows.get_mut(&task_id) {
                            window.editor = Some(EditorText::of(&editor));
                        }
                        vec![Do::Change(TaskEvent::ImeEditor { task_id, editor })]
                    }
                    _ => Vec::new(),
                }
            }
            Body::PointerCapture(capture) => {
                let captured = capture.captured;
                (self.number_of(guest, capture.task_id).into_iter())
                    .map(|task_id| Do::Change(TaskEvent::PointerCapture { task_id, captured }))
                    .collect()
            }
            // The display is one that the host gave the window, so its frames are known by that already.
            Body::WindowFrames(_) => Vec::new(),
            _ => return None,
        })
    }

    fn package(&self, guest: u32, app: &str) -> String {
        let distribution = self.guests.get(&guest).map_or("", String::as_str);
        let known = desktop_id(distribution, app);
        if is_app(&known) {
            known
        } else {
            // An app that says no name, or one of nothing but signs.
            desktop_id(distribution, "app")
        }
    }

    fn described(&mut self, guest: u32, told: AppDescribed) -> Vec<Do> {
        let id = self.package(guest, &told.app_id);
        // A picture may come without the name and a name without the picture: the other one stays.
        let known = self.apps.get(&id);
        let name = match known {
            _ if !told.name.trim().is_empty() => app_name(&told.name, is_sandbox()),
            Some(known) => known.name.clone(),
            None => app_name(&told.app_id, is_sandbox()),
        };
        let icon_png = match known {
            Some(known) if told.icon_png.is_empty() => known.icon_png.clone(),
            _ => told.icon_png.to_vec(),
        };
        let app = App {
            name,
            icon_png,
            caption_icon_png: Vec::new(),
            id: id.clone(),
        };
        if self.apps.get(&id) == Some(&app) {
            return Vec::new();
        }
        self.apps.insert(id, app.clone());
        vec![Do::Change(TaskEvent::App(app))]
    }

    /// Whether the desktop places the popups.
    fn places_popups(&self) -> bool {
        (self.monitors.as_ref()).is_some_and(|monitors| monitors.host_places_popups)
    }

    /// The window that `told` belongs to, by the guest's number. An X11 menu may name none, and a
    /// desktop that places popups opens each from a window: then it is the one the user is in.
    /// The number that the window code has for the window `id` of a guest.
    #[cfg(windows)]
    pub fn number(&self, guest: u32, id: i32) -> Option<i32> {
        self.number_of(guest, id)
    }

    fn parent_of(&self, guest: u32, told: &WindowUpdated) -> i32 {
        let said = told.parent_id;
        if told.popup.is_none() || !self.places_popups() || self.number_of(guest, said).is_some() {
            return said;
        }
        let id = told.window.as_ref().map(|window| window.task_id);
        let known = (id.and_then(|id| self.number_of(guest, id)))
            .and_then(|number| self.windows.get(&number))
            .filter(|window| window.popup)
            .map(|window| window.told.parent_id);
        let active = || {
            let window = self.windows.get(&self.active?)?;
            (window.guest == guest).then_some(window.id)
        };
        known.or_else(active).unwrap_or(said)
    }

    fn updated(&mut self, guest: u32, mut told: WindowUpdated) -> Vec<Do> {
        told.parent_id = self.parent_of(guest, &told);
        let Some(about) = &told.window else {
            return Vec::new();
        };
        let Some(bounds) = about.bounds else {
            return Vec::new();
        };
        let sides = 1..=i64::from(MOST_PIXELS);
        if !sides.contains(&(i64::from(bounds.right) - i64::from(bounds.left)))
            || !sides.contains(&(i64::from(bounds.bottom) - i64::from(bounds.top)))
        {
            return Vec::new();
        }
        let id = about.task_id;
        let density = about.density_dpi.clamp(BASE / 4, BASE * 16);
        let popup = told.popup.is_some();
        let parent = (self.number_of(guest, told.parent_id))
            .and_then(|parent| self.windows.get(&parent))
            // A menu may be one of another menu; a dialog is a window's.
            .filter(|parent| parent.id != id && (popup || !parent.popup))
            .map(|parent| parent.package.clone());
        let known = self.number_of(guest, id).filter(|number| {
            (self.windows.get(number)).is_some_and(|window| {
                // A window does not turn into a menu: the app closed the one and opened the other.
                window.popup == popup
                    // One that became a dialog of another app's window opens again in that app's
                    // program: a window's dialogs are where the window is.
                    && (popup
                        || window.told.parent_id == told.parent_id
                        || (parent.as_ref()).is_none_or(|parent| *parent == window.package))
            })
        });
        let mut done = Vec::new();
        let number = match known {
            Some(number) => number,
            None => {
                if let Some(other) = self.number_of(guest, id) {
                    done.extend(self.end(other));
                }
                if self.windows.len() >= MOST_WINDOWS {
                    return done;
                }
                let number = if popup {
                    self.last_popup += 1;
                    OVERLAY_ID_BASE + self.last_popup
                } else {
                    self.last_window += 1;
                    self.last_window
                };
                // A menu or a dialog belongs to the program its window is in.
                let package = parent.unwrap_or_else(|| self.package(guest, &about.package_name));
                self.numbers.insert((guest, id), number);
                let band = self.band_at(density);
                let renderer_display = self.free_renderer_display(guest);
                self.windows.insert(
                    number,
                    Window {
                        guest,
                        id,
                        package,
                        popup,
                        told: told.clone(),
                        owner: None,
                        own_frame: None,
                        band: band.unwrap_or(0),
                        band_said: band.is_some(),
                        now: WindowConfigure {
                            window_id: id,
                            scale_120: scale_120_of(density),
                            display_id: number as u32,
                            renderer_display,
                            ..Default::default()
                        },
                        open: false,
                        editor: None,
                    },
                );
                number
            }
        };
        let first = known.is_none();
        let Some(window) = self.windows.get_mut(&number) else {
            return done;
        };
        let own_frame = told.app_draws_frame.then(|| OwnFrame {
            maximize: told.maximize_button.map(|at| Bounds {
                left: at.left,
                top: at.top,
                right: at.right,
                bottom: at.bottom,
            }),
        });
        window.told = told;
        if !popup && window.own_frame != own_frame {
            window.own_frame = own_frame;
            done.push(Do::Word(number, WindowWord::OwnFrame(own_frame)));
        }
        if popup && first {
            let parent = self.windows[&number].told.parent_id;
            if let Some(parent) = self.number_of(guest, parent) {
                done.push(Do::Word(number, WindowWord::PopupOf(parent)));
            }
        }
        let placed = (self.windows[&number].told.popup.as_ref()).filter(|_| self.places_popups());
        done.extend(placed.map(|popup| Do::Place(number, place_of(popup))));
        done.extend(self.owners());
        let task = self.task(number);
        if first && !self.apps.contains_key(&task.package_name) {
            // The window program shows the app's name before the guest says one.
            let window = &self.windows[&number];
            let app = (window.told.window.as_ref()).map_or("", |about| &about.package_name);
            let named = AppDescribed {
                app_id: app.to_owned(),
                name: if app.is_empty() { &task.label } else { app }.to_owned(),
                ..Default::default()
            };
            done.extend(self.described(guest, named));
        }
        done.push(Do::Change(TaskEvent::Updated(task)));
        if first {
            done.push(Do::Change(TaskEvent::Frames {
                task_id: number,
                display_id: number as u32,
            }));
        }
        done
    }

    /// Which windows are dialogs of which others now, where that is news.
    fn owners(&mut self) -> Vec<Do> {
        let news: Vec<_> = (self.windows.iter())
            .filter(|(_, window)| !window.popup)
            .filter_map(|(number, window)| {
                let owner = (self.number_of(window.guest, window.told.parent_id)).filter(|owner| {
                    let its = self.windows.get(owner);
                    owner != number
                        && its.is_some_and(|its| !its.popup && its.package == window.package)
                });
                (owner != window.owner).then_some((*number, owner))
            })
            .collect();
        (news.into_iter())
            .map(|(number, owner)| {
                if let Some(window) = self.windows.get_mut(&number) {
                    window.owner = owner;
                }
                Do::Word(number, WindowWord::OwnedBy(owner))
            })
            .collect()
    }

    /// The height of the title bar at `density`, as the window code last said it.
    fn band_at(&self, density: u32) -> Option<u32> {
        (self.bands.iter())
            .min_by_key(|band| band.density_dpi.abs_diff(density))
            .map(|band| {
                let height = u64::from(band.height) * u64::from(density);
                let at = u64::from(band.density_dpi.max(1));
                ((height + at / 2) / at).min(1_000) as u32
            })
    }

    /// The window as the window code has it, its title bar with it.
    fn task(&self, number: i32) -> Task {
        let window = &self.windows[&number];
        let band = window.band();
        let (width, height) = window.content();
        let height = height + band;
        let about = window.told.window.clone().unwrap_or_default();
        // What the app drew, not what it was asked for since.
        let density_dpi = about.density_dpi.clamp(BASE / 4, BASE * 16);
        let (left, top) = match &window.told.popup {
            Some(popup) => {
                let over = (self.number_of(window.guest, window.told.parent_id))
                    .and_then(|parent| self.windows.get(&parent))
                    .map_or(0, Window::band);
                (popup.left, popup.top.saturating_add(over as i32))
            }
            None => (0, 0),
        };
        let with_band = |side: u32| {
            if side == 0 {
                0
            } else {
                side.saturating_add(band)
            }
        };
        let bounds = Bounds {
            left,
            top,
            right: left.saturating_add(width as i32),
            bottom: top.saturating_add(height as i32),
        };
        if let Some(popup) = &window.told.popup {
            return Task {
                task_id: number,
                bounds,
                package_name: window.package.clone(),
                label: about.label,
                density_dpi,
                overlay: Some(OverlayWindow {
                    touchable: popup.touchable,
                    ..Default::default()
                }),
                ..Default::default()
            };
        }
        Task {
            task_id: number,
            bounds,
            package_name: window.package.clone(),
            label: app_name(&about.label, is_sandbox()),
            focused: about.focused,
            density_dpi,
            max_width: about.max_width,
            max_height: with_band(about.max_height),
            min_width: about.min_width,
            min_height: with_band(about.min_height),
            fullscreen_request: if about.fullscreen {
                FullScreenRequest::Explicit
            } else {
                FullScreenRequest::None
            },
            // An app is told the scale of its window's monitor, and draws for it.
            handles_density_change: true,
            below_title_bar: band > 0,
            non_resizeable: about.non_resizeable,
            ..Default::default()
        }
    }

    fn asked(&mut self, guest: u32, asked: Asked) -> Vec<Do> {
        let Some(number) = self.number_of(guest, asked.window_id) else {
            return Vec::new();
        };
        let Some(window) = self.windows.get_mut(&number) else {
            return Vec::new();
        };
        let call = match asked.call {
            Some(Call::Move(true)) => WindowCall::Move,
            Some(Call::Resize(edge)) => match edges_of(edge) {
                Some(edges) => WindowCall::Resize(edges),
                None => return Vec::new(),
            },
            Some(Call::Maximize(on)) => WindowCall::Maximize(on),
            Some(Call::Minimize(true)) => WindowCall::Minimize,
            Some(Call::Activate(true)) => WindowCall::Activate,
            Some(Call::Menu(at)) => WindowCall::Menu {
                x: at.x,
                y: at.y.saturating_add(window.band() as i32),
            },
            // How a window fills its monitor is what its task says.
            Some(Call::FullScreen(on)) => {
                if let Some(about) = window.told.window.as_mut() {
                    about.fullscreen = on;
                }
                return vec![Do::Change(TaskEvent::Updated(self.task(number)))];
            }
            Some(Call::Move(false) | Call::Minimize(false) | Call::Activate(false)) | None => {
                return Vec::new()
            }
        };
        vec![Do::Word(number, WindowWord::Call(call))]
    }

    /// The window code shows these windows now: the guests may draw for those that are new.
    pub fn listed(&mut self, shown: &[i32]) -> Vec<Do> {
        let mut done = Vec::new();
        for number in shown {
            if let Some(window) = self.windows.get_mut(number).filter(|window| !window.open) {
                window.open = true;
                done.push(Do::Tell(window.guest, Body::WindowConfigure(window.now)));
                done.push(Do::Opened(*number as u32));
            }
        }
        done
    }

    /// What the window code asks of the guests, all that came at once: each window's app is told
    /// once what its window became.
    pub fn requests(&mut self, requests: Vec<TaskRequest>, now: Instant) -> Vec<Do> {
        let mut done = Vec::new();
        let mut changed = BTreeSet::new();
        // The windows whose size came with this.
        let mut sized = BTreeSet::new();
        for request in requests {
            match request {
                TaskRequest::Close { task_id } => {
                    if let Some(window) = self.windows.get(&task_id) {
                        let close = control::CloseTask { task_id: window.id };
                        done.push(Do::Tell(window.guest, Body::CloseWindow(close)));
                    }
                }
                TaskRequest::Resize {
                    task_id,
                    width,
                    height,
                    ..
                } => {
                    if let Some(window) = self.windows.get_mut(&task_id) {
                        window.now.width = width.clamp(1, MOST_PIXELS);
                        window.now.height = height.saturating_sub(window.band()).max(1);
                        changed.insert(task_id);
                        sized.insert(task_id);
                    }
                }
                TaskRequest::SetDensity {
                    task_id,
                    density_dpi,
                    ..
                }
                | TaskRequest::SetOverlayDensity {
                    overlay_id: task_id,
                    density_dpi,
                } => {
                    let window = self.windows.get_mut(&task_id);
                    if let Some(window) = window.filter(|_| density_dpi != 0) {
                        window.now.scale_120 = scale_120_of(density_dpi);
                        changed.insert(task_id);
                    }
                }
                TaskRequest::SetCaption {
                    task_id, height, ..
                } => {
                    let Some(window) = self.windows.get_mut(&task_id) else {
                        continue;
                    };
                    let before = std::mem::replace(&mut window.band, height.min(1_000));
                    let said = std::mem::replace(&mut window.band_said, true);
                    if !window.has_band() || before == window.band {
                        continue;
                    }
                    if said {
                        // The window stays as high as it is, and its app gets the rest.
                        let was = window.content();
                        if !sized.contains(&task_id) {
                            window.now.width = was.0;
                            window.now.height = was.1;
                        }
                        let all = window.now.height + before;
                        window.now.height = all.saturating_sub(window.band).max(1);
                        changed.insert(task_id);
                        sized.insert(task_id);
                    } else {
                        // Nobody knew of the title bar: the window grows by it.
                        done.push(Do::Change(TaskEvent::Updated(self.task(task_id))));
                    }
                }
                TaskRequest::CaptionGeometry { bands } => self.bands = bands,
                TaskRequest::WindowPlaced { task_id, place } => {
                    if self.placed(task_id, place) {
                        sized.insert(task_id);
                    }
                    changed.insert(task_id);
                }
                TaskRequest::ActiveWindow { task_id } => {
                    let before = std::mem::replace(&mut self.active, task_id);
                    changed.extend(before.into_iter().chain(task_id));
                }
                TaskRequest::TasksShown { task_ids } => {
                    for (number, window) in &mut self.windows {
                        let suspended = !task_ids.contains(number);
                        // A menu is part of its window, which is told.
                        if !window.popup && window.open && window.now.suspended != suspended {
                            window.now.suspended = suspended;
                            changed.insert(*number);
                        }
                    }
                }
                TaskRequest::DisplayVsync {
                    since_vblank,
                    period,
                } => {
                    self.refresh = now.checked_sub(since_vblank).map(|at| (at, period));
                    done.extend(
                        (self.guests.keys())
                            .map(|guest| Do::Tell(*guest, vsync_body(since_vblank, period))),
                    );
                }
                TaskRequest::RequestFrame { task_id } => {
                    if let Some(window) = self.windows.get(&task_id) {
                        let again = control::RequestTaskFrame { task_id: window.id };
                        done.push(Do::Tell(window.guest, Body::RequestFrame(again)));
                    }
                }
                // What only a guest that shows its apps on a phone's screen does.
                TaskRequest::CaptionCompat { .. }
                | TaskRequest::Launch { .. }
                | TaskRequest::NewWindow { .. }
                | TaskRequest::OpenAppSettings { .. }
                | TaskRequest::SetFullScreen { .. }
                | TaskRequest::SetReturnSize { .. }
                | TaskRequest::SetTurnSize { .. }
                | TaskRequest::WindowsShown { .. }
                | TaskRequest::GraphicsWaits { .. }
                | TaskRequest::StopApp { .. }
                | TaskRequest::LaunchShortcut { .. }
                | TaskRequest::AnswerPinShortcut { .. }
                | TaskRequest::AnswerCapture(_)
                | TaskRequest::AnswerKeys { .. } => {}
            }
        }
        let active = self.active;
        for number in changed {
            let Some(window) = self.windows.get_mut(&number) else {
                continue;
            };
            window.now.activated = active == Some(number);
            window.now.keeps_size = !sized.contains(&number);
            if window.open {
                done.push(Do::Tell(window.guest, Body::WindowConfigure(window.now)));
            }
        }
        done
    }

    /// The desktop gave a window this place. True when its size goes with it.
    fn placed(&mut self, number: i32, place: WindowPlace) -> bool {
        let Some(window) = self.windows.get_mut(&number) else {
            return false;
        };
        let band = window.band();
        let now = &mut window.now;
        let shape = (now.maximized, now.full_screen, now.tiled);
        now.left = place.left;
        now.top = place.top.saturating_add(band as i32);
        now.maximized = place.maximized;
        now.full_screen = place.full_screen;
        now.tiled = place.snapped;
        now.resizing = place.resizing;
        if let Some(about) = window.told.window.as_mut() {
            // The user may have ended what the app asked for, or the other way round.
            about.fullscreen = place.full_screen;
        }
        let another = shape != (now.maximized, now.full_screen, now.tiled);
        if another && place.width > 0 && place.height > band {
            // An app that is told it is maximized before its size draws a frame of the old one.
            now.width = place.width.min(MOST_PIXELS);
            now.height = (place.height - band).min(MOST_PIXELS);
        }
        another
    }

    /// What the user did in a window, as its guest hears it.
    pub fn input(&mut self, event: InputEvent) -> Vec<Do> {
        let number = event.task_id();
        if let InputEvent::Seat(SeatInput::Layout { layout, .. }) = event {
            if self.layout.as_ref() == Some(&layout) {
                return Vec::new();
            }
            let told = (self.guests.keys())
                .map(|guest| Do::Tell(*guest, layout_body(&layout)))
                .collect();
            self.layout = Some(layout);
            return told;
        }
        let Some(window) = self.windows.get_mut(&number) else {
            return Vec::new();
        };
        let (guest, id) = (window.guest, window.id);
        let bodies = match event {
            InputEvent::Pointer(pointer) => {
                let mut told = pointer.to_control();
                told.task_id = id;
                told.y -= window.band() as f32;
                vec![Body::Pointer(told)]
            }
            InputEvent::Capture(CaptureInput::Pointer(mut pointer)) => {
                pointer.task_id = id;
                match CaptureInput::Pointer(pointer).to_control() {
                    control::envelope::Body::CapturedPointer(told) => {
                        vec![Body::CapturedPointer(told)]
                    }
                    _ => Vec::new(),
                }
            }
            InputEvent::Capture(CaptureInput::Release { .. }) => {
                vec![Body::PointerCapture(control::PointerCapture {
                    task_id: id,
                    captured: false,
                })]
            }
            InputEvent::Seat(SeatInput::Key {
                code,
                down,
                caps_lock,
                num_lock,
                ..
            }) => vec![Body::Key(KeyPressed {
                window_id: id,
                code,
                down,
                caps_lock,
                num_lock,
            })],
            InputEvent::Ime(event) => typed(id, window.editor.as_mut(), event),
            // The key codes of a phone, which no window of these guests sends.
            InputEvent::Key(_) | InputEvent::Seat(SeatInput::Layout { .. }) => Vec::new(),
        };
        (bodies.into_iter())
            .map(|body| Do::Tell(guest, body))
            .collect()
    }
}

/// What the input method did in the editor of a guest's window `id`.
///
/// Linux's input methods compose new text, and delete beside the cursor; they do not take up text
/// that is there. So that a word can be converted again, it is deleted and composed anew, which
/// the app shows as one change.
fn typed(id: i32, editor: Option<&mut EditorText>, event: ImeEvent) -> Vec<Body> {
    let compose = |text: String| {
        Body::ImeComposition(control::ImeComposition {
            task_id: id,
            cursor: dsx_window::ime::utf16_len(&text) as u32,
            text,
        })
    };
    let told = match (&event, editor.as_deref()) {
        (
            ImeEvent::Composition {
                text, cursor: at, ..
            },
            _,
        ) => vec![Body::ImeComposition(control::ImeComposition {
            task_id: id,
            text: text.clone(),
            cursor: *at,
        })],
        (ImeEvent::Commit { text, .. }, _) => vec![Body::ImeCommit(control::ImeCommit {
            task_id: id,
            text: text.clone(),
        })],
        (ImeEvent::DeleteSurrounding { before, after, .. }, _) => {
            vec![delete(id, *before, *after)]
        }
        (ImeEvent::SetComposingRegion { start, end, .. }, Some(text)) if start < end => {
            let part = (start.checked_sub(text.start)).zip(end.checked_sub(text.start));
            let word = part.and_then(|(from, to)| text.units.get(from as usize..to as usize));
            let (Some((start, end)), Some(word)) = (part, word) else {
                return Vec::new();
            };
            let word = String::from_utf16_lossy(word);
            let (from, to) = text.selection;
            if (from, to) == (start, end) {
                vec![compose(word)]
            } else if from == to && (start..=end).contains(&to) {
                vec![delete(id, to - start, end - to), compose(word)]
            } else {
                return Vec::new();
            }
        }
        // The composition ends, and its text stays.
        (ImeEvent::SetComposingRegion { .. }, Some(text)) => {
            let composed = (text.composition).and_then(|(from, to)| {
                (text.units.get(from as usize..to as usize)).map(String::from_utf16_lossy)
            });
            match composed {
                Some(text) => vec![Body::ImeCommit(control::ImeCommit { task_id: id, text })],
                None => return Vec::new(),
            }
        }
        (ImeEvent::SetComposingRegion { .. } | ImeEvent::SetSelection { .. }, _) => {
            return Vec::new()
        }
    };
    if let Some(editor) = editor {
        editor.apply(&event);
    }
    told
}

fn delete(id: i32, before: u32, after: u32) -> Body {
    Body::ImeDeleteSurrounding(control::ImeDeleteSurrounding {
        task_id: id,
        before_length: before,
        after_length: after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_window::compositor::window_monitor::DesktopMonitor;
    use dsx_window::input::{PointerAction, PointerEvent, PointerTool};

    const GUEST_ID: u32 = 3;

    fn window(id: i32, (width, height): (i32, i32)) -> WindowUpdated {
        WindowUpdated {
            window: Some(control::TaskUpdated {
                task_id: id,
                bounds: Some(control::Rect {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                }),
                package_name: "org.gnome.TextEditor".into(),
                label: "Notes".into(),
                density_dpi: 96,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn started() -> Tasks {
        let mut tasks = Tasks::default();
        tasks.guest_up(GUEST_ID, "ubuntu", Instant::now());
        let bands = vec![DensityCaption {
            density_dpi: 96,
            height: 32,
            start_width: 0,
            end_width: 0,
            app_drawn_height: 0,
        }];
        tasks.requests(vec![TaskRequest::CaptionGeometry { bands }], Instant::now());
        tasks
    }

    #[test]
    fn l_fr4_a_window_that_draws_its_first_frame_says_nothing_new() {
        let mut tasks = started();
        let number = open(&mut tasks, window(7, (700, 500)));
        let frames = control::TaskFrames {
            task_id: 7,
            display_id: number as u32,
        };
        assert_eq!(say(&mut tasks, Body::WindowFrames(frames)), []);
    }

    fn say(tasks: &mut Tasks, body: Body) -> Vec<Do> {
        tasks.said(GUEST_ID, body).expect("it is about a window")
    }

    fn open(tasks: &mut Tasks, told: WindowUpdated) -> i32 {
        let done = say(tasks, Body::WindowUpdated(told));
        let number = done.iter().find_map(|done| match done {
            Do::Change(TaskEvent::Updated(task)) => Some(task.task_id),
            _ => None,
        });
        let number = number.expect("a window");
        tasks.listed(&[number]);
        number
    }

    fn task(done: &[Do]) -> &Task {
        (done.iter())
            .find_map(|done| match done {
                Do::Change(TaskEvent::Updated(task)) => Some(task),
                _ => None,
            })
            .expect("a task")
    }

    fn configured(done: &[Do]) -> Vec<&WindowConfigure> {
        (done.iter())
            .filter_map(|done| match done {
                Do::Tell(GUEST_ID, Body::WindowConfigure(told)) => Some(told),
                _ => None,
            })
            .collect()
    }

    fn asked(tasks: &mut Tasks, requests: Vec<TaskRequest>) -> Vec<Do> {
        tasks.requests(requests, Instant::now())
    }

    #[test]
    fn l_fr4_windows_on_one_kernel_share_the_renderers_numbers_and_other_kernels_have_their_own() {
        let mut tasks = started();
        tasks.guest_up(8, "ubuntu+zorin-18-core", Instant::now());
        tasks.guest_up(9, "debian", Instant::now());
        for (guest, id) in [(GUEST_ID, 1), (8, 1), (9, 1), (GUEST_ID, 2)] {
            tasks.said(guest, Body::WindowUpdated(window(id, (64, 48))));
        }
        let numbers = |tasks: &Tasks| {
            let mut all: Vec<_> = (tasks.renderer_displays())
                .map(|one| (one.kernel.to_owned(), one.own, one.band))
                .collect();
            all.sort();
            all
        };
        let on = |kernel: &str, own| (kernel.to_owned(), own, 32);
        let ubuntu = [1, 2, 3].map(|own| on("ubuntu", own));
        assert_eq!(numbers(&tasks)[0], on("debian", 1));
        assert_eq!(numbers(&tasks)[1..], ubuntu);
        // One that is free again is the next window's.
        tasks.guest_gone(8);
        tasks.said(GUEST_ID, Body::WindowUpdated(window(3, (64, 48))));
        assert_eq!(numbers(&tasks)[1..], ubuntu);
    }

    #[test]
    fn l_fr4_a_linux_window_is_one_window_and_is_drawn_once_it_is_there() {
        let mut tasks = started();
        let done = say(&mut tasks, Body::WindowUpdated(window(7, (640, 480))));
        let shown = task(&done);
        assert_eq!(shown.package_name, "dsl.ubuntu.org.gnome.TextEditor");
        // The host's title bar is above what the app draws.
        assert_eq!((shown.bounds.right, shown.bounds.bottom), (640, 480 + 32));
        assert!(shown.below_title_bar);
        let number = shown.task_id;
        assert!(configured(&done).is_empty(), "the guest waits for a window");
        assert!(tasks.listed(&[]).is_empty());

        let done = tasks.listed(&[number]);
        let [told] = configured(&done)[..] else {
            panic!("{done:?}");
        };
        assert_eq!((told.window_id, told.display_id), (7, number as u32));
        assert_eq!((told.width, told.height), (0, 0), "the app's own size");
        assert_eq!(told.scale_120, 120);
        assert_eq!(done[1], Do::Opened(number as u32));
        assert!(tasks.listed(&[number]).is_empty(), "once");

        let gone = Body::WindowRemoved(control::TaskRemoved { task_id: 7 });
        assert_eq!(
            say(&mut tasks, gone),
            [
                Do::Change(TaskEvent::Removed { task_id: number }),
                Do::Ended(number as u32)
            ]
        );
    }

    #[test]
    fn l_fr4_an_apps_picture_that_comes_alone_leaves_its_name() {
        let mut tasks = started();
        let mut describe = |name: &str, icon: &'static [u8]| {
            let told = AppDescribed {
                app_id: "org.example.Paint".into(),
                name: name.into(),
                icon_png: icon.into(),
            };
            match tasks
                .said(GUEST_ID, Body::AppDescribed(told))
                .unwrap()
                .pop()
            {
                Some(Do::Change(TaskEvent::App(app))) => Some((app.name, app.icon_png)),
                _ => None,
            }
        };
        let (name, _) = describe("Paint", b"").unwrap();
        assert_eq!(describe("", b"new"), Some((name.clone(), b"new".to_vec())));
        let (other, icon) = describe("Paint 2", b"").unwrap();
        assert!(other != name && icon == b"new");
    }

    #[test]
    fn l_fr4_two_distributions_may_use_the_same_numbers() {
        let mut tasks = started();
        tasks.guest_up(9, "mint", Instant::now());
        let ours = open(&mut tasks, window(1, (100, 100)));
        let done = tasks.said(9, Body::WindowUpdated(window(1, (100, 100))));
        let done = done.unwrap();
        let theirs = task(&done);
        assert_ne!(theirs.task_id, ours);
        assert_eq!(theirs.package_name, "dsl.mint.org.gnome.TextEditor");
        assert_eq!(tasks.whose(ours as u32), Some(GUEST_ID));
        // The end of one takes its own windows only.
        let gone = tasks.guest_gone(9);
        assert_eq!(gone.len(), 2);
        assert_eq!(tasks.whose(ours as u32), Some(GUEST_ID));
    }

    #[test]
    fn l_fr4_an_app_with_its_own_title_bar_has_the_whole_window() {
        let mut tasks = started();
        let mut told = window(1, (640, 480));
        told.app_draws_frame = true;
        told.maximize_button = Some(control::Rect {
            left: 560,
            top: 0,
            right: 600,
            bottom: 40,
        });
        let done = say(&mut tasks, Body::WindowUpdated(told));
        let number = task(&done).task_id;
        assert_eq!(task(&done).bounds.bottom, 480);
        assert!(!task(&done).below_title_bar);
        let button = Bounds {
            left: 560,
            top: 0,
            right: 600,
            bottom: 40,
        };
        // The word comes before the window, which is made with it.
        assert!(matches!(&done[0],
            Do::Word(of, WindowWord::OwnFrame(Some(frame)))
                if *of == number && frame.maximize == Some(button)));
        assert_eq!(tasks.place(number), Some((GUEST_ID, 1, 0)));
    }

    #[test]
    fn x_fr9_a_new_size_is_the_apps_without_the_title_bar_and_all_of_a_batch_is_said_once() {
        let mut tasks = started();
        let number = open(&mut tasks, window(1, (640, 480)));
        let done = asked(
            &mut tasks,
            vec![
                TaskRequest::ActiveWindow {
                    task_id: Some(number),
                },
                TaskRequest::Resize {
                    task_id: number,
                    width: 800,
                    height: 632,
                    live: false,
                },
                TaskRequest::WindowPlaced {
                    task_id: number,
                    place: WindowPlace {
                        left: 10,
                        top: 20,
                        width: 800,
                        height: 632,
                        ..Default::default()
                    },
                },
            ],
        );
        let [told] = configured(&done)[..] else {
            panic!("{done:?}");
        };
        assert_eq!((told.width, told.height), (800, 600));
        assert_eq!((told.left, told.top), (10, 52));
        assert!(told.activated && !told.keeps_size);
    }

    #[test]
    fn l_fr4_a_window_that_only_loses_the_focus_keeps_the_size_its_app_chose() {
        let mut tasks = started();
        let number = open(&mut tasks, window(1, (640, 480)));
        let other = open(&mut tasks, window(2, (640, 480)));
        let active = |task_id| vec![TaskRequest::ActiveWindow { task_id }];
        asked(&mut tasks, active(Some(number)));
        let done = asked(&mut tasks, active(Some(other)));
        let told = configured(&done);
        assert_eq!(told.len(), 2);
        assert!(told.iter().all(|told| told.keeps_size));
        assert_eq!(
            told.iter().map(|told| told.activated).collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn x_fr9_maximizing_says_the_size_with_it() {
        let mut tasks = started();
        let number = open(&mut tasks, window(1, (640, 480)));
        let place = WindowPlace {
            width: 1920,
            height: 1032,
            maximized: true,
            ..Default::default()
        };
        let placed = |place| {
            vec![TaskRequest::WindowPlaced {
                task_id: number,
                place,
            }]
        };
        let done = asked(&mut tasks, placed(place));
        let told = configured(&done)[0];
        assert!(told.maximized && !told.keeps_size);
        assert_eq!((told.width, told.height), (1920, 1000));
        // A move after it says no size.
        let done = asked(&mut tasks, placed(WindowPlace { left: 5, ..place }));
        assert!(configured(&done)[0].keeps_size);
    }

    #[test]
    fn l_fr4_a_monitor_of_another_scale_makes_the_app_draw_at_it() {
        let mut tasks = started();
        let number = open(&mut tasks, window(1, (640, 480)));
        let density = |density_dpi| TaskRequest::SetDensity {
            task_id: number,
            density_dpi,
            forced: false,
        };
        let done = asked(&mut tasks, vec![density(144)]);
        assert_eq!(configured(&done)[0].scale_120, 180);
        let mut drawn = window(1, (960, 720));
        drawn.window.as_mut().unwrap().density_dpi = 144;
        let done = say(&mut tasks, Body::WindowUpdated(drawn));
        assert_eq!(task(&done).density_dpi, 144);
    }

    #[test]
    fn l_fr4_a_menu_is_placed_from_what_its_window_draws() {
        let mut tasks = started();
        let number = open(&mut tasks, window(1, (640, 480)));
        let mut menu = window(2, (200, 300));
        menu.window.as_mut().unwrap().package_name.clear();
        menu.parent_id = 1;
        menu.popup = Some(
            Popup {
                left: 40,
                top: 10,
                touchable: true,
                ..Default::default()
            }
            .into(),
        );
        let done = say(&mut tasks, Body::WindowUpdated(menu));
        let shown = task(&done);
        assert!(shown.task_id > OVERLAY_ID_BASE);
        assert_eq!((shown.bounds.left, shown.bounds.top), (40, 10 + 32));
        assert_eq!(shown.package_name, "dsl.ubuntu.org.gnome.TextEditor");
        assert!(shown.overlay.is_some_and(|menu| menu.touchable));
        assert_eq!(
            done[0],
            Do::Word(shown.task_id, WindowWord::PopupOf(number))
        );
        // It is told nothing of the focus or of being hidden.
        let menu = shown.task_id;
        tasks.listed(&[menu]);
        let shown = TaskRequest::TasksShown {
            task_ids: vec![number],
        };
        assert!(configured(&asked(&mut tasks, vec![shown])).is_empty());
    }

    /// Tasks whose desktop places popups, and its one guest's window under the user's keys.
    fn placed() -> (Tasks, i32) {
        let mut tasks = started();
        tasks.monitors(told_monitors(&[], true));
        let number = open(&mut tasks, window(1, (640, 480)));
        let active = TaskRequest::ActiveWindow {
            task_id: Some(number),
        };
        asked(&mut tasks, vec![active]);
        (tasks, number)
    }

    #[test]
    fn l_fr4_a_desktop_that_places_menus_is_told_how_the_app_wants_them() {
        let (mut tasks, _) = placed();
        let mut menu = window(2, (200, 300));
        menu.parent_id = 1;
        menu.popup = Some(
            Popup {
                left: 40,
                top: 10,
                ..Default::default()
            }
            .into(),
        );
        let place = |done: &[Do]| {
            let at = done.iter().position(|one| matches!(one, Do::Place(..)));
            let shown =
                (done.iter()).position(|one| matches!(one, Do::Change(TaskEvent::Updated(_))));
            assert!(at < shown, "the place is said before the menu is shown");
            match at.map(|at| &done[at]) {
                Some(Do::Place(_, place)) => *place,
                _ => panic!("no place: {done:?}"),
            }
        };
        let done = say(&mut tasks, Body::WindowUpdated(menu.clone()));
        assert_eq!(place(&done), PopupPlace::at((40, 10)));
        // Its other places are numbered as this desktop's are, whatever the guest's are.
        menu.popup = Some(
            Popup {
                beside: Some(control::Rect {
                    left: 1,
                    top: 2,
                    right: 3,
                    bottom: 4,
                }),
                anchor: Edge::BottomLeft as i32,
                gravity: Edge::BottomRight as i32,
                offset_x: 5,
                offset_y: 6,
                adjust: 9,
                body: Some(control::Rect {
                    left: 7,
                    top: 8,
                    right: 190,
                    bottom: 280,
                }),
                ..Default::default()
            }
            .into(),
        );
        let done = say(&mut tasks, Body::WindowUpdated(menu));
        let wanted = PopupPlace {
            beside: Bounds {
                left: 1,
                top: 2,
                right: 3,
                bottom: 4,
            },
            anchor: PopupSide::BottomLeft,
            gravity: PopupSide::BottomRight,
            offset: (5, 6),
            adjust: 9,
            body: Some(Bounds {
                left: 7,
                top: 8,
                right: 190,
                bottom: 280,
            }),
        };
        assert_eq!(place(&done), wanted);
    }

    #[test]
    fn l_fr4_a_menu_of_no_window_opens_from_the_one_the_user_is_in() {
        let (mut tasks, number) = placed();
        let mut menu = window(2, (200, 300));
        menu.popup = Some(Box::default());
        let opened = |done: &[Do]| {
            done.iter().find_map(|one| match one {
                Do::Word(_, WindowWord::PopupOf(parent)) => Some(*parent),
                _ => None,
            })
        };
        let done = say(&mut tasks, Body::WindowUpdated(menu.clone()));
        assert_eq!(opened(&done), Some(number));
        // It stays that window's when another gets the keys.
        let other = open(&mut tasks, window(3, (640, 480)));
        let active = TaskRequest::ActiveWindow {
            task_id: Some(other),
        };
        asked(&mut tasks, vec![active]);
        let done = say(&mut tasks, Body::WindowUpdated(menu));
        assert_eq!(opened(&done), None);
        assert!(task(&done).task_id > OVERLAY_ID_BASE);
    }

    #[test]
    fn l_fr4_the_guests_are_told_of_every_monitor() {
        let screen = |id: &str, main| MonitorScreen {
            monitor: DesktopMonitor {
                id: id.into(),
                dpi: 144,
                main,
                work: (0, 0, 2560, 1380),
            },
            area: (0, 0, 2560, 1440),
            refresh_mhz: 165_000,
        };
        let told = told_monitors(&[screen("one", false), screen("two", true)], false);
        let one = &told.monitors[0];
        assert_eq!((one.scale_120, one.refresh_mhz), (180, 165_000));
        let bottom = |area: Option<control::Rect>| area.map(|area| (area.right, area.bottom));
        assert_eq!(bottom(one.area), Some((2560, 1440)));
        assert_eq!(bottom(one.work_area), Some((2560, 1380)));
        let main = |told: &Monitors| -> Vec<bool> {
            told.monitors.iter().map(|monitor| monitor.main).collect()
        };
        assert_eq!(main(&told), [false, true]);
        assert!(!told.host_places_popups);
        // A desktop that names no main monitor.
        let told = told_monitors(&[screen("one", false), screen("two", false)], true);
        assert_eq!(main(&told), [true, false]);
        assert!(told.host_places_popups);
    }

    #[test]
    fn l_fr4_a_dialog_belongs_to_its_window() {
        let owned = |done: &[Do]| -> Vec<(i32, Option<i32>)> {
            (done.iter())
                .filter_map(|done| match done {
                    Do::Word(number, WindowWord::OwnedBy(owner)) => Some((*number, *owner)),
                    _ => None,
                })
                .collect()
        };
        let dialog = |id: i32, app: &str, parent_id: i32| {
            let mut dialog = window(id, (300, 200));
            dialog.window.as_mut().unwrap().package_name = app.into();
            dialog.parent_id = parent_id;
            Body::WindowUpdated(dialog)
        };
        let mut tasks = started();
        let number = open(&mut tasks, window(1, (640, 480)));

        // The file chooser is a program of its own, and its window a dialog of the app's.
        let done = say(&mut tasks, dialog(2, "portal", 1));
        let chooser = task(&done);
        assert_eq!(chooser.package_name, "dsl.ubuntu.org.gnome.TextEditor");
        assert!(chooser.below_title_bar && chooser.overlay.is_none());
        let chooser = chooser.task_id;
        assert_eq!(owned(&done), [(chooser, Some(number))]);
        assert!(owned(&say(&mut tasks, dialog(2, "portal", 1))).is_empty());
        let done = say(&mut tasks, dialog(2, "portal", 0));
        assert_eq!(owned(&done), [(chooser, None)]);

        // A window of another app that becomes its dialog later moves to its program.
        let done = say(&mut tasks, dialog(3, "other", 0));
        let (alone, other) = (task(&done).task_id, &task(&done).package_name);
        assert_eq!(other, "dsl.ubuntu.other");
        let done = say(&mut tasks, dialog(3, "other", 1));
        assert_eq!(done[1], Do::Ended(alone as u32));
        let moved = task(&done);
        assert_eq!(moved.package_name, "dsl.ubuntu.org.gnome.TextEditor");
        assert_eq!(owned(&done), [(moved.task_id, Some(number))]);

        // Its own dialog, and one of a window that is not there, stand alone.
        for parent in [4, 99] {
            assert!(owned(&say(&mut tasks, dialog(4, "other", parent))).is_empty());
        }
    }

    #[test]
    fn l_fr4_a_pointer_is_where_the_app_drew_what_is_under_it() {
        let mut tasks = started();
        let number = open(&mut tasks, window(7, (640, 480)));
        let (down, mouse) = (PointerAction::Down, PointerTool::Mouse);
        let at = PointerEvent::new(number, down, mouse, (12.0, 40.0));
        let done = tasks.input(InputEvent::Pointer(at));
        let [Do::Tell(GUEST_ID, Body::Pointer(told))] = &done[..] else {
            panic!("{done:?}");
        };
        assert_eq!((told.task_id, told.x, told.y), (7, 12.0, 8.0));
    }

    #[test]
    fn l_fr5_a_word_is_converted_again_by_deleting_it_and_composing_it() {
        let mut tasks = started();
        let number = open(&mut tasks, window(7, (640, 480)));
        let editor = control::ImeEditor {
            task_id: 7,
            kind: control::ImeInputKind::Text as i32,
            text: "say hanja".into(),
            text_start: 100,
            selection_start: 109,
            selection_end: 109,
            ..Default::default()
        };
        say(&mut tasks, Body::ImeEditor(editor));
        let done = tasks.input(InputEvent::Ime(ImeEvent::SetComposingRegion {
            task_id: number,
            start: 104,
            end: 109,
        }));
        let compose = Body::ImeComposition(control::ImeComposition {
            task_id: 7,
            text: "hanja".into(),
            cursor: 5,
        });
        assert_eq!(
            done,
            [
                Do::Tell(GUEST_ID, delete(7, 5, 0)),
                Do::Tell(GUEST_ID, compose)
            ]
        );
    }

    #[test]
    fn l_fr5_a_layout_is_said_once_to_every_guest_and_to_those_that_come() {
        let mut tasks = started();
        let layout = SeatLayout {
            repeat_rate: 30,
            ..Default::default()
        };
        let chosen = |task_id| {
            InputEvent::Seat(SeatInput::Layout {
                task_id,
                layout: layout.clone(),
            })
        };
        assert_eq!(tasks.input(chosen(1)).len(), 1);
        assert!(tasks.input(chosen(2)).is_empty());
        let told = tasks.guest_up(9, "mint", Instant::now());
        assert!(matches!(&told[..], [Do::Tell(9, Body::KeyboardLayout(_))]));
    }

    #[test]
    fn l_fr4_what_makes_no_window_is_left_out() {
        let mut tasks = started();
        for size in [(0, 480), (-5, 10), (640, 100_000)] {
            assert!(say(&mut tasks, Body::WindowUpdated(window(1, size))).is_empty());
        }
        let unknown = Asked {
            window_id: 99,
            call: Some(Call::Move(true)),
        };
        assert!(say(&mut tasks, Body::WindowCall(unknown)).is_empty());
        assert!(!is_app("dsl.ubuntu."));
        assert!(!is_app(r"dsl.ubuntu.a\..\b"));
        assert!(is_app("dsl.ubuntu.3d_viewer"));
    }
}
