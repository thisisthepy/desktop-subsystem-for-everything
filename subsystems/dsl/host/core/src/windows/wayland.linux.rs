//! The windows of the distributions' apps on a Linux host: each is a window of the host's own
//! Wayland desktop, and its app's buffers go there as they are.
//!
//! The windows, their title bars, the seat and the desktop's side of the clipboard and of drags
//! are the shared window code's ([`dsx_window::compositor::wayland`]). Here is what the guests
//! say and hear of them: their windows ([`super::tasks`]), who holds what may be pasted
//! ([`super::clips`]) and where a drag is ([`super::drag`]). One thread does it all, woken by the
//! desktop or by a guest.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{
    clip_read::What, drag_step::Step, BufferFormat, BufferFormats, BufferReleased, ClipKind,
    ClipOffer, ClipRead, DragAction, DragStep, WindowFrame, WindowImage,
};
use dsx_window::app_windows::AppWindows;
use dsx_window::compositor::frame_stall::Stall;
use dsx_window::compositor::manager_looks::earliest;
use dsx_window::compositor::resize_queue::{DrawnFrames, ResizeQueue};
use dsx_window::compositor::task_frames::{GpuFrame, GpuImage, GpuPlane};
use dsx_window::compositor::wayland::offers::{
    DropAction, GuestFile, GuestOffer, OfferEvent, OfferKind, OfferPart,
};
use dsx_window::compositor::wayland::{
    self, Desktop, DesktopNames, DesktopSetup, Events, Output, OutputRecords, Wake,
};
use dsx_window::compositor::window_manager::{Focus, ManagerEvent};
use dsx_window::input::{CaptureInput, InputEvent};
use dsx_window::program_names::{self, ProgramNames};
use dsx_window::tasks::{PinShortcutRequest, TaskRequest};
use dsx_window::wm::manager::{desktop, desktop_event, present_app, ForSide, WaylandManager};
use dsx_window::wm::own_windows::{OwnWindows, OwnWindowsPlatform, OwnWindowsSide};

use super::buffer_link::{BufferEvent, Shows};
use super::clips::{self, Clips, Gives, HostRead, Offer};
use super::drag::{Drag, Told};
use super::guests::{Guest, GuestEvent, Hears};
use super::paths::Paths;
use super::tasks::{self, App, Tasks, GUEST, KEY_MAPS};
use crate::integration::menu;

/// The program's names in the log.
const NAMES: ProgramNames = ProgramNames {
    class_prefix: "DSL",
    program: "dsl-hostd",
};

/// What the loop is woken with, besides what the desktop says.
pub enum Event {
    Guest(GuestEvent),
    Buffer(BufferEvent),
    /// A frame came that the window manager waits for.
    Look,
    /// The guests are gone.
    End,
}

/// Wakes the loop, from any thread.
struct Bell(File);

impl Bell {
    fn new() -> io::Result<Bell> {
        // SAFETY: makes a descriptor, which is nobody else's.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: made just now.
        Ok(Bell(File::from(unsafe { OwnedFd::from_raw_fd(raw) })))
    }

    /// Takes the rings so far. Before the events are taken, so none is left without a ring.
    fn heard(&self) {
        let _ = (&self.0).read(&mut [0u8; 8]);
    }
}

impl Wake for Bell {
    fn wake(&self) {
        let _ = (&self.0).write_all(&1u64.to_ne_bytes());
    }
}

/// The way into the loop, from any thread.
#[derive(Clone)]
pub struct Door {
    sender: Sender<Event>,
    bell: Arc<Bell>,
}

impl Door {
    pub fn send(&self, event: Event) {
        if self.sender.send(event).is_ok() {
            self.bell.wake();
        }
    }
}

impl Hears for Door {
    fn hear(&self, event: GuestEvent) {
        self.send(Event::Guest(event));
    }
}

impl Shows for Door {
    fn show(&self, event: BufferEvent) {
        self.send(Event::Buffer(event));
    }
}

/// The way in, and what comes through it.
pub fn door() -> io::Result<(Door, Receiver<Event>)> {
    let bell = Arc::new(Bell::new()?);
    let (sender, events) = channel();
    Ok((Door { sender, bell }, events))
}

/// The guests are told of the monitors themselves, so nothing of them is written down.
struct NoRecords;

impl OutputRecords for NoRecords {
    fn refresh(&mut self, _rates_mhz: Vec<i32>) -> Result<(), String> {
        Ok(())
    }

    fn outputs(&mut self, _outputs: Vec<Output>) -> Result<(), String> {
        Ok(())
    }
}

/// What the window manager asks of DSL: its requests go to the guests.
struct Side {
    requests: Sender<TaskRequest>,
    apps: HashMap<String, App>,
}

impl OwnWindowsSide<App, PinShortcutRequest> for Side {
    fn request(&mut self, request: TaskRequest) -> bool {
        self.requests.send(request).is_ok()
    }

    fn installed(&mut self, apps: &[App]) {
        self.apps = (apps.iter())
            .map(|app| (app.id.clone(), app.clone()))
            .collect();
    }

    fn app_changed(&mut self, app: &App) -> bool {
        self.apps.insert(app.id.clone(), app.clone()).as_ref() != Some(app)
    }

    fn pin_requested(&mut self, request: &PinShortcutRequest) -> Result<(), TaskRequest> {
        // An app's entry in the menu is its shortcut.
        Err(TaskRequest::AnswerPinShortcut {
            request_id: request.request_id,
            accepted: false,
        })
    }

    fn open_app_page(&mut self, _package: &str) -> Result<(), String> {
        Err("DSL has no page for an app".to_owned())
    }

    fn renderer_generation(&mut self) -> u64 {
        // The apps draw on the GPU themselves, and see its reset themselves.
        0
    }

    fn recover(&mut self, stall: &Stall, _packages: Vec<String>) {
        eprintln!("dsl-hostd: the apps' windows stopped: {stall:?}");
    }

    // Each window's focus goes to its guest with the window manager's requests.
    fn focus(&mut self, _focus: &Focus) {}
}

fn setup() -> DesktopSetup {
    DesktopSetup {
        names: DesktopNames {
            namespace: "dsl",
            // An app's entry in the menu is named as its windows are.
            app_id: |package| package.to_owned(),
            widget_app_id: "Thisisthepy.DSL.Widget",
            dialog_app_id: "Thisisthepy.DSL.SystemDialog",
            settings: "DSL Settings",
            model: &GUEST.display,
            key_maps: &KEY_MAPS,
            guest: GUEST.name,
            guest_model: &GUEST,
            open_widget_picker: |_| Err("Linux apps have no widgets".to_owned()),
        },
        language: menu::language(),
        outputs: Box::new(NoRecords),
    }
}

fn offer_kind(kind: ClipKind) -> Option<OfferKind> {
    match kind {
        ClipKind::Clipboard => Some(OfferKind::Clipboard),
        ClipKind::Primary => Some(OfferKind::Primary),
        ClipKind::Drag => Some(OfferKind::Drag),
        ClipKind::Unspecified => None,
    }
}

fn clip_kind(kind: OfferKind) -> ClipKind {
    match kind {
        OfferKind::Clipboard => ClipKind::Clipboard,
        OfferKind::Primary => ClipKind::Primary,
        OfferKind::Drag => ClipKind::Drag,
    }
}

/// What a drop does, as a guest numbers it.
fn drop_action(action: i32) -> DropAction {
    match DragAction::try_from(action).unwrap_or_default() {
        DragAction::Copy => DropAction::Copy,
        DragAction::Move => DropAction::Move,
        DragAction::Ask => DropAction::Ask,
        DragAction::None | DragAction::Unspecified => DropAction::None,
    }
}

fn drag_action(action: DropAction) -> DragAction {
    match action {
        DropAction::None => DragAction::None,
        DropAction::Copy => DragAction::Copy,
        DropAction::Move => DragAction::Move,
        DropAction::Ask => DragAction::Ask,
    }
}

/// An image of an app's as the desktop takes it: its first plane with it, and the others.
fn image_of(about: &WindowImage) -> Option<(GpuImage, Vec<GpuPlane>)> {
    let mut planes = about.planes.iter().map(|plane| GpuPlane {
        offset: plane.offset,
        stride: plane.stride,
    });
    let first = planes.next()?;
    let image = GpuImage {
        display_id: about.display_id,
        slot: about.image,
        width: about.width,
        height: about.height,
        stride: first.stride,
        offset: first.offset,
        fourcc: about.fourcc,
        modifier: about.modifier,
    };
    Some((image, planes.collect()))
}

fn frame_of(frame: &WindowFrame) -> GpuFrame {
    GpuFrame {
        slot: frame.image,
        width: frame.width,
        height: frame.height,
        damage: (frame.damage).map(|part| [part.left, part.top, part.right, part.bottom]),
    }
}

/// The mouse's own motion, which the desktop says in its units, in the pixels of a window of `dpi`.
fn captured_in_pixels(event: InputEvent, dpi: u32) -> InputEvent {
    match event {
        InputEvent::Capture(CaptureInput::Pointer(mut pointer)) => {
            let scale = dpi as f32 / GUEST.display.density_at_base_dpi as f32;
            pointer.dx *= scale;
            pointer.dy *= scale;
            InputEvent::Capture(CaptureInput::Pointer(pointer))
        }
        event => event,
    }
}

/// The desktop, and every guest's windows on it.
pub struct Screen {
    wm: WaylandManager<App, PinShortcutRequest>,
    bell: Arc<Bell>,
    events: Receiver<Event>,
    /// What the desktop says, of its windows and of what other programs offer.
    says: Receiver<wayland::Event>,
    offers: Receiver<OfferEvent>,
    /// What the window manager asks of the guests, and the sizes of a drag that wait for a frame.
    requests: Receiver<TaskRequest>,
    queue: ResizeQueue,
    drawn: DrawnFrames,
    tasks: Tasks,
    guests: HashMap<u32, Guest>,
    /// Shared with the threads on which the desktop's programs paste.
    clips: Arc<Mutex<Clips>>,
    paths: Paths,
    gives: Gives,
    /// The drag over the windows.
    drag: Option<Drag>,
    ended: bool,
}

impl Screen {
    /// Connects to the desktop the session names (`WAYLAND_DISPLAY`).
    pub fn connect(door: &Door, events: Receiver<Event>, paths: &Paths) -> Result<Screen, String> {
        program_names::set(NAMES);
        let (to_says, says) = channel();
        let bell = Arc::clone(&door.bell);
        let mut desktop = Desktop::connect(Events::new(to_says, bell.clone()), setup())?;
        if !desktop.state.takes_app_frames() {
            return Err("the Wayland desktop does not crop what a window shows".to_owned());
        }
        let (to_offers, offers) = channel();
        desktop.state.hear_offers(to_offers);
        let (to_requests, requests) = channel();
        let side = Side {
            requests: to_requests,
            apps: HashMap::new(),
        };
        let mut wm = WaylandManager::new(OwnWindowsPlatform::new(desktop, Box::new(side)));
        let drawn = DrawnFrames::new();
        let looks = door.clone();
        wm.watch_frames(drawn.clone(), move || looks.send(Event::Look));
        // There is no guest yet, and no settings of the windows but the window manager's own.
        wm.handle(ManagerEvent::Sync(Vec::new()));
        wm.handle(ManagerEvent::AppWindows(AppWindows::default()));
        Ok(Screen {
            wm,
            bell,
            events,
            says,
            offers,
            requests,
            queue: ResizeQueue::new(drawn.clone()),
            drawn,
            tasks: Tasks::default(),
            guests: HashMap::new(),
            clips: Arc::new(Mutex::new(Clips::reaching(paths.clone()))),
            paths: paths.clone(),
            gives: Gives::default(),
            drag: None,
            ended: false,
        })
    }

    /// Shows the guests' windows until the guests are gone or the desktop is.
    pub fn run(mut self) -> Result<(), String> {
        loop {
            while !self.ended && self.turn() {}
            if self.ended {
                self.wm.finish();
                return Ok(());
            }
            let now = Instant::now();
            let mut due = self.wm.next_wake();
            earliest(&mut due, self.desktop().next_due());
            let patience = self.queue.patience_left(now);
            earliest(&mut due, patience.map(|left| now + left));
            let wait = due.map(|due| due.saturating_duration_since(now));
            let bell = self.bell.0.as_raw_fd();
            // It sends what is still to go to the desktop first.
            self.desktop().wait(&[bell], wait)?;
            self.bell.heard();
            self.desktop().tick(Instant::now());
        }
    }

    /// Does what there is to do now. False when there was nothing.
    fn turn(&mut self) -> bool {
        let mut did = false;
        while let Ok(event) = self.events.try_recv() {
            did = true;
            self.event(event);
        }
        while let Ok(event) = self.says.try_recv() {
            did = true;
            if let Some(event) = desktop_event(&mut self.wm, event) {
                self.said_by_desktop(event);
            }
        }
        while let Ok(event) = self.offers.try_recv() {
            did = true;
            self.offered(event);
        }
        self.wm.after_wake();
        let opened = self.tasks.listed(&self.wm.windows());
        did |= !opened.is_empty();
        self.carry_out(opened);
        let now = Instant::now();
        let go = self.queue.step(self.requests.try_iter().collect(), now);
        did |= !go.is_empty();
        let done = self.tasks.requests(go, now);
        self.carry_out(done);
        did
    }

    fn desktop(&mut self) -> &mut Desktop {
        desktop(&mut self.wm)
    }

    fn clips(&self) -> MutexGuard<'_, Clips> {
        self.clips.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, guest: u32, body: Body) {
        if let Some(guest) = self.guests.get(&guest) {
            guest.tell(body);
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Guest(GuestEvent::Refused) => {}
            Event::Guest(GuestEvent::Up(guest)) => self.guest_up(guest),
            Event::Guest(GuestEvent::Said(guest, body)) => self.said(guest, body),
            Event::Guest(GuestEvent::Gone(guest)) => self.guest_gone(guest),
            Event::Buffer(event) => self.buffer(event),
            Event::Look => self.wm.handle(ManagerEvent::Look),
            Event::End => self.ended = true,
        }
    }

    fn guest_up(&mut self, guest: Guest) {
        let formats = (self.desktop().state.gpu_formats().iter())
            .map(|&(fourcc, modifier)| BufferFormat { fourcc, modifier })
            .collect();
        guest.tell(Body::BufferFormats(BufferFormats { formats }));
        let (id, distribution) = (guest.id, guest.distribution.clone());
        self.guests.insert(id, guest.clone());
        let done = self.tasks.guest_up(id, &distribution, Instant::now());
        self.carry_out(done);
        self.clips().guest_up(guest);
    }

    fn guest_gone(&mut self, guest: u32) {
        let done = self.tasks.guest_gone(guest);
        self.carry_out(done);
        self.guests.remove(&guest);
        self.gives.guest_gone(guest);
        let free = self.clips().guest_gone(guest);
        for kind in free.into_iter().filter_map(offer_kind) {
            self.desktop().state.take_back(kind);
        }
        if let Some(drag) = &mut self.drag {
            let told = drag.guest_gone(guest);
            self.drag_tells(told);
        }
    }

    fn said(&mut self, guest: u32, body: Body) {
        match body {
            Body::ClipOffer(offer) => self.guest_offers(guest, offer),
            Body::ClipRead(read) => self.guest_reads(guest, read),
            Body::ClipData(data) => self.clips().guest_gives(guest, data),
            Body::DragStep(DragStep { offer_id, step }) => self.guest_drags(guest, offer_id, step),
            body => match self.tasks.said(guest, body) {
                Some(done) => self.carry_out(done),
                None => {
                    eprintln!("dsl-hostd: a distribution said something that is not for a host")
                }
            },
        }
    }

    fn carry_out(&mut self, done: Vec<tasks::Do>) {
        for one in done {
            match one {
                tasks::Do::Change(change) => self.wm.handle(ManagerEvent::Task(Box::new(change))),
                tasks::Do::Word(task_id, word) => {
                    self.wm.handle(ManagerEvent::Word { task_id, word });
                }
                tasks::Do::Place(task_id, place) => {
                    self.desktop().state.place_popup(task_id, place);
                }
                tasks::Do::Tell(guest, body) => self.tell(guest, body),
                // Its frames come once its guest was told.
                tasks::Do::Opened(_) => {}
                tasks::Do::Ended(display) => self.desktop().state.drop_app_images(display),
            }
        }
    }

    fn buffer(&mut self, event: BufferEvent) {
        match event {
            BufferEvent::Image(about, memory) => {
                let is_shown = self.tasks.whose(about.display_id).is_some();
                let Some((image, others)) = image_of(&about).filter(|_| is_shown) else {
                    return;
                };
                let taken = self.desktop().state.add_app_image(image, &others, memory);
                if let Err(why) = taken {
                    eprintln!("dsl-hostd: a buffer of an app is not shown: {why}");
                }
            }
            BufferEvent::Memory(about, memory) => {
                let is_shown = self.tasks.whose(about.display_id).is_some();
                let Some((image, _)) = image_of(&about).filter(|_| is_shown) else {
                    return;
                };
                if let Err(why) = self.desktop().state.add_app_memory(image, memory) {
                    eprintln!("dsl-hostd: a picture of an app is not shown: {why}");
                }
            }
            BufferEvent::Gone { display, image } => {
                self.desktop().state.drop_app_image(display, image);
            }
            BufferEvent::Frame(frame) => {
                present_app(
                    &mut self.wm,
                    frame.display_id,
                    frame_of(&frame),
                    &self.drawn,
                );
            }
        }
    }

    fn said_by_desktop(&mut self, event: ForSide) {
        match event {
            ForSide::Input(input) => {
                let windows = self.wm.platform().windows();
                let dpi = OwnWindows::<App>::dpi(windows, input.task_id());
                let input = match dpi {
                    Some(dpi) => captured_in_pixels(input, dpi),
                    None => input,
                };
                let done = self.tasks.input(input);
                self.carry_out(done);
            }
            ForSide::Screens(screens) => {
                let done = self.tasks.monitors(tasks::told_monitors(&screens, true));
                self.carry_out(done);
            }
            ForSide::BufferReleased { display_id, slot } => {
                if let Some(guest) = self.tasks.whose(display_id) {
                    let released = BufferReleased {
                        display_id,
                        image: slot,
                    };
                    self.tell(guest, Body::BufferReleased(released));
                }
            }
            // What is copied and dragged comes in every format it has (`offered`).
            ForSide::HostClipboard(_) | ForSide::Dropped { .. } | ForSide::DragOut { .. } => {}
        }
    }

    /// What another program of the desktop holds, or drags over the windows.
    fn offered(&mut self, event: OfferEvent) {
        match event {
            OfferEvent::Held {
                kind,
                formats,
                files,
            } => {
                if kind == OfferKind::Drag {
                    self.drag = None;
                }
                self.clips().host_offers(clip_kind(kind), formats, files);
            }
            OfferEvent::DragOver {
                task_id,
                at: (x, y),
                ours,
            } => {
                let place = (self.tasks.place(task_id)).map(|(guest, id, band)| {
                    let below = y - f64::from(band);
                    (guest, id, (x as f32, below as f32))
                });
                let clips = Arc::clone(&self.clips);
                let clips = clips.lock().unwrap_or_else(PoisonError::into_inner);
                let holder = clips.holder(ClipKind::Drag).filter(|_| ours);
                let begun = || Drag::begun(holder.unwrap_or(Drag::HOSTS));
                let drag = self.drag.get_or_insert_with(begun);
                let told = drag.moved(place, |guest| clips.show(ClipKind::Drag, guest));
                drop(clips);
                self.drag_tells(told);
            }
            OfferEvent::DragLeft => {
                if let Some(mut drag) = self.drag.take() {
                    // It goes on over other programs, so nobody hears of an end.
                    let mut told = drag.cancelled();
                    told.retain(|(_, _, step)| !matches!(step, Step::Finished(_)));
                    self.drag_tells(told);
                }
            }
            OfferEvent::DragDropped => {
                let told = self.drag.as_mut().map(Drag::let_go).unwrap_or_default();
                let at_home = (self.drag.as_ref()).is_some_and(Drag::is_over)
                    && matches!(told[..], [(_, _, Step::Dropped(_))]);
                self.drag_tells(told);
                if at_home {
                    // The app and its own compositor do the rest between them.
                    let state = &mut self.desktop().state;
                    state.finish_drag(DropAction::Copy);
                    state.take_back(OfferKind::Drag);
                }
            }
            OfferEvent::DragDone(action) => {
                let holder = self.clips().holder(ClipKind::Drag);
                if let Some((guest, number)) = holder {
                    self.tell_step(guest, number, Step::Finished(drag_action(action) as i32));
                }
            }
        }
    }

    fn tell_step(&self, guest: u32, offer_id: u32, step: Step) {
        let step = Some(step);
        self.tell(guest, Body::DragStep(DragStep { offer_id, step }));
    }

    /// Tells the guests of the drag over them. Its end goes to the desktop, which tells whoever
    /// began it, a guest's app too ([`OfferEvent::DragDone`]).
    fn drag_tells(&mut self, told: Vec<Told>) {
        for (guest, offer_id, step) in told {
            match step {
                Step::Finished(action) => {
                    self.desktop().state.finish_drag(drop_action(action));
                }
                step => self.tell_step(guest, offer_id, step),
            }
        }
        if self.drag.as_ref().is_some_and(Drag::is_over) {
            self.drag = None;
        }
    }

    /// A guest answers a drag over its windows.
    fn guest_drags(&mut self, guest: u32, number: u32, step: Option<Step>) {
        let Some((drag, step)) = self.drag.as_mut().zip(step) else {
            return;
        };
        match step {
            Step::Accepts(action) if drag.is_at(guest, number) => {
                self.desktop().state.accept_drag(drop_action(action));
            }
            step => {
                let told = drag.said(guest, number, &step);
                self.drag_tells(told);
            }
        }
    }

    /// An app of `guest` holds something to paste, or began a drag, or takes it back.
    fn guest_offers(&mut self, guest: u32, offer: ClipOffer) {
        let done = self.clips().guest_offers(guest, offer);
        match done {
            clips::Do::Offer(kind, number, offer) => self.give(guest, kind, number, offer),
            clips::Do::Clear(kind) => {
                if let Some(kind) = offer_kind(kind) {
                    self.desktop().state.take_back(kind);
                }
            }
            clips::Do::Nothing | clips::Do::Read { .. } => {}
        }
    }

    fn give(&mut self, guest: u32, clip: ClipKind, number: u32, offer: Offer) {
        let Some(kind) = offer_kind(clip) else {
            return;
        };
        if kind == OfferKind::Drag {
            self.drag = None;
            // It goes on from the press the app began it with.
            let from = self.desktop().state.pressed_in();
            let its = from.and_then(|number| self.tasks.place(number));
            if its.is_none_or(|(of, _, _)| of != guest) {
                let holder = self.clips().holder(ClipKind::Drag);
                if let Some((guest, number)) = holder {
                    self.tell_step(guest, number, Step::Finished(DragAction::None as i32));
                }
                return;
            }
        }
        let distribution = self
            .guests
            .get(&guest)
            .map(|guest| guest.distribution.as_str());
        let own = self
            .paths
            .on_host(distribution.unwrap_or_default(), &offer.files);
        let files = (offer.files.into_iter().zip(own))
            .map(|(file, own)| GuestFile {
                name: file.name,
                at: own.map(PathBuf::from),
                is_folder: file.folder,
            })
            .collect();
        let clips = Arc::clone(&self.clips);
        let given = GuestOffer {
            number,
            formats: offer.mime_types,
            files,
            icon: offer.icon.and_then(tasks::picture_of),
            read: Box::new(move |part| {
                let what = match part {
                    OfferPart::Format(name) => What::MimeType(name),
                    OfferPart::File(at) => What::File(at),
                };
                let mut clips = clips.lock().unwrap_or_else(PoisonError::into_inner);
                let reader = clips.host_reads(clip, number, what)?;
                Some(Box::new(reader))
            }),
        };
        self.desktop().state.give(kind, given);
    }

    /// An app of `guest` pastes.
    fn guest_reads(&mut self, guest: u32, read: ClipRead) {
        if self.gives.goes_on(guest, &read) {
            return;
        }
        let done = self.clips().guest_reads(guest, read);
        let clips::Do::Read { guest, read, what } = done else {
            return;
        };
        let Some(reader) = self.guests.get(&guest).cloned() else {
            return;
        };
        match what {
            HostRead::File(path) => self.gives.start(reader, &read, move || clips::open(&path)),
            HostRead::Format(name) => {
                let kind = offer_kind(ClipKind::try_from(read.kind).unwrap_or_default());
                let from = kind
                    .ok_or_else(|| io::Error::other("nothing of this kind is held"))
                    .and_then(|kind| self.desktop().state.read_held(kind, &name));
                self.gives.start(reader, &read, move || from);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::guests::tests::listening;
    use super::*;
    use dsx_guest_windows::types::BufferPlane;
    use dsx_window::input::CapturedPointer;
    use std::path::Path;

    #[test]
    fn lfr5_a_file_that_is_not_there_says_so() {
        let (guest, told) = listening(1);
        let read = ClipRead {
            request_id: 7,
            length: 1,
            ..Default::default()
        };
        Gives::default().start(guest, &read, || clips::open(Path::new("/no/such/file")));
        assert!(
            matches!(told.recv(), Ok(Body::ClipData(data)) if data.end && !data.error.is_empty())
        );
    }

    #[test]
    fn lfr5_a_captured_mouse_moves_in_the_pixels_of_its_window() {
        let moved = |dx| {
            InputEvent::Capture(CaptureInput::Pointer(CapturedPointer {
                task_id: 1,
                dx,
                dy: -dx,
                buttons: 0,
                scroll_x: 0.0,
                scroll_y: 1.0,
            }))
        };
        assert_eq!(captured_in_pixels(moved(4.0), 144), moved(6.0));
        assert_eq!(captured_in_pixels(moved(4.0), 96), moved(4.0));
    }

    #[test]
    fn xfr16_an_apps_image_keeps_each_of_its_planes() {
        let mut about = WindowImage {
            display_id: 3,
            image: 8,
            width: 64,
            height: 32,
            planes: vec![
                BufferPlane {
                    offset: 0,
                    stride: 256,
                },
                BufferPlane {
                    offset: 8192,
                    stride: 64,
                },
            ],
            ..Default::default()
        };
        let (image, others) = image_of(&about).unwrap();
        assert_eq!((image.display_id, image.slot, image.stride), (3, 8, 256));
        assert_eq!(others.len(), 1);
        assert_eq!((others[0].offset, others[0].stride), (8192, 64));
        about.planes.clear();
        assert!(image_of(&about).is_none());
    }

    #[test]
    fn lfr5_a_drop_does_what_its_app_said() {
        for action in [
            DragAction::None,
            DragAction::Copy,
            DragAction::Move,
            DragAction::Ask,
        ] {
            assert_eq!(drag_action(drop_action(action as i32)), action);
        }
        assert_eq!(drop_action(99), DropAction::None);
    }
}
