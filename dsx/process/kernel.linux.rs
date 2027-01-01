//! How the kernel's process starts a guest process on Linux and reaches it: the host process runs
//! the guest's code in itself, at the guest's addresses, from inside the host's own pages that
//! the guest's kernel set aside in its memory map ([`crate::layout`]).
//!
//! The process is started with what it needs at fixed descriptors ([`LEADER`] and the rest), which stay
//! its own by those numbers: the guest's are far behind them ([`trap::guests_from`]). Two of its threads
//! then act for the kernel's process and run none of the guest's code ([`crate::hands`]): one changes its
//! memory map, the other holds what the guest's threads have as descriptors and makes those threads. So everything that
//! decides about the process is here: its queue of changes and its address space
//! ([`dsx_memory::AddressSpace`]), the files it maps, and which descriptors it was passed.
//!
//! What the guest asks the host's resolver and its proxies is not asked in the process, but by
//! another run of its program ([`crate::answers`]).
//!
//! Nothing waits for the process on a thread of its own: its bell, which a thread that was let go
//! rings when it asks, and its end are heard by the loop that carries the guest's connections
//! ([`dsx_kernel::links::hear`]).

use super::Asked;
use crate::alarms::{self, Alarm};
use crate::answers::Answers;
use crate::debug::{self, Ask, Words};
use crate::errands::PAGES_LEN;
use crate::handover::{begin as begin_with, pair_that_ends};
use crate::hands::{Given, Leader, LeaderToBe, Mapper, RUNS_MOST};
use crate::layout::{Layout, NO_SEQUENCES, PAGE, THREAD_CHANNEL, THREAD_PAGES};
use crate::priority::Level;
use crate::Start;
use dsx_kernel::apart::Done;
use dsx_kernel::links::{hear, Fetch, Hearing, PipeEnd};
use dsx_kernel::waits::{noted, Noted, Wait};
use dsx_memory::calls::empty_file;
use dsx_memory::{Access, AddressSpace, Change, Changes, Empties, Peer, Pool, Room};
use dsx_syscall::channel::{Channels, Frame, Order, Socket};
use dsx_syscall::pass::{may_be_given, opened_within, Descriptors, Filters, DESCRIPTORS_LEN};
use dsx_syscall::trap::{self, Waiting};
use dsx_syscall::{Channel, Reply, Request};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut, Range};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{fence, AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};

/// The descriptors the host process starts with, past its input, output and error. It keeps them by
/// these numbers.
///
/// The pages of the thread that is to be the leader, its end of its pipe, and its socket. The two ends,
/// the bell and the channels' file stay in the table that the guest's threads have, and nothing else.
pub const LEADER: [RawFd; 3] = [8, 3, 4];
/// The file with the channels of its threads.
pub const CHANNELS: RawFd = 5;
/// The process's bell: an eventfd its threads ring. It is the last of the process's own numbers, and the
/// first that a call of a guest thread may name under its filter ([`dsx_syscall::pass::filter`]): the
/// thread could not say that it asks otherwise.
pub const BELL: RawFd = 6;
/// The first number that is none of the process's own that a guest thread's table keeps. Whatever is
/// made there takes the lowest free number, this one or one behind it.
pub const KEPT_END: RawFd = 7;
/// The process's own program, which it maps again into the host's pages of the process.
pub const PROGRAM: RawFd = 7;
const _: () =
    assert!(LEADER[1] < BELL && LEADER[2] < BELL && CHANNELS < BELL && BELL + 1 == KEPT_END);
/// What [`LEADER`] is, of the thread that maps.
pub const MAPPER: [RawFd; 3] = [9, 11, 12];
/// The file of the table of passed descriptors, which the kernel's process writes.
pub const DESCRIPTORS: RawFd = 10;
/// The pool's file, for the thread that maps alone.
pub const POOL: RawFd = 13;
/// A file with no bytes, also for that thread.
pub const EMPTY: RawFd = 14;
/// How many there are.
const HANDED: usize = 12;
/// The first of their numbers, behind its input, output and error, and the first number behind them.
pub const HANDED_FROM: RawFd = 3;
pub const HANDED_END: RawFd = HANDED_FROM + HANDED as RawFd;

/// What a [`Start`] carries on Linux, where the handles are these fixed descriptors, and the queue of
/// changes stays with the kernel's process.
pub fn start_line(pool_len: u64, host_at: u64, barriers: u64) -> Start {
    Start {
        pool: 0,
        pool_len,
        channel: [0; 3],
        control: [0; 3],
        stops: [0; 2],
        bell: 0,
        changes_at: 0,
        changes_pages: 0,
        own_at: host_at,
        barriers,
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

fn checked(value: libc::c_long) -> Result<libc::c_long> {
    if value < 0 {
        return Err(Error::last_os_error());
    }
    Ok(value)
}

/// The table of passed descriptors of one process, mapped in the kernel's process.
struct Table {
    file: OwnedFd,
    view: *mut u8,
}

// SAFETY: the view is only reached through the table's atomics, and stays mapped while `Table`
// lives.
unsafe impl Send for Table {}
// SAFETY: as above.
unsafe impl Sync for Table {}

impl Table {
    fn new() -> Result<Self> {
        // The process has it too, and may not change the length.
        let file = dsx_memory::fixed_file(c"descriptors", DESCRIPTORS_LEN as u64, false)?;
        // SAFETY: a new shared mapping of the file, wherever the host chooses.
        let view = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                DESCRIPTORS_LEN,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if view == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Self {
            file,
            view: view.cast(),
        })
    }

    fn descriptors(&self) -> Descriptors<'_> {
        // SAFETY: the view is mapped for as long as `self`, page aligned, and only reached
        // through the table's atomics.
        unsafe { Descriptors::at(self.view) }
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        // SAFETY: the view is this value's own mapping.
        unsafe { libc::munmap(self.view.cast(), DESCRIPTORS_LEN) };
    }
}

/// A guest process, from the kernel's side.
pub struct Guest {
    /// The channel of the process's first thread, until somebody has it ([`Guest::channel`]). The
    /// thread starts once it is told where its pages of the host's are
    /// ([`Guest::place_thread_host`]).
    first: Mutex<Option<Arc<Channel>>>,
    /// Where the process's threads have their channels.
    places: Arc<Channels>,
    pid: libc::pid_t,
    child: Arc<Mutex<Child>>,
    peer: Arc<Peer>,
    /// Who asks the host's resolver and its proxies for the process.
    answers: Answers,
    pool: Arc<Pool>,
    /// Where the process keeps the pages of its own that are at no guest address.
    room: Room,
    /// Where the host's pages of the process are.
    host_at: u64,
    /// How many bytes the program takes there, from the first.
    #[cfg(feature = "settle-dump")]
    image: u64,
    memory: Arc<Memory>,
    leader: Arc<Leader>,
    /// The numbers the process has files by ([`Guest::give_file`]).
    file_numbers: Mutex<FileNumbers>,
    files_most: u32,
    table: Table,
    started: Arc<Mutex<Threads>>,
    /// The channels of the process's threads, closed when it ends.
    channels: Arc<Mutex<Vec<Weak<Channel>>>>,
    /// The kernel lets go of the process: its end is no news.
    let_go: Arc<AtomicBool>,
    /// Its end was said, or was asked for.
    said: Arc<AtomicBool>,
    parting: Arc<Parting>,
    /// Those the kernel has set on what the process runs, by whose they are ([`Guest::alarm`]).
    alarms: Mutex<BTreeMap<u64, Alarm>>,
    _bell: Hearing,
    _end: Hearing,
    /// What is let go of once the process ended ([`Guest::keep`]). `None` from then on.
    kept: Kept,
}

type Kept = Arc<Mutex<Option<Vec<Box<dyn Send + Sync>>>>>;

/// Lets go of what was kept until the process ended, which it did.
fn let_go_of(kept: &Kept) {
    let gone = locked(kept).take();
    drop(gone);
}

/// What the process `pid` runs and has mapped at `at`, in the host's words, for a message, with the flags of that
/// mapping, which say whether it is looked after from outside.
pub(crate) fn mapped_at(pid: libc::pid_t, at: u64) -> String {
    let runs = std::fs::read_link(format!("/proc/{pid}/exe"));
    let maps = match std::fs::read_to_string(format!("/proc/{pid}/smaps")) {
        Ok(maps) => maps,
        Err(error) => return format!("no word of its memory ({error})"),
    };
    let has = |line: &&str| {
        let mut ends = (line.split(' ').next().unwrap_or_default().split('-'))
            .map(|end| u64::from_str_radix(end, 16).unwrap_or_default());
        let (from, to) = (ends.next(), ends.next());
        from.is_some_and(|from| from <= at) && to.is_some_and(|to| at < to)
    };
    let count = (maps.lines()).filter(|line| line.starts_with("VmFlags:"));
    let count = count.count();
    let mut from_there = maps.lines().skip_while(|line| !has(line));
    let line = from_there.next().unwrap_or("nothing");
    let flags = from_there.find(|line| line.starts_with("VmFlags:"));
    format!(
        "{line}, {}, of {count} mappings of {runs:?}",
        flags.unwrap_or("no flags")
    )
}

/// The process `pid` ended, which nobody had it do.
fn say_ended(pid: libc::pid_t, status: std::process::ExitStatus) {
    eprintln!("the host process {pid} of a guest process ended by itself: {status}");
}

/// The process runs.
const RUNS: u8 = 0;
/// It was told to stop for good: it is asked for nothing any more, and its threads may still run.
const STOPS: u8 = 1;
/// It has stopped: none of its threads runs.
const STANDS: u8 = 2;

/// How the process ends that the guest's kernel has nobody run any more, while its memory stays.
///
/// A second process has the memory then, and runs nothing ([`Leader::part`]): the first is killed as soon
/// as that is there, and stands once it is gone, which its end says. Where the host has no room for one
/// more process, the first is stopped instead, and stands once each of its threads has.
struct Parting {
    child: Arc<Mutex<Child>>,
    leader: Arc<Leader>,
    peer: Arc<Peer>,
    /// Whether the process runs: [`RUNS`], [`STOPS`] or [`STANDS`].
    stands: AtomicU8,
    /// The second process, until the kernel lets go of the memory.
    keeps: Mutex<Option<libc::pid_t>>,
    asked: Asked,
}

impl Parting {
    fn runs(&self) -> bool {
        self.stands.load(Ordering::Acquire) == RUNS
    }

    /// The bell rang, or the process ended: the second one may be there.
    fn look(self: &Arc<Self>) {
        if self.runs() {
            return;
        }
        let parted = {
            // Whoever lets go of the memory meanwhile finds the second process here.
            let mut keeps = locked(&self.keeps);
            let parted = self.leader.parted(false);
            if let Some(Ok(pid)) = parted {
                *keeps = Some(pid);
                self.peer.goes_on_as(pid);
            }
            parted
        };
        match parted {
            // It fails, or does nothing, for a process that has ended.
            Some(Ok(_)) => _ = locked(&self.child).kill(),
            Some(Err(_)) => self.stop(),
            None => {}
        }
        // The news of its end may have come before it was told to stop.
        if !matches!(locked(&self.child).try_wait(), Ok(None)) {
            self.stand();
        }
    }

    fn stop(self: &Arc<Self>) {
        let mut child = locked(&self.child);
        // The number is another process's once somebody waited for this one's end.
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        let it = self.clone();
        let stopped = crate::stops::stop(child.id() as libc::pid_t, Box::new(move || it.stand()));
        if stopped.is_err() {
            let _ = child.kill();
        }
    }

    fn stand(&self) {
        if self.stands.swap(STANDS, Ordering::AcqRel) == STANDS {
            return;
        }
        if let Some(asked) = self.asked.get() {
            asked();
        }
    }

    /// The first process has ended, and the memory is needed no more.
    fn over(&self) {
        let mut keeps = locked(&self.keeps);
        if let Some(Ok(pid)) = self.leader.parted(true) {
            *keeps = Some(pid);
        }
        let Some(pid) = keeps.take() else {
            return;
        };
        // SAFETY: plain values. The number is the child's until it is waited for, here alone.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            while libc::waitpid(pid, std::ptr::null_mut(), 0) < 0
                && Error::last_os_error().kind() == ErrorKind::Interrupted
            {}
        }
    }
}

/// What a thread is known by: where its channel is in this process.
fn key(thread: &Channel) -> usize {
    std::ptr::from_ref(thread) as usize
}

/// Whether the host's thread `id` is one of the process `pid` now.
fn check_thread(pid: libc::pid_t, id: u32) -> Result<()> {
    // SAFETY: plain values; no signal is sent.
    checked(unsafe { libc::syscall(libc::SYS_tgkill, pid, id as libc::pid_t, 0) })?;
    Ok(())
}

/// Gives the guest thread that is the host's `id` what `level` stands for. Without that it goes on as it
/// is.
fn give_level(id: u32, level: Level) {
    if let Err(why) = crate::priority::give_thread(id as libc::pid_t, level) {
        eprintln!("a thread of a guest process could not be made {level:?}: {why}");
    }
}

/// The host threads of the guest's threads.
#[derive(Default)]
struct Threads {
    /// Each by where its channel is in this process, and `None` for one that is being made.
    ids: BTreeMap<usize, Option<u32>>,
    /// What they have beside the host's other programs. The process's two others act for the
    /// kernel's process, and have what that has.
    level: Option<Level>,
}

/// Every change that counts as applied is done.
const SETTLED: u8 = 0;
/// Some only add something and are still to be asked of the process ([`Mapper::leaves`]).
const LEFT: u8 = 1;
/// The process was asked for them, and nobody waited for it.
const ON_ITS_WAY: u8 = 2;

/// The process's memory, as the kernel changes it.
struct Held {
    space: AddressSpace,
    /// The end of the queue of changes that they are taken from.
    changes: Changes,
    /// The threads whose pages the process was told to take away and has not said yet that it did.
    taking: Vec<Leaving>,
    /// Where threads had their pages that are the kernel's again, and it has not heard so yet.
    free: Vec<u64>,
    /// Nothing is asked of the process any more ([`STOPS`]): no change of its memory is taken from the
    /// queue, so none is done in part.
    over: bool,
    /// The process has ended: the queue may be another's.
    ended: bool,
    /// How often the queue was gone through, how many changes there were, and how long it took in
    /// nanoseconds.
    #[cfg(feature = "settle-dump")]
    passes: [u64; 3],
}

/// A guest thread that was told to end, with its channel and where its pages of the host's are.
struct Leaving {
    channel: Arc<Channel>,
    at: u64,
}

/// The most threads that were told to end and have not said that they are off their pages while the
/// process gets new ones: each is a thread of the host's, and a process may keep them. Until fewer are
/// left, the kernel's task of a new one waits ([`Until::Left`](dsx_kernel::spaces::Until::Left)).
const LEAVING_MOST: usize = 4096;

/// The process's memory with what changes it, and the threads that end: their pages go when they are
/// off them, which the process's bell says. Nobody waits for that.
struct Memory {
    pid: libc::pid_t,
    child: Arc<Mutex<Child>>,
    mapper: Arc<Mapper>,
    held: Mutex<Held>,
    leaving: Mutex<Vec<Leaving>>,
    /// The process has ended, and with it every thread.
    gone: AtomicBool,
    /// Where changes are that count as applied: [`SETTLED`], [`LEFT`] or [`ON_ITS_WAY`]. It changes while the
    /// memory is held.
    late: AtomicU8,
    /// Heard once no more than [`LEAVING_MOST`] threads leave, after there were more.
    asked: Asked,
    /// The bell rang since somebody last looked who has left.
    rang: AtomicBool,
}

impl Held {
    /// The pages of the threads that left are gone: their addresses are the kernel's.
    fn taken(&mut self) {
        for thread in self.taking.drain(..) {
            self.space.let_go(thread.at);
            self.free.push(thread.at);
        }
    }
}

/// The process's memory, held. Whoever lets go of it looks for the threads that left meanwhile.
struct Holding<'a> {
    memory: &'a Memory,
    held: ManuallyDrop<MutexGuard<'a, Held>>,
    /// What whoever holds it waits for, all the while.
    _waits: Noted,
}

impl Deref for Holding<'_> {
    type Target = Held;

    fn deref(&self) -> &Held {
        &self.held
    }
}

impl DerefMut for Holding<'_> {
    fn deref_mut(&mut self) -> &mut Held {
        &mut self.held
    }
}

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        if !self.held.taking.is_empty() {
            // Nobody hears when those pages are gone: whoever comes by looks.
            self.memory.rang.store(true, Ordering::SeqCst);
        }
        // SAFETY: let go of once, here.
        unsafe { ManuallyDrop::drop(&mut self.held) };
        // Whoever found it held has said before that the bell rang: that is seen here, or this
        // one's end was seen there.
        fence(Ordering::SeqCst);
        self.memory.look();
    }
}

impl Memory {
    /// Waits until the process's memory is nobody else's, and has the process do what `wait` says after
    /// that, if anything.
    fn hold(&self, wait: Wait) -> Holding<'_> {
        // Who holds it may wait for the process, and be no processor.
        let waits = noted(self.pid as u32, wait);
        Holding {
            memory: self,
            held: ManuallyDrop::new(locked(&self.held)),
            _waits: waits,
        }
    }

    /// The process could not be had do `what`: it ends, since nobody knows which part was done. One that
    /// has ended does nothing any more, and that is no news.
    fn cannot(&self, what: &str, error: &Error) {
        if error.kind() == ErrorKind::BrokenPipe {
            return;
        }
        let call = (self.mapper.named(error)).map_or(String::new(), |call| format!(", of {call}"));
        eprintln!(
            "the host process {} of a guest process ends, as it could not {what}: {error}{call}",
            self.pid
        );
        // It fails, or does nothing, for a process that has ended.
        let _ = locked(&self.child).kill();
    }

    /// The thread on `channel`, whose pages are at `at`, was told to end.
    fn leaves(&self, channel: Arc<Channel>, at: u64) {
        locked(&self.leaving).push(Leaving { channel, at });
        // It may have rung before it was known here.
        self.rung();
    }

    /// Whether so many threads still leave that the process is to get no new one.
    fn crowded(&self) -> bool {
        !self.gone.load(Ordering::Acquire) && locked(&self.leaving).len() > LEAVING_MOST
    }

    /// The process's bell rang.
    fn rung(&self) {
        self.rang.store(true, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        self.look();
    }

    /// Has the pages of the threads that left taken away, and gives the kernel the addresses of those
    /// whose pages are gone. It waits for nobody: who holds the process's memory looks again when it
    /// lets go, and the bell rings when the process has done what it was told if more threads wait for
    /// that.
    fn look(&self) {
        if self.look_who_left() {
            if let Some(asked) = self.asked.get() {
                asked();
            }
        }
    }

    /// As [`Memory::look`]. Whether the process may have new threads again.
    fn look_who_left(&self) -> bool {
        let mut fewer = false;
        while self.rang.load(Ordering::SeqCst) {
            let mut held = match self.held.try_lock() {
                Ok(held) => held,
                Err(TryLockError::Poisoned(held)) => held.into_inner(),
                Err(TryLockError::WouldBlock) => return fewer,
            };
            self.rang.store(false, Ordering::SeqCst);
            // The bell also says that a change failed which nobody waits for, and a thread may wait for the
            // answer that was to come after it.
            if self.late.load(Ordering::SeqCst) == ON_ITS_WAY && self.mapper.idle() {
                match self.mapper.left() {
                    Ok(()) => self.late.store(SETTLED, Ordering::SeqCst),
                    Err(error) => self.cannot("follow the kernel's changes of its memory", &error),
                }
            }
            if !held.taking.is_empty() {
                let more = || locked(&self.leaving).iter().any(|it| it.channel.left());
                if !self.mapper.idle() && !(more() && self.mapper.idle_or_rings()) {
                    continue;
                }
                held.taken();
            }
            let mut left = Vec::new();
            {
                let mut leaving = locked(&self.leaving);
                let before = leaving.len();
                let mut next = 0;
                while next < leaving.len() && left.len() < RUNS_MOST {
                    match leaving[next].channel.left() {
                        true => left.push(leaving.swap_remove(next)),
                        false => next += 1,
                    }
                }
                fewer |= before > LEAVING_MOST && leaving.len() <= LEAVING_MOST;
            }
            if left.is_empty() {
                continue;
            }
            if let Err(error) = self
                .mapper
                .take_threads(left.iter().map(|thread| thread.at))
            {
                self.cannot("let go of its threads' pages", &error);
                return fewer;
            }
            held.taking = left;
            // Those there was no room for wait for the bell.
            self.rang.store(true, Ordering::SeqCst);
        }
        fewer
    }
}

/// The numbers a process has the files it was given by.
#[derive(Default)]
struct FileNumbers {
    /// Those below are given or free; none above is given.
    next: u32,
    /// Those taken back, to be given again first.
    free: Vec<u32>,
}

/// What a guest process is started for.
pub struct Begin<'a> {
    pub pool: &'a Arc<Pool>,
    /// Where its queue of changes is in the pool, and how many pages it has.
    pub queue: (u64, u64),
    pub start: Start,
    /// The host's pages of the process.
    pub layout: Layout,
    /// What its guest threads and the one that makes them run under ([`dsx_syscall::pass::filters`]),
    /// where a call names no descriptor below [`BELL`].
    pub filters: &'a Filters,
}

impl Guest {
    /// Has `ask` look at the thread on `thread`, which waits and whose own pages are `pages`.
    fn waiting<T>(
        &self,
        thread: &Channel,
        pages: Range<u64>,
        ask: impl FnOnce(&Waiting) -> T,
    ) -> T {
        ask(&Waiting {
            stands: thread.stands(),
            pages,
            read: &|at, into| self.peer.read(at, into).is_ok(),
            write: &|at, bytes| self.peer.write(at, bytes).is_ok(),
        })
    }

    /// Gives the thread on `thread`, which waits and whose own pages are `pages`, the extended state
    /// `state`. Whether it has it. The log has what was in the way, as the kernel ends the process then: which
    /// read or write failed and why, or, with none, what the frame and the state begin with.
    fn give_extended(&self, thread: &Channel, pages: Range<u64>, state: &[u8]) -> bool {
        let failed = Cell::new(None);
        let note = |what: &'static str, at: u64, len: usize, done: Result<()>| {
            done.map_err(|error| failed.set(Some((what, at, len, error))))
                .is_ok()
        };
        let stands = thread.stands();
        let given = Waiting {
            stands,
            pages: pages.clone(),
            read: &|at, into| note("read", at, into.len(), self.peer.read(at, into)),
            write: &|at, bytes| note("written", at, bytes.len(), self.peer.write(at, bytes)),
        }
        .set_extended(state);
        // One that the kernel ends is asked for nothing more, and takes nothing.
        if given || self.said.load(Ordering::Acquire) {
            return given;
        }
        let begins = |bytes: &[u8]| format!("{:02x?}", &bytes[..bytes.len().min(24)]);
        let why = match failed.take() {
            Some((what, at, len, error)) => {
                format!(
                    "{len:#x} bytes at {at:#x} could not be {what}: {error}; {}there is {}; this process \
                     has {}",
                    self.peer.said_of(at, len as u64),
                    mapped_at(self.pid, at),
                    mapped_at(std::process::id() as libc::pid_t, at)
                )
            }
            None => format!(
                "its frame at {:#x}, among its pages {pages:#x?}, does not take {:#x} bytes that \
                 begin with {}",
                stands[0],
                state.len(),
                begins(state)
            ),
        };
        eprintln!(
            "a thread of the host process {} did not take its registers: {why}",
            self.pid
        );
        false
    }

    /// Starts `program`, the host process of a guest process, as `begin` says. `asked` is called
    /// whenever it rings its bell or ends.
    pub fn start(program: &Path, begin: Begin<'_>, asked: Asked) -> Result<Self> {
        let Begin {
            pool,
            queue: (queue_at, queue_pages),
            start,
            layout,
            filters,
        } = begin;
        let places = Channels::new()?;
        let channel = Arc::new(places.channel(Channel::SPIN)?);
        let guests_from = trap::guests_from()?;
        let (stack_at, pages_at) = (start.own_at + layout.stack, start.own_at + layout.errands);
        let (leader, leaders) = LeaderToBe::new(guests_from, pages_at, stack_at, filters)?;
        let mappers_at = pages_at + PAGES_LEN as u64;
        let (mapper, mappers) = Mapper::new(pool, mappers_at, stack_at)?;
        let mapper = Arc::new(mapper);
        let empty = empty_file()?;
        let table = Table::new()?;
        // SAFETY: plain values; the result is a new descriptor of this process's.
        let bell = checked(
            unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) } as libc::c_long,
        )?;
        // SAFETY: made just now, and this function's own.
        let bell = unsafe { OwnedFd::from_raw_fd(bell as RawFd) };
        let image = File::open(program)?;
        let of = |numbers: [RawFd; 3], given: &Given| {
            let theirs = [&given.errands.pages, &given.errands.answers, &given.socket];
            std::array::from_fn(|index| (theirs[index].as_raw_fd(), numbers[index]))
        };
        let [leader_0, leader_1, leader_2]: [_; 3] = of(LEADER, &leaders);
        let [mapper_0, mapper_1, mapper_2]: [_; 3] = of(MAPPER, &mappers);
        let handed: [(RawFd, RawFd); HANDED] = [
            leader_0,
            leader_1,
            leader_2,
            mapper_0,
            mapper_1,
            mapper_2,
            (image.as_raw_fd(), PROGRAM),
            (pool.handle() as RawFd, POOL),
            (empty.as_raw_fd(), EMPTY),
            (table.file.as_raw_fd(), DESCRIPTORS),
            (bell.as_raw_fd(), BELL),
            (places.file().as_raw_fd(), CHANNELS),
        ];
        // All of it waits in the socket that is its input before the process is there.
        let (ours, input) = pair_that_ends()?;
        let mut numbered = handed;
        numbered.sort_unstable_by_key(|&(_, number)| number);
        debug_assert!(numbered.iter().map(|it| it.1).eq(HANDED_FROM..HANDED_END));
        let files = numbered.map(|(file, _)| file);
        begin_with(&ours, start.to_line().as_bytes(), &files)?;
        let mut command = Command::new(program);
        command.stdin(Stdio::from(input));
        let (name, value) = NO_SEQUENCES;
        command.env(name, value);
        command.envs(crate::crash::for_guests());
        crate::registers::before_program()?;
        // Nothing of this process's runs in the new one before its program. So the host need not copy
        // this process's memory map for it, while whose every change waits, nor each page that is written
        // here meanwhile: the two share it until the program is there. It is this process's memory that the
        // new one's number names until then, a moment longer than the host has this thread wait. So none of
        // its memory is named before it hands its own over.
        let mut child = command.spawn()?;
        // What was made for the process ends with it: no other has the ends that it writes.
        drop((ours, command, image, leaders, mappers, empty));
        let pid = child.id() as libc::pid_t;
        let its = mapper.clone();
        let gives = Box::new(move || its.memory());
        let ready = Peer::that_gives(&child, gives).and_then(|peer| {
            let room = Room::new(start.own_at + layout.room, pool.len());
            let peer = Arc::new(peer);
            let mut space = AddressSpace::new(mapper.calls(&peer, room), room)?;
            space.keep(start.own_at, layout.len);
            Ok((peer, space, room))
        });
        let (peer, space, room) = match ready {
            Ok(ready) => ready,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let child = Arc::new(Mutex::new(child));
        let channels = Arc::new(Mutex::new(vec![Arc::downgrade(&channel)]));
        // SAFETY: plain values; the call makes a descriptor of the process, which it then is.
        let process = checked(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) })?;
        // SAFETY: made just now, and this function's own.
        let process = unsafe { OwnedFd::from_raw_fd(process as RawFd) };
        let memory = Arc::new(Memory {
            pid,
            child: child.clone(),
            mapper,
            held: Mutex::new(Held {
                space,
                changes: Changes::new(pool.clone(), queue_at, queue_pages),
                taking: Vec::new(),
                free: Vec::new(),
                over: false,
                ended: false,
                #[cfg(feature = "settle-dump")]
                passes: [0; 3],
            }),
            leaving: Mutex::default(),
            gone: AtomicBool::new(false),
            late: AtomicU8::new(SETTLED),
            asked: asked.clone(),
            rang: AtomicBool::new(false),
        });
        let leader = Arc::new(leader.of(peer.clone()));
        let parting = Arc::new(Parting {
            child: child.clone(),
            leader: leader.clone(),
            peer: peer.clone(),
            stands: AtomicU8::new(RUNS),
            keeps: Mutex::default(),
            asked: asked.clone(),
        });
        let (rung, its_memory) = (asked.clone(), memory.clone());
        let (parts, makes) = (parting.clone(), leader.clone());
        let bell = hear(bell, move |fd| {
            let mut count = 0u64;
            // SAFETY: eight bytes of this frame's, which an eventfd writes; it waits for nothing.
            unsafe { libc::read(fd, std::ptr::from_mut(&mut count).cast(), 8) };
            makes.rung();
            crate::crash::host::rung(pid as u32, count);
            if let Some(asked) = rung.get() {
                asked();
            }
            its_memory.rung();
            parts.look();
            true
        })?;
        let let_go = Arc::new(AtomicBool::new(false));
        let (ended, watched, expected) = (child.clone(), channels.clone(), let_go.clone());
        let said = Arc::new(AtomicBool::new(false));
        let heard = said.clone();
        let (parted, its_memory) = (parting.clone(), memory.clone());
        let kept: Kept = Arc::new(Mutex::new(Some(Vec::new())));
        let left = kept.clone();
        let end = hear(process, move |_| {
            // A process that ends by itself takes the guest's with it, and the guest's kernel can
            // only say that it was killed: how the host's ended is said here, and what it said last.
            let alone = !expected.load(Ordering::Acquire) && parted.runs();
            if let Ok(Some(status)) = locked(&ended).try_wait() {
                if alone && !heard.swap(true, Ordering::AcqRel) {
                    say_ended(pid, status);
                }
            }
            its_memory.gone.store(true, Ordering::Release);
            parted.look();
            // The queue is the kernel's again, and may be another process's: nobody reads it here from
            // now on.
            locked(&its_memory.held).ended = true;
            let_go_of(&left);
            // Whatever the process held is gone, and nobody waits for what its threads say any more.
            for channel in locked(&watched).iter() {
                if let Some(channel) = channel.upgrade() {
                    if let Some(said) = channel.last_words().filter(|_| alone) {
                        eprintln!("the host process {pid} said last: {said}");
                    }
                    channel.close();
                }
            }
            if let Some(asked) = asked.get() {
                asked();
            }
            false
        })?;
        Ok(Self {
            first: Mutex::new(Some(channel)),
            places,
            pid,
            child,
            leader,
            peer,
            answers: Answers::new(program.to_path_buf()),
            pool: pool.clone(),
            room,
            host_at: start.own_at,
            #[cfg(feature = "settle-dump")]
            image: layout.stack,
            memory,
            file_numbers: Mutex::default(),
            files_most: trap::files_most(guests_from),
            table,
            started: Arc::default(),
            channels,
            let_go,
            said,
            parting,
            alarms: Mutex::default(),
            _bell: bell,
            _end: end,
            kept,
        })
    }

    /// Where the bytes of the process's own memory for byte `at` of the pool are, inside one
    /// page: on its shelf, and at `guest` when the kernel said where it mapped the page.
    fn own_places(&self, at: u64, guest: u64) -> [Option<u64>; 2] {
        let inside = at % PAGE;
        [
            Some(self.room.shelf(at - inside) + inside),
            (guest != 0).then(|| guest - guest % PAGE + inside),
        ]
    }

    /// Reads the bytes of the process's own memory that stand for those from byte `at` of the
    /// pool into `into`: from the page's place on the shelf, where the process may read nothing when
    /// the page is not there, or else from where the guest has it. The caller sees to it that no change of the
    /// process's memory waits that moves the page or what is at `guest`, and that none is queued
    /// meanwhile (`Host::OWN_MOVES`): between two of the calls that make one either address may show
    /// zeros, and `guest` another page.
    pub fn own_read(&self, at: u64, guest: u64, into: &mut [u8]) -> Result<()> {
        let [shelf, there] = self.own_places(at, guest);
        // The places around may be made ready meanwhile for a page beside this one, which must find
        // and leave nothing on them.
        if shelf.is_some_and(|place| self.peer.read_allowed(place, into).is_ok())
            || there.is_some_and(|place| self.peer.read(place, into).is_ok())
        {
            return Ok(());
        }
        Err(Error::other("the process has no such page of its own"))
    }

    /// As [`Guest::own_read`], writing `bytes` there.
    pub fn own_write(&self, at: u64, guest: u64, bytes: &[u8]) -> Result<()> {
        let mut places = self.own_places(at, guest).into_iter().flatten();
        if places.any(|place| self.peer.write(place, bytes).is_ok()) {
            return Ok(());
        }
        Err(Error::other(
            "the process has no such page of its own that it may write",
        ))
    }

    /// Has `reach` read or write the process's own memory for the `len` bytes from byte `at` of the
    /// pool: it is given where bytes lie side by side there, and which of the `len` they are. How many
    /// were done, from the first on. The caller sees to it as for [`Guest::own_read`]. Where each page
    /// is is known here, so one call to the host does for all that lie together.
    fn own_run(
        &self,
        at: u64,
        len: usize,
        mut reach: impl FnMut(u64, Range<usize>) -> Result<()>,
    ) -> usize {
        let held = self.memory.hold(Wait::Changes);
        let mut done = 0;
        for (address, bytes) in held.space.own_at(at, len as u64) {
            let part = done..done + bytes as usize;
            if reach(address, part.clone()).is_err() {
                break;
            }
            done = part.end;
        }
        done
    }

    /// Asks the thread that said `place` in its [`Request::Start`] (its host thread's id) to
    /// leave its code. Its request is the news that it did.
    pub fn stop(&self, place: u32) {
        // SAFETY: plain values; the signal goes to that thread of the process alone.
        unsafe {
            libc::syscall(
                libc::SYS_tgkill,
                self.pid,
                place as libc::pid_t,
                dsx_syscall::trap::kick_signal(),
            )
        };
    }

    /// Makes the channel of another thread of the process, which starts once it is told where
    /// its pages of the host's are ([`Guest::place_thread_host`]).
    pub fn thread(&self) -> Result<Arc<Channel>> {
        let channel = Arc::new(self.places.channel(Channel::SPIN)?);
        let mut channels = locked(&self.channels);
        channels.retain(|known| known.strong_count() > 0);
        channels.push(Arc::downgrade(&channel));
        Ok(channel)
    }

    /// Starts the thread on `thread`, whose pages of the host's are at `address`. It does not wait until
    /// that is there: the kernel hears the thread's first request, or that there is none.
    pub fn place_thread_host(&self, thread: &Arc<Channel>, address: u64) {
        if let Err(error) = self.start_thread(thread, address) {
            locked(&self.started).ids.remove(&key(thread));
            self.cannot("start a thread", &error);
            thread.close();
        }
    }

    fn start_thread(&self, thread: &Arc<Channel>, address: u64) -> Result<()> {
        // Who makes it wakes meanwhile.
        self.leader.rouse();
        {
            let mut held = self.memory.hold(Wait::Changes);
            let space = &mut held.space;
            // The guest may have had pages of its own there before, which the kernel still keeps.
            space.make_way(address, THREAD_PAGES)?;
            space.keep(address, THREAD_PAGES * PAGE);
        }
        let place =
            (thread.place()).ok_or_else(|| Error::other("the channel is not the process's"))?;
        locked(&self.started).ids.insert(key(thread), None);
        let (pid, started) = (self.pid, self.started.clone());
        let (memory, thread) = (self.memory.clone(), thread.clone());
        let made = move |id: Result<u32>| {
            let mut started = locked(&started);
            match id.and_then(|id| check_thread(pid, id).map(|()| id)) {
                Ok(id) => {
                    started.ids.insert(key(&thread), Some(id));
                    // The host had it begin as any thread does, whatever the one has that made it
                    // ([`crate::priority::makes_usual_threads`]).
                    if let Some(level) = started.level {
                        give_level(id, level);
                    }
                }
                Err(error) => {
                    started.ids.remove(&key(&thread));
                    drop(started);
                    // The kernel waits for the thread's first request: it hears that there is none.
                    memory.cannot("start a thread", &error);
                    thread.close();
                }
            }
        };
        self.leader.start(address, place, Box::new(made))
    }

    /// The host's id of the thread on `thread`, which this waits for when the thread is being made.
    fn id_of(&self, thread: &Channel) -> Option<u32> {
        let known = || locked(&self.started).ids.get(&key(thread)).copied();
        known()?.or_else(|| {
            let _waits = noted(self.pid as u32, Wait::Thread);
            self.leader.made();
            known().flatten()
        })
    }

    /// Whether the host's thread `id` is one of the process's now.
    fn check_thread(&self, id: u32) -> Result<()> {
        check_thread(self.pid, id)
    }

    fn cannot(&self, what: &str, error: &Error) {
        self.memory.cannot(what, error);
    }

    /// Applies what is queued for the process to its memory and returns when it is done: the changes
    /// then hold for all its threads, also for those whose code runs, which go on running. `false` when
    /// the process is gone, and with it whatever its threads had.
    pub fn settle(&self) -> bool {
        self.apply(&mut self.memory.hold(Wait::Changes), &|| false, false)
    }

    /// The pool's page at `at` holds zeros for good ([`AddressSpace::zeros_at`]).
    pub fn zeros_at(&self, at: u64) {
        self.memory.hold(Wait::Changes).space.zeros_at(at);
    }

    /// `still` as in [`AddressSpace::apply_where`]. With `leaves` changes that only add something are not waited
    /// for: what is asked of the process waits for [`Mapper::leaves`] then, which the caller sees to.
    fn apply(&self, held: &mut Held, still: &dyn Fn() -> bool, leaves: bool) -> bool {
        if held.over || held.ended {
            return false;
        }
        let Held { space, changes, .. } = held;
        #[cfg(feature = "settle-dump")]
        let (began, before) = (std::time::Instant::now(), changes.applied());
        let late = &self.memory.late;
        let applied = changes.apply(|taken| {
            if leaves {
                let changes: Vec<Change> = taken.collect();
                if space.only_adds(&changes) {
                    // Before the queue says that they are applied.
                    late.store(LEFT, Ordering::SeqCst);
                    return space.apply_unfinished(&changes);
                }
                space.apply_where(&changes, still)?;
            } else {
                space.apply_where(taken, still)?;
            }
            // This waited for whatever was on its way too.
            late.store(SETTLED, Ordering::SeqCst);
            Ok(())
        });
        #[cfg(feature = "settle-dump")]
        {
            let [passes, all, took] = &mut held.passes;
            *passes += 1;
            *all += changes.applied().wrapping_sub(before);
            *took += began.elapsed().as_nanos() as u64;
        }
        match applied {
            Ok(()) => true,
            Err(error) => {
                self.cannot("follow the kernel's changes of its memory", &error);
                false
            }
        }
    }

    /// Has what was left done, and `orders` after it, and waits for none of it. The caller holds the memory.
    fn leaves(&self, orders: &[Order]) {
        // Before: the bell that says that it failed is for one that is on its way.
        self.memory.late.store(ON_ITS_WAY, Ordering::SeqCst);
        if let Err(error) = self.memory.mapper.leaves(orders) {
            self.cannot("follow the kernel's changes of its memory", &error);
        }
    }

    /// Applies what is queued for the thread on `thread`, which waits. `leaves` as in [`Guest::apply`].
    fn apply_by(&self, thread: &Arc<Channel>, still: &dyn Fn() -> bool, leaves: bool) -> bool {
        // With another thread, that one could have something else mapped where the pages were before this
        // one took them away. Only this one could have another made, and it waits.
        let alone = locked(&self.started).ids.keys().eq([&key(thread)]);
        let mut held = self.memory.hold(Wait::Changes);
        if alone {
            let goes: Arc<dyn Empties> = Arc::new(Lone(thread.clone()));
            held.space.calls().goes_by(Some(goes));
        }
        let applied = self.apply(&mut held, still, leaves);
        held.space.calls().goes_by(None);
        applied
    }

    /// The process maps pages of the kernel's process's `file` from now on
    /// ([`dsx_memory::Change::MapFile`]), by the number this returns: one no other file of the
    /// process has now. A process that maps more files at a time than it has descriptors for
    /// ([`trap::files_most`]) is ended.
    pub fn give_file(&self, file: u32) -> Result<u32> {
        let mut held = self.memory.hold(Wait::Changes);
        let mut numbers = locked(&self.file_numbers);
        let number = numbers.free.pop().unwrap_or(numbers.next);
        if number >= self.files_most {
            super::end(
                &self.child,
                "it maps more files than the host allows it descriptors for",
            );
            return Err(Error::from_raw_os_error(libc::EMFILE));
        }
        if let Err(error) = held.space.give_file(number, file as RawFd) {
            if number < numbers.next {
                numbers.free.push(number);
            }
            return Err(error);
        }
        numbers.next = numbers.next.max(number + 1);
        Ok(number)
    }

    /// Takes back what [`Guest::give_file`] gave as `number`.
    pub fn take_file(&self, number: u32) {
        let mut held = self.memory.hold(Wait::Changes);
        match held.space.take_file(number) {
            Ok(()) => locked(&self.file_numbers).free.push(number),
            Err(error) => self.cannot("let go of a file", &error),
        }
    }

    /// What came of having the process take a file, as the host's kernel returns it. One that says another
    /// number than it has the file by ends.
    fn returned(&self, done: Result<i64>) -> i64 {
        done.unwrap_or_else(|error| {
            if error.kind() == ErrorKind::InvalidData {
                self.cannot("take a file", &error);
            }
            -i64::from(error.raw_os_error().unwrap_or(libc::EIO))
        })
    }

    /// Refuses a file that no guest process may have.
    fn check_given(file: &File) -> Result<()> {
        match may_be_given(file)? {
            true => Ok(()),
            false => Err(Error::from_raw_os_error(libc::EACCES)),
        }
    }

    /// Has the process stop for good, once it did what was asked of it. Its memory stays, to be read and
    /// written from outside, until it is let go of. This does not wait until it stands.
    ///
    /// The process is killed, since nothing less ends a thread that waits in a call of the host's for what
    /// a kill alone breaks off. Another one keeps the memory ([`Parting`]).
    fn halt(&self) {
        let mut held = self.memory.hold(Wait::Changes);
        if held.over {
            return;
        }
        self.apply(&mut held, &|| false, false);
        held.over = true;
        self.memory.mapper.end();
        self.parting.stands.store(STOPS, Ordering::Release);
        self.parting.leader.part();
        drop(held);
        // It may have rung before.
        self.parting.look();
    }

    /// What `what` says of the process, as the host names it: its number is no other process's as
    /// long as nobody waited for its end.
    fn while_it_is<T>(&self, what: impl FnOnce(libc::pid_t) -> Result<T>) -> Result<T> {
        let mut child = locked(&self.child);
        match child.try_wait()? {
            Some(_) => Err(Error::from_raw_os_error(libc::ESRCH)),
            None => what(self.pid),
        }
    }

    /// Has `rings` run once the process ran for `at` nanoseconds, for `owner`, whose alarm goes
    /// with 0 for `at`.
    fn alarm(&self, owner: u64, at: u64, rings: Arc<dyn Fn() + Send + Sync>) -> Result<()> {
        let mut alarms = locked(&self.alarms);
        if at == 0 {
            alarms.remove(&owner);
            return Ok(());
        }
        if let Some(alarm) = alarms.get(&owner) {
            return alarm.set(at);
        }
        alarms::ready()?;
        let alarm = self.while_it_is(|pid| Alarm::new(pid, rings))?;
        alarm.set(at)?;
        alarms.insert(owner, alarm);
        Ok(())
    }

    /// Keeps `held` until the process has ended, and lets go of it at once when it has: the host
    /// says so ([`hear`]), whoever has this value still.
    pub fn keep(&self, held: Box<dyn Send + Sync>) {
        let mut held = Some(held);
        if let Some(kept) = &mut *locked(&self.kept) {
            kept.extend(held.take());
        }
        drop(held);
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(&self) -> Result<std::process::ExitStatus> {
        locked(&self.child).wait()
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        // The kernel lets go of the process: it ends here, whatever its threads are doing.
        let expected = self.let_go.swap(true, Ordering::AcqRel) || !self.parting.runs();
        crate::stops::forget(self.pid);
        {
            let mut child = locked(&self.child);
            // The kernel may let go of one that ended before anybody heard of its end.
            if let Ok(Some(status)) = child.try_wait() {
                if !expected && !self.said.swap(true, Ordering::AcqRel) {
                    say_ended(self.pid, status);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        self.parting.over();
        // The host's word of the end goes unheard once this value is gone.
        let_go_of(&self.kept);
    }
}

/// The one thread that a guest process has, by its channel.
struct Lone(Arc<Channel>);

impl Empties for Lone {
    fn empties(&self, at: u64, len: u64) -> bool {
        self.0.empties(at, len)
    }

    fn takes_back(&self) -> Result<bool> {
        self.0.takes_back()
    }
}

/// The guest process as the host's bookkeeping of the guest's processes reaches it.
impl crate::guests::Process for Guest {
    fn channel(&self) -> Arc<Channel> {
        (locked(&self.first).take()).expect("the channel of the first thread is asked for once")
    }

    #[cfg(feature = "settle-dump")]
    fn channels(&self) -> Vec<Arc<Channel>> {
        (locked(&self.channels).iter())
            .filter_map(Weak::upgrade)
            .collect()
    }

    fn thread(&self) -> Result<Arc<Channel>> {
        Guest::thread(self)
    }

    // A thread's pages and what the host knows of it go with it, and the process's leader makes the next one.
    fn waits_on(&self, _thread: &Arc<Channel>) -> bool {
        false
    }

    fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
        None
    }

    fn makes_next(self: Arc<Self>) {}

    fn none_waits(&self) {}

    fn set_debug(&self, place: u32, words: &Words) -> Option<bool> {
        let set = (self.check_thread(place)).and_then(|()| debug::ask(place, &Ask::Set(*words)));
        if let Err(why) = &set {
            eprintln!("the host did not take a debugger's breakpoints: {why}");
        }
        Some(set.is_ok())
    }

    fn stands_at(&self, words: &Words, frame: &Frame) -> Option<Request> {
        debug::stands_at(words, frame)
    }

    fn met(&self, place: u32, words: &Words, request: Request) -> Request {
        debug::met(request, words, || debug::ask(place, &Ask::Status).ok())
    }

    fn settle(&self) -> bool {
        Guest::settle(self)
    }

    fn changes_soon(&self) {
        self.memory.mapper.rouse();
    }

    fn apply(&self) -> Option<bool> {
        Some(Guest::settle(self))
    }

    fn apply_where(&self, still: &dyn Fn() -> bool) -> Option<bool> {
        Some(self.apply(&mut self.memory.hold(Wait::Changes), still, false))
    }

    fn apply_for(&self, thread: &Arc<Channel>, still: &dyn Fn() -> bool) -> Option<bool> {
        Some(self.apply_by(thread, still, false))
    }

    fn apply_next(&self, thread: &Arc<Channel>, still: &dyn Fn() -> bool) -> Option<bool> {
        Some(self.apply_by(thread, still, true))
    }

    fn answers(&self, thread: &Channel, pages: Range<u64>, reply: Reply) -> Option<Reply> {
        let late = &self.memory.late;
        // Mostly nothing was left, and nobody waits for who holds the memory.
        if late.load(Ordering::SeqCst) != LEFT {
            return Some(reply);
        }
        let _held = self.memory.hold(Wait::Changes);
        // Somebody may have waited for it meanwhile, or left it with another thread's answer.
        if late.load(Ordering::SeqCst) != LEFT {
            return Some(reply);
        }
        let orders = thread.answer_later(reply, pages.start + THREAD_CHANNEL);
        self.leaves(&orders);
        None
    }

    fn sets_off(&self) {
        if self.memory.late.load(Ordering::SeqCst) == LEFT {
            let _held = self.memory.hold(Wait::Changes);
            if self.memory.late.load(Ordering::SeqCst) == LEFT {
                self.leaves(&[]);
            }
        }
    }

    fn on_its_way(&self) -> bool {
        self.memory.late.load(Ordering::SeqCst) != SETTLED
    }

    fn renew(&self, queue_at: u64, queue_pages: u64) -> Option<bool> {
        let mut held = self.memory.hold(Wait::Program);
        if held.over || held.ended {
            return Some(false);
        }
        // Whatever the guest's old program was given goes with it.
        self.table.descriptors().clear();
        let gone = held.space.clear().and_then(|()| {
            let renewed = self.leader.renew();
            renewed.map_err(|error| self.leader.named(error))
        });
        held.changes = Changes::new(self.pool.clone(), queue_at, queue_pages);
        if let Err(error) = &gone {
            self.cannot("let go of its old program", error);
        }
        Some(gone.is_ok())
    }

    fn begun(&self, thread: &Channel) -> bool {
        matches!(locked(&self.started).ids.get(&key(thread)), Some(Some(_)))
    }

    fn placed(&self, thread: &Channel, said: u32) -> u32 {
        self.id_of(thread).unwrap_or(said)
    }

    fn frame(&self, thread: &Channel, pages: Range<u64>) -> Option<Frame> {
        self.waiting(thread, pages, |it| it.registers())
    }

    fn extended(&self, thread: &Channel, pages: Range<u64>) -> Option<(Vec<u8>, u64)> {
        self.waiting(thread, pages, |it| it.extended())
    }

    fn set_extended(&self, thread: &Channel, pages: Range<u64>, state: &[u8]) -> bool {
        self.give_extended(thread, pages, state)
    }

    #[cfg(feature = "settle-dump")]
    fn passes(&self) -> [u64; 3] {
        self.memory.hold(Wait::Changes).passes
    }

    fn keep(&self, held: Box<dyn Send + Sync>) {
        Guest::keep(self, held)
    }

    fn host_id(&self) -> u32 {
        self.pid as u32
    }

    fn end(&self, why: &str) {
        self.said.store(true, Ordering::Release);
        super::end(&self.child, why)
    }

    fn leave(&self) {
        self.said.store(true, Ordering::Release);
        // The kernel's code runs in its own process alone: nothing of its work is in this one.
        super::over(&self.child)
    }

    fn end_now(&self) {
        self.said.store(true, Ordering::Release);
        // Nobody goes on with what a thread of it was at: that is none of the kernel's work here.
        super::over(&self.child)
    }

    fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
        None
    }

    fn doing(&self) -> String {
        let mut says = match self.memory.held.try_lock() {
            Ok(_) if self.memory.mapper.idle() => "nothing changes its memory".to_owned(),
            Ok(_) => "the thread that maps has orders".to_owned(),
            Err(_) => "somebody holds its memory".to_owned(),
        };
        says += if self.leader.busy() {
            "; somebody holds its descriptors"
        } else {
            "; nobody holds its descriptors"
        };
        // Each channel is a thread's.
        match self.channels.try_lock() {
            Ok(channels) => {
                let mut stand: BTreeMap<_, usize> = BTreeMap::new();
                for channel in channels.iter().filter_map(Weak::upgrade) {
                    let with = channel.answer_had().unwrap_or("nothing");
                    *stand
                        .entry((channel.stage(), with, channel.kernel_side()))
                        .or_default() += 1;
                }
                for ((stage, with, side), count) in stand {
                    says += &format!(
                        "; {count} channel(s) {stage}, with {with}, the kernel's side {side}"
                    );
                }
            }
            Err(_) => says += "; somebody holds the list of its channels",
        }
        #[cfg(feature = "settle-dump")]
        crate::standing::tell(self.pid, self.host_at..self.host_at + self.image);
        says
    }

    #[cfg(feature = "settle-dump")]
    fn page_said(&self, guest: u64, at: u64) -> String {
        self.memory.hold(Wait::Changes).space.said_of(guest, at)
    }

    fn over(&self) {
        // The kernel ends it: nothing is said of it as of one that ended by itself.
        self.let_go.store(true, Ordering::Release);
        super::over(&self.child)
    }

    fn halt(&self) {
        Guest::halt(self)
    }

    fn crowded(&self) -> bool {
        !self.stands() && self.memory.crowded()
    }

    fn halted(&self) -> bool {
        !self.parting.runs()
    }

    fn stands(&self) -> bool {
        self.parting.stands.load(Ordering::Acquire) == STANDS
    }

    fn stop(&self, place: u32) {
        Guest::stop(self, place)
    }

    fn clock(&self) -> u64 {
        self.while_it_is(alarms::ran).unwrap_or(0)
    }

    fn thread_clock(&self, place: u32) -> Option<u64> {
        self.while_it_is(|pid| alarms::thread_ran(pid, place)).ok()
    }

    fn alarm(&self, owner: u64, at: u64, rings: Arc<dyn Fn() + Send + Sync>) -> Result<()> {
        Guest::alarm(self, owner, at, rings)
    }

    fn give_level(&self, level: Level) -> Result<()> {
        self.answers.give_level(level);
        let mut started = locked(&self.started);
        started.level = Some(level);
        // One that is being made is given it once it is there.
        for &id in started.ids.values().flatten() {
            // One that has ended has nothing to be given, and its number may be another's.
            if self.check_thread(id).is_ok() {
                crate::priority::give_thread(id as libc::pid_t, level)?;
            }
        }
        Ok(())
    }

    fn kernel_has(&self, level: Level) -> Result<()> {
        let mapper = {
            let held = self.memory.hold(Wait::Call);
            match held.memory.mapper.id() {
                Ok(id) => id,
                Err(error) => {
                    self.cannot("say which thread maps", &error);
                    return Ok(());
                }
            }
        };
        // The numbers are no other process's as long as nobody waited for its end.
        let mut child = locked(&self.child);
        if child.try_wait()?.is_none() {
            // The leader is the process's first thread.
            for thread in [self.pid, mapper] {
                crate::priority::give_worker(thread, level)?;
            }
        }
        Ok(())
    }

    fn own_read(&self, at: u64, guest: u64, into: &mut [u8]) -> Result<()> {
        Guest::own_read(self, at, guest, into)
    }

    fn own_write(&self, at: u64, guest: u64, bytes: &[u8]) -> Result<()> {
        Guest::own_write(self, at, guest, bytes)
    }

    fn own_read_run(&self, at: u64, into: &mut [u8]) -> usize {
        self.own_run(at, into.len(), |address, part| {
            self.peer.read(address, &mut into[part])
        })
    }

    fn own_write_run(&self, at: u64, bytes: &[u8]) -> usize {
        self.own_run(at, bytes.len(), |address, part| {
            self.peer.write(address, &bytes[part])
        })
    }

    fn device_read(&self, address: u64, into: &mut [u8]) -> Result<()> {
        self.peer.read(address, into)
    }

    fn device_write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        self.peer.write(address, bytes)
    }

    fn give_file(&self, file: u32, _write: bool) -> Result<u32> {
        Guest::give_file(self, file)
    }

    fn take_file(&self, file: u32) {
        Guest::take_file(self, file)
    }

    fn makes_socket(&self, kind: Socket) -> Result<usize> {
        let held = self.memory.hold(Wait::Socket);
        if held.over || held.ended {
            return Err(ErrorKind::BrokenPipe.into());
        }
        Ok(self.memory.mapper.socket(kind)?.into_raw_fd() as usize)
    }

    fn make_socket(&self, kind: Socket, done: Done) {
        // Done with nothing of the process's held.
        let made = self.makes_socket(kind);
        done(made);
    }

    fn is_there(&self) -> bool {
        !self.halted() && !self.memory.gone.load(Ordering::Acquire)
    }

    fn names(&self, datagrams: bool) -> Result<PipeEnd> {
        self.answers.names(datagrams)
    }

    fn proxy(self: Arc<Self>) -> Result<(PipeEnd, Fetch)> {
        self.answers.proxy()
    }

    fn place_host(&self, address: u64) {
        if address == self.host_at {
            return;
        }
        // The host's code runs in those pages and cannot move: the guest's kernel keeps them
        // where they are for a program the process goes on with, so this is a process whose map
        // it could not keep. It ends, and the kernel hears so.
        eprintln!("a guest process's host pages moved to {address:#x}, where its code cannot go");
        let _ = locked(&self.child).kill();
    }

    fn place_thread_host(&self, thread: &Arc<Channel>, address: u64) {
        Guest::place_thread_host(self, thread, address)
    }

    fn pass_file(&self, _thread: &Channel, fd: u64, file: &File, rights: u8) -> i64 {
        let _waits = noted(self.pid as u32, Wait::Call);
        // Its calls go on coming to the guest's kernel when it does not pass.
        let passed = Self::check_given(file).and_then(|()| match opened_within(file, rights)? {
            true => self.leader.pass(fd, file, rights),
            false => Err(Error::from_raw_os_error(libc::EACCES)),
        });
        if passed.is_ok() {
            // From now on, when the descriptor is in place.
            self.table.descriptors().set(fd, rights);
        }
        self.returned(passed.map(|()| 0))
    }

    fn map_file(
        &self,
        _thread: &Channel,
        address: u64,
        length: u64,
        file: &File,
        offset: u64,
        access: u64,
    ) -> i64 {
        let access = Access {
            read: access & 1 != 0,
            write: access & 2 != 0,
            execute: access & 4 != 0,
        };
        let mut held = self.memory.hold(Wait::Call);
        let space = &mut held.space;
        let mapped = Self::check_given(file)
            .and_then(|()| space.make_way(address, length.div_ceil(PAGE)))
            .and_then(|()| (self.memory.mapper).map_device(address, length, access, file, offset));
        self.returned(mapped.map(|()| 0))
    }

    fn hold_file(&self, _thread: &Channel, file: &File) -> i64 {
        let _waits = noted(self.pid as u32, Wait::Call);
        let lent = Self::check_given(file).and_then(|()| self.leader.lend(file));
        self.returned(lent.map(|number| number as i64))
    }

    fn drop_own(&self, _thread: &Channel, own: u64) {
        let _waits = noted(self.pid as u32, Wait::Call);
        if let Err(error) = self.leader.take_lent(own) {
            self.cannot("close a file it was lent", &self.leader.named(error));
        }
    }

    fn fetch_file(&self, fd: u64) -> Result<File> {
        let _waits = noted(self.pid as u32, Wait::Call);
        self.leader.fetch_guests(fd)
    }

    fn pass_rights(&self, fd: u64, rights: u8) {
        let _waits = noted(self.pid as u32, Wait::Call);
        let table = self.table.descriptors();
        // Those that go are gone first: the process's threads see them there.
        table.set(fd, 0);
        match self.leader.keeps(fd, rights) {
            Ok(true) => table.set(fd, rights),
            Ok(false) => {}
            Err(error) => self.cannot("close a file of the guest's", &self.leader.named(error)),
        }
    }

    fn pass_close(&self, _thread: &Channel, fd: u64) {
        let _waits = noted(self.pid as u32, Wait::Call);
        if let Err(error) = self.leader.close(fd) {
            self.cannot("close a file of the guest's", &self.leader.named(error));
        }
    }

    fn pass_command(&self, fd: u64, command: u32) -> bool {
        self.table.descriptors().allow_command(fd, command)
    }

    fn thread_ended(&self, thread: &Arc<Channel>, host_at: Option<u64>) {
        // It is told what became of a thread that is being made before it is forgotten.
        self.id_of(thread);
        locked(&self.started).ids.remove(&key(thread));
        if let Some(at) = host_at {
            self.memory.leaves(thread.clone(), at);
        }
    }

    fn free_run(&self) -> Option<u64> {
        let mut held = self.memory.hold(Wait::Pages);
        if held.free.is_empty() && !held.taking.is_empty() && self.memory.mapper.idle() {
            held.taken();
        }
        held.free.pop()
    }

    fn renewed(&self) {
        self.table.descriptors().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_syscall::pass::{filters, List, Processor};
    use std::sync::mpsc::{channel, Sender};
    use std::time::Duration;

    /// Says when it is let go of.
    struct Told(Sender<()>);

    impl Drop for Told {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    /// A process that ends by itself once it has read what it is started with. It is no host
    /// process of a guest, and its end is all that is asked of it.
    fn process() -> Guest {
        let pool = Arc::new(Pool::create(4 * dsx_memory::VIEW).unwrap());
        let begin = Begin {
            pool: &pool,
            queue: (0, 1),
            start: start_line(pool.len(), 0x7000_0000_0000, 0),
            layout: Layout::new(PAGE, Room::len_for(pool.len())),
            filters: &filters(&List::first(), Processor::this().unwrap(), BELL as u32).unwrap(),
        };
        Guest::start(Path::new("/bin/cat"), begin, Asked::default()).unwrap()
    }

    /// Nothing of a process is read or written before it handed its memory over: until then its number may name
    /// this process's memory. The program here never does.
    #[test]
    fn nfr5_no_memory_is_named_of_a_process_that_has_not_handed_its_own_over() {
        let guest = process();
        let mut mine = *b"this process's own";
        let at = mine.as_mut_ptr() as u64;
        let mut found = [0; 18];
        for refused in [
            guest.peer.read(at, &mut found),
            guest.peer.read_allowed(at, &mut found),
            guest.peer.fill(at - at % PAGE, PAGE),
            guest.peer.write(at, &[0; 18]),
        ] {
            let kind = refused.map_err(|error| error.kind());
            assert_eq!(kind, Err(ErrorKind::NotConnected));
        }
        assert_eq!(found, [0; 18]);
        assert_eq!(std::hint::black_box(&mine), b"this process's own");
    }

    /// What a message says of a process's memory: what it runs, and the mapping of the address or that
    /// there is none.
    #[test]
    fn nfr5_a_message_says_what_a_process_has_at_an_address() {
        let pid = std::process::id() as libc::pid_t;
        let here = 0u8;
        let said = mapped_at(pid, &raw const here as u64);
        let own = std::fs::read_link("/proc/self/exe").unwrap();
        assert!(
            said.contains("rw") && said.contains(own.to_str().unwrap()),
            "{said}"
        );
        assert!(said.contains("VmFlags: rd wr"), "{said}");
        assert!(mapped_at(pid, 0).starts_with("nothing, no flags, of "));
        assert!(mapped_at(0, 0).starts_with("no word of its memory"));
    }

    /// The queue of a process that ended by itself is the kernel's again by its end, whoever still
    /// has the process, such as a thread that waits for it.
    #[test]
    fn nfr5_what_a_process_keeps_goes_with_its_end_and_not_with_its_last_user() {
        let guest = process();
        let (tell, told) = channel();
        guest.keep(Box::new(Told(tell.clone())));
        told.recv_timeout(Duration::from_secs(20))
            .expect("kept past the end of the process");
        guest.keep(Box::new(Told(tell)));
        told.try_recv().expect("kept for a process that had ended");
        drop(guest);
    }

    #[test]
    fn nfr5_what_a_process_keeps_is_gone_once_the_kernel_let_go_of_it() {
        let guest = process();
        let (tell, told) = channel();
        guest.keep(Box::new(Told(tell)));
        drop(guest);
        told.recv_timeout(Duration::from_secs(20))
            .expect("kept past the end of the process");
    }
}
