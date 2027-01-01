//! What is dragged over an app's windows and out of them, between the program that has the windows
//! and the window manager, in the words the guests have for it.
//!
//! Over the windows: the program says what came and where it is, and hears whether the app takes
//! it. It says all of the content when the user lets go, as the program it is from has it no longer.
//!
//! Out of a window: the program asks on a connection of its own when a press leaves the window. The
//! window manager answers once it knows whether an app drags, and the desktop's own drag goes on
//! from there. What another program wants of it is read on the same connection.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{
    clip_read::What, drag_step::Step, ClipData, ClipFile, ClipKind, ClipOffer, ClipRead,
    DragAction, DragOver, DragStep,
};
use dsx_guest_windows::{decode, encode, CLIP_PIECE};
use dsx_hal::clipboard_formats::{HostFormat, MOST_BYTES};
use dsx_process::link_listener::connect;
use dsx_transport::{Connection, FrameSender};
use dsx_window::app_window::drop_target::DragsOver;
use dsx_window::compositor::window_tasks::WindowTasks;
use dsx_window::drag::{DragOut, DraggedOut, DropAction};

/// How long the thread of the windows waits for the window manager, and a program of the desktop
/// for a piece of what an app holds. Both answer at once unless something hangs.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// How a format is numbered on the way: its place among all.
fn number_of(format: HostFormat) -> u32 {
    let all = HostFormat::ALL.iter();
    all.take_while(|one| **one != format).count() as u32
}

/// The format of the content `data`, one of the pieces [`pieces`] made.
pub fn format_of(data: &ClipData) -> Option<HostFormat> {
    HostFormat::ALL.get(data.request_id as usize).copied()
}

/// `content` as messages of a bounded size.
fn pieces(request: u32, content: &[u8]) -> impl Iterator<Item = Body> + '_ {
    let all = content.len().div_ceil(CLIP_PIECE as usize).max(1);
    (0..all).map(move |at| {
        let from = at * CLIP_PIECE as usize;
        let piece = &content[from..content.len().min(from + CLIP_PIECE as usize)];
        Body::ClipData(ClipData {
            request_id: request,
            data: piece.to_vec().into(),
            end: at + 1 == all,
            error: String::new(),
        })
    })
}

fn step(offer_id: u32, step: Step) -> Body {
    Body::DragStep(DragStep {
        offer_id,
        step: Some(step),
    })
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the window manager said of the drag over the windows.
#[derive(Default)]
struct Said {
    offer: u32,
    does: DropAction,
    /// It has heard that the user let go.
    dropped: bool,
    /// Its connection ended.
    gone: bool,
}

#[derive(Default)]
struct Ear {
    said: Mutex<Said>,
    changed: Condvar,
}

impl Ear {
    fn heard(&self, told: &DragStep) {
        let mut said = lock(&self.said);
        if said.offer != told.offer_id {
            return;
        }
        match told.step {
            Some(Step::Accepts(action)) => {
                said.does = match DragAction::try_from(action).unwrap_or_default() {
                    DragAction::Copy => DropAction::Copy,
                    DragAction::Move => DropAction::Move,
                    DragAction::Ask => DropAction::Ask,
                    DragAction::None | DragAction::Unspecified => DropAction::None,
                };
            }
            Some(Step::Dropped(_)) => said.dropped = true,
            _ => {}
        }
        self.changed.notify_all();
    }
}

/// The drags over this program's windows, for the window manager.
pub struct Over {
    place: String,
    tasks: WindowTasks,
    link: Mutex<Option<Box<dyn FrameSender>>>,
    ear: Arc<Ear>,
}

impl Over {
    pub fn new(place: String, tasks: WindowTasks) -> Over {
        Over {
            place,
            tasks,
            link: Mutex::default(),
            ear: Arc::default(),
        }
    }

    /// Connects to the window manager, and hears what it says from then on.
    fn connected(&self) -> Option<Box<dyn FrameSender>> {
        let mut connection = connect(&self.place).ok()?;
        let sender = connection.try_clone_sender()?;
        let ear = Arc::clone(&self.ear);
        lock(&ear.said).gone = false;
        let hears = std::thread::Builder::new().name("dsl-drags".into());
        let started = hears.spawn(move || {
            while let Ok(frame) = connection.recv(None) {
                if let Ok(Body::DragStep(told)) = decode(&frame) {
                    ear.heard(&told);
                }
            }
            lock(&ear.said).gone = true;
            ear.changed.notify_all();
        });
        started.ok().map(|_| sender)
    }

    fn tell(&self, body: Body) {
        let frame = encode(body);
        let mut link = lock(&self.link);
        if link.as_mut().is_some_and(|link| link.send(&frame).is_ok()) {
            return;
        }
        // The first, or the window manager is another since.
        *link = self.connected();
        if link.as_mut().is_some_and(|link| link.send(&frame).is_err()) {
            *link = None;
        }
    }

    fn offer(&self) -> u32 {
        lock(&self.ear.said).offer
    }
}

impl DragsOver for Over {
    fn came(&self, _: i32, formats: Vec<HostFormat>, files: Vec<PathBuf>) {
        let offer_id = {
            let mut said = lock(&self.ear.said);
            *said = Said {
                offer: said.offer.wrapping_add(1).max(1),
                gone: said.gone,
                ..Said::default()
            };
            said.offer
        };
        let names = |format: HostFormat| format.names().iter().map(|name| (*name).to_owned());
        let file = |path: PathBuf| ClipFile {
            path: path.to_string_lossy().into_owned(),
            ..ClipFile::default()
        };
        self.tell(Body::ClipOffer(ClipOffer {
            kind: ClipKind::Drag as i32,
            offer_id,
            mime_types: formats.into_iter().flat_map(names).collect(),
            files: files.into_iter().map(file).collect(),
            icon: None,
        }));
    }

    fn over(&self, task_id: i32, (x, y): (i32, i32)) -> DropAction {
        let over = DragOver {
            window_id: self.tasks.task_of(task_id),
            x: x as f32,
            y: y as f32,
            actions: 0,
        };
        self.tell(step(self.offer(), Step::Over(over)));
        lock(&self.ear.said).does
    }

    fn left(&self, _: i32) {
        self.tell(step(self.offer(), Step::Left(true)));
    }

    fn dropped(&self, _: i32, content: Vec<(HostFormat, Vec<u8>)>) {
        for (format, content) in content {
            for piece in pieces(number_of(format), &content) {
                self.tell(piece);
            }
        }
        self.tell(step(self.offer(), Step::Dropped(true)));
        // The drag of this program's own ends with this call, and the window manager is to hear of
        // the drop before that.
        let said = lock(&self.ear.said);
        drop(
            (self.ear.changed)
                .wait_timeout_while(said, PATIENCE, |said| !said.dropped && !said.gone),
        );
    }
}

/// Asks the window manager at `place` what an app drags out of its window, and waits until that is
/// known: a press that leaves a window may become a drag later.
pub fn find(place: &str, out: DragOut) -> Option<Box<dyn DraggedOut>> {
    let mut link = connect(place).ok()?;
    let over = DragOver {
        window_id: out.task_id,
        x: out.x,
        y: out.y,
        actions: 0,
    };
    link.send(&encode(step(0, Step::Over(over)))).ok()?;
    let Ok(Body::ClipOffer(offer)) = decode(&link.recv(None).ok()?) else {
        return None;
    };
    let is_there = !offer.mime_types.is_empty() || !offer.files.is_empty();
    is_there.then(|| Box::new(Out { link, offer }) as Box<dyn DraggedOut>)
}

/// What an app drags out of its window.
struct Out {
    link: Box<dyn Connection>,
    offer: ClipOffer,
}

impl DraggedOut for Out {
    fn formats(&self) -> Vec<HostFormat> {
        (HostFormat::ALL.into_iter())
            .filter(|format| match format {
                HostFormat::Files => !self.offer.files.is_empty(),
                format => format.offered(&self.offer.mime_types).is_some(),
            })
            .collect()
    }

    fn files(&self) -> Vec<String> {
        self.offer
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect()
    }

    fn read(&mut self, format: HostFormat) -> Option<Vec<u8>> {
        let name = format.offered(&self.offer.mime_types)?;
        let asks = ClipRead {
            request_id: number_of(format),
            kind: ClipKind::Drag as i32,
            what: Some(What::MimeType(name.to_owned())),
            length: CLIP_PIECE,
            ..ClipRead::default()
        };
        self.link.send(&encode(Body::ClipRead(asks))).ok()?;
        let mut content = Vec::new();
        loop {
            let Ok(Body::ClipData(data)) = decode(&self.link.recv(Some(PATIENCE)).ok()?) else {
                return None;
            };
            if format_of(&data) != Some(format) {
                // Of a format that was given up before.
                continue;
            }
            content.extend_from_slice(&data.data);
            if !data.error.is_empty() || content.len() > MOST_BYTES {
                return None;
            }
            if data.end {
                return Some(content);
            }
        }
    }

    fn ended(&mut self, action: DropAction) {
        let action = match action {
            DropAction::None => DragAction::None,
            DropAction::Copy => DragAction::Copy,
            DropAction::Move => DragAction::Move,
            DropAction::Ask => DragAction::Ask,
        };
        // A window manager that is gone has no drag either.
        let _ = self
            .link
            .send(&encode(step(0, Step::Finished(action as i32))));
    }
}

/// The content of a drag of another program, which comes when the user lets go. A guest may ask for
/// it before.
#[derive(Default)]
pub struct Content {
    now: Mutex<Coming>,
    changed: Condvar,
}

#[derive(Default)]
struct Coming {
    parts: HashMap<HostFormat, Vec<u8>>,
    /// Nothing more comes: it is all here, or the drag went elsewhere.
    over: bool,
}

impl Content {
    pub fn add(&self, data: &ClipData) {
        let mut now = lock(&self.now);
        if let Some(format) = format_of(data).filter(|_| !now.over) {
            let part = now.parts.entry(format).or_default();
            if part.len() + data.data.len() <= MOST_BYTES {
                part.extend_from_slice(&data.data);
            }
        }
    }

    pub fn is_over(&self) {
        lock(&self.now).over = true;
        self.changed.notify_all();
    }

    /// The content in `format`, once the user let go. `None` when there is none, or the drag left.
    pub fn read(&self, format: HostFormat) -> Option<Vec<u8>> {
        let now = lock(&self.now);
        let now =
            (self.changed.wait_while(now, |now| !now.over)).unwrap_or_else(|e| e.into_inner());
        now.parts.get(&format).cloned()
    }
}

/// `content` of a guest's for the program that asked for it as `request`, or that there is none.
pub fn answer(request: u32, content: Option<Vec<u8>>, tell: impl Fn(Body)) {
    match content {
        Some(content) => pieces(request, &content).for_each(tell),
        None => tell(Body::ClipData(ClipData {
            request_id: request,
            end: true,
            error: "the app gives nothing".to_owned(),
            ..ClipData::default()
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr5_what_is_dropped_comes_whole_and_only_after_the_user_let_go() {
        let content = Arc::new(Content::default());
        let long = vec![7u8; CLIP_PIECE as usize * 2 + 3];
        let reader = {
            let content = Arc::clone(&content);
            std::thread::spawn(move || content.read(HostFormat::Html))
        };
        let mut told = 0;
        for piece in pieces(number_of(HostFormat::Html), &long) {
            let Body::ClipData(data) = piece else {
                panic!("no content");
            };
            assert_eq!(data.end, told == 2);
            content.add(&data);
            told += 1;
        }
        assert_eq!(told, 3);
        assert!(!reader.is_finished());
        content.is_over();
        assert_eq!(reader.join().unwrap(), Some(long));
        assert_eq!(content.read(HostFormat::Text), None);
    }

    #[test]
    fn l_fr5_a_drag_that_left_has_no_content() {
        let content = Content::default();
        content.is_over();
        assert_eq!(content.read(HostFormat::Text), None);
        // What comes too late is not kept.
        let Some(Body::ClipData(late)) = pieces(number_of(HostFormat::Text), b"late").next() else {
            panic!("no content");
        };
        content.add(&late);
        assert_eq!(content.read(HostFormat::Text), None);
    }

    #[test]
    fn l_fr5_the_window_hears_what_a_drop_does_of_its_own_drag_alone() {
        let ear = Ear::default();
        lock(&ear.said).offer = 4;
        let told = |offer_id, step| DragStep {
            offer_id,
            step: Some(step),
        };
        ear.heard(&told(3, Step::Accepts(DragAction::Move as i32)));
        assert_eq!(lock(&ear.said).does, DropAction::None);
        ear.heard(&told(4, Step::Accepts(DragAction::Copy as i32)));
        assert_eq!(lock(&ear.said).does, DropAction::Copy);
        ear.heard(&told(4, Step::Dropped(true)));
        assert!(lock(&ear.said).dropped);
    }
}
