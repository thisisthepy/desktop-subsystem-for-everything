//! How the kernel's process starts a guest process on macOS and reaches it: the host process
//! runs the guest's code in a compartment of Hypervisor.framework, maps the pieces of the pool it
//! is given, and is handed what it shares with the kernel's process in two ways.
//!
//! - Descriptors (its first thread's channel, its control, its line of stops, and two sockets)
//!   are at fixed numbers when it starts ([`start_line`]). Those that come later go over the
//!   sockets: the files the kernel's changes name over the files' socket, which the process reads
//!   when it applies them, and the rest (a new thread's channel, or a socket that a thread of the
//!   process made, behind that thread's place) over the handing socket. Who asks the host for names
//!   and the ways of proxies for the process ([`crate::answers`]) hands over the socket of each way in
//!   the same manner ([`Hands`]), behind the number of its request.
//! - Memory is named by Mach ports. When the process meets the kernel's process it is answered with
//!   the entry for its own pages and the piece of the pool its queue of changes is in
//!   ([`dsx_memory::Peer::meet`]). The other pieces are sent to it as they are needed, each before
//!   the change that tells of it ([`Guest::give_piece`]).

#[path = "theirs.macos.rs"]
mod theirs;

use self::theirs::{Line, Theirs};
use super::{socket_in, wait_of, Asked, Control, Controls};
use crate::answers::Answers;
use crate::child::Child;
use crate::guests::Handing;
use crate::priority::Level;
use crate::tie::Tie;
use crate::Start;
use dsx_kernel::apart::Done;
use dsx_kernel::links::{hear, Fetch, Hearing, PipeEnd};
use dsx_kernel::waits::noted;
use dsx_memory::{Changes, Peer, Pool, VIEW};
use dsx_syscall::channel::Socket;
use dsx_syscall::{Channel, Reply, Request, Stops};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Error, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// The fixed numbers of what a guest process starts with.
pub const CHANNEL: RawFd = 3;
/// The socket the files of the kernel's changes come over, each behind the number it is given.
pub const FILES_SOCKET: RawFd = 4;
/// The socket other descriptors go over, both ways.
pub const HAND_SOCKET: RawFd = 5;
pub const CONTROL: RawFd = 6;
pub const STOPS: RawFd = 7;
/// The end of a pipe that is written to when a thread asks that the kernel's process let go.
pub const BELL: RawFd = 8;
/// The numbers the process keeps the files of the kernel's changes at, from this one on: the
/// kernel's process chooses them, so a change names a file by the descriptor it is at.
pub const FIRST_FILE: u32 = 256;
/// How many files a process has at once at most.
pub const FILES: u32 = 8192;

/// The line a guest process starts with.
pub fn start_line(pool_len: u64, changes_at: u64, changes_pages: u64) -> Start {
    Start {
        pool: 0,
        pool_len,
        channel: [
            CHANNEL as usize,
            FILES_SOCKET as usize,
            HAND_SOCKET as usize,
        ],
        control: [CONTROL as usize, 0, 0],
        stops: [STOPS as usize, 0],
        bell: BELL as usize,
        changes_at,
        changes_pages,
        own_at: 0,
        barriers: 0,
        pool_at: 0,
        block: Default::default(),
        files_end: 0,
        empties: false,
        kernel: [0; crate::start::KERNEL],
        rings: Vec::new(),
        platform: Vec::new(),
    }
}

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

/// The end of a guest process's host process, watched. When the process ends, for whatever
/// reason, every channel of its threads that the kernel's side still holds is closed: no
/// thread of the kernel that waits for a request of one of them waits for ever.
pub struct Watch {
    /// The channels of the process's threads, for as long as the kernel's side holds them.
    channels: Arc<Mutex<Vec<Weak<Channel>>>>,
    /// The process's number, until its end is taken in: the host may give it to another then.
    there: Arc<Mutex<Option<libc::pid_t>>>,
    child: Arc<Mutex<Child>>,
    ended: Mutex<Receiver<Result<ExitStatus>>>,
    /// What is let go of once the process ended ([`Watch::keep`]). `None` from then on.
    kept: Kept,
}

type Kept = Arc<Mutex<Option<Vec<Box<dyn Send + Sync>>>>>;

impl Watch {
    /// Watches `child`, whose channels so far are `channels`, from a thread of its own. Once they
    /// are closed, `asked` is called: whoever waits for a word of its threads hears that none comes.
    pub fn start(
        child: impl Into<Child>,
        channels: &[&Arc<Channel>],
        asked: &Asked,
    ) -> Result<Self> {
        let channels = Arc::new(Mutex::new(
            (channels.iter())
                .map(|channel| Arc::downgrade(channel))
                .collect::<Vec<_>>(),
        ));
        let (send, ended) = mpsc::channel();
        let watched = channels.clone();
        let child = child.into();
        let pid = child.id() as libc::pid_t;
        let there = Arc::new(Mutex::new(Some(pid)));
        let number = pid;
        let known = there.clone();
        let child = Arc::new(Mutex::new(child));
        let waited = child.clone();
        let kept: Kept = Arc::new(Mutex::new(Some(Vec::new())));
        let left = kept.clone();
        let asked = asked.clone();
        std::thread::Builder::new()
            .name("guest process watch".into())
            .spawn(move || {
                // Not locked while it runs: whoever ends it needs it then.
                wait_for_end(pid);
                let status = {
                    let mut there = locked(&known);
                    *there = None;
                    locked(&waited).wait()
                };
                // The guest's process is killed with it, which is all that the guest's kernel can
                // say: what the host ended it for is said here.
                let code = status.as_ref().ok().and_then(ExitStatus::code);
                if let Some(why) = code.and_then(|code| crate::ended::by_the_host(code as u32)) {
                    eprintln!(
                        "the host process {number} of a guest process was ended by the host: {why}"
                    );
                }
                for channel in locked(&watched).iter() {
                    if let Some(channel) = channel.upgrade() {
                        channel.close();
                    }
                }
                if let Some(asked) = asked.get() {
                    asked();
                }
                let gone = locked(&left).take();
                drop(gone);
                let _ = send.send(status);
            })?;
        Ok(Self {
            channels,
            there,
            child,
            ended: Mutex::new(ended),
            kept,
        })
    }

    /// Does `work` with the process's number, unless it has ended.
    fn while_there(&self, work: impl FnOnce(libc::pid_t) -> Result<()>) -> Result<()> {
        locked(&self.there).map_or(Ok(()), work)
    }

    /// Keeps `held` until the process has ended, and lets go of it at once when it has.
    pub fn keep(&self, held: Box<dyn Send + Sync>) {
        let mut held = Some(held);
        if let Some(kept) = &mut *locked(&self.kept) {
            kept.extend(held.take());
        }
        drop(held);
    }

    /// The process that is watched.
    pub fn child(&self) -> &Arc<Mutex<Child>> {
        &self.child
    }

    /// The channels that the kernel's side still holds.
    #[cfg(feature = "settle-dump")]
    pub fn channels(&self) -> Vec<Arc<Channel>> {
        (locked(&self.channels).iter())
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// Closes `channel` too when the process ends. Those the kernel's side let go of are
    /// forgotten here.
    pub fn add(&self, channel: &Arc<Channel>) {
        let mut channels = locked(&self.channels);
        channels.retain(|known| known.strong_count() > 0);
        channels.push(Arc::downgrade(channel));
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(self) -> Result<ExitStatus> {
        self.ended
            .into_inner()
            .unwrap_or_else(|held| held.into_inner())
            .recv()
            .unwrap_or_else(|_| Err(Error::other("the watch of the process is gone")))
    }
}

/// Waits until the child `pid`, which was killed, runs nothing any more. Its end is not taken in meanwhile.
fn wait_until_gone(pid: libc::pid_t) -> Result<()> {
    // SAFETY: the call takes nothing.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and this function's own.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    // SAFETY: zeros are a valid record.
    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
    event.ident = pid as usize;
    event.filter = libc::EVFILT_PROC;
    event.flags = libc::EV_ADD | libc::EV_ONESHOT;
    event.fflags = libc::NOTE_EXIT;
    let mut told = event;
    loop {
        // SAFETY: one record to read and one to write, both this frame's.
        let came =
            unsafe { libc::kevent(queue.as_raw_fd(), &event, 1, &mut told, 1, std::ptr::null()) };
        match came {
            // The host says so in the record where it has no such process to watch: it ended before.
            1 => return Ok(()),
            _ => match Error::last_os_error() {
                error if error.kind() == std::io::ErrorKind::Interrupted => {}
                error if error.raw_os_error() == Some(libc::ESRCH) => return Ok(()),
                error => return Err(error),
            },
        }
    }
}

/// Waits until the child `pid` has ended, and leaves its end to be taken in.
fn wait_for_end(pid: libc::pid_t) {
    loop {
        // SAFETY: zeros are a valid record, which the call fills.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let how = libc::WEXITED | libc::WNOWAIT;
        // SAFETY: as above.
        let done = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, how) };
        if done == 0 || Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Two connected Unix sockets, kept from the programs this process starts, whose writes to an
/// end whose other is gone fail rather than end the process.
pub(crate) fn pair() -> Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for the two descriptors.
    let made = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, ends.as_mut_ptr()) };
    if made != 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and this function's own.
    let ends = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    // The host makes no socket that a started program does not get: each end is kept from them.
    for end in [&ends.0, &ends.1] {
        // SAFETY: a descriptor of this function's own.
        if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(Error::last_os_error());
        }
        // A write to an end whose other is gone fails, and does not end the process.
        let on: libc::c_int = 1;
        // SAFETY: an option of the size said.
        unsafe {
            libc::setsockopt(
                end.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                std::ptr::from_ref(&on).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
    }
    Ok(ends)
}

/// Sends `bytes`, with `fd` if there is one, as one message over `socket`. When the other end has
/// not taken what was sent before and there is no room, this does not wait for it:
/// [`std::io::ErrorKind::WouldBlock`].
pub(crate) fn send(socket: RawFd, bytes: &[u8], fd: Option<RawFd>) -> Result<()> {
    send_as(socket, bytes, fd.as_slice(), libc::MSG_DONTWAIT)
}

/// As [`send`], and waits until there is room.
pub(crate) fn send_all(socket: RawFd, bytes: &[u8], fd: Option<RawFd>) -> Result<()> {
    loop {
        match send_as(socket, bytes, fd.as_slice(), 0) {
            Err(broken) if broken.kind() == std::io::ErrorKind::Interrupted => {}
            sent => return sent,
        }
    }
}

/// With at most two descriptors.
fn send_as(socket: RawFd, bytes: &[u8], fds: &[RawFd], flags: libc::c_int) -> Result<()> {
    let mut io = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    let mut control = [0u64; 4];
    // SAFETY: a zeroed msghdr is valid; the fields set below point at this frame's own buffers.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    if !fds.is_empty() {
        let length = size_of_val(fds) as u32;
        message.msg_control = control.as_mut_ptr().cast();
        // SAFETY: a plain computation.
        message.msg_controllen = unsafe { libc::CMSG_SPACE(length) };
        assert!(message.msg_controllen as usize <= size_of_val(&control));
        // SAFETY: the control buffer has room for one header with the descriptors.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(length);
            for (index, &fd) in fds.iter().enumerate() {
                let place = libc::CMSG_DATA(header).cast::<RawFd>().add(index);
                place.write_unaligned(fd);
            }
        }
    }
    // SAFETY: the message's buffers live for the call.
    if unsafe { libc::sendmsg(socket, &message, flags) } < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Receives one message of `N` bytes over `socket`, and the descriptor it carries, if any, kept
/// from the programs this process starts. `None` when the other end is gone, or, with `now`,
/// when no message waits. A message with several carries none, and all of them are closed: macOS
/// opens every descriptor of a message, also those the receiver left no room for, and a guest's
/// host process is trusted with no more than the one it was asked for.
pub(crate) fn receive<const N: usize>(
    socket: RawFd,
    now: bool,
) -> Option<([u8; N], Option<OwnedFd>)> {
    let (got, bytes, mut carried) = receive_every(socket, now);
    let one = if carried.len() == 1 {
        carried.pop()
    } else {
        None
    };
    // Only now: a message of no bytes may carry descriptors too.
    (got > 0).then_some((bytes, one))
}

/// As [`receive`], with what the host's call returned and every descriptor that came.
pub(crate) fn receive_every<const N: usize>(
    socket: RawFd,
    now: bool,
) -> (isize, [u8; N], Vec<OwnedFd>) {
    let mut bytes = [0u8; N];
    let mut io = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: N,
    };
    // The most a message of macOS carries beside its bytes: 2 KiB.
    let mut control = [0u64; 256];
    // SAFETY: as in `send`.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as u32;
    let got = loop {
        // SAFETY: the message's buffers live for the call.
        let got = unsafe {
            libc::recvmsg(
                socket,
                &mut message,
                if now { libc::MSG_DONTWAIT } else { 0 },
            )
        };
        if got < 0 && Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break got;
    };
    let mut every = Vec::new();
    if got < 0 {
        return (got, bytes, every);
    }
    // SAFETY: the host filled the control buffer and its length.
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    // SAFETY: `header` points into `control` when it is not null.
    let carried = !header.is_null()
        && unsafe {
            (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS
        };
    if carried {
        // SAFETY: plain arithmetic of the header's size, and the length the host wrote.
        let length = unsafe { (*header).cmsg_len - libc::CMSG_LEN(0) } as usize;
        for index in 0..length / size_of::<RawFd>() {
            // SAFETY: an SCM_RIGHTS message carries this many descriptors, now this process's.
            every.push(unsafe {
                let fd = (libc::CMSG_DATA(header).cast::<RawFd>().add(index)).read_unaligned();
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                OwnedFd::from_raw_fd(fd)
            });
        }
    }
    (got, bytes, every)
}

/// The numbers of the files a process has now.
#[derive(Default)]
struct FileNumbers {
    free: Vec<u32>,
    next: u32,
    /// Those taken back that the process has not been told of, oldest first: there was no room.
    untold: VecDeque<u32>,
    /// How many messages were sent.
    sent: u64,
}

/// The sockets that the process hands over, each behind the place of the thread that was asked for
/// it or the number of a proxy's request. Nothing here waits for the process.
pub(crate) struct Hands {
    line: Arc<Line>,
    asked: Mutex<Asks>,
    /// What nobody wants and the process may still have ([`Hands::leave`]). Whatever is here is let
    /// go of once the process ended.
    left: Mutex<Vec<Theirs>>,
    child: Arc<Mutex<Child>>,
}

#[derive(Default)]
struct Asks {
    /// The threads that are asked for one, by their places, with what came of each.
    threads: BTreeMap<u32, Option<Theirs>>,
    /// The requests to a proxy whose one message is not used yet, by their numbers.
    ways: BTreeMap<u32, Hand>,
    /// The number the last request had.
    last: u32,
}

/// The bit that the numbers of requests have and no thread's place does.
const REQUEST: u32 = 1 << 31;

/// Where the process's control says it is when it hands one over ([`Guest::make_socket`]): the place
/// of no thread.
///
/// [`Guest::make_socket`]: crate::guests::Process::make_socket
pub(crate) const CONTROL_PLACE: u32 = REQUEST - 1;

/// How many sockets that nobody wants a process may still have ([`Hands::left`]). One that does as it
/// is asked has them for moments, for a request or a thread that ended meanwhile. Each is a
/// descriptor of this process's.
const KEEPS_MOST: usize = 256;

/// Why a process is ended that did not let go of what it handed over.
const KEPT: &str = "it kept a socket that is to be the kernel's alone";

/// The one message of a request to a proxy.
enum Hand {
    Waits,
    /// What it had, which is none where the process found no way.
    Came(Option<Theirs>),
    /// It is let go of as it comes: the guest's program is gone.
    Unwanted,
}

impl Hands {
    /// Those that `child` hands over the other end of `line`.
    pub(crate) fn new(line: OwnedFd, child: Arc<Mutex<Child>>) -> Arc<Self> {
        Self::over(Arc::new(Line::new(line)), child)
    }

    fn over(line: Arc<Line>, child: Arc<Mutex<Child>>) -> Arc<Self> {
        Arc::new(Self {
            line,
            asked: Mutex::default(),
            left: Mutex::default(),
            child,
        })
    }

    /// Sends the process `bytes` with `fds`, at most two, over the same line. This does not wait for room.
    pub(crate) fn give(&self, bytes: &[u8], fds: &[RawFd]) -> Result<()> {
        send_as(self.line.as_raw_fd(), bytes, fds, libc::MSG_DONTWAIT)
    }

    /// The process finds the end behind what it was given, and still hands over what it is asked for.
    pub(crate) fn gives_no_more(&self) {
        // SAFETY: a plain call on this value's own socket.
        unsafe { libc::shutdown(self.line.as_raw_fd(), libc::SHUT_WR) };
    }

    /// The thread at `place` is to hand one over.
    fn expect(&self, place: u32) {
        // Two threads that say they are at one place.
        if let Some(came) = locked(&self.asked).threads.insert(place, None) {
            self.refuse("two threads of it say that they are at one place", came);
        }
    }

    /// The process did what it was not asked, as `why` says, and `sent` this.
    fn refuse(&self, why: &str, sent: impl IntoIterator<Item = Theirs>) {
        super::end(&self.child, why);
        self.leave(sent);
    }

    /// Lets go of `sent`, and of what was left before: of each once the process has it no more, which
    /// could have its close wait until then.
    fn leave(&self, sent: impl IntoIterator<Item = Theirs>) {
        let mut left = locked(&self.left);
        left.extend(sent);
        let all = std::mem::take(&mut *left);
        left.extend(all.into_iter().filter_map(|it| it.alone().err()));
    }

    /// Takes in what was sent, for those of `asked`. A thread sends its own before it says so. The
    /// first message that nobody asked for ends the process, and no more is read.
    fn take_in(&self, asked: &mut Asks) {
        self.leave(None);
        let unasked = "it handed over what nobody asked for";
        while let Some((from, mut sent)) = Theirs::receive(self.line.as_raw_fd()) {
            let Some(from) = from else {
                return self.refuse(unasked, sent);
            };
            if from & REQUEST == 0 {
                match asked.threads.get_mut(&from) {
                    Some(came) if came.is_none() && sent.len() == 1 => *came = sent.pop(),
                    _ => return self.refuse(unasked, sent),
                }
                continue;
            }
            match asked.ways.get_mut(&from) {
                Some(way @ Hand::Waits) if sent.len() <= 1 => *way = Hand::Came(sent.pop()),
                Some(Hand::Unwanted) if sent.len() <= 1 => {
                    asked.ways.remove(&from);
                    self.leave(sent);
                }
                _ => return self.refuse(unasked, sent),
            }
        }
    }

    /// The process is asked for the way of a request.
    pub(crate) fn wants(self: &Arc<Self>) -> Wanted {
        let mut asked = locked(&self.asked);
        // What came for those that nobody wants is let go of no later than here, so what the
        // process sends has room.
        self.take_in(&mut asked);
        if locked(&self.left).len() > KEEPS_MOST {
            super::end(&self.child, "it keeps too many sockets that nobody wants");
        }
        loop {
            asked.last = asked.last.wrapping_add(1) | REQUEST;
            let number = asked.last;
            if let Entry::Vacant(free) = asked.ways.entry(number) {
                free.insert(Hand::Waits);
                return Wanted {
                    hands: self.clone(),
                    number,
                };
            }
        }
    }

    /// The thread at `place` says that it handed one over, which stays here: macOS takes a socket that
    /// only a message holds for one that nobody can reach, and shuts it, so the thread closes its own
    /// only after this.
    fn sent(&self, place: u32) -> Result<()> {
        let mut asked = locked(&self.asked);
        self.take_in(&mut asked);
        if matches!(asked.threads.get(&place), Some(Some(_))) {
            return Ok(());
        }
        let kept = asked.threads.remove(&place).flatten();
        self.refuse(
            "a thread said that it handed over a socket, and did not",
            kept,
        );
        Err(no_socket_alone())
    }

    /// The one of the thread at `place`, which says that it closed its own: a descriptor that no other
    /// process has ([`Theirs`]).
    fn alone(&self, place: u32) -> Result<usize> {
        let mut asked = locked(&self.asked);
        self.take_in(&mut asked);
        let shared = match (asked.threads.remove(&place).flatten()).map(Theirs::alone) {
            Some(Ok(socket)) => return Ok(socket.into_raw_fd() as usize),
            shared => shared.and_then(std::result::Result::err),
        };
        self.refuse(KEPT, shared);
        Err(no_socket_alone())
    }

    /// Has the process make one on its `control`, and returns it once it is the kernel's alone.
    fn made_by(&self, control: &Control, kind: Socket) -> Result<usize> {
        self.expect(CONTROL_PLACE);
        if let Err(error) = control.make(kind, |_| self.sent(CONTROL_PLACE)) {
            self.forget(CONTROL_PLACE);
            return Err(error);
        }
        // The control closes its own before it does what it is asked next.
        if !control.settle() {
            self.forget(CONTROL_PLACE);
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.alone(CONTROL_PLACE)
    }

    /// Nobody wants what the thread at `place` was asked for, which now said something or is gone.
    fn forget(&self, place: u32) {
        let mut asked = locked(&self.asked);
        self.take_in(&mut asked);
        // The thread still has its own, until it hears the answer.
        self.leave(asked.threads.remove(&place).flatten());
    }
}

/// Why a process that did not do what it was asked gives no socket: it is ended.
fn no_socket_alone() -> Error {
    Error::new(
        std::io::ErrorKind::BrokenPipe,
        "the guest process did not hand over a socket that is the kernel's alone",
    )
}

/// The socket of a request to a proxy. Dropped, it is not wanted, whether it came yet or not.
pub(crate) struct Wanted {
    hands: Arc<Hands>,
    number: u32,
}

impl Wanted {
    /// The number of the request.
    pub(crate) fn number(&self) -> u32 {
        self.number
    }

    /// The process was not asked after all, so nothing comes.
    pub(crate) fn never_asked(self) {
        locked(&self.hands.asked).ways.remove(&self.number);
    }

    /// The process says that it handed over the socket it calls `number`.
    pub(crate) fn came(&self, number: usize) -> Result<()> {
        let mut asked = locked(&self.hands.asked);
        self.hands.take_in(&mut asked);
        let came = matches!(asked.ways.get(&self.number), Some(Hand::Came(Some(_))));
        if came && number == self.number as usize {
            return Ok(());
        }
        (self.hands).refuse("it said that it handed over a socket, and did not", None);
        Err(Error::other("the guest process handed over no socket"))
    }

    /// The descriptor, once the process says that it let go of its own.
    pub(crate) fn alone(self) -> Result<OwnedFd> {
        let came = locked(&self.hands.asked).ways.remove(&self.number);
        let shared = match came {
            Some(Hand::Came(Some(socket))) => match socket.alone() {
                Ok(socket) => return Ok(socket),
                Err(shared) => Some(shared),
            },
            _ => None,
        };
        self.hands.refuse(KEPT, shared);
        Err(Error::other(
            "the guest process kept a socket that is to be the kernel's alone",
        ))
    }
}

impl Drop for Wanted {
    fn drop(&mut self) {
        let mut asked = locked(&self.hands.asked);
        self.hands.take_in(&mut asked);
        match asked.ways.get_mut(&self.number) {
            Some(way @ Hand::Waits) => *way = Hand::Unwanted,
            Some(Hand::Came(_)) => {
                if let Some(Hand::Came(came)) = asked.ways.remove(&self.number) {
                    self.hands.leave(came);
                }
            }
            _ => {}
        }
    }
}

/// Has `asked` be called each time the process rings `bell`, the end of its pipe that is read from.
fn hear_bell(bell: OwnedFd, asked: &Asked) -> Result<Hearing> {
    let asked = asked.clone();
    hear(bell, move |fd| {
        let mut rings = [0u8; 256];
        // SAFETY: the room is this frame's. There is something to read, or the end.
        let read = unsafe { libc::read(fd, rings.as_mut_ptr().cast(), rings.len()) };
        if let Some(asked) = asked.get() {
            asked();
        }
        read > 0 || (read < 0 && Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock)
    })
}

/// Starts `program` with `arguments` as [`Child::start`] does, while no descriptor of another process's is
/// on its way here.
pub(crate) fn start_child(
    program: &Path,
    arguments: &[&str],
    input: RawFd,
    handed: &[RawFd],
) -> Result<Child> {
    let _starting = theirs::starting();
    Child::start(program, arguments, input, handed)
}

/// Has no call of `fd` wait.
pub(crate) fn at_once(fd: &OwnedFd) -> Result<()> {
    // SAFETY: an open descriptor of the caller's.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) != 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

/// A guest process, from the kernel's side.
pub struct Guest {
    pid: u32,
    /// The channel of the process's first thread.
    pub channel: Arc<Channel>,
    /// The process's queue of address space changes.
    pub changes: Changes,
    peer: Peer,
    pool: Arc<Pool>,
    /// The pieces of the pool the process was given: where each is, and its number
    /// ([`Pool::piece`]).
    pieces: Mutex<BTreeMap<u64, u64>>,
    files_socket: Arc<Line>,
    file_numbers: Mutex<FileNumbers>,
    /// The handing socket, held while one descriptor goes over it to the process and its request is
    /// answered. What comes over it from the process is `hands`'.
    hand_socket: Mutex<Arc<Line>>,
    hands: Arc<Hands>,
    _bell: Hearing,
    _tie: Tie,
    control: Controls,
    stops: Stops,
    /// Who asks the host for names and the ways of proxies for the process.
    answers: Answers,
    watch: Watch,
}

impl Guest {
    /// Starts `program`, the host process of a guest process, over `pool`. The process's
    /// queue of changes is in `changes_pages` committed, zeroed pages of the pool from
    /// `changes_at`. `asked` is called whenever a thread asks that was let go ([`Channel::let_go`]),
    /// and when the process ended.
    pub fn start(
        program: &Path,
        pool: &Arc<Pool>,
        changes_at: u64,
        changes_pages: u64,
        asked: &Asked,
    ) -> Result<Self> {
        let queue = (changes_at, changes_pages);
        Self::start_with(program, pool, queue, Default::default(), &[], asked)
    }

    /// As [`Guest::start`], where the kernel's code is to run in the process's compartment too: `kernel` is
    /// [`Start::kernel`], and `rings` [`Start::rings`].
    pub fn start_with(
        program: &Path,
        pool: &Arc<Pool>,
        (changes_at, changes_pages): (u64, u64),
        kernel: [u64; crate::start::KERNEL],
        rings: &[usize],
        asked: &Asked,
    ) -> Result<Self> {
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        let control = Arc::new(Channel::create(Channel::SPIN)?);
        let stops = Stops::create()?;
        let (files_socket, files_theirs) = pair()?;
        let (hand_socket, hand_theirs) = pair()?;
        let (files_socket, hand_socket) = (
            Arc::new(Line::new(files_socket)),
            Arc::new(Line::new(hand_socket)),
        );
        // Nobody waits at either end: the process when nobody reads, and the kernel's side when
        // there is nothing to read.
        let (bell, bell_theirs) = crate::names::one_way()?;
        at_once(&bell)?;
        at_once(&bell_theirs)?;
        let bell = hear_bell(bell, asked)?;
        // In the order of the fixed numbers, from CHANNEL.
        let handed: [RawFd; 6] = [
            channel.handles()[0] as RawFd,
            files_theirs.as_raw_fd(),
            hand_theirs.as_raw_fd(),
            control.handles()[0] as RawFd,
            stops.handles()[0] as RawFd,
            bell_theirs.as_raw_fd(),
        ];
        let (input, input_theirs) = pair()?;
        let mut child = start_child(program, &[], input_theirs.as_raw_fd(), &handed)?;
        drop((files_theirs, hand_theirs, bell_theirs, input_theirs));
        let queue_piece = changes_at - changes_at % VIEW;
        let started = Tie::of(&child).and_then(|tie| {
            let (peer, queue_made) = Peer::meet(child.id(), pool, queue_piece)?;
            let line = Start {
                kernel,
                rings: rings.to_vec(),
                block: (pool.block().cloned()).unwrap_or_default(),
                files_end: pool.len() + pool.room(),
                ..start_line(pool.len(), changes_at, changes_pages)
            };
            std::fs::File::from(input).write_all(line.to_line().as_bytes())?;
            Ok((peer, queue_made, tie))
        });
        let (peer, queue_made, tie) = match started {
            Ok(started) => started,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let pid = child.id();
        let watch = Watch::start(child, &[&channel, &control], asked)?;
        let hands = Hands::over(hand_socket.clone(), watch.child().clone());
        // Nobody answers for a process that ended, whoever has this one still.
        let answers = Answers::new(program.to_path_buf());
        watch.keep(answers.end_with());
        // What the process left on them is let go of once it ended ([`Line`]).
        watch.keep(Box::new((files_socket.clone(), hands.clone())));
        Ok(Self {
            pid,
            channel,
            changes: Changes::new(pool.clone(), changes_at, changes_pages),
            peer,
            pool: pool.clone(),
            pieces: Mutex::new(BTreeMap::from([(queue_piece, queue_made)])),
            files_socket,
            file_numbers: Mutex::default(),
            hand_socket: Mutex::new(hand_socket),
            hands,
            _bell: bell,
            _tie: tie,
            control: Controls::new(control, watch.child().clone()),
            stops,
            answers,
            watch,
        })
    }

    /// Reads the bytes of the process's own memory at `at` of its places into `into`.
    pub fn own_read(&self, at: u64, into: &mut [u8]) -> Result<()> {
        self.peer.read(at, into)
    }

    /// As [`Guest::own_read`], writing `bytes` there.
    pub fn own_write(&self, at: u64, bytes: &[u8]) -> Result<()> {
        self.peer.write(at, bytes)
    }

    /// Sends the process the piece of the pool at `at`, and returns the number it is sent as. The
    /// process maps it when it applies the [`dsx_memory::Change::Give`] that carries the number,
    /// and unmaps it on the [`dsx_memory::Change::Take`] that follows when the piece goes. Fails
    /// with [`std::io::ErrorKind::WouldBlock`] when the process has to apply its changes first.
    pub fn give_piece(&self, at: u64) -> Result<u64> {
        let (number, made) = self.peer.send_piece(&self.pool, at)?;
        locked(&self.pieces).insert(at, made);
        Ok(number)
    }

    /// Asks the thread that said `place` in its [`dsx_syscall::Request::Start`] to stop.
    pub fn stop(&self, place: u32) {
        self.stops.stop(place as usize);
    }

    /// Hands `fds` over the handing socket, one after the other, then has the control ask `reply`.
    /// `false` when the process is gone.
    fn hand_and_ask(&self, fds: &[RawFd], reply: Reply) -> bool {
        // As the control does, before the lock that others hold while they wait.
        let _waits = noted(self.pid, wait_of(&reply));
        let socket = locked(&self.hand_socket);
        let sent = (fds.iter()).try_for_each(|&fd| send(socket.as_raw_fd(), &[0], Some(fd)));
        if let Err(error) = sent {
            // The process took those before when it answered for them.
            if error.kind() == std::io::ErrorKind::WouldBlock {
                super::end(
                    self.watch.child(),
                    "it was handed a descriptor, and did not take the one before",
                );
            }
            return false;
        }
        self.control.ask(reply)
    }

    /// Starts another thread of the process and returns its channel.
    pub fn thread(&self) -> Result<Arc<Channel>> {
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        self.watch.add(&channel);
        let fd = channel.handles()[0] as RawFd;
        if !self.hand_and_ask(&[fd], Reply::Spawn([0; 3])) {
            return Err(Error::other("the guest process does not take new threads"));
        }
        Ok(channel)
    }

    /// Has the process apply what is queued in [`Guest::changes`] and returns when it did.
    pub fn settle(&self) -> bool {
        let settled = self.control.settle();
        if settled {
            let _ = self.tell_taken(&mut locked(&self.file_numbers));
        }
        settled
    }

    /// The process maps pages of the kernel's process's `file` from now on, by the number this
    /// returns: the descriptor it keeps the file at.
    pub fn give_file(&self, file: u32) -> Result<u32> {
        let mut numbers = locked(&self.file_numbers);
        self.tell_taken(&mut numbers)?;
        let number = match numbers.free.pop() {
            Some(number) => number,
            None if numbers.next < FILES => {
                numbers.next += 1;
                FIRST_FILE + numbers.next - 1
            }
            None => return Err(Error::from_raw_os_error(libc::EMFILE)),
        };
        // Sent under the lock: the process hears of numbers in the order they were given and
        // taken back.
        if let Err(error) = send(
            self.files_socket.as_raw_fd(),
            &number.to_ne_bytes(),
            Some(file as RawFd),
        ) {
            numbers.free.push(number);
            return Err(error);
        }
        numbers.sent += 1;
        Ok(number)
    }

    /// Takes back what [`Guest::give_file`] gave as `number`.
    pub fn take_file(&self, number: u32) {
        let mut numbers = locked(&self.file_numbers);
        numbers.untold.push_back(number);
        // What has no room is told once the process took what is there ([`Guest::settle`]).
        let _ = self.tell_taken(&mut numbers);
    }

    /// Tells the process of the files that were taken back, as far as there is room. A number is
    /// another file's only after.
    fn tell_taken(&self, numbers: &mut FileNumbers) -> Result<()> {
        while let Some(&number) = numbers.untold.front() {
            send(self.files_socket.as_raw_fd(), &number.to_ne_bytes(), None)?;
            numbers.sent += 1;
            numbers.untold.pop_front();
            numbers.free.push(number);
        }
        Ok(())
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(self) -> Result<ExitStatus> {
        self.watch.wait()
    }
}

/// The guest process as the host's bookkeeping of the guest's processes reaches it.
impl crate::guests::Process for Guest {
    fn channel(&self) -> Arc<Channel> {
        self.channel.clone()
    }

    #[cfg(feature = "settle-dump")]
    fn channels(&self) -> Vec<Arc<Channel>> {
        self.watch.channels()
    }

    fn thread(&self) -> Result<Arc<Channel>> {
        Guest::thread(self)
    }

    // The host's thread would keep its processor for as long as it waits: here a processor belongs to the
    // thread that made it, and one is made before a thread says that it is there.
    fn waits_on(&self, _thread: &Arc<Channel>) -> bool {
        false
    }

    fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
        None
    }

    fn makes_next(self: Arc<Self>) {}

    fn none_waits(&self) {}

    fn settle(&self) -> bool {
        Guest::settle(self)
    }

    fn keep(&self, held: Box<dyn Send + Sync>) {
        self.watch.keep(held)
    }

    fn host_id(&self) -> u32 {
        self.pid
    }

    fn end(&self, why: &str) {
        super::end(self.watch.child(), why)
    }

    fn leave(&self) {
        self.stops.leave();
    }

    fn end_now(&self) {
        // It is not taken in while this waits, so the number stays its own.
        let _ = self.watch.while_there(|pid| {
            super::over(self.watch.child());
            wait_until_gone(pid)
        });
    }

    fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
        None
    }

    fn doing(&self) -> String {
        self.control.doing()
    }

    fn over(&self) {
        super::over(self.watch.child())
    }

    fn files_sent(&self) -> u64 {
        locked(&self.file_numbers).sent
    }

    fn stop(&self, place: u32) {
        Guest::stop(self, place)
    }

    fn give_level(&self, level: Level) -> Result<()> {
        self.answers.give_level(level);
        self.watch
            .while_there(|pid| crate::priority::give(pid, level))
    }

    fn own_read(&self, at: u64, _guest: u64, into: &mut [u8]) -> Result<()> {
        Guest::own_read(self, at, into)
    }

    fn own_write(&self, at: u64, _guest: u64, bytes: &[u8]) -> Result<()> {
        Guest::own_write(self, at, bytes)
    }

    fn give_file(&self, file: u32, _write: bool) -> Result<u32> {
        Guest::give_file(self, file)
    }

    fn take_file(&self, file: u32) {
        Guest::take_file(self, file)
    }

    fn holds_piece(&self, pool: &Pool, piece: u64) -> bool {
        let made = pool.piece(piece).map(|(_, made)| made);
        made.is_some() && locked(&self.pieces).get(&piece).copied() == made
    }

    // The piece is named, and made if it went since, as it is sent.
    fn piece_to_give(&self, pool: &Pool, piece: u64) -> Option<(usize, u64)> {
        // Behind the pool nothing is made for who is given it.
        if piece >= pool.len() && pool.piece(piece).is_none() {
            return None;
        }
        (!crate::guests::Process::holds_piece(self, pool, piece)).then_some((0, 0))
    }

    fn give_piece(&self, piece: u64, _handle: usize, _made: u64) -> Result<u64> {
        Guest::give_piece(self, piece)
    }

    fn give_beside(&self, pool: &Pool, piece: u64) -> Option<u64> {
        let block = pool.block();
        if block.is_some_and(|block| block.all.contains(&piece)) || pool.piece(piece).is_none() {
            return None;
        }
        Guest::give_piece(self, piece).ok()
    }

    fn has_any_piece(&self, piece: u64) -> bool {
        locked(&self.pieces).contains_key(&piece)
    }

    fn piece_taken(&self, piece: u64) {
        locked(&self.pieces).remove(&piece);
    }

    fn piece_gone(&self, piece: u64, made: u64) -> bool {
        let mut pieces = locked(&self.pieces);
        let had = pieces.get(&piece) == Some(&made);
        if had {
            pieces.remove(&piece);
        }
        had
    }

    fn given(&self) -> Vec<u64> {
        locked(&self.pieces).keys().copied().collect()
    }

    fn asks_socket(&self, place: u32) {
        self.hands.expect(place);
    }

    /// First that the thread sent it, then that it closed its own.
    fn socket_said(&self, place: u32, said: Option<Request>) -> Result<Handing> {
        let hands = &self.hands;
        if said == Some(Request::Applied) {
            return hands.alone(place).map(Handing::Made);
        }
        if let Err(error) = socket_in(said, self.watch.child()) {
            hands.forget(place);
            return Err(error);
        }
        hands.sent(place).map(|()| Handing::Shared)
    }

    fn make_socket(&self, kind: Socket, done: Done) {
        // The process is let go of meanwhile when the kernel has no use for it.
        let hands = self.hands.clone();
        self.control.later(move |control| {
            done(control.and_then(|it| hands.made_by(it, kind)));
        });
    }

    fn is_there(&self) -> bool {
        self.control.is_there()
    }

    fn forgets_socket(&self, place: u32) -> Box<dyn FnOnce(Option<Request>) + Send> {
        let hands = self.hands.clone();
        Box::new(move |_| hands.forget(place))
    }

    fn names(&self, datagrams: bool) -> Result<PipeEnd> {
        self.answers.names(datagrams)
    }

    fn proxy(self: Arc<Self>) -> Result<(PipeEnd, Fetch)> {
        self.answers.proxy()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn fr48_a_guest_process_leaves_no_descriptor_open_in_the_kernels() {
        let path = std::env::temp_dir().join(format!("dsx-handed-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let which = file.metadata().unwrap().ino();
        let _ = std::fs::remove_file(&path);
        // How many descriptors of this process are of the file, which nothing else has open.
        let open = || {
            (0..1024)
                .filter(|&fd| {
                    // SAFETY: a zeroed stat is valid, and the call only fills it.
                    unsafe {
                        let mut about: libc::stat = std::mem::zeroed();
                        libc::fstat(fd, &mut about) == 0 && about.st_ino == which
                    }
                })
                .count()
        };
        let (ours, theirs) = pair().unwrap();
        for (length_sent, count) in [(1, 1usize), (1, 2), (1, 4), (1, 40), (0, 1), (0, 4)] {
            let mut byte = 7u8;
            let mut io = libc::iovec {
                iov_base: std::ptr::from_mut(&mut byte).cast(),
                iov_len: length_sent,
            };
            let mut control = [0u64; 32];
            let length = (count * size_of::<RawFd>()) as u32;
            // SAFETY: a zeroed header is valid; every pointer is this frame's own, with room for
            // the descriptors.
            unsafe {
                assert!(libc::CMSG_SPACE(length) as usize <= size_of_val(&control));
                let mut message: libc::msghdr = std::mem::zeroed();
                message.msg_iov = &mut io;
                message.msg_iovlen = 1;
                message.msg_control = control.as_mut_ptr().cast();
                message.msg_controllen = libc::CMSG_SPACE(length);
                let header = libc::CMSG_FIRSTHDR(&message);
                (*header).cmsg_level = libc::SOL_SOCKET;
                (*header).cmsg_type = libc::SCM_RIGHTS;
                (*header).cmsg_len = libc::CMSG_LEN(length);
                for index in 0..count {
                    let place = libc::CMSG_DATA(header).cast::<RawFd>().add(index);
                    place.write_unaligned(file.as_raw_fd());
                }
                assert_eq!(
                    libc::sendmsg(theirs.as_raw_fd(), &message, 0),
                    length_sent as isize
                );
            }
            match receive::<1>(ours.as_raw_fd(), false) {
                Some((byte, fd)) => {
                    assert_eq!((byte, length_sent), ([7], 1));
                    assert_eq!(fd.is_some(), count == 1, "{count} came");
                }
                None => assert_eq!(length_sent, 0),
            }
            assert_eq!(
                open(),
                1,
                "{count} came with {length_sent} bytes and some stayed"
            );
        }
    }
}
