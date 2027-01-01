//! The clipboard, the primary selection and drags of a guest whose apps are desktop apps: whatever
//! formats one side has, the other is offered under the same names, and the content goes over when
//! somebody pastes, in pieces.
//!
//! A subsystem hears what the desktop's other programs offer ([`State::hear_offers`]) and gives
//! what its guests' apps do ([`State::give`]). From then on this has the clipboard, and not the
//! text and pictures of a guest that shows its apps as tasks (`data.linux.rs`). An offer of this
//! process's own that comes back from the desktop is known by a format only it has.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

use dsx_files::folder_stream::Unpacker;

use wayland_client::protocol::{
    wl_data_device,
    wl_data_device_manager::DndAction,
    wl_data_offer::WlDataOffer,
    wl_data_source::{self, WlDataSource},
};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
    zwp_primary_selection_offer_v1::{self, ZwpPrimarySelectionOfferV1},
    zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1},
};

use super::data::{pipe, OfferTypes};
use super::dropped_files::{paths, URI_LIST};
use super::looks::Picture;
use super::{desktop_names, drag_files, task_of, Event, State, Wake};
pub use crate::drag::DropAction;
use crate::program_names::names;
use crate::window_words::PointerImage;

/// The longest list of files that is read.
const LONGEST_LIST: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OfferKind {
    Clipboard,
    /// What the user selected last, which the middle button pastes.
    Primary,
    Drag,
}

/// What a subsystem hears of the desktop's offers.
#[derive(Debug, Clone, PartialEq)]
pub enum OfferEvent {
    /// Another program holds this as `kind` now, or, with no formats, none does. The files are
    /// those its list names, when it has one.
    Held {
        kind: OfferKind,
        formats: Vec<String>,
        files: Vec<PathBuf>,
    },
    /// A drag is over the window of `task_id`, `at` in the window's pixels. `ours` is one a guest
    /// began ([`State::give`]).
    DragOver {
        task_id: i32,
        at: (f64, f64),
        ours: bool,
    },
    /// It is over none any more.
    DragLeft,
    /// It was let go where it was last. The subsystem says what came of it
    /// ([`State::finish_drag`]).
    DragDropped,
    /// What the program did that a guest's own drag was dropped on.
    DragDone(DropAction),
}

/// A part of what a guest offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfferPart {
    /// All of it, in this format.
    Format(String),
    /// One of its files.
    File(u32),
}

/// Reads a part of an offer, on a thread that may wait for the guest; `None` once the guest offers
/// something else.
pub type OfferReader = dyn Fn(OfferPart) -> Option<Box<dyn Read + Send>> + Send + Sync;

/// A file an app of a guest offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFile {
    pub name: String,
    /// Where it is on the host, when it is one of the host's own. Any other is copied.
    pub at: Option<PathBuf>,
    /// It is a folder, whose content is read as a stream ([`dsx_files::folder_stream`]).
    pub is_folder: bool,
}

/// What an app of a guest offers.
pub struct GuestOffer {
    /// Its number, never that of another offer of this process.
    pub number: u32,
    pub formats: Vec<String>,
    /// The files, for an offer with a list of them.
    pub files: Vec<GuestFile>,
    /// What shows beside the pointer while it is dragged.
    pub icon: Option<PointerImage>,
    pub read: Box<OfferReader>,
}

/// What a source of this process's offers.
struct Given {
    kind: OfferKind,
    offer: GuestOffer,
    /// Where the files are on the host, once a program asked for them.
    files: Mutex<Vec<PathBuf>>,
}

#[derive(Clone)]
enum HostOffer {
    Data(WlDataOffer),
    Primary(ZwpPrimarySelectionOfferV1),
}

impl HostOffer {
    fn receive(&self, format: &str, into: &OwnedFd) {
        match self {
            HostOffer::Data(offer) => offer.receive(format.to_owned(), into.as_fd()),
            HostOffer::Primary(offer) => offer.receive(format.to_owned(), into.as_fd()),
        }
    }

    fn destroy(&self) {
        match self {
            HostOffer::Data(offer) => offer.destroy(),
            HostOffer::Primary(offer) => offer.destroy(),
        }
    }
}

/// A drag over this process's windows.
struct Over {
    offer: Option<WlDataOffer>,
    formats: Vec<String>,
    ours: bool,
    serial: u32,
    /// The window it is over, and the place on that window's surface.
    task_id: Option<i32>,
    at: (f64, f64),
    /// The subsystem may be told of it: its files are known.
    ready: bool,
    /// The subsystem knows it is over a window.
    told: bool,
    dropped: bool,
}

/// The files of an offer of the desktop's, whose list was read.
#[derive(Debug, Clone)]
pub struct Listed {
    kind: OfferKind,
    /// Which offer it is.
    turn: u32,
    formats: Vec<String>,
    files: Vec<PathBuf>,
}

/// The offers, of a guest whose apps are desktop apps.
pub(crate) struct Offers {
    primaries: Option<ZwpPrimarySelectionDeviceManagerV1>,
    primary: Option<ZwpPrimarySelectionDeviceV1>,
    /// Who hears of the desktop's offers, and what wakes its loop for them.
    hearer: Option<(mpsc::Sender<OfferEvent>, Arc<dyn Wake>)>,
    /// The format that marks this process's own offers.
    mark: String,
    /// What the desktop holds, by kind.
    held: HashMap<OfferKind, HostOffer>,
    turns: u32,
    turn: HashMap<OfferKind, u32>,
    source: Option<WlDataSource>,
    primary_source: Option<ZwpPrimarySelectionSourceV1>,
    /// The drag an app began, and what shows of it.
    drag: Option<(WlDataSource, Option<Picture>)>,
    /// What a drop of it would do, as the desktop last said.
    drag_does: DropAction,
    over: Option<Over>,
}

impl Offers {
    pub(crate) fn new(primaries: Option<ZwpPrimarySelectionDeviceManagerV1>) -> Offers {
        Offers {
            primaries,
            primary: None,
            hearer: None,
            mark: format!(
                "application/x-{}-offer-{}",
                desktop_names().namespace,
                std::process::id()
            ),
            held: HashMap::new(),
            turns: 0,
            turn: HashMap::new(),
            source: None,
            primary_source: None,
            drag: None,
            drag_does: DropAction::None,
            over: None,
        }
    }

    fn tell(&self, event: OfferEvent) {
        if let Some((hearer, bell)) = &self.hearer {
            if hearer.send(event).is_ok() {
                bell.wake();
            }
        }
    }
}

/// How the desktop counts what an app answers.
fn desktop_action(action: DropAction) -> DndAction {
    match action {
        DropAction::Move => DndAction::Move,
        DropAction::Copy | DropAction::Ask => DndAction::Copy,
        DropAction::None => DndAction::empty(),
    }
}

/// The formats of an offer, which came one by one.
fn formats_of(offer: Option<&OfferTypes>) -> Vec<String> {
    offer
        .and_then(|types| Some(types.lock().ok()?.clone()))
        .unwrap_or_default()
}

/// Where the files a guest gives are on the host. One that is the host's own is where it is, and any
/// other is copied to `root` first. All of them, or none.
fn bring(offer: &GuestOffer, root: &Path) -> io::Result<Vec<PathBuf>> {
    let own: Option<Vec<PathBuf>> = offer.files.iter().map(|file| file.at.clone()).collect();
    if let Some(own) = own {
        return Ok(own);
    }
    let folder = drag_files::drag_folder(root, offer.number)?;
    let copied = (offer.files.iter().enumerate())
        .map(|(at, file)| {
            if let Some(own) = &file.at {
                return Ok(own.clone());
            }
            let mut reader = (offer.read)(OfferPart::File(at as u32))
                .ok_or_else(|| io::Error::other("it is not offered any more"))?;
            let place = drag_files::unique_path(&folder, &drag_files::file_name(&file.name));
            if file.is_folder {
                let mut into = Unpacker::new(&place)?;
                io::copy(&mut reader, &mut into)?;
                into.finish()?;
            } else {
                io::copy(&mut reader, &mut File::create(&place)?)?;
            }
            Ok(place)
        })
        .collect::<io::Result<Vec<PathBuf>>>();
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    copied
}

impl Given {
    /// Writes the offer in `format` for a program that pastes. A program that stops reading, or a
    /// guest that ends, ends it.
    fn write(&self, format: &str, into: OwnedFd) {
        let mut into = File::from(into);
        if format != URI_LIST || self.offer.files.is_empty() {
            if let Some(mut reader) = (self.offer.read)(OfferPart::Format(format.to_owned())) {
                let _ = io::copy(&mut reader, &mut into);
            }
            return;
        }
        // A program asks more than once; the files are copied once.
        let mut copied = (self.files.lock()).unwrap_or_else(|broken| broken.into_inner());
        if copied.is_empty() || copied.iter().any(|file| !file.exists()) {
            let root = drag_files::drags_root(desktop_names().namespace);
            match bring(&self.offer, &root) {
                Ok(files) => *copied = files,
                Err(error) => {
                    names().log(&format!("an app's files do not come: {error}"));
                    return;
                }
            }
        }
        let _ = into.write_all(drag_files::uri_list(&copied).as_bytes());
    }
}

impl State {
    /// Has `hearer` hear of the desktop's offers, before the loop first waits: each wakes it as the
    /// other events do. A guest whose apps are desktop apps has no other way to the clipboard.
    pub fn hear_offers(&mut self, hearer: mpsc::Sender<OfferEvent>) {
        if let Some(offers) = &mut self.offers {
            offers.hearer = Some((hearer, Arc::clone(&self.events.waker)));
        }
    }

    /// The seat is there: its primary selection.
    pub(crate) fn offers_seat(&mut self) {
        let Some(seat) = &self.seat else { return };
        if let Some(offers) = &mut self.offers {
            offers.primary =
                (offers.primaries.as_ref()).map(|manager| manager.get_device(seat, &self.qh, ()));
        }
    }

    /// The window the user pressed in last, and still presses in or not: the one a drag an app
    /// begins now is from.
    pub fn pressed_in(&self) -> Option<i32> {
        self.seat_state.pressed.map(|(task_id, _)| task_id)
    }

    /// Whether an app of a guest drags something now.
    pub(crate) fn app_drags(&self) -> bool {
        (self.offers.as_ref()).is_some_and(|offers| offers.drag.is_some())
    }

    /// An app of a guest offers this from now on: it is the desktop's clipboard, its primary
    /// selection, or a drag from the press the user began it with.
    pub fn give(&mut self, kind: OfferKind, offer: GuestOffer) {
        let Some(offers) = &mut self.offers else {
            return;
        };
        let formats: Vec<String> = (offer.formats.iter().cloned())
            .chain([offers.mark.clone()])
            .collect();
        let given = Arc::new(Given {
            kind,
            offer,
            files: Mutex::default(),
        });
        if kind == OfferKind::Primary {
            let (Some(manager), Some(device)) = (&offers.primaries, &offers.primary) else {
                return;
            };
            let source = manager.create_source(&self.qh, given);
            formats.into_iter().for_each(|format| source.offer(format));
            device.set_selection(Some(&source), self.serial);
            if let Some(old) = offers.primary_source.replace(source) {
                old.destroy();
            }
            return;
        }
        let (Some(manager), Some(device)) = (&self.data_manager, &self.data_device) else {
            return;
        };
        let source = manager.create_data_source(&self.qh, Arc::clone(&given));
        formats.into_iter().for_each(|format| source.offer(format));
        if kind == OfferKind::Clipboard {
            device.set_selection(Some(&source), self.serial);
            if let Some(old) = offers.source.replace(source) {
                old.destroy();
            }
            return;
        }
        let device = device.clone();
        let from = (self.seat_state.pressed)
            .and_then(|(task_id, serial)| Some((self.windows.get(&task_id)?, serial)));
        let Some((window, serial)) = from else {
            source.destroy();
            return;
        };
        if source.version() >= wl_data_source::REQ_SET_ACTIONS_SINCE {
            source.set_actions(DndAction::Copy | DndAction::Move);
        }
        let origin = window.target().clone();
        let icon = (given.offer.icon.as_ref())
            .and_then(|image| self.picture(None, image, &window.model).ok());
        let shown = icon.as_ref().map(|(picture, _)| &picture.surface);
        device.start_drag(Some(&source), &origin, shown, serial);
        // The pointer is on the pixel of the picture that points.
        if let Some((picture, (left, top))) = &icon {
            picture.shift((-left, -top));
        }
        self.end_app_drag();
        if let Some(offers) = &mut self.offers {
            offers.drag = Some((source, icon.map(|(picture, _)| picture)));
            offers.drag_does = DropAction::None;
        }
    }

    /// The app of a guest that offered `kind` last takes it back, or its guest ended.
    pub fn take_back(&mut self, kind: OfferKind) {
        let Some(offers) = &mut self.offers else {
            return;
        };
        match kind {
            OfferKind::Clipboard => {
                if let (Some(source), Some(device)) = (offers.source.take(), &self.data_device) {
                    device.set_selection(None, self.serial);
                    source.destroy();
                }
            }
            OfferKind::Primary => {
                if let (Some(source), Some(device)) =
                    (offers.primary_source.take(), &offers.primary)
                {
                    device.set_selection(None, self.serial);
                    source.destroy();
                }
            }
            OfferKind::Drag => self.end_app_drag(),
        }
    }

    /// A drag an app began is over. Destroying its source ends one that goes on.
    fn end_app_drag(&mut self) {
        let Some((source, icon)) = self.offers.as_mut().and_then(|offers| offers.drag.take())
        else {
            return;
        };
        source.destroy();
        if let Some(icon) = icon {
            icon.destroy();
        }
        // The app kept its press while it dragged, and the button came up elsewhere.
        if let Some((task_id, _)) = self.seat_state.pressed {
            if self.seat_state.pointer_focus != Some(task_id) {
                self.press_taken(task_id);
            }
        }
    }

    /// Reads what another program holds as `kind`, in `format`.
    pub fn read_held(&self, kind: OfferKind, format: &str) -> io::Result<File> {
        let offer = (self.offers.as_ref())
            .and_then(|offers| offers.held.get(&kind))
            .ok_or_else(|| io::Error::other("it is not held any more"))?;
        let (from, into) = pipe().ok_or_else(io::Error::last_os_error)?;
        offer.receive(format, &into);
        Ok(File::from(from))
    }

    /// What a drop of the drag over the windows would do where it is now.
    pub fn accept_drag(&mut self, action: DropAction) {
        let over = self.offers.as_ref().and_then(|offers| offers.over.as_ref());
        let Some(over) = over.filter(|over| !over.dropped) else {
            return;
        };
        let Some(offer) = &over.offer else { return };
        let action = desktop_action(action);
        let format = over.formats.first().filter(|_| !action.is_empty());
        offer.accept(over.serial, format.cloned());
        if offer.version() >= 3 {
            offer.set_actions(action, action);
        }
    }

    /// The app a drag was dropped on is done with it, and did this.
    pub fn finish_drag(&mut self, action: DropAction) {
        let over = self.offers.as_ref().and_then(|offers| offers.over.as_ref());
        let Some(over) = over else { return };
        if let Some(offer) = &over.offer {
            let does = !desktop_action(action).is_empty();
            if over.dropped && does && offer.version() >= 3 {
                offer.finish();
            }
        }
        self.drag_over();
    }

    /// The drag over the windows is done with.
    fn drag_over(&mut self) {
        let Some(over) = self.offers.as_mut().and_then(|offers| offers.over.take()) else {
            return;
        };
        if over.ours {
            if let Some(offer) = over.offer {
                offer.destroy();
            }
        } else {
            // The desktop's own offer goes with what it held.
            self.host_offers(OfferKind::Drag, None);
        }
    }

    /// Something of the desktop's own is held as `kind` now, or nothing.
    fn host_offers(&mut self, kind: OfferKind, offer: Option<(HostOffer, Vec<String>)>) {
        let Some(offers) = &mut self.offers else {
            return;
        };
        offers.turns = offers.turns.wrapping_add(1);
        let turn = offers.turns;
        offers.turn.insert(kind, turn);
        let Some((offer, formats)) = offer else {
            if let Some(old) = offers.held.remove(&kind) {
                old.destroy();
            }
            // What a guest holds is not the desktop's to take away here: its source says so.
            let guests = match kind {
                OfferKind::Clipboard => offers.source.is_some(),
                OfferKind::Primary => offers.primary_source.is_some(),
                OfferKind::Drag => false,
            };
            if !guests {
                offers.tell(OfferEvent::Held {
                    kind,
                    formats: Vec::new(),
                    files: Vec::new(),
                });
            }
            return;
        };
        let has_files = formats.iter().any(|format| format == URI_LIST);
        let list = has_files.then(pipe).flatten();
        if let Some((_, into)) = &list {
            offer.receive(URI_LIST, into);
        }
        if let Some(old) = offers.held.insert(kind, offer) {
            old.destroy();
        }
        let listed = move |files| Listed {
            kind,
            turn,
            formats,
            files,
        };
        let Some((from, _)) = list else {
            self.files_listed(listed(Vec::new()));
            return;
        };
        // The subsystem is told of the files when their names are known.
        let events = self.events.clone();
        std::thread::spawn(move || {
            let mut list = String::new();
            let read = File::from(from)
                .take(LONGEST_LIST)
                .read_to_string(&mut list);
            let files = read.map(|_| paths(&list)).unwrap_or_default();
            events.send(Event::FilesListed(listed(files)));
        });
    }

    /// The files of an offer are known. One that is not held any more is left.
    pub(crate) fn files_listed(&mut self, listed: Listed) {
        let Some(offers) = &mut self.offers else {
            return;
        };
        if offers.turn.get(&listed.kind) != Some(&listed.turn) {
            return;
        }
        let Listed {
            kind,
            formats,
            files,
            ..
        } = listed;
        offers.tell(OfferEvent::Held {
            kind,
            formats,
            files,
        });
        if kind == OfferKind::Drag {
            if let Some(over) = &mut offers.over {
                over.ready = true;
                let dropped = over.dropped;
                self.drag_told();
                if dropped {
                    self.drop_told();
                }
            }
        }
    }

    /// Tells the subsystem where the drag is now.
    fn drag_told(&mut self) {
        let over = self.offers.as_ref().and_then(|offers| offers.over.as_ref());
        let Some(over) = over.filter(|over| over.ready) else {
            return;
        };
        let place = over.task_id.and_then(|task_id| {
            let window = self.windows.get(&task_id)?;
            let (left, top) = self.surface_offset(task_id, window.target());
            let at = (over.at.0 + left, over.at.1 + top);
            Some((task_id, window.model.point_to_pixels(at)))
        });
        let ours = over.ours;
        let Some(offers) = &mut self.offers else {
            return;
        };
        let was = match &mut offers.over {
            Some(over) => std::mem::replace(&mut over.told, place.is_some()),
            None => false,
        };
        match place {
            Some((task_id, at)) => offers.tell(OfferEvent::DragOver { task_id, at, ours }),
            None if was => offers.tell(OfferEvent::DragLeft),
            None => {}
        }
    }

    /// Tells the subsystem the drag was let go, or ends one that is over no window.
    fn drop_told(&mut self) {
        let Some(offers) = &self.offers else { return };
        match &offers.over {
            Some(over) if over.told => offers.tell(OfferEvent::DragDropped),
            Some(over) if over.ready || over.task_id.is_none() => self.drag_over(),
            // The files are not named yet; the drop is told with them.
            _ => {}
        }
    }

    /// What the desktop's clipboard and drags do, for the offers.
    pub(crate) fn offers_event(&mut self, event: wl_data_device::Event) {
        use wl_data_device::Event;
        let Some(offers) = &mut self.offers else {
            return;
        };
        match event {
            Event::Selection { id } => {
                let offer = id.map(|id| (formats_of(id.data()), id));
                match offer {
                    Some((formats, id)) if formats.contains(&offers.mark) => id.destroy(),
                    Some((formats, id)) => {
                        self.host_offers(OfferKind::Clipboard, Some((HostOffer::Data(id), formats)))
                    }
                    None => self.host_offers(OfferKind::Clipboard, None),
                }
            }
            Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                let formats = formats_of(id.as_ref().and_then(|id| id.data()));
                let ours = formats.contains(&offers.mark);
                let mark = offers.mark.clone();
                // The title bar takes no drops.
                let task_id =
                    task_of(&surface).filter(|task_id| !self.is_caption(*task_id, &surface));
                if let Some(offers) = &mut self.offers {
                    offers.over = Some(Over {
                        offer: id.clone(),
                        formats: formats.clone(),
                        ours,
                        serial,
                        task_id,
                        at: (x, y),
                        ready: ours,
                        told: false,
                        dropped: false,
                    });
                }
                match id {
                    Some(id) if !ours => {
                        self.host_offers(OfferKind::Drag, Some((HostOffer::Data(id), formats)));
                    }
                    Some(id) => {
                        // Its own guest carries out what is dropped, and says no more of it.
                        id.accept(serial, Some(mark));
                        if id.version() >= 3 {
                            id.set_actions(DndAction::Copy | DndAction::Move, DndAction::Copy);
                        }
                        self.drag_told();
                    }
                    None => {}
                }
            }
            Event::Motion { x, y, .. } => {
                if let Some(over) = &mut offers.over {
                    over.at = (x, y);
                }
                self.drag_told();
            }
            Event::Leave => {
                // After a drop the guest still reads what it was given.
                if let Some(over) = offers.over.as_mut().filter(|over| !over.dropped) {
                    over.task_id = None;
                    self.drag_told();
                    self.drag_over();
                }
            }
            Event::Drop => {
                if let Some(over) = &mut offers.over {
                    over.dropped = true;
                }
                self.drop_told();
            }
            _ => {}
        }
    }

    /// The drag an app began ended: the program it was dropped on did this, or nobody took it.
    fn app_drag_ended(&mut self, source: &WlDataSource, dropped: bool) {
        let Some(offers) = &self.offers else { return };
        if offers.drag.as_ref().is_none_or(|(drag, _)| drag != source) {
            return;
        }
        offers.tell(OfferEvent::DragDone(if dropped {
            offers.drag_does
        } else {
            DropAction::None
        }));
        self.end_app_drag();
    }

    /// A program of the desktop reads `format` of what a guest offers.
    fn desktop_reads(&self, given: &Arc<Given>, format: String, into: OwnedFd) {
        if (self.offers.as_ref()).is_some_and(|offers| offers.mark == format) {
            return;
        }
        let given = Arc::clone(given);
        std::thread::spawn(move || given.write(&format, into));
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zwp_primary_selection_device_v1::Event::Selection { id } = event else {
            return;
        };
        let Some(offers) = &state.offers else { return };
        match id.map(|id| (formats_of(id.data()), id)) {
            Some((formats, id)) if formats.contains(&offers.mark) => id.destroy(),
            Some((formats, id)) => {
                let offer = Some((HostOffer::Primary(id), formats));
                state.host_offers(OfferKind::Primary, offer)
            }
            None => state.host_offers(OfferKind::Primary, None),
        }
    }

    event_created_child!(State, ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE =>
            (ZwpPrimarySelectionOfferV1, OfferTypes::default()),
    ]);
}

impl Dispatch<ZwpPrimarySelectionOfferV1, OfferTypes> for State {
    fn event(
        _: &mut Self,
        _: &ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        types: &OfferTypes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let (zwp_primary_selection_offer_v1::Event::Offer { mime_type }, Ok(mut types)) =
            (event, types.lock())
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<WlDataSource, Arc<Given>> for State {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        given: &Arc<Given>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_data_source::Event;
        let is_drag = given.kind == OfferKind::Drag;
        match event {
            Event::Send { mime_type, fd } => state.desktop_reads(given, mime_type, fd),
            Event::Cancelled if is_drag => state.app_drag_ended(source, false),
            Event::DndFinished => state.app_drag_ended(source, true),
            Event::Cancelled => {
                let offers = state.offers.as_mut();
                if let Some(offers) = offers.filter(|it| it.source.as_ref() == Some(source)) {
                    offers.source = None;
                    // Another program holds it; what, the desktop says when a window has the
                    // keyboard.
                    offers.tell(OfferEvent::Held {
                        kind: OfferKind::Clipboard,
                        formats: Vec::new(),
                        files: Vec::new(),
                    });
                }
                source.destroy();
            }
            Event::Action {
                dnd_action: WEnum::Value(action),
            } if is_drag => {
                if let Some(offers) = &mut state.offers {
                    offers.drag_does = if action.contains(DndAction::Move) {
                        DropAction::Move
                    } else if action.contains(DndAction::Copy) {
                        DropAction::Copy
                    } else {
                        DropAction::None
                    };
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, Arc<Given>> for State {
    fn event(
        state: &mut Self,
        source: &ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        given: &Arc<Given>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_primary_selection_source_v1::Event;
        match event {
            Event::Send { mime_type, fd } => state.desktop_reads(given, mime_type, fd),
            Event::Cancelled => {
                let offers = state.offers.as_mut();
                if let Some(offers) = offers.filter(|it| it.primary_source.as_ref() == Some(source))
                {
                    offers.primary_source = None;
                    offers.tell(OfferEvent::Held {
                        kind: OfferKind::Primary,
                        formats: Vec::new(),
                        files: Vec::new(),
                    });
                }
                source.destroy();
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore ZwpPrimarySelectionDeviceManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    /// What a program reads that pastes `format` of an offer whose parts `read` gives.
    fn pasted(
        format: &str,
        read: impl Fn(OfferPart) -> Option<Box<dyn Read + Send>> + Send + Sync + 'static,
    ) -> String {
        let given = Given {
            kind: OfferKind::Clipboard,
            offer: GuestOffer {
                number: std::process::id(),
                formats: vec![format.to_owned()],
                files: Vec::new(),
                icon: None,
                read: Box::new(read),
            },
            files: Mutex::default(),
        };
        let (from, into) = pipe().unwrap();
        given.write(format, into);
        let mut got = String::new();
        File::from(from).read_to_string(&mut got).unwrap();
        got
    }

    #[test]
    fn lfr5_any_format_of_an_app_is_pasted_as_the_app_gives_it() {
        let html = pasted("text/html", |part| {
            assert_eq!(part, OfferPart::Format("text/html".to_owned()));
            Some(Box::new(&b"<b>bold</b>"[..]))
        });
        assert_eq!(html, "<b>bold</b>");
        // The app offers something else by now.
        assert_eq!(pasted("text/html", |_| None), "");
    }

    #[test]
    fn l_fr5_a_file_of_the_hosts_is_named_where_it_is_and_any_other_is_copied() {
        let root = std::env::temp_dir().join(format!("dsx-bring-{}", std::process::id()));
        let from = root.join("from");
        std::fs::create_dir_all(from.join("inside")).unwrap();
        std::fs::write(from.join("inside/note"), "note").unwrap();
        let file = |name: &str, at: Option<&str>, is_folder| GuestFile {
            name: name.to_owned(),
            at: at.map(PathBuf::from),
            is_folder,
        };
        let folder = from.clone();
        let mut offer = GuestOffer {
            number: 3,
            formats: vec![URI_LIST.to_owned()],
            files: vec![file("a.txt", Some("/media/usb/a.txt"), false)],
            icon: None,
            read: Box::new(move |part| match part {
                OfferPart::File(1) => Some(Box::new(&b"own"[..])),
                OfferPart::File(2) => Some(Box::new(
                    dsx_files::folder_stream::Packer::new(&folder).unwrap(),
                )),
                other => panic!("{other:?} was read"),
            }),
        };
        let copies = root.join("copies");
        let there = PathBuf::from("/media/usb/a.txt");
        assert_eq!(
            bring(&offer, &copies).unwrap(),
            std::slice::from_ref(&there)
        );
        assert!(!copies.exists(), "nothing is copied");
        offer.files.push(file("b.txt", None, false));
        offer.files.push(file("folder", None, true));
        let brought = bring(&offer, &copies).unwrap();
        assert_eq!(brought[0], there);
        assert_eq!(std::fs::read(&brought[1]).unwrap(), b"own");
        assert_eq!(brought[2].file_name().unwrap(), "folder");
        let note = std::fs::read(brought[2].join("inside/note"));
        assert_eq!(note.unwrap(), b"note");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lfr5_a_drop_that_asks_is_a_copy_to_the_desktop() {
        assert_eq!(desktop_action(DropAction::Ask), DndAction::Copy);
        assert_eq!(desktop_action(DropAction::Move), DndAction::Move);
        assert!(desktop_action(DropAction::None).is_empty());
    }
}
