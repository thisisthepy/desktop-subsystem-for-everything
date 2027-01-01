//! Tells the host which apps each distribution has, and passes on what the host opens.
//!
//! The host's folders come and go by the same connection ([`crate::shares`]).
//!
//! It is one thread of the guest's first program. The folders and files that were looked at to
//! find the apps are the ones that are watched, so a package that is installed, updated or
//! removed wakes it by the files it changes, and nothing is looked at in between. The host is
//! told only of the apps that are not as they were.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::CString;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io;
use std::io::Write;
use std::ops::Deref;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use dsl_integration_protocol::{
    decode, encode, greet, App, Apps, AskPath, Body, OpenLink, Opened, FILES_LINK, LINK,
};
use dsx_files::folder::Passing;
use dsx_transport::{host_link, FrameSender};
use prost::Message;

use crate::door::{Asked, Asking, Door, AT_ONCE};
use crate::root::{path_of, Root};
use crate::shares::Shares;
use crate::tree::{Kind, Tree};
use crate::{apps, user, OPEN_READY, OPEN_SOCKET, SOCKETS};

/// The most bytes of apps in one message, which leaves room for one app more.
const MESSAGE: usize = 4 * 1024 * 1024;

/// A distribution that runs.
#[derive(Debug, Clone)]
pub struct Distribution {
    pub id: String,
    /// Where its disk is mounted for the guest's first program.
    pub root: PathBuf,
    /// Its systemd, by the number the first program knows it by.
    pub systemd: i32,
    /// Its default user as it started, or the first one that was set up since. The host's start
    /// menu has this user's own apps too.
    pub user: String,
    /// What it sees of the host's.
    pub shares: Arc<Shares>,
    /// Where its programs ask the host.
    pub asks: Option<Arc<Door>>,
}

/// The programs that wait for the host's answer, by the request's number.
#[derive(Debug, Default)]
struct Waiting {
    requests: u64,
    programs: HashMap<u64, Asking>,
}

/// Passes the host's answer on: `found`, or why there is nothing in `error`.
fn answer(waiting: &Mutex<Waiting>, request: u64, found: &str, error: &str) {
    let mut waiting = waiting.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(asking) = waiting.programs.remove(&request) {
        let how = if error.is_empty() {
            Ok(found)
        } else {
            Err(error)
        };
        asking.answer(how);
    }
}

/// Has the host answer `asking`.
fn ask_host(
    id: &str,
    mut asking: Asking,
    waiting: &Mutex<Waiting>,
    sender: &Mutex<Box<dyn FrameSender>>,
) -> bool {
    let asked = match asking.asked() {
        None => return true,
        Some(Err(why)) => {
            asking.answer(Err(&why));
            return true;
        }
        Some(Ok(asked)) => asked,
    };
    let request = {
        let mut waiting = waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.requests += 1;
        let request = waiting.requests;
        // Before the host is asked, so its answer finds who waits.
        waiting.programs.insert(request, asking);
        request
    };
    let distribution = id.to_owned();
    let path = |path, to_host| {
        Body::AskPath(AskPath {
            request,
            distribution: distribution.clone(),
            path,
            to_host,
        })
    };
    let body = match asked {
        Asked::ToHost(place) => path(place, true),
        Asked::ToGuest(of_host) => path(of_host, false),
        Asked::Open(url) => Body::OpenLink(OpenLink {
            request,
            distribution,
            url,
        }),
    };
    send(sender, body)
}

/// Can be read once something happened.
#[derive(Debug)]
struct Signal(OwnedFd);

impl Signal {
    fn new() -> io::Result<Signal> {
        // SAFETY: no pointers; the descriptor is this caller's alone.
        let signal = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if signal < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just made, and nobody else's.
        Ok(Signal(unsafe { OwnedFd::from_raw_fd(signal) }))
    }

    fn happened(&self) {
        let one = 1u64;
        // SAFETY: eight bytes that outlive the call. It wakes who waits, and one that is awake
        // already needs no more.
        unsafe { libc::write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }

    /// What happens from now on wakes again.
    fn seen(&self) {
        let mut count = 0u64;
        // SAFETY: room for eight bytes.
        unsafe { libc::read(self.0.as_raw_fd(), (&raw mut count).cast(), 8) };
    }
}

/// Kept by whatever may have files of a distribution open. The event is of the last one's end.
#[derive(Debug)]
struct Holds(Arc<Signal>);

impl Drop for Holds {
    fn drop(&mut self) {
        self.0.happened();
    }
}

/// A distribution, for a thread that may open files of it.
#[derive(Debug, Clone)]
struct Listed {
    one: Distribution,
    /// Raised to have its apps told as if it had just started.
    told_again: u64,
    /// Let go of after the rest.
    holds: Arc<Holds>,
}

impl Deref for Listed {
    type Target = Distribution;

    fn deref(&self) -> &Distribution {
        &self.one
    }
}

/// The distributions that run, for the threads that look at them.
struct List {
    now: Mutex<Vec<Listed>>,
    /// The list is another.
    changed: Signal,
}

impl List {
    fn new() -> io::Result<List> {
        Ok(List {
            now: Mutex::default(),
            changed: Signal::new()?,
        })
    }

    fn change(&self, change: impl FnOnce(&mut Vec<Listed>)) {
        change(&mut self.now.lock().unwrap_or_else(PoisonError::into_inner));
        self.changed.happened();
    }

    /// The list as it is, of which the next change wakes this thread again.
    fn now(&self) -> Vec<Listed> {
        // Before the list is read, so no change is missed.
        self.changed.seen();
        self.now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The default user of the distribution `id` is another.
    fn give_to(&self, id: &str, user: &str) {
        self.change(|all| {
            for one in all.iter_mut().filter(|one| one.id == id) {
                user.clone_into(&mut one.one.user);
            }
        });
    }

    /// The host shows the apps of the distribution `id` by other names.
    fn tell_again(&self, id: &str) {
        self.change(|all| {
            for one in all.iter_mut().filter(|one| one.id == id) {
                one.told_again += 1;
            }
        });
    }

    fn find(&self, id: &str) -> Option<Listed> {
        let now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        now.iter().find(|one| one.id == id).cloned()
    }
}

/// The thread that tells the host of the distributions there are.
pub struct Watch {
    list: Arc<List>,
    /// Something of this let go of a distribution's files.
    let_go: Arc<Signal>,
    /// What may still have files of one that ended, by its id.
    ended: Mutex<Vec<(String, Weak<Holds>)>>,
}

impl Watch {
    fn of(list: Arc<List>) -> io::Result<Watch> {
        Ok(Watch {
            list,
            let_go: Arc::new(Signal::new()?),
            ended: Mutex::default(),
        })
    }

    /// A distribution started.
    pub fn add(&self, distribution: Distribution) {
        let listed = Listed {
            one: distribution,
            told_again: 0,
            holds: Arc::new(Holds(Arc::clone(&self.let_go))),
        };
        self.list.change(|all| all.push(listed));
    }

    /// The distribution `id` ended. Its apps stay in the host's start menu, which starts it for
    /// them.
    pub fn remove(&self, id: &str) {
        let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        self.list.change(|all| {
            let gone = all.iter().filter(|one| one.id == id);
            ended.extend(gone.map(|one| (one.id.clone(), Arc::downgrade(&one.holds))));
            all.retain(|one| one.id != id);
        });
    }

    /// Whether a thread of this may still have files open of the distribution `id`, which ended.
    /// [`Watch::let_go`] says when to ask again.
    pub fn holds(&self, id: &str) -> bool {
        let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        ended.retain(|(_, holds)| holds.strong_count() > 0);
        ended.iter().any(|(one, _)| one == id)
    }

    /// Can be read once the files of a distribution were let go of, until [`Watch::heard`].
    pub fn let_go(&self) -> RawFd {
        self.let_go.0.as_raw_fd()
    }

    pub fn heard(&self) {
        self.let_go.seen();
    }
}

/// Starts the thread. From then on the first program has more than one thread, and a child of its
/// may use no lock that one of them may have held.
pub fn start() -> io::Result<Watch> {
    let list = Arc::new(List::new()?);
    let watch = Watch::of(Arc::clone(&list))?;
    std::thread::Builder::new()
        .name("integration".into())
        .spawn(move || {
            // Each time round is a connection; between two the thread sleeps until the host's
            // program listens again.
            while let Some(why) = connected(&list) {
                eprintln!("dsl-init: the host's start menu is not told of apps: {why}");
            }
        })?;
    Ok(watch)
}

/// Serves one connection. `None` when the kernel has no such link, or it cannot be waited for.
fn connected(distributions: &Arc<List>) -> Option<String> {
    let link = match host_link::wait_and_link(LINK) {
        Ok(link) => link?,
        Err(error) => {
            eprintln!("dsl-init: the host's start menu cannot be reached: {error}");
            return None;
        }
    };
    let socket = link.as_raw_fd();
    let mut connection = host_link::framed(link);
    if let Err(why) = greet(&mut *connection, crate::BUILD) {
        // This host's service was built from another definition: only another one can answer.
        eprintln!("dsl-init: the host's service refuses this guest: {why}");
        return None;
    }
    let Some(sender) = connection.try_clone_sender() else {
        return Some("the connection is of one way".into());
    };
    let sender = Arc::new(Mutex::new(sender));
    // Who waits still when this connection ends hears that the host is gone.
    let waiting = Arc::new(Mutex::new(Waiting::default()));
    let asked = {
        let (distributions, sender) = (Arc::clone(distributions), Arc::clone(&sender));
        let waiting = Arc::clone(&waiting);
        std::thread::Builder::new()
            .name("opening".into())
            .spawn(move || {
                while let Ok(frame) = connection.recv(None) {
                    match decode(&frame) {
                        Ok(Some(Body::Opened(opened))) => {
                            answer(&waiting, opened.request, "", &opened.error);
                        }
                        Ok(Some(Body::PathTold(told))) => {
                            answer(&waiting, told.request, &told.path, &told.error);
                        }
                        Ok(Some(body)) => pass_on(&distributions, body, &sender),
                        Ok(None) => {}
                        Err(why) => eprintln!("dsl-init: {why}"),
                    }
                }
                connection
            })
    };
    let asked = match asked {
        Ok(asked) => asked,
        Err(error) => return Some(error.to_string()),
    };
    let told = tell(distributions, socket, &sender, &waiting);
    // The other thread has the connection, and with it the socket that was waited on.
    if let Ok(mut connection) = asked.join() {
        connection.close();
    }
    Some(told.err().map_or("the host went away".into(), |error| {
        format!("the files cannot be watched: {error}")
    }))
}

fn send(sender: &Mutex<Box<dyn FrameSender>>, body: Body) -> bool {
    let mut sender = sender.lock().unwrap_or_else(PoisonError::into_inner);
    sender.send(&encode(body)).is_ok()
}

/// The files of one distribution that runs, and the apps of it that the host was told of.
struct Told {
    id: String,
    systemd: i32,
    told_again: u64,
    files: Watched,
    known: BTreeMap<String, u64>,
    asks: Option<Arc<Door>>,
    /// Let go of after the files.
    _holds: Arc<Holds>,
}

/// Sends the apps of each distribution as it starts, then their changes, and what its programs ask,
/// until the host goes away.
fn tell(
    list: &List,
    socket: RawFd,
    sender: &Mutex<Box<dyn FrameSender>>,
    waiting: &Mutex<Waiting>,
) -> io::Result<()> {
    let mut told: Vec<Told> = Vec::new();
    // Programs that came and have not said what they ask.
    let mut asking: Vec<(String, Asking)> = Vec::new();
    let mut is_another = true;
    loop {
        if is_another {
            let now = list.now();
            let is = |one: &Listed, told: &Told| {
                (&one.id, one.systemd, &one.user) == (&told.id, told.systemd, &told.files.user)
                    && one.told_again == told.told_again
            };
            told.retain(|told| now.iter().any(|one| is(one, told)));
            for one in &now {
                if told.iter().any(|told| is(one, told)) {
                    continue;
                }
                let mut files = match Watched::new(&one.root, &one.user) {
                    Ok(files) => files,
                    Err(why) => {
                        eprintln!("dsl-init: the apps of {} are not seen: {why}", one.id);
                        continue;
                    }
                };
                let found = files.apps();
                let known = found.iter().map(|(id, app)| (id.clone(), number(app)));
                let known = known.collect();
                for message in messages(&one.id, found.into_values().collect(), Vec::new(), true) {
                    if !send(sender, message) {
                        return Ok(());
                    }
                }
                told.push(Told {
                    id: one.id.clone(),
                    systemd: one.systemd,
                    told_again: one.told_again,
                    files,
                    known,
                    asks: one.asks.clone(),
                    _holds: Arc::clone(&one.holds),
                });
            }
        }
        let changed = (list.changed.0.as_raw_fd(), libc::POLLIN);
        // Nobody waits on a number below zero: that is a distribution of which no more are let in now.
        let door = |one: &Told| {
            let has_room = asking.iter().filter(|(id, _)| *id == one.id).count() < AT_ONCE;
            (one.asks.as_ref())
                .filter(|_| has_room)
                .map_or(-1, |door| door.fd())
        };
        let mut waits: Vec<libc::pollfd> = [(socket, libc::POLLRDHUP), changed]
            .into_iter()
            .chain((told.iter()).map(|one| (one.files.events.as_raw_fd(), libc::POLLIN)))
            .chain((told.iter()).map(|one| (door(one), libc::POLLIN)))
            .chain((asking.iter()).map(|(_, one)| (one.fd(), libc::POLLIN)))
            .map(|(fd, events)| libc::pollfd {
                fd,
                events,
                revents: 0,
            })
            .collect();
        // SAFETY: a list of this length, which lives through the call.
        if unsafe { libc::poll(waits.as_mut_ptr(), waits.len() as libc::nfds_t, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                is_another = false;
                continue;
            }
            return Err(error);
        }
        if waits[0].revents != 0 {
            return Ok(());
        }
        is_another = waits[1].revents != 0;
        let (doors, programs) = waits[2 + told.len()..].split_at(told.len());
        let before = std::mem::take(&mut asking);
        for ((id, one), wait) in before.into_iter().zip(programs) {
            if wait.revents == 0 {
                asking.push((id, one));
            } else if !ask_host(&id, one, waiting, sender) {
                return Ok(());
            }
        }
        for (one, _) in told.iter().zip(doors).filter(|(_, wait)| wait.revents != 0) {
            // One each time round: the others are still there then.
            let came = one.asks.as_ref().and_then(|door| door.next());
            asking.extend(came.map(|came| (one.id.clone(), came)));
        }
        for (one, wait) in told.iter_mut().zip(&waits[2..]) {
            if wait.revents == 0 || !one.files.changed()? {
                continue;
            }
            let found = one.files.apps();
            let (new, removed) = change(&mut one.known, found);
            if new.is_empty() && removed.is_empty() {
                continue;
            }
            for message in messages(&one.id, new, removed, false) {
                if !send(sender, message) {
                    return Ok(());
                }
            }
        }
    }
}

/// What an app is, in a number: enough to see that it changed, without its pictures in memory.
fn number(app: &App) -> u64 {
    let mut hasher = DefaultHasher::new();
    app.encode_to_vec().hash(&mut hasher);
    hasher.finish()
}

/// The apps of `found` that `known` has not or has otherwise, and those that are gone. `known`
/// is `found` afterwards.
fn change(
    known: &mut BTreeMap<String, u64>,
    found: BTreeMap<String, App>,
) -> (Vec<App>, Vec<String>) {
    let removed: Vec<String> = known
        .keys()
        .filter(|id| !found.contains_key(*id))
        .cloned()
        .collect();
    known.retain(|id, _| found.contains_key(id));
    let new = found
        .into_values()
        .filter(|app| {
            let number = number(app);
            known.insert(app.id.clone(), number) != Some(number)
        })
        .collect();
    (new, removed)
}

/// The messages that say one change, each of a size a frame takes.
fn messages(distribution: &str, apps: Vec<App>, removed: Vec<String>, whole: bool) -> Vec<Body> {
    let message = |removed, whole| Apps {
        distribution: distribution.to_owned(),
        apps: Vec::new(),
        removed,
        whole,
        more: false,
    };
    let mut all = vec![message(removed, whole)];
    let mut size = 0;
    for app in apps {
        let length = app.encoded_len();
        if size > 0 && size + length > MESSAGE {
            all.last_mut().expect("there is one").more = true;
            all.push(message(Vec::new(), false));
            size = 0;
        }
        size += length;
        all.last_mut().expect("there is one").apps.push(app);
    }
    all.into_iter().map(Body::Apps).collect()
}

/// A distribution's files, each folder of which is watched once something in it was looked at.
struct Watched {
    root: Root,
    user: String,
    events: OwnedFd,
    looked: RefCell<Looked>,
}

#[derive(Default)]
struct Looked {
    /// Folders whose names were listed.
    listed: BTreeSet<String>,
    /// Files that were read or looked for, there or not.
    asked: BTreeSet<String>,
    /// What is watched: the number the kernel gave, and the paths that folder was reached by.
    watches: HashMap<i32, BTreeSet<String>>,
    /// The folders that are watched already, by path.
    folders: BTreeSet<String>,
}

fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(at) => &path[..at],
    }
}

impl Watched {
    fn new(folder: &Path, user: &str) -> io::Result<Watched> {
        // SAFETY: no pointers; the descriptor is this caller's alone.
        let events = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if events < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Watched {
            root: Root::open(folder)?,
            user: user.to_owned(),
            // SAFETY: just made, and nobody else's.
            events: unsafe { OwnedFd::from_raw_fd(events) },
            looked: RefCell::default(),
        })
    }

    /// Looks for the distribution's apps, and watches everything that was looked at.
    fn apps(&mut self) -> BTreeMap<String, App> {
        let before = std::mem::take(&mut *self.looked.borrow_mut());
        let home = user::find(self, &self.user).home;
        let found = apps::apps(self, &home);
        // Watches that were not asked for again are of folders nothing depends on now.
        let looked = self.looked.borrow();
        for old in before.watches.keys() {
            if !looked.watches.contains_key(old) {
                // SAFETY: a watch of this descriptor's; one that ended by itself is an error
                // that says so.
                unsafe { libc::inotify_rm_watch(self.events.as_raw_fd(), *old) };
            }
        }
        found
    }

    /// Watches the folder at `path`, or the nearest one above it that is there. Before it is
    /// read, so no change falls between the two.
    fn watch(&self, path: &str) {
        let mut at = path;
        loop {
            if self.looked.borrow().folders.contains(at) {
                return;
            }
            let opened = self.root.at(at, libc::O_PATH | libc::O_DIRECTORY);
            let made = opened.ok().and_then(|folder| {
                let name = CString::new(path_of(&folder)).ok()?;
                let mask = libc::IN_CLOSE_WRITE
                    | libc::IN_CREATE
                    | libc::IN_DELETE
                    | libc::IN_MOVED_FROM
                    | libc::IN_MOVED_TO
                    | libc::IN_ATTRIB
                    | libc::IN_DELETE_SELF
                    | libc::IN_MOVE_SELF
                    | libc::IN_ONLYDIR;
                // SAFETY: a NUL-terminated path that outlives the call.
                let watch = unsafe {
                    libc::inotify_add_watch(self.events.as_raw_fd(), name.as_ptr(), mask)
                };
                (watch >= 0).then_some(watch)
            });
            if let Some(watch) = made {
                let mut looked = self.looked.borrow_mut();
                looked.folders.insert(at.to_owned());
                let paths = looked.watches.entry(watch).or_default();
                paths.insert(at.to_owned());
                return;
            }
            if at == "/" {
                return;
            }
            at = parent(at);
        }
    }

    /// Reads the events there are. Whether one of them is of something the apps depend on.
    fn changed(&self) -> io::Result<bool> {
        let mut changed = false;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            // SAFETY: a buffer of this length.
            let read = unsafe {
                libc::read(
                    self.events.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if read < 0 {
                let error = io::Error::last_os_error();
                return match error.kind() {
                    io::ErrorKind::WouldBlock => Ok(changed),
                    io::ErrorKind::Interrupted => continue,
                    _ => Err(error),
                };
            }
            let mut left = &buffer[..read as usize];
            while let Some((event, rest)) = Event::read(left) {
                changed |= self.looked.borrow().matters(&event);
                left = rest;
            }
        }
    }
}

/// `struct inotify_event`, and its name.
struct Event<'a> {
    watch: i32,
    mask: u32,
    name: &'a str,
}

impl Event<'_> {
    const HEAD: usize = 16;

    fn read(bytes: &[u8]) -> Option<(Event<'_>, &[u8])> {
        let word = |at: usize| Some(bytes.get(at..at + 4)?.try_into().expect("4 bytes"));
        let length = u32::from_ne_bytes(word(12)?) as usize;
        let name = bytes.get(Event::HEAD..Event::HEAD + length)?;
        let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
        let event = Event {
            watch: i32::from_ne_bytes(word(0)?),
            mask: u32::from_ne_bytes(word(4)?),
            name: std::str::from_utf8(name).unwrap_or_default(),
        };
        Some((event, &bytes[Event::HEAD + length..]))
    }
}

impl Looked {
    fn matters(&self, event: &Event<'_>) -> bool {
        // Events were lost, or a folder itself went.
        if event.mask & (libc::IN_Q_OVERFLOW | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
            return true;
        }
        let Some(folders) = self.watches.get(&event.watch) else {
            return false;
        };
        folders.iter().any(|folder| {
            let path = if folder == "/" {
                format!("/{}", event.name)
            } else {
                format!("{folder}/{}", event.name)
            };
            // A file is new once it was written; the names a package manager and an editor write
            // under first are not looked at by anybody.
            let is_folder = event.mask & libc::IN_ISDIR != 0;
            let begun = event.mask & libc::IN_CREATE != 0 && !is_folder;
            let passing = [".dpkg-new", ".dpkg-tmp", ".dpkg-old", ".tmp", "~"]
                .iter()
                .any(|end| event.name.ends_with(end))
                || event.name.contains(";");
            let listed = self.listed.contains(folder) && !passing && !begun;
            let below = format!("{path}/");
            let leads = |paths: &BTreeSet<String>| {
                paths
                    .range(below.clone()..)
                    .next()
                    .is_some_and(|next| next.starts_with(&below))
            };
            listed
                || self.asked.contains(&path)
                || self.listed.contains(&path)
                || leads(&self.asked)
                || leads(&self.listed)
        })
    }
}

impl Tree for Watched {
    fn read(&self, path: &str, most: usize) -> Option<Vec<u8>> {
        self.watch(parent(path));
        self.looked.borrow_mut().asked.insert(path.to_owned());
        self.root.read(path, most)
    }

    fn list(&self, path: &str) -> Vec<(String, Kind)> {
        self.watch(path);
        self.looked.borrow_mut().listed.insert(path.to_owned());
        self.root.list(path)
    }

    fn runs(&self, path: &str) -> bool {
        self.watch(parent(path));
        self.looked.borrow_mut().asked.insert(path.to_owned());
        self.root.runs(path)
    }
}

/// Passes a request of the host's on to the distribution it is for, on a thread of its own: an
/// app may be asked for while its distribution still starts.
fn pass_on(distributions: &Arc<List>, body: Body, sender: &Arc<Mutex<Box<dyn FrameSender>>>) {
    let (id, request) = match &body {
        Body::OpenApp(asked) => (asked.distribution.clone(), Some(asked.request)),
        Body::ChangeShares(asked) => (asked.distribution.clone(), Some(asked.request)),
        Body::UseDefaultUser(asked) => (asked.distribution.clone(), Some(asked.request)),
        Body::ServeFiles(asked) => (asked.distribution.clone(), None),
        Body::TellApps(asked) => return distributions.tell_again(&asked.distribution),
        _ => return,
    };
    let (distributions, answer) = (Arc::clone(distributions), Arc::clone(sender));
    let run = move || {
        let error = match distributions.find(&id) {
            Some(one) => match body {
                // It is the first program's to mount, for a distribution that starts too.
                Body::ChangeShares(asked) => {
                    (one.shares).change(one.systemd, &asked.removed, &asked.added)
                }
                Body::UseDefaultUser(asked) => {
                    distributions.give_to(&id, &asked.user);
                    let given = one.shares.give_to(one.systemd, &asked.user);
                    // The displays too, before the user's first shell opens.
                    given.and(ask(&one, Body::UseDefaultUser(asked)))
                }
                Body::ServeFiles(_) => serve_files(&one, &body),
                body => ask(&one, body),
            }
            .err()
            .unwrap_or_default(),
            None => format!("{id} does not run"),
        };
        match request {
            Some(request) => {
                send(&answer, Body::Opened(Opened { request, error }));
            }
            None if !error.is_empty() => eprintln!("dsl-init: {id}'s files: {error}"),
            None => {}
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("request".into())
        .spawn(run)
    {
        eprintln!("dsl-init: a request of the host's is lost: {error}");
    }
}

/// Where the distribution's systemd starts the program that does what is asked.
fn socket(distribution: &Distribution) -> Result<UnixStream, String> {
    let folder = format!("/proc/{}/root{SOCKETS}", distribution.systemd);
    wait_for_socket(Path::new(&folder))
        .map_err(|error| format!("{} does not start: {error}", distribution.id))
}

/// Has the distribution's file server serve the host over a connection that is opened here: no
/// program of a distribution can name another one to the host.
fn serve_files(distribution: &Distribution, body: &Body) -> Result<(), String> {
    let failed = |error: io::Error| format!("the host cannot be reached: {error}");
    let link = host_link::link(FILES_LINK)
        .map_err(failed)?
        .ok_or("the host shows no files of distributions")?;
    let mut link = File::from(link);
    link.write_all(&dsl_integration_protocol::whose_files(&distribution.id))
        .map_err(failed)?;
    Passing::new(socket(distribution)?)
        .send(&encode(body.clone()), Some(&link))
        .map_err(|error| error.to_string())
}

/// Has the program that the distribution's systemd starts do what `body` asks, and waits until it
/// did.
fn ask(distribution: &Distribution, body: Body) -> Result<(), String> {
    let mut connection = host_link::framed(socket(distribution)?.into());
    connection
        .send(&encode(body))
        .map_err(|error| error.to_string())?;
    let frame = connection
        .recv(None)
        .map_err(|_| format!("{} did not open it; its journal says why", distribution.id))?;
    match decode(&frame)? {
        Some(Body::Opened(opened)) if opened.error.is_empty() => Ok(()),
        Some(Body::Opened(opened)) => Err(opened.error),
        _ => Err("the distribution's answer is not one".into()),
    }
}

/// Connects to the socket in `folder` that systemd listens on. While the distribution starts it
/// is not there: the link beside it comes when it is, and the kernel says when a name comes.
fn wait_for_socket(folder: &Path) -> io::Result<UnixStream> {
    // SAFETY: no pointers; the descriptor is this caller's alone.
    let events = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if events < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just made, and nobody else's.
    let events = unsafe { OwnedFd::from_raw_fd(events) };
    let name = CString::new(folder.to_string_lossy().into_owned())?;
    // Watched before the look, so the link cannot come between the two.
    let mask = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_UNMOUNT;
    // SAFETY: a NUL-terminated path that outlives the call.
    if unsafe { libc::inotify_add_watch(events.as_raw_fd(), name.as_ptr(), mask) } < 0 {
        return Err(io::Error::last_os_error());
    }
    while std::fs::symlink_metadata(folder.join(OPEN_READY)).is_err() {
        let mut buffer = [0u8; 4096];
        // SAFETY: a buffer of this length.
        let read =
            unsafe { libc::read(events.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        let mut left = &buffer[..read.max(0) as usize];
        while let Some((event, rest)) = Event::read(left) {
            if event.mask & (libc::IN_DELETE_SELF | libc::IN_UNMOUNT | libc::IN_IGNORED) != 0 {
                return Err(io::Error::other("it stopped"));
            }
            left = rest;
        }
    }
    UnixStream::connect(folder.join(OPEN_SOCKET))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "[Desktop Entry]\nType=Application\nName=One\nExec=one\n";

    fn distribution(what: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dsl-watch-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("usr/share/applications")).unwrap();
        folder
    }

    fn ids(apps: &BTreeMap<String, App>) -> Vec<&str> {
        apps.keys().map(String::as_str).collect()
    }

    #[test]
    fn lfr5_a_package_wakes_the_watch_by_the_files_it_changes() {
        let folder = distribution("package");
        let mut watched = Watched::new(&folder, "ana").unwrap();
        assert!(watched.apps().is_empty());
        assert!(!watched.changed().unwrap());

        // As dpkg writes it: under another name first.
        let one = folder.join("usr/share/applications/one.desktop");
        let new = one.with_extension("desktop.dpkg-new");
        std::fs::write(&new, ENTRY).unwrap();
        assert!(!watched.changed().unwrap());
        std::fs::rename(&new, &one).unwrap();
        assert!(watched.changed().unwrap());
        assert_eq!(ids(&watched.apps()), ["one.desktop"]);

        std::fs::remove_file(&one).unwrap();
        assert!(watched.changed().unwrap());
        assert!(watched.apps().is_empty());

        // A folder that was not there: Flatpak's, which its first app makes.
        let export = folder.join("var/lib/flatpak/exports/share/applications");
        std::fs::create_dir_all(&export).unwrap();
        assert!(watched.changed().unwrap());
        assert!(watched.apps().is_empty());
        std::fs::write(export.join("two.desktop"), ENTRY).unwrap();
        assert!(watched.changed().unwrap());
        assert_eq!(ids(&watched.apps()), ["two.desktop"]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn l_fr13_a_distribution_that_starts_later_is_told_and_one_that_ended_is_not_watched() {
        use dsx_transport::memory::connection_pair;
        use dsx_transport::Connection;

        let folders = ["later-a", "later-b"].map(distribution);
        let start = |at: usize, systemd| Distribution {
            id: ["a", "b"][at].to_owned(),
            root: folders[at].clone(),
            systemd,
            user: "ana".into(),
            shares: Arc::new(Shares::make(&folders[at], "none", "ana", &[])),
            asks: None,
        };
        let list = Arc::new(List::new().unwrap());
        let watch = Watch::of(Arc::clone(&list)).unwrap();
        let (guest, mut host) = connection_pair();
        let sender = Mutex::new(guest.try_clone_sender().unwrap());
        let (ours, theirs) = UnixStream::pair().unwrap();
        watch.add(start(0, 7));
        let telling = {
            let list = Arc::clone(&list);
            std::thread::spawn(move || tell(&list, theirs.as_raw_fd(), &sender, &Mutex::default()))
        };
        let mut told = || match decode(&host.recv(None).unwrap()).unwrap() {
            Some(Body::Apps(apps)) => (apps.distribution, apps.whole),
            other => panic!("{other:?}"),
        };
        assert_eq!(told(), ("a".into(), true));
        watch.add(start(1, 8));
        assert_eq!(told(), ("b".into(), true));
        let kept = list.find("a").unwrap();
        watch.remove("a");
        assert!(list.find("a").is_none() && list.find("b").is_some());
        // Something here may still have its files open.
        assert!(watch.holds("a") && !watch.holds("b"));
        drop(kept);
        // Its first user was set up: their own apps are among its apps now.
        list.give_to("b", "bo");
        assert_eq!(told(), ("b".into(), true));
        // By then the thread let go of the other one, and said so.
        assert!(!watch.holds("a"));
        let mut waits = libc::pollfd {
            fd: watch.let_go(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one structure, which lives through the call.
        assert_eq!(unsafe { libc::poll(&mut waits, 1, 0) }, 1);
        watch.heard();
        // The host names it otherwise from now on.
        list.tell_again("b");
        assert_eq!(told(), ("b".into(), true));
        // It starts again, with another systemd.
        watch.add(start(0, 9));
        assert_eq!(told(), ("a".into(), true));
        drop(ours);
        telling.join().unwrap().unwrap();
        for folder in folders {
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    #[test]
    fn lfr5_only_what_changed_is_told() {
        let app = |id: &str, terminal| App {
            id: id.into(),
            terminal,
            ..App::default()
        };
        let list = |apps: &[App]| -> BTreeMap<String, App> {
            apps.iter()
                .map(|app| (app.id.clone(), app.clone()))
                .collect()
        };
        let mut known = BTreeMap::new();
        let first = change(&mut known, list(&[app("a", false), app("b", false)]));
        assert_eq!((first.0.len(), first.1.len()), (2, 0));
        let same = change(&mut known, list(&[app("a", false), app("b", false)]));
        assert_eq!((same.0.len(), same.1.len()), (0, 0));
        let (new, removed) = change(&mut known, list(&[app("a", true)]));
        assert_eq!(new, [app("a", true)]);
        assert_eq!(removed, ["b"]);
    }

    #[test]
    fn lfr5_a_long_list_goes_in_several_messages() {
        let app = |id: &str| App {
            id: id.into(),
            icons: vec![dsl_integration_protocol::Icon {
                image: Some(dsl_integration_protocol::icon::Image::Png(vec![
                    0;
                    MESSAGE / 2
                        + 1
                ])),
            }],
            ..App::default()
        };
        let sent = messages("d", vec![app("a"), app("b")], vec!["c".into()], true);
        let [Body::Apps(first), Body::Apps(second)] = &sent[..] else {
            panic!("{} messages", sent.len());
        };
        assert!(first.whole && first.more && first.removed == ["c"]);
        assert!(!second.whole && !second.more && second.apps[0].id == "b");
        // Even no app at all is said: the host may still have entries of an earlier time.
        assert_eq!(messages("d", Vec::new(), Vec::new(), true).len(), 1);
    }
}
