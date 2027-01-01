//! The small service that does what needs an administrator's rights, for programs of the user's that have
//! none: what it takes, what it refuses, and when it ends. It is there only while it is asked
//! (`host`, in `admin.mingw.rs`, has it run as a service of Windows'; no other host needs one).
//!
//! Programs of one account cannot be told apart in a way that holds, as each may change the others. So it
//! does not matter which program asks: every request is one that any program of the user's may make, and
//! what is done is done for that user alone, whom the host names.
//!
//! - It ends with its last connection. Whoever has more to ask keeps the one it has, so nothing stays for
//!   somebody who may come.
//! - A connection over which nobody asks holds nothing up. It is closed once it was silent for [`SILENT`],
//!   and once it greeted, at once when the same user connects again: a program that keeps one open does not keep the
//!   subsystem's own out.
//! - One user's requests are done one after another. Other users do not wait for them.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "admin.mingw.rs"]
pub mod host;

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dsx_admin_protocol::types::{envelope::Body, Answer, HelloAnswer, KeepApps, ShowApp};
use dsx_admin_protocol::{decode, encode, hello, mismatch};
use dsx_exe_resources::{png_icon, MAX_ICON_IMAGE_SIDE};
use dsx_transport::{Closer, Connection, TransportError};

/// How long a connection may say nothing while something of it is awaited.
pub const SILENT: Duration = Duration::from_secs(5);

/// How long the service that was started waits for whoever started it.
pub const FIRST: Duration = Duration::from_secs(30);

/// The longest identifier of a system, and those of an app and its name, in bytes.
pub const LONGEST_SYSTEM: usize = 128;
pub const LONGEST_NAME: usize = 255;
/// The largest picture, in bytes.
pub const LARGEST_ICON: usize = 512 * 1024;
/// How many apps one user has at the most, and how much room their files take.
pub const MOST_APPS: usize = 4096;
pub const MOST_BYTES: u64 = 256 << 20;

/// About how much the files of an app take beside its pictures. The small one is in two of them.
const PLAIN: u64 = 8 << 10;

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// By what the programs of an app of a system are known among all of a user's.
pub fn app_key(system: &str, app: &str) -> String {
    format!("{system}/{app}")
}

/// Whether `key` is one of [`app_key`]'s that a request may name.
pub fn is_app_key(key: &str) -> bool {
    (key.split_once('/')).is_some_and(|(system, app)| is_system(system) && is_app(app))
}

fn is_system(id: &str) -> bool {
    let known = |c: char| c.is_ascii_alphanumeric() || "-._+".contains(c);
    (1..=LONGEST_SYSTEM).contains(&id.len()) && id.chars().all(known)
}

fn is_app(id: &str) -> bool {
    let odd = |c: char| c.is_control() || c == '/' || c == '\\';
    (1..=LONGEST_NAME).contains(&id.len()) && !id.contains(odd)
}

/// Whether what a request says can be. The error says what cannot.
fn check_show(asked: &ShowApp) -> Result<(), String> {
    if !is_system(&asked.system) || !is_app(&asked.app) {
        return Err("no app is known by this".to_owned());
    }
    if asked.label.len() > LONGEST_NAME {
        return Err(format!("a name of {} bytes", asked.label.len()));
    }
    check_icon(&asked.icon_png)?;
    check_icon(&asked.small_icon_png)
}

/// Whether `png` is an icon, or nothing.
fn check_icon(png: &[u8]) -> Result<(), String> {
    if png.is_empty() {
        return Ok(());
    }
    let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap_or_default());
    let is_icon = png.len() <= LARGEST_ICON
        && png_icon(png).is_some()
        && side(16) <= MAX_ICON_IMAGE_SIDE
        && side(20) <= MAX_ICON_IMAGE_SIDE;
    match is_icon {
        true => Ok(()),
        false => Err(format!("a picture of {} bytes that is no icon", png.len())),
    }
}

fn check_keep(asked: &KeepApps) -> Result<(), String> {
    if !is_system(&asked.system) || !asked.apps.iter().all(|app| is_app(app)) {
        return Err("no app is known by this".to_owned());
    }
    match asked.apps.len() <= MOST_APPS {
        true => Ok(()),
        false => Err(format!("a list of {} apps", asked.apps.len())),
    }
}

/// How much a user has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Holds {
    pub apps: usize,
    pub bytes: u64,
}

/// What is done for a user, who is known by what the host says. `Ok` holds what could not be done and does
/// not keep the rest from being used.
pub trait Work: Send + Sync {
    fn holds(&self, user: &str) -> Holds;
    /// Whether the app `key` ([`app_key`]) has programs.
    fn has(&self, user: &str, key: &str) -> bool;
    fn show(&self, user: &str, key: &str, asked: &ShowApp) -> Result<Vec<String>, String>;
    /// Only the apps `keys` are the user's.
    fn keep(&self, user: &str, keys: &BTreeSet<String>) -> Result<Vec<String>, String>;
    /// The apps that have programs.
    fn all(&self, user: &str) -> BTreeSet<String>;
}

/// Says which user a connected program runs as. The host knows that once the program said something.
pub type Who = Box<dyn FnOnce() -> Result<String, String> + Send>;

/// The programs that connect.
pub trait Callers {
    /// The next one.
    fn next(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Who), TransportError>;
    fn closer(&self) -> Closer;
}

/// Where a connection is.
#[derive(Default)]
struct At {
    /// Something that it asked for is being done.
    busy: bool,
    /// The user connected again.
    leaves: bool,
}

struct Seat {
    at: Mutex<At>,
    closer: Option<Closer>,
}

#[derive(Default)]
struct State {
    open: usize,
    over: bool,
    seats: BTreeMap<String, Vec<Arc<Seat>>>,
    /// Whose requests are done one after another.
    turns: BTreeMap<String, Arc<Mutex<Option<Holds>>>>,
}

struct Service {
    work: Arc<dyn Work>,
    /// Ends the wait for the next program.
    ends: Closer,
    state: Mutex<State>,
}

impl Service {
    /// `false` when the service ends already.
    fn enter(&self) -> bool {
        let mut state = held(&self.state);
        if !state.over {
            state.open += 1;
        }
        !state.over
    }

    fn leave(&self) {
        let mut state = held(&self.state);
        state.open -= 1;
        if state.open == 0 {
            state.over = true;
            self.ends.close();
        }
    }

    /// Whoever of the user's asks for nothing makes way.
    fn sit(&self, user: &str, closer: Option<Closer>) -> Arc<Seat> {
        let mut state = held(&self.state);
        let seats = state.seats.entry(user.to_owned()).or_default();
        for seat in seats.iter() {
            let mut at = held(&seat.at);
            at.leaves = true;
            if let Some(closer) = seat.closer.as_ref().filter(|_| !at.busy) {
                closer.close();
            }
        }
        let seat = Arc::new(Seat {
            at: Mutex::default(),
            closer,
        });
        seats.push(Arc::clone(&seat));
        seat
    }

    fn stand_up(&self, user: &str, seat: &Arc<Seat>) {
        let mut state = held(&self.state);
        if let Some(seats) = state.seats.get_mut(user) {
            seats.retain(|one| !Arc::ptr_eq(one, seat));
        }
    }

    fn converse(&self, mut connection: Box<dyn Connection>, who: Who) {
        let refused = match connection.recv(Some(SILENT)).map(|frame| decode(&frame)) {
            Ok(Ok(Body::Hello(peer))) => mismatch(&peer).unwrap_or_default(),
            Ok(_) => "the first message is no greeting".to_owned(),
            Err(_) => return,
        };
        let (user, refused) = match who() {
            Ok(user) => (user, refused),
            Err(why) => (
                String::new(),
                format!("whose program asks is not known: {why}"),
            ),
        };
        if !refused.is_empty() {
            let _ = connection.send(&encode(Body::HelloAnswer(HelloAnswer { refused })));
            return;
        }
        // Before the program hears that it is taken, so that those of one user come in their order.
        let seat = self.sit(&user, connection.closer().ok());
        let taken = connection.send(&encode(Body::HelloAnswer(HelloAnswer::default())));
        if taken.is_ok() {
            // One that ends in a panic loses its own connection alone.
            let _ = catch_unwind(AssertUnwindSafe(|| {
                self.serve(&mut *connection, &user, &seat)
            }));
        }
        self.stand_up(&user, &seat);
    }

    fn serve(&self, connection: &mut dyn Connection, user: &str, seat: &Seat) {
        while let Ok(frame) = connection.recv(Some(SILENT)) {
            held(&seat.at).busy = true;
            let done = match decode(&frame) {
                Ok(body) => self.answer(user, body),
                Err(why) => Err(why.to_string()),
            };
            let answer = match done {
                Ok(left) => Answer {
                    left,
                    ..Default::default()
                },
                Err(refused) => Answer {
                    refused,
                    ..Default::default()
                },
            };
            let gone = connection.send(&encode(Body::Answer(answer))).is_err();
            let mut at = held(&seat.at);
            at.busy = false;
            if gone || at.leaves {
                return;
            }
        }
    }

    fn answer(&self, user: &str, body: Body) -> Result<Vec<String>, String> {
        let turn = {
            let mut state = held(&self.state);
            Arc::clone(state.turns.entry(user.to_owned()).or_default())
        };
        let mut known = held(&turn);
        match body {
            Body::ShowApp(asked) => {
                check_show(&asked)?;
                let key = app_key(&asked.system, &asked.app);
                let mut holds = known.unwrap_or_else(|| self.work.holds(user));
                let small = match asked.small_icon_png.is_empty() {
                    true => &asked.icon_png,
                    false => &asked.small_icon_png,
                };
                holds.bytes += (asked.icon_png.len() + 2 * small.len()) as u64;
                if !self.work.has(user, &key) {
                    holds.apps += 1;
                    holds.bytes += PLAIN;
                }
                if holds.apps > MOST_APPS || holds.bytes > MOST_BYTES {
                    // What it was counted as may be more than it is.
                    *known = None;
                    return Err(format!(
                        "there is no room for another app: {} would take {} bytes",
                        holds.apps, holds.bytes
                    ));
                }
                *known = Some(holds);
                self.work.show(user, &key, &asked)
            }
            Body::KeepApps(asked) => {
                check_keep(&asked)?;
                *known = None;
                let own = app_key(&asked.system, "");
                let others = self.work.all(user).into_iter();
                let mut keys: BTreeSet<String> =
                    others.filter(|key| !key.starts_with(&own)).collect();
                keys.extend(asked.apps.iter().map(|app| app_key(&asked.system, app)));
                self.work.keep(user, &keys)
            }
            _ => Err("this is no request".to_owned()),
        }
    }
}

/// Serves whoever connects until the last of them is gone, and whoever started this for [`FIRST`]. The error
/// says why no program can connect any more.
pub fn serve(callers: &mut dyn Callers, work: Arc<dyn Work>) -> Result<(), TransportError> {
    let service = Arc::new(Service {
        work,
        ends: callers.closer(),
        state: Mutex::default(),
    });
    let mut first = Some(FIRST);
    std::thread::scope(|threads| loop {
        let (connection, who) = match callers.next(first) {
            Ok(next) => next,
            Err(TransportError::Closed | TransportError::Timeout) => return Ok(()),
            Err(why) => return Err(why),
        };
        first = None;
        if !service.enter() {
            continue;
        }
        let own = Arc::clone(&service);
        let begun = (std::thread::Builder::new())
            .name("dsx-admin".into())
            .spawn_scoped(threads, move || {
                own.converse(connection, who);
                own.leave();
            });
        if begun.is_err() {
            service.leave();
        }
    })
}

/// A program's end of a connection to the service.
pub struct Asks(Box<dyn Connection>);

impl Asks {
    /// Greets the service as `build`. Each answer is waited for `wait` long at most.
    pub fn new(
        mut connection: Box<dyn Connection>,
        build: &str,
        wait: Duration,
    ) -> Result<Self, String> {
        connection
            .send(&encode(Body::Hello(hello(build))))
            .map_err(|why| why.to_string())?;
        match Self::answered(&mut *connection, wait)? {
            Body::HelloAnswer(answer) if answer.refused.is_empty() => Ok(Self(connection)),
            Body::HelloAnswer(answer) => Err(answer.refused),
            _ => Err("the service answered something else".to_owned()),
        }
    }

    fn answered(connection: &mut dyn Connection, wait: Duration) -> Result<Body, String> {
        let frame = (connection.recv(Some(wait))).map_err(|why| why.to_string())?;
        decode(&frame).map_err(|why| why.to_string())
    }

    fn ask(&mut self, body: Body, wait: Duration) -> Result<Vec<String>, String> {
        (self.0.send(&encode(body))).map_err(|why| why.to_string())?;
        match Self::answered(&mut *self.0, wait)? {
            Body::Answer(answer) if answer.refused.is_empty() => Ok(answer.left),
            Body::Answer(answer) => Err(answer.refused),
            _ => Err("the service answered something else".to_owned()),
        }
    }

    /// `Ok` holds what could not be done and does not keep the programs from being used.
    pub fn show(&mut self, app: ShowApp, wait: Duration) -> Result<Vec<String>, String> {
        self.ask(Body::ShowApp(app), wait)
    }

    pub fn keep(&mut self, apps: KeepApps, wait: Duration) -> Result<Vec<String>, String> {
        self.ask(Body::KeepApps(apps), wait)
    }
}

#[cfg(test)]
#[path = "admin/tests.rs"]
mod tests;
