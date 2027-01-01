//! A connection over a Unix domain socket of a host with POSIX calls (Linux, macOS), and what
//! tells when a descriptor is ready.
//!
//! One thread waits on one set for every descriptor that carries the guest's connections (an
//! epoll set on Linux, a kqueue on macOS: `poll`), and runs what waits for a descriptor once the
//! host says it is ready ([`Busy`]): no thread waits for one connection, and nothing looks on a
//! timer. It is to these hosts what the host's pool of threads is to Windows. What is given up ([`Busy::cancel`]) is run on that thread too, never
//! inside the call that gives it up, as Windows' pool says that something was cancelled.
//!
//! A program of the host that the guest reaches answers at a Unix socket, at the path its place
//! names. The host says who has the other end of a connected socket (`SO_PEERCRED` on Linux,
//! `getpeereid` on macOS), so the program
//! is checked to be its keeper's before the guest has the connection. In a container, whose user
//! namespace shows root as it shows every user it does not map, the program that started the
//! container says whether the other end is the host's service: it is outside the namespace.
//!
//! A program of the host that starts again says so by connecting once to a socket of this
//! process's beside its own, `<its folder>/<name>.listens` ([`super::listens_name`]): Linux
//! tells nobody when a socket is made, so the program tells. This process hears that as its
//! listening socket being ready; nothing looks on a timer. Only the program's keeper may connect
//! to it: the socket's file lets its owner alone in, and who connected is checked again.
//!
//! A program whose queue of connections is full takes no more for now, and Linux says so to a
//! connect that does not wait (`EAGAIN`). The connect that waits sleeps on the program's own
//! socket until it takes one, but no descriptor of another process's can be told that: a Unix
//! stream socket that is not connected is always ready to be written, and the program's
//! listening socket is never. So the program says it, as it says that it listens: it keeps the
//! connection to `<name>.listens` open for as long as it listens ([`Listening`]). When a
//! connection of the guest found its queue full, this process asks over it, and the program
//! answers once it has taken what waited ([`Listening::has_room`]); the connection is tried again
//! then, and the guest's waits meanwhile, as Windows waits for a pipe. The program's end of it
//! ends when the program does, which is heard too. A program that keeps no such connection is
//! not waited for: it would never say it.
//!
//! A program of the host that connects to a socket of the guest ([`super::Reach`]) connects to a
//! Unix socket of this process's at the path the place names. Its file lets this process's user
//! alone in, and the host says who connected, as above: this process's user or the host's
//! service, as for a program's keeper, or the connection is closed again. The loop hears who
//! comes, as it hears the guest's connections.

use super::{Carrier, Keeper, Link, PipeEnd, Presence, Program, Shared};
use crate::poll::{self, Set};
use dsx_transport::socket_path::named;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

/// What runs once a descriptor is ready, with `true`, or once nothing waits for it any more, with
/// `false`.
pub(crate) type Done = Box<dyn FnOnce(bool) + Send>;

/// The kernel's error number for what was given up (`ECONNABORTED`).
pub(crate) const ABORTED: i32 = 103;

/// How long a program of the host that tells the kernel's process that it listens again, or this
/// process opening a program's socket for its own use, waits for room, in seconds, as long as
/// Windows waits for a pipe. Linux itself wakes the connect that waits once there is room.
const BUSY_SECONDS: i64 = 5;

/// What this process says over a program's [`Listening`]: a connection of the guest found its
/// queue full.
const ASK: u8 = b'?';

/// What a program says back: it has taken what waited.
const ROOM: u8 = b'!';

/// The token of what wakes the loop for what was given up.
const WAKE: u64 = 0;

/// The one set of this process, and its thread.
struct Loop {
    /// It says [`WAKE`] when something waits in `later`.
    set: Set,
    watches: Mutex<HashMap<u64, Arc<Watch>>>,
    /// What was given up, to be run on the loop's thread.
    later: Mutex<Vec<Done>>,
    next: AtomicU64,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|held| held.into_inner())
}

/// The value of a call that says -1 for an error, or the guest kernel's number for the error.
pub(crate) fn checked(value: isize) -> Result<usize, i32> {
    match value {
        -1 => Err(poll::guest(
            io::Error::last_os_error().raw_os_error().unwrap_or(5),
        )),
        value => Ok(value as usize),
    }
}

impl Loop {
    /// The loop, which starts with the first descriptor it is given. Linux's error number when
    /// it cannot.
    fn get() -> Result<&'static Loop, i32> {
        static LOOP: OnceLock<Result<Loop, i32>> = OnceLock::new();
        static STARTED: OnceLock<Result<(), i32>> = OnceLock::new();
        let made = LOOP.get_or_init(|| {
            let set = Set::new(WAKE).map_err(|error| error.raw_os_error().unwrap_or(5))?;
            Ok(Loop {
                set,
                watches: Mutex::default(),
                later: Mutex::default(),
                next: AtomicU64::new(WAKE + 1),
            })
        });
        let found = made.as_ref().map_err(|error| *error)?;
        let spawned = STARTED.get_or_init(|| {
            std::thread::Builder::new()
                .name("dsx-links".into())
                .spawn(move || found.run())
                .map(drop)
                .map_err(|error| error.raw_os_error().unwrap_or(11))
        });
        (*spawned).map(|()| found)
    }

    fn run(&self) {
        let mut events = Vec::new();
        loop {
            if let Err(error) = self.set.wait(&mut events) {
                eprintln!("the guest's connections hear nothing more from the host: {error}");
                return;
            }
            for event in &events {
                if event.token == WAKE {
                    self.set.woke();
                    let later = std::mem::take(&mut *locked(&self.later));
                    for done in later {
                        done(false);
                    }
                    continue;
                }
                let watch = locked(&self.watches).get(&event.token).cloned();
                if let Some(watch) = watch {
                    watch.ready(event);
                }
            }
        }
    }

    /// Runs `done` with `false` on the loop's thread.
    fn defer(&self, done: Vec<Done>) {
        if done.is_empty() {
            return;
        }
        locked(&self.later).extend(done);
        self.set.wake();
    }
}

#[derive(Default)]
struct WatchState {
    /// The descriptor, until it is closed.
    fd: Option<OwnedFd>,
    read: Option<Done>,
    write: Option<Done>,
    /// What waits for word from elsewhere ([`Watch::told`]), which the descriptor does not give:
    /// the host is asked nothing for it.
    told: Option<Done>,
}

/// One descriptor in the loop, and what waits for it.
pub(crate) struct Watch {
    token: u64,
    looped: &'static Loop,
    state: Mutex<WatchState>,
    /// It was let go of by what the loop runs for it just now ([`HEARS`]).
    let_go: AtomicBool,
}

thread_local! {
    /// The watch that the calling thread runs something for with its descriptor held open ([`Watch::with`]).
    static HEARS: Cell<*const Watch> = const { Cell::new(std::ptr::null()) };
}

impl Watch {
    /// Has the loop say when the descriptor is ready for what waits now, once.
    fn arm(&self, state: &WatchState) {
        let Some(fd) = &state.fd else { return };
        (self.looped.set).arm(
            fd.as_raw_fd(),
            self.token,
            state.read.is_some(),
            state.write.is_some(),
        );
    }

    fn ready(&self, event: &poll::Event) {
        let (read, write) = {
            let mut state = locked(&self.state);
            let reads = event.broken || event.read;
            let writes = event.broken || event.write;
            let read = state.read.take_if(|_| reads);
            let write = state.write.take_if(|_| writes);
            self.arm(&state);
            (read, write)
        };
        for done in [read, write].into_iter().flatten() {
            done(true);
        }
    }

    /// Calls `what` with the descriptor, while it is open. Nobody closes it meanwhile.
    pub(crate) fn with<T>(&self, what: impl FnOnce(RawFd) -> T) -> Option<T> {
        let state = locked(&self.state);
        state.fd.as_ref().map(|fd| what(fd.as_raw_fd()))
    }

    /// Has `done` run once the descriptor is ready to be written (`write`) or read. Only one
    /// thing waits for each at a time.
    pub(crate) fn when(&self, write: bool, done: Done) -> io::Result<()> {
        let mut state = locked(&self.state);
        if state.fd.is_none() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let slot = if write {
            &mut state.write
        } else {
            &mut state.read
        };
        if slot.is_some() {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        *slot = Some(done);
        self.arm(&state);
        Ok(())
    }

    /// Has `done` run once [`Watch::told`] is called, or with `false` when it is given up. Only one
    /// thing waits so at a time.
    fn when_told(&self, done: Done) -> io::Result<()> {
        let mut state = locked(&self.state);
        if state.fd.is_none() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if state.told.is_some() {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        state.told = Some(done);
        Ok(())
    }

    /// Runs what waits for word from elsewhere, if anything does, with `true`.
    fn told(&self) {
        let done = locked(&self.state).told.take();
        if let Some(done) = done {
            done(true);
        }
    }

    /// What waits is given up: it runs on the loop's thread, with `false`.
    pub(crate) fn cancel(&self) {
        let given_up = {
            let mut state = locked(&self.state);
            [state.read.take(), state.write.take(), state.told.take()]
        };
        self.looped.defer(given_up.into_iter().flatten().collect());
    }

    /// Closes the descriptor at once, and what waits for it is given up.
    pub(crate) fn abandon(&self) {
        let fd = locked(&self.state).fd.take();
        if let Some(fd) = fd {
            self.looped.set.remove(fd.as_raw_fd());
        }
        self.cancel();
    }

    /// [`Watch::abandon`], and the loop forgets it.
    fn close(&self) {
        self.abandon();
        locked(&self.looped.watches).remove(&self.token);
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn handle(&self) -> Option<RawFd> {
        locked(&self.state).fd.as_ref().map(AsRawFd::as_raw_fd)
    }
}

/// Makes `fd` not wait in calls, nor raise a signal when its other side is gone.
pub(crate) fn waits_in_no_call(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: an open descriptor of the caller's.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    // SAFETY: as above.
    if flags == -1
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
    {
        return Err(io::Error::last_os_error());
    }
    poll::quiet(fd.as_raw_fd())
}

/// An open descriptor in the loop. Dropped, it is closed.
pub(crate) struct Busy(Arc<Watch>);

impl std::ops::Deref for Busy {
    type Target = Watch;

    fn deref(&self) -> &Watch {
        &self.0
    }
}

impl Busy {
    /// Puts `fd` in the loop, made not to wait in calls. It is closed also when this fails.
    pub(crate) fn new(fd: OwnedFd) -> io::Result<Self> {
        waits_in_no_call(&fd)?;
        Self::looped(fd)
    }

    /// Puts `fd`, which [`waits_in_no_call`] already, in the loop. It is closed also when this
    /// fails.
    pub(crate) fn looped(fd: OwnedFd) -> io::Result<Self> {
        let looped = Loop::get().map_err(io::Error::from_raw_os_error)?;
        let token = looped.next.fetch_add(1, Ordering::Relaxed);
        // Nothing is asked of it yet: it is armed for each thing that waits.
        looped.set.add(fd.as_raw_fd(), token)?;
        let watch = Arc::new(Watch {
            token,
            looped,
            state: Mutex::new(WatchState {
                fd: Some(fd),
                ..WatchState::default()
            }),
            let_go: AtomicBool::new(false),
        });
        locked(&looped.watches).insert(token, watch.clone());
        Ok(Self(watch))
    }

    /// Takes `fd`, the caller's, which it gives away.
    ///
    /// # Safety
    ///
    /// `fd` is an open descriptor that nothing else closes.
    pub(crate) unsafe fn of(fd: usize) -> io::Result<Self> {
        // SAFETY: the caller's contract.
        Self::new(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }

    /// The watch, for what runs once the descriptor is ready.
    pub(crate) fn watch(&self) -> Arc<Watch> {
        self.0.clone()
    }

    pub(crate) fn close(&self) {
        // What the loop runs for a descriptor may hold the last of whatever has the descriptor, and let go of it
        // there. It keeps the descriptor open meanwhile, so whoever runs it closes that after ([`listen`]).
        if HEARS.get() == Arc::as_ptr(&self.0) {
            self.0.let_go.store(true, Ordering::Relaxed);
            return;
        }
        self.0.close();
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.close();
    }
}

/// What the host says of a descriptor each time it is ready to be read, for as long as this is
/// kept: dropped, the descriptor is closed and nothing more is heard.
pub struct Hearing(#[allow(dead_code)] Busy);

/// What [`hear`] runs: with the descriptor, and `true` to go on hearing it.
type Hears = Arc<Mutex<Box<dyn FnMut(RawFd) -> bool + Send>>>;

/// Has `heard` run on the loop's thread with `fd` each time the host says it is ready to be read,
/// until `heard` says `false` or the result is dropped: an eventfd that a process rings, or a
/// process's pidfd, which is ready once when the process ends. No thread waits for it alone. `heard` may be
/// what drops the result.
///
/// A queue of macOS's events (`kqueue`) is heard too. It cannot be made not to wait, which macOS says with
/// `ENOTTY`, and need not be: whoever reads it says in each call how long.
pub fn hear(fd: OwnedFd, heard: impl FnMut(RawFd) -> bool + Send + 'static) -> io::Result<Hearing> {
    match waits_in_no_call(&fd) {
        Err(why) if why.raw_os_error() != Some(libc::ENOTTY) => return Err(why),
        _ => {}
    }
    let busy = Busy::looped(fd)?;
    let heard: Hears = Arc::new(Mutex::new(Box::new(heard)));
    listen(busy.watch(), heard)?;
    Ok(Hearing(busy))
}

fn listen(watch: Arc<Watch>, heard: Hears) -> io::Result<()> {
    let again = watch.clone();
    watch.when(
        false,
        Box::new(move |ready| {
            if !ready {
                return;
            }
            let before = HEARS.replace(Arc::as_ptr(&again));
            let more = again.with(|fd| (locked(&heard))(fd)).unwrap_or(false);
            HEARS.set(before);
            if again.let_go.load(Ordering::Relaxed) {
                again.close();
            } else if more {
                // Closed meanwhile: nothing more is heard.
                let _ = listen(again, heard);
            }
        }),
    )
}

/// Writes to a socket, or to another descriptor, without the signal the host raises for one
/// whose other side is gone.
pub(crate) fn put(fd: RawFd, from: *const u8, length: usize) -> Result<usize, i32> {
    // SAFETY: the bytes are the caller's, as many as said.
    let sent = unsafe { libc::send(fd, from.cast(), length, poll::SEND) };
    match checked(sent) {
        // SAFETY: as above.
        Err(poll::errno::ENOTSOCK) => checked(unsafe { libc::write(fd, from.cast(), length) }),
        sent => sent,
    }
}

/// A Unix socket's address for `path`, as [`named`] gives it, or an error that says why there is
/// none: the path is empty, holds a zero byte, or is longer than the 107 bytes such an address holds.
fn socket_address(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    unix_address(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} cannot be a Unix socket's address: it is empty, holds a zero byte, or is \
                 longer than the 107 bytes one holds ({} bytes)",
                path.display(),
                path.as_os_str().len()
            ),
        )
    })
}

/// A Unix socket's address for `path`. `None` for a path longer than one holds.
fn unix_address(path: &Path) -> Option<(libc::sockaddr_un, libc::socklen_t)> {
    // SAFETY: zeros are no address, which this fills.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return None;
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    Some((address, length as libc::socklen_t))
}

/// A new Unix stream socket of this process's, which does not wait in calls when `at_once`.
fn unix_socket(at_once: bool) -> io::Result<OwnedFd> {
    poll::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0, at_once)
}

fn connect_to(fd: RawFd, path: &Path) -> io::Result<()> {
    named(path, |path| {
        let (address, length) = socket_address(path)?;
        // SAFETY: an address as long as is said.
        let made = unsafe { libc::connect(fd, std::ptr::from_ref(&address).cast(), length) };
        if made == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })
}

/// Has a connect of `fd`, which waits in calls, wait for room at most as long as Windows waits
/// for a pipe: Linux wakes it once the program takes a connection.
fn wait_for_room(fd: &OwnedFd) {
    let wait = libc::timeval {
        tv_sec: BUSY_SECONDS,
        tv_usec: 0,
    };
    // SAFETY: a value of the size given.
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDTIMEO,
            std::ptr::from_ref(&wait).cast(),
            size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
}

/// The user that the host's own service runs as (root), as this process's user namespace shows
/// it, where the namespace maps root. `None` where it does not: there Linux shows root and every
/// other user the namespace does not map as one user, the overflow user, so who connected cannot
/// tell the service apart ([`kept_by`]).
#[cfg(target_os = "linux")]
fn root_here() -> Option<u32> {
    root_in(&std::fs::read_to_string("/proc/self/uid_map").ok()?)
}

/// macOS's option of a local socket that says the process id of the other side
/// (`<sys/un.h>`: `SOL_LOCAL`, `LOCAL_PEERPID`).
#[cfg(target_os = "macos")]
const SOL_LOCAL: libc::c_int = 0;
#[cfg(target_os = "macos")]
const LOCAL_PEERPID: libc::c_int = 2;

/// Hears the word of a program that this process connects to for its own use ([`open_own`]) that it
/// listens again, as the guest's links hear theirs.
pub struct Again {
    socket: OwnedFd,
    path: PathBuf,
    keeper: Keeper,
}

/// Begins to hear when the program at `place`, which is `keeper`'s, says that it listens. Made
/// before the first connect to it, no word of it is missed.
pub fn hear_again(place: &str, keeper: Keeper) -> io::Result<Again> {
    let path = listens_path(place).ok_or(io::ErrorKind::InvalidInput)?;
    let socket = listens_socket(&path)?;
    Ok(Again {
        socket,
        path,
        keeper,
    })
}

impl Again {
    /// Sleeps until the program says so. One word counts once: it may be of a program that has
    /// ended since, and then the next one is waited for with the next call.
    pub fn wait(&self) -> io::Result<()> {
        loop {
            match checked(poll::accept(self.socket.as_raw_fd(), false)) {
                Ok(taken) => {
                    // SAFETY: made just now, and this function's own.
                    let taken = unsafe { OwnedFd::from_raw_fd(taken as RawFd) };
                    if kept_by(taken.as_raw_fd(), self.keeper) {
                        return Ok(());
                    }
                }
                Err(poll::errno::EINTR) => {}
                Err(poll::errno::EAGAIN) => {
                    let mut waits = libc::pollfd {
                        fd: self.socket.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: one entry, which outlives the call.
                    if unsafe { libc::poll(&mut waits, 1, -1) } == -1 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                }
                Err(error) => return Err(io::Error::from_raw_os_error(error)),
            }
        }
    }
}

impl Drop for Again {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The process id of the other side of the connected local socket `fd`.
#[cfg(target_os = "macos")]
fn peer_process(fd: RawFd) -> Option<libc::pid_t> {
    let mut pid: libc::pid_t = 0;
    let mut length = size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: room of the size given.
    let asked = unsafe {
        libc::getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERPID,
            std::ptr::from_mut(&mut pid).cast(),
            &mut length,
        )
    };
    (asked == 0 && pid > 0).then_some(pid)
}

/// Whether the other side, `pid` of `user`, is the host's service on macOS. The service there is
/// not root: it is the user's own launchd agent, and it is the program that started this
/// process in its sandbox, which this process ends with. So it is this process's parent while
/// that lives (launchd, process 1, takes a process whose parent ended, and is nobody's service),
/// and of this process's own user.
#[cfg(target_os = "macos")]
fn is_service(pid: Option<libc::pid_t>, user: u32, parent: libc::pid_t, own: u32) -> bool {
    parent > 1 && pid == Some(parent) && user == own
}

/// Who root is inside a namespace of the user map `map` (`/proc/<pid>/uid_map`), where it maps
/// root.
#[cfg(target_os = "linux")]
fn root_in(map: &str) -> Option<u32> {
    map.lines().find_map(|line| {
        let mut words = line.split_whitespace().map(|word| word.parse::<u32>().ok());
        let (inside, outside, count) = (words.next()??, words.next()??, words.next()??);
        (outside == 0 && count > 0).then_some(inside)
    })
}

/// Whether the other side of the connected `fd` belongs to `keeper`, by Linux's own word.
///
/// For the host's service in a namespace that does not map root (a container), the user Linux
/// shows here is the same for root and for every other user the namespace does not map, so it
/// is not asked. The connection goes to the program that started the container, which is
/// outside the namespace and sees who the other side really is
/// (`dsx_kernel::pressure::CHECK_SERVICE`), once for each connection. Where no such program can
/// be asked, nobody is the service. The place itself says nothing: the user's own programs may
/// write to its folder too.
fn kept_by(fd: RawFd, keeper: Keeper) -> bool {
    let Some(user) = poll::peer_user(fd) else {
        return false;
    };
    match keeper {
        // SAFETY: the call only answers.
        Keeper::User => user == unsafe { libc::geteuid() },
        #[cfg(target_os = "linux")]
        Keeper::Service => match root_here() {
            Some(root) => user == root,
            None => crate::pressure::service_at(fd) == Some(true),
        },
        #[cfg(target_os = "macos")]
        // SAFETY: the calls only answer.
        Keeper::Service => is_service(peer_process(fd), user, unsafe { libc::getppid() }, unsafe {
            libc::geteuid()
        }),
    }
}

/// Connects `link` to the program of `program`, whose word `returns` hears. The connect does not
/// wait: a Unix socket connects at once, or says that the program's queue is full, or that
/// nobody is there. With a full queue the connection waits for the program to say it has room
/// ([`Listening::has_room`]), on the socket it will have; the guest gives up waiting by ending
/// it.
pub(super) fn carry(link: &Arc<Link>, program: &Program, returns: Option<&Returns>) {
    let busy = match unix_socket(true).and_then(Busy::new) {
        Ok(busy) => busy,
        Err(_) => return link.refused(),
    };
    let watch = busy.watch();
    // To wait for the program counts as writing: the socket is not closed meanwhile, and ending
    // the connection gives the wait up (`Pipe::cancel`).
    link.state().writing = true;
    let _ = link.carrier.set(Box::new(Pipe(busy, Arc::default())));
    attempt(Asking {
        link: link.clone(),
        watch,
        place: program.place.as_str().into(),
        keeper: program.keeper,
        heard: returns.map(|returns| returns.heard.clone()),
    });
}

/// A connection of the guest's to a program of the host, until the program took it.
struct Asking {
    link: Arc<Link>,
    /// Its socket's, which is not connected yet.
    watch: Arc<Watch>,
    place: Arc<str>,
    keeper: Keeper,
    /// What hears the program's word.
    heard: Option<Arc<Heard>>,
}

/// Connects `asking`, or has it wait for the program's word that it has room, or refuses it.
///
/// Nothing is missed between a connect that found the queue full and the wait: the connect is
/// tried again when the program said something since it began. And the program is asked before
/// the connect whose full queue makes this wait: the queue only gets room when the program takes
/// a connection, after that, and it answers the question once it has.
fn attempt(asking: Asking) {
    let path = Path::new(&*asking.place).to_owned();
    loop {
        let (words, asked) = (asking.heard.as_ref()).map_or((0, false), |heard| {
            let room = heard.room();
            (room.words, room.asked)
        });
        let made = asking.watch.with(|fd| connect_to(fd, &path));
        let error = match made {
            Some(Ok(())) => {
                let kept = asking.watch.with(|fd| kept_by(fd, asking.keeper));
                return match kept {
                    Some(true) => asking.link.taken(),
                    _ => asking.link.refused(),
                };
            }
            Some(Err(error)) => error.raw_os_error(),
            // Closed: the guest gave the connection up.
            None => return asking.link.refused(),
        };
        // Nobody is there, or the program never says when it has room.
        let Some(heard) = asking.heard.clone().filter(|_| error == Some(libc::EAGAIN)) else {
            return asking.link.refused();
        };
        let mut room = heard.room();
        let Some(line) = &room.line else {
            drop(room);
            return asking.link.refused();
        };
        if room.words != words {
            continue;
        }
        if !asked {
            if !room.asked {
                // Unless it is full of questions the program has not read yet, or it is gone,
                // which is heard as its end.
                let _ = line.with(|fd| put(fd, &ASK, 1));
                room.asked = true;
            }
            continue;
        }
        let link = asking.link.clone();
        let state = link.state();
        // The guest gave it up already.
        if state.over {
            drop(state);
            drop(room);
            return link.refused();
        }
        let watch = asking.watch.clone();
        room.waiting.retain(|waits| waits.strong_count() > 0);
        room.waiting.push(Arc::downgrade(&watch));
        let waits = watch.when_told(Box::new(move |told| {
            if told {
                attempt(asking);
            } else {
                asking.link.refused();
            }
        }));
        drop(state);
        drop(room);
        if waits.is_err() {
            link.refused();
        }
        return;
    }
}

/// What carries a connection over `pipe`, a socket or a pipe of this process's, which it closes.
pub(super) fn over(pipe: PipeEnd) -> io::Result<Box<dyn Carrier>> {
    // SAFETY: the caller gives the descriptors away. Both are closed also when one cannot be used.
    let own = |fd: usize| unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    let (reads, writes) = (own(pipe.reads), pipe.writes.map(own));
    let reads = Busy::new(reads)?;
    Ok(match writes {
        Some(writes) => Box::new(OneWay {
            reads,
            writes: Busy::new(writes)?,
        }),
        None => Box::new(Pipe(reads, Arc::default())),
    })
}

/// Opens a connection to the program at `place` for this process's own use, as a connection of
/// the guest's is opened: not waiting in calls, and only when the program belongs to `keeper`. A
/// program whose queue is full is waited for in this call, as on Windows, as long as Windows
/// waits for a pipe.
pub fn open_own(place: &str, keeper: Keeper) -> io::Result<OwnedFd> {
    let fd = unix_socket(false)?;
    wait_for_room(&fd);
    connect_to(fd.as_raw_fd(), Path::new(place))?;
    if !kept_by(fd.as_raw_fd(), keeper) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // SAFETY: an open descriptor of this function's.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    // SAFETY: as above.
    if flags == -1
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
    {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// A connection over a Unix socket, or another descriptor that reads and writes bytes, and the
/// file that goes with the next byte it writes, if any ([`Carrier::attach`]).
struct Pipe(Busy, Arc<Mutex<Option<OwnedFd>>>);

/// As [`put`], with `file` going along with the first byte when there is one: the file is sent
/// once some bytes went, and kept for the next try when none did.
fn put_carrying(
    fd: RawFd,
    from: *const u8,
    length: usize,
    file: &Mutex<Option<OwnedFd>>,
) -> Result<usize, i32> {
    let mut file = locked(file);
    let Some(carried) = file.as_ref() else {
        drop(file);
        return put(fd, from, length);
    };
    let mut part = libc::iovec {
        iov_base: from.cast_mut().cast(),
        iov_len: length,
    };
    // Room for the control message of one descriptor, aligned as the call wants it.
    let mut control = [0u64; 8];
    // SAFETY: plain arithmetic of the header's own size.
    let room = unsafe { libc::CMSG_SPACE(std::mem::size_of::<libc::c_int>() as u32) } as usize;
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut part;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = room as _;
    // SAFETY: the message names the control memory above, which has room for one header.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::c_int>() as u32) as _;
        libc::CMSG_DATA(header)
            .cast::<libc::c_int>()
            .write_unaligned(carried.as_raw_fd());
    }
    // SAFETY: the bytes are the caller's, as many as said, and the message is built above.
    let sent = checked(unsafe { libc::sendmsg(fd, &message, poll::SEND) });
    if matches!(sent, Ok(count) if count > 0) {
        // The other side has its own descriptor now, with the first byte that went.
        *file = None;
    }
    sent
}

fn read_when(watch: &Arc<Watch>, link: Arc<Link>, to: usize, room: usize) -> io::Result<()> {
    let again = watch.clone();
    watch.when(
        false,
        Box::new(move |ready| {
            let got = ready
                .then(|| {
                    // SAFETY: the memory is the link's, which it keeps until it hears of it.
                    again.with(|fd| checked(unsafe { libc::read(fd, to as *mut _, room) }))
                })
                .flatten();
            match got {
                Some(Err(poll::errno::EAGAIN | poll::errno::EINTR)) => {
                    if read_when(&again, link.clone(), to, room).is_err() {
                        link.came(0);
                    }
                }
                Some(Ok(count)) => link.came(count),
                // A pipe that is gone tells it as an end: the host's program is done.
                _ => link.came(0),
            }
        }),
    )
}

fn write_when(
    watch: &Arc<Watch>,
    link: Arc<Link>,
    from: usize,
    length: usize,
    file: Arc<Mutex<Option<OwnedFd>>>,
) -> io::Result<()> {
    let again = watch.clone();
    watch.when(
        true,
        Box::new(move |ready| {
            let put = ready
                .then(|| again.with(|fd| put_carrying(fd, from as *const u8, length, &file)))
                .flatten();
            match put {
                Some(Err(poll::errno::EAGAIN | poll::errno::EINTR)) => {
                    if write_when(&again, link.clone(), from, length, file.clone()).is_err() {
                        link.went(0);
                    }
                }
                Some(Ok(count)) => link.went(count),
                _ => link.went(0),
            }
        }),
    )
}

/// The kernel's `EPIPE`.
const BROKEN_PIPE: i32 = 32;

/// Room for the control message that carries one descriptor.
#[repr(C, align(8))]
struct Passing([u8; 64]);

/// Sends `bytes` with the descriptor `passed` in one message over a Unix socket.
fn pass(fd: RawFd, passed: RawFd, bytes: &[u8]) -> Result<usize, i32> {
    let mut control = Passing([0; 64]);
    let mut part = libc::iovec {
        iov_base: bytes.as_ptr() as *mut _,
        iov_len: bytes.len(),
    };
    const ONE: u32 = std::mem::size_of::<RawFd>() as u32;
    // SAFETY: a message of zeros is an empty one.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut part;
    message.msg_iovlen = 1;
    message.msg_control = control.0.as_mut_ptr().cast();
    // SAFETY: a sum of sizes.
    message.msg_controllen = unsafe { libc::CMSG_SPACE(ONE) } as _;
    // SAFETY: the room above holds one control message with one descriptor, which is what is
    // written; the sizes are the system's own.
    unsafe {
        let head = libc::CMSG_FIRSTHDR(&message);
        (*head).cmsg_level = libc::SOL_SOCKET;
        (*head).cmsg_type = libc::SCM_RIGHTS;
        (*head).cmsg_len = libc::CMSG_LEN(ONE) as _;
        libc::CMSG_DATA(head)
            .cast::<RawFd>()
            .write_unaligned(passed);
        checked(libc::sendmsg(fd, &message, poll::SEND))
    }
}

impl Carrier for Pipe {
    fn give(&self, link: &Arc<Link>, file: &File, bytes: &[u8]) -> Result<bool, i32> {
        let watch = self.0.watch();
        let passed = file.as_raw_fd();
        match watch.with(|fd| pass(fd, passed, bytes)) {
            // A message this short goes whole or not at all.
            Some(Ok(_)) => Ok(true),
            Some(Err(poll::errno::EAGAIN | poll::errno::EINTR)) => {
                let link = link.clone();
                (watch.when(true, Box::new(move |_| link.may_give()))).map_err(|_| BROKEN_PIPE)?;
                Ok(false)
            }
            Some(Err(error)) => Err(error),
            None => Err(BROKEN_PIPE),
        }
    }

    fn read(&self, link: &Arc<Link>, to: *mut u8, room: usize) -> Result<(), i32> {
        read_when(&self.0.watch(), link.clone(), to as usize, room).map_err(|_| 0)
    }

    fn write(&self, link: &Arc<Link>, from: *const u8, length: usize) -> Result<(), i32> {
        write_when(
            &self.0.watch(),
            link.clone(),
            from as usize,
            length,
            self.1.clone(),
        )
        .map_err(|_| 0)
    }

    fn attach(&self, file: OwnedFd) -> bool {
        // Only a Unix socket carries a descriptor.
        let socket = self.0.with(|fd| {
            // SAFETY: the structure is plain data, and zero is a valid value of it.
            let mut address: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            let mut size = std::mem::size_of_val(&address) as libc::socklen_t;
            // SAFETY: room for any address, as said.
            let asked = unsafe {
                libc::getsockname(fd, std::ptr::from_mut(&mut address).cast(), &mut size)
            };
            asked == 0 && i32::from(address.ss_family) == libc::AF_UNIX
        });
        if socket != Some(true) {
            return false;
        }
        *locked(&self.1) = Some(file);
        true
    }

    fn cancel(&self) {
        self.0.cancel();
    }

    fn close(&self) {
        self.0.close();
    }
}

/// A connection over two pipes, each of which goes one way. No descriptor goes over a pipe.
struct OneWay {
    reads: Busy,
    writes: Busy,
}

impl Carrier for OneWay {
    fn read(&self, link: &Arc<Link>, to: *mut u8, room: usize) -> Result<(), i32> {
        read_when(&self.reads.watch(), link.clone(), to as usize, room).map_err(|_| 0)
    }

    fn write(&self, link: &Arc<Link>, from: *const u8, length: usize) -> Result<(), i32> {
        let (watch, none) = (self.writes.watch(), Arc::default());
        write_when(&watch, link.clone(), from as usize, length, none).map_err(|_| 0)
    }

    fn cancel(&self) {
        self.reads.cancel();
        self.writes.cancel();
    }

    fn close(&self) {
        self.reads.close();
        self.writes.close();
    }
}

/// Where the program at `place` says that it listens again: beside its own place.
fn listens_path(place: &str) -> Option<PathBuf> {
    let name = super::listens_name(place)?;
    Some(Path::new(place).with_file_name(name))
}

/// Makes this process's listening socket at `path`, which only this process's user may connect
/// to, and the host's service, which every file lets in. A socket left there by a process that is
/// gone is taken over; one that somebody listens at is not.
fn listens_socket(path: &Path) -> io::Result<OwnedFd> {
    let bind = |fd: &OwnedFd| {
        named(path, |path| {
            let (address, length) = socket_address(path)?;
            // SAFETY: an address as long as is said.
            let made =
                unsafe { libc::bind(fd.as_raw_fd(), std::ptr::from_ref(&address).cast(), length) };
            if made == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    };
    let fd = unix_socket(true)?;
    if let Err(error) = bind(&fd) {
        if error.raw_os_error() != Some(libc::EADDRINUSE) {
            return Err(error);
        }
        let probe = unix_socket(true)?;
        match connect_to(probe.as_raw_fd(), path) {
            Err(gone) if gone.raw_os_error() == Some(libc::ECONNREFUSED) => {
                std::fs::remove_file(path)?;
            }
            _ => return Err(error),
        }
        bind(&fd)?;
    }
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path ends with a zero, and the socket's file was just made.
    if unsafe { libc::chmod(c_path.as_ptr(), 0o600) } == -1
        || unsafe { libc::listen(fd.as_raw_fd(), libc::SOMAXCONN) } == -1
    {
        let error = io::Error::last_os_error();
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(fd)
}

/// Hears one program of the host say that it listens again, as long as it lives.
pub(super) struct Returns {
    heard: Arc<Heard>,
    path: PathBuf,
}

struct Heard {
    socket: Busy,
    presence: Arc<Presence>,
    keeper: Keeper,
    room: Mutex<Room>,
}

/// What the program says about room for connections, and who waits for it.
#[derive(Default)]
struct Room {
    /// The connection the program said it listens over, which it keeps as long as it does
    /// ([`Listening`]). Without one, it never says when it has room.
    line: Option<Busy>,
    /// How often it said anything since this process began: that it has room, that it listens
    /// again, or that it is gone.
    words: u64,
    /// It was asked whether it has room since it last said anything.
    asked: bool,
    /// The sockets of connections that wait for its next word ([`Watch::when_told`]).
    waiting: Vec<Weak<Watch>>,
}

impl Drop for Returns {
    fn drop(&mut self) {
        // What waits ends as given up, and nothing waits again.
        self.heard.socket.close();
        let line = self.heard.room().line.take();
        drop(line);
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Heard {
    fn room(&self) -> MutexGuard<'_, Room> {
        locked(&self.room)
    }

    /// Takes everyone who connected: each of the program's keeper says it listens, and keeps
    /// the connection to say more over it.
    fn came(self: &Arc<Self>) {
        loop {
            let taken = self.socket.with(|fd| poll::accept(fd, false));
            let Some(Ok(taken)) = taken.map(checked) else {
                return;
            };
            // SAFETY: made just now, and this function's own.
            let taken = unsafe { OwnedFd::from_raw_fd(taken as RawFd) };
            if kept_by(taken.as_raw_fd(), self.keeper) {
                self.keep(taken);
                self.presence.listens();
            }
        }
    }

    /// Keeps the program's connection `line` in place of the one before, and hears it. A
    /// program that listens again has room too.
    fn keep(self: &Arc<Self>, line: OwnedFd) {
        let line = Busy::new(line).ok();
        let watch = line.as_ref().map(Busy::watch);
        // Kept before it is heard: a word or its end comes only for the line that is kept.
        let before = std::mem::replace(&mut self.room().line, line);
        drop(before);
        if let Some(watch) = watch {
            if hear_line(watch.clone(), Arc::downgrade(self)).is_err() {
                self.line_ended(&watch);
            }
        }
        self.spoke();
    }

    /// The program said something, or its line ended: whoever waited tries again.
    fn spoke(&self) {
        let waiting = {
            let mut room = self.room();
            room.words += 1;
            room.asked = false;
            std::mem::take(&mut room.waiting)
        };
        for watch in waiting.iter().filter_map(Weak::upgrade) {
            watch.told();
        }
    }

    /// The line of `watch` ended: the program is gone, or does not say when it has room any more.
    fn line_ended(&self, watch: &Arc<Watch>) {
        let line = {
            let mut room = self.room();
            let kept = (room.line.as_ref()).is_some_and(|line| Arc::ptr_eq(&line.0, watch));
            if !kept {
                return;
            }
            room.line.take()
        };
        drop(line);
        self.spoke();
    }
}

/// Has the loop say when the program says something over `watch`, its line, or when it ends.
fn hear_line(watch: Arc<Watch>, heard: Weak<Heard>) -> io::Result<()> {
    let again = watch.clone();
    watch.when(
        false,
        Box::new(move |ready| {
            // Closed meanwhile: another line was kept, or nothing is heard any more.
            let Some(heard) = heard.upgrade().filter(|_| ready) else {
                return;
            };
            let (mut said, mut open) = (false, true);
            loop {
                let mut bytes = [0u8; 64];
                let got = again.with(|fd| {
                    // SAFETY: room of the size given, this frame's.
                    checked(unsafe {
                        libc::recv(fd, bytes.as_mut_ptr().cast(), 64, libc::MSG_DONTWAIT)
                    })
                });
                match got {
                    Some(Ok(0)) | None => open = false,
                    // Each byte says it has room.
                    Some(Ok(_)) => {
                        said = true;
                        continue;
                    }
                    Some(Err(poll::errno::EINTR)) => continue,
                    Some(Err(poll::errno::EAGAIN)) => {}
                    Some(Err(_)) => open = false,
                }
                break;
            }
            if open && hear_line(again.clone(), Arc::downgrade(&heard)).is_ok() {
                if said {
                    heard.spoke();
                }
            } else {
                heard.line_ended(&again);
            }
        }),
    )
}

/// Has the loop say when somebody connects next.
fn wait(heard: &Arc<Heard>) {
    let again = heard.clone();
    let waits = heard.socket.when(
        false,
        Box::new(move |ready| {
            // Closed meanwhile: the program is not waited for any more.
            if ready {
                again.came();
                wait(&again);
            }
        }),
    );
    if let Err(why) = waits {
        eprintln!("the guest is not told any more when a program listens again: {why}");
    }
}

/// Waits for `program` to say that it listens again, which `presence` hears. `None`, after
/// saying why, when the host cannot.
pub(super) fn returns(program: &Program, presence: &Arc<Presence>) -> Option<Returns> {
    let path = listens_path(&program.place)?;
    let made = listens_socket(&path).and_then(Busy::new);
    let socket = match made {
        Ok(socket) => socket,
        Err(why) => {
            eprintln!(
                "the guest is not told when {} listens again, only when it connects: {why}",
                program.name
            );
            return None;
        }
    };
    let heard = Arc::new(Heard {
        socket,
        presence: presence.clone(),
        keeper: program.keeper,
        room: Mutex::default(),
    });
    wait(&heard);
    Some(Returns { heard, path })
}

/// Tells the kernel's process that the program that serves the guest at `place` listens (again):
/// connects to its socket for that, as the program's keeper. An error when no kernel's process
/// has such a socket, which is so when none runs: its guest then connects when it starts.
///
/// The program keeps what this gives for as long as it listens, and says over it when it has
/// room again ([`Listening::has_room`]): the kernel's process then has a connection of its guest
/// that found the program's queue full wait for that. Dropped, or when the program ends, the
/// kernel's process hears it, and such a connection is refused as one that nobody takes.
pub fn listening_again(place: &str) -> io::Result<Listening> {
    let path = listens_path(place).ok_or(io::ErrorKind::InvalidInput)?;
    let fd = unix_socket(false)?;
    // The kernel's process hears another program this very moment: Linux waits for room, as
    // long as Windows waits for a pipe.
    wait_for_room(&fd);
    connect_to(fd.as_raw_fd(), &path)?;
    Ok(Listening(fd))
}

/// A program's connection to the kernel's process, over which it said that it listens.
pub struct Listening(OwnedFd);

impl Listening {
    /// Says that the program has room again, when the kernel's process asked, and whether it
    /// asked. The program calls it each time it took connections, once its listening socket has
    /// nobody more to take (`accept` says `EAGAIN`). It does not wait, and it costs one call when
    /// nobody asked. An error when the kernel's process is gone.
    pub fn has_room(&self) -> io::Result<bool> {
        let fd = self.0.as_raw_fd();
        let mut asked = false;
        loop {
            let mut bytes = [0u8; 64];
            // SAFETY: room of the size given, this frame's.
            let got = unsafe { libc::recv(fd, bytes.as_mut_ptr().cast(), 64, libc::MSG_DONTWAIT) };
            match checked(got) {
                Ok(0) => return Err(io::ErrorKind::NotConnected.into()),
                Ok(_) => asked = true,
                Err(poll::errno::EINTR) => {}
                Err(poll::errno::EAGAIN) => break,
                Err(error) => return Err(io::Error::from_raw_os_error(error)),
            }
        }
        if !asked {
            return Ok(false);
        }
        match put(fd, &ROOM, 1) {
            // A word it has not read yet says the same.
            Ok(_) | Err(poll::errno::EAGAIN) => Ok(true),
            Err(error) => Err(io::Error::from_raw_os_error(error)),
        }
    }
}

/// Takes the connections of programs of the host to one socket of the guest, as long as it
/// lives. Dropped, its socket's file goes too.
pub(super) struct Door {
    doorway: Arc<Doorway>,
    path: PathBuf,
}

struct Doorway {
    /// The socket's place among them.
    index: usize,
    /// Who may connect besides the host's service.
    keeper: Keeper,
    socket: Busy,
    links: Weak<Shared>,
}

impl Drop for Door {
    fn drop(&mut self) {
        // What waits ends as given up, and nothing waits again.
        self.doorway.socket.close();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Connects to the guest's socket that the kernel's process gives programs of the host at the
/// path `place` ([`super::Reach`]). The kernel's process says who may: the host's service, and
/// for a reach kept by [`Keeper::User`] its own user too; it ends at once the connection of
/// anyone else. An error when no kernel's process has such a place, which is so when none runs.
pub fn reach(place: &str) -> io::Result<std::os::unix::net::UnixStream> {
    std::os::unix::net::UnixStream::connect(place)
}

/// Takes the connections to the guest's socket `index` at the path `place`, where this process
/// makes a socket, of those `keeper` lets in. An error when it cannot, or when somebody listens
/// there.
pub(super) fn door(
    index: usize,
    place: &str,
    keeper: Keeper,
    links: &Arc<Shared>,
) -> io::Result<Door> {
    let path = PathBuf::from(place);
    let socket = listens_socket(&path).and_then(Busy::new)?;
    let doorway = Arc::new(Doorway {
        index,
        keeper,
        socket,
        links: Arc::downgrade(links),
    });
    enter_when(&doorway);
    Ok(Door { doorway, path })
}

impl Doorway {
    /// Takes everyone who connected: the host's service, and this process's user where the
    /// door lets the user in, each have a connection to the guest's socket.
    fn came(&self) {
        loop {
            let taken = self.socket.with(|fd| poll::accept(fd, false));
            let Some(Ok(taken)) = taken.map(checked) else {
                return;
            };
            // SAFETY: made just now, and this function's own.
            let taken = unsafe { OwnedFd::from_raw_fd(taken as RawFd) };
            let fd = taken.as_raw_fd();
            let user_may = self.keeper == Keeper::User && kept_by(fd, Keeper::User);
            if !user_may && !kept_by(fd, Keeper::Service) {
                continue;
            }
            let (Ok(pipe), Some(links)) = (Busy::new(taken), self.links.upgrade()) else {
                continue;
            };
            links.reached(self.index, Box::new(Pipe(pipe, Arc::default())));
        }
    }
}

/// Has the loop say when somebody connects next.
fn enter_when(doorway: &Arc<Doorway>) {
    let again = doorway.clone();
    let waits = doorway.socket.when(
        false,
        Box::new(move |ready| {
            // Closed meanwhile: nobody is taken any more.
            if ready {
                again.came();
                enter_when(&again);
            }
        }),
    );
    if let Err(why) = waits {
        eprintln!("programs of the host cannot reach the guest's socket any more: {why}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn fr49_root_is_told_by_its_user_only_where_the_namespace_maps_it() {
        // The host's own namespace, and one that maps root to itself.
        assert_eq!(root_in("         0          0 4294967295\n"), Some(0));
        assert_eq!(root_in("0 0 1\n1000 1000 1\n"), Some(0));
        // A container that maps only its user: root shows as the overflow user, as every
        // other user it does not map, so no user here is root.
        assert_eq!(root_in("1000 1000 1\n"), None);
        assert_eq!(root_in("0 100000 65536\n"), None);
        assert_eq!(root_in(""), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn fr49_in_a_container_nobody_is_the_service_unless_its_starter_says_so() {
        // No starter gave this test a socket to ask over: whoever is at the other end, the
        // starter's word is missing, and no user's word stands in for it.
        let (one, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let one = OwnedFd::from(one);
        assert_eq!(crate::pressure::service_at(one.as_raw_fd()), None);
        if root_here().is_none() {
            assert!(!kept_by(one.as_raw_fd(), Keeper::Service));
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn fr48_on_macos_the_service_is_the_launchd_agent_that_started_the_kernel() {
        assert!(is_service(Some(700), 501, 700, 501));
        // Root is not the service on macOS, nor is another program of the same user.
        assert!(!is_service(Some(700), 0, 700, 501));
        assert!(!is_service(Some(701), 501, 700, 501));
        // Once the starter ended, launchd is the parent and nobody is the service.
        assert!(!is_service(Some(1), 501, 1, 501));
        assert!(!is_service(None, 501, 700, 501));
        // A program of this test's own, at the other end, is not this test's parent.
        let (one, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let one = OwnedFd::from(one);
        // SAFETY: the call only answers.
        assert_eq!(
            peer_process(one.as_raw_fd()),
            Some(unsafe { libc::getpid() })
        );
        assert!(!kept_by(one.as_raw_fd(), Keeper::Service));
        assert!(kept_by(one.as_raw_fd(), Keeper::User));
    }

    /// Whoever hears of a descriptor may hold the last of what keeps it heard, as when a guest's thread ended just
    /// then. The one thread that hears all of them goes on.
    #[test]
    fn nfr5_who_hears_of_a_descriptor_may_let_go_of_it() {
        let (one, mut other) = std::os::unix::net::UnixStream::pair().unwrap();
        let kept: Arc<Mutex<Option<Hearing>>> = Arc::default();
        let lets_go = kept.clone();
        let (say, said) = std::sync::mpsc::channel();
        let hearing = hear(one.into(), move |_| {
            drop(locked(&lets_go).take());
            let _ = say.send(());
            true
        });
        *locked(&kept) = Some(hearing.unwrap());
        std::io::Write::write_all(&mut other, b"1").unwrap();
        let long = std::time::Duration::from_secs(60);
        said.recv_timeout(long)
            .expect("the thread that hears waits for itself");
        // It is closed, and what is said to others is heard.
        let mut end = [0];
        let _ = other.set_read_timeout(Some(long));
        let left = std::io::Read::read(&mut other, &mut end);
        assert!(
            matches!(left, Ok(0))
                || left.is_err_and(|it| it.kind() == io::ErrorKind::ConnectionReset)
        );
        let (another, mut speaks) = std::os::unix::net::UnixStream::pair().unwrap();
        let (say, said) = std::sync::mpsc::channel();
        let _hearing = hear(another.into(), move |_| {
            let _ = say.send(());
            false
        });
        std::io::Write::write_all(&mut speaks, b"1").unwrap();
        said.recv_timeout(long).unwrap();
    }

    #[test]
    fn fr49_a_program_says_it_listens_again_beside_its_own_socket() {
        assert_eq!(
            listens_path("/run/user/1000/dsa/camera.sock"),
            Some(PathBuf::from("/run/user/1000/dsa/camera.sock.listens"))
        );
        assert_eq!(listens_path("/run/dsa/"), None);
    }

    #[test]
    fn fr49_a_unix_socket_address_holds_its_path_and_no_longer_one() {
        let (address, length) = unix_address(Path::new("/run/dsa/a")).unwrap();
        assert_eq!(address.sun_family, libc::AF_UNIX as libc::sa_family_t);
        // The path's 10 bytes and the zero byte after them: the length Linux itself gives a
        // path's address (`getsockname`), so an address made here compares equal to the one the
        // host reports, and it never reads as an abstract name, which has no zero at its end.
        assert_eq!(
            length as usize,
            std::mem::offset_of!(libc::sockaddr_un, sun_path) + 11
        );
        let long = "/".repeat(200);
        assert!(unix_address(Path::new(&long)).is_none());
    }

    #[test]
    fn fr49_a_path_too_long_for_a_unix_socket_is_refused_with_why() {
        let long = format!("/{}", "a".repeat(120));
        let error = socket_address(Path::new(&long)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("121 bytes"));
    }

    #[test]
    fn fr49_what_is_given_up_runs_on_the_loops_thread_once() {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let busy = Busy::new(OwnedFd::from(a)).unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        let here = std::thread::current().id();
        busy.when(
            false,
            Box::new(move |ready| told.send((ready, std::thread::current().id())).unwrap()),
        )
        .unwrap();
        busy.cancel();
        let (ready, on) = heard
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(!ready);
        assert_ne!(on, here);
        drop(b);
    }
}
