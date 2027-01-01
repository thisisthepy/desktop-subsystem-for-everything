//! Folders whose files a program beside the container opens for the kernel's process.
//!
//! A container keeps its programs from every folder it is not let into. On some hosts what it is
//! let into cannot change while it runs, and nowhere can a whole drive be let in on Windows, where
//! the host would write a new rule on each file of it. So the container is let into none of
//! these folders: a program with the user's rights ([`Offered`]) opens each file, sees that it is
//! below a folder that is offered now, and gives the kernel's process the open file. What is read
//! and written goes from there straight to the host. An open folder is not given, since a path
//! that begins at one may go up and out of what is offered: what it is and its names are told. A
//! folder that is taken away is closed on both sides at once, whatever the guest does.
//!
//! That program also says of a folder that the container is let into while it runs, whose files the
//! kernel's process opens itself ([`Offered::lend`]), as it does those of the folders it was started
//! with. Either is taken back only while no file of it is open ([`Offered::take_back`]).
//!
//! The kernel's process begins each connection. One of them [`FOLLOW`]s: over it the program says
//! which folder came and which went, and each is answered once it is so. Over the others the
//! kernel's process asks, a request and its answer at a time. All numbers are little-endian.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use dsx_transport::Closer;

use crate::passing::LONGEST;

use super::coming::{Bringing, Brought, NEWS, WANTS};
use super::host::{self, For};
use super::{
    errno, About, Change, Entry, Errno, LentDisk, Opened, Opener, Own, Passing, Shared, Shelf, FILE,
};

/// How much of an answer one message has. A longer answer goes in several.
const PART: usize = LONGEST - size_of::<u32>();

/// What an answer begins with in place of why it is none, when more of it follows.
const MORE: u32 = u32::MAX;

/// Opens a connection to the program that has the user's rights.
#[derive(Clone)]
pub struct Connect {
    open: Arc<dyn Fn() -> Result<Passing> + Send + Sync>,
    /// Returns once the program says that it listens again.
    returns: Option<Returns>,
}

type Returns = Arc<dyn Fn() -> Result<()> + Send + Sync>;

impl Connect {
    /// To a program that is there as long as the kernel's process is: its folders end with it.
    pub fn new(connect: impl Fn() -> Result<Passing> + Send + Sync + 'static) -> Connect {
        Connect {
            open: Arc::new(connect),
            returns: None,
        }
    }

    pub(super) fn begin(&self) -> Result<Passing> {
        (self.open)()
    }

    /// To a program that may come later than the kernel's process, and end and come again while
    /// that runs: `returns` sleeps until the program says that it listens. An error of it is the
    /// last: the program is not waited for any more.
    pub fn with_returns(
        mut self,
        returns: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> Connect {
        self.returns = Some(Arc::new(returns));
        self
    }
}

impl std::fmt::Debug for Connect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Connect")
    }
}

/// The first message of the connection the folders are told over.
const FOLLOW: &[u8] = b"follow";

/// What is told: a folder came, one went, and every one there was at the start was told. Then those
/// whose files the kernel's process opens itself: one came, and one is to go. An answer is what was
/// told, and an [`Errno`] after it when it did not become so.
const CAME: u8 = 1;
const GONE: u8 = 2;
const WHOLE: u8 = 3;
const LENT: u8 = 4;
const BACK: u8 = 5;
/// As [`CAME`], for a folder that is only read.
const CAME_TO_READ: u8 = 6;

const OPEN: u8 = 1;
const LOOK: u8 = 2;
const SPELLED: u8 = 3;
const MAKE: u8 = 4;
const REMOVE: u8 = 5;
const RENAME: u8 = 6;
const SPACE: u8 = 7;
const CHANGE: u8 = 8;
const CHANGE_OPEN: u8 = 9;
const LIST: u8 = 10;
const SYNC: u8 = 11;
const SHOW_LINKS: u8 = 12;
const LINK_TEXT: u8 = 13;
const MAKE_LINK: u8 = 14;
const LINK: u8 = 15;

/// What a [`Change`] changes.
const LENGTH: u8 = 0;
const ROOM: u8 = 1;
const TIMES: u8 = 2;
const READ_ONLY: u8 = 3;
/// Added to [`TIMES`] for each of the two that is given.
const READ: u8 = 0x10;
const CHANGED: u8 = 0x20;

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is asked of a folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Request<'a> {
    what: u8,
    how: u8,
    folder: u32,
    id: u64,
    numbers: [i64; 2],
    path: &'a str,
    other: &'a str,
}

impl<'a> Request<'a> {
    fn bytes(&self) -> Vec<u8> {
        let mut bytes = vec![self.what, self.how];
        bytes.extend(self.folder.to_le_bytes());
        bytes.extend(self.id.to_le_bytes());
        for number in self.numbers {
            bytes.extend(number.to_le_bytes());
        }
        bytes.extend((self.path.len() as u32).to_le_bytes());
        bytes.extend(self.path.as_bytes());
        bytes.extend(self.other.as_bytes());
        bytes
    }

    fn parse(bytes: &'a [u8]) -> Option<Request<'a>> {
        let mut rest = Rest(bytes);
        let [what, how] = rest.take()?;
        let (folder, id) = (u32::from_le_bytes(rest.take()?), rest.number()?);
        let numbers = [rest.number()? as i64, rest.number()? as i64];
        let length = u32::from_le_bytes(rest.take()?) as usize;
        let (path, other) = rest.0.split_at_checked(length)?;
        Some(Request {
            what,
            how,
            folder,
            id,
            numbers,
            path: std::str::from_utf8(path).ok()?,
            other: std::str::from_utf8(other).ok()?,
        })
    }

    fn with(self, change: Change) -> Self {
        let stays = |time: Option<i64>, mark| (time.unwrap_or(0), time.map_or(0, |_| mark));
        let (how, numbers) = match change {
            Change::Length(size) => (LENGTH, [size as i64, 0]),
            Change::Room(at, length) => (ROOM, [at as i64, length as i64]),
            Change::Times(read, changed) => {
                let ((read, a), (changed, b)) = (stays(read, READ), stays(changed, CHANGED));
                (TIMES | a | b, [read, changed])
            }
            Change::ReadOnly(on) => (READ_ONLY, [on.into(), 0]),
        };
        Request {
            how,
            numbers,
            ..self
        }
    }

    /// Whether something of the folder may be another than before once this is answered. What is not
    /// known here counts as well.
    fn changes(&self) -> bool {
        match self.what {
            OPEN => ![For::Looking, For::Reading, For::ReadingDirect]
                .into_iter()
                .any(|purpose| purpose as u8 == self.how),
            LOOK | SPELLED | SPACE | LIST | SYNC | SHOW_LINKS | LINK_TEXT => false,
            _ => true,
        }
    }

    fn change(&self) -> Option<Change> {
        let [first, second] = self.numbers;
        let given = |mark, time| (self.how & mark != 0).then_some(time);
        Some(match self.how & 0xf {
            LENGTH => Change::Length(first as u64),
            ROOM => Change::Room(first as u64, second as u64),
            TIMES => Change::Times(given(READ, first), given(CHANGED, second)),
            READ_ONLY => Change::ReadOnly(first != 0),
            _ => return None,
        })
    }
}

/// What is left of a message.
struct Rest<'a>(&'a [u8]);

impl Rest<'_> {
    fn take<const COUNT: usize>(&mut self) -> Option<[u8; COUNT]> {
        let (taken, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*taken)
    }

    fn number(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    fn about(&mut self) -> Option<About> {
        let mut half = || self.take().map(u32::from_le_bytes);
        let [kind, links, read_only, folds] = [half()?, half()?, half()?, half()?];
        let mode = half()?;
        Some(About {
            kind,
            links,
            read_only,
            folds,
            mode,
            rest: 0,
            id: self.number()?,
            born: self.number()? as i64,
            read: self.number()? as i64,
            changed: self.number()? as i64,
            size: self.number()?,
        })
    }

    fn entry(&mut self) -> Option<Entry> {
        let id = self.number()?;
        let kind = u32::from_le_bytes(self.take()?);
        let length = u32::from_le_bytes(self.take()?) as usize;
        let (name, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        let name = String::from_utf8(name.to_vec()).ok()?;
        Some(Entry { id, kind, name })
    }
}

fn write_entry(entry: &Entry, into: &mut Vec<u8>) {
    into.extend(entry.id.to_le_bytes());
    into.extend(entry.kind.to_le_bytes());
    into.extend((entry.name.len() as u32).to_le_bytes());
    into.extend(entry.name.as_bytes());
}

fn write_about(about: &About, into: &mut Vec<u8>) {
    for half in [
        about.kind,
        about.links,
        about.read_only,
        about.folds,
        about.mode,
    ] {
        into.extend(half.to_le_bytes());
    }
    into.extend(about.id.to_le_bytes());
    for time in [about.born, about.read, about.changed] {
        into.extend(time.to_le_bytes());
    }
    into.extend(about.size.to_le_bytes());
}

/// One folder that is offered.
struct Share {
    number: u32,
    name: String,
    /// Nothing in it is changed.
    only_read: bool,
    /// `None` once it was taken away. Whoever answers a request about it holds this until the
    /// answer is sent.
    own: RwLock<Option<Own>>,
}

/// What is asked for: bytes, and an open file with them, or why it is not given.
type Answer = std::result::Result<(Vec<u8>, Option<File>), Errno>;

/// Something a follower is told.
struct Told {
    bytes: Vec<u8>,
    /// Told why it did not become so there, and dropped once it is, or the follower has gone.
    done: Sender<Errno>,
}

/// The folders a program offers the kernel's process, which it opens the files of.
#[derive(Default)]
pub struct Offered(Mutex<State>);

/// Whom to tell that a kernel's process has the folders ([`Offered::when_followed`]).
type Followed = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    shares: Vec<Arc<Share>>,
    /// The folders the kernel's process opens itself, by name, and where each is.
    lent: Vec<(String, PathBuf)>,
    /// The files of those whose content comes a piece at a time.
    brought: Brought,
    /// The number of the last one, which no other has afterwards.
    last: u32,
    /// The kernel's processes that are told of them: one, as a rule.
    followers: Vec<Sender<Told>>,
    /// A kernel's process had every folder there was, at least once.
    followed: bool,
    when_followed: Option<Followed>,
    /// What ends each connection that is served now.
    served: HashMap<u64, Closer>,
    next: u64,
    /// The kernel's process ended.
    over: bool,
}

impl State {
    /// Has whoever follows told. They are waited for with what this gives, once the lock is let
    /// go of; whoever is told next hears of it after this.
    fn tell(&mut self, bytes: &[u8]) -> Receiver<Errno> {
        let (done, waits) = channel();
        self.followers.retain(|follower| {
            let told = Told {
                bytes: bytes.to_vec(),
                done: done.clone(),
            };
            follower.send(told).is_ok()
        });
        waits
    }
}

/// Returns once every follower has it so, or has gone, or said why it is not so there.
fn wait(told: Receiver<Errno>) -> Result<()> {
    // The wait ends with the last sender.
    match told.into_iter().last() {
        None => Ok(()),
        Some(errno::EBUSY) => Err(ErrorKind::ResourceBusy.into()),
        Some(errno::EEXIST) => Err(ErrorKind::AlreadyExists.into()),
        Some(why) => Err(Error::other(format!(
            "the kernel's process says error {why}"
        ))),
    }
}

/// How it is told that a folder is offered.
fn came(share: &Share) -> Vec<u8> {
    let what = if share.only_read { CAME_TO_READ } else { CAME };
    of_share(what, share)
}

/// How `what` is told of a folder that is offered.
fn of_share(what: u8, share: &Share) -> Vec<u8> {
    [
        &[what][..],
        &share.number.to_le_bytes()[..],
        share.name.as_bytes(),
    ]
    .concat()
}

/// How it is told that the kernel's process has the folder at `path` by `name`.
fn of_lent(name: &str, path: &str) -> Vec<u8> {
    let length = (name.len() as u32).to_le_bytes();
    [&[LENT][..], &length[..], name.as_bytes(), path.as_bytes()].concat()
}

impl Told {
    /// Tells it, and waits until it is so there, or cannot be.
    fn tell(self, follower: &mut Passing) -> Result<()> {
        follower.send(&self.bytes, None)?;
        let (answer, _) = follower.receive()?.ok_or(ErrorKind::UnexpectedEof)?;
        if let Some(why) = answer.get(1..).and_then(|why| why.first_chunk()) {
            // Whoever told it may not wait for it any more.
            let _ = self.done.send(Errno::from_le_bytes(*why));
        }
        Ok(())
    }
}

impl Offered {
    pub fn new() -> Offered {
        Offered::default()
    }

    /// Offers the folder at `path`, or every drive ([`super::EVERY_DRIVE`]), under the name the
    /// guest mounts it by. A kernel that runs has it when this returns. The folder itself is
    /// looked at first when a file of it is asked for.
    pub fn add(&self, name: &str, path: &Path) -> Result<()> {
        self.offer(name, path, false)
    }

    /// As [`Offered::add`], for a folder whose files are read and never changed. Each is given open
    /// for reading alone. Where an open file is given whole (Linux and macOS), its times and whether
    /// it may be written can be changed through that by its owner; the kernel's process refuses
    /// this itself, as it is the only one there that could.
    pub fn add_to_read(&self, name: &str, path: &Path) -> Result<()> {
        self.offer(name, path, true)
    }

    /// Lends the kernel's process a disk that this program has open, by the folder `name`, in which it is
    /// `/disk` and nothing else is. That process cannot open the file or the device itself, and has it no
    /// longer once [`Offered::remove`] returns.
    pub fn lend_disk(&self, name: &str, disk: LentDisk) -> Result<()> {
        let only_read = !disk.is_written();
        self.offer_own(name, Own::of_disk(disk), only_read)
    }

    fn offer(&self, name: &str, path: &Path, only_read: bool) -> Result<()> {
        self.offer_own(name, Own::unseen(path)?, only_read)
    }

    fn offer_own(&self, name: &str, own: Own, only_read: bool) -> Result<()> {
        let told = {
            let mut state = lock(&self.0);
            if state.shares.iter().any(|share| share.name == name) {
                return Err(ErrorKind::AlreadyExists.into());
            }
            state.last += 1;
            let share = Arc::new(Share {
                number: state.last,
                name: name.to_owned(),
                only_read,
                own: RwLock::new(Some(own)),
            });
            state.shares.push(Arc::clone(&share));
            state.tell(&came(&share))
        };
        wait(told)
    }

    /// Takes the folder `name` away. When this returns, no file of it is given any more, and a
    /// kernel that runs has closed those it had open. Whether it was there.
    pub fn remove(&self, name: &str) -> bool {
        let share = {
            let shares = &mut lock(&self.0).shares;
            let at = shares.iter().position(|share| share.name == name);
            at.map(|at| shares.remove(at))
        };
        let Some(share) = share else {
            return false;
        };
        // What is being answered is sent first, so nothing is given after this.
        *share.own.write().unwrap_or_else(PoisonError::into_inner) = None;
        let told = lock(&self.0).tell(&of_share(GONE, &share));
        // No follower refuses this.
        let _ = wait(told);
        lock(&self.0).brought.remove_all(name);
        true
    }

    /// Has the kernel's process open the files of the folder at `path` itself, by the name the guest
    /// mounts it by. That process may do in it what the host lets it, so its container is let into
    /// the folder before. A kernel that runs has it when this returns.
    pub fn lend(&self, name: &str, path: &Path) -> Result<()> {
        let path = std::path::absolute(path)?;
        let text = path.to_str().ok_or(ErrorKind::InvalidInput)?;
        let told = {
            let mut state = lock(&self.0);
            let known = state.lent.iter().map(|(name, _)| name);
            let known = known.chain(state.shares.iter().map(|share| &share.name));
            if known.into_iter().any(|known| known == name) {
                return Err(ErrorKind::AlreadyExists.into());
            }
            let told = state.tell(&of_lent(name, text));
            state.lent.push((name.to_owned(), path));
            told
        };
        wait(told).inspect_err(|_| {
            lock(&self.0).lent.retain(|(known, _)| known != name);
        })
    }

    /// Has the content of the file at `path` of the folder `folder`, lent or offered, brought by `by` as the
    /// kernel's process reads it. `path` begins with a `/`. It is said before the kernel's process has the
    /// folder, and holds until the folder is taken back or removed: nothing has the file open then.
    pub fn bring(&self, folder: &str, path: &str, by: Arc<Bringing>) {
        lock(&self.0).brought.add(folder, path, by);
    }

    /// Nobody brings the files of the folder `folder` any more, which no kernel's process got.
    pub fn bring_no_more(&self, folder: &str) {
        lock(&self.0).brought.remove_all(folder);
    }

    /// Has the kernel's process let go of the folder `name`, one it was lent or was started with.
    /// When this returns it opens no file there any more. While a file of it is open nothing
    /// changes, and the error is [`ErrorKind::ResourceBusy`].
    pub fn take_back(&self, name: &str) -> Result<()> {
        let told = lock(&self.0).tell(&[&[BACK][..], name.as_bytes()].concat());
        wait(told)?;
        let mut state = lock(&self.0);
        state.lent.retain(|(known, _)| known != name);
        state.brought.remove_all(name);
        Ok(())
    }

    /// Has `tell` called each time a kernel's process has every folder that is offered, and now
    /// when one had already.
    pub fn when_followed(&self, tell: impl Fn() + Send + Sync + 'static) {
        let tell: Followed = Arc::new(tell);
        let already = {
            let mut state = lock(&self.0);
            state.when_followed = Some(Arc::clone(&tell));
            state.followed
        };
        if already {
            tell();
        }
    }

    /// Ends every connection, and serves none from now on: the kernel's process has ended, also
    /// when another program still has its end of one.
    pub fn end(&self) {
        let mut state = lock(&self.0);
        state.over = true;
        state.followers.clear();
        state.brought.end();
        for (_, closer) in state.served.drain() {
            closer.close();
        }
    }

    /// Answers one connection of the kernel's process, with the rights of whoever calls this,
    /// until it ends. The other end is not trusted: it may ask only for files below a folder
    /// that is offered, by names that lead nowhere else.
    pub fn serve(&self, mut connection: Passing) -> Result<()> {
        let closer = connection.closer()?;
        let number = {
            let mut state = lock(&self.0);
            if state.over {
                return Ok(());
            }
            state.next += 1;
            let number = state.next;
            state.served.insert(number, closer);
            number
        };
        let done = self.answer_all(&mut connection);
        lock(&self.0).served.remove(&number);
        done
    }

    fn answer_all(&self, connection: &mut Passing) -> Result<()> {
        while let Some((request, file)) = connection.receive()? {
            if request == FOLLOW {
                return self.lead(connection);
            }
            if request.starts_with(NEWS) || request.starts_with(WANTS) {
                let found = lock(&self.0).brought.find(&request);
                // Nobody brings it: the connection ends, and says so.
                return match found {
                    None => Ok(()),
                    Some((by, reader, true)) => by.tell(reader, connection),
                    Some((by, reader, false)) => by.hear(reader, connection),
                };
            }
            self.answer(&request, file, |answer| give(connection, answer))?;
        }
        Ok(())
    }

    /// Tells a follower which folders there are, and then of each that comes or goes, on the
    /// caller's thread. Nobody else waits for its answers with a lock held.
    fn lead(&self, connection: &mut Passing) -> Result<()> {
        let (follower, told) = channel();
        {
            // Nothing comes or goes between the list and what is told after it.
            let mut state = lock(&self.0);
            if state.over {
                return Ok(());
            }
            // Nobody waits for these.
            let (done, _) = channel();
            let shares = state.shares.iter().map(|share| came(share));
            let lent =
                (state.lent.iter()).filter_map(|(name, path)| Some(of_lent(name, path.to_str()?)));
            for bytes in shares.chain(lent).chain([vec![WHOLE]]) {
                let done = done.clone();
                let _ = follower.send(Told { bytes, done });
            }
            state.followers.push(follower);
        }
        told.into_iter().try_for_each(|one| {
            let whole = one.bytes == [WHOLE];
            one.tell(connection)?;
            if whole {
                let tell = {
                    let mut state = lock(&self.0);
                    state.followed = true;
                    state.when_followed.clone()
                };
                if let Some(tell) = tell {
                    tell();
                }
            }
            Ok(())
        })
    }

    /// Has `give` send the answer to `request`. The folder it is about is not taken away before
    /// that is done.
    fn answer<T>(&self, request: &[u8], file: Option<File>, give: impl FnOnce(Answer) -> T) -> T {
        let Some(request) = Request::parse(request) else {
            return give(Err(errno::EINVAL));
        };
        let share = (lock(&self.0).shares.iter())
            .find(|share| share.number == request.folder)
            .cloned();
        let Some(share) = share else {
            return give(Err(errno::EIO));
        };
        let own = share.own.read().unwrap_or_else(PoisonError::into_inner);
        give(match &*own {
            Some(_) if share.only_read && request.changes() => Err(errno::EROFS),
            Some(own) => answer(own, &request, file),
            None => Err(errno::EIO),
        })
    }
}

/// Sends an answer, in as many messages as it takes.
fn give(connection: &mut Passing, answer: Answer) -> Result<()> {
    let (bytes, file) = match answer {
        Ok(answer) => answer,
        Err(why) => return connection.send(&why.to_le_bytes(), None),
    };
    let mut rest = &bytes[..];
    while let Some((part, after)) = rest.split_at_checked(PART).filter(|(_, it)| !it.is_empty()) {
        connection.send(&[&MORE.to_le_bytes()[..], part].concat(), None)?;
        rest = after;
    }
    connection.send(&[&0u32.to_le_bytes()[..], rest].concat(), file.as_ref())
}

/// What `own` answers. An open folder is never given: whoever has one may go up from it, past
/// the folder that is offered. What it is and its names are said instead.
fn answer(own: &Own, request: &Request<'_>, file: Option<File>) -> Answer {
    let (path, kind) = (request.path, u32::from(request.how));
    let mut bytes = Vec::new();
    match request.what {
        OPEN => {
            let purpose = [
                For::Looking,
                For::Reading,
                For::Writing,
                For::Both,
                For::Direct,
                For::ReadingDirect,
            ]
            .into_iter()
            .find(|purpose| *purpose as u8 == request.how)
            .ok_or(errno::EINVAL)?;
            let opened = own.open(path, purpose)?;
            write_about(&opened.about, &mut bytes);
            bytes.extend(opened.drive.to_le_bytes());
            bytes.extend(opened.sector.to_le_bytes());
            let given = opened.about.kind == FILE && !matches!(purpose, For::Looking);
            return Ok((bytes, opened.file.filter(|_| given)));
        }
        LOOK => write_about(&own.look(path)?, &mut bytes),
        SPELLED => bytes.push(own.is_spelled(path)?.into()),
        MAKE => write_about(&own.make(path, kind)?, &mut bytes),
        REMOVE => own.remove(path, kind)?,
        RENAME => own.rename(path, request.other, request.how != 0)?,
        SPACE => {
            let (total, free) = own.space(path)?;
            bytes.extend(total.to_le_bytes());
            bytes.extend(free.to_le_bytes());
        }
        LIST => {
            for entry in own.list(path, request.id)? {
                write_entry(&entry, &mut bytes);
            }
        }
        SYNC => own.sync(path, request.id)?,
        SHOW_LINKS => own.show_links(path)?,
        LINK_TEXT => bytes.extend(own.link_text(path)?.as_bytes()),
        MAKE_LINK => write_about(&own.make_link(path, request.other)?, &mut bytes),
        LINK => own.link(path, request.other)?,
        CHANGE => own.change(path, request.id, request.change().ok_or(errno::EINVAL)?)?,
        CHANGE_OPEN => {
            let file = file.ok_or(errno::EBADF)?;
            own.has(&file, path)?;
            own.change_open(&file, path, request.change().ok_or(errno::EINVAL)?)?;
        }
        _ => return Err(errno::EINVAL),
    }
    Ok((bytes, None))
}

impl Own {
    /// Fails when `file`, which was opened by `path`, is not in this folder.
    fn has(&self, file: &File, path: &str) -> std::result::Result<(), Errno> {
        // The path stands at this folder, or at the drive it names.
        self.below(path)?.ok_or(errno::EACCES)?.place.check(file)
    }
}

/// Puts what the other end tells into `shelf`: what there is now before this returns, and what
/// comes and goes after it on a thread that sleeps until it is told. Where the other end may come
/// later or again ([`Connect::with_returns`]), there is nothing now when it is not there, and the
/// thread waits for it.
pub(super) fn follow(connect: Connect, shelf: Arc<Shelf>) -> Result<()> {
    let _ = shelf.connect.set(connect.clone());
    let mut heard = match (Following::begin(&connect, &shelf), &connect.returns) {
        (Ok(heard), _) => Some(heard),
        (Err(why), None) => return Err(why),
        (Err(_), Some(_)) => {
            // What was told before the other end broke off.
            shelf.remove(|_| true);
            None
        }
    };
    std::thread::Builder::new()
        .name("shared folders".into())
        .spawn(move || loop {
            if let Some(mut heard) = heard.take() {
                while hear(&mut heard.connection, &heard.asking, &shelf).is_ok() {}
                // Whoever could take them away is gone, and so are they.
                shelf.remove(|_| true);
            }
            match connect.returns.as_ref().map(|returns| returns()) {
                None => return,
                Some(Err(why)) => {
                    eprintln!("the shared folders are not waited for any more: {why}");
                    return;
                }
                Some(Ok(())) => {}
            }
            match Following::begin(&connect, &shelf) {
                Ok(again) => heard = Some(again),
                // It said so and ended since: it is waited for again.
                Err(_) => shelf.remove(|_| true),
            }
        })
        .map(drop)
}

/// The connection the folders are told over, once every one there was at its start was told.
struct Following {
    connection: Passing,
    asking: Arc<Asking>,
}

impl Following {
    fn begin(connect: &Connect, shelf: &Shelf) -> Result<Following> {
        let mut connection = (connect.open)()?;
        connection.send(FOLLOW, None)?;
        let asking = Arc::new(Asking {
            connect: connect.clone(),
            idle: Mutex::new(Vec::new()),
        });
        while hear(&mut connection, &asking, shelf)? != WHOLE {}
        Ok(Following { connection, asking })
    }
}

fn hear(connection: &mut Passing, asking: &Arc<Asking>, shelf: &Shelf) -> Result<u8> {
    let (told, _) = connection.receive()?.ok_or(ErrorKind::UnexpectedEof)?;
    let (&what, rest) = told.split_first().ok_or(ErrorKind::InvalidData)?;
    let text = |bytes: &[u8]| {
        String::from_utf8(bytes.to_vec()).map_err(|_| Error::from(ErrorKind::InvalidData))
    };
    let mut done = Ok(());
    match what {
        WHOLE => {}
        BACK => done = shelf.take_back(&text(rest)?),
        CAME | CAME_TO_READ | GONE | LENT => {
            let (number, rest) = rest.split_first_chunk().ok_or(ErrorKind::InvalidData)?;
            let number = u32::from_le_bytes(*number);
            match what {
                CAME | CAME_TO_READ => shelf.add(Shared {
                    name: text(rest)?,
                    opener: Arc::new(Remote {
                        asking: Arc::clone(asking),
                        folder: number,
                        only_read: what == CAME_TO_READ,
                    }),
                    offered: Some(number),
                }),
                GONE => shelf.remove(|known| known == number),
                _ => {
                    let (name, path) =
                        (rest.split_at_checked(number as usize)).ok_or(ErrorKind::InvalidData)?;
                    done = shelf.lend(text(name)?, Path::new(&text(path)?));
                }
            }
        }
        _ => return Err(ErrorKind::InvalidData.into()),
    }
    match done {
        Ok(()) => connection.send(&[what], None)?,
        Err(why) => connection.send(&[&[what][..], &why.to_le_bytes()[..]].concat(), None)?,
    }
    Ok(what)
}

/// The connections the files are asked for over.
struct Asking {
    connect: Connect,
    /// Those nobody asks over now: as many as were ever asked over at once.
    idle: Mutex<Vec<Passing>>,
}

impl Asking {
    fn ask(&self, request: &Request<'_>, file: Option<&File>) -> Answer {
        let asked = || -> Result<Answer> {
            let idle = lock(&self.idle).pop();
            let mut connection = match idle {
                Some(connection) => connection,
                None => (self.connect.open)()?,
            };
            connection.send(&request.bytes(), file)?;
            let mut whole = Vec::new();
            let answer = loop {
                let gone = || Error::from(ErrorKind::UnexpectedEof);
                let (part, file) = connection.receive()?.ok_or_else(gone)?;
                let (why, bytes) = part.split_first_chunk().ok_or(ErrorKind::InvalidData)?;
                match u32::from_le_bytes(*why) {
                    why @ (0 | MORE) => {
                        whole.extend_from_slice(bytes);
                        if why == 0 {
                            break Ok((whole, file));
                        }
                    }
                    why => break Err(why),
                }
            };
            lock(&self.idle).push(connection);
            Ok(answer)
        };
        // The other end is gone: so are its folders.
        asked().map_err(|_| errno::EIO)?
    }
}

/// A folder of the program beside the container.
struct Remote {
    asking: Arc<Asking>,
    folder: u32,
    only_read: bool,
}

impl Remote {
    fn request<'a>(&self, what: u8, how: u8, path: &'a str) -> Request<'a> {
        Request {
            what,
            how,
            folder: self.folder,
            path,
            ..Request::default()
        }
    }

    fn ask(&self, what: u8, how: u8, path: &str) -> std::result::Result<Vec<u8>, Errno> {
        let request = self.request(what, how, path);
        self.asking.ask(&request, None).map(|(bytes, _)| bytes)
    }

    fn about(&self, what: u8, how: u8, path: &str) -> std::result::Result<About, Errno> {
        let bytes = self.ask(what, how, path)?;
        Rest(&bytes).about().ok_or(errno::EIO)
    }
}

impl Opener for Remote {
    fn open(&self, path: &str, purpose: For) -> std::result::Result<Opened, Errno> {
        let request = self.request(OPEN, purpose as u8, path);
        let (bytes, file) = self.asking.ask(&request, None)?;
        let mut rest = Rest(&bytes);
        let (about, drive) = (rest.about().zip(rest.number())).ok_or(errno::EIO)?;
        let sector = rest.number().ok_or(errno::EIO)?;
        Ok(Opened {
            file,
            drive,
            about,
            sector,
        })
    }

    fn look(&self, path: &str) -> std::result::Result<About, Errno> {
        self.about(LOOK, 0, path)
    }

    fn is_spelled(&self, path: &str) -> std::result::Result<bool, Errno> {
        Ok(self.ask(SPELLED, 0, path)?.first() == Some(&1))
    }

    fn make(&self, path: &str, kind: u32) -> std::result::Result<About, Errno> {
        self.about(MAKE, kind as u8, path)
    }

    fn remove(&self, path: &str, kind: u32) -> std::result::Result<(), Errno> {
        self.ask(REMOVE, kind as u8, path).map(drop)
    }

    fn rename(&self, from: &str, to: &str, replace: bool) -> std::result::Result<(), Errno> {
        let request = Request {
            other: to,
            ..self.request(RENAME, replace.into(), from)
        };
        self.asking.ask(&request, None).map(drop)
    }

    fn space(&self, path: &str) -> std::result::Result<(u64, u64), Errno> {
        let bytes = self.ask(SPACE, 0, path)?;
        let mut rest = Rest(&bytes);
        (rest.number().zip(rest.number())).ok_or(errno::EIO)
    }

    fn list(&self, path: &str, id: u64) -> std::result::Result<Vec<Entry>, Errno> {
        let request = Request {
            id,
            ..self.request(LIST, 0, path)
        };
        let (bytes, _) = self.asking.ask(&request, None)?;
        let mut rest = Rest(&bytes);
        let mut entries = Vec::new();
        while !rest.0.is_empty() {
            entries.push(rest.entry().ok_or(errno::EIO)?);
        }
        Ok(entries)
    }

    fn entries(
        &self,
        _folder: &File,
        _path: &str,
        _drive: u64,
    ) -> std::result::Result<Vec<Entry>, Errno> {
        // An open folder is never given, so nobody has one of these to list.
        Err(errno::EIO)
    }

    fn show_links(&self, drives: &str) -> std::result::Result<(), Errno> {
        self.ask(SHOW_LINKS, 0, drives).map(drop)
    }

    fn link_text(&self, path: &str) -> std::result::Result<String, Errno> {
        String::from_utf8(self.ask(LINK_TEXT, 0, path)?).map_err(|_| errno::EIO)
    }

    fn make_link(&self, path: &str, text: &str) -> std::result::Result<About, Errno> {
        let request = Request {
            other: text,
            ..self.request(MAKE_LINK, 0, path)
        };
        let (bytes, _) = self.asking.ask(&request, None)?;
        Rest(&bytes).about().ok_or(errno::EIO)
    }

    fn link(&self, from: &str, to: &str) -> std::result::Result<(), Errno> {
        let request = Request {
            other: to,
            ..self.request(LINK, 0, from)
        };
        self.asking.ask(&request, None).map(drop)
    }

    fn sync(&self, path: &str, id: u64) -> std::result::Result<(), Errno> {
        let request = Request {
            id,
            ..self.request(SYNC, 0, path)
        };
        self.asking.ask(&request, None).map(drop)
    }

    fn change(&self, path: &str, id: u64, change: Change) -> std::result::Result<(), Errno> {
        let request = Request {
            id,
            ..self.request(CHANGE, 0, path).with(change)
        };
        self.asking.ask(&request, None).map(drop)
    }

    fn change_open(
        &self,
        file: &File,
        path: &str,
        change: Change,
    ) -> std::result::Result<(), Errno> {
        if self.only_read {
            return Err(errno::EROFS);
        }
        if host::GIVEN_WHOLE {
            return change.make(file);
        }
        let request = self.request(CHANGE_OPEN, 0, path).with(change);
        self.asking.ask(&request, Some(file)).map(drop)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::super::{Folders, DISK, READ, WRITE};
    use super::*;

    /// The two ends as they are in two processes.
    #[cfg(unix)]
    #[test]
    fn l_fr16_a_disk_that_is_lent_is_read_and_written_and_nothing_else_of_it() {
        let path = std::env::temp_dir().join(format!("dsx-lent-disk-{}", std::process::id()));
        std::fs::write(&path, vec![0; 1 << 20]).unwrap();
        let offered = Arc::new(Offered::new());
        let serves = Arc::clone(&offered);
        let connect = Connect::new(move || {
            let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
            let serves = Arc::clone(&serves);
            std::thread::spawn(move || serves.serve(Passing::new(ours)));
            Ok(Passing::new(theirs))
        });
        let folders = Folders::new(&[]).unwrap();
        folders.follow(connect).unwrap();
        let open = || {
            std::fs::File::options()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap()
        };
        offered
            .lend_disk("disk-1", LentDisk::file(open(), true).unwrap())
            .unwrap();
        let folder = folders.find("disk-1").unwrap();
        let (disk, about) = folders.open(folder, b"/disk", READ | WRITE | DISK).unwrap();
        assert_eq!((about.size, folders.sector(disk)), (1 << 20, Ok(512)));
        // Not from a multiple of anything in memory.
        let bytes: Vec<u8> = (0..1025).map(|at| at as u8).collect();
        assert_eq!(folders.write(disk, 512, &bytes[1..]), Ok(1024));
        let mut read = vec![0; 1025];
        assert_eq!(folders.read(disk, 512, &mut read[1..]), Ok(1024));
        assert_eq!(read[1..], bytes[1..]);
        folders.sync(disk).unwrap();
        for path in [&b"/"[..], b"/other", b"/disk/../x"] {
            assert!(folders.open(folder, path, READ | DISK).is_err());
            assert!(folders.look(folder, path).is_err());
        }
        assert!(folders
            .remove(folder, b"/disk", super::super::FILE)
            .is_err());
        assert!(offered.remove("disk-1"));
        assert_eq!(folders.read(disk, 0, &mut [0; 512]), Err(errno::EIO));
        assert_eq!(std::fs::read(&path).unwrap()[512..1536], bytes[1..]);

        // One that is only read is not written by any way there is.
        offered
            .lend_disk("disk-2", LentDisk::file(open(), false).unwrap())
            .unwrap();
        let folder = folders.find("disk-2").unwrap();
        assert_eq!(
            folders.open(folder, b"/disk", READ | WRITE | DISK).err(),
            Some(errno::EROFS)
        );
        let (disk, _) = folders.open(folder, b"/disk", READ | DISK).unwrap();
        assert!(folders.write(disk, 0, &[1; 512]).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn x_fr21_a_request_is_read_as_it_was_written() {
        let request = Request {
            what: CHANGE,
            how: 0,
            folder: 7,
            id: u64::MAX,
            numbers: [0, 0],
            path: "/내 폴더/a",
            other: "/b",
        };
        let changes = [
            Change::Length(5),
            Change::Room(1, 2),
            Change::Times(None, Some(-3)),
            Change::Times(Some(4), None),
            Change::ReadOnly(true),
        ];
        for change in changes {
            let bytes = request.with(change).bytes();
            let read = Request::parse(&bytes).unwrap();
            assert_eq!(
                (read.path, read.other, read.id),
                ("/내 폴더/a", "/b", u64::MAX)
            );
            assert_eq!(read.change(), Some(change));
            for length in 0..bytes.len() - "/b".len() {
                assert_eq!(Request::parse(&bytes[..length]), None, "{length}");
            }
        }
    }

    #[test]
    fn x_fr21_what_the_host_says_of_a_file_goes_whole() {
        let about = About {
            id: 1,
            born: -2,
            read: 3,
            changed: 4,
            size: 5,
            kind: 1,
            links: 6,
            read_only: 1,
            folds: 0,
            mode: 8,
            rest: 0,
        };
        let mut bytes = Vec::new();
        write_about(&about, &mut bytes);
        assert_eq!(Rest(&bytes).about(), Some(about));
        assert_eq!(Rest(&bytes[1..]).about(), None);
        let entry = Entry {
            id: 7,
            kind: 2,
            name: "내 폴더".to_owned(),
        };
        let mut bytes = Vec::new();
        write_entry(&entry, &mut bytes);
        assert_eq!(Rest(&bytes[1..]).entry(), None);
        assert_eq!(Rest(&bytes).entry(), Some(entry));
    }

    /// What `offered` answers when folder `folder` is asked for `path`: whether a file is given.
    fn asked(
        offered: &Offered,
        what: u8,
        how: For,
        folder: u32,
        path: &str,
    ) -> std::result::Result<bool, Errno> {
        let request = Request {
            what,
            how: how as u8,
            folder,
            path,
            ..Request::default()
        };
        offered.answer(&request.bytes(), None, |answer| {
            answer.map(|(_, file)| file.is_some())
        })
    }

    #[test]
    fn x_fr21_an_open_folder_is_never_given() {
        let folder = std::env::temp_dir().join(format!("dsx-given-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("in")).unwrap();
        std::fs::write(folder.join("a"), b"a").unwrap();
        let offered = Offered::new();
        offered.add("one", &folder).unwrap();
        let open = |how, path| asked(&offered, OPEN, how, 1, path);
        for path in ["/", "/in"] {
            assert_eq!(open(For::Looking, path), Ok(false), "{path}");
            assert_eq!(open(For::Reading, path), Ok(false), "{path}");
            assert_ne!(open(For::Both, path), Ok(true), "{path}");
        }
        assert_eq!(open(For::Reading, "/a"), Ok(true));
        // What the kernel's process has no use for is not given either.
        assert_eq!(open(For::Looking, "/a"), Ok(false));
        assert_eq!(open(For::Changing, "/a"), Err(errno::EINVAL));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn x_fr21_nothing_is_changed_in_a_folder_that_is_only_read() {
        let folder = std::env::temp_dir().join(format!("dsx-read-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a"), b"a").unwrap();
        let offered = Offered::new();
        offered.add_to_read("one", &folder).unwrap();
        let ask = |what, how| asked(&offered, what, how, 1, "/a");
        assert_eq!(ask(OPEN, For::Reading), Ok(true));
        assert_eq!(ask(LOOK, For::Looking), Ok(false));
        for how in [For::Writing, For::Both, For::Direct] {
            assert_eq!(ask(OPEN, how), Err(errno::EROFS));
        }
        for what in [MAKE, REMOVE, RENAME, CHANGE, CHANGE_OPEN, u8::MAX] {
            assert_eq!(ask(what, For::Looking), Err(errno::EROFS), "{what}");
        }
        assert_eq!(std::fs::read(folder.join("a")).unwrap(), b"a");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn x_fr21_a_folder_goes_only_once_its_last_answer_is_sent() {
        let folder = std::env::temp_dir().join(format!("dsx-last-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a"), b"a").unwrap();
        let offered = Offered::new();
        offered.add("one", &folder).unwrap();
        let request = Request {
            what: OPEN,
            how: For::Reading as u8,
            folder: 1,
            path: "/a",
            ..Request::default()
        };
        offered.answer(&request.bytes(), None, |answer| {
            assert!(answer.is_ok());
            // Taking it away waits for this, so its lock is not to be had meanwhile.
            let share = Arc::clone(&lock(&offered.0).shares[0]);
            assert!(share.own.try_write().is_err());
        });
        assert!(offered.remove("one"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// A kernel's process that stopped answering holds up nobody else, and nobody at all once it
    /// has ended, though something still has its end of the connection.
    #[cfg(unix)]
    #[test]
    fn x_fr21_a_follower_that_does_not_answer_is_let_go_of_when_it_ends() {
        let folder = std::env::temp_dir().join(format!("dsx-silent-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a"), b"a").unwrap();
        let offered = Offered::new();
        for name in ["one", "two"] {
            offered.add(name, &folder).unwrap();
        }
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (ours, mut theirs) = (Passing::new(ours), Passing::new(theirs));
        theirs.send(FOLLOW, None).unwrap();
        std::thread::scope(|scope| {
            let serving = scope.spawn(|| offered.serve(ours));
            // It hears of the first folder, and says nothing.
            let (told, _) = theirs.receive().unwrap().unwrap();
            assert_eq!(told[0], CAME);
            let removing = scope.spawn(|| offered.remove("one"));
            while asked(&offered, OPEN, For::Reading, 1, "/a").is_ok() {
                std::thread::yield_now();
            }
            assert!(!removing.is_finished());
            assert_eq!(asked(&offered, OPEN, For::Reading, 2, "/a"), Ok(true));
            offered.end();
            assert!(removing.join().unwrap());
            assert!(serving.join().unwrap().is_err());
        });
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn x_fr21_only_a_folder_that_is_offered_now_is_answered_for() {
        let folder = std::env::temp_dir().join(format!("dsx-offered-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a"), b"a").unwrap();
        let offered = Offered::new();
        offered.add("one", &folder).unwrap();
        assert!(offered.add("one", &folder).is_err());
        let ask = |folder, path| asked(&offered, OPEN, For::Reading, folder, path);
        assert_eq!(ask(1, "/a"), Ok(true));
        assert_eq!(ask(1, "/../a"), Err(errno::ENOENT));
        assert_eq!(ask(2, "/a"), Err(errno::EIO));
        assert!(offered.remove("one"));
        assert!(!offered.remove("one"));
        assert_eq!(ask(1, "/a"), Err(errno::EIO));
        // The same folder again is another one: whoever kept the old number has nothing.
        offered.add("one", &folder).unwrap();
        assert_eq!(ask(1, "/a"), Err(errno::EIO));
        assert_eq!(ask(2, "/a"), Ok(true));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
