//! Another process on macOS: the guest process meets the kernel's process once, over Mach, and is
//! handed the memory the two share.
//!
//! Descriptors reach a process the kernel's process starts at fixed numbers, but memory is named by
//! Mach ports, which only a Mach message carries. The kernel's process checks in a name of its own
//! with the host's bootstrap server, `org.thisisthepy.dsx.kernel.<its process id>`, and one thread
//! of it waits on that name for as long as it runs. A guest process looks the name of its parent up
//! and sends a right to send it pieces of the pool, and a port to answer on. It is answered with the
//! piece that holds its queue of changes, and the entry its own pages go into. The host stamps every
//! message with the sender's process id, and only a process the kernel's process started and expects
//! is answered: any other is dropped unanswered.
//!
//! Every other piece comes as a message of its own on the guest process's port ([`Pieces`]), sent
//! before the change that tells of it is queued ([`Peer::send_piece`]). So a process that applies
//! the change finds the message there and waits for nothing. The messages are numbered, and the
//! change carries the number.
//!
//! The kernel's process reads and writes the pages the process keeps of its own ([`Peer::read`],
//! [`Peer::write`]) through a mapping of that entry, which it makes itself. It maps nothing that
//! a guest process hands it: such an entry could be of a file, and a file that is shortened takes
//! the pages of every mapping with it, at the next touch of which the host ends the process. An
//! entry of new memory has no file, keeps its size, and cannot be emptied by whoever holds it: the
//! host refuses to make it purgeable. The guest process takes the entry over ([`mach::own`]), so
//! that the host counts the pages in its footprint and not in the kernel's.

use crate::mach::{self, Port, Right};
use crate::Pool;
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// macOS packs what nobody touches by itself, and has no public call that asks for it.
pub(crate) fn put_own_away(_goes_on: &dyn Fn() -> bool) -> Result<(u64, bool)> {
    Err(ErrorKind::Unsupported.into())
}

const KERN_SUCCESS: i32 = 0;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
const MACH_MSG_TYPE_MOVE_SEND: u32 = 17;
const MACH_MSG_TYPE_MOVE_SEND_ONCE: u32 = 18;
const MACH_MSG_TYPE_COPY_SEND: u32 = 19;
const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;
const MACH_MSG_TYPE_MAKE_SEND_ONCE: u32 = 21;
const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_SEND_MSG: i32 = 0x1;
const MACH_RCV_MSG: i32 = 0x2;
/// The call returns at once, here with a time limit of 0, where it would wait: for room on the
/// port to send, or for a message to come.
const MACH_SEND_TIMEOUT: i32 = 0x10;
const MACH_RCV_TIMEOUT: i32 = 0x100;
const MACH_SEND_TIMED_OUT: i32 = 0x1000_0004;
const MACH_RCV_TIMED_OUT: i32 = 0x1000_4003;
/// How many messages a port holds is one of its attributes, and this is the most
/// (`MACH_PORT_LIMITS_INFO`, `MACH_PORT_QLIMIT_LARGE`).
const MACH_PORT_LIMITS_INFO: i32 = 1;
const MOST_WAITING: u32 = 1024;
/// The host adds who sent a message (`MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) |
/// MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT)`).
const AUDIT_TRAILER: i32 = 3 << 24;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
/// What a guest process's message is, what the answer is, and what one with another piece of the pool
/// is.
const ASK: i32 = 0x6473_7801;
const ANSWER: i32 = 0x6473_7802;
const PIECE: i32 = 0x6473_7803;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    bits: u32,
    size: u32,
    remote: Port,
    local: Port,
    voucher: Port,
    id: i32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct PortDescriptor {
    name: Port,
    pad1: u32,
    pad2: u16,
    disposition: u8,
    kind: u8,
}

impl PortDescriptor {
    fn of(name: Port, disposition: u32) -> Self {
        Self {
            name,
            pad1: 0,
            pad2: 0,
            disposition: disposition as u8,
            kind: MACH_MSG_PORT_DESCRIPTOR,
        }
    }
}

/// What a guest process sends: the right to send it pieces. It names no memory: the kernel's process
/// takes none from a guest process.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Ask {
    header: Header,
    count: u32,
    pieces: PortDescriptor,
}

/// What the kernel's process answers: the entry the process's own pages go into, a port that names
/// the piece of the pool it is to have first, and where that goes.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Answer {
    header: Header,
    count: u32,
    own: PortDescriptor,
    piece: PortDescriptor,
    at: u64,
}

/// A piece of the pool on its way to a guest process: a port that names it, where it goes, and
/// how many pieces the process was sent before.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Sent {
    header: Header,
    count: u32,
    piece: PortDescriptor,
    at: u64,
    number: u64,
}

/// Who sent a message, as the host stamps it (`mach_msg_audit_trailer_t`).
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Trailer {
    kind: u32,
    size: u32,
    sequence: u32,
    sender: [u32; 2],
    audit: [u32; 8],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Asked {
    ask: Ask,
    trailer: Trailer,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Answered {
    answer: Answer,
    trailer: Trailer,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Received {
    sent: Sent,
    trailer: Trailer,
}

extern "C" {
    static mach_task_self_: Port;
    static bootstrap_port: Port;
    fn bootstrap_check_in(bootstrap: Port, name: *const libc::c_char, service: *mut Port) -> i32;
    fn bootstrap_look_up(bootstrap: Port, name: *const libc::c_char, service: *mut Port) -> i32;
    fn mach_msg(
        message: *mut Header,
        option: i32,
        send_size: u32,
        receive_limit: u32,
        receive_name: Port,
        timeout: u32,
        notify: Port,
    ) -> i32;
    fn mach_port_allocate(task: Port, right: u32, name: *mut Port) -> i32;
    fn mach_port_mod_refs(task: Port, name: Port, right: u32, delta: i32) -> i32;
    fn mach_port_set_attributes(
        task: Port,
        name: Port,
        flavor: i32,
        info: *const u32,
        count: u32,
    ) -> i32;
    fn mach_msg_destroy(message: *mut Header);
}

fn task() -> Port {
    // SAFETY: the host sets the word before the program runs and never changes it.
    unsafe { mach_task_self_ }
}

fn failed(call: &str, code: i32) -> Error {
    Error::other(format!("{call} failed with Mach error {code:#x}"))
}

/// The name the kernel's process with the process id `pid` waits on.
fn name_of(pid: u32) -> std::ffi::CString {
    std::ffi::CString::new(format!("org.thisisthepy.dsx.kernel.{pid}")).expect("no zero byte")
}

/// The pages a guest process keeps of its own: the kernel's process's mapping of the entry it made
/// for them.
struct Own {
    base: usize,
    len: u64,
}

// SAFETY: the mapping is only read and written through copies, and it stays while this lives.
unsafe impl Send for Own {}
// SAFETY: as above.
unsafe impl Sync for Own {}

impl Drop for Own {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `Peer::meet`, which nothing reaches after this.
        unsafe { libc::munmap(self.base as *mut _, self.len as usize) };
    }
}

/// Where a guest process takes the pieces of the pool it is given.
struct Line {
    /// The right to send to the process's port.
    port: Right,
    /// The number of the next piece. Held while it is sent, so that pieces arrive in order.
    next: Mutex<u64>,
}

/// What the kernel's process expects of a guest process it started.
struct Expected {
    /// The piece the process is answered with, and where it goes.
    first: Right,
    at: u64,
    /// The entry for the process's own pages.
    own: Right,
    line: Arc<OnceLock<Line>>,
}

/// What a guest process asked with: the right to answer it, and the right to send it pieces.
struct Asker {
    reply: Right,
    pieces: Right,
}

/// The kernel's side of the meetings: the processes it expects, and those that asked before it
/// knew their process id (a process may be quicker than its parent's return from starting it).
#[derive(Default)]
struct Waiting {
    expected: HashMap<u32, Expected>,
    early: HashMap<u32, Asker>,
}

struct Meeting {
    waiting: Mutex<Waiting>,
}

impl Meeting {
    /// The meetings of this process, from its first guest process on: the name is checked in,
    /// and a thread waits on it.
    fn here() -> Result<&'static Meeting> {
        static HERE: OnceLock<std::result::Result<&'static Meeting, String>> = OnceLock::new();
        HERE.get_or_init(|| {
            let mut service: Port = 0;
            let name = name_of(std::process::id());
            // SAFETY: a name that ends in zero; the call makes a receive right of this task's.
            let code = unsafe { bootstrap_check_in(bootstrap_port, name.as_ptr(), &mut service) };
            if code != KERN_SUCCESS {
                return Err(format!("bootstrap_check_in failed with error {code:#x}"));
            }
            let meeting: &'static Meeting = Box::leak(Box::new(Meeting {
                waiting: Mutex::default(),
            }));
            std::thread::Builder::new()
                .name("guest process meetings".into())
                .spawn(move || meeting.serve(service))
                .map_err(|error| error.to_string())?;
            Ok(meeting)
        })
        .as_ref()
        .copied()
        .map_err(|why| Error::other(why.clone()))
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for messages on `service` for as long as the process runs.
    fn serve(&self, service: Port) -> ! {
        loop {
            let mut asked = Asked::default();
            // SAFETY: a buffer as large as said; the host fills it with one message.
            let code = unsafe {
                mach_msg(
                    &mut asked.ask.header,
                    MACH_RCV_MSG | AUDIT_TRAILER,
                    0,
                    size_of::<Asked>() as u32,
                    service,
                    0,
                    0,
                )
            };
            if code != KERN_SUCCESS {
                continue;
            }
            let Asked { ask, trailer } = asked;
            let header = ask.header;
            let well_formed = header.id == ASK
                && header.bits & MACH_MSGH_BITS_COMPLEX != 0
                && { ask.count } == 1
                && ask.pieces.kind == MACH_MSG_PORT_DESCRIPTOR;
            if !well_formed {
                // SAFETY: the message is as the host filled it, whatever it carries, and nothing of
                // it is used after.
                unsafe { mach_msg_destroy(&mut asked.ask.header) };
                continue;
            }
            let asker = Asker {
                reply: Right::of(header.remote),
                pieces: Right::of(ask.pieces.name),
            };
            let pid = trailer.audit[5];
            let mut waiting = self.waiting();
            match waiting.expected.remove(&pid) {
                Some(expected) => {
                    drop(waiting);
                    answer(asker, expected);
                }
                // Only a child of this process is kept for later: whatever else asks is not
                // one this process started, and is let go of.
                None if child_of_this(pid) => {
                    waiting.early.insert(pid, asker);
                }
                None => {}
            }
        }
    }
}

/// Whether the process `pid` is a child of this one.
fn child_of_this(pid: u32) -> bool {
    // SAFETY: zeros are a record of nothing, which the call fills.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: a record of the size said.
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    got == size && info.pbi_ppid == std::process::id()
}

/// Sends the message that `header` begins, `size` bytes, whose rights go with it. Fails with
/// [`ErrorKind::WouldBlock`] when the port has no room for it. Whether the rights in it are still
/// this process's comes back with an error: the host takes them all or leaves them.
fn send(header: *mut Header, size: usize) -> std::result::Result<(), (Error, bool)> {
    // SAFETY: the callers' whole message of the size said.
    let code = unsafe {
        mach_msg(
            header,
            MACH_SEND_MSG | MACH_SEND_TIMEOUT,
            size as u32,
            0,
            0,
            0,
            0,
        )
    };
    match code {
        KERN_SUCCESS => Ok(()),
        MACH_SEND_TIMED_OUT => {
            // The host gave the message back as one that came: its rights are new ones of this
            // process's.
            // SAFETY: the message is as the host left it, and nothing of it is used after.
            unsafe { mach_msg_destroy(header) };
            Err((
                Error::new(
                    ErrorKind::WouldBlock,
                    "the process has not taken the pieces sent before",
                ),
                false,
            ))
        }
        // The process is gone, or never was. The message's rights stay as they were.
        code => Err((failed("mach_msg", code), true)),
    }
}

/// Sends the piece `piece` names, which goes at `at`, to `remote`. The piece's right is let go of
/// whatever comes of it.
fn send_piece(remote: Port, piece: Right, at: u64, number: u64) -> Result<()> {
    let mut message = Sent {
        header: Header {
            bits: MACH_MSG_TYPE_COPY_SEND | MACH_MSGH_BITS_COMPLEX,
            size: size_of::<Sent>() as u32,
            remote,
            local: 0,
            voucher: 0,
            id: PIECE,
        },
        count: 1,
        piece: PortDescriptor::of(piece.port(), MACH_MSG_TYPE_MOVE_SEND),
        at,
        number,
    };
    let sent = send(&mut message.header, size_of::<Sent>());
    if !matches!(sent, Err((_, true))) {
        piece.into_port();
    }
    sent.map_err(|(error, _)| error)
}

/// Answers with the entry of the process's own pages and the piece it is to have first.
fn answer(asker: Asker, expected: Expected) {
    // Before the answer: a process that says anything has pieces sent to it.
    let _ = expected.line.set(Line {
        port: asker.pieces,
        next: Mutex::new(1),
    });
    let mut message = Answer {
        header: Header {
            bits: MACH_MSG_TYPE_MOVE_SEND_ONCE | MACH_MSGH_BITS_COMPLEX,
            size: size_of::<Answer>() as u32,
            remote: asker.reply.port(),
            local: 0,
            voucher: 0,
            id: ANSWER,
        },
        count: 2,
        own: PortDescriptor::of(expected.own.port(), MACH_MSG_TYPE_MOVE_SEND),
        piece: PortDescriptor::of(expected.first.port(), MACH_MSG_TYPE_MOVE_SEND),
        at: expected.at,
    };
    // A process that is gone needs no answer, and one that gets none hears of that from the host,
    // when the right to answer goes.
    if !matches!(
        send(&mut message.header, size_of::<Answer>()),
        Err((_, true))
    ) {
        asker.reply.into_port();
        expected.own.into_port();
        expected.first.into_port();
    }
}

pub(crate) struct Peer {
    pid: u32,
    own: Own,
    line: Arc<OnceLock<Line>>,
}

impl Peer {
    /// Makes the memory for the own pages of the process `pid`, a child of this one, expects it to
    /// meet this process, and answers it then with that memory and the piece of `pool` at `at`.
    /// Returns that piece's number too.
    pub(crate) fn meet(pid: u32, pool: &Pool, at: u64) -> Result<(Self, u64)> {
        let meeting = Meeting::here()?;
        let (first, made) = pool.share(at)?;
        let len = pool.len().next_multiple_of(mach::host_page());
        let entry = Right::of(mach::make_entry(len, false)?);
        let access = mach::VM_PROT_READ | mach::VM_PROT_WRITE;
        let own = Own {
            base: mach::map_anywhere(entry.port(), 0, len, access)? as usize,
            len,
        };
        let line = Arc::new(OnceLock::new());
        let expected = Expected {
            first,
            at,
            own: entry,
            line: line.clone(),
        };
        let mut waiting = meeting.waiting();
        match waiting.early.remove(&pid) {
            Some(asker) => {
                drop(waiting);
                answer(asker, expected);
            }
            None => {
                waiting.expected.insert(pid, expected);
            }
        }
        Ok((Self { pid, own, line }, made))
    }

    /// Sends the process the piece of `pool` at `at`. Returns the number it is sent as, which the
    /// change that tells of it carries, and the piece's own. Fails with [`ErrorKind::WouldBlock`]
    /// while the process has not met this one yet, or has too many pieces to take: it has taken
    /// them once it applied the changes that tell of them.
    pub(crate) fn send_piece(&self, pool: &Pool, at: u64) -> Result<(u64, u64)> {
        let line = self.line.get().ok_or_else(|| {
            Error::new(
                ErrorKind::WouldBlock,
                "the process has not met the kernel yet",
            )
        })?;
        let mut next = line.next.lock().unwrap_or_else(PoisonError::into_inner);
        let (piece, made) = pool.share(at)?;
        let number = *next;
        send_piece(line.port.port(), piece, at, number)?;
        *next += 1;
        Ok((number, made))
    }

    pub(crate) fn fetch(&self, _handle: usize) -> Result<usize> {
        Err(ErrorKind::Unsupported.into())
    }

    fn reach(&self, address: u64, len: usize) -> Result<*mut u8> {
        let end = address.checked_add(len as u64);
        if end.is_none_or(|end| end > self.own.len) {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "part of the memory was not there",
            ));
        }
        Ok((self.own.base + address as usize) as *mut u8)
    }

    pub(crate) fn read(&self, address: u64, into: &mut [u8]) -> Result<()> {
        let from = self.reach(address, into.len())?;
        // SAFETY: inside the mapping, which stays while this lives.
        unsafe { std::ptr::copy_nonoverlapping(from, into.as_mut_ptr(), into.len()) };
        Ok(())
    }

    pub(crate) fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        let to = self.reach(address, bytes.len())?;
        // SAFETY: as above.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        Ok(())
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        if let Ok(meeting) = Meeting::here() {
            let mut waiting = meeting.waiting();
            waiting.expected.remove(&self.pid);
            waiting.early.remove(&self.pid);
        }
    }
}

/// A receive right of this process's, let go of when this goes: what waits on the port goes with it.
struct Inbox(Port);

impl Inbox {
    fn new() -> Result<Self> {
        let mut port: Port = 0;
        // SAFETY: the call makes a receive right of this task's.
        let code = unsafe { mach_port_allocate(task(), MACH_PORT_RIGHT_RECEIVE, &mut port) };
        match code {
            KERN_SUCCESS => Ok(Self(port)),
            code => Err(failed("mach_port_allocate", code)),
        }
    }

    /// Has the host put the next message into `buffer`, a structure of `size` bytes that begins with
    /// `header`. With `now`, one that is there already.
    ///
    /// # Safety
    ///
    /// `header` is where `size` bytes begin that any message may be written to.
    unsafe fn receive(&self, header: *mut Header, size: usize, now: bool) -> Result<()> {
        // SAFETY: the caller's contract; the host fills the buffer with one message.
        let code = unsafe {
            mach_msg(
                header,
                MACH_RCV_MSG | if now { MACH_RCV_TIMEOUT } else { 0 },
                0,
                size as u32,
                self.0,
                0,
                0,
            )
        };
        match code {
            KERN_SUCCESS => Ok(()),
            MACH_RCV_TIMED_OUT => Err(Error::new(
                ErrorKind::NotFound,
                "no piece of the pool came before the change that tells of it",
            )),
            code => Err(failed("mach_msg", code)),
        }
    }

    /// Waits for the kernel's process's answer: the entry of this process's own pages, and where the
    /// first piece goes with its port.
    fn answer(&self) -> Result<(Right, u64, Right)> {
        let mut answered = Answered::default();
        let header = (&raw mut answered).cast();
        // SAFETY: plain data of the size said, which begins with the header.
        unsafe { self.receive(header, size_of::<Answered>(), false)? };
        let answer = answered.answer;
        // The host itself says so on the port when the right to answer went unused.
        if answer.header.id != ANSWER || { answer.count } != 2 {
            // SAFETY: as in `Meeting::serve`.
            unsafe { mach_msg_destroy(header) };
            return Err(Error::new(
                ErrorKind::InvalidData,
                "the kernel's process answered with something other than the pool",
            ));
        }
        Ok((
            Right::of(answer.own.name),
            answer.at,
            Right::of(answer.piece.name),
        ))
    }

    /// Takes the next message, which is there already and is a piece of the pool: where it goes, its
    /// number, and its port.
    fn piece(&self) -> Result<(u64, u64, Right)> {
        let mut received = Received::default();
        let header = (&raw mut received).cast();
        // SAFETY: as in `Inbox::answer`.
        unsafe { self.receive(header, size_of::<Received>(), true)? };
        let sent = received.sent;
        if sent.header.id != PIECE || { sent.count } != 1 {
            // SAFETY: as in `Meeting::serve`.
            unsafe { mach_msg_destroy(header) };
            return Err(Error::new(
                ErrorKind::InvalidData,
                "the kernel's process sent something other than a piece of the pool",
            ));
        }
        Ok((sent.at, sent.number, Right::of(sent.piece.name)))
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        // SAFETY: the receive right this value has, which nothing else uses.
        unsafe { mach_port_mod_refs(task(), self.0, MACH_PORT_RIGHT_RECEIVE, -1) };
    }
}

/// The pieces of the pool as they come to a guest process, in the order they were sent.
pub struct Pieces {
    inbox: Inbox,
    /// The one the process was answered with, until the pool takes it.
    first: Option<(u64, Right)>,
    next: u64,
}

impl Pieces {
    /// The piece that came first: where it goes, and its port.
    pub(crate) fn first(&mut self) -> Result<(u64, Right)> {
        self.first
            .take()
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "the first piece was taken already"))
    }

    /// The piece at `at` that was sent as number `number`, which is the next one.
    pub(crate) fn next(&mut self, at: u64, number: u64) -> Result<Right> {
        let (place, came, piece) = self.inbox.piece()?;
        if (place, came) != (at, number) || number != self.next {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!("piece {came} at {place:#x} came in place of piece {number} at {at:#x}"),
            ));
        }
        self.next += 1;
        Ok(piece)
    }
}

/// A guest process's side: meets the kernel's process that started this one, and returns where the
/// pieces of the pool come, the first of which is there, and the entry for this process's own pages.
pub fn meet() -> Result<(Pieces, Port)> {
    // SAFETY: a plain query.
    let parent = unsafe { libc::getppid() } as u32;
    let name = name_of(parent);
    let mut service: Port = 0;
    // SAFETY: a name that ends in zero; the call makes a send right of this task's.
    let code = unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &mut service) };
    if code != KERN_SUCCESS {
        return Err(failed("bootstrap_look_up", code));
    }
    let service = Right::of(service);
    let inbox = Inbox::new()?;
    // SAFETY: the port made above, and one word as said.
    let code = unsafe {
        mach_port_set_attributes(task(), inbox.0, MACH_PORT_LIMITS_INFO, &MOST_WAITING, 1)
    };
    if code != KERN_SUCCESS {
        return Err(failed("mach_port_set_attributes", code));
    }
    // The answer comes on a port of its own, whose one right to send dies with the kernel's
    // process: this process hears of that, and does not wait for ever.
    let reply = Inbox::new()?;
    let mut ask = Ask {
        header: Header {
            bits: MACH_MSG_TYPE_COPY_SEND
                | (MACH_MSG_TYPE_MAKE_SEND_ONCE << 8)
                | MACH_MSGH_BITS_COMPLEX,
            size: size_of::<Ask>() as u32,
            remote: service.port(),
            local: reply.0,
            voucher: 0,
            id: ASK,
        },
        count: 1,
        pieces: PortDescriptor::of(inbox.0, MACH_MSG_TYPE_MAKE_SEND),
    };
    // SAFETY: a whole message of the size said.
    let sent = unsafe {
        mach_msg(
            &mut ask.header,
            MACH_SEND_MSG,
            size_of::<Ask>() as u32,
            0,
            0,
            0,
            0,
        )
    };
    if sent != KERN_SUCCESS {
        return Err(failed("mach_msg", sent));
    }
    let (own, at, first) = reply.answer()?;
    let pieces = Pieces {
        inbox,
        first: Some((at, first)),
        next: 1,
    };
    Ok((pieces, own.into_port()))
}
