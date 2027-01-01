//! Drags of X11 apps, and drags onto their windows (XDND, version 5).
//!
//! An X11 app looks for what is under its drag among the X windows, and those are not where the
//! host shows them. So while one drags, a window of this program that nobody sees covers all of
//! them: the drag is told here, goes to the host as any other, and what the host says is under
//! it is told to the app. To an X11 window, this program is what drags, whoever began it.

use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};

use dsx_guest_windows::types::DragAction;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};
use x11rb::connection::Connection;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property, SelectionNotifyEvent,
    SelectionRequestEvent, StackMode, WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_FROM_PARENT, CURRENT_TIME, NONE};

use super::clips::{pipe, wait_never};
use super::State;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The version of XDND spoken here.
const VERSION: u32 = 5;
/// The most that is put in a property at once; more goes in pieces of this size.
const PIECE: usize = 64 * 1024;
/// The largest coordinate X has.
const FAR: u16 = i16::MAX as u16;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        XdndAware,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndSelection,
        XdndTypeList,
        XdndProxy,
        XdndActionCopy,
        XdndActionMove,
        XdndActionAsk,
        TARGETS,
        INCR,
        DSL_DRAG,
    }
}

impl Atoms {
    fn action(&self, action: DragAction) -> u32 {
        match action {
            DragAction::Copy => self.XdndActionCopy,
            DragAction::Move => self.XdndActionMove,
            DragAction::Ask => self.XdndActionAsk,
            _ => NONE,
        }
    }

    /// What an app's action means here. One that is not known, as a link, is a copy.
    fn meant(&self, action: u32) -> DragAction {
        match action {
            NONE => DragAction::None,
            action if action == self.XdndActionMove => DragAction::Move,
            action if action == self.XdndActionAsk => DragAction::Ask,
            _ => DragAction::Copy,
        }
    }
}

/// The drag of an X11 app.
struct AppDrag {
    /// The app's window that the messages go to; `NONE` until it said so.
    source: u32,
    time: u32,
    accepts: DragAction,
}

/// The X11 window a drag is over.
struct Target {
    /// The window of the host's it is of.
    shown: i32,
    window: u32,
    /// Where its messages go, which another window may take for it.
    to: u32,
    version: u32,
    /// It has not answered the last place yet, and is told the next one once it did.
    waiting: bool,
    next: Option<(i16, i16)>,
    action: DragAction,
    accepts: DragAction,
    drop: Dropped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dropped {
    No,
    /// Once the app answered.
    Wanted,
    Done,
}

/// What an X11 app reads of a drag that is not X11's.
struct Giving {
    to: SelectionRequestEvent,
    pipe: File,
    left: Vec<u8>,
    ended: bool,
    /// It goes in pieces, and the app took the last one.
    pieces: Option<bool>,
}

/// What is read of an X11 app's drag, by the window its content comes to.
struct Taking {
    pipe: File,
    left: Vec<u8>,
    pieces: bool,
    ended: bool,
}

/// This program's connection for drags.
pub struct Drags {
    connection: RustConnection,
    root: u32,
    atoms: Atoms,
    /// Covers every window while an X11 app drags.
    cover: u32,
    /// Drags over the X11 windows, for whoever drags.
    source: u32,
    app: Option<AppDrag>,
    target: Option<Target>,
    giving: HashMap<u32, Giving>,
    next_giving: u32,
    taking: HashMap<u32, Taking>,
}

fn message(window: u32, kind: u32, data: [u32; 5]) -> ClientMessageEvent {
    ClientMessageEvent::new(32, window, kind, data)
}

fn place(x: i16, y: i16) -> u32 {
    u32::from(x as u16) << 16 | u32::from(y as u16)
}

/// What an app says as its drag comes: its window and the names of what it drags, with whether
/// there are more of them in its property.
fn entered(data: [u32; 5]) -> (u32, bool, Vec<u32>) {
    let names = data[2..].iter().copied().filter(|name| *name != NONE);
    (data[0], data[1] & 1 != 0, names.collect())
}

fn entering(source: u32, version: u32, names: &[u32]) -> [u32; 5] {
    let name = |at: usize| names.get(at).copied().unwrap_or(NONE);
    let more = u32::from(names.len() > 3);
    [source, version << 24 | more, name(0), name(1), name(2)]
}

impl Drags {
    fn connect(display: u32) -> Result<Drags> {
        let (connection, screen) = x11rb::connect(Some(&format!(":{display}")))?;
        let root = connection.setup().roots[screen].root;
        let atoms = Atoms::new(&connection)?.reply()?;
        connection.xfixes_query_version(5, 0)?.reply()?;
        let (cover, source) = (connection.generate_id()?, connection.generate_id()?);
        for (window, side) in [(cover, FAR), (source, 1)] {
            connection.create_window(
                0,
                window,
                root,
                0,
                0,
                side,
                side,
                0,
                WindowClass::INPUT_ONLY,
                COPY_FROM_PARENT,
                &CreateWindowAux::new().override_redirect(1),
            )?;
        }
        connection.change_property32(
            PropMode::REPLACE,
            cover,
            atoms.XdndAware,
            AtomEnum::ATOM,
            &[VERSION],
        )?;
        connection.xfixes_select_selection_input(
            root,
            atoms.XdndSelection,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )?;
        connection.sync()?;
        Ok(Drags {
            connection,
            root,
            atoms,
            cover,
            source,
            app: None,
            target: None,
            giving: HashMap::new(),
            next_giving: 0,
            taking: HashMap::new(),
        })
    }

    fn send(&self, to: u32, event: ClientMessageEvent) -> Result<()> {
        self.connection
            .send_event(false, to, EventMask::NO_EVENT, event)?;
        self.connection.flush()?;
        Ok(())
    }

    fn cover(&self, covered: bool) -> Result<()> {
        if covered {
            let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            self.connection.configure_window(self.cover, &above)?;
            self.connection.map_window(self.cover)?;
        } else {
            self.connection.unmap_window(self.cover)?;
        }
        self.connection.flush()?;
        Ok(())
    }

    fn names(&self, atoms: &[u32]) -> Result<Vec<String>> {
        let asked: Vec<_> = (atoms.iter())
            .map(|atom| self.connection.get_atom_name(*atom))
            .collect::<std::result::Result<_, _>>()?;
        asked
            .into_iter()
            .map(|asked| Ok(String::from_utf8_lossy(&asked.reply()?.name).into_owned()))
            .collect()
    }

    fn atoms(&self, names: &[String]) -> Result<Vec<u32>> {
        let asked: Vec<_> = (names.iter())
            .map(|name| self.connection.intern_atom(false, name.as_bytes()))
            .collect::<std::result::Result<_, _>>()?;
        asked
            .into_iter()
            .map(|asked| Ok(asked.reply()?.atom))
            .collect()
    }

    fn list(&self, window: u32, property: u32) -> Result<Vec<u32>> {
        let reply = self
            .connection
            .get_property(false, window, property, AtomEnum::ANY, 0, 1024)?
            .reply()?;
        Ok(reply.value32().map(Iterator::collect).unwrap_or_default())
    }

    /// Tells the app that drags whether what is under its drag takes it.
    fn answer(&self) -> Result<()> {
        let Some(app) = self.app.as_ref().filter(|app| app.source != NONE) else {
            return Ok(());
        };
        let action = self.atoms.action(app.accepts);
        // The second bit asks for every place: what is there is known only here.
        let taken = 2 | u32::from(action != NONE);
        let data = [self.cover, taken, 0, 0, action];
        self.send(app.source, message(app.source, self.atoms.XdndStatus, data))
    }

    /// The window of `window`'s that takes drags at a place of the screen, with where its
    /// messages go and the version it speaks.
    fn aware(&self, window: u32, (x, y): (i16, i16)) -> Result<Option<(u32, u32, u32)>> {
        let mut at = window;
        while at != NONE {
            let proxy = self.list(at, self.atoms.XdndProxy)?;
            // One that is right names itself too.
            let proxy = match proxy.first() {
                Some(other) if self.list(*other, self.atoms.XdndProxy)?.first() == Some(other) => {
                    *other
                }
                _ => at,
            };
            if let Some(version) = self.list(proxy, self.atoms.XdndAware)?.first() {
                return Ok((*version >= 3).then_some((at, proxy, (*version).min(VERSION))));
            }
            at = self
                .connection
                .translate_coordinates(self.root, at, x, y)?
                .reply()?
                .child;
        }
        Ok(None)
    }

    fn leave(&mut self) -> Result<()> {
        match self.target.take() {
            Some(target) if target.drop != Dropped::Done => self.send(
                target.to,
                message(
                    target.window,
                    self.atoms.XdndLeave,
                    [self.source, 0, 0, 0, 0],
                ),
            ),
            _ => Ok(()),
        }
    }

    fn time(&self) -> u32 {
        self.app.as_ref().map_or(CURRENT_TIME, |app| app.time)
    }

    fn position(&mut self, (x, y): (i16, i16)) -> Result<()> {
        let time = self.time();
        let Some(target) = self.target.as_mut() else {
            return Ok(());
        };
        if target.waiting {
            target.next = Some((x, y));
            return Ok(());
        }
        target.waiting = true;
        let action = self.atoms.action(target.action);
        let data = [self.source, 0, place(x, y), time, action];
        let (to, about) = (
            target.to,
            message(target.window, self.atoms.XdndPosition, data),
        );
        self.send(to, about)
    }

    /// The drag is at a place of an X11 window. `names` is what is dragged.
    fn over(
        &mut self,
        shown: i32,
        window: u32,
        (x, y): (i16, i16),
        action: DragAction,
        names: &[String],
    ) -> Result<()> {
        let at = self
            .connection
            .translate_coordinates(window, self.root, x, y)?
            .reply()?;
        let at = (at.dst_x, at.dst_y);
        if self.target.as_ref().is_some_and(|now| now.shown != shown) {
            self.leave()?;
        }
        if self.target.is_none() {
            let Some((window, to, version)) = self.aware(window, at)? else {
                return Ok(());
            };
            if self.app.is_none() {
                // An X11 app that drags has the content itself, and the other reads it there.
                self.connection.set_selection_owner(
                    self.source,
                    self.atoms.XdndSelection,
                    CURRENT_TIME,
                )?;
            }
            let names = self.atoms(names)?;
            self.connection.change_property32(
                PropMode::REPLACE,
                self.source,
                self.atoms.XdndTypeList,
                AtomEnum::ATOM,
                &names,
            )?;
            self.target = Some(Target {
                shown,
                window,
                to,
                version,
                waiting: false,
                next: None,
                action,
                accepts: DragAction::None,
                drop: Dropped::No,
            });
            self.send(
                to,
                message(
                    window,
                    self.atoms.XdndEnter,
                    entering(self.source, version, &names),
                ),
            )?;
        }
        self.position(at)
    }

    /// Lets go over the X11 window, once it said whether it takes the drag. `false` when it
    /// does not.
    fn drop(&mut self) -> Result<bool> {
        let time = self.time();
        let Some(target) = self.target.as_mut() else {
            return Ok(false);
        };
        if target.waiting {
            target.drop = Dropped::Wanted;
            return Ok(true);
        }
        if target.accepts == DragAction::None {
            self.leave()?;
            return Ok(false);
        }
        target.drop = Dropped::Done;
        let (to, window) = (target.to, target.window);
        let data = [self.source, 0, time, 0, 0];
        self.send(to, message(window, self.atoms.XdndDrop, data))?;
        Ok(true)
    }

    /// Answers a request for content: `given` is where it is, or there is none.
    fn notify(&self, request: &SelectionRequestEvent, given: bool) -> Result<()> {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if given { property_of(request) } else { NONE },
        };
        self.connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, event)?;
        self.connection.flush()?;
        Ok(())
    }
}

/// Old apps leave the property out, which means the one of the target's name.
fn property_of(request: &SelectionRequestEvent) -> u32 {
    if request.property == NONE {
        request.target
    } else {
        request.property
    }
}

fn said(what: &str, done: Result<()>) {
    if let Err(error) = done {
        eprintln!("dsl-compositor: {what}: {error}");
    }
}

impl State {
    /// Follows the drags of the X server that just started.
    pub fn follow_x11_drags(&mut self, display: u32) -> Option<RegistrationToken> {
        let started = Drags::connect(display).and_then(|drags| {
            let events = drags.connection.stream().as_fd().try_clone_to_owned()?;
            let token = self
                .handle
                .insert_source(
                    Generic::new(events, Interest::READ, Mode::Level),
                    |_, _, state| {
                        state.x11_drag_events();
                        Ok(PostAction::Continue)
                    },
                )
                .map_err(|error| error.to_string())?;
            Ok((drags, token))
        });
        match started {
            Ok((drags, token)) => {
                self.x11.drags = Some(drags);
                Some(token)
            }
            Err(error) => {
                eprintln!("dsl-compositor: X11 apps cannot drag: {error}");
                None
            }
        }
    }

    /// Whether this X window is this program's own, which no app asked to be shown.
    pub fn is_own_x11(&self, window: u32) -> bool {
        (self.x11.drags.as_ref())
            .is_some_and(|drags| window == drags.cover || window == drags.source)
    }

    /// An X11 app drags now.
    pub fn x11_app_drags(&self) -> bool {
        (self.x11.drags.as_ref()).is_some_and(|drags| drags.app.is_some())
    }

    /// Takes what the X server said, also what came while an answer of it was waited for.
    fn x11_drag_events(&mut self) {
        while let Some(drags) = self.x11.drags.as_ref() {
            match drags.connection.poll_for_event() {
                Ok(Some(event)) => self.x11_drag_event(event),
                Ok(None) => return,
                // The window manager's connection ends too, and ends all of it.
                Err(_) => return,
            }
        }
    }

    fn x11_drag_event(&mut self, event: Event) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        let atoms = drags.atoms;
        match event {
            Event::XfixesSelectionNotify(event) if event.selection == atoms.XdndSelection => {
                if event.owner == NONE {
                    drags.taking.clear();
                    self.x11_drag_ends();
                } else if event.owner != drags.source {
                    self.x11_drag_begins(event.timestamp);
                }
            }
            Event::ClientMessage(event) if event.format == 32 => {
                let data = event.data.as_data32();
                self.x11_drag_message(&atoms, event.window, event.type_, data);
            }
            Event::SelectionRequest(event) if event.owner == drags.source => {
                self.x11_app_reads(event)
            }
            Event::SelectionNotify(event) => self.x11_content_came(event.requestor, event.property),
            Event::PropertyNotify(event) => {
                if event.state == Property::NEW_VALUE {
                    if event.atom == atoms.DSL_DRAG {
                        self.x11_piece_came(event.window);
                    }
                } else {
                    let taken: Vec<u32> = (drags.giving.iter_mut())
                        .filter(|(_, giving)| {
                            giving.to.requestor == event.window
                                && property_of(&giving.to) == event.atom
                        })
                        .filter_map(|(id, giving)| {
                            giving.pieces.as_mut().map(|taken| *taken = true)?;
                            Some(*id)
                        })
                        .collect();
                    for id in taken {
                        self.x11_give(id);
                    }
                }
            }
            _ => {}
        }
    }

    fn x11_drag_message(&mut self, atoms: &Atoms, window: u32, kind: u32, data: [u32; 5]) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        if window == drags.cover {
            let Some(app) = drags.app.as_mut() else {
                return;
            };
            if kind == atoms.XdndEnter {
                let (source, more, mut names) = entered(data);
                app.source = source;
                if more {
                    names = drags.list(source, atoms.XdndTypeList).unwrap_or(names);
                }
                match drags.names(&names) {
                    Ok(names) => self.x11_drag_offered(names),
                    Err(error) => eprintln!("dsl-compositor: an X11 drag is lost: {error}"),
                }
            } else if kind == atoms.XdndPosition {
                app.time = data[3];
                said("an X11 drag is not answered", drags.answer());
            } else if kind == atoms.XdndLeave {
                self.x11_drag_ends();
            } else if kind == atoms.XdndDrop {
                app.time = data[2];
                self.x11_app_dropped();
            }
        } else if window == drags.source {
            let Some(target) = (drags.target.as_mut()).filter(|now| now.window == data[0]) else {
                return;
            };
            if kind == atoms.XdndStatus {
                target.waiting = false;
                target.accepts = if data[1] & 1 == 0 {
                    DragAction::None
                } else if target.version < 2 {
                    DragAction::Copy
                } else {
                    atoms.meant(data[4])
                };
                let (accepts, wanted) = (target.accepts, target.drop == Dropped::Wanted);
                let next = target.next.take();
                self.drag_accepted(accepts);
                if wanted {
                    if !self.drop_on_x11() {
                        self.x11_drop_done(DragAction::None);
                    }
                } else if let (Some(next), Some(drags)) = (next, self.x11.drags.as_mut()) {
                    said("an X11 app is not told of a drag", drags.position(next));
                }
            } else if kind == atoms.XdndFinished && target.drop == Dropped::Done {
                let action = match (target.version >= 5, data[1] & 1 != 0) {
                    (true, false) => DragAction::None,
                    (true, true) => atoms.meant(data[2]),
                    // Older ones do not say.
                    (false, _) => target.accepts,
                };
                drags.target = None;
                self.x11_drop_done(action);
            }
        }
    }

    fn x11_drag_begins(&mut self, time: u32) {
        // Only what the user holds with a button is a drag of the user's.
        if self.input.buttons == 0 || !self.pointer_in_x11() {
            return;
        }
        self.x11_drag_ends();
        if let Some(drags) = self.x11.drags.as_mut() {
            drags.app = Some(AppDrag {
                source: NONE,
                time,
                accepts: DragAction::None,
            });
            said("an X11 app's drag stays in its windows", drags.cover(true));
        }
        self.take_x11_drag_icon();
    }

    /// The app's drag is over, or it gave it up.
    fn x11_drag_ends(&mut self) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        if drags.app.is_none() {
            return;
        }
        said("an X11 window keeps a drag", drags.leave());
        drags.app = None;
        said("an X11 drag's window stays", drags.cover(false));
        self.x11_drag_gone();
    }

    /// Whether what is under an X11 app's drag takes it.
    pub fn answer_x11_drag(&mut self, action: DragAction) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        let Some(app) = drags.app.as_mut() else {
            return;
        };
        if std::mem::replace(&mut app.accepts, action) != action {
            said("an X11 drag is not answered", drags.answer());
        }
    }

    /// As [`State::answer_x11_drag`], and the X server has it before anything said later, as
    /// the button's release: the app then knows it when it lets go.
    pub fn answer_x11_drag_first(&mut self, action: DragAction) {
        self.answer_x11_drag(action);
        if let Some(drags) = &self.x11.drags {
            said(
                "the X server does not answer",
                drags.connection.sync().map_err(Into::into),
            );
        }
        self.x11_drag_events();
    }

    /// What the X11 app dragged was taken, or not.
    pub fn finish_x11_drag(&mut self, action: DragAction) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        let Some(app) = drags.app.take() else {
            return;
        };
        let done = drags.atoms.action(action);
        let data = [drags.cover, u32::from(done != NONE), done, 0, 0];
        let told = drags.send(
            app.source,
            message(app.source, drags.atoms.XdndFinished, data),
        );
        said("an X11 app is not told its drag ended", told);
        said("an X11 drag's window stays", drags.cover(false));
        self.x11_drag_gone();
    }

    /// The drag is at `at`, in the pixels of the X11 window `window`.
    pub fn drag_over_x11(
        &mut self,
        shown: i32,
        window: u32,
        at: (f32, f32),
        action: DragAction,
        names: &[String],
    ) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        let at = (at.0 as i16, at.1 as i16);
        said(
            "an X11 app is not told of a drag",
            drags.over(shown, window, at, action, names),
        );
        if drags.target.is_none() {
            self.drag_accepted(DragAction::None);
        }
        self.x11_drag_events();
    }

    /// The drag is over no X11 window.
    pub fn drag_off_x11(&mut self) {
        if let Some(drags) = self.x11.drags.as_mut() {
            said("an X11 window keeps a drag", drags.leave());
        }
    }

    /// The user let go over the X11 window the drag is over. `false` when it takes nothing;
    /// else [`State::x11_drop_done`] says how it ended.
    pub fn drop_on_x11(&mut self) -> bool {
        let Some(drags) = self.x11.drags.as_mut() else {
            return false;
        };
        drags.drop().unwrap_or_else(|error| {
            eprintln!("dsl-compositor: nothing is dropped on an X11 app: {error}");
            false
        })
    }

    /// Whether a drag is over an X11 window that takes drags.
    pub fn is_drag_over_x11(&self) -> bool {
        (self.x11.drags.as_ref()).is_some_and(|drags| drags.target.is_some())
    }

    /// Whether an X11 app has yet to say what it did with what was dropped on it.
    pub fn x11_takes_drop(&self) -> bool {
        (self.x11.drags.as_ref())
            .and_then(|drags| drags.target.as_ref())
            .is_some_and(|target| target.drop != Dropped::No)
    }

    /// An X11 app reads what is dragged over it.
    fn x11_app_reads(&mut self, request: SelectionRequestEvent) {
        let done = self.x11_app_read(&request);
        if let (Err(error), Some(drags)) = (done, &self.x11.drags) {
            eprintln!("dsl-compositor: an X11 app gets nothing of a drag: {error}");
            said("an X11 app waits for it", drags.notify(&request, false));
        }
    }

    fn x11_app_read(&mut self, request: &SelectionRequestEvent) -> Result<()> {
        let names = self.dragged_names();
        let drags = self.x11.drags.as_mut().ok_or("there is no X server")?;
        if request.target == drags.atoms.TARGETS {
            let mut all = vec![drags.atoms.TARGETS];
            all.extend(drags.atoms(&names)?);
            drags.connection.change_property32(
                PropMode::REPLACE,
                request.requestor,
                property_of(request),
                AtomEnum::ATOM,
                &all,
            )?;
            return drags.notify(request, true);
        }
        let name = drags.names(&[request.target])?.remove(0);
        let (read, write) = pipe()?;
        drags.next_giving = drags.next_giving.wrapping_add(1);
        let id = drags.next_giving;
        drags.giving.insert(
            id,
            Giving {
                to: *request,
                pipe: read,
                left: Vec::new(),
                ended: false,
                pieces: None,
            },
        );
        self.read_dragged(name, write);
        self.x11_give(id);
        Ok(())
    }

    /// Reads what is dragged up to a piece, and gives it to the app that waits for it.
    fn x11_give(&mut self, id: u32) {
        let Some(giving) = (self.x11.drags.as_mut()).and_then(|drags| drags.giving.get_mut(&id))
        else {
            return;
        };
        if giving.pieces == Some(false) {
            // The app has the last piece still.
            return;
        }
        while !giving.ended && giving.left.len() < PIECE {
            let mut piece = vec![0; PIECE - giving.left.len()];
            match giving.pipe.read(&mut piece) {
                Ok(0) => giving.ended = true,
                Ok(length) => giving.left.extend_from_slice(&piece[..length]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let waits = giving.pipe.try_clone().map(|pipe| {
                        self.handle.insert_source(
                            Generic::new(pipe, Interest::READ, Mode::OneShot),
                            move |_, _, state| {
                                state.x11_give(id);
                                Ok(PostAction::Remove)
                            },
                        )
                    });
                    if !matches!(waits, Ok(Ok(_))) {
                        giving.ended = true;
                        continue;
                    }
                    return;
                }
                Err(_) => giving.ended = true,
            }
        }
        if let Err(error) = self.x11_give_piece(id) {
            eprintln!("dsl-compositor: an X11 app gets nothing of a drag: {error}");
            if let Some(drags) = self.x11.drags.as_mut() {
                drags.giving.remove(&id);
            }
        }
    }

    fn x11_give_piece(&mut self, id: u32) -> Result<()> {
        let Some(drags) = self.x11.drags.as_mut() else {
            return Ok(());
        };
        let Some(giving) = drags.giving.get_mut(&id) else {
            return Ok(());
        };
        let request = giving.to;
        let property = property_of(&request);
        let begins = giving.pieces.is_none();
        if begins && !giving.ended {
            // More than goes at once: the app says when it took each piece, by removing it.
            giving.pieces = Some(false);
            drags.connection.change_window_attributes(
                request.requestor,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?;
            drags.connection.change_property32(
                PropMode::REPLACE,
                request.requestor,
                property,
                drags.atoms.INCR,
                &[PIECE as u32],
            )?;
            return drags.notify(&request, true);
        }
        let piece = std::mem::take(&mut giving.left);
        // The last piece is an empty one.
        let last = begins || piece.is_empty();
        giving.pieces = giving.pieces.map(|_| false);
        drags.connection.change_property8(
            PropMode::REPLACE,
            request.requestor,
            property,
            request.target,
            &piece,
        )?;
        if last {
            drags.giving.remove(&id);
        }
        if begins {
            return drags.notify(&request, true);
        }
        drags.connection.flush()?;
        Ok(())
    }

    /// Has the X11 app that drags write `name` of it into `pipe`.
    pub fn read_x11_drag(&mut self, name: String, pipe: OwnedFd) -> Result<()> {
        wait_never(&pipe)?;
        let drags = self.x11.drags.as_mut().ok_or("the X server is gone")?;
        let name = drags.atoms(&[name])?[0];
        let window = drags.connection.generate_id()?;
        drags.connection.create_window(
            0,
            window,
            drags.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new()
                .override_redirect(1)
                .event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        drags.connection.convert_selection(
            window,
            drags.atoms.XdndSelection,
            name,
            drags.atoms.DSL_DRAG,
            drags.time(),
        )?;
        drags.connection.flush()?;
        drags.taking.insert(
            window,
            Taking {
                pipe: File::from(pipe),
                left: Vec::new(),
                pieces: false,
                ended: false,
            },
        );
        Ok(())
    }

    fn x11_content_came(&mut self, window: u32, property: u32) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        let Some(taking) = drags.taking.get_mut(&window) else {
            return;
        };
        if property == NONE {
            // The app has no such content.
            taking.ended = true;
            return self.x11_take(window);
        }
        let read = drags
            .connection
            .get_property(false, window, property, AtomEnum::ANY, 0, u32::MAX / 4)
            .map_err(Box::<dyn Error>::from)
            .and_then(|asked| Ok(asked.reply()?));
        match read {
            Ok(content) if content.type_ == drags.atoms.INCR => taking.pieces = true,
            Ok(content) => {
                taking.left = content.value;
                taking.ended = true;
            }
            Err(error) => {
                eprintln!("dsl-compositor: an X11 drag's content is lost: {error}");
                taking.ended = true;
            }
        }
        self.x11_take(window);
    }

    /// The next piece of what an X11 app gives in pieces; the last one is empty.
    fn x11_piece_came(&mut self, window: u32) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        let pieces = (drags.taking.get(&window)).is_some_and(|taking| taking.pieces);
        if !pieces {
            return;
        }
        let read = drags
            .connection
            .get_property(
                false,
                window,
                drags.atoms.DSL_DRAG,
                AtomEnum::ANY,
                0,
                u32::MAX / 4,
            )
            .map_err(Box::<dyn Error>::from)
            .and_then(|asked| Ok(asked.reply()?));
        let Some(taking) = drags.taking.get_mut(&window) else {
            return;
        };
        match read {
            // Its announcement, which the app has yet to see taken away.
            Ok(content) if content.type_ == drags.atoms.INCR || content.type_ == NONE => return,
            Ok(content) if !content.value.is_empty() => taking.left = content.value,
            _ => taking.ended = true,
        }
        self.x11_take(window);
    }

    /// Writes what came to whoever reads it, and has the app go on once that is taken.
    fn x11_take(&mut self, window: u32) {
        let Some(drags) = self.x11.drags.as_mut() else {
            return;
        };
        let Some(taking) = drags.taking.get_mut(&window) else {
            return;
        };
        while !taking.left.is_empty() {
            match taking.pipe.write(&taking.left) {
                Ok(length) => {
                    taking.left.drain(..length);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let waits = taking.pipe.try_clone().map(|pipe| {
                        self.handle.insert_source(
                            Generic::new(pipe, Interest::WRITE, Mode::OneShot),
                            move |_, _, state| {
                                state.x11_take(window);
                                Ok(PostAction::Remove)
                            },
                        )
                    });
                    if matches!(waits, Ok(Ok(_))) {
                        return;
                    }
                    taking.left.clear();
                    taking.ended = true;
                }
                Err(_) => {
                    // Nobody reads the rest.
                    taking.left.clear();
                    taking.ended = true;
                }
            }
        }
        let done = if taking.ended {
            drags.taking.remove(&window);
            drags.connection.destroy_window(window).map(drop)
        } else {
            (drags
                .connection
                .delete_property(window, drags.atoms.DSL_DRAG))
            .map(drop)
        };
        said(
            "an X11 drag's content stays",
            done.and_then(|()| drags.connection.flush())
                .map_err(Into::into),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr5_an_x11_drag_names_what_it_has() {
        let names = [11, 12];
        assert_eq!(entering(7, 5, &names), [7, 5 << 24, 11, 12, 0]);
        assert_eq!(entered(entering(7, 5, &names)), (7, false, names.to_vec()));
        // More than three are in the window's property, and the message says so.
        let (source, more, first) = entered(entering(7, 5, &[1, 2, 3, 4]));
        assert_eq!((source, more, first), (7, true, vec![1, 2, 3]));
    }

    #[test]
    fn lfr5_an_x11_drags_place_keeps_its_sign() {
        assert_eq!(place(1, 2), 0x0001_0002);
        assert_eq!(place(-1, 5), 0xffff_0005);
    }
}
