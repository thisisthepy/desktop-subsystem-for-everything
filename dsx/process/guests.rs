//! The guest's processes, as the host of the guest's kernel runs them.
//!
//! The kernel keeps every process's page tables and decides everything about it. This is what
//! answers the kernel's calls ([`Spaces`]) with host processes: an address space of the
//! kernel is one guest process ([`Process`]), a page the kernel maps is a change in that
//! process's queue, and a thread the kernel runs is a thread of that process, run until its
//! code needs the kernel.
//!
//! Each of the kernel's processors is a host thread, and they call at the same time. What one
//! process is asked, only the callers that want something of that process wait for: nothing that
//! a caller for another process needs is held meanwhile. A caller that waits holds its processor
//! of the kernel's, since the kernel may have called with a lock of its own that no task may
//! sleep with, and goes on only when the process has answered or is gone.
//!
//! A process that answers something else than it was asked is ended ([`Process::end`]).
//!
//! A page that the kernel hands a process as zeros goes into that process's own memory, where
//! the host counts it as the process's. It comes into the kernel's memory, once and for good,
//! when the kernel reads or writes it or maps it for another process too.
//!
//! Everything here is the same on every host: which space and which thread is which, the queue
//! of changes and what waits to go into it, where each page's bytes are, and what a thread's
//! request means to the kernel. What only a host can do is behind two traits: [`Host`] starts a
//! guest process and says what the host's pool holds, and [`Process`] is one guest process as
//! the kernel's process reaches it. Each host's file implements them and names its own
//! [`Guests`]' default host, `ThisHost`: on Windows, `guests.mingw.rs`, with the process of
//! `kernel.mingw.rs`; on Linux, `guests.linux.rs`, with the process of `kernel.linux.rs`.
//!
//! This file names no host's interface. It is built where the host processes run guest threads'
//! code, on x86_64 and ARM64: Windows' in a compartment, and Linux's in the process itself. What
//! differs between processors is in `registers`.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "guests.mingw.rs"]
mod host;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "guests.linux.rs"]
mod host;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "guests.macos.rs"]
mod host;
pub use host::*;
#[path = "moves.rs"]
mod moves;

use self::moves::{Claim, Moves};
use crate::ahead::{Ahead, Counts, Mode};
use crate::cold;
use crate::ending::{self, Unexpected, Work};
use crate::kernel::wait_of;
use crate::named::{Named, Program};
use crate::orders::Quiet;
use crate::priority::{Level, Speed};
use crate::registers::{self, from_frame, to_frame};
use dsx_base::allowed::{Allowed, Use};
use dsx_kernel::apart::{Done, Later};
use dsx_kernel::links::{Fetch, PipeEnd};
use dsx_kernel::lock_wait;
use dsx_kernel::owners::{Owner, Owners};
use dsx_kernel::spaces::{
    self, Left, Registers, Spaces, State, Told, Until, DEBUG_WORDS, KEY_WORDS, NARROWED_WORDS,
};
use dsx_kernel::waits::{noted, Wait};
use dsx_memory::file;
use dsx_memory::slots::Places;
use dsx_memory::{Access, Change, Changes, Opens, Pool, PAGE, VIEW};
use dsx_syscall::channel::{no_way, Socket, Stayed, STATE};
use dsx_syscall::{Channel, Frame, Reply, Request};
use std::cell::RefCell;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::time::Duration;

/// EOPNOTSUPP negated: what a call the host does not make returns.
const NOT_SUPPORTED: i64 = -95;

/// ESRCH negated: what a call for a thread that is gone returns.
const GONE: i64 = -3;

/// What a guest process begins with beside its memory, on a host whose processes run the guest's
/// code in themselves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Begins {
    /// Where the host's own pages of the process are ([`Spaces::place_host`]), when the kernel
    /// said so before the process starts.
    pub host_at: Option<u64>,
    /// The commands of membarrier() it registers itself with ([`Spaces::register_barriers`]).
    pub barriers: u64,
}

/// One host's way of running the guest's processes, and what it says of all of them.
///
/// Only [`Host::start`] has to be written. Every other call has what a host with nothing to do
/// there answers: its pool shows no files and has no pieces, and its guest processes pass no
/// call to the host's kernel and have no pages of the host's in them.
pub trait Host: Send + Sync + 'static {
    /// A guest process on this host.
    type Process: Process;

    /// Whether a process has memory of its own for a page that its guest does not map yet, which
    /// the kernel's process writes there itself ([`Process::own_write`]). A host whose processes
    /// hold their own pages only where their guest maps them, or on a shelf they fill themselves
    /// (Linux), says `false`: the kernel's process writes such a page into its own memory and has
    /// the process move it into its own ([`Change::Home`]), then lets its copy go.
    const OWN_UNPLACED: bool = true;

    /// Whether a process's memory is changed from outside, by the kernel's process, and never by a
    /// thread of the guest's ([`Process::apply`]). Every change is then made before a thread's code
    /// runs on, since the thread does not look for any.
    const OUTSIDE: bool = false;

    /// As [`Spaces::breakpoints`].
    fn breakpoints(&self) -> Option<(u8, u8)> {
        None
    }

    /// As [`Spaces::runs_kernel`].
    const RUNS_KERNEL: bool = false;

    /// As [`Spaces::branches`]. A host that runs the kernel's code beside a program has to say it.
    fn branches(&self) -> u32 {
        const { assert!(!Self::RUNS_KERNEL, "what do its processors need?") };
        0
    }

    /// The pages of the piece of `pool` at `piece` that are in memory now, a bit for each, the first in the
    /// lowest: a process that is given it for the kernel's code has its compartment take those up at once,
    /// where each would cost much more as that code first touches it. 0 on a host where nothing is gained.
    fn piece_there(_pool: &Pool, _piece: u64) -> u16 {
        0
    }

    /// As [`Spaces::kernel_inside`]. The processes started from here on are told where it is.
    fn kernel_inside(&self, _place: &spaces::KernelPlace) -> bool {
        false
    }

    /// As [`Spaces::kernel_rings`]. The processes started from here on have them.
    fn kernel_rings(&self, _rings: &[spaces::Ring]) -> bool {
        false
    }

    /// As [`Spaces::kernel_maps`]. The processes started from here on are told.
    fn kernel_maps(&self, _maps: &spaces::KernelMaps) -> Option<u64> {
        None
    }

    /// Whether a process keeps its own pages side by side in its own memory, each where the
    /// kernel's process chose ([`dsx_memory::slots::Places`]), rather than at the place their
    /// page of the pool names. A host whose page holds several of the guest's (a Mac's 16 KiB)
    /// says `true`: one page of the guest's among many of the pool's would hold a whole page of
    /// the host's.
    const OWN_SLOTS: bool = false;

    /// Whether a page of a process's own moves in its memory as its guest's map changes, so that
    /// where it is depends on what the process has applied. The kernel's process then reads and
    /// writes a page only while no change waits that moves it ([`Guests::at_rest`]).
    const OWN_MOVES: bool = false;

    /// Whether one of a process's own pages is copied to another in its memory, in its turn among the
    /// changes ([`Change::Copy`]). Where the kernel's process does not reach a page that no guest
    /// address has ([`Host::OWN_UNPLACED`]), the copy would otherwise go through the kernel's memory,
    /// and the kernel would wait for the process to take it from there.
    const OWN_COPIES: bool = false;

    /// Whether a thread writes its extended state into the pool itself, and reads it there: on a
    /// host whose processes map the whole pool. Elsewhere it goes through the thread's channel. A
    /// process would have to be given the piece of the pool for each signal, and to let go of it
    /// again, and that piece holds more of the kernel's memory than the state.
    const STATE_IN_POOL: bool = false;

    /// Starts the host process of a guest process over `pool`. Its queue of changes is in
    /// `queue_pages` committed, zeroed pages of the pool from `queue_at`.
    ///
    /// The process's first thread says [`Request::Start`] on [`Process::channel`] once it can
    /// run, and waits for its registers. On a host whose threads have pages of the host's
    /// ([`Host::host_thread_pages`]) that is once it has them ([`Process::place_thread_host`]).
    ///
    /// `program` is the one it runs from, when it has one of its own. It runs from every other's
    /// where that one does not start.
    /// With a process above ([`Program::above`]) the start fails instead, and says why.
    fn start(
        &self,
        pool: &Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        begins: Begins,
        program: Option<&Program>,
    ) -> std::io::Result<Self::Process>;

    /// As [`Spaces::zeros_at`].
    fn zeros_at(&self, _at: u64) {}

    /// Whether a process is made before the guest asks for it ([`crate::ahead`]). It is where making
    /// one takes the host much longer than starting the thread that makes it.
    const MAKES_AHEAD: bool = false;

    /// Starts a process like [`Host::start`], with the same rights and in the same container, that
    /// waits to be told what of `pool` is its own. There is nothing of a guest's in it. What this
    /// gives ends it when dropped.
    fn ahead(
        &self,
        _pool: &Arc<Pool>,
        _program: Option<Arc<crate::named::Running>>,
    ) -> std::io::Result<Ready<Self::Process>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The file whose page the byte `at` of `pool` is, by the handle the kernel's process has
    /// of it, and where in the file. `None` when that byte is no file's.
    fn file_at(_pool: &Pool, _at: u64) -> Option<(u32, u64)> {
        None
    }

    /// Whether the guest's processes say which pages of files and of the pool they hold
    /// ([`Process::held`]): so on a host that does not count such pages by itself.
    const TELLS_HELD: bool = false;

    /// Whether the host changes no length of a file for as long as a process is there that has it
    /// mapped. One that is told to end is there until the host has taken its memory apart.
    const HOLDS_FILES_TO_ITS_END: bool = false;

    /// The pages of `pool`, and of the files shown in it, that this process itself holds, where the
    /// guest's processes say theirs.
    fn held(_pool: &Pool) -> Vec<file::Held> {
        Vec::new()
    }

    /// Has this process give the host back what it has and does not use: what its heap keeps of
    /// the guest's processes that ended and, where the host counts them as this process's, the
    /// pages of the kernel's image file, each until it is touched again.
    fn rest(_pool: &Pool) {
        dsx_base::heap::give_back();
    }

    /// Has the host put away what this process alone has, as [`Process::put_away`] does for a guest's.
    /// [`std::io::ErrorKind::Unsupported`] on a host that has no such call.
    fn put_own_away(goes_on: &dyn Fn() -> bool) -> std::io::Result<(u64, bool)> {
        dsx_memory::peer::put_own_away(goes_on)
    }

    /// Where each piece of `pool` is that holds memory now: the parts a guest process is given
    /// one at a time ([`Process::piece_to_give`]). Empty on a host whose processes map the pool
    /// whole.
    fn pieces(_pool: &Pool) -> Vec<u64> {
        Vec::new()
    }

    /// Has the kernel's process fault when it touches the `len` bytes of `pool` from `at`
    /// (`shut`), or not any more. Only a debug build asks, to catch the kernel touching a page
    /// whose bytes are in a process.
    fn shut(_pool: &Pool, _at: u64, _len: u64, _shut: bool) -> std::io::Result<()> {
        Ok(())
    }

    /// The lowest address the host lets a program map. The guest's kernel gives a process none
    /// below it.
    fn lowest(&self) -> u64 {
        0
    }

    /// As [`Spaces::passes`].
    fn passes(&self) -> bool {
        false
    }

    /// As [`Spaces::pass_judge`].
    fn pass_judge(&self, _program: &[u64], _narrowed: &mut [u64; NARROWED_WORDS]) -> bool {
        true
    }

    /// As [`Spaces::host_pages`], for guest processes over `pool`.
    fn host_pages(&self, _pool: &Pool) -> u64 {
        0
    }

    /// As [`Spaces::host_thread_pages`]. A host that has some starts a thread's code only once
    /// it was told where they are ([`Process::place_thread_host`]).
    fn host_thread_pages(&self) -> u64 {
        0
    }

    /// As [`Spaces::host_clock`].
    fn host_clock(&self) -> u64 {
        0
    }

    /// Whether a thread's code, and the calls the host's kernel makes for it, run with no
    /// processor of the kernel's: the kernel lets the thread go after each answer
    /// ([`Channel::let_go`], [`Left::Away`]) and hears of it again when it asks. Its process
    /// rings a bell then, which the host hands to what [`Host::on_asked`] gave.
    fn runs_free(&self) -> bool {
        false
    }

    /// Whether the processes started from here on are to be ready to empty themselves for the next child
    /// ([`Reply::Empty`]): what they let go of in their own memory is overwritten then.
    fn processes_empty(&self, _ready: bool) {}

    /// What the host calls whenever a process rings its bell: a thread that was let go asked
    /// for something or said what it was asked for, or a process ended. Called once, before any
    /// process starts.
    fn on_asked(&self, _asked: Box<dyn Fn() + Send + Sync>) {}

    /// As [`Spaces::leaving`].
    fn leaving(&self) -> bool {
        false
    }

    /// As [`Spaces::on_ended`].
    fn on_ended(&self, _ended: Box<dyn Fn() + Send + Sync>) {}
}

/// A host process that waits ([`Host::ahead`]): given what [`Host::start`] is besides the pool and the
/// program, it is what that gives. An error when it is not there any more.
pub type Ready<P> = Box<dyn FnOnce(u64, u64, Begins) -> std::io::Result<P> + Send>;

/// A host process that is there before what it is for ([`crate::ahead`]).
enum There<P: Process> {
    /// It was made for that, and nothing of the guest was in it.
    Made(Ready<P>),
    /// It was the process of a child that ended, of which nothing is left in it.
    Emptied(Emptied<P>),
}

/// The process of a child that ended by itself, for the next one. It ends when this goes.
struct Emptied<P: Process> {
    /// Its only thread, which waits for the program of the next child, once it is empty.
    known: Arc<Mutex<Thread<P>>>,
    guest: Arc<P>,
    /// The queues that it may read ([`Space::reads`]).
    reads: Arc<Reads>,
    /// The next child has it.
    taken: bool,
    /// The pieces of the kernel's memory that the kernel freed and the process was not told of yet.
    freed: Vec<u64>,
    #[cfg(feature = "settle-dump")]
    spent: Arc<Mutex<crate::spent_since::SpentSince>>,
}

/// A process that goes on, with the queues that it may read, its only thread and [`Emptied::freed`].
type Goes<P> = (Arc<P>, Arc<Reads>, Arc<Mutex<Thread<P>>>, Vec<u64>);

impl<P: Process> Emptied<P> {
    /// Has the process take its changes from the queue in `queue_pages` pages of `memory` from
    /// `queue_at`, which `queue` holds: it is the next child's from then on. `None` when it is not there
    /// any more or did something else, and it ends then.
    fn goes_on(
        mut self,
        memory: &Pool,
        (queue_at, queue_pages): (u64, u64),
        queue: &Arc<QueueHeld>,
    ) -> Option<Goes<P>> {
        let at = queue_at - queue_at % VIEW;
        // It cannot read of this one in its queue.
        let piece = match self.guest.piece_to_give(memory, at) {
            Some((handle, made)) => self.guest.give_piece(at, handle, made).ok()?,
            None => 0,
        };
        // It lets go of what it had there as it takes this one, and has no other then.
        self.freed.retain(|&freed| freed != at);
        self.reads.add(queue);
        let renew = Reply::Renew {
            changes_at: queue_at,
            changes_pages: queue_pages,
            piece,
        };
        let renewed = |it: &Request| (*it == Request::Renewed).then_some(());
        locked(&self.known).ask(renew, renewed)?;
        self.taken = true;
        let freed = std::mem::take(&mut self.freed);
        Some((
            self.guest.clone(),
            self.reads.clone(),
            self.known.clone(),
            freed,
        ))
    }
}

impl<P: Process> Drop for Emptied<P> {
    fn drop(&mut self) {
        if self.taken {
            return;
        }
        #[cfg(feature = "settle-dump")]
        locked(&self.spent).ended(self.guest.host_id(), &locked(&self.known).channel.counts());
        self.guest.over();
    }
}

/// The first thread of a space's process.
enum First<P> {
    /// Of a new process: what it says first is where it runs.
    New(Arc<Channel>),
    /// Of one that was the last child's ([`Emptied`]).
    Emptied(Arc<Mutex<Thread<P>>>),
}

/// How far a thread is that was asked for a socket of its process's ([`Process::socket_said`]).
pub enum Handing {
    /// The socket is this handle of the kernel's process.
    Made(usize),
    /// The thread is to let go of its own of it ([`Reply::Apply`]) and says something once more.
    Shared,
}

/// One guest process, as the kernel's process reaches it.
///
/// A call that names a thread is made while that thread waits for the kernel's answer on the
/// channel it gets, which only the caller uses meanwhile.
pub trait Process: Send + Sync + 'static {
    /// The channel of the process's first thread.
    fn channel(&self) -> Arc<Channel>;

    /// How long each step of the process's start took, as the host names its steps.
    fn start_steps(&self) -> &str {
        ""
    }

    /// The channels of the process's threads that are there, for what they count
    /// ([`Guests::say_spent`]).
    #[cfg(feature = "settle-dump")]
    fn channels(&self) -> Vec<Arc<Channel>>;

    /// Starts another thread of the process and returns its channel. The new thread says
    /// [`Request::Start`] on it once it can run, and waits for its registers.
    fn thread(&self) -> std::io::Result<Arc<Channel>>;

    /// Whether the thread on `thread`, which ends now, is to stay and be the next one that the process begins
    /// ([`Reply::Again`]): to make one costs the host a thread, a channel and a word with the process. The
    /// kernel's side has what the thread said last. A process has at most one that waits so, whatever came
    /// of the threads that it had, and one that nobody needs for long goes by itself.
    fn waits_on(&self, thread: &Arc<Channel>) -> bool;

    /// The thread that waits since [`Process::waits_on`], for the kernel to have as its next one: its channel,
    /// and where it runs from here on. `None` when none waits.
    fn waiting(&self) -> Option<(Arc<Channel>, u32)>;

    /// The process was just given a thread. Where that is likely to go on, one more is made that waits as those of
    /// [`Process::waits_on`] do, beside whatever the kernel does: nobody waits for it but who needs it before it
    /// is there. The next thread of a program starts as every other of it, so nothing of it has to be guessed.
    fn makes_next(self: Arc<Self>);

    /// No thread waits any more, and none is made: the process is to run another program, which none of this
    /// one's threads takes part in.
    fn none_waits(&self);

    /// As [`Process::none_waits`], for the caller to tell the thread that waited, on the channel that this
    /// returns, which may not have said yet that it is there. `None` when none waited, as on a host where a
    /// thread never does ([`Process::waits_on`]).
    fn waits_no_more(&self) -> Option<Arc<Channel>> {
        None
    }

    /// Has the process apply every change queued for it, also while its threads' code runs.
    /// `false` when the process is gone, or was told to end ([`Process::is_told_to_end`]).
    fn settle(&self) -> bool;

    /// Whether the kernel is done with the process and the host was told to end it ([`Process::over`]), on a host
    /// where [`Process::settle`] waits no longer from then on. A thread of the process may still be at what it was
    /// asked for: the host stops each at its next interrupt, and takes the process's memory apart after.
    fn is_told_to_end(&self) -> bool {
        false
    }

    /// [`Process::settle`] in place of a thread's own [`Reply::Apply`]. `None` on a host where the
    /// thread does it.
    fn apply(&self) -> Option<bool> {
        None
    }

    /// As [`Process::apply`]. `still` says whether no thread of the process runs its code, and none does
    /// before this returns if so.
    fn apply_where(&self, _still: &dyn Fn() -> bool) -> Option<bool> {
        self.apply()
    }

    /// As [`Process::apply_where`], for the thread on `_thread`, which waits for the kernel and is answered
    /// next. Its side may be left to do a part that no other thread can tell from one that is done, before
    /// its code runs on.
    fn apply_for(&self, _thread: &Arc<Channel>, still: &dyn Fn() -> bool) -> Option<bool> {
        self.apply_where(still)
    }

    /// As [`Process::apply_for`], for a thread that is answered next with [`Process::answers`]. Changes that only
    /// add something, which nobody else waits for, need not be done yet as this returns: they are on their way
    /// from that call on, or from [`Process::sets_off`].
    fn apply_next(&self, thread: &Arc<Channel>, still: &dyn Fn() -> bool) -> Option<bool> {
        self.apply_for(thread, still)
    }

    /// The thread on `_thread`, whose pages of the host's are `_pages`, is to have the answer `reply`: once what
    /// [`Process::apply_next`] left is done, if it left something, and the process says so to the thread
    /// itself. Else the answer comes back, to be given now.
    fn answers(&self, _thread: &Channel, _pages: Range<u64>, reply: Reply) -> Option<Reply> {
        Some(reply)
    }

    /// The thread is not answered after all: what was left is done now, and nobody waits for it.
    fn sets_off(&self) {}

    /// Whether changes that count as applied may still be on their way.
    fn on_its_way(&self) -> bool {
        false
    }

    /// Has the process go on with another program, whose queue of changes is in `queue_pages` pages
    /// of the pool from `queue_at`, in place of its thread's [`Reply::Renew`]. Whether it does, `None`
    /// on a host where the thread does it.
    fn renew(&self, _queue_at: u64, _queue_pages: u64) -> Option<bool> {
        None
    }

    /// Whether the host has made the thread on `thread` that it was asked for, so that it says that it
    /// runs in a moment ([`Request::Start`]). On a host that rings the process's bell for that.
    fn begun(&self, _thread: &Channel) -> bool {
        false
    }

    /// Where the thread on `thread`, which says that it runs at `said`, really is: a host that made
    /// the thread itself knows ([`Process::place_thread_host`]).
    fn placed(&self, _thread: &Channel, said: u32) -> u32 {
        said
    }

    /// The registers of the thread on `thread`, which waits, whose pages of the host's are `pages`,
    /// on a host that reads them itself ([`Host::OUTSIDE`]): the thread does nothing for it, and
    /// nobody waits for one that does not answer. `None` when it says a place where they are not.
    fn frame(&self, _thread: &Channel, _pages: Range<u64>) -> Option<Frame> {
        None
    }

    /// As [`Process::frame`], the thread's extended state and the parts it has.
    fn extended(&self, _thread: &Channel, _pages: Range<u64>) -> Option<(Vec<u8>, u64)> {
        None
    }

    /// As [`Process::frame`], has the thread go on with the extended state `state`. Whether it does.
    fn set_extended(&self, _thread: &Channel, _pages: Range<u64>, _state: &[u8]) -> bool {
        false
    }

    /// How often the process went through its queue of changes, how many there were, and how long
    /// it took in nanoseconds, where it counts that ([`Bursts`](crate::spent_since::Bursts)).
    #[cfg(feature = "settle-dump")]
    fn passes(&self) -> [u64; 3] {
        [0; 3]
    }

    /// [`Process::settle`] that calls `note` with where the process's control thread is, each
    /// time a step of it waits longer than `long`.
    #[cfg(feature = "settle-dump")]
    fn settle_noting(&self, _long: std::time::Duration, _note: &dyn Fn(&str)) -> bool {
        self.settle()
    }

    /// Keeps `held` until the process has ended, so that no code runs in it any more, and drops it
    /// then: at once when it ended before. This waits for nothing.
    fn keep(&self, held: Box<dyn Send + Sync>);

    /// The host's number of the process.
    fn host_id(&self) -> u32;

    /// Ends the process, which did what no host process of a guest does: something else than it
    /// was asked for runs in it. `why` says what that was and what came. Its channels close then, as
    /// when it ends by itself. This waits for nothing.
    fn end(&self, why: &str);

    /// The guest's kernel has nobody run the process's code any more ([`Spaces::stop`]): it is stopped
    /// for good, with its memory there to be read and written from outside ([`Process::own_read`]) until
    /// it is let go of. The changes that are queued come first. It is asked for nothing after that, as
    /// one that is gone, and this does not wait until it has stopped ([`Process::stands`]).
    fn halt(&self) {}

    /// Whether [`Process::halt`] was called.
    fn halted(&self) -> bool {
        false
    }

    /// Whether the process has stopped since: none of its code runs. The news is what
    /// [`Host::on_asked`] gave.
    fn stands(&self) -> bool {
        false
    }

    /// Whether so many threads that were told to end are still there that the process is to get no new one.
    /// The news that it may is what [`Host::on_asked`] gave.
    fn crowded(&self) -> bool {
        false
    }

    /// A change of the process's memory comes in a moment ([`Process::apply`]). Where a thread of the
    /// process makes it that sleeps meanwhile, it wakes now. This waits for nothing.
    fn changes_soon(&self) {}

    /// Has the process finish what its threads do of the kernel's work, and then end by itself
    /// ([`crate::ending`]). This waits for nothing: the process's end is heard of as any other. A
    /// host in whose guest processes the kernel's code never runs ends the process.
    fn leave(&self);

    /// What the process is with, in words, for a report of one that does not answer. It waits for
    /// nothing.
    fn doing(&self) -> String {
        String::new()
    }

    /// What is known of the page that the kernel has at byte `at` of its memory and the guest at `guest`, in
    /// words: for a report of one that has not what the guest wrote. It waits for whoever changes the
    /// process's memory.
    #[cfg(feature = "settle-dump")]
    fn page_said(&self, _guest: u64, _at: u64) -> String {
        String::new()
    }

    /// Ends the process, whose address space the kernel closed. Once this returns, none of its
    /// code reads or writes its queue of changes, whose pages the kernel uses for something else.
    fn over(&self);

    /// Ends the process and returns once it has ended, so that none of its threads runs any more: the kernel's
    /// process goes on with what one of them was at, on that thread's own kernel stack.
    fn end_now(&self);

    /// Has the process look for what its thread of the host's number `thread` was at, when something of
    /// the host's ends that ([`crate::ending`]). The thread enters the kernel's code. What this returns goes
    /// before the thread is told to end. `None` when there is no such thread, and on a host in whose
    /// guest processes the kernel's code never runs.
    fn on_thread_end(&self, thread: u32) -> Option<Box<dyn Send + Sync>>;

    /// Asks the thread that said `place` in its [`Request::Start`] to leave its code. Its
    /// request is the news that it did.
    fn stop(&self, place: u32);

    /// Gives the process what `level` stands for on the host. Called when it changes.
    fn give_level(&self, level: Level) -> std::io::Result<()>;

    /// The kernel's process has `level` now. A host where threads of the process act for it gives them
    /// that one, not the process's.
    fn kernel_has(&self, _level: Level) -> std::io::Result<()> {
        Ok(())
    }

    /// Reads the bytes of the process's own memory that stand for those from byte `at` of the
    /// pool into `into`, inside one page. `guest` is where the kernel last mapped the page in
    /// the process, 0 when it did not say: a host whose processes hold their own pages at their
    /// guest addresses (Linux) finds the page there when it is not on its shelf.
    fn own_read(&self, at: u64, guest: u64, into: &mut [u8]) -> std::io::Result<()>;

    /// As [`Process::own_read`], writing `bytes` there.
    fn own_write(&self, at: u64, guest: u64, bytes: &[u8]) -> std::io::Result<()>;

    /// As [`Process::own_read`] for bytes of many pages, on a host that knows where each of a process's
    /// pages is though they move ([`Host::OWN_MOVES`]). How many bytes were read, from the first on: 0
    /// has the kernel's process read one page at a time.
    fn own_read_run(&self, _at: u64, _into: &mut [u8]) -> usize {
        0
    }

    /// As [`Process::own_read_run`], writing `bytes` there.
    fn own_write_run(&self, _at: u64, _bytes: &[u8]) -> usize {
        0
    }

    /// Has the process's own page that stands for byte `at` of the pool be there, with what is in
    /// it. An error when the host has no memory for it. On a host that refuses none there is
    /// nothing to do.
    fn own_have(&self, _at: u64) -> std::io::Result<()> {
        Ok(())
    }

    /// Reads the process's memory at `address`, where it has a device's, into `into`.
    fn device_read(&self, _address: u64, _into: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// As [`Process::device_read`], writing `bytes` there.
    fn device_write(&self, _address: u64, _bytes: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Gives the process the file that the kernel's process has as `file`
    /// ([`Host::file_at`]), and returns what the process calls it in a change.
    /// [`std::io::ErrorKind::WouldBlock`] when it has not taken what it was given before: it does
    /// as it applies the queued changes.
    ///
    /// The process may write to the file by it only when `write` says so, on a host whose files say
    /// that ([`Process::files_say_who_writes`]).
    fn give_file(&self, file: u32, write: bool) -> std::io::Result<u32>;

    /// Whether a file that the process both reads and writes is given to it twice, once for each:
    /// the first then writes nothing. Elsewhere it is given once.
    fn files_say_who_writes(&self) -> bool {
        false
    }

    /// How often the process was sent something with [`Process::give_file`] or
    /// [`Process::take_file`], on a host where it takes these itself.
    fn files_sent(&self) -> u64 {
        0
    }

    /// Takes back what [`Process::give_file`] gave. The process applied the changes that
    /// detach the last page of the file.
    fn take_file(&self, _file: u32) {}

    /// The pages that the process holds of files, by its own names for them, and of the pool, on a
    /// host where the processes say them ([`Host::TELLS_HELD`]). An error when the process is gone.
    fn held(&self) -> std::io::Result<Vec<file::Held>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Has the process hold no page of the files it only reads, until it touches it again, on a
    /// host that counts such a page as memory in use ([`Host::TELLS_HELD`]). Returns once it is
    /// through with them, or gone.
    fn rest_files(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Has the process hold no page of the kernel's memory until it touches it again, on a host that has
    /// the memory of a freed page back only once nobody holds it. The process keeps every piece it
    /// was given, and does not run for this. One that did not run since the last time holds none.
    ///
    /// Says how many pieces the host was asked for.
    fn rest_pieces(&self) -> usize {
        0
    }

    /// How much the process has worked, as the host counts it: the same number twice says that it did not run
    /// between. `None` when the host does not say.
    fn worked(&self) -> Option<u64> {
        None
    }

    /// Has the host put away all the memory that the process alone has, for as long as `goes_on` says so.
    /// The pages keep what is in them, and one is there again as the process touches it. The process does
    /// not run for this, and one that did not run since all of its memory went is left alone.
    ///
    /// Returns how many bytes went, and whether it came to the end.
    /// [`std::io::ErrorKind::Unsupported`] on a host that lets no ordinary program ask for this for another
    /// process.
    fn put_away(&self, _goes_on: &dyn Fn() -> bool) -> std::io::Result<(u64, bool)> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Whether the process has the piece of `pool` at `piece` as it is now.
    fn holds_piece(&self, _pool: &Pool, _piece: u64) -> bool {
        true
    }

    /// The piece of `pool` at `piece`, as the process is to be given it before a change that
    /// reaches it: its handle in the kernel's process and its number. `None` when the process
    /// has it, or when the host's processes are given pages of the pool's file and no piece.
    fn piece_to_give(&self, _pool: &Pool, _piece: u64) -> Option<(usize, u64)> {
        None
    }

    /// Gives the process the piece at `piece` that [`Process::piece_to_give`] named, and
    /// returns what the process calls it in the [`Change::Give`] that carries it. Fails with
    /// [`std::io::ErrorKind::WouldBlock`] when the process has to apply its changes first.
    fn give_piece(&self, _piece: u64, _handle: usize, _made: u64) -> std::io::Result<u64> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Whether the process has a piece at `piece`, whichever it is.
    fn has_any_piece(&self, _piece: u64) -> bool {
        false
    }

    /// Forgets the piece at `piece`, whatever it was: the process lets go of it.
    fn piece_taken(&self, _piece: u64) {}

    /// Keeps that the change numbered `number` of the process's queue reaches the piece at
    /// `piece`, which the process has or is given in a change before.
    fn piece_named(&self, _piece: u64, _number: u64) {}

    /// Forgets the piece at `piece`, which the process says it had no page of when it had applied
    /// `applied` changes, and says whether it did: the process is then to let go of it. Not when a
    /// later change names the piece ([`Process::piece_named`]), nor when the process has none
    /// there: what the process says may be anything.
    fn piece_idle(&self, _piece: u64, _applied: u64) -> bool {
        false
    }

    /// Keeps the piece at `piece` with the process, whatever it says of it, until
    /// [`Process::piece_released`] was called as often: it reads or writes there without a page of
    /// it mapped.
    fn piece_held(&self, _piece: u64) {}

    /// Undoes one [`Process::piece_held`]. `true` when the process said meanwhile that it is done
    /// with the piece, which is forgotten: the process is then to let go of it.
    fn piece_released(&self, _piece: u64) -> bool {
        false
    }

    /// Keeps the piece at `piece` with the process, whatever it says of it and whatever program it
    /// goes on with, until the piece goes: the kernel's code in its compartment uses it.
    fn piece_kept(&self, _piece: u64) {}

    /// Gives the process the piece at `piece` of `pool` that nobody asked for, where there is one, and
    /// returns what [`Process::give_piece`] does. `None` where there is none, or it cannot be given, and
    /// for a part of what the process is given as a whole.
    fn give_beside(&self, _pool: &Pool, _piece: u64) -> Option<u64> {
        None
    }

    /// Forgets the piece at `piece` if it is the one numbered `made`, and says whether it was:
    /// the process is then to let go of it.
    fn piece_gone(&self, _piece: u64, _made: u64) -> bool {
        false
    }

    /// Takes the piece at `piece` out of the process from outside, whatever its threads do, and says
    /// whether it was there. Once this returned `true` nothing of the process reaches it, the kernel's
    /// code in its compartment neither. The process still has to be told ([`Change::Take`]), and need
    /// not be soon. `None` where only the process itself can let go of a piece.
    fn piece_shut(&self, _piece: u64) -> Option<bool> {
        None
    }

    /// Has the process apply what is queued for it as soon as it can, also when all its threads
    /// wait, and returns at once. `false` on a host where a process does so only as a thread of it
    /// goes on or the kernel waits for it ([`Process::settle`]).
    fn let_go(&self) -> bool {
        false
    }

    /// Where each piece of the pool is that the process was given.
    fn given(&self) -> Vec<u64> {
        Vec::new()
    }

    /// Has what works for the kernel in the process make a socket at once, on a host that has such
    /// ([`Host::OUTSIDE`]), whatever the process's threads do: a handle of the kernel's process to it.
    fn makes_socket(&self, _kind: Socket) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The thread at `place` is about to be asked for a socket of the process's
    /// ([`Reply::Socket`]). What it says to that goes to [`Process::socket_said`].
    fn asks_socket(&self, _place: u32) {}

    /// The thread at `place` `said` this to the last thing it was asked for its socket, or `None`
    /// when it is gone. A process that says anything else than what there is to say is ended. This
    /// waits for nothing.
    fn socket_said(&self, _place: u32, _said: Option<Request>) -> std::io::Result<Handing> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// What to do once the thread at `place`, which was asked for a socket that the kernel wants no
    /// more, says something or is gone: it is given what it said. It does not hold the process.
    fn forgets_socket(&self, _place: u32) -> Box<dyn FnOnce(Option<Request>) + Send> {
        Box::new(|_| {})
    }

    /// Has the process make a socket on its control channel, whatever its threads do, and gives
    /// `done` a handle of the kernel's process to it once it did ([`Spaces::sockets`]). This waits
    /// for neither, and what waits does not keep the process.
    fn make_socket(&self, _kind: Socket, done: Done) {
        done(Err(std::io::ErrorKind::Unsupported.into()));
    }

    /// Whether the process may still be asked for something. `false` once it is known to be gone.
    fn is_there(&self) -> bool {
        true
    }

    /// Has names answered as the process's, and returns the kernel's end of the pipe they go over
    /// ([`Spaces::names`]).
    fn names(&self, _datagrams: bool) -> std::io::Result<PipeEnd> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Has the way found for a request to a proxy, as the process's, and returns the kernel's end of the
    /// pipe it goes over, and what has the socket found be the kernel's ([`Spaces::proxy`]).
    fn proxy(self: Arc<Self>) -> std::io::Result<(PipeEnd, Fetch)> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The host's pages of the process are at `address` from now on: the process goes on with
    /// a program whose map has them elsewhere ([`Spaces::place_host`]).
    fn place_host(&self, _address: u64) {}

    /// The host's pages of the thread on `thread` are at `address` ([`Spaces::place_thread_host`]).
    /// A thread that did not run yet starts then, and says [`Request::Start`].
    fn place_thread_host(&self, _thread: &Arc<Channel>, _address: u64) {}

    /// As [`Spaces::pass_file`], for the thread on `thread`.
    fn pass_file(&self, _thread: &Channel, _fd: u64, _file: &std::fs::File, _rights: u8) -> i64 {
        NOT_SUPPORTED
    }

    /// As [`Spaces::map_file`], for the thread on `thread`.
    fn map_file(
        &self,
        _thread: &Channel,
        _address: u64,
        _length: u64,
        _file: &std::fs::File,
        _offset: u64,
        _access: u64,
    ) -> i64 {
        NOT_SUPPORTED
    }

    /// As [`Spaces::give_file`], for the thread on `thread`.
    fn hold_file(&self, _thread: &Channel, _file: &std::fs::File) -> i64 {
        NOT_SUPPORTED
    }

    /// As [`Spaces::drop_own`], for the thread on `thread`.
    fn drop_own(&self, _thread: &Channel, _own: u64) {}

    /// As [`Spaces::fetch_file`]: the process's descriptor `fd`, as a file of the kernel's
    /// process.
    fn fetch_file(&self, _fd: u64) -> std::io::Result<std::fs::File> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// As [`Spaces::pass_rights`].
    fn pass_rights(&self, _fd: u64, _rights: u8) {}

    /// As [`Spaces::pass_close`], for the thread on `thread`.
    fn pass_close(&self, _thread: &Channel, _fd: u64) {}

    /// As [`Spaces::pass_command`].
    fn pass_command(&self, _fd: u64, _command: u32) -> bool {
        false
    }

    /// Gives the thread at `place` the debug registers `words` from the kernel's process itself,
    /// and says whether it has them. `None` on a host where the thread takes them
    /// ([`Reply::SetDebug`], [`Reply::SetDebugPairs`]).
    fn set_debug(&self, _place: u32, _words: &[u64; DEBUG_WORDS]) -> Option<bool> {
        None
    }

    /// The breakpoint a thread with the registers `frame` and the debug registers `words` stands
    /// at, where the process would run that instruction without meeting it.
    fn stands_at(&self, _words: &[u64; DEBUG_WORDS], _frame: &Frame) -> Option<Request> {
        None
    }

    /// What the kernel hears of `request`, which the thread at `place` made while it had the debug
    /// registers `words`: a breakpoint it met, with what the thread itself could not say of it.
    fn met(&self, _place: u32, _words: &[u64; DEBUG_WORDS], request: Request) -> Request {
        request
    }

    /// The thread on `thread`, whose pages of the host's are at `host_at` if it was told so,
    /// was told it ended ([`Reply::End`]). Nobody waits for it: the addresses are the kernel's again
    /// once [`Process::free_run`] says them.
    fn thread_ended(&self, _thread: &Arc<Channel>, _host_at: Option<u64>) {}

    /// Where a thread that ended had its pages of the host's, once it is off them and the process has
    /// nothing there any more. Each is said once.
    fn free_run(&self) -> Option<u64> {
        None
    }

    /// As [`Spaces::clock`], of this process.
    fn clock(&self) -> u64 {
        0
    }

    /// The nanoseconds the thread at `place` ran since it began, as the host counts them: it may be
    /// late by one of the host's ticks, and is never more than the thread ran. `None` when the
    /// thread is gone, and on a host that lets no thread go.
    fn thread_clock(&self, _place: u32) -> Option<u64> {
        None
    }

    /// Has `rings` run once this process ran for `at` nanoseconds ([`Process::clock`]), for `owner`
    /// ([`Spaces::alarm`]). It may run at once, and on another thread.
    fn alarm(
        &self,
        _owner: u64,
        _at: u64,
        _rings: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The process went on with another program ([`Reply::Renew`]): what it was given for the
    /// old one goes. Called before its thread runs on.
    fn renewed(&self) {}

    /// The process let go of all that was its last program's ([`Reply::Empty`]), and of the pieces of the
    /// kernel's memory at `went`, or without that of every piece. Those that it still has are for the
    /// kernel's code.
    fn emptied(&self, _went: Option<&[u64]>) {}

    /// Forgets the pieces that the process has and that are not the ones of `pool` any more, and returns
    /// where they are: the process is then to let go of them. For one that emptied itself, which heard of
    /// none that the kernel freed since. A host whose processes are given no pieces has none.
    fn drop_old_pieces(&self, _pool: &Pool) -> Vec<u64> {
        Vec::new()
    }
}

/// How a thread touched an address: it wrote, it ran code there, or it read.
fn touch(write: bool, execute: bool) -> Access {
    Access {
        read: !write && !execute,
        write,
        execute,
    }
}

/// Why a thread left its code, as the kernel hears it, from the thread's `request`. It writes
/// what the kernel reads of a call into `registers`, and what the thread is owed for its next
/// run into `owed`.
fn left(request: Option<&Request>, registers: &mut Registers, owed: &mut Owed) -> Left {
    match request {
        Some(Request::Syscall(call)) => {
            registers::take_call(call, registers);
            *owed = Owed::Result;
            Left::Syscall
        }
        // The host's kernel broke off a call it made for the thread. The registers stand after
        // the call's instruction with all of its arguments, and what the kernel answers with is the
        // result, as for a call.
        Some(Request::Broke {
            call,
            result,
            until,
        }) => {
            // The call comes after its result: ARM64 has the first argument in the result's
            // register, and the kernel keeps it for a call that is made again before it puts the
            // result there.
            registers[registers::RESULT] = *result;
            registers::take_call(call, registers);
            *owed = Owed::Result;
            Left::Broken {
                number: call.number,
                result: *result,
                until: *until,
            }
        }
        Some(Request::Memory {
            address,
            write,
            execute,
        }) => Left::Memory {
            address: *address,
            access: touch(*write, *execute),
        },
        Some(Request::Refused {
            address,
            write,
            execute,
        }) => Left::Refused {
            address: *address,
            access: touch(*write, *execute),
        },
        // An interrupt took it out, or one did a while ago and the thread had already
        // left for something else: the kernel looks at what waits and runs it again.
        Some(Request::Stopped) => Left::Interrupt,
        // The registers of the program's code are the kernel's already.
        Some(Request::Outside) => Left::Inside,
        // The processor's own exception, as its kind of processor tells it.
        Some(request) => registers::exception(request).unwrap_or(Left::Gone),
        None => Left::Gone,
    }
}

/// The runs of pages as a space is to have them ([`Guests::placed`]), and those of them that
/// were new to the kernel.
type Placed = (Vec<(u64, u64, bool)>, Vec<u64>);

/// Where a thread that started runs, from its first request.
fn started(request: &Request) -> Option<u32> {
    match request {
        Request::Start { place } => Some(*place),
        _ => None,
    }
}

/// What a call that a thread made on the host returned.
fn done(request: &Request) -> Option<u64> {
    match request {
        Request::Done(result) => Some(*result),
        _ => None,
    }
}

/// What `lock` guards, when nobody holds it: whoever a report is of may hold any lock.
fn tried<T>(lock: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match lock.try_lock() {
        Ok(held) => Some(held),
        Err(TryLockError::Poisoned(held)) => Some(held.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// How many pages are read or written in one step where a process's pages move ([`Guests::moving_run`]).
const RUN_PAGES: usize = 16;

/// What a thread that waits for the kernel's answer is owed.
enum Owed {
    /// Its registers: it has none yet, or left for something that is not a call.
    Nothing,
    /// The result of the system call it left for.
    Result,
    /// An answer the kernel gave and the thread has not had, because an interrupt waited
    /// when it was to run: exactly this frame, or this result of its call.
    Frame(Box<Frame>),
    Returned(u64),
}

struct Space<H: Host> {
    memory: Arc<Pool>,
    queue_at: u64,
    queue_pages: u64,
    /// The process's queue of changes, once the process exists.
    queue: Option<Changes>,
    /// What says when the queue's pages are the kernel's again ([`Spaces::close`]).
    queue_held: Arc<QueueHeld>,
    /// The queues of the process, with the process.
    reads: Option<Arc<Reads>>,
    /// The changes that found the queue full or the process not there yet, oldest first.
    /// They go into the queue, in order, before a thread of the process runs. A page of a file
    /// is here as the page of the kernel's that it is ([`Space::for_process`]).
    late: VecDeque<Change>,
    guest: Option<Arc<H::Process>>,
    /// The process goes on with another program now ([`Spaces::pass`]), and takes no change of
    /// this space any more. Whoever holds `gate` sets it back.
    passing: bool,
    /// Held while `passing`. Taken before the space.
    gate: Arc<Mutex<()>>,
    /// The files whose pages the process may have: the handle here, and the process's own.
    files: BTreeMap<(u32, bool), u32>,
    /// Those that the kernel forgot, which the process has until it applied what is queued: the same two
    /// handles. They go with the process wherever it goes ([`Guests::forget_file`]).
    going: Vec<(u32, u32)>,
    /// The first late change waits for the process to take the files it was given before
    /// ([`Process::give_file`]).
    files_full: bool,
    /// How many changes the queue had when the last one that gives back pages of the process's
    /// own went into it ([`Space::own_reachable`]).
    last_drop: Option<u64>,
    /// The same for the last one that copies a page of the process's own ([`Space::copies_own`]).
    last_copy: Option<u64>,
    /// While the space has no process yet: the pages of its own that the kernel put in its
    /// memory for it, each where the space has it and where the kernel does. They go into the
    /// process's memory when it starts ([`Guests::adopt`]).
    early: Vec<(u64, u64)>,
    /// While the space has no process yet: pages the kernel copied for it alone, to be mapped
    /// there, which are its own as the pages of `early` are.
    copied: BTreeSet<u64>,
    /// Pages the kernel copied that the process may not have taken out of the kernel's memory yet
    /// ([`Guests::copy_into`]). Until it has, the kernel has nothing else there.
    copying: BTreeSet<u64>,
    /// Where the host's own pages of the process are ([`Spaces::place_host`]).
    host_at: Option<u64>,
    /// A thread of the process was left before it said what it was asked for, and may still use its
    /// pages of the host's ([`Aways::end`]): the process goes on with no other program.
    keeps_thread: bool,
    /// The thread that brought the process this program ([`Spaces::pass`]), once the kernel closed
    /// it as the old program's: the new one's first thread ([`Spaces::thread_open`]).
    renewed: Option<Arc<Mutex<Thread<H::Process>>>>,
    /// The program of the host's that the process is a run of, when it has one of its own.
    runs_from: Option<Arc<crate::named::Running>>,
    /// Something asks the process for something that may outlive the program in it: it answers whoever wants
    /// sockets of its. It is no other child's then ([`Spaces::leaves`]). Its threads do not count: it waits
    /// for each to be over before it says that it is empty.
    outlived: bool,
    /// The kernel said that its program ended by itself, and the process is to be the next child's: by
    /// this number ([`Ahead::keeps`]).
    leaves: Option<u64>,
    /// What the process is to the user of the guest ([`Spaces::state`]).
    state: State,
    /// What the host was last asked to give the process, if that is known.
    level: Option<Level>,
    /// What the process begins registered with ([`Spaces::register_barriers`]).
    barriers: u64,
    /// The host's own pages of the process and of each of its threads, by where each run begins
    /// and ends. The kernel's tables have nothing there, and what it takes away from the ranges
    /// around them stays away from them ([`Space::unmap`]).
    kept: BTreeMap<u64, u64>,
    /// Where the process has files mapped that the kernel's tables know nothing of
    /// ([`Spaces::map_file`]), as `kept` has the host's own pages. None overlaps another.
    devices: BTreeMap<u64, u64>,
    /// Whether a driver of the host's may hold the pages of the kernel's memory that the process
    /// has ([`Spaces::device_holds`]).
    held: bool,
    /// Where every process keeps its own pages, on a host whose processes keep them side by side
    /// ([`Host::OWN_SLOTS`]).
    places: Option<Arc<Mutex<Places>>>,
    /// The kernel's code runs in the process's compartment too, and queues changes itself
    /// ([`Space::in_turn`]).
    inside: bool,
}

struct Thread<P> {
    guest: Arc<P>,
    channel: Arc<Channel>,
    /// Its process starts with it. How long that takes is the host's, and no word of the process's.
    begins: bool,
    /// Where in its process the thread runs, from its [`Request::Start`]: `None` until it said
    /// it, on a host that starts a thread's code once it has its pages of the host's.
    place: Option<u32>,
    /// Where the host's own pages of the thread are ([`Spaces::place_thread_host`]).
    host_at: Option<u64>,
    owed: Owed,
    /// The debug registers the thread has, when any is on.
    debug: Option<Box<[u64; DEBUG_WORDS]>>,
    /// The calls that it is to send to the kernel too, which it has not been told yet.
    narrow: Option<Box<Narrow>>,
    /// Whether the host's kernel is to take tagged addresses in its calls, which it was not told yet
    /// ([`Spaces::pass_tagged`]).
    tagged: Option<bool>,
    /// What it was told and has not said yet that it did ([`Guests::tell`]).
    telling: Option<Telling>,
    /// The pages the kernel copied for it that its process takes out of the kernel's memory with what
    /// is mapped next, before the thread runs on ([`Guests::own_copy`]).
    copies: Vec<u64>,
    /// The socket that the thread was let go to make ([`Spaces::make_several`]).
    making: Option<Socket>,
    /// Those it made for the call it is in, in that order.
    made: Vec<Made>,
    /// It is as a new thread since its process went on with another program, and ran nothing yet.
    renewed: bool,
    /// The host's number of the thread, as it says it, once its calls enter the kernel's code in its
    /// compartment ([`Spaces::enters`]).
    inside: Option<u32>,
    /// What tells the process of the thread's end, from then on ([`Process::on_thread_end`]).
    end: Option<Box<dyn Send + Sync>>,
    /// Where the kernel's `struct hosted_door` of the thread is, from then on.
    door: u64,
    /// The host's number of the thread, once a program that it ran had a way into the kernel's code: the
    /// next one has it for certain.
    had_way: Option<u32>,
    /// What the thread is told only with its first registers ([`Reply::Begin`]).
    first: RefCell<Option<FirstTold>>,
}

/// What a thread is owed that begins to run a program on a thread of the host's that ran another
/// ([`Thread::had_way`]): each would cost two threads woken by itself.
struct FirstTold {
    /// [`Reply::Enter`].
    door: spaces::Entrance,
    /// The extended state that it begins with. Empty for one that begins with none.
    state: Vec<u8>,
}

/// What a thread does before its code runs on, and says once it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Telling {
    /// It begins.
    Start,
    Narrow,
    Tagged,
}

/// What a thread sends to the kernel from now on ([`Spaces::pass_narrow`]).
#[derive(Clone, Copy)]
struct Narrow {
    calls: [u64; NARROWED_WORDS],
    all: bool,
    monotonic: bool,
}

impl Narrow {
    /// These as well.
    fn add(&mut self, more: &Self) {
        for (calls, more) in self.calls.iter_mut().zip(more.calls) {
            *calls |= more;
        }
        self.all |= more.all;
        self.monotonic |= more.monotonic;
    }
}

/// A socket, for the kernel to take. One that it does not take is closed.
struct Made {
    kind: Socket,
    handle: usize,
}

impl Made {
    fn take(self) -> usize {
        std::mem::ManuallyDrop::new(self).handle
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        dsx_kernel::links::give_up(self.handle, self.kind.echoes);
    }
}

impl<P: Process> Thread<P> {
    /// What the thread left its code for. Of a breakpoint it met, all the host knows.
    fn met(&self, request: Request) -> Request {
        match (&self.debug, self.place) {
            (Some(words), Some(place)) => self.guest.met(place, words, request),
            _ => request,
        }
    }

    /// Whether the thread, whose code in its compartment the kernel's is, waits for the lock of its
    /// queue or has it ([`Space::in_turn`]). Nothing that needs its space is done for it then.
    fn has_turn(&self) -> bool {
        self.door_word(spaces::Entrance::TURN)
            .is_some_and(|it| it != 0)
    }

    /// The 32-bit word at byte `at` of the kernel's `struct hosted_door` of the thread. `None` for one
    /// whose calls do not enter the kernel's code.
    fn door_word(&self, at: u64) -> Option<u32> {
        let word = (self.door + at) as *const std::sync::atomic::AtomicU32;
        // SAFETY: the kernel gave the address of memory of its own, which is there as long as the
        // thread is, for the thread whose calls enter its code.
        (self.inside.is_some()).then(|| unsafe { (*word).load(Ordering::Acquire) })
    }

    /// What the thread left of the kernel's work, once its process is gone and nothing it asked is to be
    /// had: that the kernel's process goes on with it, where the process still said where. This ends the
    /// kernel's process when nobody can.
    fn left_behind(&self) -> Option<Request> {
        let left = Work::left(self.door_word(spaces::Entrance::STATE));
        if left != Work::None {
            // It has ended already, unless it closed its channel by itself, as no guest process does.
            self.guest.end_now();
        }
        match left {
            Work::None => None,
            Work::HandedOver => Some(Request::Outside),
            Work::Cut => ending::cut(self.guest.host_id()),
        }
    }

    /// What the thread, which was let go, asked. `None` when it is gone. A process that takes back
    /// what a thread of it said is ended: nobody waits for it to say it again.
    fn said(&self) -> Option<Request> {
        let said = self.channel.next_asked();
        if said.is_none() && !self.channel.closed() && !self.guest.halted() {
            self.guest.end("a thread took back what it said");
        }
        said
    }

    /// Has the thread run on with `reply`, and says why it left its code, as [`left`] tells it, from its
    /// next request. A request that no code makes ends the process.
    ///
    /// When the kernel's code runs for it in its compartment and reaches for a piece of the kernel's
    /// memory, `piece` has the process be given it, or says that it is not to go on there.
    ///
    /// Until it asks, it may hold what the kernel's other processors wait for, as `processor`.
    fn runs(
        &mut self,
        processor: usize,
        mut reply: Reply,
        registers: &mut Registers,
        mut piece: impl FnMut(&Self, u64) -> bool,
    ) -> Left {
        loop {
            let waits = noted(self.guest.host_id(), Wait::Code);
            if let Some(thread) = self.inside {
                lock_wait::inside(processor, self.guest.host_id(), thread);
            }
            // The thread may come to sleep in the processor's place, and whatever wakes that is heard here then.
            let ring = (self.inside).and_then(|_| dsx_kernel::start::ring_of(processor));
            let request = match ring {
                Some(ring) => self.channel.reply_and_next_beside(reply, ring),
                None => self.channel.reply_and_next(reply),
            };
            // Before the kernel's code goes on as this processor, and has another thread sleep in its place.
            if let Some(waits) = ring.and_then(|_| self.channel.leaves_beside()) {
                let channel = Arc::downgrade(&self.channel);
                let still = move || (channel.upgrade()).is_some_and(|it| it.waits_beside(waits));
                dsx_kernel::start::leaves_near(processor, Box::new(still));
            }
            if self.inside.is_some() {
                lock_wait::outside(processor);
            }
            drop(waits);
            reply = match request {
                Some(Request::Piece { from }) if piece(self, from) => Reply::Resume,
                Some(Request::Piece { .. }) => Reply::GoOutside,
                request => {
                    let request = request
                        .or_else(|| self.left_behind())
                        .map(|request| self.met(request));
                    return self.left_with(request, registers);
                }
            };
        }
    }

    /// As [`Thread::runs`], of a thread that was let go and asked: nothing is waited for.
    fn came_back_away(&mut self, registers: &mut Registers) -> Left {
        let request = self.said().map(|request| self.met(request));
        self.left_with(request, registers)
    }

    fn left_with(&mut self, request: Option<Request>, registers: &mut Registers) -> Left {
        let why = left(request.as_ref(), registers, &mut self.owed);
        if let (Left::Gone, Some(said)) = (&why, &request) {
            let said = said.told();
            (self.guest).end(&format!("a thread left its code, and said {said}"));
        }
        why
    }

    /// What the thread says to `reply`, by `take`, which knows every answer there is to it. `None`
    /// when the thread is gone. One that says something else runs what is no host process of a
    /// guest any more, which ends it.
    fn ask<T>(&self, reply: Reply, take: impl FnOnce(&Request) -> Option<T>) -> Option<T> {
        self.first_apart()?;
        self.ask_now(reply, take)
    }

    /// Tells the thread now what it was to be told with its first registers, if there is any:
    /// something else is asked of it before. `None` when it is gone, or ended for what it said.
    fn first_apart(&self) -> Option<()> {
        let Some(FirstTold { door, state }) = self.first.take() else {
            return Some(());
        };
        let spaces::Entrance { stack, door, enter } = door;
        let entered = self.ask_now(Reply::Enter { stack, door, enter }, done)?;
        if let Some(why) = no_way::says(entered) {
            (self.guest).end(&format!(
                "a thread has no way into the kernel any more: {why}"
            ));
            return None;
        }
        if state.is_empty() {
            return Some(());
        }
        self.sets_state(&state).then_some(()).or_else(|| {
            (self.guest).end("a thread did not take its maker's extended state");
            None
        })
    }

    /// [`Reply::SetState`] with `state`: whether the thread took it.
    fn sets_state(&self, state: &[u8]) -> bool {
        let len = state.len() as u64;
        let taken = self.channel.leave_state(state).then(|| {
            self.ask_now(Reply::SetState { len }, |it| match it {
                Request::ExtendedSet { taken } => Some(*taken),
                _ => None,
            })
        });
        taken.flatten() == Some(true)
    }

    /// As [`Thread::ask`], of a thread that is owed nothing before.
    fn ask_now<T>(&self, reply: Reply, take: impl FnOnce(&Request) -> Option<T>) -> Option<T> {
        let asked = reply.name();
        let waits = noted(self.guest.host_id(), wait_of(&reply));
        let said = self.channel.reply_and_next(reply);
        drop(waits);
        self.taken(asked, said?, take)
    }

    /// As [`Thread::ask`], when the thread was told `asked` already, to do what `wait` says.
    fn answer<T>(
        &self,
        wait: Wait,
        asked: &str,
        take: impl FnOnce(&Request) -> Option<T>,
    ) -> Option<T> {
        let waits = noted(self.guest.host_id(), wait);
        let said = self.channel.next();
        drop(waits);
        self.taken(asked, said?, take)
    }

    /// Where the thread runs, which is the first that it says.
    fn starts(&self) -> Option<u32> {
        if self.begins {
            return self.taken("to start", self.channel.next()?, started);
        }
        self.answer(Wait::Thread, "to start", started)
    }

    /// As [`Thread::ask`], when the thread was told `asked` already and `said` its answer.
    fn taken<T>(
        &self,
        asked: &str,
        said: Request,
        take: impl FnOnce(&Request) -> Option<T>,
    ) -> Option<T> {
        let taken = take(&said);
        if taken.is_none() {
            let said = said.told();
            (self.guest).end(&format!("a thread was told {asked}, and said {said}"));
        }
        taken
    }

    /// Has the thread, which waits in the kernel, have its process apply what is queued.
    fn apply(&self) -> bool {
        self.apply_where(&|| false)
    }

    /// As [`Thread::apply`], with whether no other thread of the process runs
    /// ([`Process::apply_where`]).
    fn apply_where(&self, still: &dyn Fn() -> bool) -> bool {
        if let Some(applied) = self.guest.apply_for(&self.channel, still) {
            return applied;
        }
        self.ask(Reply::Apply, |it| (*it == Request::Applied).then_some(()))
            .is_some()
    }

    /// As [`Thread::apply_where`], for a thread that is answered next ([`Process::apply_next`]).
    fn apply_next(&self, still: &dyn Fn() -> bool) -> bool {
        match self.guest.apply_next(&self.channel, still) {
            Some(applied) => applied,
            None => self.apply_where(still),
        }
    }

    /// What of `reply` the kernel's side is to say itself ([`Process::answers`]). `pages` is how many pages of
    /// the host's a thread has.
    fn answers(&self, pages: u64, reply: Reply) -> Option<Reply> {
        match self.host_run(pages) {
            Some(its) => self.guest.answers(&self.channel, its, reply),
            None => Some(reply),
        }
    }

    /// The thread is to send these calls to the kernel as well, from before its code runs on.
    fn narrows(&mut self, more: Narrow) {
        match &mut self.narrow {
            Some(narrow) => narrow.add(&more),
            None => self.narrow = Some(Box::new(more)),
        }
    }

    /// What the thread, which waits in the kernel, is to be told next before its code runs on.
    fn tells_next(&mut self) -> Option<(Telling, Reply)> {
        if let Some(it) = self.narrow.take() {
            let reply = Reply::Narrow {
                calls: it.calls,
                all: it.all,
                monotonic: it.monotonic,
            };
            return Some((Telling::Narrow, reply));
        }
        let call = self.tagged.take().and_then(registers::tagged_call)?;
        Some((Telling::Tagged, Reply::Host(call)))
    }

    /// Whether the thread did what it was told, by its `request`. One that says something else has its
    /// process ended: without its narrowing it would make calls that its guest's filter refuses.
    fn did(&mut self, request: Option<Request>) -> bool {
        static UNTAGGED: std::sync::Once = std::sync::Once::new();
        let telling = self.telling.take();
        match (telling, request) {
            (Some(Telling::Start), Some(Request::Start { place })) => {
                self.place = Some(self.guest.placed(&self.channel, place));
                true
            }
            (Some(Telling::Narrow), Some(Request::Done(0))) => true,
            // This kernel still takes such addresses, and the host's refuses those of its calls.
            (Some(Telling::Tagged), Some(Request::Done(result))) => {
                if result != 0 {
                    UNTAGGED.call_once(|| {
                        eprintln!("the host's kernel takes no tagged addresses from programs");
                    });
                }
                true
            }
            (_, None) => false,
            (_, Some(said)) => {
                let told = match telling {
                    Some(Telling::Start) | None => "to start",
                    Some(Telling::Narrow) => "which calls to send",
                    Some(Telling::Tagged) => "to pass tagged addresses",
                };
                let said = said.told();
                (self.guest).end(&format!("a thread was told {told}, and said {said}"));
                false
            }
        }
    }

    /// Where the thread has its pages of the host's, of which each has `pages`.
    fn host_run(&self, pages: u64) -> Option<Range<u64>> {
        self.host_at.map(|at| at..at + pages * PAGE)
    }
}

/// A thread, with the space it is of.
type Known<P> = (u64, Arc<Mutex<Thread<P>>>);

fn socket_of(kind: spaces::SocketKind) -> Socket {
    Socket {
        ipv6: kind.ipv6,
        datagrams: kind.datagrams,
        echoes: kind.echoes,
    }
}

/// The thread whose code runs on each of the kernel's processors: its process, where in it the
/// thread runs, and its channel.
type Running<P> = BTreeMap<usize, (Arc<P>, u32, Arc<Channel>)>;

/// A thread that was let go ([`Left::Away`]): its code runs on the host until it asks, or it does
/// what its process is wanted for.
struct Away<P> {
    channel: Arc<Channel>,
    guest: Arc<P>,
    place: u32,
    /// The kernel's task that waits for it, while the host keeps the task ([`Spaces::wait`]).
    task: Option<u64>,
    /// It asked: the kernel's task waits no more, or does not begin to.
    asked: bool,
    /// The host has yet to make it: the kernel's task goes on once it has ([`Process::begun`]).
    starts: bool,
    /// It was taken out of its code for another thread, which goes on once it asked ([`Until::Out`]).
    taken: bool,
    /// A processor of the kernel's is still near it ([`Spaces::run_near`]), or was until it had an
    /// interrupt: no bell is rung for the thread.
    near: bool,
    /// When it was let go, or its time was last asked ([`Spaces::ran`]).
    since: std::time::Instant,
    /// What the kernel counted of its time itself since its last answer, while a processor was near.
    counted: std::time::Duration,
    doing: Doing,
}

/// What a thread does that was let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doing {
    /// Its code runs.
    Code,
    /// Its code is in a call that the host's kernel carries out for it, and runs on in a moment.
    Call,
    /// It makes a socket for the kernel ([`Spaces::make_several`]).
    Socket,
    /// It does what it was told before its code runs on ([`Guests::tell`]), which waits for nothing:
    /// it is not taken out of that.
    Told,
}

/// A thread that the kernel has no use for any more, but that has not said what it was asked for
/// yet. It hears that it ends once it does.
struct Leaving {
    channel: Arc<Channel>,
    /// What to do with what it said, before it hears it.
    first: Option<Forgets>,
}

/// [`Process::forgets_socket`].
type Forgets = Box<dyn FnOnce(Option<Request>) + Send>;

/// Tells the thread on `channel` that it ends, which waits, or just said something that nobody took:
/// `first` has that. `stays` says whether the host's thread is to be the process's next one.
fn end_told(channel: &Channel, first: Option<Forgets>, stays: impl FnOnce() -> bool) {
    let said = channel.next_asked();
    if let Some(first) = first {
        first(said);
    }
    // What it said is taken by now: whoever has it as the next thread waits for its next word.
    channel.reply(if stays() { Reply::Again } else { Reply::End });
}

/// A task of the kernel's that waits for the threads of a process ([`Spaces::wait_space`]).
struct Waiter<P> {
    guest: Arc<P>,
    until: Until,
    task: u64,
}

impl<P: Process> Away<P> {
    /// Whether the thread's code runs no more: it asked, or its process stands. Or it is there now and
    /// asks in a moment.
    fn back(&self) -> bool {
        self.channel.asked()
            || self.guest.stands()
            || self.starts && self.guest.begun(&self.channel)
    }
}

/// The threads that were let go, and the kernel's tasks to wake. Shared with what the host calls
/// when a process rings its bell, which needs nothing else.
struct Aways<P> {
    held: Mutex<AwaysHeld<P>>,
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// A process that was told to empty itself for the next child ([`Reply::Empty`]), by its only thread.
struct Emptying {
    channel: Arc<Channel>,
    then: Box<ThenEmpty>,
}

/// What to do once a process said that it is empty, with what it said, or, without that, once it is gone.
type ThenEmpty = dyn FnOnce(Option<Went>) + Send;

/// The pieces of the kernel's memory that a process let go of as it emptied itself.
enum Went {
    All,
    These(Vec<u64>),
}

struct AwaysHeld<P> {
    threads: BTreeMap<u64, Away<P>>,
    /// Tasks whose threads asked, for [`Spaces::woken`].
    woken: VecDeque<u64>,
    waiters: Vec<Waiter<P>>,
    /// Owners whose time came, for [`Spaces::rung`].
    rung: VecDeque<u64>,
    leaving: Vec<Leaving>,
    emptying: Vec<Emptying>,
}

impl<P: Process> AwaysHeld<P> {
    /// Whether nothing is left that a task waits for in the process `guest`.
    fn is_over(&self, guest: &Arc<P>, until: Until) -> bool {
        match until {
            Until::Out => !(self.threads.values())
                .any(|away| away.taken && !away.asked && Arc::ptr_eq(&away.guest, guest)),
            Until::Left => !guest.crowded(),
        }
    }

    /// Gives back the tasks that wait for nothing any more. Whether there are any.
    fn look_at_waiters(&mut self) -> bool {
        let waiters = std::mem::take(&mut self.waiters);
        let count = waiters.len();
        for waiter in waiters {
            match self.is_over(&waiter.guest, waiter.until) {
                true => self.woken.push_back(waiter.task),
                false => self.waiters.push(waiter),
            }
        }
        self.waiters.len() < count
    }
}

impl<P: Process> Aways<P> {
    fn new() -> Self {
        Self {
            held: Mutex::new(AwaysHeld {
                threads: BTreeMap::new(),
                woken: VecDeque::new(),
                waiters: Vec::new(),
                rung: VecDeque::new(),
                leaving: Vec::new(),
                emptying: Vec::new(),
            }),
            wake: OnceLock::new(),
        }
    }

    /// Lets `thread`, which is `known` and runs at `place`, go with `reply`, to be `doing` that.
    fn let_it_go(&self, thread: u64, known: &Thread<P>, place: u32, reply: Reply, doing: Doing) {
        self.keep(thread, known, place, (doing, false));
        known.channel.let_go(reply);
    }

    /// Keeps `thread` among those that run free, before it has the answer it runs on with: it may ask
    /// at once then, and its bell finds it here. `doing` and `near` are as in [`Away`].
    fn keep(&self, thread: u64, known: &Thread<P>, place: u32, (doing, near): (Doing, bool)) {
        locked(&self.held).threads.insert(
            thread,
            Away {
                channel: known.channel.clone(),
                guest: known.guest.clone(),
                place,
                task: None,
                asked: false,
                starts: false,
                taken: false,
                near,
                since: std::time::Instant::now(),
                counted: std::time::Duration::ZERO,
                doing,
            },
        );
    }

    /// The kernel has no use for `thread` any more, which waits for what it is told: it ends now.
    /// `false` when it has not said yet what it was asked for: it ends once it does, or with its
    /// process.
    ///
    /// `stays` says whether the process may keep the host's thread for the next one that it begins
    /// ([`Process::waits_on`]).
    fn end(&self, thread: u64, known: &Thread<P>, stays: impl FnOnce() -> bool) -> bool {
        let mut held = locked(&self.held);
        let away = held.threads.remove(&thread);
        let woke = held.look_at_waiters();
        let mut first = (known.place)
            .filter(|_| known.making.is_some())
            .map(|place| known.guest.forgets_socket(place));
        // It may say it just now: its bell finds it here then, once this is let go of. One that a
        // processor was near rings only from here on.
        let silent = away.filter(|it| !it.asked).is_some_and(|it| match it.near {
            true => known.channel.go(),
            false => !known.channel.asked(),
        });
        if silent {
            held.leaving.push(Leaving {
                channel: known.channel.clone(),
                first: first.take(),
            });
        }
        drop(held);
        if woke {
            self.wake();
        }
        if silent {
            return false;
        }
        end_told(&known.channel, first, stays);
        true
    }

    /// Has the thread on `channel` end, which was told to be its process's next one and says that it is there
    /// in a moment, or did. Nobody waits for that.
    fn ends_waiting(&self, channel: Arc<Channel>) {
        let leaving = Leaving {
            channel: channel.clone(),
            first: None,
        };
        // Its bell finds it here.
        locked(&self.held).leaving.push(leaving);
        if !channel.go() {
            self.rung();
        }
    }

    /// Has the process whose only thread is on `channel`, and waits there, empty itself. `then` is called
    /// once it did, or with `None` once it is gone. Nobody waits for either.
    fn empties(&self, channel: Arc<Channel>, then: Box<ThenEmpty>) {
        let emptying = Emptying {
            channel: channel.clone(),
            then,
        };
        locked(&self.held).emptying.push(emptying);
        channel.let_go(Reply::Empty);
        // One that is gone already rang before it could be found here.
        if channel.asked() {
            self.rung();
        }
    }

    /// A process rang its bell: each thread of it that was let go and has asked since has its
    /// task woken. A process that ended has its channels closed, which counts as asking, and one that has
    /// stopped for good runs none of them any more.
    fn rung(&self) {
        let gone = {
            let mut held = locked(&self.held);
            let (gone, left) = (std::mem::take(&mut held.leaving).into_iter())
                .partition::<Vec<_>, _>(|it| it.channel.asked());
            held.leaving = left;
            gone
        };
        for leaving in gone {
            end_told(&leaving.channel, leaving.first, || false);
        }
        let emptied = {
            let mut held = locked(&self.held);
            let (emptied, left) = (std::mem::take(&mut held.emptying).into_iter())
                .partition::<Vec<_>, _>(|it| it.channel.asked());
            held.emptying = left;
            emptied
        };
        for Emptying { channel, then } in emptied {
            let went = match channel.next_asked() {
                Some(Request::Emptied { went }) => Some(match channel.pieces_left(went) {
                    Some(pieces) => {
                        Went::These(pieces.iter().map(|&it| u64::from(it) * VIEW).collect())
                    }
                    None => Went::All,
                }),
                _ => None,
            };
            // How long the program before ran is not the next one's.
            channel.ran();
            then(went);
        }
        let woke = {
            let mut held = locked(&self.held);
            let AwaysHeld { threads, woken, .. } = &mut *held;
            let before = woken.len();
            for away in (threads.values_mut()).filter(|it| !it.asked && it.back()) {
                away.asked = true;
                woken.extend(away.task.take());
            }
            let woke = woken.len() > before;
            held.look_at_waiters() || woke
        };
        if woke {
            self.wake();
        }
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    /// `thread` is away no more: it is the kernel's again, or gone.
    fn over(&self, thread: u64) -> Option<Away<P>> {
        let mut held = locked(&self.held);
        let away = held.threads.remove(&thread);
        let woke = held.look_at_waiters();
        drop(held);
        if woke {
            self.wake();
        }
        away
    }

    /// Whether `thread` was let go, and the kernel has not taken what it asked since. Whoever holds
    /// the thread finds this unchanged meanwhile.
    fn let_go(&self, thread: u64) -> bool {
        locked(&self.held).threads.contains_key(&thread)
    }

    /// Whether the code of a thread of `guest` runs that was let go.
    fn has(&self, guest: &Arc<P>) -> bool {
        (locked(&self.held).threads.values())
            .filter(|away| matches!(away.doing, Doing::Code | Doing::Call))
            .any(|away| Arc::ptr_eq(&away.guest, guest))
    }
}

/// The queues of closed spaces whose processes are gone, for [`Spaces::free_queues`]. Nothing else is
/// locked under `free`.
#[derive(Default)]
struct Queues {
    free: Mutex<VecDeque<u64>>,
    told: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// Whether a process has ended, for whoever waits for that.
#[derive(Default)]
struct End {
    over: Mutex<bool>,
    told: Condvar,
}

/// What a process keeps until it has ended ([`Process::keep`]).
struct UntilTheEnd(Arc<End>);

impl Drop for UntilTheEnd {
    fn drop(&mut self) {
        *locked(&self.0.over) = true;
        self.0.told.notify_all();
    }
}

impl End {
    /// The end of `guest`, which the host says.
    fn of(guest: &impl Process) -> Arc<Self> {
        let end = Arc::<Self>::default();
        guest.keep(Box::new(UntilTheEnd(end.clone())));
        end
    }

    fn is_over(&self) -> bool {
        *locked(&self.over)
    }

    fn wait(&self) {
        let mut over = locked(&self.over);
        while !*over {
            over = (self.told.wait(over)).unwrap_or_else(|held| held.into_inner());
        }
    }
}

/// What is known from one time that the processes' memory was put away to the next.
#[derive(Default)]
struct Cold {
    tally: cold::Tally,
    /// It was said that the host has no such thing.
    said: bool,
    /// How much the process of each space had worked at the rest before, in a guest that says no states.
    worked: BTreeMap<u64, u64>,
}

/// How far [`Guests::rest`] is.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Round {
    /// Nobody is told.
    #[default]
    Over,
    /// A thread tells one process after another.
    Goes,
    /// It was asked for again meanwhile: a process may have been told before it did what this is for,
    /// so the thread goes round once more, for a guest that is as quiet as this.
    GoesAndAgain(Quiet),
}

/// The queue at `at`, for as long as its space is there or a process may read and write it.
struct QueueHeld {
    at: u64,
    /// The kernel closed the space, and hears when the last hold goes.
    closed: AtomicBool,
    queues: Arc<Queues>,
}

impl QueueHeld {
    /// The space's own hold goes. `true` when it was the last one.
    fn close(self: Arc<Self>) -> bool {
        self.closed.store(true, Ordering::Relaxed);
        Arc::into_inner(self)
            .map(|last| last.closed.store(false, Ordering::Relaxed))
            .is_some()
    }
}

impl Drop for QueueHeld {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Relaxed) {
            return;
        }
        locked(&self.queues.free).push_back(self.at);
        if let Some(told) = self.queues.told.get() {
            told();
        }
    }
}

/// The queues one process may read and write: that of its space, and while it goes on with another
/// program that one's as well. The process has a hold on this until it ended ([`Process::keep`]).
#[derive(Default)]
struct Reads(Mutex<Vec<Arc<QueueHeld>>>);

impl Reads {
    fn add(&self, queue: &Arc<QueueHeld>) {
        locked(&self.0).push(queue.clone());
    }

    /// The process said that it has another queue than `queue` now.
    fn done_with(&self, queue: &Arc<QueueHeld>) {
        locked(&self.0).retain(|held| !Arc::ptr_eq(held, queue));
    }
}

/// The times one thread said it ran, no longer together than what `passed`: its process wrote them,
/// which may be anybody's.
fn possible([own, host]: [u64; 2], passed: std::time::Duration) -> [u64; 2] {
    let passed = u64::try_from(passed.as_nanos()).unwrap_or(u64::MAX);
    let own = own.min(passed);
    [own, host.min(passed - own)]
}

/// What is left of the times one thread ran, once `counted` of it was counted before.
fn rest([own, host]: [u64; 2], counted: std::time::Duration) -> [u64; 2] {
    let counted = u64::try_from(counted.as_nanos()).unwrap_or(u64::MAX);
    let left = counted.saturating_sub(own);
    [own.saturating_sub(counted), host.saturating_sub(left)]
}

/// The spaces and the threads there are. It is never locked while a process is waited for, and
/// nothing else is locked under it.
struct Held<H: Host> {
    spaces: BTreeMap<u64, Arc<Mutex<Space<H>>>>,
    /// Each with the space it is of.
    threads: BTreeMap<u64, Known<H::Process>>,
    made: u64,
    /// The processes that somebody has, also those whose space is closed.
    processes: Vec<Weak<H::Process>>,
    /// The processes whose space is closed and that may not have ended, with the files they were
    /// given, by the handles here ([`Host::HOLDS_FILES_TO_ITS_END`]). Also those that do not end but let
    /// go of all for the next child.
    ending: Vec<Ending<H::Process>>,
}

/// A process that lets go of files, as it ends or without ending.
struct Ending<P> {
    of: Weak<P>,
    end: Arc<End>,
    files: BTreeSet<u32>,
    /// The host's number of one that lets go of them itself, and was not told to end.
    process: Option<u32>,
}

impl<H: Host> Held<H> {
    /// Keeps the process for whoever is to end it ([`Spaces::end_silent`]).
    fn knows(&mut self, guest: &Arc<H::Process>) {
        self.processes.retain(|it| it.strong_count() != 0);
        let guest = Arc::downgrade(guest);
        // One that was the last child's is known.
        if !self.processes.iter().any(|it| it.ptr_eq(&guest)) {
            self.processes.push(guest);
        }
    }

    /// Takes up a thread of `space`, and says its number.
    fn add(&mut self, space: u64, thread: Arc<Mutex<Thread<H::Process>>>) -> u64 {
        self.made += 1;
        self.threads.insert(self.made, (space, thread));
        self.made
    }
}

impl<H: Host> Default for Held<H> {
    fn default() -> Self {
        Self {
            spaces: BTreeMap::new(),
            threads: BTreeMap::new(),
            made: 0,
            processes: Vec::new(),
            ending: Vec::new(),
        }
    }
}

/// Times a new program's start in a process (`Renew`) or a process's end (`End`), whichever way
/// the call returns.
enum Timed {
    Renew {
        from: u64,
        to: u64,
        started: std::time::Instant,
    },
    End {
        space: u64,
        started: std::time::Instant,
    },
}

impl Drop for Timed {
    fn drop(&mut self) {
        match *self {
            Timed::Renew { from, to, started } => lives::renewed(from, to, started.elapsed()),
            Timed::End { space, started } => lives::ended(space, started),
        }
    }
}

/// The lives of guest processes, said as tallies of their steps, so that one boot's log shows
/// where the time of its thousands of short processes goes and whether they overlap.
mod lives {
    use dsx_kernel::tally::Tally;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static STARTS: Tally = Tally::new("guest process start us");
    static ALIVE: Tally = Tally::new("guest processes alive at a start");
    static SINCE_END: Tally = Tally::new("guest process start after the last end us");
    static RENEWS: Tally = Tally::new("guest process new program us");
    static LIVED: Tally = Tally::new("guest process first word to end us");
    static ENDS: Tally = Tally::new("guest process end us");

    struct Lives {
        /// Each running process's space, with when it said its first word.
        running: BTreeMap<u64, Instant>,
        /// When the last process's end was over.
        last_end: Option<Instant>,
    }

    static LIVES: Mutex<Lives> = Mutex::new(Lives {
        running: BTreeMap::new(),
        last_end: None,
    });

    fn lives() -> std::sync::MutexGuard<'static, Lives> {
        LIVES.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The process of `space` said its first word, `took` after its start began.
    pub(super) fn started(space: u64, took: Duration) {
        let now = Instant::now();
        let (alive, since) = {
            let mut lives = lives();
            let alive = lives.running.len() as u64;
            lives.running.insert(space, now);
            (alive, lives.last_end.map(|end| now - (end.min(now))))
        };
        STARTS.add(took);
        ALIVE.add_value(alive);
        if let Some(since) = since {
            SINCE_END.add(since);
        }
    }

    /// The process of `from` went on in `to` with a new program, which took `took`.
    pub(super) fn renewed(from: u64, to: u64, took: Duration) {
        {
            let mut lives = lives();
            if let Some(first) = lives.running.remove(&from) {
                lives.running.insert(to, first);
            }
        }
        RENEWS.add(took);
    }

    /// The process of `space` ended; its end began at `started`.
    pub(super) fn ended(space: u64, started: Instant) {
        let now = Instant::now();
        // A space that had no running process (one a new program left) ends no process.
        let Some(first) = lives().running.remove(&space) else {
            return;
        };
        lives().last_end = Some(now);
        ENDS.add(now - started);
        LIVED.add(started.saturating_duration_since(first));
    }
}

/// How long one process may take to let go of files' pages before those behind it are told too. The
/// longest have some ten thousand pages, which is a matter of milliseconds.
const ANSWERS_WITHIN: Duration = Duration::from_secs(1);

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

/// How the kernel's memory is held, in bytes of the pieces that are committed. With the private
/// memory of each guest process (its own pages) this is all the memory the guest uses, each
/// page counted once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KernelMemory {
    /// Pieces no guest process was given: the kernel's own data, mapped by its process alone.
    pub alone: u64,
    /// Pieces one or more guest processes were given: pages they share, and the queues.
    pub shared: u64,
    /// Pieces that hold pages of one guest process alone, which no other was given
    /// ([`Spaces::own_piece`]): that process's own memory, as its private memory is.
    pub own: u64,
}

/// What is in the host's memory now, in bytes, each page once however many processes hold it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InMemory {
    /// Of the kernel's memory. A page that nobody touched, or that went back to the host, is not in
    /// it, though the host keeps room for it.
    pub kernel: u64,
    /// Of files.
    pub files: u64,
    /// Which pages of the kernel's memory those are: for each piece of [`VIEW`] bytes a bit for each.
    pub pieces: BTreeMap<u64, u16>,
}

/// The guest's processes on this host. One of these answers one kernel.
///
/// Pages are claimed first, then a thread is locked, then its space. A thread is locked for as
/// long as something is asked of it. A space is locked only while the kernel's side looks at it,
/// since callers for other processes look at every space, and so is everything else here.
pub struct Guests<H: Host = ThisHost> {
    /// The kernel's memory.
    memory: Arc<OnceLock<Arc<Pool>>>,
    /// What starts the guest processes.
    host: Arc<H>,
    held: Mutex<Held<H>>,
    /// The thread whose code runs on each of the kernel's processors now, for an interrupt
    /// of that processor to take out of it.
    running: Mutex<Running<H::Process>>,
    /// Where the bytes of each of the kernel's pages are.
    owners: OnceLock<Owners>,
    /// The pages that go to a process or come back now.
    moves: Moves,
    /// The pieces that hold pages of one space alone, each with that space
    /// ([`Spaces::own_piece`]). Nothing else is locked under it.
    own_pieces: Mutex<BTreeMap<u64, u64>>,
    /// The threads that were let go, on a host whose threads run free ([`Host::runs_free`]).
    aways: Arc<Aways<H::Process>>,
    /// The queues that are the kernel's again.
    queues: Arc<Queues>,
    /// Which program each process that goes by a name runs from.
    named: Arc<Named>,
    /// The processes that are gone while the kernel has their programs ([`Spaces::gone`]).
    unexpected: Arc<Unexpected>,
    /// The processes that are made before the kernel asks for them.
    ahead: Arc<Ahead<There<H::Process>>>,
    /// Where every process keeps its own pages, on a host whose processes keep them side by side
    /// ([`Host::OWN_SLOTS`]).
    places: OnceLock<Arc<Mutex<Places>>>,
    /// How fast the guest is to work ([`Guests::work`]). Taken after a space.
    speed: Mutex<Speed>,
    /// Held by the thread that asks the processes which pages of files they hold.
    asking: Mutex<()>,
    /// Whether the processes are told to let go of files' pages now.
    letting_go: Mutex<Round>,
    /// The spaces whose process was told so and is not through yet.
    not_through: Mutex<BTreeSet<u64>>,
    /// The kernel told of a process's state once: this guest has somebody who knows them.
    says_states: AtomicBool,
    /// How many apps the user opened.
    opened: AtomicU64,
    /// What [`Guests::put_away`] knows of the times before.
    cold: Mutex<Cold>,
    /// [`Guests::pieces_not_found`].
    not_found: AtomicU64,
    /// [`Guests::pieces_asked_for`].
    asked_for: AtomicU64,
    /// How often a process took its files along to another space ([`Spaces::pass`]).
    files_passed: AtomicU64,
    /// The kernel's code runs in the compartments of the processes too ([`Spaces::kernel_inside`]).
    inside: AtomicBool,
    /// What each process may use of the host, by its space. `None` where nothing is refused by app.
    allowed: Option<Arc<Allowed>>,
    /// Where the time of the guest's threads went since it was said before. Nothing else is
    /// locked under it.
    #[cfg(feature = "settle-dump")]
    spent: Arc<Mutex<crate::spent_since::SpentSince>>,
    /// How often, and for how long, the kernel read, wrote and copied what is in a process's own
    /// memory since that was said before.
    #[cfg(feature = "settle-dump")]
    reached: crate::spent_since::Reached,
    /// The pages that each process copies in its memory at the moment, as in a collection of
    /// garbage.
    #[cfg(feature = "settle-dump")]
    bursts: crate::spent_since::Bursts,
    /// What was done lately to pages of the kernel's memory.
    #[cfg(feature = "settle-dump")]
    pages_done: crate::spent_since::PagesDone,
}

/// The processes that `host` makes ahead over `memory`.
fn makes_ahead<H: Host>(
    mode: Mode,
    host: &Arc<H>,
    memory: &Arc<OnceLock<Arc<Pool>>>,
    named: &Arc<Named>,
) -> Arc<Ahead<There<H::Process>>> {
    let mode = if H::MAKES_AHEAD { mode } else { Mode::Off };
    host.processes_empty(mode == Mode::TakenOver);
    let (host, memory) = (host.clone(), memory.clone());
    Ahead::new(mode, named.clone(), move |program| {
        // One that cannot be made is made when it is asked for, which says why it cannot.
        host.ahead(memory.get()?, program).ok().map(There::Made)
    })
}

impl<H: Host> Guests<H> {
    /// Whether the kernel's code runs in the guest's processes on this host ([`Spaces::runs_kernel`]).
    pub const RUNS_KERNEL: bool = H::RUNS_KERNEL;

    /// Has the host process `process` finish the kernel's work in it and end, as somebody is about to end
    /// it. `false` when it is none of the guest's.
    pub fn leave_process(&self, process: u32) -> bool {
        let found = self.process(process);
        if let Some(guest) = &found {
            guest.leave();
        }
        found.is_some()
    }

    /// The process that the host knows by this number.
    fn process(&self, process: u32) -> Option<Arc<H::Process>> {
        // Not through the spaces: whoever waits for a thread of the process that has the lock of its
        // queue holds the space meanwhile ([`Space::in_turn`]).
        let known: Vec<_> = (self.held().processes.iter())
            .filter_map(Weak::upgrade)
            .collect();
        known.into_iter().find(|it| it.host_id() == process)
    }

    /// Guest processes that `host` starts.
    pub fn with_host(host: H) -> Self {
        let (host, memory, named) = (Arc::new(host), Arc::default(), Arc::default());
        Self {
            ahead: makes_ahead(Mode::default(), &host, &memory, &named),
            memory,
            host,
            held: Mutex::default(),
            running: Mutex::default(),
            owners: OnceLock::new(),
            moves: Moves::default(),
            own_pieces: Mutex::default(),
            aways: Arc::new(Aways::new()),
            queues: Arc::default(),
            named,
            unexpected: Arc::default(),
            places: OnceLock::new(),
            speed: Mutex::default(),
            asking: Mutex::default(),
            letting_go: Mutex::default(),
            not_through: Mutex::default(),
            says_states: AtomicBool::new(false),
            opened: AtomicU64::new(0),
            cold: Mutex::default(),
            not_found: AtomicU64::new(0),
            asked_for: AtomicU64::new(0),
            files_passed: AtomicU64::new(0),
            inside: AtomicBool::new(false),
            allowed: None,
            #[cfg(feature = "settle-dump")]
            spent: Arc::default(),
            #[cfg(feature = "settle-dump")]
            reached: Default::default(),
            #[cfg(feature = "settle-dump")]
            bursts: Default::default(),
            #[cfg(feature = "settle-dump")]
            pages_done: Default::default(),
        }
    }

    /// The same with only what `mode` says made ahead, before the kernel starts.
    pub fn with_ahead(mut self, mode: Mode) -> Self {
        self.ahead = makes_ahead(mode, &self.host, &self.memory, &self.named);
        self
    }

    /// The same with `allowed` asked before a process has a socket of the host's or anything else that
    /// leads to a network. It goes by the numbers of the spaces, and whoever starts an app says of its
    /// first one what the app may use. A process that another one starts has what that one has.
    pub fn with_allowed(mut self, allowed: Arc<Allowed>) -> Self {
        self.allowed = Some(allowed);
        self
    }

    /// Whether the process of `thread` may use the host's network.
    fn may_use_network(&self, thread: u64) -> std::io::Result<()> {
        let Some(allowed) = &self.allowed else {
            return Ok(());
        };
        let space = self.held().threads.get(&thread).map(|(space, _)| *space);
        allowed.check(space.ok_or(std::io::ErrorKind::NotFound)?, Use::Network)
    }

    /// `space` is of a process that `maker` started, or that goes on with another program.
    fn is_made_by(&self, space: u64, maker: u64) {
        if let Some(allowed) = &self.allowed {
            allowed.born(space, maker);
        }
    }

    /// The user opened the app whose processes go by `name`, or without one a program that runs from
    /// every other's: if none of its processes runs, one is made while the guest hears of it. The
    /// guest is not at rest any more, so no round of [`Guests::rest`] begins that waits for its turn.
    pub fn opens(&self, name: Option<&str>) {
        self.opened.fetch_add(1, Ordering::Relaxed);
        {
            let mut round = locked(&self.letting_go);
            if matches!(*round, Round::GoesAndAgain(_)) {
                *round = Round::Goes;
            }
        }
        let number = {
            let mut held = self.held();
            held.made += 1;
            held.made
        };
        self.ahead.opens(name, number);
    }

    /// How many processes were made ahead.
    pub fn made_ahead(&self) -> Counts {
        self.ahead.counts()
    }

    /// Which programs the processes run from.
    pub fn named(&self) -> &Arc<Named> {
        &self.named
    }

    /// Says where the time of every thread of the guest went since this was asked before, and
    /// asks none of them. `names` gives the guest's number and the name of the process of each
    /// space, after the threads were looked at. It may take long, and holds nobody up.
    #[cfg(feature = "settle-dump")]
    pub fn say_spent(&self, names: impl FnOnce() -> BTreeMap<u64, (u32, String)>) {
        let spaces: Vec<_> = (self.held().spaces.iter())
            .map(|(&number, space)| (number, space.clone()))
            .collect();
        let mut threads = Vec::new();
        for (space, its) in spaces {
            let guest = locked(&its).guest.clone();
            for channel in guest.iter().flat_map(|guest| guest.channels()) {
                let host = guest.as_ref().map_or(0, |guest| guest.host_id());
                threads.push((space, host, channel.counts()));
            }
        }
        let said = crate::spent_since::SpentSince::say(&self.spent, threads, names);
        let counts = self.ahead.counts();
        // In one write: guest processes write to the same console.
        let table = self.owners.get().map(|owners| {
            let [parts, blocks, kept] = owners.taken();
            format!(
                "spent: the table of who has the kernel's pages: {parts} parts there, in {blocks} \
                 blocks of 16 MiB, {} KiB committed, {} KiB of them for parts that went\n",
                (parts * dsx_memory::table::Table::part() as u64 + kept) >> 10,
                kept >> 10
            )
        });
        let table = table.unwrap_or_default();
        eprintln!(
            "{said}{table}{}{}processes ahead: {} guessed, {} used, {} wrong; {} made as the kernel began \
             them",
            self.reached.say(),
            self.bursts.say(),
            counts.made,
            counts.used,
            counts.wrong,
            counts.begun
        );
    }

    /// Keeps what the thread of `known`, which ends, spent since it was last said.
    #[cfg(feature = "settle-dump")]
    fn spent_by(&self, known: &Thread<H::Process>) {
        let (host, counts) = (known.guest.host_id(), known.channel.counts());
        locked(&self.spent).ended(host, &counts);
    }

    /// The kernel is done with the space of `guest`, whose only thread is `known`, and the process is to
    /// be the next child's by `number` ([`Ahead::keeps`]): it is told to let go of all that was this
    /// one's. Nobody waits for that. `freed` is [`Emptied::freed`], `queue` this one's, `files` what the
    /// process calls the files that it was given, and `until` hears when it has none of them.
    fn empties(
        &self,
        number: u64,
        known: Arc<Mutex<Thread<H::Process>>>,
        (guest, reads, freed): (Arc<H::Process>, Arc<Reads>, Vec<u64>),
        queue: &Arc<QueueHeld>,
        files: Vec<u32>,
        until: Option<UntilTheEnd>,
    ) {
        let channel = {
            let mut known = locked(&known);
            known.begins = false;
            known.owed = Owed::Nothing;
            known.debug = None;
            known.made.clear();
            known.inside = None;
            known.door = 0;
            // One that ended before it ran.
            known.first.take();
            known.renewed = true;
            known.channel.clone()
        };
        let waiting = There::Emptied(Emptied {
            known,
            guest: guest.clone(),
            reads: reads.clone(),
            taken: false,
            freed,
            #[cfg(feature = "settle-dump")]
            spent: self.spent.clone(),
        });
        if !self.ahead.empties(number, guest.host_id(), waiting) {
            // It ends as any other.
            if let Some(until) = until {
                guest.keep(Box::new(until));
            }
            return;
        }
        // One that waits to be the program's next thread is told to end, as its others were.
        if let Some(waiting) = guest.waits_no_more() {
            self.aways.ends_waiting(waiting);
        }
        let (ahead, queue) = (self.ahead.clone(), queue.clone());
        self.aways.empties(
            channel,
            Box::new(move |went| {
                let done = went.is_some();
                if let Some(went) = went {
                    files.into_iter().for_each(|file| guest.take_file(file));
                    guest.emptied(match &went {
                        Went::All => None,
                        Went::These(pieces) => Some(pieces),
                    });
                    // From here on the kernel may use the queue's pages for something else.
                    reads.done_with(&queue);
                } else {
                    if let Some(until) = until {
                        guest.keep(Box::new(until));
                    }
                    if guest.is_there() {
                        guest.end("it did not let go of what was its last program's");
                    }
                }
                // Its own hold on the queue goes first: the next child may have the same one.
                drop(queue);
                ahead.emptied(number, done);
            }),
        );
    }

    /// Has every process of the guest work at `speed` from now on, and this process, which works
    /// for them all. Each process whose level that changes is given the new one, once.
    pub fn work(&self, speed: Speed) {
        let before = std::mem::replace(&mut *locked(&self.speed), speed);
        let own = Level::of(State::Front, speed);
        let changes = own != Level::of(State::Front, before);
        if changes {
            if let Err(why) = crate::priority::own(own) {
                eprintln!("the kernel's process could not be made {own:?}: {why}");
            }
        }
        let spaces: Vec<_> = self.held().spaces.values().cloned().collect();
        for space in spaces {
            let mut space = locked(&space);
            if let Some(guest) = space.guest.as_ref().filter(|_| changes) {
                if let Err(why) = guest.kernel_has(own) {
                    eprintln!("what works for the kernel could not be made {own:?}: {why}");
                }
            }
            self.level(&mut space);
        }
    }

    /// Gives this process, which works for them all, the level it is to have as it starts.
    pub fn begin_work(&self) {
        let own = Level::of(State::Front, *locked(&self.speed));
        if let Err(why) = crate::priority::own(own) {
            eprintln!("the kernel's process could not be made {own:?}: {why}");
        }
    }

    /// Gives the process of `space` the level it is to have, unless it has it.
    fn level(&self, space: &mut Space<H>) {
        let Some(guest) = &space.guest else {
            return;
        };
        let level = Level::of(space.state, *locked(&self.speed));
        if space.level == Some(level) {
            return;
        }
        space.level = Some(level);
        if let Err(why) = guest.give_level(level) {
            // It goes on as it was.
            eprintln!("a guest process could not be made {level:?}: {why}");
        }
    }

    /// Where the bytes at `at` of the pool are in the process of `space`, whose own page holds
    /// them: at `at` itself, or in the slot the page is in. A page whose slot is in a change the
    /// queue had no room for yet has it once the process applied what waits. `None` when the
    /// page is in no slot of the process even then. The caller has claimed the page.
    fn own_place(&self, space: u64, at: u64) -> Option<u64> {
        let Some(places) = self.places.get() else {
            return Some(at);
        };
        let page = at - at % PAGE;
        let slot = locked(places).slot(page);
        // The kernel's code in the process's compartment may have given the page its slot just now.
        let slot = slot.or_else(|| {
            let its = self.space(space)?;
            locked(&its).in_turn(|_| ());
            locked(places).slot(page)
        });
        let slot = slot.or_else(|| {
            self.applied(space);
            locked(places).slot(page)
        })?;
        Some(slot * PAGE + at % PAGE)
    }

    /// What starts the guest processes.
    pub fn host(&self) -> &H {
        &self.host
    }

    /// How the kernel's memory is held now: what is its own, what guest processes share, and
    /// what is one guest process's own.
    pub fn memory(&self) -> KernelMemory {
        let Some(memory) = self.memory.get() else {
            return KernelMemory::default();
        };
        let spaces: Vec<(u64, Arc<Mutex<Space<H>>>)> = (self.held().spaces.iter())
            .map(|(&number, space)| (number, space.clone()))
            .collect();
        // The spaces whose processes were given each piece.
        let mut given: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for (number, space) in &spaces {
            let Some(guest) = locked(space).guest.clone() else {
                continue;
            };
            for at in guest.given() {
                given.entry(at).or_default().push(*number);
            }
        }
        let own = locked(&self.own_pieces).clone();
        let mut held = KernelMemory::default();
        for at in H::pieces(memory) {
            let len = VIEW.min(memory.len() - at);
            match given.get(&memory.start_of(at)) {
                None => held.alone += len,
                Some(spaces) if own.get(&at).is_some_and(|whose| spaces[..] == [*whose]) => {
                    held.own += len
                }
                Some(_) => held.shared += len,
            }
        }
        held
    }

    /// The host's number of the process that runs each space, by the space. One the kernel made
    /// and has not run yet has none.
    pub fn host_ids(&self) -> BTreeMap<u64, u32> {
        let spaces: Vec<(u64, Arc<Mutex<Space<H>>>)> = (self.held().spaces.iter())
            .map(|(&number, space)| (number, space.clone()))
            .collect();
        (spaces.into_iter())
            .filter_map(|(number, space)| {
                let guest = locked(&space).guest.clone()?;
                Some((number, guest.host_id()))
            })
            .collect()
    }

    /// How many bytes of the host's memory the kernel's memory takes, each page once however many
    /// processes show it, where the host counts them ([`Pool::taken`]). `None` elsewhere.
    pub fn taken(&self) -> Option<u64> {
        self.memory.get()?.taken()
    }

    /// What the guest's processes and this one hold in the host's memory, each page once however many
    /// hold it. `None` where the host counts it. An error when the processes did not all say it within
    /// `wait`: one that is there and does not answer is not to hold up whoever asks. While the thread
    /// that asks waits for such a one, nobody is asked again.
    pub fn in_memory(&'static self, wait: Duration) -> Option<std::io::Result<InMemory>> {
        H::TELLS_HELD.then(|| self.told_held(wait))
    }

    fn told_held(&'static self, wait: Duration) -> std::io::Result<InMemory> {
        let (tells, told) = mpsc::sync_channel(1);
        let asks = move || {
            let alone = match self.asking.try_lock() {
                Ok(alone) => alone,
                Err(TryLockError::Poisoned(alone)) => alone.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            let held = self.ask_held();
            // Whoever hears of it may ask again at once.
            drop(alone);
            let _ = tells.send(held);
        };
        (std::thread::Builder::new().name("pages held".into()))
            .stack_size(256 << 10)
            .spawn(asks)?;
        let late = std::io::ErrorKind::TimedOut;
        told.recv_timeout(wait).map_err(|_| late.into())
    }

    /// Has this process give back what it does not use ([`Host::rest`]), and each process of the
    /// guest hold no page of the files it only reads, until it touches it again: once for each time
    /// that what they did before is over, as none of the guest's windows is shown any more. Such a
    /// page is in the host's cache of the file either way, and where the host counts it so the
    /// processes have nothing to do. Nobody waits for any of it.
    ///
    /// The processes do it one after another: each takes views of the same few files off its
    /// memory, and all at once would keep every processor busy as the guest comes to rest, for work
    /// that is as much either way. One that takes longer than [`ANSWERS_WITHIN`] keeps nobody
    /// behind it: another thread goes on with those.
    ///
    /// Asked for while that goes on, it is done once more after it, however often it was asked for,
    /// unless the user opened an app by then ([`Guests::opens`]).
    ///
    /// `frees` has the kernel free what it does not use. It is called once no process holds a page of the
    /// kernel's memory any more ([`Process::rest_pieces`]): where the kernel's code runs in the
    /// processes, each of them holds what that code touched there, and the host would keep the memory
    /// of what the kernel frees for as long.
    ///
    /// Once the guest is as `quiet` as it gets, the memory that the processes that rest have of their own
    /// goes too, and what this process has ([`crate::cold`]).
    pub fn rest(&'static self, quiet: Quiet, frees: fn()) {
        {
            let mut round = locked(&self.letting_go);
            *round = match *round {
                Round::Over => Round::Goes,
                Round::Goes => Round::GoesAndAgain(quiet),
                Round::GoesAndAgain(before) => Round::GoesAndAgain(before.max(quiet)),
            };
            if *round != Round::Goes {
                return;
            }
        }
        // Whoever gives the kernel its orders also takes its power away, and a process that does
        // not listen is not to hold that up.
        let asks = move || {
            let mut quiet = quiet;
            loop {
                let opened = self.opened.load(Ordering::Relaxed);
                self.rest_once(frees);
                if quiet == Quiet::Rests {
                    self.put_away(opened);
                }
                let mut round = locked(&self.letting_go);
                let Round::GoesAndAgain(next) = *round else {
                    *round = Round::Over;
                    return;
                };
                quiet = next;
                *round = Round::Goes;
            }
        };
        let asked = (std::thread::Builder::new().name("files let go".into()))
            .stack_size(256 << 10)
            .spawn(asks);
        if let Err(why) = asked {
            *locked(&self.letting_go) = Round::Over;
            frees();
            eprintln!("the guest's processes keep the pages of files they read: {why}");
        }
    }

    fn rest_once(&'static self, frees: fn()) {
        crate::answers::rest();
        let spaces: Vec<_> = self.held().spaces.values().cloned().collect();
        let (began, mut pieces, mut ran) = (std::time::Instant::now(), 0, 0);
        for space in spaces {
            let guest = locked(&space).guest.clone();
            if let Some(guest) = guest {
                let its = guest.rest_pieces();
                pieces += its;
                ran += usize::from(its != 0);
            }
        }
        if pieces != 0 {
            eprintln!(
                "memory: {ran} processes that ran since the last rest hold no page of the kernel's \
                 memory any more: {pieces} pieces of 64 KiB, in {} us",
                began.elapsed().as_micros()
            );
        }
        frees();
        if let Some(memory) = self.memory.get() {
            H::rest(memory);
        }
        if !H::TELLS_HELD {
            return;
        }
        if let Err(why) = self.rest_one_by_one() {
            eprintln!("the guest's processes keep the pages of files they read: {why}");
        }
    }

    /// Has the host put away what the processes that rest have of their own ([`crate::cold`]), and then what
    /// this process has. An app that the user opens ends it: `opened` is how many there were as the rest
    /// began.
    fn put_away(&self, opened: u64) {
        let began = std::time::Instant::now();
        let goes_on = || self.opened.load(Ordering::Relaxed) == opened;
        let mut cold = locked(&self.cold);
        let cold = &mut *cold;
        let spaces: Vec<_> = {
            let held = self.held();
            (held.spaces.iter())
                .map(|(&number, space)| (number, space.clone()))
                .collect()
        };
        let says = self.says_states.load(Ordering::Relaxed);
        let mut still = BTreeSet::new();
        if !says {
            let guest = |space: &Mutex<Space<H>>| locked(space).guest.clone();
            let worked: BTreeMap<u64, u64> = (spaces.iter())
                .filter_map(|(number, space)| Some((*number, guest(space)?.worked()?)))
                .collect();
            let ran = |number: &u64, now: &u64| cold.worked.get(number) != Some(now);
            still.extend((worked.iter()).filter_map(|(at, now)| (!ran(at, now)).then_some(*at)));
            cold.worked = worked;
        }
        cold.tally.begins(spaces.iter().map(|&(number, _)| number));
        for (number, space) in spaces {
            if !goes_on() {
                break;
            }
            // Asked for each: the user may have started something meanwhile.
            let sounds = dsx_hal::audio::plays();
            let guest = {
                let space = locked(&space);
                let known = match says {
                    true => cold::Known::Said(space.state),
                    false => cold::Known::Ran(!still.contains(&number)),
                };
                (space.guest.clone()).filter(|_| cold::may_go(known, sounds))
            };
            let Some(guest) = guest else {
                continue;
            };
            match guest.put_away(&goes_on) {
                Ok((bytes, whole)) => cold.tally.went(number, bytes, whole),
                Err(why) if why.kind() == std::io::ErrorKind::Unsupported => {
                    if !std::mem::replace(&mut cold.said, true) {
                        eprintln!(
                            "memory: this computer's system lets no ordinary program have the memory of a \
                             process at rest packed, so it stays as it is until memory is short"
                        );
                    }
                    return;
                }
                // The process ended meanwhile.
                Err(_) => {}
            }
        }
        if !cold.tally.is_empty() {
            let took = began.elapsed().as_micros();
            eprintln!("memory: {}, in {took} us", cold.tally);
        }
        // A guest that says nothing of its processes says no more than that nobody looks at it. It may be
        // wanted again at once, as by a script's next command, and all that it does needs this process.
        if !says {
            return;
        }
        // Last: all of the above is done with it.
        let began = std::time::Instant::now();
        match H::put_own_away(&goes_on) {
            Ok((0, _)) => {}
            Ok((bytes, _)) => eprintln!(
                "memory: {} KiB of the kernel's process's own were put away, in {} us",
                bytes >> 10,
                began.elapsed().as_micros()
            ),
            Err(why) if why.kind() == std::io::ErrorKind::Unsupported => {}
            Err(why) => eprintln!("memory: the kernel's process keeps what it has: {why}"),
        }
    }

    /// Has each process let go of files' pages, the next when the one before is through. One that
    /// still is not from the time before is not told again: however often this is done, one thread
    /// waits for a process that does not answer.
    fn rest_one_by_one(&'static self) -> std::io::Result<()> {
        let spaces: VecDeque<u64> = self.held().spaces.keys().copied().collect();
        let spaces = Arc::new(Mutex::new(spaces));
        loop {
            let (tells, told) = mpsc::channel();
            let spaces = spaces.clone();
            let goes_on = move || loop {
                let next = locked(&spaces).pop_front();
                let Some(number) = next else {
                    return;
                };
                let guest = (self.space(number)).and_then(|space| locked(&space).guest.clone());
                if let Some(guest) = guest {
                    if locked(&self.not_through).insert(number) {
                        // What a process that is gone held is not held any more.
                        let _ = guest.rest_files();
                        locked(&self.not_through).remove(&number);
                    }
                }
                // Nobody hears it when this one was given up: another thread has the rest.
                if tells.send(()).is_err() {
                    return;
                }
            };
            (std::thread::Builder::new().name("files let go".into()))
                .stack_size(256 << 10)
                .spawn(goes_on)?;
            loop {
                match told.recv_timeout(ANSWERS_WITHIN) {
                    Ok(()) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                }
            }
        }
    }

    /// Asks each process in its turn. Nothing that a guest's fault waits for is held meanwhile.
    fn ask_held(&self) -> InMemory {
        let spaces: Vec<Arc<Mutex<Space<H>>>> = self.held().spaces.values().cloned().collect();
        let mut once = BTreeMap::<(u32, u64), u16>::new();
        #[cfg(feature = "settle-dump")]
        let mut uses = crate::spent_since::Uses::default();
        let pieces: BTreeSet<u64> = (self.memory.get().into_iter())
            .flat_map(|memory| H::pieces(memory))
            .collect();
        for space in spaces {
            let Some(guest) = locked(&space).guest.clone() else {
                continue;
            };
            // What a process that is gone held is not held any more.
            let Ok(held) = guest.held() else {
                continue;
            };
            let ours: BTreeMap<u32, u32> = (locked(&space).files.iter())
                .map(|(&(ours, _), &theirs)| (theirs, ours))
                .collect();
            #[cfg(feature = "settle-dump")]
            uses.process(
                guest.given().len(),
                (held.iter())
                    .filter(|one| one.file == file::POOL)
                    .map(|one| (one.at, one.pages)),
            );
            for one in held {
                let file = match one.file {
                    // Only pieces there are: a process says what it likes. Those behind the pool are
                    // of the kernel's window.
                    file::POOL => (pieces.contains(&one.at)
                        || one.at % VIEW == 0
                            && (self.memory.get()).is_some_and(|it| it.piece(one.at).is_some()))
                    .then_some(file::POOL),
                    file => ours.get(&file).copied(),
                };
                if let Some(file) = file {
                    *once.entry((file, one.at)).or_default() |= one.pages;
                }
            }
        }
        #[cfg(feature = "settle-dump")]
        eprintln!("{}", uses.said());
        let own = self.memory.get().map(|memory| H::held(memory));
        for one in own.into_iter().flatten() {
            *once.entry((one.file, one.at)).or_default() |= one.pages;
        }
        let mut all = InMemory::default();
        for ((file, at), pages) in once {
            let bytes = u64::from(pages.count_ones()) * PAGE;
            match file {
                file::POOL => {
                    all.kernel += bytes;
                    all.pieces.insert(at, pages);
                }
                _ => all.files += bytes,
            }
        }
        all
    }

    fn held(&self) -> MutexGuard<'_, Held<H>> {
        locked(&self.held)
    }

    fn space(&self, space: u64) -> Option<Arc<Mutex<Space<H>>>> {
        self.held().spaces.get(&space).cloned()
    }

    /// The thread, and the space it is of.
    fn thread(&self, thread: u64) -> Option<Known<H::Process>> {
        self.held().threads.get(&thread).cloned()
    }

    /// Has guest thread `thread`, in a call the kernel carries out, do what `reply` says and say
    /// what came of it, which [`Spaces::called`] takes. 1 when it is let go meanwhile, 0 when its
    /// answer waits on the channel.
    fn away_with(&self, thread: u64, reply: Reply) -> i64 {
        let Some((space, known)) = self.thread(thread) else {
            return GONE;
        };
        let known = locked(&known);
        let Some(place) = known.place else {
            return GONE;
        };
        // The host's kernel finds the call's memory as the guest's has it.
        if H::OUTSIDE && !self.applied(space) {
            return GONE;
        }
        if self.host.runs_free() {
            (self.aways).let_it_go(thread, &known, place, reply, Doing::Call);
            1
        } else {
            known.channel.reply(reply);
            0
        }
    }

    /// Has the thread told what it is owed before its code runs on. `None` once it did all of it.
    ///
    /// On a host whose threads run free the kernel's processor waits for it awake for a moment and no
    /// longer: then the thread is away ([`Left::Away`]) until it says that it did, as when its code
    /// runs, and only its own task waits for it. For one that begins it does not wait awake until the host
    /// has made it, which takes longer. The host says so then, while the thread takes its filter, so that
    /// the kernel's processor is there when the thread asks for its registers.
    fn tell(&self, thread: u64, known: &mut Thread<H::Process>) -> Option<Left> {
        loop {
            if known.telling.is_none() {
                let (what, reply) = known.tells_next()?;
                known.telling = Some(what);
                known.channel.reply(reply);
            }
            let begun =
                !matches!(known.telling, Some(Telling::Start)) || known.guest.begun(&known.channel);
            let asks = |known: &Thread<H::Process>| match begun {
                true => known.channel.asks_soon(),
                false => known.channel.asked(),
            };
            let request = if !self.host.runs_free() {
                known.channel.next()
            } else if asks(known) {
                known.said()
            } else {
                // Kept before its side is to ring, so its bell finds it.
                locked(&self.aways.held).threads.insert(
                    thread,
                    Away {
                        channel: known.channel.clone(),
                        guest: known.guest.clone(),
                        place: known.place.unwrap_or(0),
                        task: None,
                        asked: false,
                        starts: !begun,
                        taken: false,
                        near: false,
                        since: std::time::Instant::now(),
                        counted: std::time::Duration::ZERO,
                        doing: Doing::Told,
                    },
                );
                known.channel.will_ring();
                return Some(Left::Away);
            };
            if !known.did(request) {
                return Some(Left::Gone);
            }
        }
    }

    /// Takes `thread`, whose guest's code runs without the kernel, out of it, and does not wait until it
    /// asks: its bell says that it did, and whoever waits for it is told then ([`Until::Out`]). A thread
    /// that asked already waits for the kernel, and one in a call that the kernel had it make comes back to
    /// it by itself. The caller holds the thread.
    fn take_out(&self, thread: u64) {
        let mut held = locked(&self.aways.held);
        let away = held.threads.get_mut(&thread);
        if let Some(away) = away.filter(|it| it.doing == Doing::Code && !it.asked && !it.back()) {
            away.taken = true;
            away.guest.stop(away.place);
        }
    }

    /// The process of the space `space`, once it has one.
    fn process_of(&self, space: u64) -> Option<Arc<H::Process>> {
        let space = self.space(space)?;
        let space = locked(&space);
        space.guest.clone()
    }

    /// [`Spaces::run`], or [`Spaces::run_near`] with `near`.
    fn run_thread(
        &self,
        processor: usize,
        thread: u64,
        registers: &mut Registers,
        (set, near): (bool, bool),
        waiting: &AtomicU64,
    ) -> Left {
        #[cfg(feature = "settle-dump")]
        let _asked = crate::spent_running::answers(thread);
        let Some((space, whose)) = self.thread(thread) else {
            return Left::Gone;
        };
        // The thread is this processor's until it is back: nobody else has a word for it.
        let mut known = locked(&whose);
        if !known.copies.is_empty() {
            let copies = std::mem::take(&mut known.copies);
            // Whoever has claimed one of the pages may be after the thread.
            drop(known);
            self.let_go_copies(space, copies);
            known = locked(&whose);
        }
        known.renewed = false;
        // The kernel's newest word about the registers replaces an answer not yet had.
        if set {
            known.owed = Owed::Frame(to_frame(registers));
        } else if matches!(known.owed, Owed::Result) {
            known.owed = Owed::Returned(registers[registers::RESULT]);
        }
        // A thread that was let go and asked: what it asked is taken first, and nothing is
        // answered before.
        let near_it = (locked(&self.aways.held).threads.get(&thread)).map(|away| away.near);
        let begins = known.place.is_none();
        match (near_it, known.place) {
            // It runs on, and had its answer when the processor was near it before.
            (Some(true), Some(place)) if near => {
                (self.running()).insert(
                    processor,
                    (known.guest.clone(), place, known.channel.clone()),
                );
                drop(known);
                return self.stay(processor, thread, &whose, registers, waiting);
            }
            (Some(true), _) => return self.go(thread, &mut known, registers),
            (Some(false), _) => {
                self.aways.over(thread);
                if known.telling.is_none() {
                    return known.came_back_away(registers);
                }
            }
            (None, _) => {}
        }
        if let Some(left) = self.tell(thread, &mut known) {
            return left;
        }
        // A thread that never started has no code to run: the host was not told where its
        // pages of the host's are.
        let Some(place) = known.place else {
            return Left::Gone;
        };
        // The kernel looks again at what waits for the thread, as it was away meanwhile, or is only
        // there now ([`Spaces::place_thread_host`]).
        if near_it.is_some() || begins {
            return Left::Interrupt;
        }
        // The sockets that the kernel wanted for its last call and did not take are closed.
        known.making = None;
        known.made = Vec::new();
        // Before it looks for changes, for `settle`. From here an interrupt takes the
        // thread out of its code, too.
        (self.running()).insert(
            processor,
            (known.guest.clone(), place, known.channel.clone()),
        );
        // One that starts to run while the changes are made waits for them, as it finds that some are
        // not applied: so who runs is seen here, or runs after.
        let still = || !self.runs_beside(&known.guest, processor);
        let caught_up = (self.space(space))
            .is_some_and(|space| follow(&space, false, |_| true, |_| known.apply_next(&still)));
        if !caught_up {
            self.running().remove(&processor);
            return Left::Gone;
        }
        // An interrupt that waits already is seen now, and the thread keeps what it is owed
        // for its next run.
        if waiting.load(Ordering::Acquire) != 0 {
            known.guest.sets_off();
            self.running().remove(&processor);
            return Left::Interrupt;
        }
        // Nor does a thread go on that stands at a breakpoint where its process would run past it.
        let met = match (&known.debug, &known.owed) {
            (Some(words), Owed::Frame(frame)) => known.guest.stands_at(words, frame),
            _ => None,
        };
        if met.is_some() {
            known.guest.sets_off();
            self.running().remove(&processor);
            return left(met.as_ref(), registers, &mut known.owed);
        }
        // It has registers already, and is told by itself what comes before them.
        if !matches!(known.owed, Owed::Frame(_)) && known.first_apart().is_none() {
            known.guest.sets_off();
            self.running().remove(&processor);
            return Left::Gone;
        }
        let owed = std::mem::replace(&mut known.owed, Owed::Nothing);
        let reply = match owed {
            Owed::Frame(frame) => match known.first.take() {
                None => Reply::SetFrame(*frame),
                Some(FirstTold { door, state }) => {
                    // It was looked at as it came: there is room.
                    known.channel.leave_state(&state);
                    Reply::Begin {
                        stack: door.stack,
                        door: door.door,
                        enter: door.enter,
                        state: state.len() as u64,
                        frame: *frame,
                    }
                }
            },
            Owed::Returned(result) => Reply::Return(result),
            Owed::Nothing | Owed::Result => Reply::Resume,
        };
        if self.host.runs_free() {
            if near {
                (self.aways).keep(thread, &known, place, (Doing::Code, true));
                if let Some(reply) = known.answers(self.host.host_thread_pages(), reply) {
                    known.channel.reply_near(reply);
                }
                drop(known);
                return self.stay(processor, thread, &whose, registers, waiting);
            }
            (self.aways).keep(thread, &known, place, (Doing::Code, false));
            // Before it has its answer, as [`Channel::let_go`] does it.
            known.channel.will_ring();
            if let Some(reply) = known.answers(self.host.host_thread_pages(), reply) {
                known.channel.reply(reply);
            }
            self.running().remove(&processor);
            return Left::Away;
        }
        let mut given = BTreeMap::new();
        let why = known.runs(processor, reply, registers, |known, from| {
            !known.has_turn() && self.gives_piece(space, from, &mut given, || known.apply())
        });
        self.running().remove(&processor);
        why
    }

    /// Has the process of `space` be given the 64 KiB of the kernel's memory from byte `from`, for the
    /// kernel's code in its compartment, and keep them. `apply` has the thread that waits for them
    /// apply what is queued. `given` is what that thread was given since its code ran on: the number
    /// of each piece ([`Pool::piece`]), by where it is.
    ///
    /// `false` when there is no such piece, or its process cannot have it. So it is when the thread
    /// had the very piece and asks again: it would reach for it without end. A piece that went before the
    /// thread was answered, as each does that the kernel gives a part of back to the host, is no such reason:
    /// it is given the next.
    fn gives_piece(
        &self,
        space: u64,
        from: u64,
        given: &mut BTreeMap<u64, u64>,
        apply: impl Fn() -> bool,
    ) -> bool {
        let Some(memory) = self.memory.get() else {
            return false;
        };
        self.asked_for.fetch_add(1, Ordering::Relaxed);
        let whole = from % VIEW == 0;
        let from = memory.start_of(from);
        let made = || {
            (whole && from < memory.inside_len())
                .then(|| memory.piece(from))
                .flatten()
                .map(|(_, made)| made)
        };
        let Some(space) = self.space(space) else {
            return false;
        };
        // Each time round there is another piece, which the kernel put in the place of the one before.
        while let Some(piece) = made() {
            if given.insert(from, piece) == Some(piece) {
                self.not_found(from);
                return false;
            }
            {
                let mut space = locked(&space);
                space.wants(from, true);
                space.wants_beside(from);
            }
            if !follow(&space, false, |_| true, |_| apply()) {
                return false;
            }
            let Some(guest) = locked(&space).guest.clone() else {
                return false;
            };
            if guest.holds_piece(memory, from) {
                guest.piece_kept(from);
                return true;
            }
            // One that went meanwhile is no fault of anybody's, and the thread is given the one there is now.
            if made() == Some(piece) {
                self.not_found(from);
                return false;
            }
        }
        false
    }

    /// The kernel's code in a compartment did not find the piece from byte `from`, which is there.
    /// The kernel's process goes on with that work each time, which is right and slow.
    fn not_found(&self, from: u64) {
        let times = self.not_found.fetch_add(1, Ordering::Relaxed) + 1;
        if times.is_power_of_two() {
            eprintln!(
                "the kernel's code in a program's compartment did not find the kernel's memory at \
                 {from:#x}: {times} times so far"
            );
        }
    }

    /// How often a thread left the kernel's code in its compartment to ask for a piece of the kernel's
    /// memory that its process did not have.
    pub fn pieces_asked_for(&self) -> u64 {
        self.asked_for.load(Ordering::Relaxed)
    }

    /// How often the kernel's code in a compartment did not find a piece of the kernel's memory that
    /// is there.
    pub fn pieces_not_found(&self) -> u64 {
        self.not_found.load(Ordering::Relaxed)
    }

    /// Stays near `thread`, which runs on after its answer and is `whose`, until it asks. It is kept
    /// among those that were let go all the while, and not held, for whoever asks about it: nobody
    /// says a word to it that it would not hear.
    fn stay(
        &self,
        processor: usize,
        thread: u64,
        whose: &Mutex<Thread<H::Process>>,
        registers: &mut Registers,
        waiting: &AtomicU64,
    ) -> Left {
        let channel = locked(whose).channel.clone();
        let stayed = channel.stay(|| waiting.load(Ordering::SeqCst) != 0);
        self.running().remove(&processor);
        let mut known = locked(whose);
        match stayed {
            Stayed::Asked => {
                self.aways.over(thread);
                known.came_back_away(registers)
            }
            Stayed::Broken => Left::RunsOn,
            Stayed::Waits => self.go(thread, &mut known, registers),
        }
    }

    /// Lets `thread` go, which a processor was near until now. What it asked meanwhile is taken.
    fn go(&self, thread: u64, known: &mut Thread<H::Process>, registers: &mut Registers) -> Left {
        if let Some(away) = locked(&self.aways.held).threads.get_mut(&thread) {
            // The processor's time until now is counted as the thread's, whatever it did.
            away.counted = away.since.elapsed();
            away.since += away.counted;
            away.near = false;
        }
        if known.channel.go() {
            return Left::Away;
        }
        self.aways.over(thread);
        known.came_back_away(registers)
    }

    fn running(&self) -> MutexGuard<'_, Running<H::Process>> {
        locked(&self.running)
    }

    /// Whether the code of a thread of `guest` runs, or is about to, but for the one on `processor`. One that sleeps
    /// in its processor's place is out of its code: it applies what is queued before it runs on.
    fn runs_beside(&self, guest: &Arc<H::Process>, processor: usize) -> bool {
        // In this order: a thread is let go before its processor is another's.
        (self.running().iter()).any(|(&at, (its, _, channel))| {
            at != processor && Arc::ptr_eq(its, guest) && channel.runs_its_code()
        }) || self.aways.has(guest)
    }

    /// Has the process of `space` apply every change queued for it. `false` when it is gone: none of its
    /// threads reads or writes anything any more, so the pages it had are for whoever comes next.
    fn applied(&self, space: u64) -> bool {
        let Some(space) = self.space(space) else {
            return false;
        };
        follow(&space, true, |_| true, settled)
    }

    /// As [`Guests::applied`], for pieces of the kernel's memory that went whole, which the process of `space` is to
    /// let go of. Nobody waits for the end of one that was told to end: a piece that comes in their place has a
    /// section of its own, and what the process still has is the old one, which goes with it.
    fn lets_go(&self, space: u64) {
        if let Some(space) = self.space(space) {
            follow(&space, true, |_| true, |guest| guest.settle());
        }
    }

    /// As [`Guests::applied`], by `thread`, which waits in the kernel. `false` when the thread is
    /// not the space's, or is gone.
    fn applied_by(&self, thread: u64, space: u64) -> bool {
        let Some((_, known)) = self.thread(thread).filter(|&(whose, _)| whose == space) else {
            return false;
        };
        let known = locked(&known);
        // One that was let go waits for nothing the kernel says: what it asks next would be lost.
        if self.aways.let_go(thread) {
            return false;
        }
        (self.space(space)).is_some_and(|space| follow(&space, true, |_| true, |_| known.apply()))
    }

    /// The pages from `at` for `pages` pages as `space` is to have them at `guest`: each run
    /// with where it begins, how many pages it has, and whether they are the process's own. A page
    /// whose bytes are lost is in none: the kernel has yet to fill it. The caller has claimed the
    /// pages.
    fn placed(&self, space: u64, guest: u64, pages: u64, at: u64) -> Placed {
        let Some(owners) = self.owners.get() else {
            return (vec![(at, pages, false)], Vec::new());
        };
        // A space with no process yet has nowhere to put a page: what the kernel writes for a
        // program before it runs stays in the kernel's memory.
        let (has_process, held) = (self.space(space)).map_or((false, false), |it| {
            let it = locked(&it);
            (it.guest.is_some(), it.held)
        });
        // The new ones are the process's from here on.
        let mut its_new = vec![false; pages as usize];
        if has_process {
            for (page, its) in (0..pages).zip(&mut its_new) {
                let guest = guest + page * PAGE;
                *its = owners.from_new(at + page * PAGE, Owner::Space { space, guest });
            }
        }
        let here: Vec<u64> = (0..pages)
            .map(|page| at + page * PAGE)
            .filter(|&at| match owners.of(at) {
                Owner::Kernel => false,
                Owner::New => true,
                Owner::Lost => false,
                Owner::Space { space: whose, .. } => whose != space,
            })
            .collect();
        let fresh = self.bring_pages(owners, &here, None);
        let mut new: Option<(u64, u64)> = None;
        for (at, its) in (0..pages).map(|page| at + page * PAGE).zip(&its_new) {
            match (*its, &mut new) {
                (true, Some((_, pages))) => *pages += 1,
                (true, None) => new = Some((at, 1)),
                (false, _) => {
                    if let Some((first, pages)) = new.take() {
                        self.leave(first, pages);
                    }
                }
            }
        }
        if let Some((first, pages)) = new {
            self.leave(first, pages);
        }
        let mut runs: Vec<(u64, u64, bool)> = Vec::new();
        for page in 0..pages {
            let at = at + page * PAGE;
            let owner = owners.of(at);
            if owner == Owner::Lost {
                continue;
            }
            if its_new[page as usize] {
                self.shut(at, 1, true);
            }
            let own = owner != Owner::Kernel;
            if own {
                let guest = guest + page * PAGE;
                // A page of its own that it has at another address too goes into the kernel's
                // memory, where both are.
                if matches!(owner, Owner::Space { guest: was, .. } if was != 0 && was != guest) {
                    owners.double(at);
                }
                owners.set(at, Owner::Space { space, guest });
            }
            if held && (!own || owners.is_double(at)) {
                owners.hold(at);
            }
            match runs.last_mut() {
                Some((first, pages, last)) if *last == own && *first + *pages * PAGE == at => {
                    *pages += 1
                }
                _ => runs.push((at, 1, own)),
            }
        }
        (runs, fresh)
    }

    /// Moves the pages of its own that the kernel put in its memory for `space` before its
    /// process started into that process's memory, and has the queued changes map them from
    /// there. The caller holds the space, whose process is there now, and claimed the pages
    /// before: one it did not stays in the kernel's memory.
    ///
    /// On a host whose processes have no memory of their own for a page their guest does not map
    /// yet ([`Host::OWN_UNPLACED`]), the queued changes map the pages from the kernel's memory and
    /// the process moves them into its own after. Returns those pages: once the caller lets go of
    /// the space, it lets go of the kernel's copy of them ([`Guests::let_go_homed`]).
    #[must_use]
    fn adopt(&self, space: u64, its: &mut Space<H>, claim: Option<&Claim<'_>>) -> Vec<u64> {
        let early = std::mem::take(&mut its.early);
        its.copied.clear();
        let (Some(owners), Some(memory), Some(guest)) =
            (self.owners.get(), self.memory.get(), its.guest.clone())
        else {
            return Vec::new();
        };
        let mut moved: BTreeMap<u64, u64> = BTreeMap::new();
        for (place, at) in early {
            if !claim.is_some_and(|it| it.has(at))
                || owners.of(at) != Owner::Kernel
                || !owners.ready(at)
            {
                continue;
            }
            if H::OWN_UNPLACED {
                let mut page = vec![0u8; PAGE as usize];
                if memory.read(at, &mut page).is_err() || guest.own_write(at, place, &page).is_err()
                {
                    continue;
                }
            }
            owners.set(
                at,
                Owner::Space {
                    space,
                    guest: place,
                },
            );
            moved.insert(at, place);
            #[cfg(feature = "settle-dump")]
            self.pages_done
                .note("goes to a process that begins", at, 1, space);
        }
        if moved.is_empty() {
            return Vec::new();
        }
        if !H::OWN_UNPLACED {
            // Behind the changes that map them: pages that lie together go in one change.
            let mut runs: Vec<(u64, u64, u64)> = Vec::new();
            for (&at, &place) in &moved {
                match runs.last_mut() {
                    Some((first, guest, pages))
                        if *first + *pages * PAGE == at && *guest + *pages * PAGE == place =>
                    {
                        *pages += 1;
                    }
                    _ => runs.push((at, place, 1)),
                }
            }
            for (at, guest, pages) in runs {
                its.change(Change::Home {
                    guest,
                    pages,
                    at,
                    own: at,
                });
            }
            return moved.into_keys().collect();
        }
        let late = std::mem::take(&mut its.late);
        for change in late {
            let Change::Map {
                guest: place,
                pages,
                at,
                access,
            } = change
            else {
                its.late.push_back(change);
                continue;
            };
            let mut first = 0;
            while first < pages {
                let own =
                    |page: u64| moved.get(&(at + page * PAGE)) == Some(&(place + page * PAGE));
                let kind = own(first);
                let mut end = first + 1;
                while end < pages && own(end) == kind {
                    end += 1;
                }
                let (guest, pages, at) = (place + first * PAGE, end - first, at + first * PAGE);
                its.late.push_back(match kind {
                    true => Change::MapOwn {
                        guest,
                        pages,
                        at,
                        own: at,
                        access,
                    },
                    false => Change::Map {
                        guest,
                        pages,
                        at,
                        access,
                    },
                });
                first = end;
            }
        }
        for &at in moved.keys() {
            // The bytes are in the process now; the kernel has them brought when it touches them.
            let _ = memory.discard(at, PAGE);
            self.shut(at, 1, true);
        }
        Vec::new()
    }

    /// Claims the pages that [`Guests::adopt`] is to move for `space`, if there are any.
    fn claim_early(&self, space: &Mutex<Space<H>>) -> Option<Claim<'_>> {
        let early: Vec<u64> = (locked(space).early.iter()).map(|&(_, at)| at).collect();
        (!early.is_empty()).then(|| self.moves.claim_all(early, PAGE))
    }

    /// Lets go of the kernel's copy of the pages that [`Guests::adopt`] had the process of `space`
    /// move into its own memory, once the process has. The caller has claimed them and does not
    /// hold the space.
    fn let_go_homed(&self, space: u64, homed: Vec<u64>) {
        if homed.is_empty() {
            return;
        }
        let Some(memory) = self.memory.get() else {
            return;
        };
        // A process that is gone took its pages with it, and needs the kernel's copy no more.
        self.applied(space);
        for at in homed {
            self.let_go_of(memory, at);
            self.shut(at, 1, true);
        }
    }

    /// Lets go of the kernel's copy of the pages at `copies`, which the process of `space` took into its
    /// own memory or is about to ([`Guests::copy_into`]).
    fn let_go_copies(&self, space: u64, mut copies: Vec<u64>) {
        let Some(owners) = self.owners.get().filter(|_| !copies.is_empty()) else {
            return;
        };
        // While they are claimed no other copy is made there, and one that was made meanwhile is taken
        // with the changes that are queued. A page that the kernel freed since is its own.
        let _claim = self.moves.claim_all(copies.iter().copied(), PAGE);
        self.applied(space);
        if let Some(space) = self.space(space) {
            let mut space = locked(&space);
            copies.iter().for_each(|at| _ = space.copying.remove(at));
        }
        copies.retain(
            |&at| matches!(owners.of(at), Owner::Space { space: whose, .. } if whose == space),
        );
        self.let_go_homed(space, copies);
    }

    /// Has the bytes of the pages at `pages` be in the kernel's memory. Those that went with their
    /// process are [`Owner::Lost`] after it. The caller has claimed the pages. `thread` waits in the
    /// kernel, if any, and is asked first.
    ///
    /// Returns those that were new and are zeros in the kernel's memory now.
    fn bring_pages(&self, owners: &Owners, pages: &[u64], thread: Option<u64>) -> Vec<u64> {
        let mut coming: Vec<(u64, u64, u64)> = Vec::new();
        let mut fresh = Vec::new();
        // Pages that lie together for both sides, with the space that has them: they come in one
        // change, which costs little more than one page does.
        let mut runs: Vec<(u64, u64, u64, u64)> = Vec::new();
        for &at in pages {
            let mut owner = owners.of(at);
            if owner == Owner::New {
                self.zero(at);
                if owners.from_new(at, Owner::Kernel) {
                    #[cfg(feature = "settle-dump")]
                    self.pages_done
                        .note("new, and zeros in the kernel's memory", at, 1, 0);
                    fresh.push(at);
                    continue;
                }
                owner = owners.of(at);
            }
            match owner {
                Owner::Kernel | Owner::Lost | Owner::New => {}
                Owner::Space { space, guest } => {
                    self.ready(at, PAGE);
                    self.shut(at, 1, false);
                    owners.written(at);
                    match runs.last_mut() {
                        Some((whose, from, pages, first))
                            if *whose == space
                                && *from + *pages * PAGE == guest
                                && *first + *pages * PAGE == at =>
                        {
                            *pages += 1;
                        }
                        _ => runs.push((space, guest, 1, at)),
                    }
                    coming.push((at, space, guest));
                }
            }
        }
        for (space, guest, pages, at) in runs {
            if let Some(space) = self.space(space) {
                let mut space = locked(&space);
                // The process has the page from the kernel's memory where it is mapped.
                if space.held {
                    (0..pages).for_each(|page| owners.hold(at + page * PAGE));
                }
                space.change(Change::Bring {
                    guest,
                    pages,
                    at,
                    own: at,
                });
            }
        }
        #[cfg(feature = "settle-dump")]
        let _reached = (!coming.is_empty()).then(|| self.reached.brought());
        #[cfg(feature = "settle-dump")]
        for (_, space, _) in &coming {
            self.bursts.brought(*space);
        }
        let asked: BTreeSet<u64> = coming.iter().map(|&(_, space, _)| space).collect();
        let gone: BTreeSet<u64> = (asked.into_iter())
            .filter(|&space| {
                !thread.is_some_and(|thread| self.applied_by(thread, space)) && !self.applied(space)
            })
            .collect();
        for (at, space, guest) in coming {
            // What was in the memory of a process that ended by itself went with it, unless it was
            // stopped with its memory there. The kernel fills a lost page before anybody has it again.
            let lost = gone.contains(&space) && !self.read_out(space, at, guest);
            if lost {
                self.zero(at);
            }
            owners.set(at, if lost { Owner::Lost } else { Owner::Kernel });
            #[cfg(feature = "settle-dump")]
            {
                let what = if lost {
                    "lost with its process"
                } else {
                    "brought"
                };
                self.pages_done.note(what, at, 1, space);
            }
        }
        fresh
    }

    /// Every space there is, by its number.
    fn all_spaces(&self) -> Vec<(u64, Arc<Mutex<Space<H>>>)> {
        (self.held().spaces.iter())
            .map(|(&number, space)| (number, space.clone()))
            .collect()
    }

    /// The space that `guest` is the process of now.
    fn space_of(&self, guest: &Arc<H::Process>) -> Option<(u64, Arc<Mutex<Space<H>>>)> {
        loop {
            let passed = self.files_passed.load(Ordering::SeqCst);
            let found = self.all_spaces().into_iter().find(|(_, space)| {
                (locked(space).guest.as_ref()).is_some_and(|its| Arc::ptr_eq(its, guest))
            });
            // One that went on meanwhile may have been in neither of the two as each was looked at.
            if found.is_some() || self.files_passed.load(Ordering::SeqCst) == passed {
                return found;
            }
        }
    }

    /// Returns once `guest` has nothing mapped of `file`, whose pages the kernel took from it. It lets go of
    /// them as it applies that, in whatever space it is by then: it may go on with another program, and with
    /// one more after that. Or its space is closed. Then it ends, or it lets go of every file for the next child
    /// and lives on, so its end is nothing to wait for.
    fn lets_go_of(&self, guest: &Arc<H::Process>, file: u32) {
        loop {
            let Some((number, space)) = self.space_of(guest) else {
                // The last one: it may have been the process of a child before this one, and been in here.
                let closed = (self.held().ending.iter().rev())
                    .find(|it| it.of.as_ptr() == Arc::as_ptr(guest))
                    .map(|it| (it.end.clone(), it.process));
                // Without one it is through with that already.
                if let Some((end, process)) = closed {
                    let _waits = process.map(|process| noted(process, Wait::Empty));
                    end.wait();
                }
                return;
            };
            if self.applied(number) {
                let mut space = locked(&space);
                if !(space.guest.as_ref()).is_some_and(|its| Arc::ptr_eq(its, guest)) {
                    // Whoever has it next has the file among those that go.
                    continue;
                }
                // Each handle is taken back once, by whoever takes it out of here.
                space.going.retain(|&(here, theirs)| {
                    if here == file {
                        guest.take_file(theirs);
                    }
                    here != file
                });
                return;
            }
            if !H::HOLDS_FILES_TO_ITS_END {
                return;
            }
            // It did not apply it where it still is, so it ends: the host ended it, or this side had it ended.
            // The space itself does not tell: one that is being closed has its process for a moment after nobody
            // finds it any more, and that one may live on.
            if (self.space_of(guest)).is_some_and(|(now, _)| now == number) {
                End::of(&**guest).wait();
                return;
            }
        }
    }

    /// A page came from the process of `space`. When `thread` is another process's and waits because it
    /// touched a page, its process has that one next. What it woke itself for that, as it asked, waited
    /// for less time than the page took to come, and sleeps again.
    fn shown_soon(&self, thread: u64, space: u64) {
        let Some((its, known)) = self.thread(thread).filter(|&(its, _)| its != space) else {
            return;
        };
        // In a call it only has the kernel read or write the page.
        // Whoever holds the thread now is no reason to wait: this only saves time.
        if !(known.try_lock()).is_ok_and(|known| matches!(known.owed, Owed::Nothing)) {
            return;
        }
        if let Some(guest) = self.process_of(its) {
            guest.changes_soon();
        }
    }

    /// Copies the page at `at`, which the process of `space` has as its own and its guest at `guest`,
    /// into the kernel's memory from outside. `false` unless the process was stopped for good, which does
    /// that itself no more, and has the page.
    fn read_out(&self, space: u64, at: u64, guest: u64) -> bool {
        let process = self.process_of(space).filter(|it| it.halted());
        let (Some(process), Some(memory)) = (process, self.memory.get()) else {
            return false;
        };
        let mut page = [0; PAGE as usize];
        (self.own_place(space, at))
            .is_some_and(|own| process.own_read(own, guest, &mut page).is_ok())
            && memory.write(at, &page).is_ok()
    }

    /// `thread`, when it waits for what the kernel says. One that was let go does not: what it asks
    /// next would be lost.
    fn asked(&self, thread: u64) -> Option<Arc<Mutex<Thread<H::Process>>>> {
        let (_, known) = self.thread(thread)?;
        (!self.aways.let_go(thread)).then_some(known)
    }

    /// Has the process of `thread`, which waits in the kernel, have the pieces of the kernel's
    /// memory that hold the `len` bytes from `at` while `ask` has it read or write them itself.
    /// `None` when the thread or its process is gone, or when `ask` says so.
    fn reaching<T>(
        &self,
        thread: u64,
        at: u64,
        len: u64,
        ask: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let (space, _) = self.thread(thread)?;
        let end = at.saturating_add(len).min(self.memory.get()?.len());
        let its = self.space(space)?;
        let pieces = || (at - at % VIEW..end).step_by(VIEW as usize);
        {
            let mut its = locked(&its);
            // The process is given a piece as a page of it is mapped there; the pages are not
            // mapped, so a change that maps none brings each piece.
            pieces().for_each(|piece| its.wants(piece, false));
        }
        let asked = (self.applied_by(thread, space)).then(ask).flatten();
        let mut its = locked(&its);
        pieces().for_each(|piece| its.done_with(piece));
        asked
    }

    /// Takes the memory of the `pages` pages of `run`, which are free, out of the kernel's memory. A
    /// driver of the host's that still holds one holds what no program has any more, and the page
    /// that is used next is a new one of the host's: a hole in the pool's file takes a page out of
    /// the file however many hold it ([`Pool::pages_alone`]).
    fn orphan(&self, (at, pages): (u64, u64)) {
        let Some(memory) = self.memory.get() else {
            return;
        };
        if let Err(why) = memory.discard(at, pages * PAGE) {
            // Another program must not have memory that a driver may write to for this one.
            eprintln!("memory that a device may still use could not be taken back: {why}");
            std::process::abort();
        }
    }

    /// The process of `space`, when the kernel's process may read and write its own pages in its
    /// memory ([`Space::own_reachable`]). The caller has claimed the one it means.
    fn reachable(&self, space: u64) -> Option<Arc<H::Process>> {
        let space = self.space(space)?;
        let space = locked(&space);
        space.own_reachable().then(|| space.guest.clone()).flatten()
    }

    /// As [`Guests::reachable`], and first has the process apply what it was told to give back, if that
    /// is all that is in the way. A process at rest does so for nobody else, and its pages would be out
    /// of reach for as long as it rests.
    fn reach(&self, space: u64) -> Option<Arc<H::Process>> {
        self.reachable(space)
            .or_else(|| self.applied(space).then(|| self.reachable(space)).flatten())
    }

    /// Has `act` read or write the `pages` of its own that the process `guest` of `space` has: each by
    /// where it is in the pool, and where the kernel last mapped it. The caller has claimed them.
    ///
    /// Where such pages move, the process first applies the changes that move one of these or what
    /// is where the kernel mapped it, if any wait, and none is queued until `act` returns: it would
    /// find another page there, or the zeros of an address that a page has just left.
    fn at_rest(
        &self,
        space: u64,
        guest: &Arc<H::Process>,
        pages: &[(u64, u64)],
        mut act: impl FnMut(&H::Process) -> bool,
    ) -> bool {
        if !H::OWN_MOVES {
            return pages.iter().all(|&(at, _)| self.copied(space, at, 1)) && act(guest);
        }
        // What it has applied by the count here: its own count is in memory it can write, and
        // would keep this waiting for as long as it likes.
        let mut known = None;
        loop {
            let Some(its) = self.space(space) else {
                return false;
            };
            let its = locked(&its);
            let Some(guest) = its.guest.clone() else {
                return false;
            };
            if !its.passing {
                if !its.own_reachable() {
                    return false;
                }
                // One that was stopped for good applied what was queued then, and applies nothing after.
                let mut pages = pages.iter();
                if guest.halted() || !pages.any(|&(at, placed)| its.moves_own(at, placed, known)) {
                    return act(&guest);
                }
            }
            // Each late change takes at least one record.
            let queued = its.queue.as_ref().map(Changes::written);
            let queued = queued.map(|queued| queued.wrapping_add(its.late.len() as u64));
            drop(its);
            if !self.applied(space) {
                return false;
            }
            known = queued;
        }
    }

    /// Has the process of `space` make the copies that wait and that its own pages from `at` are the
    /// copy or the original in ([`Change::Copy`]): the one has no bytes before, and the other's may
    /// not change. `false` when the process is gone. The caller has claimed the pages, so none is
    /// copied anew meanwhile.
    fn copied(&self, space: u64, at: u64, pages: u64) -> bool {
        if !H::OWN_UNPLACED {
            return true;
        }
        let waits = self
            .space(space)
            .map(|its| locked(&its).copies_own(at, pages));
        match waits {
            Some(true) => self.applied(space),
            waits => waits.is_some(),
        }
    }

    /// The first bytes of a run ([`Spaces::own_run`]) in one step, where the pages of a process move.
    /// Whoever has a change for the process waits meanwhile, so there are [`RUN_PAGES`] at most. 0
    /// when they are to be done one by one.
    ///
    /// # Safety
    ///
    /// As [`Spaces::own_run`].
    unsafe fn moving_run(&self, at: u64, bytes: *mut u8, len: u64, write: bool) -> u64 {
        let Some(owners) = self.owners.get() else {
            return 0;
        };
        let page = at - at % PAGE;
        let end = (at + len).min(page + RUN_PAGES as u64 * PAGE);
        let _claim = self.moves.claim(page, end.div_ceil(PAGE) * PAGE - page);
        let Owner::Space { space, .. } = owners.of(page) else {
            return 0;
        };
        let mut pages = [(0, 0); RUN_PAGES];
        let mut count = 0;
        for one in (page..end).step_by(PAGE as usize) {
            match owners.of(one) {
                Owner::Space {
                    space: whose,
                    guest,
                } if whose == space => pages[count] = (one, guest),
                _ => break,
            }
            count += 1;
        }
        let Some(guest) = self.reachable(space) else {
            return 0;
        };
        let len = (end.min(page + count as u64 * PAGE) - at) as usize;
        let mut done = 0;
        self.at_rest(space, &guest, &pages[..count], |guest| {
            done = if write {
                // SAFETY: the caller's contract.
                guest.own_write_run(at, unsafe { std::slice::from_raw_parts(bytes, len) })
            } else {
                // SAFETY: the caller's contract.
                guest.own_read_run(at, unsafe { std::slice::from_raw_parts_mut(bytes, len) })
            };
            done != 0
        });
        done as u64
    }

    /// Puts a copy of the page at `from` into the page at `to` of the kernel's memory, in the
    /// memory of the process of `space`, where `to` is that process's own from then on. A space
    /// with no process yet keeps `to` in mind as its own, and the kernel makes the copy in its
    /// memory. `false` when the host did not make it. The caller has claimed both for `space`.
    ///
    /// A process that takes the copy out of the kernel's memory itself ([`Host::OWN_UNPLACED`]) has
    /// done so once this returns, unless it does `later`: then the caller has the kernel's copy let go
    /// of ([`Guests::let_go_copies`]).
    fn copy_into(&self, to: u64, from: u64, space: u64, later: bool) -> bool {
        #[cfg(feature = "settle-dump")]
        {
            self.pages_done.note("is copied", from, 1, space);
            self.pages_done.note("is to be a copy", to, 1, space);
        }
        #[cfg(feature = "settle-dump")]
        let _reached = self.reached.copy(to == from);
        let (Some(owners), Some(memory)) = (self.owners.get(), self.memory.get()) else {
            return false;
        };
        // A page of a host file is read where the file is shown, which the kernel does.
        if to % PAGE != 0 || from % PAGE != 0 || to >= memory.len() || from >= memory.len() {
            return false;
        }
        // A new page has nothing in the kernel's memory, and the kernel has no memory put there for the
        // copy: it is the process that makes it, or nobody.
        let new = owners.of(to) == Owner::New;
        let theirs = matches!(owners.of(from), Owner::Space { space: whose, .. } if whose == space);
        if new && !(theirs && (H::OWN_COPIES || H::OWN_UNPLACED)) {
            return false;
        }
        if !new && owners.of(to) != Owner::Kernel || !owners.ready(to) {
            return false;
        }
        let Some(its) = self.space(space) else {
            return false;
        };
        {
            let mut its = locked(&its);
            if its.guest.is_none() {
                if !new {
                    its.copied.insert(to);
                }
                return false;
            }
        }
        // Whatever either page is used for next is queued behind the copy, or waits for it
        // ([`Space::moves_own`]).
        if H::OWN_COPIES
            && matches!(owners.of(from), Owner::Space { space: whose, .. } if whose == space)
        {
            locked(&its).change(Change::Copy { at: to, from });
            owners.set(to, Owner::Space { space, guest: 0 });
            // The kernel took it for this copy.
            owners.unwritten(to);
            self.leave(to, 1);
            self.shut(to, 1, true);
            return true;
        }
        let Some(guest) = self.reachable(space) else {
            return false;
        };
        // The same where a page has its place whether it is mapped or not. The process could not go
        // on without memory for the copy, so the host is asked for that first. Whoever reads or
        // writes either page before the process made the copy waits for it ([`Guests::copied`]).
        if H::OWN_UNPLACED
            && matches!(owners.of(from), Owner::Space { space: whose, .. } if whose == space)
        {
            {
                #[cfg(feature = "settle-dump")]
                let _given = self.reached.given();
                if guest.own_have(to).is_err() {
                    return false;
                }
            }
            locked(&its).change(Change::Copy { at: to, from });
            owners.set(to, Owner::Space { space, guest: 0 });
            owners.unwritten(to);
            self.leave(to, 1);
            self.shut(to, 1, true);
            return true;
        }

        let mut page = vec![0u8; PAGE as usize];
        let read = match owners.of(from) {
            Owner::New => true,
            Owner::Lost => false,
            Owner::Kernel => {
                self.ready(from, PAGE);
                // SAFETY: the page is the kernel's, committed, and held by the kernel for the
                // copy; whoever else writes it races as the kernel's own copy would.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        memory.address(from),
                        page.as_mut_ptr(),
                        page.len(),
                    )
                };
                true
            }
            Owner::Space {
                space: whose,
                guest: placed,
            } => (self.reachable(whose).zip(self.own_place(whose, from))).is_some_and(
                |(its, place)| {
                    self.at_rest(whose, &its, &[(from, placed)], |its| {
                        its.own_read(place, placed, &mut page).is_ok()
                    })
                },
            ),
        };
        if !read {
            return false;
        }
        if !H::OWN_UNPLACED {
            // The copy goes into the kernel's page, which the process then moves into its own
            // memory, and the kernel lets go of it.
            self.ready(to, PAGE);
            // SAFETY: the page is the kernel's, committed, and nobody else has it yet.
            unsafe { std::ptr::copy_nonoverlapping(page.as_ptr(), memory.address(to), page.len()) };
            {
                let mut its = locked(&its);
                its.change(Change::Home {
                    guest: 0,
                    pages: 1,
                    at: to,
                    own: to,
                });
                if later {
                    its.copying.insert(to);
                }
            }
            if !later && !self.applied(space) {
                return false;
            }
            owners.set(to, Owner::Space { space, guest: 0 });
            if later {
                return true;
            }
            self.let_go_of(memory, to);
            self.shut(to, 1, true);
            return true;
        }
        // A new page is not there yet. Asked for first, as a write that finds none is lost.
        if guest.own_have(to).is_err() || guest.own_write(to, 0, &page).is_err() {
            return false;
        }
        // Where the process has it is said when the kernel maps it ([`Guests::placed`]).
        owners.set(to, Owner::Space { space, guest: 0 });
        // The kernel took it for this copy, unless it is the page itself that moves.
        if to != from {
            owners.unwritten(to);
        }
        self.leave(to, 1);
        self.shut(to, 1, true);
        true
    }

    /// Whether the process of `space` takes the page at `at` out of the kernel's memory, and may not
    /// have done so yet ([`Guests::copy_into`]).
    fn takes_later(&self, space: u64, at: u64) -> bool {
        (self.space(space)).is_some_and(|space| locked(&space).copying.contains(&at))
    }

    /// Copies a page for a thread of `space`, which is not told to go on before the kernel let go of
    /// what [`Guests::takes_later`] says of it.
    fn copy_before_it_runs(&self, to: u64, from: u64, space: u64) -> bool {
        // Whoever changes the process's memory from outside is asked once, for the copy and for where
        // the kernel maps it next.
        let later = H::OUTSIDE && !H::OWN_UNPLACED;
        let _claim = self.moves.claim_into(space, to, from, PAGE);
        self.copy_into(to, from, space, later)
    }

    /// Copies a page for the thread `_known` of `space` ([`Spaces::own_copy`]).
    #[cfg(not(feature = "settle-dump"))]
    fn copy_for_thread(
        &self,
        to: u64,
        from: u64,
        space: u64,
        _known: &Mutex<Thread<H::Process>>,
    ) -> bool {
        self.copy_before_it_runs(to, from, space)
    }

    /// Copies a page for the thread `known` of `space` ([`Spaces::own_copy`]), and counts it.
    #[cfg(feature = "settle-dump")]
    fn copy_for_thread(
        &self,
        to: u64,
        from: u64,
        space: u64,
        known: &Mutex<Thread<H::Process>>,
    ) -> bool {
        use crate::spent_since::Copied;
        let whose = self.owners.get().map(|owners| owners.of(from));
        let began = std::time::Instant::now();
        let done = self.copy_before_it_runs(to, from, space);
        let took = began.elapsed();
        let how = match whose {
            _ if !done => Copied::Not,
            Some(Owner::Space { space: whose, .. }) if whose == space => Copied::Own,
            _ if from == to => Copied::MovedIn,
            _ => Copied::Other,
        };
        let (guest, channel) = {
            let known = locked(known);
            (known.guest.clone(), known.channel.clone())
        };
        let copier = crate::spent_since::Copier::of(&channel, guest.passes());
        let said = (self.bursts).copied(space, how, took, copier, || {
            (guest.host_id(), channel.counts().guest_thread)
        });
        if !said.is_empty() {
            eprint!("{said}");
        }
        done
    }

    /// Gives the host back what the `pages` pages from `at` hold in the kernel's memory, as their
    /// bytes are in a process's from now on. The kernel may have used them for something else before,
    /// and a page it frees goes to the host only with a large free block around it: what it wrote there
    /// would be held beside the process's page for as long as the process has it. The host is asked
    /// for those that were written there since it was last.
    fn leave(&self, at: u64, pages: u64) {
        if let (Some(memory), Some(owners)) = (self.memory.get(), self.owners.get()) {
            owners.empty(at, pages, |at, pages| {
                #[cfg(feature = "settle-dump")]
                (self.pages_done).note(
                    "the host has the kernel's page, as it is elsewhere",
                    at,
                    pages,
                    0,
                );
                #[cfg(feature = "settle-dump")]
                {
                    let mut held = vec![0; pages as usize];
                    memory.pages_held(at, &mut held);
                    crate::spent_since::emptied(&held);
                }
                #[cfg(feature = "settle-dump")]
                let _emptied = self.reached.emptied();
                // A host that does not take them back holds them until they are the kernel's again.
                memory.empty(at, pages * PAGE).is_ok()
            });
        }
    }

    /// Writes zeros to the page at `at` in the kernel's memory.
    fn zero(&self, at: u64) {
        self.ready(at, PAGE);
        if let Some(owners) = self.owners.get() {
            owners.written(at);
        }
        if let Some(memory) = self.memory.get() {
            // SAFETY: the page is one of the kernel's, was just committed, and nobody has its
            // bytes yet.
            unsafe { memory.address(at).write_bytes(0, PAGE as usize) };
        }
    }

    /// Has the `len` bytes from `at` be there for a process, whose touch of them nobody answers.
    fn ready(&self, at: u64, len: u64) {
        if let Some(memory) = self.memory.get().filter(|it| at < it.len()) {
            // A host that has no more to give refuses the process's touch, which ends it.
            let _ = memory.commit(at, len.min(memory.len() - at));
        }
    }

    /// Lets go of the kernel's copy of the page at `at`, whose bytes a process has in its own memory
    /// now. When that was the last page in use of its piece of the pool, the processes that were
    /// given the piece let go of it too: the host has its memory back only then.
    fn let_go_of(&self, memory: &Pool, at: u64) {
        #[cfg(feature = "settle-dump")]
        (self.pages_done).note("the host has the kernel's copy", at, 1, 0);
        if let Ok(gone) = memory.give_back(at, PAGE) {
            if !gone.is_empty() {
                self.pieces_gone(&gone);
            }
        }
    }

    /// In a debug build, has the kernel fault when it touches pages whose bytes are in a
    /// process and that it did not have brought.
    fn shut(&self, at: u64, pages: u64, shut: bool) {
        if !cfg!(debug_assertions) {
            return;
        }
        // The kernel's code in a process takes a page back without a word to the host, where each page of a
        // process's own has its place: nobody would open it again.
        if shut && self.inside.load(Ordering::Relaxed) && self.places.get().is_none() {
            return;
        }
        if let Some(memory) = self.memory.get() {
            H::shut(memory, at, pages * PAGE, shut)
                .expect("the host changes the access of a page of the kernel's memory");
        }
    }
}

/// What [`slotted`] did with a change.
struct Slotted {
    /// The whole change went into the queue.
    all: bool,
    /// How many changes the queue had after the last one that gave back pages of the process's
    /// own, if one did.
    dropped: Option<u64>,
}

/// Puts `change` into `queue`, the queue at `queue_at` of the pool, as the changes of the runs
/// of slots its pages are in, on a host whose processes keep their own pages in slots
/// ([`Host::OWN_SLOTS`]). A page that comes into the process's own memory takes the lowest free
/// slot, and one that leaves it lets go of its slot. As many runs go in as the queue has room
/// for; what is left of the change stays in `change`. `None` for a change of no page of the
/// process's own, which goes in as it is.
fn slotted(
    queue: &Changes,
    queue_at: u64,
    places: &Mutex<Places>,
    change: &mut Change,
) -> Option<Slotted> {
    let (guest, pages, at, comes) = match *change {
        Change::MapOwn {
            guest, pages, at, ..
        }
        | Change::Home {
            guest, pages, at, ..
        } => (guest, pages, at, true),
        Change::Bring {
            guest, pages, at, ..
        } => (guest, pages, at, false),
        Change::Drop { pages, at, .. } => (0, pages, at, false),
        _ => return None,
    };
    let room = queue.room();
    if room == 0 {
        return Some(Slotted {
            all: false,
            dropped: None,
        });
    }
    let counts = (queue.written(), queue.applied());
    let runs = match comes {
        true => locked(places).place(queue_at, counts, (at, pages), room),
        false => locked(places).let_go(queue_at, counts, (at, pages), room),
    };
    let mut dropped = None;
    for run in &runs {
        let own = run.slot * PAGE;
        // Where the run's first page is at the guest's addresses: 0 stays "not said".
        let guest = match guest {
            0 => 0,
            guest => guest + (run.at - at),
        };
        let (at, pages) = (run.at, run.pages);
        let one = match *change {
            Change::MapOwn { access, .. } => Change::MapOwn {
                guest,
                pages,
                at,
                own,
                access,
            },
            Change::Home { .. } => Change::Home {
                guest,
                pages,
                at,
                own,
            },
            Change::Bring { .. } => Change::Bring {
                guest,
                pages,
                at,
                own,
            },
            _ => Change::Drop { pages, at, own },
        };
        let pushed = queue.push(one);
        debug_assert!(pushed, "the queue had room for every run");
        if matches!(one, Change::Drop { .. }) {
            dropped = Some(queue.written());
        }
    }
    let end = at + pages * PAGE;
    let reached = (runs.last()).map_or(end, |run| run.at + run.pages * PAGE);
    if runs.len() as u64 == room && reached < end {
        let left = (end - reached) / PAGE;
        let guest = match guest {
            0 => 0,
            guest => guest + (reached - at),
        };
        // Its slots are chosen when it goes in: until then `own` says nothing more than `at`.
        match change {
            Change::MapOwn {
                guest: g,
                pages: p,
                at: a,
                own: o,
                ..
            }
            | Change::Home {
                guest: g,
                pages: p,
                at: a,
                own: o,
            }
            | Change::Bring {
                guest: g,
                pages: p,
                at: a,
                own: o,
            } => (*g, *p, *a, *o) = (guest, left, reached, reached),
            Change::Drop {
                pages: p,
                at: a,
                own: o,
            } => (*p, *a, *o) = (left, reached, reached),
            _ => {}
        }
        return Some(Slotted {
            all: false,
            dropped,
        });
    }
    Some(Slotted { all: true, dropped })
}

impl<H: Host> Space<H> {
    /// An empty space whose queue of changes will be in `queue_pages` pages of `memory` from
    /// `queue_at`, with no process yet.
    fn new(
        memory: Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        places: Option<Arc<Mutex<Places>>>,
        queues: Arc<Queues>,
    ) -> Self {
        Self {
            memory,
            queue_at,
            queue_pages,
            queue: None,
            queue_held: Arc::new(QueueHeld {
                at: queue_at,
                closed: AtomicBool::new(false),
                queues,
            }),
            reads: None,
            late: VecDeque::new(),
            last_drop: None,
            last_copy: None,
            early: Vec::new(),
            copied: BTreeSet::new(),
            copying: BTreeSet::new(),
            guest: None,
            passing: false,
            gate: Arc::default(),
            files: BTreeMap::new(),
            going: Vec::new(),
            files_full: false,
            host_at: None,
            keeps_thread: false,
            renewed: None,
            runs_from: None,
            outlived: false,
            leaves: None,
            state: State::Front,
            level: None,
            barriers: 0,
            kept: BTreeMap::new(),
            devices: BTreeMap::new(),
            held: false,
            places,
            inside: false,
        }
    }

    /// The queue of the space's changes, for a process that has none of it applied yet.
    fn new_queue(&self) -> Changes {
        let queue = Changes::new(self.memory.clone(), self.queue_at, self.queue_pages);
        match self.inside {
            true => queue.shared(),
            false => queue,
        }
    }

    /// Has `act` queue changes while the kernel's code in the process's compartment queues none, and
    /// says to it whether it may from then on: only behind every change that is here, and only in the
    /// queue that the process reads.
    ///
    /// That code takes the lock of the queue with nothing left to wait for that is the space's: a
    /// thread that has it leaves the compartment rather than ask for a piece of the kernel's memory
    /// ([`Spaces::enters`]). So whoever has the space may wait for it here.
    fn in_turn<T>(&mut self, act: impl FnOnce(&mut Self) -> T) -> T {
        if !self.inside {
            return act(self);
        }
        let base = self.memory.address(self.queue_at);
        // SAFETY: the queue's pages are the kernel's for as long as the space is, and this thread has
        // the lock of no queue: only `act` queues, which does it for this one.
        let turn = unsafe { lock_wait::Turn::take(Changes::turn(base)) };
        // What that code did since comes before what is done here.
        self.takes_over_offers(base);
        let done = act(self);
        let reads = self.queue.is_some() && self.guest.is_some() && !self.passing;
        let open = match reads && self.late.is_empty() {
            false => Opens::No,
            true => self.offers(base),
        };
        // SAFETY: as above.
        unsafe { Changes::open(base, open) };
        drop(turn);
        done
    }

    /// Notes which slots the kernel's code in the process's compartment gave new pages, of those that were
    /// offered to it ([`Space::offers`]). For who has the queue's turn, whose first page is at `base`.
    fn takes_over_offers(&mut self, base: *mut u8) {
        let (Some(places), Some(queue)) = (&self.places, &self.queue) else {
            return;
        };
        // SAFETY: as in `Space::in_turn`.
        let words = unsafe { Changes::offers(base, self.queue_pages) };
        let Some((count, words)) = words.split_first() else {
            return;
        };
        let taken = count.swap(0, Ordering::AcqRel) as usize;
        if taken != 0 {
            let counts = (queue.written(), queue.applied());
            let pages = words.iter().take(taken);
            let pages = pages.map(|word| word.load(Ordering::Acquire));
            let refused = locked(places).taken(self.queue_at, counts, pages);
            if refused != 0 {
                // It named what it was not given: the pages have no place that anybody goes by.
                eprintln!(
                    "the kernel's code in a program's compartment took {refused} places for new pages that \
                     were not its to take"
                );
            }
        }
    }

    /// Whether the kernel's code may queue changes from now on, and has new pages go where it is told here.
    fn offers(&self, base: *mut u8) -> Opens {
        let (Some(places), Some(queue)) = (&self.places, &self.queue) else {
            return Opens::ByPage;
        };
        // SAFETY: as in `Space::in_turn`.
        let words = unsafe { Changes::offers(base, self.queue_pages) };
        let Some((_, words)) = words.split_first() else {
            // The host of this process offers none.
            return Opens::No;
        };
        let counts = (queue.written(), queue.applied());
        locked(places).offer(self.queue_at, counts, words.len(), |index, slot| {
            words[index].store(slot + 1, Ordering::Release);
        });
        Opens::Offered
    }

    /// The runs of `runs` that hold an address from `from` to `to`, each by where it begins and
    /// ends.
    fn within(runs: &BTreeMap<u64, u64>, from: u64, to: u64) -> Vec<(u64, u64)> {
        (runs.range(..to).rev())
            .map(|(&at, &until)| (at, until))
            .take_while(|&(_, until)| until > from)
            .collect()
    }

    /// Forgets that a device's memory is mapped from `from` to `to`.
    fn forget_devices(&mut self, from: u64, to: u64) {
        for (at, until) in Self::within(&self.devices, from, to) {
            self.devices.remove(&at);
            if at < from {
                self.devices.insert(at, from);
            }
            if until > to {
                self.devices.insert(to, until);
            }
        }
    }

    /// Queues that nothing is at `guest` for `pages` pages any more, but for the host's own
    /// pages and the devices' memory there, which the kernel's tables have nothing of.
    fn unmap(&mut self, guest: u64, pages: u64) {
        let end = guest + pages * PAGE;
        let mut kept = Self::within(&self.kept, guest, end);
        kept.extend(Self::within(&self.devices, guest, end));
        kept.sort_unstable();
        let mut from = guest;
        for (at, until) in kept.into_iter().chain([(end, end)]) {
            if from < at {
                let pages = (at - from) / PAGE;
                self.change(Change::Unmap { guest: from, pages });
            }
            from = until;
        }
    }

    /// Whether the process has not applied yet every change the kernel made.
    fn behind(&self) -> bool {
        let queued = |queue: &Changes| queue.applied() != queue.written();
        !self.late.is_empty() || self.queue.as_ref().is_some_and(queued)
    }

    /// As [`Space::behind`], of the changes that name a guest address from `from` up to `to`.
    fn behind_at(&self, from: u64, to: u64) -> bool {
        let there = |change: Change| match change {
            Change::Map { guest, pages, .. }
            | Change::MapFile { guest, pages, .. }
            | Change::MapOwn { guest, pages, .. }
            | Change::Noted { guest, pages, .. }
            | Change::Unmap { guest, pages }
            | Change::ReadOnly { guest, pages }
            | Change::Unwritten { guest, pages }
            | Change::Taken { guest, pages }
            | Change::Bring { guest, pages, .. }
            | Change::Home { guest, pages, .. } => {
                // The process may write the records on some hosts: any number may be there.
                guest < to && from < guest.saturating_add(pages.saturating_mul(PAGE))
            }
            // The process says that there is room where the page is.
            Change::Whole { guest, .. } => (from..to).contains(&guest),
            // Where the page is that goes is not said.
            Change::Drop { .. } | Change::Copy { .. } => true,
            Change::Give { .. } | Change::Take { .. } => false,
        };
        (self.late.iter()).any(|&change| there(change))
            || (self.queue.iter()).any(|queue| queue.waiting(None).any(there))
    }

    /// Whether a change that the process may not have applied yet moves or copies its own page at
    /// `at` of the pool, or something to or from `placed`, where the kernel last mapped that page (0 for
    /// nowhere). It has applied the first `known` changes of the queue, whatever it says itself.
    fn moves_own(&self, at: u64, placed: u64, known: Option<u64>) -> bool {
        // The process can write into the records, so no value of one is taken to be sound.
        let has =
            |from: u64, pages: u64, one: u64| one.wrapping_sub(from) < pages.saturating_mul(PAGE);
        let there = |guest: u64, pages: u64| placed != 0 && has(guest, pages, placed);
        let moves = |change: Change| match change {
            Change::Map { guest, pages, .. }
            | Change::MapFile { guest, pages, .. }
            | Change::Unmap { guest, pages } => there(guest, pages),
            Change::MapOwn {
                guest,
                pages,
                at: first,
                ..
            }
            | Change::Bring {
                guest,
                pages,
                at: first,
                ..
            }
            | Change::Home {
                guest,
                pages,
                at: first,
                ..
            } => there(guest, pages) || has(first, pages, at),
            Change::Drop {
                pages, at: first, ..
            } => has(first, pages, at),
            // The page that is copied is not written before, either.
            Change::Copy { at: to, from } => to == at || from == at,
            Change::ReadOnly { .. } | Change::Give { .. } | Change::Take { .. } => false,
            // It is where it is to be: only the process has yet to hear of it.
            Change::Noted { .. } | Change::Unwritten { .. } | Change::Whole { .. } => false,
            // It leads nowhere there already, and what goes from it goes by a change of its own.
            Change::Taken { .. } => false,
        };
        (self.late.iter()).any(|&change| moves(change))
            || (self.queue.iter()).any(|queue| queue.waiting(known).any(moves))
    }

    /// Queues a change behind every change before it.
    fn change(&mut self, change: Change) {
        self.in_turn(|its| its.change_now(change));
    }

    /// As [`Space::change`], in the space's turn.
    fn change_now(&mut self, change: Change) {
        // A page of its own that is replaced or taken away before the process starts may be
        // freed and be another's.
        if self.guest.is_none() && !self.early.is_empty() {
            if let Change::Map { guest, pages, .. }
            | Change::MapOwn { guest, pages, .. }
            | Change::Unmap { guest, pages } = change
            {
                let end = guest + pages * PAGE;
                self.early.retain(|&(at, _)| at < guest || at >= end);
            }
        }
        // Much is freed page by page, and one call to the host frees what lies together.
        if let (
            Some(Change::Drop { pages, at, own }),
            Change::Drop {
                pages: more,
                at: next,
                own: next_own,
            },
        ) = (self.late.back_mut(), change)
        {
            if *at + *pages * PAGE == next && *own + *pages * PAGE == next_own {
                *pages += more;
                return;
            }
        }
        let mut change = change;
        if !self.late.is_empty() || !self.queue(&mut change) {
            self.late.push_back(change);
        }
    }

    /// Puts a change into the queue. `false` when that has no room or is not there yet. A change
    /// of which only a part went in, as the runs of slots it is in did not all fit, is left as
    /// the part that did not.
    fn queue(&mut self, wanted: &mut Change) -> bool {
        if self.queue.is_none() {
            return false;
        }
        // The process reads this space's queue no more: it goes on with another one.
        if self.passing {
            return false;
        }
        let change = match self.for_process(*wanted) {
            Ok(Some(change)) => change,
            // A page that shows nothing any more was taken away by a change behind this one.
            Ok(None) => return true,
            Err(FilesFull) => {
                self.files_full = true;
                return false;
            }
        };
        if !self.give_for(change) {
            return false;
        }
        // A piece asked for alone went in with what `give_for` queued.
        if matches!(change, Change::Give { .. }) {
            return true;
        }
        let Some(queue) = &self.queue else {
            return false;
        };
        if let Some(places) = &self.places {
            if let Some(done) = slotted(queue, self.queue_at, places, wanted) {
                if let Some(written) = done.dropped {
                    self.last_drop = Some(written);
                }
                return done.all;
            }
        }
        if !queue.push(change) {
            return false;
        }
        match change {
            Change::Drop { .. } => self.last_drop = Some(queue.written()),
            Change::Copy { .. } => self.last_copy = Some(queue.written()),
            _ => {}
        }
        true
    }

    /// Whether the kernel's process may read and write the process's own pages in its memory:
    /// the process has applied every change that gives back pages of its own. Before that, a
    /// page there may be one whose memory goes back when the change is applied, with what was
    /// written to it since. A thread of the process applies them before its code runs on, so
    /// this is soon the case again.
    fn own_reachable(&self) -> bool {
        if (self.late.iter()).any(|change| matches!(change, Change::Drop { .. })) {
            return false;
        }
        // The kernel's code gives pages back without this side.
        if (self.queue.iter()).any(|queue| !queue.drops_applied()) {
            return false;
        }
        match (self.last_drop, &self.queue) {
            (None, _) => true,
            // Counters that wrap: what is applied is at or past the last drop.
            (Some(last), Some(queue)) => queue.applied().wrapping_sub(last) < 1 << 63,
            (Some(_), None) => false,
        }
    }

    /// Whether the process has yet to make a copy that one of its own `pages` pages from `at` is a
    /// part of ([`Change::Copy`]).
    fn copies_own(&self, at: u64, pages: u64) -> bool {
        let has = |one: u64| one.wrapping_sub(at) < pages * PAGE;
        let copies =
            |change: Change| matches!(change, Change::Copy { at, from } if has(at) || has(from));
        if (self.late.iter()).any(|&change| copies(change)) {
            return true;
        }
        match (self.last_copy, &self.queue) {
            // Counters that wrap, as in [`Space::own_reachable`].
            (Some(last), Some(queue)) if queue.applied().wrapping_sub(last) >= 1 << 63 => {
                queue.waiting(None).any(copies)
            }
            _ => false,
        }
    }

    /// The change as the process takes it. To the kernel a page of a file is one of its own, in
    /// the room behind its memory. The process has no such room: it attaches the page from the
    /// file itself, of which it is given a handle when it gets the first page.
    fn for_process(&mut self, change: Change) -> Result<Option<Change>, FilesFull> {
        let Change::Map {
            guest,
            pages,
            at,
            access,
        } = change
        else {
            return Ok(Some(change));
        };
        // The kernel's image file's pages are of a file too ([`Pool::show_code`]).
        let shown = H::file_at(&self.memory, at);
        if at < self.memory.len() && shown.is_none() {
            return Ok(Some(change));
        }
        let (Some((file, at)), Some(process)) = (shown, &self.guest) else {
            return Ok(None);
        };
        let write = access.write && process.files_say_who_writes();
        let file = match self.files.entry((file, write)) {
            Entry::Occupied(given) => *given.get(),
            Entry::Vacant(place) => match process.give_file(file, write) {
                Ok(theirs) => *place.insert(theirs),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    return Err(FilesFull)
                }
                // A process that has ended needs no page.
                Err(_) => return Ok(None),
            },
        };
        Ok(Some(Change::MapFile {
            guest,
            pages,
            file,
            at,
            access,
        }))
    }

    /// The process, for something that may still ask it when its program ended ([`Space::outlived`]).
    fn asked_aside(&mut self) -> Option<Arc<H::Process>> {
        self.outlived = true;
        self.guest.clone()
    }

    /// Has the process be given the piece at `piece` of the kernel's memory, behind every change
    /// before, and keep it until [`Space::done_with`].
    ///
    /// With `stays` it is for the kernel's code in the process, which the process is told
    /// ([`Change::Give`]).
    fn wants(&mut self, piece: u64, stays: bool) {
        let has = (self.guest.as_ref()).filter(|guest| guest.holds_piece(&self.memory, piece));
        if let Some(guest) = has {
            guest.piece_held(piece);
        } else {
            self.change(Change::Give {
                at: piece,
                handle: 0,
                stays,
                there: 0,
            });
        }
    }

    /// Has the process be given what there is of the kernel's memory right beside the piece at `piece`, for
    /// the kernel's code in its compartment, which reaches for half of the pieces near one that it
    /// reached for. To ask for one takes two threads woken, and to be given one more with it a view.
    ///
    /// Nothing is made for it, and nothing waits: what the queue has no room for is asked for when it is
    /// wanted.
    fn wants_beside(&mut self, piece: u64) {
        self.in_turn(|its| its.wants_beside_now(piece));
    }

    /// As [`Space::wants_beside`], in the space's turn.
    fn wants_beside_now(&mut self, piece: u64) {
        /// How much is given at once, with where it begins a multiple of it.
        const TOGETHER: u64 = 8 * VIEW;
        let (Some(guest), Some(queue)) = (&self.guest, &self.queue) else {
            return;
        };
        if self.passing || !self.late.is_empty() {
            return;
        }
        let from = piece - piece % TOGETHER;
        for at in (from..self.memory.len().min(from + TOGETHER)).step_by(VIEW as usize) {
            // The rest is for what the program does.
            if queue.room() <= queue.capacity() / 2 {
                return;
            }
            if guest.has_any_piece(at) {
                continue;
            }
            if let Some(theirs) = guest.give_beside(&self.memory, at) {
                // Half of these are never used, so what is there of them is left for a touch.
                queue.push(Change::Give {
                    at,
                    handle: theirs,
                    stays: true,
                    there: 0,
                });
                guest.piece_named(at, queue.written());
                guest.piece_kept(at);
            }
        }
    }

    /// Undoes one [`Space::wants`] of the same piece.
    fn done_with(&mut self, piece: u64) {
        if (self.guest.as_ref()).is_some_and(|guest| guest.piece_released(piece)) {
            self.change(Change::Take { at: piece });
        }
    }

    /// Queues the pieces of the kernel's memory that the process needs for `change` and does
    /// not have: it maps only the pieces that hold pages it reaches. `false` when the queue has
    /// no room for them and the change.
    fn give_for(&mut self, change: Change) -> bool {
        let (at, pages) = match change {
            Change::Map { at, pages, .. }
            | Change::Bring { at, pages, .. }
            | Change::Home { at, pages, .. } => (at, pages),
            // One the kernel's side asked for ([`Space::wants`]): the piece itself comes here.
            Change::Give { at, .. } => (at, 1),
            _ => return true,
        };
        let (Some(guest), Some(queue)) = (self.guest.clone(), &self.queue) else {
            return false;
        };
        let end = match change {
            // It may be one of the window behind the pool ([`Pool::inside_len`]).
            Change::Give { .. } => at + PAGE,
            _ => (at + pages * PAGE).min(self.memory.len()),
        };
        let mut wanted = Vec::new();
        let mut piece = at - at % VIEW;
        while piece < end {
            if let Some((handle, made)) = guest.piece_to_give(&self.memory, piece) {
                wanted.push((piece, handle, made));
            }
            piece += VIEW;
        }
        let stays = matches!(change, Change::Give { stays: true, .. });
        // The change itself comes behind the pieces it needs. One that is a piece is there with it.
        let alone = matches!(change, Change::Give { .. });
        let name = |queue: &Changes| {
            let number = queue.written() + u64::from(!alone);
            for piece in (at - at % VIEW..end).step_by(VIEW as usize) {
                guest.piece_named(piece, number);
                if alone {
                    guest.piece_held(piece);
                }
            }
        };
        if wanted.is_empty() {
            name(queue);
            return true;
        }
        // A piece and a stale one it replaces take two places each, and the change one more.
        if queue.room() < wanted.len() as u64 * 2 + 1 {
            return false;
        }
        for (piece, handle, made) in wanted {
            if guest.has_any_piece(piece) {
                guest.piece_taken(piece);
                queue.push(Change::Take { at: piece });
            }
            match guest.give_piece(piece, handle, made) {
                Ok(theirs) => {
                    let there = match stays {
                        true => H::piece_there(&self.memory, piece),
                        false => 0,
                    };
                    queue.push(Change::Give {
                        at: piece,
                        handle: theirs,
                        stays,
                        there,
                    });
                }
                // The process takes what it was sent as it applies the changes in the queue, and
                // is given this piece after, as when the queue is full.
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return false,
                // A process that ended needs no piece; its change goes nowhere either.
                Err(_) => {}
            }
        }
        name(queue);
        true
    }

    /// Has the process let go of the pieces it said it has no page of any more, unless a change
    /// queued since reaches them. Only the kernel's side can tell, so the process keeps a piece
    /// until it hears of it.
    fn take_idle(&mut self) {
        let (Some(guest), Some(queue), false) = (&self.guest, &self.queue, self.passing) else {
            return;
        };
        // No more than a queue holds: a process may go on naming pieces for as long as it is
        // heard.
        for _ in 0..queue.capacity() {
            if queue.room() == 0 {
                return;
            }
            let Some((piece, applied)) = queue.idle() else {
                return;
            };
            if guest.piece_idle(piece, applied) {
                queue.push(Change::Take { at: piece });
            }
        }
    }

    /// The process of this space goes on in `next`, which has none. What came for the old program
    /// meanwhile went with it, but for the pieces that the kernel let go of: the process has those
    /// until it is told, whichever program it runs, and they are taken before a change of `next`
    /// may give it new ones there.
    fn goes_on_in(&mut self, next: &mut Self) {
        let taken = (self.late.drain(..)).filter(|change| matches!(change, Change::Take { .. }));
        for change in taken.rev() {
            next.late.push_front(change);
        }
        self.queue = None;
        next.queue = Some(next.new_queue());
        next.guest = self.guest.take();
        next.reads = self.reads.take();
        next.runs_from = self.runs_from.take();
        next.outlived |= self.outlived;
        if let Some(reads) = &next.reads {
            reads.done_with(&self.queue_held);
        }
    }

    /// Has the process, which was the last child's until now, let go of the pieces of the kernel's memory
    /// that the kernel freed while the process was no space's, and of those at `freed`, before anything
    /// else that is queued. One that the kernel frees from here on finds the process here
    /// ([`Guests::pieces_gone`]).
    fn lets_go_of_old(&mut self, memory: &Pool, freed: Vec<u64>) {
        let Some(guest) = &self.guest else { return };
        let old = guest.drop_old_pieces(memory);
        for at in freed.into_iter().chain(old) {
            self.late.push_front(Change::Take { at });
        }
    }

    /// Moves late changes into the queue while it has room. `true` when none is left. The process
    /// is about to apply them, so the pieces it is done with go in first.
    fn queue_late(&mut self) -> bool {
        self.in_turn(Self::queue_late_now)
    }

    /// As [`Space::queue_late`], in the space's turn.
    fn queue_late_now(&mut self) -> bool {
        self.take_idle();
        self.files_full = false;
        while let Some(&change) = self.late.front() {
            let mut change = change;
            if !self.queue(&mut change) {
                if let Some(front) = self.late.front_mut() {
                    *front = change;
                }
                return false;
            }
            self.late.pop_front();
        }
        true
    }

    /// Whether the process, which says that it applied what is queued, did so for the changes
    /// that were queued by `before`, as the queue's count of them says. A queue the space has no
    /// more was read before the process went on with another.
    fn followed(&self, before: Option<u64>) -> bool {
        (self.queue.as_ref().zip(before)).is_none_or(|(queue, before)| queue.applied_since(before))
    }

    /// What a process is ended for that has not [`Space::followed`].
    fn said_too_much(&self, before: Option<u64>) -> String {
        format!(
            "it was to apply the {} changes queued so far and said it did, and its queue counts {}",
            before.unwrap_or(0),
            self.queue.as_ref().map_or(0, Changes::applied)
        )
    }
}

/// The process has yet to take the files it was given before ([`Process::give_file`]).
struct FilesFull;

/// [`Process::settle`], and where the process was told to end meanwhile, returns only once it has ended: a thread
/// of it may be writing a page's bytes to the kernel's memory just then, or reading them there, and whoever asked
/// may give that page to somebody else next.
fn settled<P: Process>(guest: &P) -> bool {
    settled_or_ended(guest, guest.settle())
}

/// As [`settled`], where the process was asked already and `settled` is what came of it.
fn settled_or_ended<P: Process>(guest: &P, settled: bool) -> bool {
    if !settled && guest.is_told_to_end() {
        End::of(guest).wait();
    }
    settled
}

/// Gets every late change of `space` into its queue, and with `all` has its process apply every
/// change that is there. `ask` has the process apply what is in the queue, and says whether it did:
/// that is what makes room when there is none. The space is not locked while the process is asked,
/// so whoever has a change for it goes on.
///
/// `false` when the process is gone. One that says it applied the changes and did not is ended.
/// While `wanted` says no, which is asked with the space locked, there is nothing to do.
fn follow<H: Host>(
    space: &Mutex<Space<H>>,
    all: bool,
    wanted: impl Fn(&Arc<H::Process>) -> bool,
    ask: impl Fn(&H::Process) -> bool,
) -> bool {
    // How often the process had been sent files when it was last asked to take them.
    let mut full: Option<u64> = None;
    loop {
        let mut its = locked(space);
        if its.passing {
            // What waits here is applied by nobody before it is known which space has the process.
            let gate = its.gate.clone();
            drop(its);
            drop(locked(&gate));
            continue;
        }
        let Some(guest) = its.guest.clone() else {
            return !all && its.late.is_empty();
        };
        if !wanted(&guest) {
            return true;
        }
        let queued = its.queue_late();
        if queued && !all && !H::OUTSIDE {
            return true;
        }
        // Whoever changes the memory from outside knows that nothing waits.
        if H::OUTSIDE && !its.behind() {
            drop(its);
            // Who only runs a thread need not wait for what comes on its way: a touch before that faults.
            return !all || !guest.on_its_way() || ask(&guest);
        }
        let sent = its.files_full.then(|| guest.files_sent());
        let before = its.queue.as_ref().map(Changes::written);
        drop(its);
        // It was asked to take the files since, was sent none, and has not taken them.
        if let Some(sent) = sent.filter(|_| sent == full) {
            guest.end(&format!(
                "it was to take the files it was sent, {sent} in all, said it did, and has not"
            ));
            return false;
        }
        full = sent;
        if !ask(&guest) {
            return false;
        }
        let its = locked(space);
        if !its.followed(before) {
            let why = its.said_too_much(before);
            drop(its);
            guest.end(&why);
            return false;
        }
        if queued {
            return true;
        }
    }
}

impl<H: Host> Spaces for Guests<H> {
    fn begin(&self, memory: &Arc<Pool>) {
        let _ = self.memory.set(memory.clone());
        let _ = self.owners.set(Owners::beside(memory));
        // A page that is to go into a slot is put there by its process: the kernel's process has
        // nowhere to write it beforehand.
        assert!(
            !(H::OWN_SLOTS && H::OWN_UNPLACED),
            "a host whose processes keep their own pages in slots has the process put them there"
        );
        if H::OWN_SLOTS {
            let _ = (self.places).set(Arc::new(Mutex::new(Places::new(memory.len()))));
        }
    }

    fn runs_kernel(&self) -> bool {
        H::RUNS_KERNEL
    }

    fn branches(&self) -> u32 {
        self.host.branches()
    }

    fn kernel_inside(&self, place: &spaces::KernelPlace) -> bool {
        let inside = self.host.kernel_inside(place);
        self.inside.store(inside, Ordering::Relaxed);
        inside
    }

    fn kernel_rings(&self, rings: &[spaces::Ring]) -> bool {
        self.host.kernel_rings(rings)
    }

    fn kernel_maps(&self, maps: &spaces::KernelMaps) -> Option<u64> {
        self.host.kernel_maps(maps)
    }

    fn enters(&self, thread: u64, door: spaces::Entrance) -> bool {
        let spaces::Entrance { stack, door, enter } = door;
        self.thread(thread).is_some_and(|(_, known)| {
            let mut known = locked(&known);
            // It is told as it runs. The host hears of the thread's end already, or does so now.
            if let (Some(number), Owed::Nothing) = (known.had_way, &known.owed) {
                known.first = RefCell::new(Some(FirstTold {
                    door: spaces::Entrance { stack, door, enter },
                    state: Vec::new(),
                }));
                (known.inside, known.door) = (Some(number), door);
                if known.end.is_none() {
                    known.end = known.guest.on_thread_end(number);
                }
                return true;
            }
            let said = known.ask(Reply::Enter { stack, door, enter }, done);
            if let Some(why) = said.and_then(no_way::says) {
                // Its calls would go on outside, slower by far, and nobody would hear of it.
                (known.guest).end(&format!(
                    "a thread has no way into the kernel, whose code runs in this process: {why}"
                ));
            }
            known.inside = said
                .filter(|&it| no_way::says(it).is_none())
                .and_then(|it| u32::try_from(it).ok());
            known.door = door;
            known.end = (known.inside).and_then(|it| known.guest.on_thread_end(it));
            known.had_way = known.inside;
            known.inside.is_some()
        })
    }

    fn addresses(&self) -> (u64, u64) {
        let (from, to) = registers::addresses();
        (from.max(self.host.lowest()), to)
    }

    fn open(&self, queue_at: u64, queue_pages: u64) -> Option<u64> {
        let memory = self.memory.get()?.clone();
        let places = self.places.get().cloned();
        let mut held = self.held();
        held.made += 1;
        let space = held.made;
        // The process starts with the space's first thread: a space the kernel makes and
        // never runs costs no host process.
        let mut made = Space::new(memory, queue_at, queue_pages, places, self.queues.clone());
        made.inside = self.inside.load(Ordering::Relaxed);
        held.spaces.insert(space, Arc::new(Mutex::new(made)));
        Some(space)
    }

    fn owners(&self) -> Option<&Owners> {
        self.owners.get()
    }

    fn leaves(&self, space: u64, maker: u64) -> bool {
        let Some(its) = self.space(space) else {
            return false;
        };
        let only = {
            let held = self.held();
            let mut theirs = held
                .threads
                .iter()
                .filter(|(_, (whose, _))| *whose == space);
            match (theirs.next(), theirs.next()) {
                (Some((&number, (_, known))), None) => Some((number, known.clone())),
                _ => None,
            }
        };
        let Some((thread, known)) = only else {
            return false;
        };
        // One whose pages of the host's are said anew for each program has them where the next one's are
        // not, as in [`Spaces::pass`].
        if self.host.host_thread_pages() != 0 || self.host.runs_free() || self.aways.let_go(thread)
        {
            return false;
        }
        let known = locked(&known);
        let mut its = locked(&its);
        let there = its.guest.as_ref().is_some_and(|guest| guest.is_there());
        if !there
            || known.making.is_some()
            || known.channel.closed()
            || its.reads.is_none()
            || its.renewed.is_some()
            || its.keeps_thread
            || its.held
            || its.outlived
            || its.barriers != 0
        {
            return false;
        }
        its.leaves = self.ahead.keeps(space, maker, || its.runs_from.clone());
        its.leaves.is_some()
    }

    fn free_owners(&self, at: u64, len: u64) {
        if let Some(owners) = self.owners.get() {
            // Whoever else of this process looks at an entry has claimed its page.
            let claim = self.moves.claim(at, len);
            let gone = owners.let_go(at, len);
            drop(claim);
            // A process that has one of the table's pieces lets go of it, as of any of the kernel's.
            if !gone.is_empty() {
                self.pieces_gone(&gone);
                owners.free_pieces(&gone);
            }
        }
    }

    fn bring(&self, at: u64, thread: Option<u64>) {
        if let Some(owners) = self.owners.get() {
            let _claim = self.moves.claim(at - at % PAGE, PAGE);
            let had = owners.of(at);
            // The piece may have gone since the kernel had it made ready ([`Spaces::pieces_away`]).
            // The kernel sees that the page did not come, and has room made for it.
            if owners.of(at) != Owner::Kernel
                && (self.memory.get()).is_some_and(|it| at < it.len() && it.commit(at, 1).is_err())
            {
                return;
            }
            self.bring_pages(owners, &[at], thread);
            if let (Owner::Space { space, .. }, Some(thread)) = (had, thread) {
                self.shown_soon(thread, space);
            }
        }
    }

    fn make_several(
        &self,
        thread: u64,
        kind: spaces::SocketKind,
        count: usize,
    ) -> std::io::Result<bool> {
        self.may_use_network(thread)?;
        let gone = std::io::ErrorKind::NotFound;
        let kind = socket_of(kind);
        let (_, known) = (self.thread(thread)).ok_or(gone)?;
        let mut known = locked(&known);
        if H::OUTSIDE {
            while known.made.iter().filter(|it| it.kind == kind).count() < count {
                let handle = known.guest.makes_socket(kind)?;
                known.made.push(Made { kind, handle });
            }
            return Ok(true);
        }
        let place = known.place.ok_or(gone)?;
        let asked = (locked(&self.aways.held).threads.get(&thread))
            .map(|it| it.asked || it.channel.asked());
        if asked == Some(true) {
            self.aways.over(thread);
        }
        let mut next = (kind, Reply::Socket(kind));
        match asked {
            // It has said nothing yet.
            Some(false) => return Ok(false),
            Some(true) => {
                // Without one it was let go for something else, which nobody asked about.
                let kind = known.making.take().ok_or(gone)?;
                let said = known.said();
                match known.guest.socket_said(place, said)? {
                    Handing::Made(handle) => known.made.push(Made { kind, handle }),
                    Handing::Shared => next = (kind, Reply::Apply),
                }
            }
            None => {}
        }
        let (kind, reply) = next;
        if let Reply::Socket(_) = reply {
            if known.made.iter().filter(|it| it.kind == kind).count() >= count {
                return Ok(true);
            }
            known.guest.asks_socket(place);
        }
        known.making = Some(kind);
        (self.aways).let_it_go(thread, &known, place, reply, Doing::Socket);
        Ok(false)
    }

    fn sockets(&self, thread: u64, kind: spaces::SocketKind) -> std::io::Result<Later> {
        self.may_use_network(thread)?;
        let gone = std::io::ErrorKind::NotFound;
        let space = self.held().threads.get(&thread).map(|(space, _)| *space);
        let space = space.and_then(|space| self.space(space)).ok_or(gone)?;
        let guest = locked(&space).asked_aside();
        let guest = guest.filter(|it| it.is_there()).ok_or(gone)?;
        // What makes them outlives the process where another has the socket too.
        let guest = Arc::downgrade(&guest);
        Ok(Arc::new(move |ipv6, done| {
            let kind = Socket {
                ipv6,
                ..socket_of(kind)
            };
            match guest.upgrade() {
                Some(guest) => guest.make_socket(kind, done),
                None => done(Err(gone.into())),
            }
        }))
    }

    fn socket(&self, thread: u64, kind: spaces::SocketKind) -> std::io::Result<usize> {
        self.may_use_network(thread)?;
        let (_, known) = (self.thread(thread)).ok_or(std::io::ErrorKind::NotFound)?;
        let mut known = locked(&known);
        let kind = socket_of(kind);
        let next = known.made.iter().position(|it| it.kind == kind);
        let next = next.ok_or(std::io::ErrorKind::WouldBlock)?;
        Ok(known.made.remove(next).take())
    }

    fn names(&self, thread: u64, datagrams: bool) -> std::io::Result<PipeEnd> {
        self.may_use_network(thread)?;
        let gone = std::io::ErrorKind::NotFound;
        let space = self.held().threads.get(&thread).map(|(space, _)| *space);
        let space = space.and_then(|space| self.space(space)).ok_or(gone)?;
        // Nothing of the process is asked, so it may be another child's afterwards.
        let guest = locked(&space).guest.clone().ok_or(gone)?;
        guest.names(datagrams)
    }

    fn proxy(&self, thread: u64) -> std::io::Result<(PipeEnd, Fetch)> {
        self.may_use_network(thread)?;
        let gone = std::io::ErrorKind::NotFound;
        let space = self.held().threads.get(&thread).map(|(space, _)| *space);
        let space = space.and_then(|space| self.space(space)).ok_or(gone)?;
        // As in `names`.
        let guest = locked(&space).guest.clone().ok_or(gone)?;
        guest.proxy()
    }

    unsafe fn own_bytes(&self, at: u64, bytes: *mut u8, len: u64, write: bool) -> bool {
        let Some(owners) = self.owners.get() else {
            return false;
        };
        let page = at / PAGE * PAGE;
        if at - page + len > PAGE {
            return false;
        }
        #[cfg(feature = "settle-dump")]
        let _reached = self.reached.bytes(len, write);
        let _claim = self.moves.claim(page, PAGE);
        let Owner::Space {
            space,
            guest: placed,
        } = owners.of(page)
        else {
            return false;
        };
        let Some(guest) = self.reach(space) else {
            return false;
        };
        let Some(at) = self.own_place(space, at) else {
            return false;
        };
        let len = len as usize;
        if write {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
            self.at_rest(space, &guest, &[(page, placed)], |guest| {
                guest.own_write(at, placed, bytes).is_ok()
            })
        } else {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts_mut(bytes, len) };
            self.at_rest(space, &guest, &[(page, placed)], |guest| {
                guest.own_read(at, placed, bytes).is_ok()
            })
        }
    }

    unsafe fn own_run(&self, at: u64, bytes: *mut u8, len: u64, write: bool) -> u64 {
        // SAFETY: the caller's contract, for a part of the bytes.
        let part = |done: u64, len| unsafe {
            self.own_bytes(at + done, bytes.add(done as usize), len, write)
        };
        let first = PAGE - at % PAGE;
        if H::OWN_MOVES && len > first {
            // SAFETY: the caller's contract.
            let done = unsafe { self.moving_run(at, bytes, len, write) };
            if done != 0 {
                return done;
            }
        }
        if H::OWN_MOVES || len <= first {
            let mut done = 0;
            while done < len {
                let now = (PAGE - (at + done) % PAGE).min(len - done);
                if !part(done, now) {
                    break;
                }
                done += now;
            }
            return done;
        }
        let Some(owners) = self.owners.get() else {
            return 0;
        };
        let page = at - at % PAGE;
        let _claim = self
            .moves
            .claim(page, (at + len).div_ceil(PAGE) * PAGE - page);
        let Owner::Space { space, guest } = owners.of(page) else {
            return 0;
        };
        let (Some(process), Some(place)) = (self.reach(space), self.own_place(space, at)) else {
            return 0;
        };
        let mut together = first;
        while together < len
            && matches!(owners.of(at + together), Owner::Space { space: whose, .. } if whose == space)
            && self.own_place(space, at + together) == Some(place + together)
        {
            together += PAGE;
        }
        let together = together.min(len);
        if !self.copied(space, page, (at + together - page).div_ceil(PAGE)) {
            return 0;
        }
        let done = if write {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts(bytes, together as usize) };
            process.own_write(place, guest, bytes)
        } else {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts_mut(bytes, together as usize) };
            process.own_read(place, guest, bytes)
        };
        done.map_or(0, |()| together)
    }

    fn own_copy(&self, to: u64, from: u64, thread: u64) -> bool {
        let Some((space, known)) = self.thread(thread) else {
            return false;
        };
        let made = self.copy_for_thread(to, from, space, &known);
        // The kernel's copy of the page is let go of once the process has it. The thread waits until
        // then.
        if made && self.takes_later(space, to) {
            locked(&known).copies.push(to);
        }
        made
    }

    fn own_copy_for(&self, to: u64, from: u64, space: u64) -> bool {
        let _claim = self.moves.claim_into(space, to, from, PAGE);
        self.copy_into(to, from, space, false)
    }

    fn own_copy_beside(&self, to: u64, from: u64) -> bool {
        let Some(owners) = self.owners.get() else {
            return false;
        };
        while let Owner::Space { space, .. } = owners.of(from) {
            let _claim = self.moves.claim_into(space, to, from, PAGE);
            // It may have gone elsewhere before it was claimed.
            if matches!(owners.of(from), Owner::Space { space: whose, .. } if whose == space) {
                return self.copy_into(to, from, space, false);
            }
        }
        false
    }

    fn own_home(&self, at: u64, space: u64, guest: u64) -> bool {
        let (Some(owners), Some(memory)) = (self.owners.get(), self.memory.get()) else {
            return false;
        };
        if at % PAGE != 0 || guest % PAGE != 0 || at >= memory.len() {
            return false;
        }
        let _claim = self.moves.claim_into(space, at, at, PAGE);
        if owners.of(at) != Owner::Kernel || self.reachable(space).is_none() || !owners.ready(at) {
            return false;
        }
        let Some(its) = self.space(space) else {
            return false;
        };
        // The process could not go on without a page it is given in a change: where the host has
        // no memory for it, the page stays the kernel's.
        let there = locked(&its).guest.clone().map(|guest| guest.own_have(at));
        if !matches!(there, Some(Ok(()))) {
            return false;
        }
        locked(&its).change(Change::Home {
            guest,
            pages: 1,
            at,
            own: at,
        });
        // The process copies the page while the kernel holds it still, and has it from its own
        // memory after.
        if !self.applied(space) {
            return false;
        }
        // What a driver may hold of the kernel's page leaves with it.
        owners.release(at);
        owners.set(at, Owner::Space { space, guest });
        self.let_go_of(memory, at);
        self.shut(at, 1, true);
        true
    }

    fn own_piece(&self, at: u64, space: Option<u64>) {
        if at % VIEW != 0 {
            return;
        }
        let mut own = locked(&self.own_pieces);
        match space {
            Some(space) => own.insert(at, space),
            None => own.remove(&at),
        };
    }

    fn user_word(
        &self,
        thread: u64,
        address: u64,
        op: u32,
        operand: u32,
        expected: u32,
    ) -> Option<u32> {
        // A thread that runs in the process itself may never do it, and the caller holds locks: the
        // kernel does it, in its own memory.
        if H::OUTSIDE {
            return None;
        }
        let (space, _) = self.thread(thread)?;
        // The thread applies what is queued before it does it, so its pages are as the
        // kernel's tables say.
        if !self.applied_by(thread, space) {
            return None;
        }
        let (_, known) = self.thread(thread)?;
        let known = locked(&known);
        // Where the host's code in the process touches the word itself, a watchpoint of the
        // guest's is not for that touch.
        let debugged = known.debug.as_ref().zip(known.place);
        if let Some((_, place)) = debugged {
            known.guest.set_debug(place, &[0; DEBUG_WORDS]);
        }
        let asked = Reply::Word {
            address,
            op,
            operand,
            expected,
        };
        let held = known.ask(asked, |it| match it {
            Request::Word(held) => Some(*held),
            _ => None,
        });
        if let Some((words, place)) = debugged {
            known.guest.set_debug(place, words);
        }
        held.flatten()
    }

    fn input(&self, thread: u64, address: u64, bytes: &mut [u8]) -> Option<bool> {
        let (_, known) = self.thread(thread)?;
        // Who has it now has a word for the thread, and what it left goes with that.
        let known = known.try_lock().ok()?;
        known.channel.input(address, bytes)
    }

    fn pieces_gone(&self, gone: &[(u64, u64)]) {
        // Behind the pool a piece only gets another number, and the kernel goes on with the memory it is.
        let pool = self.memory.get().map_or(u64::MAX, |memory| memory.len());
        let stays = gone.iter().any(|&(at, _)| at >= pool);
        let spaces: Vec<_> = (self.held().spaces.iter())
            .map(|(&number, space)| (number, space.clone()))
            .collect();
        for (number, space) in spaces {
            #[cfg(feature = "settle-dump")]
            let mut took = crate::spent_since::Letting::go();
            let mut space = locked(&space);
            let Some(guest) = space.guest.clone() else {
                continue;
            };
            #[cfg(feature = "settle-dump")]
            took.has(guest.host_id());
            let (mut had, mut waits) = (false, false);
            for &(at, made) in gone {
                // The process lets go of it once it has detached what it had of it: the host
                // has the memory back then.
                if guest.piece_gone(at, made) {
                    // The kernel's code may run in the process now, and is not to find there what the
                    // memory was before. A process that sleeps goes on sleeping. It hears of it only
                    // after: a thread of it that applies what is queued, which it does whenever it leaves
                    // the kernel's code, would take the same view away at the same time.
                    let shut = guest.piece_shut(at);
                    space.change(Change::Take { at });
                    match shut {
                        Some(true) => {}
                        // It was not there: the process has yet to take it up, or lets go of it now.
                        Some(false) => waits = true,
                        None => had = true,
                    }
                }
            }
            // Pages of its own that were freed for it, not by it, stay with it the same way.
            let owes = had || !space.own_reachable();
            // A process whose threads all wait would keep the memory for as long as they do.
            let queued = !owes || space.queue_late();
            drop(space);
            #[cfg(feature = "settle-dump")]
            took.taken();
            let full = owes && guest.let_go() && !queued;
            if full || waits {
                // The process applies what is in its queue. There is room in it then.
                match stays {
                    true => _ = self.applied(number),
                    false => self.lets_go(number),
                }
            }
        }
    }

    fn pieces_away(
        &self,
        pieces: &mut [[u64; 2]],
        close: &mut dyn FnMut(u64) -> Option<Vec<(u64, u64)>>,
    ) -> u64 {
        let Some(owners) = self.owners.get() else {
            return 0;
        };
        // Whoever brings one of their pages, or says that the kernel's memory has it, waits for this,
        // and finds the piece gone then, from every process too.
        let _claim = (self.moves).claim_all(pieces.iter().map(|&[at, _]| at), VIEW);
        let (mut gone, mut went) = (Vec::new(), 0);
        for [at, away] in pieces {
            if !owners.are_away(*at, *away) {
                continue;
            }
            if let Some(piece) = close(*at) {
                gone.extend(piece);
                *away = 0;
                went += 1;
            }
        }
        // Once for all of them, as each process may have to apply it.
        if !gone.is_empty() {
            self.pieces_gone(&gone);
        }
        went
    }

    fn drop_pages(&self, at: u64, pages: u64) {
        let Some(owners) = self.owners.get() else {
            return;
        };
        // The kernel hands a page out again as soon as this returns, and may fill it with a file's
        // bytes at once, so a page on its way is waited for here: a process that ends has the pages
        // that others still use brought back, and the last of the others may free one meanwhile. Its
        // bytes would come over what is in it by then, or it would be zeroed then, for what its owner
        // was when that bring began.
        let claim = self.moves.claim(at, pages * PAGE);
        // Pages side by side that a driver of the host's may hold, by where they begin, and the
        // spaces whose own they are.
        let mut held: Vec<(u64, u64)> = Vec::new();
        let mut having: BTreeSet<u64> = BTreeSet::new();
        for page in 0..pages {
            let at = at + page * PAGE;
            let owner = owners.of(at);
            if let Owner::Space { space, .. } = owner {
                // A copy that its process still has to take: what the kernel has there next is not
                // for that process to see.
                let its = self.space(space);
                if its.is_some_and(|its| locked(&its).copying.remove(&at)) {
                    self.applied(space);
                }
            }
            let let_go = owners.release(at);
            owners.set(at, Owner::Kernel);
            #[cfg(feature = "settle-dump")]
            self.pages_done.note("free", at, 1, 0);
            if let Owner::Space { space, .. } = owner {
                self.shut(at, 1, false);
                // A space whose process went on with another program, or that is closed, has
                // none of its pages any more.
                if let Some(space) = self.space(space) {
                    let mut space = locked(&space);
                    if space.guest.is_some() {
                        space.change(Change::Drop {
                            pages: 1,
                            at,
                            own: at,
                        });
                    }
                }
                if let_go {
                    having.insert(space);
                }
            }
            if let_go {
                match held.last_mut() {
                    Some((from, pages)) if *from + *pages * PAGE == at => *pages += 1,
                    _ => held.push((at, 1)),
                }
            }
        }
        // The pages are the kernel's from here on, and nobody has one before this returns, so
        // whoever wants a claim on them does not wait for the processes below.
        drop(claim);
        // A process may still have its page in the kernel's memory, for a request of another of its
        // threads: not once it has let go.
        for space in having {
            self.applied(space);
        }
        for run in held {
            self.orphan(run);
        }
    }

    fn left_behind(&self, pages: &[u64]) {
        let Some(owners) = self.owners.get() else {
            return;
        };
        let pages = pages.iter().copied().filter(|&at| {
            at % PAGE == 0 && self.memory.get().is_some_and(|memory| at < memory.len())
        });
        let mut pages: Vec<u64> = pages.collect();
        pages.sort_unstable();
        pages.dedup();
        // Whoever has a page come back into the kernel's memory, or takes it for something else, claims
        // it, so what is seen of it here is so until it was let go of.
        let _claim = self.moves.claim_all(pages.iter().copied(), PAGE);
        let mut run: Option<(u64, u64)> = None;
        for at in pages {
            if !matches!(owners.of(at), Owner::Space { .. }) || owners.is_double(at) {
                continue;
            }
            match &mut run {
                Some((first, pages)) if *first + *pages * PAGE == at => *pages += 1,
                _ => {
                    if let Some((first, pages)) = run.replace((at, 1)) {
                        self.leave(first, pages);
                    }
                }
            }
        }
        if let Some((first, pages)) = run {
            self.leave(first, pages);
        }
    }

    fn device_holds(&self, space: u64, at: u64, pages: u64) {
        let (Some(owners), Some(memory)) = (self.owners.get(), self.memory.get()) else {
            return;
        };
        let Some(its) = self.space(space) else {
            return;
        };
        let (queue_at, queue_pages) = {
            let mut its = locked(&its);
            its.held = true;
            (its.queue_at, its.queue_pages)
        };
        // The queue of its changes is memory of the kernel's that the process has too.
        (0..queue_pages).for_each(|page| owners.hold(queue_at + page * PAGE));
        // Whoever gives the process one of them now may not have seen yet that the driver holds it.
        let _claim = self.moves.claim(at, pages * PAGE);
        for page in 0..pages {
            let at = at + page * PAGE;
            // Behind the kernel's memory are pages of files of the host's.
            if at >= memory.len() || H::file_at(memory, at).is_some() {
                continue;
            }
            match owners.of(at) {
                Owner::Kernel => owners.hold(at),
                // In its own memory, which goes back to the host alone.
                Owner::Space { .. } if owners.is_double(at) => owners.hold(at),
                Owner::Space { .. } | Owner::New | Owner::Lost => {}
            }
        }
    }

    fn close(&self, space: u64, shared: bool) -> bool {
        let _timed = Timed::End {
            space,
            started: std::time::Instant::now(),
        };
        if let (true, Some(owners)) = (shared, self.owners.get()) {
            // No page comes into its memory from here on that is not seen below.
            let _space = self.moves.claim_space(space);
            let mut pages = owners.held_by(space);
            let _claim = self.moves.claim_all(pages.iter().copied(), PAGE);
            // Some may have left it before they were claimed.
            pages.retain(
                |&at| matches!(owners.of(at), Owner::Space { space: whose, .. } if whose == space),
            );
            self.bring_pages(owners, &pages, None);
        }
        #[cfg(feature = "settle-dump")]
        eprint!("{}", self.bursts.over(space));
        // What a process that goes on without its files lets go of once it did.
        let mut until = None;
        let ending = (self.space(space)).and_then(|its| {
            let its = locked(&its);
            let guest = (its.guest.as_ref())
                .filter(|_| H::HOLDS_FILES_TO_ITS_END)
                .filter(|_| !its.files.is_empty() || !its.going.is_empty())?;
            let goes_on = its.leaves.is_some() && its.renewed.is_some();
            let end = match goes_on {
                true => until.insert(UntilTheEnd(Arc::default())).0.clone(),
                false => End::of(&**guest),
            };
            let going = its.going.iter().map(|&(file, _)| file);
            Some(Ending {
                of: Arc::downgrade(guest),
                end,
                files: (its.files.keys().map(|&(file, _)| file))
                    .chain(going)
                    .collect(),
                process: goes_on.then(|| guest.host_id()),
            })
        });
        // The process ends when the last hold on it goes: its threads' and this one. That is
        // after the others can go on.
        let gone = {
            let mut held = self.held();
            // Together with the space's going: whoever lets go of a file finds one or the other.
            held.ending.retain(|it| !it.end.is_over());
            held.ending.extend(ending);
            let (gone, left) = (std::mem::take(&mut held.threads).into_iter())
                .partition::<BTreeMap<_, _>, _>(|(_, (whose, _))| *whose == space);
            held.threads = left;
            (gone, held.spaces.remove(&space))
        };
        self.ahead.closes(space);
        self.named.forget(space);
        if let Some(allowed) = &self.allowed {
            allowed.ended(space);
        }
        #[cfg(feature = "settle-dump")]
        for (_, known) in gone.0.values() {
            self.spent_by(&locked(known));
        }
        let (threads, Some(its)) = gone else {
            return true;
        };
        let (renewed, leaves) = {
            let mut its = locked(&its);
            (its.renewed.take(), its.leaves.take())
        };
        // Somebody may have found the space in the list before and come to it only now, or wait for
        // its process at this moment. They find neither here any more: nothing is queued where the
        // pages may be another's by then.
        let (guest, reads, queue, files, freed) = {
            let mut its = locked(&its);
            its.queue = None;
            let freed: Vec<u64> = (its.late.iter())
                .filter_map(|change| match change {
                    Change::Take { at } => Some(*at),
                    _ => None,
                })
                .collect();
            // With those that were offered to it. Nobody reads or writes a page of its own any more.
            if let Some(places) = &its.places {
                locked(places).over(its.queue_at);
            }
            let going = std::mem::take(&mut its.going);
            let files: Vec<u32> = (std::mem::take(&mut its.files).into_values())
                .chain(going.into_iter().map(|(_, theirs)| theirs))
                .collect();
            let (guest, reads) = (its.guest.take(), its.reads.take());
            (guest, reads, its.queue_held.clone(), files, freed)
        };
        let (renewed, guest, reads) = match (leaves, renewed, guest, reads) {
            (Some(number), Some(known), Some(guest), Some(reads)) => {
                self.empties(number, known, (guest, reads, freed), &queue, files, until);
                drop(threads);
                drop(its);
                return queue.close();
            }
            (leaves, renewed, guest, reads) => {
                if let Some(number) = leaves {
                    self.ahead.emptied(number, false);
                }
                (renewed, guest, reads)
            }
        };
        #[cfg(feature = "settle-dump")]
        if let Some(known) = &renewed {
            self.spent_by(&locked(known));
        }
        // The process ends here also when somebody still holds it, such as whoever waits for it: that
        // one hears of the end. Until the host has ended it, it may go through its queue.
        if let Some(guest) = &guest {
            self.unexpected.over(guest.host_id());
            guest.over();
        }
        // Until the host has ended it, it may go through its queue, also when nobody holds it.
        drop((threads, renewed, guest, reads));
        // The space's own hold is one that others may keep for a moment longer.
        drop(its);
        queue.close()
    }

    fn free_queues(&self, queues: &mut [u64]) -> usize {
        let mut free = locked(&self.queues.free);
        let count = queues.len().min(free.len());
        for (place, at) in queues.iter_mut().zip(free.drain(..count)) {
            *place = at;
        }
        count
    }

    fn on_free_queue(&self, told: Box<dyn Fn() + Send + Sync>) {
        let _ = self.queues.told.set(told);
    }

    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access) {
        let Some(memory) = self.memory.get() else {
            return;
        };
        if at < memory.len() && H::file_at(memory, at).is_some() {
            // Pages of the kernel's image file, which the process maps from the file as it does
            // any file's ([`Space::for_process`]): the kernel's description of its types (BTF),
            // which a program may map. They are no pages of the pool, so nothing is given or
            // made ready for them.
            let space_of = space;
            let Some(space) = self.space(space) else {
                return;
            };
            let end = at + pages * PAGE;
            let mut from = at;
            {
                let mut space = locked(&space);
                while from < end && H::file_at(memory, from).is_some() {
                    let to = (from - from % VIEW + VIEW).min(end);
                    space.change(Change::Map {
                        guest: guest + (from - at),
                        pages: (to - from) / PAGE,
                        at: from,
                        access,
                    });
                    from = to;
                }
            }
            if from < end {
                self.map(
                    space_of,
                    guest + (from - at),
                    (end - from) / PAGE,
                    from,
                    access,
                );
            }
            return;
        }
        if at < memory.len() {
            // Until the changes are queued: the page is then where its entry says.
            let _claim = self.moves.claim(at, pages * PAGE);
            let (runs, fresh) = self.placed(space, guest, pages, at);
            for &(from, pages, _) in runs.iter().filter(|(.., own)| !own) {
                self.ready(from, pages * PAGE);
            }
            let Some(space) = self.space(space) else {
                return;
            };
            let mut space = locked(&space);
            let early: Vec<(u64, u64)> = match space.guest.is_none() {
                true => (0..pages)
                    .map(|page| (guest + page * PAGE, at + page * PAGE))
                    .filter(|(_, at)| fresh.contains(at) || space.copied.remove(at))
                    .collect(),
                false => Vec::new(),
            };
            // A page that is in no run is lost. What the process had there before goes: it comes
            // back to the kernel for the page as it touches it, and the kernel fills it.
            let (all, mut next) = (pages, at);
            for (from, pages, own) in runs {
                if next < from {
                    space.unmap(guest + (next - at), (from - next) / PAGE);
                }
                next = from + pages * PAGE;
                let guest = guest + (from - at);
                space.change(if own {
                    Change::MapOwn {
                        guest,
                        pages,
                        at: from,
                        own: from,
                        access,
                    }
                } else {
                    Change::Map {
                        guest,
                        pages,
                        at: from,
                        access,
                    }
                });
            }
            let end = at + all * PAGE;
            if next < end {
                space.unmap(guest + (next - at), (end - next) / PAGE);
            }
            // After the changes, which forget what they replace.
            space.early.extend(early);
            return;
        }
        let Some(space) = self.space(space) else {
            return;
        };
        let mut space = locked(&space);
        let end = at + pages * PAGE;
        let mut from = at;
        while from < end {
            // Pieces side by side in the room may be of different files.
            let to = (from - from % VIEW + VIEW).min(end);
            space.change(Change::Map {
                guest: guest + (from - at),
                pages: (to - from) / PAGE,
                at: from,
                access,
            });
            from = to;
        }
    }

    fn unmap(&self, space: u64, guest: u64, pages: u64) {
        if let Some(space) = self.space(space) {
            locked(&space).unmap(guest, pages);
        }
    }

    fn read_only(&self, space: u64, guest: u64, pages: u64) {
        if let Some(space) = self.space(space) {
            locked(&space).change(Change::ReadOnly { guest, pages });
        }
    }

    fn settle(&self, space: u64) {
        #[cfg(feature = "settle-dump")]
        let space_number = space;
        let Some(space) = self.space(space) else {
            return;
        };
        // A thread that is not in its code has the changes before it runs on, so only a process
        // with one that runs is asked. A thread that starts to run meanwhile is put in `running`
        // before it looks for changes: either it is seen here, or it sees the changes.
        let runs = |guest: &Arc<H::Process>| {
            (self.running().values()).any(|(running, ..)| Arc::ptr_eq(running, guest))
                || self.aways.has(guest)
        };
        #[cfg(feature = "settle-dump")]
        let ask = |guest: &H::Process| {
            let its = |other: &Arc<H::Process>| std::ptr::eq(Arc::as_ptr(other), guest);
            let counted = (self.running().values())
                .filter(|(running, ..)| its(running))
                .count();
            let away = (locked(&self.aways.held).threads.values()).any(|away| its(&away.guest));
            let process = guest.host_id();
            let settled = guest.settle_noting(std::time::Duration::from_secs(10), &|doing| {
                eprintln!(
                    "settle: space {space_number} (host process {process}, {counted} thread(s) \
                     counted running, one let go: {away}) has not answered for 10 s: {doing}"
                )
            });
            settled_or_ended(guest, settled)
        };
        #[cfg(not(feature = "settle-dump"))]
        let ask = |guest: &H::Process| settled(guest);
        follow(&space, true, runs, ask);
    }

    fn forget_file(&self, file: u32) {
        loop {
            let passed = self.files_passed.load(Ordering::SeqCst);
            let had: Vec<_> = (self.all_spaces().into_iter())
                .filter_map(|(_, space)| {
                    let mut space = locked(&space);
                    let theirs = [false, true].map(|write| space.files.remove(&(file, write)));
                    let theirs: Vec<u32> = theirs.into_iter().flatten().collect();
                    (!theirs.is_empty()).then_some(())?;
                    let guest = space.guest.clone()?;
                    (space.going).extend(theirs.into_iter().map(|theirs| (file, theirs)));
                    Some(guest)
                })
                .collect();
            // Also a process none of whose threads runs holds the file until it has applied the
            // changes that took the pages away.
            had.iter().for_each(|guest| self.lets_go_of(guest, file));
            // One that took its files along meanwhile may not have been seen in either space.
            if self.files_passed.load(Ordering::SeqCst) == passed {
                break;
            }
        }
        // Last: a space that was closed until now is in here with its files.
        let ending: Vec<(Arc<End>, Option<u32>)> = (self.held().ending.iter_mut())
            .filter_map(|it| (it.files.remove(&file)).then(|| (it.end.clone(), it.process)))
            .collect();
        // They were told to end before, and have the file mapped until the host is through with that. One
        // that lets go of it itself is ended when it does not come to that.
        for (end, process) in &ending {
            let _waits = process.map(|process| noted(process, Wait::Empty));
            end.wait();
        }
    }

    fn pass(&self, from: u64, to: u64, thread: u64) {
        self.is_made_by(to, from);
        let _timed = Timed::Renew {
            from,
            to,
            started: std::time::Instant::now(),
        };
        let (known, old, next) = {
            let held = self.held();
            let mut theirs = held.threads.iter().filter(|(_, (space, _))| *space == from);
            let (Some((&only, (_, known))), None) = (theirs.next(), theirs.next()) else {
                return;
            };
            let (Some(old), Some(next)) = (held.spaces.get(&from), held.spaces.get(&to)) else {
                return;
            };
            if only != thread {
                return;
            }
            (known.clone(), old.clone(), next.clone())
        };
        let claim = self.claim_early(&next);
        let mut known = locked(&known);
        let (changes_at, changes_pages) = {
            let next = locked(&next);
            if next.guest.is_some() {
                return;
            }
            (next.queue_at, next.queue_pages)
        };
        {
            let mut old = locked(&old);
            // A thread of the old program may still be there: it ends with the process.
            if old.keeps_thread {
                return;
            }
            // The process has the new queue's piece through the old queue, before it reads the
            // new one.
            old.wants(changes_at - changes_at % VIEW, false);
            // The old program's devices are not the new one's.
            for (at, until) in std::mem::take(&mut old.devices) {
                old.unmap(at, (until - at) / PAGE);
            }
        }
        // From when every change of the old space is queued until the process has the new one's
        // queue, no other is: it would not be read. Neither space is locked meanwhile.
        let gate = locked(&old).gate.clone();
        let gate = locked(&gate);
        // The process applies what is queued before it does what it is asked, so it is asked once.
        let before = loop {
            {
                let mut old = locked(&old);
                if old.guest.is_none() {
                    return;
                }
                if old.queue_late() {
                    old.passing = true;
                    break old.queue.as_ref().map(Changes::written);
                }
            }
            if !follow(&old, false, |_| true, |_| known.apply()) {
                return;
            }
        };
        // One that waits for this program's next thread would be there beside the new one's only thread. None
        // comes from here on: the space says that it passes.
        known.guest.none_waits();
        let renew = Reply::Renew {
            changes_at,
            changes_pages,
            piece: 0,
        };
        // One that ends before it says that it has the new queue may have read it all the same.
        let queue = locked(&next).queue_held.clone();
        if let Some(reads) = &locked(&old).reads {
            reads.add(&queue);
        }
        drop(queue);
        let renewed = |it: &Request| (*it == Request::Renewed).then_some(());
        let passed = match H::OUTSIDE {
            // No thread of the process applies what is queued.
            true => known.apply() && known.guest.renew(changes_at, changes_pages) == Some(true),
            false => known.ask(renew, renewed).is_some(),
        };
        let (mut old, mut next) = (locked(&old), locked(&next));
        old.passing = false;
        if !passed {
            return;
        }
        if !old.followed(before) {
            let why = old.said_too_much(before);
            drop((old, next));
            known.guest.end(&why);
            return;
        }
        old.goes_on_in(&mut next);
        // The host's code runs there, and does not move.
        next.kept = std::mem::take(&mut old.kept);
        next.level = old.level;
        self.level(&mut next);
        if let Some(guest) = &next.guest {
            guest.renewed();
        }
        // The new program's map may have the host's pages elsewhere.
        if let (Some(guest), Some(address)) = (&next.guest, next.host_at) {
            if old.host_at != Some(address) {
                guest.place_host(address);
            }
        }
        let homed = self.adopt(to, &mut next, claim.as_ref());
        next.files = std::mem::take(&mut old.files);
        next.going = std::mem::take(&mut old.going);
        // With both locked: whoever looks at one after the other sees that they changed.
        self.files_passed.fetch_add(1, Ordering::SeqCst);
        if let Some((space, _)) = self.held().threads.get_mut(&thread) {
            *space = to;
        }
        // The kernel makes a new thread for the new program and closes this one. The host's thread
        // stays: its registers are a new thread's now. One whose place in its process is said anew
        // for each program has pages there that the next one's do not follow.
        if self.host.host_thread_pages() == 0 && !self.host.runs_free() {
            known.owed = Owed::Nothing;
            known.debug = None;
            known.renewed = true;
        }
        drop((known, old, next, gate));
        self.ahead.passes(from, to);
        self.let_go_homed(to, homed);
    }

    fn thread_open(&self, space: u64) -> Option<u64> {
        let memory = self.memory.get()?.clone();
        let its_space = self.space(space)?;
        let renewed = locked(&its_space).renewed.take();
        if let Some(renewed) = renewed {
            return Some(self.held().add(space, renewed));
        }
        let mut starts = None;
        // A space with no process yet has its host process started while nothing is held:
        // the host takes milliseconds to make a process, and every other process's pages
        // would wait for it.
        let (guest, first, homed, claim) = loop {
            let unstarted = {
                let known = locked(&its_space);
                (known.guest.is_none()).then_some((
                    known.queue_at,
                    known.queue_pages,
                    known.queue_held.clone(),
                    Begins {
                        host_at: known.host_at,
                        barriers: known.barriers,
                    },
                ))
            };
            let mut fresh = match unstarted {
                Some((queue_at, queue_pages, queue, begins)) => {
                    let starting = std::time::Instant::now();
                    let program = self.named.of(space);
                    let own = program.as_ref().map(|running| &running.program);
                    let not_started = |why: &std::io::Error| {
                        eprintln!("a guest process was not started: {why}");
                        None
                    };
                    let start = |own: Option<&Program>| {
                        (self.host).start(&memory, queue_at, queue_pages, begins, own)
                    };
                    let its_queue = (queue_at, queue_pages);
                    // One that is gone meanwhile leaves this as if there had been none.
                    let (ready, emptied) = match self.ahead.take(space, program.as_ref()) {
                        Some(There::Made(ready)) => {
                            (ready(queue_at, queue_pages, begins).ok(), None)
                        }
                        Some(There::Emptied(one)) => {
                            (None, one.goes_on(&memory, its_queue, &queue))
                        }
                        None => (None, None),
                    };
                    starts = Some(starting);
                    if let Some((guest, reads, known, freed)) = emptied {
                        Some((guest, reads, begins, program, Some((known, freed))))
                    } else {
                        let guest = match (ready.map_or_else(|| start(own), Ok), own) {
                            (Ok(guest), _) => guest,
                            (Err(why), Some(own)) if own.above.is_some() => {
                                // What it was to be a child of may have ended just now. The kernel has
                                // the name asked for again, and then this thread opened again.
                                if self.named.again(space) {
                                    return None;
                                }
                                eprintln!(
                                    "a guest process of {} is shown apart from its others: {why}",
                                    own.file.display()
                                );
                                match start(Some(&own.alone())) {
                                    Ok(guest) => guest,
                                    Err(why) => return not_started(&why),
                                }
                            }
                            (Err(why), _) => return not_started(&why),
                        };
                        // Also one that is let go of below has the queue until it ended.
                        let reads = Arc::new(Reads::default());
                        reads.add(&queue);
                        guest.keep(Box::new(reads.clone()));
                        guest.keep(Box::new(program.clone()));
                        guest.keep(self.unexpected.begins(guest.host_id()));
                        Some((Arc::new(guest), reads, begins, program, None))
                    }
                }
                None => None,
            };
            // The pages that go into the new process's memory. One that comes to the space from
            // here on is not claimed, and stays in the kernel's memory.
            let claim = (fresh.as_ref()).and_then(|_| self.claim_early(&its_space));
            let mut known = locked(&its_space);
            // Another thread of the space may have started its process meanwhile: that one
            // stays, and the one started here ends when it is let go of.
            match (known.guest.clone(), fresh.take()) {
                // It registered barriers meanwhile, which a process is only started with.
                (None, Some((_, _, begins, ..))) if known.barriers != begins.barriers => continue,
                (None, Some((guest, reads, begins, program, emptied))) => {
                    // Its queue does not move while it has no process; where the host's pages
                    // are may have.
                    known.queue = Some(known.new_queue());
                    known.guest = Some(guest.clone());
                    known.reads = Some(reads);
                    known.runs_from = program;
                    // What it begins with is whatever this process has, or was started with.
                    known.level = None;
                    self.level(&mut known);
                    if let Some(address) =
                        (known.host_at).filter(|&now| Some(now) != begins.host_at)
                    {
                        guest.place_host(address);
                    }
                    // Before anything is queued for it.
                    let emptied = emptied.map(|(thread, freed)| {
                        known.lets_go_of_old(&memory, freed);
                        thread
                    });
                    let homed = self.adopt(space, &mut known, claim.as_ref());
                    let first = match emptied {
                        Some(emptied) => First::Emptied(emptied),
                        None => First::New(guest.channel()),
                    };
                    break (guest, Some(first), homed, claim);
                }
                // Its process went on with another program meanwhile: it has none again.
                (None, None) => continue,
                (Some(guest), _) => break (guest, None, Vec::new(), claim),
            }
        };
        self.let_go_homed(space, homed);
        drop(claim);
        if first.is_some() {
            self.held().knows(&guest);
        }
        // Where a thread runs that waited to be the next one: it said so already.
        let mut waited_at = None;
        let channel = match first {
            Some(First::New(channel)) => channel,
            // It said where it runs when the last child began.
            Some(First::Emptied(known)) => {
                if let Some(starting) = starts {
                    lives::started(space, starting.elapsed());
                }
                return Some(self.held().add(space, known));
            }
            // Also when every thread of it has ended: the kernel starts a thread here when
            // it first runs it, and those before it may have ended by then.
            None => {
                let channel = match guest.waiting() {
                    Some((channel, at)) => {
                        waited_at = Some(at);
                        channel
                    }
                    None => guest.thread().ok()?,
                };
                guest.clone().makes_next();
                channel
            }
        };
        // A thread whose code needs pages of the host's starts once it has them
        // ([`Spaces::place_thread_host`]), and says where it runs then.
        let mut made = Thread {
            guest,
            channel,
            begins: starts.is_some(),
            place: None,
            host_at: None,
            owed: Owed::Nothing,
            debug: None,
            narrow: None,
            tagged: None,
            telling: None,
            copies: Vec::new(),
            making: None,
            made: Vec::new(),
            renewed: false,
            inside: None,
            end: None,
            door: 0,
            had_way: None,
            first: RefCell::default(),
        };
        if self.host.host_thread_pages() == 0 {
            let asked = std::time::Instant::now();
            made.place = Some(match waited_at {
                Some(at) => at,
                None => made.starts()?,
            });
            if let Some(starting) = starts {
                let now = std::time::Instant::now();
                lives::started(space, now - starting);
                if cfg!(feature = "settle-dump") {
                    eprintln!(
                        "guest process started in {} us: {}, first word {} us",
                        (now - starting).as_micros(),
                        made.guest.start_steps(),
                        (now - asked).as_micros()
                    );
                }
            }
        }
        Some(self.held().add(space, Arc::new(Mutex::new(made))))
    }

    fn thread_close(&self, thread: u64) -> bool {
        // The kernel's task closes its thread itself, so it does not wait for it meanwhile.
        let gone = self.held().threads.remove(&thread);
        if let Some((space, whose)) = gone {
            let copies = std::mem::take(&mut locked(&whose).copies);
            self.let_go_copies(space, copies);
            let mut known = locked(&whose);
            if let Some(space) = self.space(space) {
                let mut space = locked(&space);
                // The next child's process has it, once the space is closed.
                if known.renewed || space.leaves.is_some() {
                    space.renewed = Some(whose.clone());
                    return true;
                }
            }
            #[cfg(feature = "settle-dump")]
            self.spent_by(&known);
            // It ends by itself.
            known.end = None;
            // Not before the thread is held: whoever holds it asks one that was not let go.
            // With the space held: from when it says that its process goes on to another program, none
            // stays that this one had.
            let stays = || {
                self.space(space).is_some_and(|its| {
                    let its = locked(&its);
                    let there = its.guest.is_some() && !its.passing;
                    there && known.guest.waits_on(&known.channel)
                })
            };
            if !self.aways.end(thread, &known, stays) {
                // It uses its pages until it says something, and nobody waits for that.
                if let Some(space) = self.space(space) {
                    locked(&space).keeps_thread = true;
                }
                // The host tells when it is off them.
                if H::OUTSIDE {
                    known.guest.thread_ended(&known.channel, known.host_at);
                }
                return false;
            }
            known.guest.thread_ended(&known.channel, known.host_at);
        }
        true
    }

    fn free_thread_pages(&self, space: u64) -> Option<u64> {
        let space = self.space(space)?;
        let guest = locked(&space).guest.clone()?;
        let at = guest.free_run()?;
        // The kernel may have something else there from now on.
        locked(&space).kept.remove(&at);
        Some(at)
    }

    fn run(
        &self,
        processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        waiting: &AtomicU64,
    ) -> Left {
        self.run_thread(processor, thread, registers, (set, false), waiting)
    }

    fn run_near(
        &self,
        processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        waiting: &AtomicU64,
    ) -> Left {
        self.run_thread(processor, thread, registers, (set, true), waiting)
    }

    fn interrupt(&self, processor: usize) {
        if let Some((guest, place, channel)) = self.running().get(&processor) {
            if self.host.runs_free() {
                // The thread is not disturbed: the processor that is near it leaves.
                channel.break_off();
            } else {
                guest.stop(*place);
            }
        }
    }

    fn doing(&self, processor: usize) -> String {
        let Some(running) = tried(&self.running) else {
            return "somebody holds the list of the threads that run".into();
        };
        if let Some((guest, place, channel)) = running.get(&processor) {
            return format!(
                "it runs thread {place} of host process {}: the channel is {}, and the kernel's side \
                 {}",
                guest.host_id(),
                channel.stage(),
                channel.kernel_side()
            );
        }
        drop(running);
        let mut says = String::from("it runs no guest thread");
        let Some(held) = tried(&self.held) else {
            return says + ", and somebody holds the list of all";
        };
        // It may ask a thread for something all the same, and holds that thread then.
        for (space, known) in held.threads.values() {
            if tried(known).is_some() {
                continue;
            }
            let guest = (held.spaces.get(space)).and_then(|space| tried(space)?.guest.clone());
            says += &match guest {
                Some(guest) => {
                    format!(", and a thread of host process {} is held", guest.host_id())
                }
                None => format!(", and a thread of space {space} is held"),
            };
        }
        says
    }

    fn silent(&self, process: u32) -> String {
        let Some(held) = tried(&self.held) else {
            return "somebody holds the list of all".into();
        };
        let mut locked = 0;
        for space in held.spaces.values() {
            let Some(space) = tried(space) else {
                locked += 1;
                continue;
            };
            if let Some(guest) = (space.guest.as_ref()).filter(|it| it.host_id() == process) {
                let (behind, passing) = (space.behind(), space.passing);
                let (guest, late) = (guest.clone(), space.late.len());
                drop(space);
                drop(held);
                return format!(
                    "changes wait for it: {behind}, {late} of them for room; it goes on with \
                     another program: {passing}; {}",
                    guest.doing()
                );
            }
        }
        format!("no space that is not locked has it, and {locked} are locked")
    }

    #[cfg(feature = "settle-dump")]
    fn page_said(&self, space: u64, guest: u64, at: u64) -> String {
        let owner = self
            .owners
            .get()
            .map(|owners| (owners.of(at), owners.is_double(at)));
        let theirs = self
            .process_of(space)
            .map_or_else(String::new, |it| it.page_said(guest, at));
        let mut done = String::new();
        // The pages that were there before it are named among its process's changes.
        for page in crate::spent_since::pages_named(&theirs, at) {
            done += &format!(" {page:#x}:{};", self.pages_done.of(page));
        }
        format!("space {space}, whose page it is and whether it has it twice: {owner:?};{done} {theirs}")
    }

    fn end_silent(&self, process: u32) -> bool {
        let found = self.process(process);
        // What its threads are at is all that says why, and it is gone with them.
        #[cfg(all(windows, feature = "settle-dump"))]
        if found.is_some() && crate::crash::fell_silent(process) {
            return true;
        }
        if let Some(guest) = &found {
            guest.end("a processor of the kernel waited for it too long");
        }
        found.is_some()
    }

    fn wait(&self, thread: u64, task: u64) -> spaces::Waited {
        let mut held = locked(&self.aways.held);
        let AwaysHeld { threads, woken, .. } = &mut *held;
        let Some(away) = threads.get_mut(&thread) else {
            return spaces::Waited::Asked;
        };
        if away.asked || away.back() {
            away.asked = true;
            // A task kept before the thread's bell was heard is given back, to be let go of.
            if let Some(kept) = away.task.take() {
                woken.push_back(kept);
                drop(held);
                self.aways.wake();
            }
            return spaces::Waited::Asked;
        }
        if away.task.is_some() {
            return spaces::Waited::Held;
        }
        away.task = Some(task);
        spaces::Waited::Kept
    }

    fn unwait(&self, thread: u64, task: u64) -> bool {
        let mut held = locked(&self.aways.held);
        let away = (held.threads.get_mut(&thread)).filter(|away| away.task == Some(task));
        away.is_some_and(|away| away.task.take().is_some())
    }

    fn ran(&self, thread: u64) -> [u64; 2] {
        let mut held = locked(&self.aways.held);
        let Some(away) = held.threads.get_mut(&thread) else {
            return [0; 2];
        };
        let passed = away.since.elapsed();
        away.since += passed;
        let counted = std::mem::take(&mut away.counted);
        possible(rest(away.channel.ran(), counted), passed)
    }

    fn runs(&self, thread: u64) -> [u64; 2] {
        let (channel, guest, place, since, counted) =
            match locked(&self.aways.held).threads.get(&thread) {
                // One that the host has yet to make ran nothing, and has no clock.
                Some(away) if away.doing == Doing::Told && away.place == 0 => return [0; 2],
                Some(away) => (
                    away.channel.clone(),
                    away.guest.clone(),
                    away.place,
                    away.since,
                    away.counted,
                ),
                None => return [0; 2],
            };
        // The host is asked with nothing held: whoever wants a thread that asked need not wait.
        let ran = channel.runs(|| guest.thread_clock(place));
        possible(rest(ran, counted), since.elapsed())
    }

    fn take(&self, thread: u64) {
        let held = locked(&self.aways.held);
        if let Some(away) =
            (held.threads.get(&thread)).filter(|away| !away.asked && away.doing != Doing::Told)
        {
            away.guest.stop(away.place);
        }
    }

    fn wait_space(&self, space: u64, until: Until, task: u64) -> spaces::Waited {
        let Some(guest) = self.process_of(space) else {
            return spaces::Waited::Asked;
        };
        let mut held = locked(&self.aways.held);
        let kept = held.waiters.iter().position(|it| it.task == task);
        if held.is_over(&guest, until) {
            if let Some(kept) = kept {
                let kept = held.waiters.swap_remove(kept);
                held.woken.push_back(kept.task);
                drop(held);
                self.aways.wake();
            }
            return spaces::Waited::Asked;
        }
        if kept.is_some() {
            return spaces::Waited::Held;
        }
        held.waiters.push(Waiter { guest, until, task });
        spaces::Waited::Kept
    }

    fn wait_space_no_more(&self, task: u64) -> bool {
        let mut held = locked(&self.aways.held);
        let kept = held.waiters.iter().position(|it| it.task == task);
        kept.map(|kept| held.waiters.swap_remove(kept)).is_some()
    }

    fn zeros_at(&self, at: u64) {
        self.host.zeros_at(at);
    }

    fn stop(&self, space: u64) {
        self.applied(space);
        if let Some(guest) = self.process_of(space) {
            guest.halt();
        }
    }

    fn wakes(&self, task: u64) {
        locked(&self.aways.held).woken.push_back(task);
        self.aways.wake();
    }

    fn woken(&self, tasks: &mut [u64]) -> usize {
        let mut held = locked(&self.aways.held);
        let count = tasks.len().min(held.woken.len());
        for (place, task) in tasks.iter_mut().zip(held.woken.drain(..count)) {
            *place = task;
        }
        count
    }

    fn clock(&self, thread: u64) -> u64 {
        // One that is away is asked about by others too, who wait for nobody that runs it.
        let away = (locked(&self.aways.held).threads.get(&thread)).map(|away| away.guest.clone());
        let guest =
            away.or_else(|| (self.thread(thread)).map(|(_, known)| locked(&known).guest.clone()));
        guest.map_or(0, |guest| guest.clock())
    }

    fn alarm(&self, thread: u64, owner: u64, at: u64) -> i64 {
        let Some((_, known)) = self.thread(thread) else {
            return GONE;
        };
        let guest = locked(&known).guest.clone();
        let aways = self.aways.clone();
        let rings = Arc::new(move || {
            locked(&aways.held).rung.push_back(owner);
            aways.wake();
        });
        match guest.alarm(owner, at, rings) {
            Ok(()) => 0,
            Err(why) => -i64::from(why.raw_os_error().unwrap_or(5)),
        }
    }

    fn rung(&self, owners: &mut [u64]) -> usize {
        let mut held = locked(&self.aways.held);
        let count = owners.len().min(held.rung.len());
        for (place, owner) in owners.iter_mut().zip(held.rung.drain(..count)) {
            *place = owner;
        }
        count
    }

    fn on_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
        if self.aways.wake.set(wake).is_err() {
            return;
        }
        let aways = self.aways.clone();
        self.host.on_asked(Box::new(move || aways.rung()));
    }

    fn leaving(&self) -> bool {
        self.host.leaving()
    }

    fn on_ended(&self, ended: Box<dyn Fn() + Send + Sync>) {
        self.host.on_ended(ended);
    }

    fn on_gone(&self, gone: Box<dyn Fn() + Send + Sync>) {
        self.unexpected.tell(gone);
    }

    fn gone(&self, spaces: &mut [u64]) -> usize {
        let mut count = 0;
        while let Some(place) = spaces.get_mut(count) {
            let Some(process) = self.unexpected.next() else {
                break;
            };
            let all: Vec<_> = (self.held().spaces.iter())
                .map(|(&number, space)| (number, space.clone()))
                .collect();
            let its = |space: &Mutex<Space<H>>| {
                (locked(space).guest.as_ref()).is_some_and(|it| it.host_id() == process)
            };
            // The kernel may have closed it meanwhile.
            if let Some((number, _)) = all.into_iter().find(|(_, space)| its(space)) {
                // The kernel says whose the space is.
                eprintln!("guest process {process} of space {number} is gone");
                *place = number;
                count += 1;
            }
        }
        count
    }

    fn named(&self, space: u64, name: &str) -> bool {
        // Another thread of a process that runs, whose program does not change.
        let runs = |space: Arc<Mutex<Space<H>>>| locked(&space).guest.is_some();
        self.space(space).is_none_or(runs) || self.named.knows(space, name)
    }

    fn on_named(&self, told: Box<dyn Fn() + Send + Sync>) {
        let ahead = self.ahead.clone();
        self.named.on_answer(Box::new(move || {
            // The kernel asks for the process then: it is being made by that time.
            ahead.answered();
            told()
        }));
    }

    fn begins(&self, space: u64, maker: u64, name: Option<&str>) -> bool {
        // Nobody makes the one of a process that takes a new program: that is told as it passes.
        if maker != 0 {
            self.is_made_by(space, maker);
        }
        self.ahead.begins(space, maker, name)
    }

    fn waits(&self, maker: u64) {
        self.ahead.waits(maker);
    }

    fn rests(&self) {
        if !self.ahead.guesses() {
            return;
        }
        // The code of threads that were let go runs with no processor of the kernel's.
        let runs = (locked(&self.aways.held).threads.values())
            .any(|it| matches!(it.doing, Doing::Code | Doing::Call) && !it.asked);
        if !runs {
            self.ahead.rests();
        }
    }

    fn memory_low(&self, low: bool) {
        if low {
            crate::answers::rest();
        }
        self.ahead.low(low);
    }

    fn registers(&self, thread: u64, registers: &mut Registers) -> Told {
        let Some((_, known)) = self.thread(thread) else {
            return Told::Nothing;
        };
        // Whoever runs the thread holds it until it leaves its code.
        let known = match known.try_lock() {
            Ok(known) => known,
            Err(TryLockError::Poisoned(held)) => held.into_inner(),
            Err(TryLockError::WouldBlock) => return Told::Held,
        };
        if self.aways.let_go(thread) {
            return match known.channel.waiting() {
                Some((call, stack)) => {
                    registers::take_call(&call, registers);
                    registers[spaces::SP] = stack;
                    Told::Waits
                }
                None => Told::Nothing,
            };
        }
        // A frame the thread has not had yet is what its registers are.
        if let Owed::Frame(frame) = &known.owed {
            from_frame(frame, registers);
            return Told::All;
        }
        let frame = if H::OUTSIDE {
            (known.host_run(self.host.host_thread_pages()))
                .and_then(|pages| known.guest.frame(&known.channel, pages))
        } else {
            // Of a call that needs them all, they came with it.
            known.channel.frame_left().or_else(|| {
                known.ask(Reply::WantFrame, |it| match it {
                    Request::Frame(frame) => Some(*frame),
                    _ => None,
                })
            })
        };
        let Some(frame) = frame else {
            return Told::Nothing;
        };
        from_frame(&frame, registers);
        if let Owed::Returned(result) = known.owed {
            registers[registers::RESULT] = result;
        }
        Told::All
    }

    fn extended(&self, thread: u64, at: u64, capacity: u64) -> Option<(u64, u64)> {
        self.ready(at, capacity);
        if H::OUTSIDE {
            let (_, known) = self.thread(thread)?;
            let known = locked(&known);
            let pages = known.host_run(self.host.host_thread_pages())?;
            let (state, features) = known.guest.extended(&known.channel, pages)?;
            let len = state.len() as u64;
            let taken = len <= capacity && self.memory.get()?.write(at, &state).is_ok();
            return taken.then_some((len, features));
        }
        if !H::STATE_IN_POOL {
            let known = self.asked(thread)?;
            let known = locked(&known);
            let (len, features) = known.ask(Reply::WantState, |it| match it {
                Request::Extended { len, features, .. } => Some((*len, *features)),
                _ => None,
            })?;
            if len == 0 || len > capacity {
                return None;
            }
            let area = known.channel.state_left(len)?;
            let written = self.memory.get()?.write(at, &area).is_ok();
            return written.then_some((len, features));
        }
        let taken = self.reaching(thread, at, capacity, || {
            let (_, known) = self.thread(thread)?;
            let asked = Reply::WantExtended { at, len: capacity };
            // The kernel reads as many bytes there as the thread says.
            let taken = locked(&known).ask(asked, |it| match it {
                Request::Extended { len, features, .. } if *len <= capacity => {
                    Some((*len, *features))
                }
                _ => None,
            });
            taken
        });
        taken.filter(|&(len, _)| len != 0)
    }

    fn set_extended(&self, thread: u64, at: u64, len: u64) -> bool {
        if H::OUTSIDE {
            let (Some(memory), Some((_, known))) = (self.memory.get(), self.thread(thread)) else {
                return false;
            };
            if at.checked_add(len).is_none_or(|end| end > memory.len()) {
                return false;
            }
            let mut state = vec![0; len as usize];
            let known = locked(&known);
            let pages = known.host_run(self.host.host_thread_pages());
            return memory.read(at, &mut state).is_ok()
                && pages.is_some_and(|it| known.guest.set_extended(&known.channel, it, &state));
        }
        if !H::STATE_IN_POOL {
            let (Some(known), Some(memory)) = (self.asked(thread), self.memory.get()) else {
                return false;
            };
            let mut area = vec![0; len.min(STATE as u64 + 1) as usize];
            if memory.read(at, &mut area).is_err() {
                return false;
            }
            let known = locked(&known);
            // It begins with it.
            if let Some(first) = &mut *known.first.borrow_mut() {
                if first.state.is_empty() && area.len() <= STATE {
                    first.state = area;
                    return true;
                }
            }
            return known.first_apart().is_some() && known.sets_state(&area);
        }
        let taken = self.reaching(thread, at, len, || {
            let (_, known) = self.thread(thread)?;
            let taken = locked(&known).ask(Reply::SetExtended { at, len }, |it| match it {
                Request::ExtendedSet { taken } => Some(*taken),
                _ => None,
            });
            taken
        });
        taken == Some(true)
    }

    fn set_debug(&self, thread: u64, words: [u64; DEBUG_WORDS]) -> bool {
        let Some(known) = self.asked(thread) else {
            return false;
        };
        let mut known = locked(&known);
        let set = known.place.and_then(|it| known.guest.set_debug(it, &words));
        let taken = set.unwrap_or_else(|| {
            let taken = known.ask(registers::debug_reply(words), |it| match it {
                Request::DebugSet { taken } => Some(*taken),
                _ => None,
            });
            taken == Some(true)
        });
        if taken {
            known.debug = registers::debug_any(&words).then(|| Box::new(words));
        }
        taken
    }

    fn set_keys(&self, thread: u64, keys: [u64; KEY_WORDS], enabled: u64) -> bool {
        // A program of the host cannot give its own threads the keys: its kernel chooses them.
        if H::OUTSIDE {
            return false;
        }
        let Some(reply) = registers::keys_reply(keys, enabled) else {
            return false;
        };
        let Some(known) = self.asked(thread) else {
            return false;
        };
        let known = locked(&known);
        let taken = known.ask(reply, |it| match it {
            Request::KeysSet { taken } => Some(*taken),
            _ => None,
        });
        taken == Some(true)
    }

    fn vector_length(&self) -> u64 {
        registers::vector_length()
    }

    fn breakpoints(&self) -> Option<(u8, u8)> {
        self.host.breakpoints()
    }

    fn pass_tagged(&self, thread: u64, on: bool) -> bool {
        if registers::tagged_call(on).is_none() {
            return false;
        }
        let Some(known) = self.asked(thread) else {
            return false;
        };
        locked(&known).tagged = Some(on);
        true
    }

    fn passes(&self) -> bool {
        self.host.passes()
    }

    fn pass_file(&self, thread: u64, fd: u64, file: &std::fs::File, rights: u8) -> i64 {
        let Some(known) = self.asked(thread) else {
            return GONE;
        };
        let known = locked(&known);
        known.guest.pass_file(&known.channel, fd, file, rights)
    }

    fn map_file(
        &self,
        thread: u64,
        address: u64,
        length: u64,
        file: &std::fs::File,
        offset: u64,
        access: u64,
    ) -> i64 {
        let known = self.thread(thread).filter(|_| !self.aways.let_go(thread));
        let Some((number, known)) = known else {
            return GONE;
        };
        let Some(space) = self.space(number) else {
            return GONE;
        };
        let known = locked(&known);
        let before = {
            let mut space = locked(&space);
            let before = space.devices.clone();
            // From here on, what the kernel takes away leaves the range.
            space.forget_devices(address, address + length);
            space.devices.insert(address, address + length);
            before
        };
        // What it took away there before goes before the file comes.
        let mapped = if follow(&space, true, |_| true, |_| known.apply()) {
            (known.guest).map_file(&known.channel, address, length, file, offset, access)
        } else {
            GONE
        };
        if mapped < 0 {
            locked(&space).devices = before;
        }
        mapped
    }

    fn unmap_file(&self, space: u64, address: u64, length: u64) {
        if let Some(space) = self.space(space) {
            let mut space = locked(&space);
            space.forget_devices(address, address + length);
            space.unmap(address, length / PAGE);
        }
    }

    unsafe fn device_bytes(
        &self,
        space: u64,
        address: u64,
        bytes: *mut u8,
        len: u64,
        write: bool,
    ) -> bool {
        let Some(guest) = self.process_of(space) else {
            return false;
        };
        let len = len as usize;
        if write {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
            guest.device_write(address, bytes).is_ok()
        } else {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts_mut(bytes, len) };
            guest.device_read(address, bytes).is_ok()
        }
    }

    fn give_file(&self, thread: u64, file: &std::fs::File) -> i64 {
        let Some(known) = self.asked(thread) else {
            return GONE;
        };
        let known = locked(&known);
        known.guest.hold_file(&known.channel, file)
    }

    fn call_away(&self, thread: u64, number: u64, arguments: [u64; 6]) -> i64 {
        let call = dsx_syscall::Call {
            number,
            arguments,
            next: 0,
        };
        self.away_with(thread, Reply::Host(call))
    }

    fn futex_away(
        &self,
        thread: u64,
        number: u64,
        arguments: [u64; 6],
        place: u64,
        until: [u64; 2],
    ) -> i64 {
        let call = dsx_syscall::Call {
            number,
            arguments,
            next: 0,
        };
        self.away_with(thread, Reply::Wait { call, place, until })
    }

    fn called(&self, thread: u64) -> i64 {
        let Some((_, known)) = self.thread(thread) else {
            return GONE;
        };
        // Held before it counts as back: until its answer is taken, nobody else asks it anything.
        let known = locked(&known);
        const CALL: &str = "to make a call of the host's";
        let result = match self.aways.over(thread) {
            Some(_) => known.said().and_then(|said| known.taken(CALL, said, done)),
            None => known.answer(Wait::Call, CALL, done),
        };
        result.map_or(GONE, |result| result as i64)
    }

    fn drop_own(&self, thread: u64, own: u64) {
        if let Some(known) = self.asked(thread) {
            let known = locked(&known);
            known.guest.drop_own(&known.channel, own);
        }
    }

    fn fetch_file(&self, thread: u64, fd: u64) -> std::io::Result<std::fs::File> {
        let (_, known) = self
            .thread(thread)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
        let guest = locked(&known).guest.clone();
        guest.fetch_file(fd)
    }

    fn pass_rights(&self, space: u64, fd: u64, rights: u8) {
        if let Some(guest) = self.process_of(space) {
            guest.pass_rights(fd, rights);
        }
    }

    fn pass_close(&self, thread: u64, fd: u64) {
        if let Some(known) = self.asked(thread) {
            let known = locked(&known);
            known.guest.pass_close(&known.channel, fd);
        }
    }

    fn pass_command(&self, space: u64, fd: u64, command: u32) -> bool {
        (self.process_of(space)).is_some_and(|guest| guest.pass_command(fd, command))
    }

    fn pass_judge(&self, program: &[u64], narrowed: &mut [u64; NARROWED_WORDS]) -> bool {
        self.host.pass_judge(program, narrowed)
    }

    fn pass_narrow(
        &self,
        thread: u64,
        narrowed: &[u64; NARROWED_WORDS],
        all: bool,
        monotonic: bool,
        all_threads: bool,
    ) {
        let Some((space, known)) = self.thread(thread) else {
            return;
        };
        let more = Narrow {
            calls: *narrowed,
            all,
            monotonic,
        };
        locked(&known).narrows(more);
        if !all_threads {
            return;
        }
        // The others hear of it before their code runs on. Each is taken out of it, where it runs now,
        // and the kernel's task waits for that ([`Until::Out`]), not this processor.
        let others: Vec<Known<H::Process>> = (self.held().threads.iter())
            .filter(|&(&other, &(whose, _))| other != thread && whose == space)
            .map(|(&other, (_, known))| (other, known.clone()))
            .collect();
        for (other, known) in others {
            let mut known = locked(&known);
            known.narrows(more);
            self.take_out(other);
        }
    }

    fn host_pages(&self) -> u64 {
        (self.memory.get()).map_or(0, |memory| self.host.host_pages(memory))
    }

    fn host_thread_pages(&self) -> u64 {
        self.host.host_thread_pages()
    }

    fn register_barriers(&self, space: u64, barriers: u64) {
        if let Some(space) = self.space(space) {
            // The process starts knowing this ([`Host::start`]).
            locked(&space).barriers = barriers;
        }
    }

    fn counter(&self) -> Option<spaces::Counter> {
        match dsx_syscall::counter::of_this_host() {
            Ok(counter) => Some(spaces::Counter {
                frequency: counter.frequency,
                slack: counter.slack,
                epoch: counter.epoch,
                slept: counter.slept,
                now: counter.now,
            }),
            Err(why) => {
                // Not on a Linux host, whose own function gives its programs the time.
                if self.host.host_clock() == 0 {
                    eprintln!("programs ask the kernel for the time: {why}");
                }
                None
            }
        }
    }

    fn host_clock(&self) -> u64 {
        self.host.host_clock()
    }

    fn state(&self, space: u64, state: State) {
        // A guest that only says whose windows are away says nothing of its other processes.
        if !matches!(state, State::Front | State::Away) {
            self.says_states.store(true, Ordering::Relaxed);
        }
        let Some(space) = self.space(space) else {
            return;
        };
        let mut space = locked(&space);
        space.state = state;
        self.level(&mut space);
    }

    fn place_host(&self, space: u64, address: u64) {
        let Some(space) = self.space(space) else {
            return;
        };
        let end = address + self.host_pages() * PAGE;
        let guest = {
            let mut space = locked(&space);
            // A space with no process yet starts it knowing this ([`Host::start`]).
            space.host_at = Some(address);
            space.kept.insert(address, end);
            space.guest.clone()
        };
        if let Some(guest) = guest {
            guest.place_host(address);
        }
    }

    fn place_thread_host(&self, thread: u64, address: u64) -> bool {
        let Some((number, known)) = self.thread(thread) else {
            return false;
        };
        let mut known = locked(&known);
        // A thread that runs with its pages there already, as after it went on with another
        // program, has nothing to do.
        if known.host_at == Some(address) {
            return false;
        }
        known.host_at = Some(address);
        let end = address + self.host.host_thread_pages() * PAGE;
        let behind = self.space(number).is_some_and(|space| {
            let mut space = locked(&space);
            space.kept.insert(address, end);
            space.behind_at(address, end)
        });
        // What the kernel took away there before goes before the thread's pages come. Any other change
        // waits for nobody here: a process that was just started takes longest to do its first.
        if behind {
            self.applied(number);
        }
        known.guest.place_thread_host(&known.channel, address);
        let begins = known.place.is_none();
        if begins {
            known.telling = Some(Telling::Start);
        }
        begins
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_kernel::spaces;
    use dsx_syscall::Call;
    use std::sync::atomic::AtomicBool;

    /// A host that starts no process: what these tests ask of a space needs none.
    struct NoHost;

    /// A process that is never started, and what the host was asked to give it.
    #[derive(Default)]
    struct NoProcess {
        levels: Mutex<Vec<Level>>,
        /// What it says it holds. `None` for one that is gone.
        holds: Option<Vec<file::Held>>,
        /// Held while it does not answer.
        silent: Arc<Mutex<()>>,
        /// How often it let go of files' pages.
        let_go: Arc<AtomicU64>,
        /// How many of the processes do so now, and the most that did at once.
        at_once: Arc<Mutex<(u64, u64)>>,
        /// Counts how often the processes were made to hold no page of the kernel's memory.
        rests: Option<&'static AtomicU64>,
        /// How long each of its threads ran.
        ran: AtomicU64,
        /// The host has made the thread it was asked for.
        begun: AtomicBool,
        /// How many bytes it has that can be put away.
        own: AtomicU64,
        /// What it keeps until it has ended. `None` for one that has.
        keeps: Mutex<Option<Vec<Box<dyn Send + Sync>>>>,
        /// What happens as it is asked to apply its changes, one after the other, and whether it did then.
        settles: Mutex<VecDeque<Settles>>,
        /// The files that were taken back from it.
        taken: Mutex<Vec<u32>>,
    }

    type Settles = Box<dyn FnOnce() -> bool + Send>;

    impl Host for NoHost {
        type Process = NoProcess;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<NoProcess> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        const TELLS_HELD: bool = true;

        const HOLDS_FILES_TO_ITS_END: bool = true;

        /// The tests' own process, which has other tests in it.
        fn put_own_away(_goes_on: &dyn Fn() -> bool) -> std::io::Result<(u64, bool)> {
            Ok((0, true))
        }

        fn held(_pool: &Pool) -> Vec<file::Held> {
            vec![part(1, 0, 0b1001), part(file::POOL, VIEW, 0b0110)]
        }

        fn pieces(_pool: &Pool) -> Vec<u64> {
            vec![VIEW, 2 * VIEW]
        }
    }

    /// The pages of a part of a file, as one that holds them says it.
    fn part(file: u32, at: u64, pages: u16) -> file::Held {
        file::Held { file, at, pages }
    }

    impl Process for NoProcess {
        fn worked(&self) -> Option<u64> {
            Some(self.ran.load(Ordering::Relaxed))
        }

        fn put_away(&self, goes_on: &dyn Fn() -> bool) -> std::io::Result<(u64, bool)> {
            Ok(match goes_on() {
                true => (self.own.swap(0, Ordering::Relaxed), true),
                false => (0, false),
            })
        }

        fn rest_pieces(&self) -> usize {
            if let Some(rests) = self.rests {
                rests.fetch_add(1, Ordering::Relaxed);
            }
            0
        }

        fn held(&self) -> std::io::Result<Vec<file::Held>> {
            drop(locked(&self.silent));
            let gone = std::io::ErrorKind::BrokenPipe;
            self.holds.clone().ok_or_else(|| gone.into())
        }

        fn rest_files(&self) -> std::io::Result<()> {
            drop(locked(&self.silent));
            {
                let mut at_once = locked(&self.at_once);
                at_once.0 += 1;
                at_once.1 = at_once.1.max(at_once.0);
            }
            std::thread::sleep(Duration::from_millis(5));
            locked(&self.at_once).0 -= 1;
            self.let_go.fetch_add(1, Ordering::Relaxed);
            let gone = std::io::ErrorKind::BrokenPipe;
            self.holds.as_ref().map(drop).ok_or_else(|| gone.into())
        }

        fn channel(&self) -> Arc<Channel> {
            unreachable!("no process starts in these tests")
        }

        #[cfg(feature = "settle-dump")]
        fn channels(&self) -> Vec<Arc<Channel>> {
            Vec::new()
        }

        fn thread(&self) -> std::io::Result<Arc<Channel>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn waits_on(&self, _thread: &Arc<Channel>) -> bool {
            false
        }

        fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
            None
        }

        fn makes_next(self: Arc<Self>) {}

        fn none_waits(&self) {}

        fn settle(&self) -> bool {
            let next = locked(&self.settles).pop_front();
            next.is_some_and(|settles| settles())
        }

        fn take_file(&self, file: u32) {
            locked(&self.taken).push(file);
        }

        fn keep(&self, held: Box<dyn Send + Sync>) {
            if let Some(keeps) = &mut *locked(&self.keeps) {
                keeps.push(held);
            }
        }

        fn host_id(&self) -> u32 {
            0
        }

        fn end(&self, _why: &str) {}

        fn leave(&self) {}

        fn end_now(&self) {}

        fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
            None
        }

        fn over(&self) {}

        fn stop(&self, _place: u32) {}

        fn begun(&self, _thread: &Channel) -> bool {
            self.begun.load(Ordering::Relaxed)
        }

        fn clock(&self) -> u64 {
            2 * self.ran.load(Ordering::Relaxed)
        }

        fn thread_clock(&self, _place: u32) -> Option<u64> {
            Some(self.ran.load(Ordering::Relaxed))
        }

        fn give_level(&self, level: Level) -> std::io::Result<()> {
            locked(&self.levels).push(level);
            Ok(())
        }

        fn own_read(&self, _at: u64, _guest: u64, _into: &mut [u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn own_write(&self, _at: u64, _guest: u64, _bytes: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn give_file(&self, _file: u32, _write: bool) -> std::io::Result<u32> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    #[test]
    fn fr48_no_thread_ran_longer_than_the_time_that_passed() {
        let passed = std::time::Duration::from_nanos(1_000);
        assert_eq!(possible([600, 300], passed), [600, 300]);
        assert_eq!(possible([600, 700], passed), [600, 400]);
        assert_eq!(possible([u64::MAX, u64::MAX], passed), [1_000, 0]);
    }

    /// Others see what a thread runs that was let go and asks for nothing, as often as they look, and
    /// see nothing of a thread that is not away.
    #[test]
    fn fr48_what_a_thread_that_is_away_runs_is_seen_while_it_runs() {
        let guests = Guests::with_host(NoHost);
        let guest = Arc::new(NoProcess::default());
        let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
        channel.let_go(Reply::Resume);
        let began = std::time::Instant::now();
        locked(&guests.aways.held).threads.insert(
            3,
            Away {
                channel,
                guest: guest.clone(),
                place: 1,
                task: None,
                asked: false,
                starts: false,
                taken: false,
                near: false,
                since: began,
                counted: std::time::Duration::ZERO,
                doing: Doing::Code,
            },
        );
        assert_eq!(guests.runs(3), [0, 0]);
        while began.elapsed() < std::time::Duration::from_micros(10) {
            std::hint::spin_loop();
        }
        guest.ran.store(5_000, Ordering::Relaxed);
        assert_eq!(guests.runs(3), [5_000, 0]);
        assert_eq!(guests.runs(3), [5_000, 0]);
        assert_eq!(guests.clock(3), 10_000);
        // It was not away for longer than that, whatever is said of it.
        guest.ran.store(u64::MAX, Ordering::Relaxed);
        let [own, host] = guests.runs(3);
        assert!(own <= began.elapsed().as_nanos() as u64, "{own}");
        assert_eq!(host, 0);
        assert_eq!((guests.runs(4), guests.clock(4)), ([0, 0], 0));
    }

    /// The kernel's task goes on once the host has made its thread, which asks a moment later: that takes
    /// a wake less in a row. One that is there and has not asked yet is waited for as any other.
    #[test]
    fn nfr3_a_new_thread_is_expected_from_when_the_host_made_it() {
        let guests = Guests::with_host(NoHost);
        let guest = Arc::new(NoProcess::default());
        let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
        channel.will_ring();
        for (thread, starts) in [(3, true), (4, false)] {
            locked(&guests.aways.held).threads.insert(
                thread,
                Away {
                    channel: channel.clone(),
                    guest: guest.clone(),
                    place: 0,
                    task: None,
                    asked: false,
                    doing: Doing::Told,
                    starts,
                    taken: false,
                    near: false,
                    since: std::time::Instant::now(),
                    counted: std::time::Duration::ZERO,
                },
            );
        }
        let kept = |thread, task| matches!(guests.wait(thread, task), spaces::Waited::Kept);
        assert!(kept(3, 30) && kept(4, 40));
        guests.aways.rung();
        assert!(locked(&guests.aways.held).woken.is_empty());
        guest.begun.store(true, Ordering::Relaxed);
        guests.aways.rung();
        assert_eq!(locked(&guests.aways.held).woken, [30]);
    }

    /// Memory that a process is changed in while none of its code runs: a thread on another processor
    /// counts, and one that was let go, and not the one that the changes are for.
    #[test]
    fn nfr1_a_process_stands_still_while_none_of_its_other_threads_runs() {
        let guests = Guests::with_host(NoHost);
        let channel = Arc::new(Channel::create(std::time::Duration::ZERO).unwrap());
        let (guest, other) = (Arc::new(NoProcess::default()), Arc::default());
        let on = |processor, guest: &Arc<NoProcess>| {
            (guests.running()).insert(processor, (guest.clone(), 70, channel.clone()));
        };
        on(1, &guest);
        on(2, &other);
        assert!(!guests.runs_beside(&guest, 1));
        on(3, &guest);
        assert!(guests.runs_beside(&guest, 1));
        guests.running().remove(&3);
        assert!(!guests.runs_beside(&guest, 1));
        let known = Thread {
            guest: guest.clone(),
            channel: channel.clone(),
            begins: false,
            place: Some(70),
            host_at: None,
            owed: Owed::Nothing,
            debug: None,
            narrow: None,
            tagged: None,
            telling: None,
            copies: Vec::new(),
            end: None,
            making: None,
            made: Vec::new(),
            renewed: false,
            inside: None,
            door: 0,
            had_way: None,
            first: RefCell::default(),
        };
        (guests.aways).keep(5, &known, 70, (Doing::Code, true));
        assert!(guests.runs_beside(&guest, 1) && !guests.runs_beside(&other, 2));
    }

    /// A processor that stands still is told of by another, whatever it holds.
    #[test]
    fn nfr5_what_a_processor_waits_for_is_told_without_waiting_for_it() {
        let guests = Guests::with_host(NoHost);
        assert_eq!(guests.doing(1), "it runs no guest thread");
        let guest = Arc::new(NoProcess::default());
        let channel = Arc::new(Channel::create(std::time::Duration::ZERO).unwrap());
        guests
            .running()
            .insert(1, (guest.clone(), 70, channel.clone()));
        let kernel = std::thread::spawn({
            let channel = channel.clone();
            move || channel.next()
        });
        while channel.kernel_side() != "asleep" {
            std::thread::yield_now();
        }
        let says = guests.doing(1);
        assert!(says.contains("thread 70 of host process 0"), "{says}");
        assert!(says.contains("idle"), "{says}");
        assert!(says.ends_with("asleep"), "{says}");
        channel.close();
        assert_eq!(kernel.join().unwrap(), None);
        guests.running().remove(&1);

        let known = Arc::new(Mutex::new(Thread {
            guest,
            channel,
            begins: false,
            place: None,
            host_at: None,
            owed: Owed::Nothing,
            debug: None,
            narrow: None,
            tagged: None,
            telling: None,
            copies: Vec::new(),
            making: None,
            made: Vec::new(),
            renewed: false,
            inside: None,
            end: None,
            door: 0,
            had_way: None,
            first: RefCell::default(),
        }));
        guests.held().threads.insert(5, (9, known.clone()));
        assert_eq!(guests.doing(1), "it runs no guest thread");
        let asked = locked(&known);
        let says = guests.doing(1);
        assert!(says.ends_with("a thread of space 9 is held"), "{says}");
        drop(asked);
        let running = guests.running();
        assert!(!guests.doing(1).is_empty());
        drop(running);
    }

    #[test]
    fn fr44_each_change_of_state_changes_a_processs_priority_once() {
        let guests = Guests::with_host(NoHost);
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let space = guests.open(0, 1).unwrap();
        // A process may be behind the others before it has a thread.
        guests.state(space, State::Background);
        let process = Arc::new(NoProcess::default());
        {
            let space = guests.space(space).unwrap();
            let mut space = locked(&space);
            space.guest = Some(process.clone());
            guests.level(&mut space);
        }
        let given = || std::mem::take(&mut *locked(&process.levels));
        assert_eq!(given(), [Level::Low]);
        guests.state(space, State::Background);
        assert_eq!(given(), []);
        guests.state(space, State::Cached);
        assert_eq!(given(), [Level::Lowest]);
        // What the user waits for is not this process.
        guests.work(Speed::Full);
        guests.work(Speed::Usual);
        assert_eq!(given(), []);
        guests.state(space, State::Front);
        assert_eq!(given(), [Level::Usual]);
        guests.work(Speed::Frugal);
        guests.work(Speed::Frugal);
        assert_eq!(given(), [Level::Low]);
        guests.work(Speed::Usual);
        assert_eq!(given(), [Level::Usual]);
    }

    /// The host shortens no file that a process has mapped, and one that was told to end has its
    /// files mapped until it has ended. Whoever is to shorten one hears of that end.
    #[test]
    fn fr51_a_file_is_let_go_of_once_a_process_that_was_told_to_end_has_ended() {
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(NoHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let guest = Arc::new(NoProcess {
            keeps: Mutex::new(Some(Vec::new())),
            ..NoProcess::default()
        });
        let number = guests.open(0, 1).unwrap();
        {
            let space = guests.space(number).unwrap();
            let mut space = locked(&space);
            space.files = [((1, false), 70), ((2, true), 71)].into();
            space.guest = Some(guest.clone());
        }
        guests.close(number, false);
        // One that it never had is let go of at once.
        guests.forget_file(3);

        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || {
            guests.forget_file(1);
            tell.send(()).unwrap();
        });
        assert!(
            told.recv_timeout(Duration::from_millis(50)).is_err(),
            "the process has the file still"
        );
        drop(locked(&guest.keeps).take());
        told.recv_timeout(Duration::from_secs(20)).unwrap();
        // It has ended, so nobody waits for it again.
        guests.forget_file(2);
    }

    /// Guests with one process that lives, and that has file 1 in the space that this names.
    fn one_with_a_file() -> (&'static Guests<NoHost>, Arc<NoProcess>, u64) {
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(NoHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let guest = Arc::new(NoProcess {
            keeps: Mutex::new(Some(Vec::new())),
            ..NoProcess::default()
        });
        let number = guests.open(0, 1).unwrap();
        let space = guests.space(number).unwrap();
        let mut space = locked(&space);
        space.files = [((1, false), 70), ((1, true), 71)].into();
        space.guest = Some(guest.clone());
        (guests, guest, number)
    }

    /// The process of `from` goes on with another program, as [`Spaces::pass`] has it. Its new space.
    fn goes_on_elsewhere(guests: &Guests<NoHost>, from: u64) -> u64 {
        let to = guests.open(PAGE, 1).unwrap();
        let (old, new) = (guests.space(from).unwrap(), guests.space(to).unwrap());
        let (mut old, mut new) = (locked(&old), locked(&new));
        new.guest = old.guest.take();
        new.files = std::mem::take(&mut old.files);
        new.going = std::mem::take(&mut old.going);
        guests.files_passed.fetch_add(1, Ordering::SeqCst);
        to
    }

    /// Has file 1 forgotten on a thread of its own, which says when it is through.
    fn forgets(guests: &'static Guests<NoHost>) -> mpsc::Receiver<()> {
        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || {
            guests.forget_file(1);
            let _ = tell.send(());
        });
        told
    }

    const SOON: Duration = Duration::from_secs(20);

    /// A child ends just as the kernel forgets a file of its, and its process is kept for the next child: it
    /// lives, and it has let go of the file once it is empty.
    #[test]
    fn x_fr23_a_file_is_not_waited_for_until_the_end_of_a_process_that_is_kept() {
        // As closing the space comes to its end, and in the middle of it.
        for is_through in [true, false] {
            a_file_goes_as_its_process_is_kept(is_through);
        }
    }

    fn a_file_goes_as_its_process_is_kept(is_through: bool) {
        let (guests, guest, number) = one_with_a_file();
        let (say, said) = mpsc::channel();
        let its = guest.clone();
        locked(&guest.settles).push_back(Box::new(move || {
            // What closing the space comes to for a process that is to go on ([`Spaces::close`]).
            let space = guests.space(number).unwrap();
            let end = Arc::<End>::default();
            {
                let mut held = guests.held();
                held.ending.push(Ending {
                    of: Arc::downgrade(&its),
                    end: end.clone(),
                    files: BTreeSet::new(),
                    process: Some(0),
                });
                held.spaces.remove(&number);
            }
            let mut space = locked(&space);
            if is_through {
                space.guest = None;
                assert_eq!(std::mem::take(&mut space.going), [(1, 70), (1, 71)]);
            }
            say.send(UntilTheEnd(end)).unwrap();
            false
        }));
        let told = forgets(guests);
        let empties = said.recv_timeout(SOON).unwrap();
        assert!(
            told.recv_timeout(Duration::from_millis(50)).is_err(),
            "it has the file still"
        );
        drop(empties);
        told.recv_timeout(SOON).unwrap();
        assert!(locked(&guest.keeps).is_some(), "it lives");
        // Whoever emptied it took them back.
        assert_eq!(*locked(&guest.taken), []);
    }

    /// A process goes on with one program after another as the kernel forgets a file of its.
    #[test]
    fn fr51_a_file_is_followed_through_every_program_that_a_process_goes_on_with() {
        let (guests, guest, number) = one_with_a_file();
        {
            let mut settles = locked(&guest.settles);
            settles.push_back(Box::new(move || {
                let second = goes_on_elsewhere(guests, number);
                goes_on_elsewhere(guests, second);
                false
            }));
            let third = number + 2;
            settles.push_back(Box::new(move || {
                goes_on_elsewhere(guests, third);
                false
            }));
            settles.push_back(Box::new(|| true));
        }
        forgets(guests).recv_timeout(SOON).unwrap();
        assert_eq!(*locked(&guest.taken), [70, 71], "each once");
    }

    /// A space that is closed while the kernel forgets a file of its process, which ends with it.
    #[test]
    fn fr51_a_file_of_a_process_whose_space_is_closed_meanwhile_is_waited_for_until_its_end() {
        let (guests, guest, number) = one_with_a_file();
        locked(&guest.settles).push_back(Box::new(move || {
            guests.close(number, false);
            false
        }));
        let told = forgets(guests);
        assert!(told.recv_timeout(Duration::from_millis(50)).is_err());
        drop(locked(&guest.keeps).take());
        told.recv_timeout(SOON).unwrap();
    }

    /// The host ends a process that has a file mapped, as its user can. Nobody waits for more than that end.
    #[test]
    fn fr51_a_file_of_a_process_that_somebody_ended_is_let_go_of_with_its_end() {
        let (guests, guest, _) = one_with_a_file();
        let told = forgets(guests);
        assert!(told.recv_timeout(Duration::from_millis(50)).is_err());
        drop(locked(&guest.keeps).take());
        told.recv_timeout(SOON).unwrap();
        let (guests, guest, _) = one_with_a_file();
        drop(locked(&guest.keeps).take());
        forgets(guests).recv_timeout(SOON).unwrap();
    }

    /// Each process calls a file by a name of its own, and this process by another.
    #[test]
    fn nfr1_a_page_that_several_processes_hold_is_counted_once() {
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(NoHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let silent = Arc::new(Mutex::new(()));
        let begin = |files: &[(u32, u32)], holds: Option<Vec<file::Held>>| {
            let space = guests.space(guests.open(0, 1).unwrap()).unwrap();
            let mut space = locked(&space);
            space.files = (files.iter())
                .map(|&(ours, theirs)| ((ours, false), theirs))
                .collect();
            space.guest = Some(Arc::new(NoProcess {
                holds,
                silent: silent.clone(),
                ..NoProcess::default()
            }));
        };
        begin(
            &[(1, 70), (2, 71)],
            Some(vec![
                part(70, 0, 0b0011),
                part(71, 0, 0b0001),
                part(file::POOL, VIEW, 0b1100),
            ]),
        );
        begin(
            &[(1, 80)],
            Some(vec![
                part(80, 0, 0b0110),
                part(80, VIEW, 0x8000),
                // Of no file the process was given.
                part(81, 0, 0xffff),
                part(file::POOL, 2 * VIEW, 1),
                // Of no piece there is.
                part(file::POOL, 3 * VIEW, 0xffff),
            ]),
        );
        // One that ended holds nothing.
        begin(&[(1, 90)], None);
        // Of file 1 the first four pages and one of the next part, and one page of file 2.
        let soon = Duration::from_secs(20);
        // Of the pool three pages of one piece and one of the other.
        let all = InMemory {
            kernel: 4 * PAGE,
            files: 6 * PAGE,
            pieces: [(VIEW, 0b1110), (2 * VIEW, 1)].into(),
        };
        let held = |wait| guests.in_memory(wait).unwrap().ok();
        assert_eq!(held(soon), Some(all.clone()));
        // One that does not answer holds up nobody, and is asked by one thread at most.
        let quiet = locked(&silent);
        assert_eq!(held(Duration::from_millis(50)), None);
        assert_eq!(held(soon), None);
        drop(quiet);
        while guests.asking.try_lock().is_err() {
            std::thread::yield_now();
        }
        assert_eq!(held(soon), Some(all));
    }

    #[test]
    fn nfr1_the_processes_let_go_of_files_one_by_one_and_nobody_waits_for_a_silent_one() {
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(NoHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let silent = Arc::new(Mutex::new(()));
        let at_once = Arc::<Mutex<(u64, u64)>>::default();
        let let_go: Vec<Arc<AtomicU64>> = (0..4)
            .map(|which| {
                let let_go = Arc::<AtomicU64>::default();
                let space = guests.space(guests.open(0, 1).unwrap()).unwrap();
                locked(&space).guest = Some(Arc::new(NoProcess {
                    // One is gone, which keeps nobody from the next.
                    holds: (which != 2).then(Vec::new),
                    silent: match which {
                        0 => silent.clone(),
                        _ => Arc::default(),
                    },
                    let_go: let_go.clone(),
                    at_once: at_once.clone(),
                    ..NoProcess::default()
                }));
                let_go
            })
            .collect();
        // A space whose program has not started yet has nothing to let go of.
        guests.open(0, 1).unwrap();
        // Waits until the processes let go so many times each, and nobody is left to be told.
        let until = |times: [u64; 4]| {
            let began = std::time::Instant::now();
            loop {
                let counts: Vec<u64> =
                    (let_go.iter().map(|it| it.load(Ordering::Relaxed))).collect();
                if counts == times && *locked(&guests.letting_go) == Round::Over {
                    return;
                }
                assert!(began.elapsed() < Duration::from_secs(20), "{counts:?}");
                std::thread::yield_now();
            }
        };
        let quiet = locked(&silent);
        // It returns while the first process does not answer, and those behind it have their turn.
        guests.rest(Quiet::Rests, || ());
        until([0, 1, 1, 1]);
        // The next time that one is not told again: it still has to answer the first time.
        guests.rest(Quiet::Rests, || ());
        until([0, 2, 2, 2]);
        assert_eq!(locked(&guests.not_through).len(), 1);
        assert_eq!(locked(&at_once).1, 1);
        drop(quiet);
        until([1, 2, 2, 2]);
        let began = std::time::Instant::now();
        while !locked(&guests.not_through).is_empty() {
            assert!(began.elapsed() < Duration::from_secs(20));
            std::thread::yield_now();
        }
        guests.rest(Quiet::Rests, || ());
        until([2, 3, 3, 3]);
        assert_eq!(*locked(&at_once), (0, 1));
    }

    /// The host has the memory of what the kernel frees back only once no process holds it.
    #[test]
    fn nfr1_no_process_holds_the_kernels_memory_as_the_kernel_frees_what_it_does_not_use() {
        static RESTS: AtomicU64 = AtomicU64::new(0);
        static BEFORE: AtomicU64 = AtomicU64::new(u64::MAX);
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(NoHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        for _ in 0..3 {
            let space = guests.space(guests.open(0, 1).unwrap()).unwrap();
            locked(&space).guest = Some(Arc::new(NoProcess {
                holds: Some(Vec::new()),
                rests: Some(&RESTS),
                ..NoProcess::default()
            }));
        }
        // A space whose program has not started yet has no process.
        guests.open(0, 1).unwrap();
        guests.rest(Quiet::Rests, || {
            BEFORE.store(RESTS.load(Ordering::Relaxed), Ordering::Relaxed)
        });
        let began = std::time::Instant::now();
        while *locked(&guests.letting_go) != Round::Over {
            assert!(began.elapsed() < Duration::from_secs(20));
            std::thread::yield_now();
        }
        assert_eq!(BEFORE.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn nfr1_each_process_that_nobody_notices_has_all_its_memory_put_away_at_one_rest() {
        const MIB: u64 = 1 << 20;
        let guests = Guests::with_host(NoHost);
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let states = [
            State::Front,
            State::Noticed,
            State::Unseen,
            State::Background,
            State::Cached,
        ];
        let processes = states.map(|state| {
            let number = guests.open(0, 1).unwrap();
            guests.state(number, state);
            let process = Arc::new(NoProcess {
                own: AtomicU64::new(20 * MIB),
                ..NoProcess::default()
            });
            let space = guests.space(number).unwrap();
            locked(&space).guest = Some(process.clone());
            process
        });
        let left = || {
            (processes.iter())
                .map(|it| it.own.load(Ordering::Relaxed) / MIB)
                .collect::<Vec<_>>()
        };
        guests.put_away(1);
        assert_eq!(left(), [20; 5], "the user opened an app meanwhile");
        guests.put_away(0);
        assert_eq!(left(), [20, 20, 0, 0, 0]);
    }

    /// Android's screen goes off some seconds before it dozes, and it works for that in between.
    #[test]
    fn nfr1_no_process_has_its_memory_put_away_before_the_guest_is_done() {
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(NoHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let silent = Arc::new(Mutex::new(()));
        let number = guests.open(0, 1).unwrap();
        guests.state(number, State::Unseen);
        let process = Arc::new(NoProcess {
            holds: Some(Vec::new()),
            silent: silent.clone(),
            own: AtomicU64::new(PAGE),
            ..NoProcess::default()
        });
        locked(&guests.space(number).unwrap()).guest = Some(process.clone());
        let left_once_over = || {
            let began = std::time::Instant::now();
            while *locked(&guests.letting_go) != Round::Over {
                assert!(began.elapsed() < Duration::from_secs(20));
                std::thread::yield_now();
            }
            process.own.load(Ordering::Relaxed)
        };
        guests.rest(Quiet::Soon, || ());
        assert_eq!(left_once_over(), PAGE);
        // It rests while the first round still goes on, and a word that says less does not undo it.
        let quiet = locked(&silent);
        guests.rest(Quiet::Soon, || ());
        guests.rest(Quiet::Rests, || ());
        guests.rest(Quiet::Soon, || ());
        assert_eq!(
            *locked(&guests.letting_go),
            Round::GoesAndAgain(Quiet::Rests)
        );
        drop(quiet);
        assert_eq!(left_once_over(), 0);
    }

    /// A guest whose programs are all alike, as a Linux distribution's are.
    #[test]
    fn nfr1_where_nobody_says_states_what_did_not_run_between_two_rests_is_put_away() {
        const MIB: u64 = 1 << 20;
        let guests = Guests::with_host(NoHost);
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let [works, sleeps] = [(); 2].map(|()| {
            let process = Arc::new(NoProcess {
                own: AtomicU64::new(8 * MIB),
                ..NoProcess::default()
            });
            let space = guests.space(guests.open(0, 1).unwrap()).unwrap();
            locked(&space).guest = Some(process.clone());
            process
        });
        let left = || [&works, &sleeps].map(|it| it.own.load(Ordering::Relaxed) / MIB);
        guests.put_away(0);
        assert_eq!(left(), [8, 8], "nothing is known of the time before");
        works.ran.fetch_add(1, Ordering::Relaxed);
        guests.put_away(0);
        assert_eq!(left(), [8, 0]);
        guests.put_away(0);
        assert_eq!(left(), [0, 0], "it did not run since");
    }

    /// A distribution that says whose windows are away still says nothing of the others.
    #[test]
    fn x_fr17_an_app_that_is_put_away_leaves_the_rest_of_a_distribution_as_it_was() {
        let guests = Guests::with_host(NoHost);
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let number = guests.open(0, 1).unwrap();
        guests.state(number, State::Away);
        guests.state(number, State::Front);
        assert!(!guests.says_states.load(Ordering::Relaxed));
        guests.state(number, State::Unseen);
        assert!(guests.says_states.load(Ordering::Relaxed));
    }

    /// What the processes read between two words of the host is not to stay because the round for the
    /// first word was still going on.
    #[test]
    fn nfr1_files_are_let_go_of_once_more_when_that_was_asked_for_meanwhile() {
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(NoHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let silent = Arc::new(Mutex::new(()));
        let let_go = Arc::<AtomicU64>::default();
        let space = guests.space(guests.open(0, 1).unwrap()).unwrap();
        locked(&space).guest = Some(Arc::new(NoProcess {
            holds: Some(Vec::new()),
            silent: silent.clone(),
            let_go: let_go.clone(),
            ..NoProcess::default()
        }));
        let until_over = || {
            let began = std::time::Instant::now();
            while *locked(&guests.letting_go) != Round::Over {
                assert!(began.elapsed() < Duration::from_secs(20));
                std::thread::yield_now();
            }
            let_go.load(Ordering::Relaxed)
        };
        // The process is at it when the word comes twice more: one round more is for both.
        let quiet = locked(&silent);
        guests.rest(Quiet::Rests, || ());
        guests.rest(Quiet::Rests, || ());
        guests.rest(Quiet::Rests, || ());
        assert_eq!(
            *locked(&guests.letting_go),
            Round::GoesAndAgain(Quiet::Rests)
        );
        drop(quiet);
        assert_eq!(until_over(), 2);
        // An app that was opened meanwhile keeps what it reads.
        let quiet = locked(&silent);
        guests.rest(Quiet::Rests, || ());
        guests.rest(Quiet::Rests, || ());
        guests.opens(Some("com.example.app"));
        drop(quiet);
        assert_eq!(until_over(), 3);
    }

    fn space(queue: bool) -> Space<NoHost> {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let mut space = Space::new(pool.clone(), 0, 1, None, Arc::default());
        if queue {
            space.queue = Some(Changes::new(pool, 0, 1));
        }
        space
    }

    /// The guest processes of [`ProbeHost`], which it looks at while it starts a process.
    static PROBED: OnceLock<&'static Guests<ProbeHost>> = OnceLock::new();

    /// A host that starts no process, and says whether any page could move while it was
    /// asked to start one.
    struct ProbeHost(Mutex<Option<bool>>);

    impl Host for ProbeHost {
        type Process = NoProcess;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<NoProcess> {
            let free = PROBED.get().unwrap().moves.none();
            *locked(&self.0) = Some(free);
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    /// A host whose processes are given pieces of the pool.
    struct PieceHost;

    /// A process that is given pieces, unless it is to take those before first.
    #[derive(Default)]
    struct Holder {
        /// What happens once, just before it is looked whether it has a piece that it was given.
        #[cfg(windows)]
        looked: Mutex<Option<Looked>>,
        pieces: Mutex<crate::pieces::Pieces>,
        full: Mutex<bool>,
        told: Mutex<u32>,
        over: Mutex<u32>,
        /// The files it was given and has no more.
        taken: Mutex<Vec<u32>>,
        /// What it says when a piece is taken out of it.
        shut: Mutex<Option<bool>>,
        /// What happens as that is done.
        shuts: Mutex<Option<Box<dyn Fn() + Send>>>,
        asked: Mutex<u32>,
        /// Whether it is given pieces beside those that are asked for.
        #[cfg(windows)]
        beside: Mutex<bool>,
        /// Whether it applied its changes when it was asked to.
        applies: Mutex<bool>,
        /// Whether it was told to end, and what is kept until it has.
        ends: Mutex<bool>,
        kept: Mutex<Vec<Box<dyn Send + Sync>>>,
    }

    #[cfg(windows)]
    type Looked = Box<dyn FnOnce(&Holder, u64) + Send>;

    /// The file of a [`PieceHost`], and what a [`Holder`] calls it.
    const FILE: u32 = 9;
    const TO_READ: u32 = 20;
    const TO_WRITE: u32 = 21;

    /// The pages of any piece that a [`PieceHost`] says are in memory.
    const THERE: u16 = 0b101;

    impl Host for PieceHost {
        type Process = Holder;

        fn piece_there(_pool: &Pool, _piece: u64) -> u16 {
            THERE
        }

        /// A file is behind the memory.
        fn file_at(pool: &Pool, at: u64) -> Option<(u32, u64)> {
            Some((FILE, at.checked_sub(pool.len())?))
        }

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<Holder> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    impl Process for Holder {
        fn channel(&self) -> Arc<Channel> {
            unreachable!("no process starts in these tests")
        }

        #[cfg(feature = "settle-dump")]
        fn channels(&self) -> Vec<Arc<Channel>> {
            Vec::new()
        }

        fn thread(&self) -> std::io::Result<Arc<Channel>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn waits_on(&self, _thread: &Arc<Channel>) -> bool {
            false
        }

        fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
            None
        }

        fn makes_next(self: Arc<Self>) {}

        fn none_waits(&self) {}

        fn settle(&self) -> bool {
            *locked(&self.asked) += 1;
            *locked(&self.applies)
        }

        fn piece_shut(&self, _piece: u64) -> Option<bool> {
            if let Some(shuts) = &*locked(&self.shuts) {
                shuts();
            }
            *locked(&self.shut)
        }

        fn is_told_to_end(&self) -> bool {
            *locked(&self.ends)
        }

        fn keep(&self, held: Box<dyn Send + Sync>) {
            // One that was not told to end is taken for one that ended by itself.
            if *locked(&self.ends) {
                locked(&self.kept).push(held);
            }
        }

        fn host_id(&self) -> u32 {
            0
        }

        fn end(&self, _why: &str) {}

        fn leave(&self) {}

        fn end_now(&self) {}

        fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
            None
        }

        fn over(&self) {
            *locked(&self.over) += 1;
        }

        fn stop(&self, _place: u32) {}

        fn give_level(&self, _level: Level) -> std::io::Result<()> {
            Ok(())
        }

        fn own_read(&self, _at: u64, _guest: u64, _into: &mut [u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn own_write(&self, _at: u64, _guest: u64, _bytes: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn give_file(&self, file: u32, write: bool) -> std::io::Result<u32> {
            assert_eq!(file, FILE);
            Ok(if write { TO_WRITE } else { TO_READ })
        }

        fn files_say_who_writes(&self) -> bool {
            true
        }

        fn take_file(&self, file: u32) {
            locked(&self.taken).push(file);
        }

        fn piece_to_give(&self, _pool: &Pool, piece: u64) -> Option<(usize, u64)> {
            (!self.has_any_piece(piece)).then_some((0, 7))
        }

        fn give_piece(&self, piece: u64, _handle: usize, made: u64) -> std::io::Result<u64> {
            if *locked(&self.full) {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            locked(&self.pieces).give(piece, made);
            Ok(1)
        }

        fn has_any_piece(&self, piece: u64) -> bool {
            locked(&self.pieces).made(piece).is_some()
        }

        // It is given pieces, so it does not have the whole pool, as a process has by itself.
        fn holds_piece(&self, _pool: &Pool, piece: u64) -> bool {
            #[cfg(windows)]
            if self.has_any_piece(piece) {
                let looked = locked(&self.looked).take();
                if let Some(happens) = looked {
                    happens(self, piece);
                }
            }
            self.has_any_piece(piece)
        }

        fn given(&self) -> Vec<u64> {
            locked(&self.pieces).all()
        }

        fn piece_named(&self, piece: u64, number: u64) {
            locked(&self.pieces).name(piece, number)
        }

        fn piece_idle(&self, piece: u64, applied: u64) -> bool {
            locked(&self.pieces).idle(piece, applied)
        }

        fn piece_held(&self, piece: u64) {
            locked(&self.pieces).hold(piece)
        }

        fn piece_released(&self, piece: u64) -> bool {
            locked(&self.pieces).release(piece)
        }

        fn piece_kept(&self, piece: u64) {
            locked(&self.pieces).keep(piece)
        }

        #[cfg(windows)]
        fn give_beside(&self, pool: &Pool, piece: u64) -> Option<u64> {
            let given = locked(&self.beside).then(|| {
                pool.with_piece(piece, |_, made| {
                    locked(&self.pieces).give(piece, made);
                    1
                })
            });
            given?
        }

        fn renewed(&self) {
            locked(&self.pieces).renew()
        }

        fn piece_gone(&self, piece: u64, made: u64) -> bool {
            locked(&self.pieces).gone(piece, made)
        }

        fn let_go(&self) -> bool {
            *locked(&self.told) += 1;
            true
        }
    }

    /// A space whose process is given pieces, with its queue, and that process.
    fn space_with_pieces() -> (Space<PieceHost>, Arc<Holder>) {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let mut space = Space::new(pool.clone(), 0, 1, None, Arc::default());
        space.queue = Some(Changes::new(pool, 0, 1));
        let guest = Arc::new(Holder::default());
        space.guest = Some(guest.clone());
        (space, guest)
    }

    #[test]
    fn x_fr2_a_process_is_given_a_file_to_write_only_when_it_writes_to_it() {
        let (mut space, _guest) = space_with_pieces();
        let behind = space.memory.len();
        let mut given = |access| {
            let change = Change::Map {
                guest: 0x40_0000,
                pages: 1,
                at: behind,
                access,
            };
            match space.for_process(change) {
                Ok(Some(Change::MapFile { file, .. })) => file,
                _ => panic!("the page is the file's"),
            }
        };
        assert_eq!(given(Access::READ), TO_READ);
        assert_eq!(given(Access::READ_EXECUTE), TO_READ);
        assert_eq!(given(Access::READ_WRITE), TO_WRITE);
        assert_eq!(given(Access::READ), TO_READ);
        assert_eq!(space.files.len(), 2);
    }

    #[test]
    fn x_fr2_a_forgotten_file_is_taken_back_however_it_was_given() {
        let guests: &'static _ = Box::leak(Box::new(Guests::with_host(PieceHost)));
        guests.begin(&Arc::new(Pool::create(4 * VIEW).unwrap()));
        let guest = Arc::new(Holder::default());
        {
            let space = guests.space(guests.open(0, 1).unwrap()).unwrap();
            let mut space = locked(&space);
            space.files = [((FILE, false), TO_READ), ((FILE, true), TO_WRITE)].into();
            space.guest = Some(guest.clone());
        }
        *locked(&guest.applies) = true;
        guests.forget_file(FILE);
        assert_eq!(*locked(&guest.taken), [TO_READ, TO_WRITE]);
    }

    /// Where a page is in a [`Mover`] when it is at no guest address.
    const SHELF: u64 = 1 << 40;

    /// A host whose processes have a page of their own at the guest's address, or on a shelf.
    struct MoveHost;

    /// Such a process: what each of its addresses shows, one byte for a page.
    #[derive(Default)]
    struct Mover {
        queue: OnceLock<Changes>,
        shows: Mutex<BTreeMap<u64, u8>>,
        /// The pages that are between two addresses, with what is in them.
        between: Mutex<BTreeMap<u64, u8>>,
        /// How often it was asked to apply its changes.
        asked: AtomicU64,
        /// How often it was told that changes come soon.
        soon: AtomicU64,
        /// What happens after a look at the shelf, before the one at the guest's address.
        meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        /// How often it was asked for many pages at once, when it does that.
        runs: Option<AtomicU64>,
    }

    impl Mover {
        /// The address of the page at `at`, whose guest address is `guest`.
        fn place(&self, at: u64, guest: u64) -> Option<u64> {
            if locked(&self.shows).contains_key(&(SHELF + at)) {
                return Some(SHELF + at);
            }
            if let Some(meanwhile) = locked(&self.meanwhile).take() {
                meanwhile();
            }
            locked(&self.shows).contains_key(&guest).then_some(guest)
        }
    }

    impl Host for MoveHost {
        type Process = Mover;

        const OWN_UNPLACED: bool = false;
        const OWN_MOVES: bool = true;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<Mover> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    impl Process for Mover {
        fn channel(&self) -> Arc<Channel> {
            unreachable!("no process starts in these tests")
        }

        #[cfg(feature = "settle-dump")]
        fn channels(&self) -> Vec<Arc<Channel>> {
            Vec::new()
        }

        fn thread(&self) -> std::io::Result<Arc<Channel>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn waits_on(&self, _thread: &Arc<Channel>) -> bool {
            false
        }

        fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
            None
        }

        fn makes_next(self: Arc<Self>) {}

        fn none_waits(&self) {}

        /// Only [`Change::MapOwn`] of a page is queued here: `own` is where the page was.
        fn settle(&self) -> bool {
            self.asked.fetch_add(1, Ordering::Relaxed);
            let mut shows = locked(&self.shows);
            for change in self.queue.get().unwrap().take() {
                let Change::MapOwn { guest, at, own, .. } = change else {
                    continue;
                };
                let left = shows.remove(&(SHELF + at));
                let page = locked(&self.between).remove(&at).or(left);
                let page = page.or_else(|| shows.remove(&own)).unwrap_or(0);
                if let Some(was) = shows.insert(guest, page) {
                    // What was there goes onto its place, which is named by its first byte.
                    shows.insert(SHELF + u64::from(was) * PAGE, was);
                }
            }
            true
        }

        fn apply(&self) -> Option<bool> {
            Some(self.settle())
        }

        fn changes_soon(&self) {
            self.soon.fetch_add(1, Ordering::Relaxed);
        }

        fn keep(&self, _held: Box<dyn Send + Sync>) {}

        fn host_id(&self) -> u32 {
            0
        }

        fn end(&self, _why: &str) {}

        fn leave(&self) {}

        fn end_now(&self) {}

        fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
            None
        }

        fn over(&self) {}

        fn stop(&self, _place: u32) {}

        fn give_level(&self, _level: Level) -> std::io::Result<()> {
            Ok(())
        }

        fn own_read(&self, at: u64, guest: u64, into: &mut [u8]) -> std::io::Result<()> {
            let place = self.place(at, guest).ok_or(std::io::ErrorKind::NotFound)?;
            into.fill(locked(&self.shows)[&place]);
            Ok(())
        }

        fn own_write(&self, at: u64, guest: u64, bytes: &[u8]) -> std::io::Result<()> {
            let place = self.place(at, guest).ok_or(std::io::ErrorKind::NotFound)?;
            locked(&self.shows).insert(place, bytes[0]);
            Ok(())
        }

        /// Each page is on its shelf, or at its [`guest_of`] but one further on when it moved.
        fn own_read_run(&self, at: u64, into: &mut [u8]) -> usize {
            let Some(runs) = &self.runs else { return 0 };
            runs.fetch_add(1, Ordering::Relaxed);
            let mut done = 0;
            for (page, into) in (at / PAGE..).zip(into.chunks_mut(PAGE as usize)) {
                let places = [guest_of(page), guest_of(page + 10)];
                let shown = |place| locked(&self.shows).get(&place) == Some(&(page as u8));
                let place = places.into_iter().find(|&place| shown(place));
                let Some(place) = place.or_else(|| self.place(page * PAGE, 0)) else {
                    break;
                };
                into.fill(locked(&self.shows)[&place]);
                done += into.len();
            }
            done
        }

        fn give_file(&self, _file: u32, _write: bool) -> std::io::Result<u32> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    /// Where the guest has page `number` of the tests with a [`Mover`]. The page is at the same
    /// number in the pool, and has that number in it.
    fn guest_of(number: u64) -> u64 {
        0x10_0000 + number * PAGE
    }

    /// Guest processes, of which number 1 has pages 5 and 6 of its own where [`guest_of`] says.
    fn with_mover() -> (Guests<MoveHost>, Arc<Mutex<Space<MoveHost>>>, Arc<Mover>) {
        with_mover_that(None)
    }

    /// As [`with_mover`], with what the process counts in when it is asked for many pages at once.
    fn with_mover_that(
        runs: Option<AtomicU64>,
    ) -> (Guests<MoveHost>, Arc<Mutex<Space<MoveHost>>>, Arc<Mover>) {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let guests = Guests::with_host(MoveHost);
        guests.begin(&pool);
        let mut space = Space::new(pool.clone(), 0, 1, None, Arc::default());
        space.queue = Some(Changes::new(pool.clone(), 0, 1));
        let guest = Arc::new(Mover {
            runs,
            ..Mover::default()
        });
        let _ = guest.queue.set(Changes::new(pool, 0, 1));
        space.guest = Some(guest.clone());
        for number in [5, 6] {
            locked(&guest.shows).insert(guest_of(number), number as u8);
            mapped(&guests, number, guest_of(number));
        }
        let space = Arc::new(Mutex::new(space));
        guests.held().spaces.insert(1, space.clone());
        (guests, space, guest)
    }

    /// The kernel says that space 1 has page `number` of its own at `guest`.
    fn mapped(guests: &Guests<MoveHost>, number: u64, guest: u64) {
        let owners = guests.owners.get().unwrap();
        assert!(owners.ready(number * PAGE));
        owners.set(number * PAGE, Owner::Space { space: 1, guest });
    }

    /// Page `number`, which was at `was`, goes to `guest`.
    fn moved(number: u64, was: u64, guest: u64) -> Change {
        Change::MapOwn {
            guest,
            pages: 1,
            at: number * PAGE,
            own: was,
            access: Access::READ_WRITE,
        }
    }

    fn read_own(guests: &Guests<MoveHost>, number: u64) -> u8 {
        let mut byte = [0xEE];
        // SAFETY: one byte of this function's own.
        assert!(unsafe { guests.own_bytes(number * PAGE, byte.as_mut_ptr(), 1, false) });
        byte[0]
    }

    /// Only a thread that touched a page of another process has its own process changed next: not one
    /// that is in a call, nor one whose own process had the page.
    #[test]
    fn nfr1_a_process_that_gets_anothers_page_is_told_once_the_page_came() {
        let (guests, _, maker) = with_mover();
        let mut space = Space::new(
            guests.memory.get().unwrap().clone(),
            0,
            1,
            None,
            Arc::default(),
        );
        let other = Arc::new(Mover::default());
        space.guest = Some(other.clone());
        (guests.held().spaces).insert(2, Arc::new(Mutex::new(space)));
        let threads = [
            (1, maker.clone(), Owed::Nothing),
            (2, other.clone(), Owed::Nothing),
            (2, other.clone(), Owed::Result),
        ];
        for (thread, (space, guest, owed)) in threads.into_iter().enumerate() {
            let known = Thread {
                guest,
                channel: Arc::new(Channel::create(std::time::Duration::ZERO).unwrap()),
                begins: false,
                place: None,
                host_at: None,
                owed,
                debug: None,
                narrow: None,
                tagged: None,
                telling: None,
                copies: Vec::new(),
                end: None,
                making: None,
                made: Vec::new(),
                renewed: false,
                inside: None,
                door: 0,
                had_way: None,
                first: RefCell::default(),
            };
            let known = Arc::new(Mutex::new(known));
            guests.held().threads.insert(thread as u64, (space, known));
        }
        let told = |thread| {
            mapped(&guests, 5, guest_of(5));
            guests.bring(5 * PAGE, thread);
            // The page is here now, and nobody's process is asked for it again.
            guests.bring(5 * PAGE, thread);
            [&maker, &other].map(|process| process.soon.swap(0, Ordering::Relaxed))
        };
        assert_eq!(told(Some(1)), [0, 1], "a thread that touched the page");
        assert_eq!(told(Some(2)), [0, 0], "a thread in a call");
        assert_eq!(told(Some(0)), [0, 0], "a thread of the process that had it");
        assert_eq!(told(None), [0, 0], "nobody's thread");
    }

    /// The kernel said that page 5 goes where page 6 is, and the process has not done it yet.
    #[test]
    fn fr49_what_is_written_to_a_page_that_moves_does_not_land_in_the_page_before_it() {
        let (guests, space, guest) = with_mover();
        locked(&space).change(moved(5, guest_of(5), guest_of(6)));
        mapped(&guests, 5, guest_of(6));
        let mut byte = [9];
        // SAFETY: one byte of this test's own.
        assert!(unsafe { guests.own_bytes(5 * PAGE, byte.as_mut_ptr(), 1, true) });
        let shows = locked(&guest.shows);
        assert_eq!(shows.get(&guest_of(6)), Some(&9), "the page that moved");
        assert_eq!(shows.get(&(SHELF + 6 * PAGE)), Some(&6), "the page before");
    }

    /// Another thread has the process put page 7 in the place of page 5 while page 5 is read, as
    /// when a parent writes a page that is copied for its child.
    #[test]
    fn fr49_a_page_that_is_copied_for_a_child_is_not_the_one_its_parent_writes_meanwhile() {
        let (guests, space, guest) = with_mover();
        let (its, process) = (space.clone(), guest.clone());
        *locked(&guest.meanwhile) = Some(Box::new(move || {
            // One who has to wait for the space comes after the read.
            if let Ok(mut space) = its.try_lock() {
                locked(&process.between).insert(7 * PAGE, 7);
                space.change(moved(7, 0, guest_of(5)));
                drop(space);
                process.settle();
            }
        }));
        assert_eq!(read_own(&guests, 5), 5);
        assert!(locked(&guest.meanwhile).is_none(), "the look between");
    }

    /// Many pages are asked for at once, and a change for the process comes between two of them: it
    /// waits for one page at most, and each page is read as it is then.
    #[test]
    fn nfr4_a_change_comes_between_two_pages_that_are_read_at_once() {
        let (guests, space, guest) = with_mover();
        let (its, came) = (space.clone(), Arc::new(AtomicU64::new(0)));
        let told = came.clone();
        *locked(&guest.meanwhile) = Some(Box::new(move || {
            told.store(1 + u64::from(its.try_lock().is_ok()), Ordering::SeqCst);
        }));
        let mut bytes = vec![0xEE; 3 * PAGE as usize];
        // SAFETY: the bytes are this test's own.
        let done = unsafe { guests.own_run(5 * PAGE, bytes.as_mut_ptr(), 3 * PAGE, false) };
        assert_eq!(done, 2 * PAGE, "page 7 is not the process's");
        assert_eq!(
            came.load(Ordering::SeqCst),
            1,
            "nothing is queued as a page is read"
        );
        assert!(space.try_lock().is_ok());
        let of = |page: usize| bytes[page * PAGE as usize];
        assert_eq!([of(0), of(1), of(2)], [5, 6, 0xEE]);
    }

    /// A host that knows where the pages are reads many in one step. It is asked once what waits is
    /// applied that moves any of them, and nothing is queued until they are read.
    #[test]
    fn nfr4_pages_that_move_are_read_in_one_step_once_all_are_where_they_go() {
        let (guests, space, _) = with_mover_that(Some(AtomicU64::new(0)));
        let guest = locked(&space).guest.clone().unwrap();
        // Page 6, which is not the first, is on its way elsewhere.
        locked(&space).change(moved(6, guest_of(6), guest_of(16)));
        mapped(&guests, 6, guest_of(16));
        let mut bytes = vec![0xEE; 3 * PAGE as usize];
        // SAFETY: the bytes are this test's own.
        let done = unsafe { guests.own_run(5 * PAGE, bytes.as_mut_ptr(), 3 * PAGE, false) };
        assert_eq!(done, 2 * PAGE, "page 7 is not the process's");
        let of = |page: usize| bytes[page * PAGE as usize];
        assert_eq!([of(0), of(1), of(2)], [5, 6, 0xEE]);
        assert_eq!(guest.runs.as_ref().unwrap().load(Ordering::Relaxed), 1);
        assert_eq!(guest.asked.load(Ordering::Relaxed), 1, "to apply");
        assert!(space.try_lock().is_ok());
    }

    /// Its count of what it applied is in memory it can write.
    #[test]
    fn nfr5_a_process_that_takes_back_what_it_applied_keeps_nobody_waiting() {
        let (guests, space, guest) = with_mover();
        let mut space = locked(&space);
        space.change(moved(5, guest_of(5), guest_of(6)));
        assert!(guest.settle());
        assert!(!space.moves_own(5 * PAGE, guest_of(6), None));
        // The second word of the queue is that count.
        let memory = guests.memory.get().unwrap();
        memory.write(8, &0u64.to_le_bytes()).unwrap();
        assert!(space.moves_own(5 * PAGE, guest_of(6), None));
        assert!(!space.moves_own(5 * PAGE, guest_of(6), Some(1)));
    }

    /// The process is in the middle of moving page 5 off its shelf, whose place shows zeros.
    #[test]
    fn fr49_a_page_that_leaves_the_shelf_does_not_read_as_zeros() {
        let (guests, space, guest) = with_mover();
        locked(&guest.shows).remove(&guest_of(5));
        locked(&guest.shows).insert(SHELF + 5 * PAGE, 0);
        locked(&guest.between).insert(5 * PAGE, 5);
        locked(&space).change(moved(5, 0, guest_of(5)));
        assert_eq!(read_own(&guests, 5), 5);
    }

    /// A process is asked only when what waits is of the page: every call of its guest that
    /// writes to its memory would pay for it otherwise.
    #[test]
    fn fr49_a_process_is_not_asked_to_apply_what_moves_other_pages() {
        let (guests, space, guest) = with_mover();
        locked(&space).change(moved(6, guest_of(6), guest_of(8)));
        assert_eq!(read_own(&guests, 5), 5);
        assert_eq!(guest.asked.load(Ordering::Relaxed), 0);
        mapped(&guests, 6, guest_of(8));
        assert_eq!(read_own(&guests, 6), 6);
        assert_eq!(guest.asked.load(Ordering::Relaxed), 1);
    }

    /// The kernel's code in the compartment queues a change by itself only where it would be behind
    /// every other, and in the queue that the process reads.
    #[test]
    fn x_fr33_the_kernels_code_queues_changes_only_behind_all_that_came_before() {
        let (mut space, guest) = space_with_pieces();
        space.inside = true;
        space.queue = Some(space.new_queue());
        let word = space.memory.address(2 * 8).cast::<AtomicU64>();
        // SAFETY: the third word of the queue, which is in the pool's first page.
        let word = unsafe { &*word };
        let said = || word.load(Ordering::Acquire);
        assert_eq!(said(), 0, "nobody said yet that the process reads it");
        space.change(Change::Unmap { guest: 0, pages: 1 });
        assert_eq!(said(), 1 << 32, "open, and nobody has the lock");
        // One that waits for something keeps the others behind it.
        *locked(&guest.full) = true;
        space.change(pools(VIEW));
        assert_eq!((space.late.len(), said()), (1, 0));
        *locked(&guest.full) = false;
        assert!(space.queue_late());
        assert_eq!(said(), 1 << 32);
        // The process reads the queue of its next program.
        space.passing = true;
        space.change(Change::Unmap { guest: 0, pages: 1 });
        assert_eq!(said(), 0);
    }

    /// Where processes keep their own pages in slots, the kernel's code in the compartment takes those that
    /// are offered to it, and the kernel's process knows then where each page is.
    #[cfg(target_os = "macos")]
    #[test]
    fn x_fr33_the_kernels_code_gives_a_new_page_a_slot_that_was_offered() {
        let (mut space, _guest) = space_with_pieces();
        let places = Arc::new(Mutex::new(Places::new(space.memory.len())));
        space.places = Some(places.clone());
        space.inside = true;
        space.queue = Some(space.new_queue());
        space.change(Change::Unmap { guest: 0, pages: 1 });
        let base = space.memory.address(space.queue_at);
        // SAFETY: the queue's pages are committed, and stay as long as the space.
        let words = unsafe { Changes::offers(base, space.queue_pages) };
        let said = || -> Vec<u64> {
            (words.iter())
                .map(|word| word.load(Ordering::Acquire))
                .collect()
        };
        let slots = words.len() as u64 - 1;
        assert_eq!(
            said(),
            (0..=slots).collect::<Vec<_>>(),
            "all of them, from the first"
        );
        // SAFETY: as above.
        let open = unsafe { &*base.add(16).cast::<AtomicU64>() }.load(Ordering::Acquire) >> 32;
        assert_eq!(open, Opens::Offered as u64);

        // As the kernel's code does under the lock: two pages take the first two. The third is one of them
        // again, which gets nothing.
        for (word, at) in words[1..].iter().zip([3 * PAGE, 9 * PAGE, 3 * PAGE]) {
            word.store(at, Ordering::Release);
        }
        words[0].store(3, Ordering::Release);
        assert_eq!(locked(&places).slot(9 * PAGE), None);
        space.in_turn(|_| ());
        assert_eq!(locked(&places).slot(3 * PAGE), Some(0));
        assert_eq!(locked(&places).slot(9 * PAGE), Some(1));
        let next: Vec<u64> = std::iter::once(0).chain(4..slots + 4).collect();
        assert_eq!(said(), next);
    }

    /// The kernel's page at `at`, mapped somewhere.
    fn pools(at: u64) -> Change {
        Change::Map {
            guest: 0x10000,
            pages: 1,
            at,
            access: Access::READ_WRITE,
        }
    }

    #[test]
    fn fr48_a_piece_the_process_has_no_room_for_yet_waits_with_its_change() {
        let (mut space, guest) = space_with_pieces();
        *locked(&guest.full) = true;
        space.change(pools(VIEW));
        assert_eq!(space.late.len(), 1);
        assert_eq!(space.queue.as_ref().unwrap().written(), 0);
        *locked(&guest.full) = false;
        assert!(space.queue_late());
        // The piece, and what it is for.
        assert_eq!(space.queue.as_ref().unwrap().written(), 2);
        assert!(guest.has_any_piece(VIEW));
    }

    /// A process whose pages of a piece are all gone says so, and is told to let go of the piece
    /// before the next changes, unless one of those it had not applied by then uses it again.
    #[cfg(windows)]
    #[test]
    fn nfr1_a_process_lets_go_of_a_piece_that_it_has_no_page_of() {
        let (mut space, guest) = space_with_pieces();
        let process = Changes::new(space.memory.clone(), 0, 1);
        space.change(pools(VIEW));
        assert_eq!(process.take().len(), 2, "the piece, and the page");
        space.change(Change::Unmap {
            guest: 0x10000,
            pages: 1,
        });
        assert_eq!(process.take().len(), 1);
        assert!(process.tell_idle(VIEW));
        // Queued before the kernel hears of it: the process keeps the piece.
        space.change(pools(VIEW));
        assert!(space.queue_late());
        assert_eq!(process.take(), [pools(VIEW)]);
        assert_eq!(guest.given(), [VIEW]);

        assert!(process.tell_idle(VIEW));
        // Not one of the process's, whatever it says.
        assert!(process.tell_idle(3 * VIEW + 5));
        assert!(space.queue_late());
        assert_eq!(process.take(), [Change::Take { at: VIEW }]);
        assert!(guest.given().is_empty());
        space.change(pools(VIEW));
        let again = process.take();
        assert!(matches!(again[..], [Change::Give { at: VIEW, .. }, _]));
    }

    /// A piece that a thread reads or writes without a page of it mapped stays until it is done.
    #[cfg(windows)]
    #[test]
    fn nfr1_a_piece_a_thread_reads_itself_stays_until_it_is_done() {
        let (mut space, guest) = space_with_pieces();
        let process = Changes::new(space.memory.clone(), 0, 1);
        space.wants(VIEW, false);
        assert!(matches!(
            process.take()[..],
            [Change::Give { at: VIEW, .. }]
        ));
        assert!(process.tell_idle(VIEW));
        assert!(space.queue_late());
        assert!(process.take().is_empty(), "it is read still");
        assert_eq!(guest.given(), [VIEW]);
        space.done_with(VIEW);
        assert_eq!(process.take(), [Change::Take { at: VIEW }]);
        assert!(guest.given().is_empty());
    }

    /// The kernel lets go of a piece while its process goes on with another program: the process
    /// has it still, so it is told in the new program's queue, before anything else there.
    #[test]
    fn nfr1_a_piece_that_went_while_a_process_took_a_new_program_is_let_go_of() {
        let (mut old, guest) = space_with_pieces();
        old.change(pools(VIEW));
        old.passing = true;
        assert!(guest.piece_gone(VIEW, 7));
        old.change(Change::Take { at: VIEW });
        old.change(pools(2 * VIEW));

        let mut next: Space<PieceHost> =
            Space::new(old.memory.clone(), PAGE, 1, None, Arc::default());
        next.change(pools(VIEW));
        old.goes_on_in(&mut next);
        assert!(old.late.is_empty() && old.guest.is_none());
        assert_eq!(
            next.late,
            [Change::Take { at: VIEW }, pools(VIEW)],
            "the old piece goes before the new one comes, and the old program's page is not there"
        );
    }

    /// What the kernel has in its window, the records of its pages among it, is behind the pool.
    #[test]
    fn x_fr33_a_piece_behind_the_pool_is_given_as_one_of_the_pool_is() {
        let (mut space, guest) = space_with_pieces();
        for piece in [VIEW, 3 * VIEW, 9 * VIEW] {
            space.wants(piece, false);
            assert!(guest.has_any_piece(piece), "{piece:#x}");
        }
        assert_eq!(space.queue.as_ref().unwrap().written(), 3);
        // It is kept, whatever the process says of it.
        assert!(!guest.piece_idle(9 * VIEW, 3));
    }

    #[test]
    #[cfg(windows)]
    fn x_fr33_a_thread_that_asks_again_for_a_piece_it_was_given_is_refused_and_counted() {
        let guests = Guests::with_host(PieceHost);
        let (space, _) = space_with_pieces();
        let _ = guests.memory.set(space.memory.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let mut given = BTreeMap::new();
        let mut asks = |from| guests.gives_piece(1, from, &mut given, || true);
        assert!(asks(0));
        assert!(!asks(VIEW), "nothing is there");
        assert_eq!(guests.pieces_not_found(), 0);
        assert!(!asks(0));
        assert_eq!(guests.pieces_not_found(), 1);
        // Its code left the compartment since, and the process has the piece.
        assert!(guests.gives_piece(1, 0, &mut BTreeMap::new(), || true));
    }

    /// The kernel gives a part of the piece back between the thread's asking and its answer, so the piece has
    /// another number then and is out of the process. The thread goes on in its compartment all the same.
    #[test]
    #[cfg(windows)]
    fn x_fr33_a_thread_whose_piece_went_before_it_was_answered_is_given_the_next_one() {
        let guests = Guests::with_host(PieceHost);
        let (space, guest) = space_with_pieces();
        let pool = space.memory.clone();
        pool.commit(VIEW, VIEW).unwrap();
        let _ = guests.memory.set(pool.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let first = pool.piece(VIEW).unwrap().1;
        let again = pool.clone();
        *locked(&guest.looked) = Some(Box::new(move |guest, piece| {
            again.give_back(piece, VIEW).unwrap();
            again.commit(piece, VIEW).unwrap();
            assert!(guest.piece_gone(piece, 7));
        }));
        assert!(guests.gives_piece(1, VIEW, &mut BTreeMap::new(), || true));
        assert_ne!(pool.piece(VIEW).unwrap().1, first, "it was the same piece");
        assert!(guest.has_any_piece(VIEW));
        assert_eq!(guests.pieces_not_found(), 0);
    }

    /// One that went for good is not made again for a thread that reached for it.
    #[test]
    #[cfg(windows)]
    fn x_fr33_a_thread_whose_piece_went_for_good_goes_on_outside() {
        let guests = Guests::with_host(PieceHost);
        let (space, guest) = space_with_pieces();
        let pool = space.memory.clone();
        pool.commit(VIEW, VIEW).unwrap();
        let _ = guests.memory.set(pool.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let gone = pool.clone();
        *locked(&guest.looked) = Some(Box::new(move |guest, piece| {
            gone.give_back(piece, VIEW).unwrap();
            assert!(guest.piece_gone(piece, 7));
        }));
        assert!(!guests.gives_piece(1, VIEW, &mut BTreeMap::new(), || true));
        assert_eq!(pool.piece(VIEW), None);
        assert_eq!(guests.pieces_not_found(), 0);
    }

    /// Once its last program is gone the process says of every piece that it has no page of it.
    #[test]
    #[cfg(windows)]
    fn x_fr33_what_the_kernels_code_was_given_stays_when_the_process_takes_a_new_program() {
        let guests = Guests::with_host(PieceHost);
        let (mut space, guest) = space_with_pieces();
        space.memory.commit(VIEW, VIEW).unwrap();
        space.change(pools(2 * VIEW));
        let _ = guests.memory.set(space.memory.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        assert!(guests.gives_piece(1, VIEW, &mut BTreeMap::new(), || true));
        guest.renewed();
        assert!(!guest.piece_idle(VIEW, 0));
        assert!(
            guest.piece_idle(2 * VIEW, 0),
            "only the last program had it"
        );
        assert_eq!(guest.given(), [VIEW]);
    }

    /// A thread reaches for one piece, and its process has those beside it with it. Nothing is made for
    /// that, and what is far away is not given.
    #[test]
    #[cfg(windows)]
    fn x_fr33_the_pieces_there_are_beside_one_that_is_asked_for_come_with_it() {
        let guests = Guests::with_host(PieceHost);
        let pool = Arc::new(Pool::create(16 * VIEW).unwrap());
        for piece in [0, 1, 3, 9] {
            pool.commit(piece * VIEW, VIEW).unwrap();
        }
        let mut space = Space::new(pool.clone(), 0, 1, None, Arc::default());
        space.queue = Some(Changes::new(pool.clone(), 0, 1));
        let guest = Arc::new(Holder::default());
        *locked(&guest.beside) = true;
        space.guest = Some(guest.clone());
        let _ = guests.memory.set(pool.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        assert!(guests.gives_piece(1, VIEW, &mut BTreeMap::new(), || true));
        assert_eq!(guest.given(), [0, VIEW, 3 * VIEW]);
        assert_eq!(pool.piece(2 * VIEW), None, "none was made");
        // The one that is waited for is first, and what is there of it is taken up at once. The others may
        // never be used.
        let gives = |at| Change::Give {
            at,
            handle: 1,
            stays: true,
            there: if at == VIEW { THERE } else { 0 },
        };
        let queued = Changes::new(pool, 0, 1).take();
        assert_eq!(queued, [gives(VIEW), gives(0), gives(3 * VIEW)]);
        // They stay, also with another program.
        guest.renewed();
        assert!(!guest.piece_idle(3 * VIEW, 0));
    }

    #[test]
    fn nfr1_a_process_that_waits_is_told_at_once_of_a_piece_that_went() {
        let guests = Guests::with_host(PieceHost);
        let (mut one, has) = space_with_pieces();
        one.change(pools(VIEW));
        let (other, has_none) = space_with_pieces();
        for (number, space) in [(1, one), (2, other)] {
            (guests.held().spaces).insert(number, Arc::new(Mutex::new(space)));
        }
        guests.pieces_gone(&[(2 * VIEW, 7), (VIEW, 6)]);
        assert_eq!(*locked(&has.told), 0, "it has none of those");
        guests.pieces_gone(&[(VIEW, 7), (2 * VIEW, 7)]);
        assert_eq!((*locked(&has.told), *locked(&has_none.told)), (1, 0));
        assert!(!has.has_any_piece(VIEW));
        let one = guests.space(1).unwrap();
        let written = locked(&one).queue.as_ref().unwrap().written();
        assert_eq!(written, 3, "the piece, the page, and that the piece goes");
    }

    #[test]
    fn x_nfr2_a_process_a_piece_is_taken_out_of_sleeps_on_and_is_waited_for_only_if_it_lacked_it() {
        let guests = Guests::with_host(PieceHost);
        let (mut one, has) = space_with_pieces();
        for piece in [VIEW, 2 * VIEW] {
            one.change(pools(piece));
        }
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(one)));
        let written = || {
            let one = guests.space(1).unwrap();
            let one = locked(&one);
            one.queue.as_ref().unwrap().written()
        };
        let before = written();
        *locked(&has.shut) = Some(true);
        guests.pieces_gone(&[(VIEW, 7)]);
        assert_eq!((*locked(&has.told), *locked(&has.asked)), (0, 0));
        assert_eq!(written(), before + 1, "it hears of it when it runs again");
        *locked(&has.shut) = Some(false);
        guests.pieces_gone(&[(2 * VIEW, 7)]);
        assert_eq!((*locked(&has.told), *locked(&has.asked)), (0, 1));
    }

    /// The kernel is done with a process that had yet to let go of pieces, and to apply what else was queued. The
    /// pieces that went are nobody's any more. What stays the kernel's is somebody else's next: whoever has that go
    /// on waits until the process has ended, as a thread of it may still be at it.
    #[test]
    fn x_nfr2_who_uses_the_memory_again_waits_until_a_process_that_is_over_has_ended() {
        let guests = Guests::with_host(PieceHost);
        let (mut one, has) = space_with_pieces();
        let behind = one.memory.len();
        one.change(pools(VIEW));
        locked(&has.pieces).give(behind, 7);
        let _ = guests.memory.set(one.memory.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(one)));
        *locked(&has.shut) = Some(false);
        *locked(&has.ends) = true;
        guests.pieces_gone(&[(VIEW, 7)]);
        assert_eq!(*locked(&has.asked), 1);
        assert!(locked(&has.kept).is_empty(), "it was waited for");
        let waits = |job: &(dyn Fn() + Sync)| {
            let done = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    job();
                    done.store(true, Ordering::SeqCst);
                });
                while locked(&has.kept).is_empty() {
                    assert!(!done.load(Ordering::SeqCst), "nobody waited for its end");
                    std::thread::yield_now();
                }
                assert!(!done.load(Ordering::SeqCst), "it has not ended yet");
                // It has now.
                drop(std::mem::take(&mut *locked(&has.kept)));
            });
        };
        waits(&|| assert!(!guests.applied(1)));
        waits(&|| guests.pieces_gone(&[(behind, 7)]));
    }

    /// A process applies what is queued at any time. Told before the piece is out of it, it would take the
    /// view away while the kernel's process does, and one of the two would find half of that done.
    #[test]
    fn x_fr33_a_process_hears_of_a_piece_that_went_only_once_it_is_out_of_it() {
        let guests = Guests::with_host(PieceHost);
        let (mut one, has) = space_with_pieces();
        one.change(pools(VIEW));
        let pool = one.memory.clone();
        let reads = Changes::new(pool.clone(), 0, 1);
        reads.take();
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(one)));
        *locked(&has.shut) = Some(true);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hears = heard.clone();
        let applies = Changes::new(pool, 0, 1);
        *locked(&has.shuts) = Some(Box::new(move || locked(&hears).push(applies.take())));
        guests.pieces_gone(&[(VIEW, 7)]);
        assert_eq!(*locked(&heard), [vec![]], "it was told before");
        assert_eq!(reads.take(), [Change::Take { at: VIEW }]);
    }

    /// The kernel uses the queue's pages for something else once a space is closed. Somebody may
    /// still have the space then: the one who tells every process of a piece that went.
    #[test]
    fn fr48_a_closed_space_has_no_queue_and_no_process_whoever_still_holds_it() {
        let guests = Guests::with_host(PieceHost);
        let (mut space, guest) = space_with_pieces();
        let pool = space.memory.clone();
        space.change(pools(VIEW));
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let held = guests.space(1).unwrap();
        guests.close(1, false);
        assert_eq!(*locked(&guest.over), 1, "the process ends with its space");

        let others = [0x5A; PAGE as usize];
        pool.write(0, &others).unwrap();
        locked(&held).change(Change::Take { at: VIEW });
        assert!(!follow(&held, true, |_| true, |_| true));
        let mut now = [0; PAGE as usize];
        pool.read(0, &mut now).unwrap();
        assert!(now == others, "the pages are not the queue's any more");
        assert_eq!(*locked(&guest.over), 1);
    }

    /// The kernel used the pages before, and hands them out for a process alone.
    #[test]
    fn nfr1_new_pages_of_a_process_hold_nothing_in_the_kernels_memory() {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, 3 * VIEW).unwrap();
        pool.write(0, &vec![0xEE; 3 * VIEW as usize]).unwrap();
        let guests = Guests::with_host(PieceHost);
        guests.begin(&pool);
        let (space, _) = space_with_pieces();
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let owners = guests.owners.get().unwrap();
        // More than a piece, and then one page among others in use.
        for (first, pages) in [(VIEW - PAGE, VIEW / PAGE + 2), (2 * VIEW + 4 * PAGE, 1)] {
            for at in (0..pages).map(|page| first + page * PAGE) {
                assert!(owners.ready(at));
                owners.set(at, Owner::New);
            }
            let (runs, _) = guests.placed(1, 0x10_0000, pages, first);
            assert_eq!(runs, [(first, pages, true)]);
            pool.shut(first, pages * PAGE, false).unwrap();
            let mut there = vec![1; (pages * PAGE) as usize];
            pool.read(first, &mut there).unwrap();
            assert!(there.iter().all(|&byte| byte == 0), "held a second time");
        }
        #[cfg(windows)]
        assert_eq!(pool.committed(), 3 * VIEW, "the pieces stay");
        for at in [
            VIEW - 2 * PAGE,
            2 * VIEW + PAGE,
            2 * VIEW + 3 * PAGE,
            2 * VIEW + 5 * PAGE,
        ] {
            let mut byte = [0];
            pool.read(at, &mut byte).unwrap();
            assert_eq!(byte, [0xEE], "a page beside them is as it was");
        }
    }

    /// A piece goes when each page that the kernel names is a process's own, and stays when the
    /// kernel's memory has one of them.
    #[test]
    fn nfr1_a_piece_goes_when_none_of_its_pages_is_in_the_kernels_memory() {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, 2 * VIEW).unwrap();
        pool.write(VIEW, &vec![0xEE; VIEW as usize]).unwrap();
        let guests = Guests::with_host(PieceHost);
        guests.begin(&pool);
        let owners = guests.owners.get().unwrap();
        assert!(owners.ready(VIEW));
        let mut closed = 0;
        let mut goes = |away| {
            let mut pieces = [[VIEW, away]];
            let went = guests.pieces_away(&mut pieces, &mut |at| {
                assert_eq!(at, VIEW);
                closed += 1;
                Some(Vec::new())
            });
            assert_eq!(pieces, [[VIEW, if went == 0 { away } else { 0 }]]);
            went == 1
        };
        owners.set(VIEW, Owner::New);
        let own = Owner::Space {
            space: 1,
            guest: 0x10_0000,
        };
        owners.set(VIEW + 3 * PAGE, own);
        assert!(goes(0b1001));
        assert!(!goes(0b1011), "the second page is the kernel's");
        owners.double(VIEW + 3 * PAGE);
        assert!(!goes(0b1001), "the process has the kernel's page too");
        assert_eq!(closed, 1);

        // A page that is brought after its piece went finds memory there.
        pool.discard(VIEW, VIEW).unwrap();
        guests.bring(VIEW, None);
        assert_eq!(owners.of(VIEW), Owner::Kernel);
        let mut page = [1; PAGE as usize];
        pool.read(VIEW, &mut page).unwrap();
        assert_eq!(page, [0; PAGE as usize]);
    }

    /// A page goes from one process to the next, and the kernel writes there in between or does
    /// not. What the host is asked to let go of shows in what is written behind the kernel's back.
    #[test]
    fn nfr4_a_page_that_holds_nothing_is_let_go_of_once() {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, 3 * VIEW).unwrap();
        let guests = Guests::with_host(PieceHost);
        guests.begin(&pool);
        let (space, _) = space_with_pieces();
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let owners = guests.owners.get().unwrap();
        let at = VIEW;
        let write = || pool.write(at, &[0xEE; PAGE as usize]).unwrap();
        let holds = || {
            let mut byte = [0];
            pool.read(at, &mut byte).unwrap();
            byte == [0xEE]
        };
        // The kernel hands the page out as zeros, a process has it, and it is free again.
        let has = || {
            owners.set(at, Owner::New);
            guests.placed(1, 0x10_0000, 1, at);
            pool.shut(at, PAGE, false).unwrap();
            let held = holds();
            guests.drop_pages(at, 1);
            held
        };
        assert!(owners.ready(at));
        write();
        assert!(!has(), "nobody knew what it held");
        write();
        assert!(has(), "the host was asked for a page that held nothing");
        owners.written(at);
        assert!(
            !has(),
            "what the kernel wrote is held beside the process's page"
        );

        // The kernel fills one with the zeros itself, and it is the kernel's then.
        write();
        owners.set(at, Owner::New);
        guests.bring_pages(owners, &[at], None);
        assert_eq!(owners.of(at), Owner::Kernel);
        assert!(!holds(), "a page of zeros holds other bytes");
        write();
        assert!(!has(), "what was written after the zeros is held");
    }

    /// Pages that the kernel's code in a process gave it leave nothing in the kernel's memory once it
    /// says so. One that is the kernel's again by then, has other bytes or is at two addresses keeps
    /// what it holds.
    #[test]
    fn x_fr33_what_a_new_page_held_before_goes_unless_the_page_is_somebodys_again() {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, 3 * VIEW).unwrap();
        pool.write(VIEW, &vec![0xEE; VIEW as usize]).unwrap();
        let guests = Guests::with_host(PieceHost);
        guests.begin(&pool);
        let owners = guests.owners.get().unwrap();
        assert!(owners.ready(VIEW));
        let page = |number: u64| VIEW + number * PAGE;
        let own = |guest| Owner::Space { space: 1, guest };
        for number in [0, 1, 4, 5] {
            owners.set(page(number), own(0x10_0000 + number * PAGE));
        }
        owners.double(page(5));
        owners.set(page(6), Owner::New);
        owners.set(page(7), Owner::Lost);
        let said = [4, 0, 1, 1, 2, 5, 6, 7].map(page);
        guests.left_behind(&said);
        guests.left_behind(&[u64::MAX - PAGE + 1, page(0) + 1]);
        guests.left_behind(&[]);
        let holds: Vec<u8> = (0..8)
            .map(|number| {
                let mut byte = [0];
                pool.read(page(number), &mut byte).unwrap();
                byte[0]
            })
            .collect();
        assert_eq!(holds, [0, 0, 0xEE, 0xEE, 0, 0xEE, 0xEE, 0xEE]);
        assert!(guests.moves.none(), "nothing is claimed any more");
    }

    /// The kernel's code in a process reaches the piece until it is taken out of it, and would find
    /// there what the memory was before.
    #[test]
    fn x_fr33_no_page_comes_back_to_a_piece_that_went_before_every_process_let_go_of_it() {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, 2 * VIEW).unwrap();
        let guests = Arc::new(Guests::with_host(PieceHost));
        guests.begin(&pool);
        let owners = guests.owners.get().unwrap();
        assert!(owners.ready(VIEW));
        owners.set(VIEW, Owner::New);
        let brought = Arc::new(AtomicBool::new(false));
        let brings = Arc::new(Mutex::new(None));
        let waited = Arc::new(Mutex::new(Vec::new()));
        let holders = [1, 2].map(|number| {
            let (mut space, holder) = space_with_pieces();
            space.change(pools(VIEW));
            *locked(&holder.shut) = Some(true);
            let (of, brought) = (guests.clone(), brought.clone());
            let (brings, waited) = (brings.clone(), waited.clone());
            *locked(&holder.shuts) = Some(Box::new(move || {
                locked(&brings).get_or_insert_with(|| {
                    let (of, brought) = (of.clone(), brought.clone());
                    std::thread::spawn(move || {
                        of.bring(VIEW, None);
                        of.moves.says(&brought);
                    })
                });
                locked(&waited).push(of.moves.waits_unless(&brought));
            }));
            (guests.held().spaces).insert(number, Arc::new(Mutex::new(space)));
            holder
        });
        let mut pieces = [[VIEW, 1]];
        let went = guests.pieces_away(&mut pieces, &mut |at| {
            pool.discard(at, VIEW).unwrap();
            Some(vec![(at, 7)])
        });
        assert_eq!((went, pieces), (1, [[VIEW, 0]]));
        assert_eq!(*locked(&waited), [true, true], "the page was there before");
        locked(&brings).take().unwrap().join().unwrap();
        assert_eq!(owners.of(VIEW), Owner::Kernel);
        for holder in holders {
            assert!(!holder.has_any_piece(VIEW));
            // It holds the guests, which hold it.
            *locked(&holder.shuts) = None;
        }
    }

    #[test]
    fn nfr4_a_task_that_waited_for_work_done_aside_is_woken_once() {
        let guests = Guests::with_host(PieceHost);
        let rung = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let rings = rung.clone();
        guests.on_wake(Box::new(move || {
            rings.fetch_add(1, Ordering::SeqCst);
        }));
        guests.wakes(7);
        let mut tasks = [0; 4];
        assert_eq!((guests.woken(&mut tasks), tasks[0]), (1, 7));
        assert_eq!(rung.load(Ordering::SeqCst), 1);
        assert_eq!(guests.woken(&mut tasks), 0);
    }

    #[test]
    fn nfr1_a_process_that_waits_is_told_of_its_own_pages_freed_meanwhile() {
        let guests = Guests::with_host(PieceHost);
        let (mut space, guest) = space_with_pieces();
        space.change(Change::Drop {
            pages: 1,
            at: 2 * VIEW,
            own: 2 * VIEW,
        });
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        // No piece went: none of the pool is behind a page of a process's own.
        guests.pieces_gone(&[]);
        assert_eq!(*locked(&guest.told), 1);
        let space = guests.space(1).unwrap();
        locked(&space).queue.as_ref().unwrap().take();
        guests.pieces_gone(&[]);
        assert_eq!(*locked(&guest.told), 1, "it has applied it");
    }

    /// A space with its queue, on a host whose processes keep their own pages in slots.
    fn slotted_space() -> Space<NoHost> {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let places = Arc::new(Mutex::new(Places::new(pool.len())));
        let mut space = Space::new(pool.clone(), 0, 1, Some(places), Arc::default());
        space.queue = Some(Changes::new(pool, 0, 1));
        space
    }

    fn own(guest: u64, pages: u64, at: u64) -> Change {
        Change::MapOwn {
            guest,
            pages,
            at,
            own: at,
            access: Access::READ_WRITE,
        }
    }

    /// A host that keeps what a process was to begin with, and starts none.
    #[derive(Default)]
    struct AskedToStart(Mutex<Vec<Begins>>);

    impl Host for AskedToStart {
        type Process = NoProcess;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<NoProcess> {
            locked(&self.0).push(begins);
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    #[test]
    fn fr49_a_forked_process_begins_with_the_barriers_its_maker_registered() {
        let guests = Guests::with_host(AskedToStart::default());
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        assert!(guests.memory.set(pool).is_ok());
        let maker = guests.open(0, 1).unwrap();
        let forked = guests.open(PAGE, 1).unwrap();
        guests.register_barriers(forked, 1 << 4);
        for space in [maker, forked] {
            assert_eq!(guests.thread_open(space), None);
        }
        let begins = locked(&guests.host.0);
        assert_eq!((begins[0].barriers, begins[1].barriers), (0, 1 << 4));
    }

    /// The switches of an app hold for every process it has, and a thread is asked by the process it is
    /// in. Without switches nothing is refused.
    #[test]
    fn x_fr34_a_process_has_no_socket_of_the_hosts_when_its_app_may_not_use_the_network() {
        let allowed = Arc::new(Allowed::new());
        let guests = Guests::with_host(AskedToStart::default()).with_allowed(allowed.clone());
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        assert!(guests.memory.set(pool).is_ok());
        let mut network = dsx_base::allowed::Grants::default();
        network.set(Use::Network, true);
        let kind = spaces::SocketKind {
            ipv6: false,
            datagrams: false,
            echoes: false,
        };
        let refused = std::io::ErrorKind::PermissionDenied;
        for (at, (grants, may)) in [(network, true), (Default::default(), false)]
            .into_iter()
            .enumerate()
        {
            let at = at as u64 * 3 * PAGE;
            let app = guests.open(at, 1).unwrap();
            allowed.begins(app, grants);
            let child = guests.open(at + PAGE, 1).unwrap();
            guests.begins(child, app, None);
            let again = guests.open(at + 2 * PAGE, 1).unwrap();
            guests.pass(child, again, 0);
            for space in [app, child, again] {
                let known = Thread {
                    guest: Arc::new(NoProcess::default()),
                    channel: Arc::new(Channel::create(Channel::SPIN).unwrap()),
                    begins: false,
                    place: Some(0),
                    host_at: None,
                    owed: Owed::Nothing,
                    debug: None,
                    making: None,
                    made: Vec::new(),
                    renewed: false,
                    inside: None,
                    end: None,
                    door: 0,
                    had_way: None,
                    first: RefCell::default(),
                    narrow: None,
                    tagged: None,
                    telling: None,
                    copies: Vec::new(),
                };
                let thread = guests.held().add(space, Arc::new(Mutex::new(known)));
                let answers = [
                    guests.socket(thread, kind).unwrap_err().kind(),
                    guests.names(thread, true).map(drop).unwrap_err().kind(),
                    guests.proxy(thread).map(drop).unwrap_err().kind(),
                    guests.sockets(thread, kind).map(drop).unwrap_err().kind(),
                ];
                // What is allowed is asked of the process, which has made nothing here.
                assert_eq!(answers.contains(&refused), !may, "{answers:?}");
                let asked = guests
                    .make_several(thread, kind, 1)
                    .map_err(|why| why.kind());
                assert_eq!(asked == Err(refused), !may);
            }
            guests.close(again, false);
            assert!(allowed.check(again, Use::Network).is_err());
        }
    }

    /// A host that says what it was asked for and starts nothing that lives.
    #[derive(Default)]
    struct MadeAhead {
        /// Those it made ahead that are there now.
        there: Arc<AtomicU64>,
        /// Where the queue of each is that was given to a process.
        begun: Arc<Mutex<Vec<u64>>>,
        started: Mutex<Vec<u64>>,
    }

    impl Host for MadeAhead {
        type Process = NoProcess;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            queue_at: u64,
            _queue_pages: u64,
            _begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<NoProcess> {
            locked(&self.started).push(queue_at);
            Err(std::io::ErrorKind::Unsupported.into())
        }

        const MAKES_AHEAD: bool = true;

        fn ahead(
            &self,
            _pool: &Arc<Pool>,
            _program: Option<Arc<crate::named::Running>>,
        ) -> std::io::Result<Ready<NoProcess>> {
            struct There(Arc<AtomicU64>);
            impl Drop for There {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            self.there.fetch_add(1, Ordering::SeqCst);
            let (it, begun) = (There(self.there.clone()), self.begun.clone());
            Ok(Box::new(move |queue_at, _, _| {
                locked(&begun).push(queue_at);
                drop(it);
                // It ended while it waited.
                Err(std::io::ErrorKind::BrokenPipe.into())
            }))
        }
    }

    #[test]
    fn x_fr23_a_process_made_ahead_that_ended_is_replaced_by_one_made_on_request() {
        let guests = Guests::with_host(MadeAhead::default());
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        assert!(guests.memory.set(pool).is_ok());
        let maker = guests.open(0, 1).unwrap();
        for child in 1..=4u64 {
            let space = guests.open(child * PAGE, 1).unwrap();
            guests.begins(space, maker, None);
            assert_eq!(guests.thread_open(space), None);
            // Each was made for it, was given its own queue, and failed: it is asked for as ever.
            let queues: Vec<_> = (1..=child).map(|child| child * PAGE).collect();
            assert_eq!(*locked(&guests.host.begun), queues);
            assert_eq!(*locked(&guests.host.started), queues);
            guests.close(space, false);
        }
        let counts = guests.made_ahead();
        assert_eq!((counts.made, counts.used, counts.begun), (3, 2, 2));
        // At rest none is left.
        guests.rests();
        while guests.host.there.load(Ordering::SeqCst) != 0 {
            std::thread::yield_now();
        }
        assert_eq!(guests.made_ahead().wrong, 1);
        // One that nobody announced is made as it is asked for, and so with this turned off.
        let space = guests.open(8 * PAGE, 1).unwrap();
        assert_eq!(guests.thread_open(space), None);
        assert_eq!(locked(&guests.host.begun).len(), 4);
        let guests = Guests::with_host(MadeAhead::default()).with_ahead(Mode::Off);
        assert!(!guests.begins(2, 1, None));
        guests.opens(Some("app"));
        assert_eq!(guests.made_ahead(), Counts::default());
    }

    #[test]
    fn x_fr23_a_host_that_starts_processes_fast_makes_none_ahead() {
        let guests = Guests::with_host(AskedToStart::default());
        for space in 2..8 {
            assert!(!guests.begins(space, 1, None));
        }
        guests.opens(None);
        assert_eq!(guests.made_ahead(), Counts::default());
    }

    /// What a driver of the host's may hold is by page: whoever had the page last, its memory
    /// leaves the pool before the kernel has it back. Pages of programs that have no such driver
    /// keep their memory, as before.
    #[cfg(target_os = "linux")]
    #[test]
    fn lfr8_a_page_a_driver_may_hold_leaves_the_pool_as_it_is_free() {
        let guests = Guests::with_host(NoHost);
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        guests.begin(&pool);
        let (with, without) = (guests.open(0, 1).unwrap(), guests.open(PAGE, 1).unwrap());
        for page in 0..12 {
            pool.write(page * PAGE, &[7; PAGE as usize]).unwrap();
        }
        let map = |space, page: u64| {
            guests.map(
                space,
                0x10000 + page * PAGE,
                1,
                page * PAGE,
                Access::READ_WRITE,
            );
        };
        map(with, 4);
        map(with, 5);
        map(without, 5);
        map(with, 6);
        // Two pages it has already, one of them another program's too.
        guests.device_holds(with, 4 * PAGE, 2);
        // One it is given after, and one that only the other program is given.
        map(with, 8);
        map(without, 9);
        guests.device_holds(with, 0, 0);
        guests.drop_pages(0, 12);
        let left: Vec<u64> = (0..12)
            .filter(|page| {
                let mut bytes = [0; PAGE as usize];
                pool.read(page * PAGE, &mut bytes).unwrap();
                bytes == [7; PAGE as usize]
            })
            .collect();
        // Page 0 is the queue of the program's changes, which its process has too.
        assert_eq!(left, [1, 2, 3, 6, 7, 9, 10, 11]);
        // The next program's use of the same pages costs it nothing.
        pool.write(4 * PAGE, &[8; PAGE as usize]).unwrap();
        map(without, 4);
        guests.drop_pages(4 * PAGE, 1);
        let mut bytes = [0; PAGE as usize];
        pool.read(4 * PAGE, &mut bytes).unwrap();
        assert_eq!(bytes, [8; PAGE as usize]);
    }

    /// The mark of a held page brings the part of the table it is in, wherever the page is, and the
    /// part goes again once its pages are free. Where the host has no memory for one, the pages of
    /// the whole part leave the pool as they are free.
    #[cfg(target_os = "linux")]
    #[test]
    fn lfr8_a_held_page_is_noted_where_the_table_was_not_there_yet() {
        let guests = Guests::with_host(NoHost);
        let part = Owners::part();
        let pool = Arc::new(Pool::create(4 * part).unwrap());
        guests.begin(&pool);
        let owners = guests.owners.get().unwrap();
        let with = guests.open(0, 1).unwrap();
        let (had, given, unnoted) = (part, 2 * part, 3 * part);
        let write = |at| pool.write(at, &[7; PAGE as usize]).unwrap();
        let stays = |at| {
            let mut bytes = [0; PAGE as usize];
            pool.read(at, &mut bytes).unwrap();
            bytes == [7; PAGE as usize]
        };
        let map = |at| guests.map(with, 0x1000_0000 + at, 1, at, Access::READ_WRITE);
        for at in [had, given, unnoted] {
            write(at);
            write(at + PAGE);
        }
        map(had);
        assert_eq!(
            owners.held_bytes(),
            0,
            "nothing to say of the kernel's pages"
        );
        guests.device_holds(with, had, 1);
        // The other part is that of the queue of the program's changes.
        let one = owners.held_bytes() / 2;
        assert_eq!(one * PAGE / 16, part);
        map(given);
        assert_eq!(owners.held_bytes(), 3 * one);
        assert!(owners.hold_part(unnoted));

        for at in [had, given, unnoted] {
            guests.drop_pages(at, 2);
            assert!(!stays(at), "the driver holds what the next program gets");
        }
        assert!(stays(had + PAGE) && stays(given + PAGE));
        assert!(!stays(unnoted + PAGE), "nobody knows that it is not held");

        // They are free, and their parts go with what was said of them.
        for at in [had, given] {
            assert_eq!(owners.leave(at, part), 1);
            owners.free_pieces(&owners.let_go(at, part));
        }
        assert_eq!(owners.held_bytes(), one);
        for at in [had, given] {
            write(at);
            guests.drop_pages(at, 1);
            assert!(stays(at), "held by nobody any more");
        }
    }

    #[test]
    fn fr48_pages_move_while_a_host_process_starts() {
        let guests: &'static Guests<ProbeHost> =
            Box::leak(Box::new(Guests::with_host(ProbeHost(Mutex::new(None)))));
        assert!(PROBED.set(guests).is_ok());
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        guests.begin(&pool);
        let space = guests.open(0, 1).unwrap();
        // A page the kernel put in the space's memory before its process started.
        locked(&guests.space(space).unwrap()).early.push((0, PAGE));
        assert_eq!(guests.thread_open(space), None);
        assert_eq!(
            *locked(&guests.host.0),
            Some(true),
            "nothing that moves pages waits for the host to make a process"
        );
    }

    #[test]
    fn fr48_own_pages_far_apart_in_the_pool_lie_side_by_side_in_the_process() {
        let mut space = slotted_space();
        space.change(own(0x10000, 1, 5 * PAGE));
        space.change(own(0x20000, 2, 40 * PAGE));
        space.change(Change::Drop {
            pages: 1,
            at: 5 * PAGE,
            own: 5 * PAGE,
        });
        // The slot let go of is not free before the process applied the change that let go.
        space.change(own(0x30000, 1, 9 * PAGE));
        let queue = space.queue.as_ref().unwrap();
        let sent = queue.take();
        assert_eq!(
            sent,
            [
                Change::MapOwn {
                    guest: 0x10000,
                    pages: 1,
                    at: 5 * PAGE,
                    own: 0,
                    access: Access::READ_WRITE,
                },
                Change::MapOwn {
                    guest: 0x20000,
                    pages: 2,
                    at: 40 * PAGE,
                    own: PAGE,
                    access: Access::READ_WRITE,
                },
                Change::Drop {
                    pages: 1,
                    at: 5 * PAGE,
                    own: 0,
                },
                Change::MapOwn {
                    guest: 0x30000,
                    pages: 1,
                    at: 9 * PAGE,
                    own: 3 * PAGE,
                    access: Access::READ_WRITE,
                },
            ]
        );
        // Applied now: the lowest slot is free again, and the next page takes it.
        space.change(own(0x40000, 1, 50 * PAGE));
        assert_eq!(
            space.queue.as_ref().unwrap().take(),
            [Change::MapOwn {
                guest: 0x40000,
                pages: 1,
                at: 50 * PAGE,
                own: 0,
                access: Access::READ_WRITE,
            }]
        );
    }

    #[test]
    fn fr48_own_pages_that_do_not_lie_together_in_slots_go_as_several_changes() {
        let mut space = slotted_space();
        // A page is brought from a process that is there: a change that reaches the kernel's
        // memory waits for the process to have the pieces it needs ([`Space::give_for`]).
        space.guest = Some(Arc::new(NoProcess::default()));
        space.change(own(0x10000, 1, 6 * PAGE));
        space.change(own(0x20000, 1, 8 * PAGE));
        space.queue.as_ref().unwrap().take();
        // Pages 6 to 8 of the pool: 6 and 8 have slots 0 and 1, 7 takes slot 2.
        space.change(Change::Bring {
            guest: 0x50000,
            pages: 3,
            at: 6 * PAGE,
            own: 6 * PAGE,
        });
        let sent = space.queue.as_ref().unwrap().take();
        assert_eq!(
            sent,
            [
                Change::Bring {
                    guest: 0x50000,
                    pages: 1,
                    at: 6 * PAGE,
                    own: 0,
                },
                Change::Bring {
                    guest: 0x50000 + 2 * PAGE,
                    pages: 1,
                    at: 8 * PAGE,
                    own: PAGE,
                },
            ],
            "a page in no slot is not the process's to bring"
        );
    }

    #[test]
    fn fr48_a_change_whose_runs_do_not_fit_waits_with_what_is_left_of_it() {
        let mut space = slotted_space();
        space.change(own(0x10000, 1, 21 * PAGE));
        space.queue.as_ref().unwrap().take();
        // Room for one change alone.
        while space.queue.as_ref().unwrap().room() > 1 {
            space.change(Change::Unmap {
                guest: 0x90000,
                pages: 1,
            });
        }
        // Pages 20 to 22: 21 keeps slot 0, 20 and 22 take slots 1 and 2, so three runs.
        space.change(own(0x20000, 3, 20 * PAGE));
        assert_eq!(
            space.late.iter().copied().collect::<Vec<_>>(),
            [own(0x20000 + PAGE, 2, 21 * PAGE)],
            "what did not fit waits"
        );
        let sent = space.queue.as_ref().unwrap().take();
        assert_eq!(
            sent.last(),
            Some(&Change::MapOwn {
                guest: 0x20000,
                pages: 1,
                at: 20 * PAGE,
                own: PAGE,
                access: Access::READ_WRITE,
            })
        );
        assert!(space.queue_late());
        let rest = space.queue.as_ref().unwrap().take();
        let slots: Vec<u64> = (rest.iter())
            .map(|change| match change {
                Change::MapOwn { at, own, .. } => (at / PAGE) * 100 + own / PAGE,
                _ => u64::MAX,
            })
            .collect();
        assert_eq!(slots, [2100, 2202]);
    }

    /// A thread's own pages come once the process did what it was told of their place. A process that was
    /// just started is not waited for because of any other.
    #[test]
    fn nfr1_only_a_change_of_its_place_keeps_a_threads_pages_waiting() {
        const AT: u64 = 0x40_0000;
        let end = AT + 4 * PAGE;
        let unmap = |guest, pages| Change::Unmap { guest, pages };
        for (change, waits) in [
            (unmap(AT - 2 * PAGE, 2), false),
            (unmap(end, 1), false),
            (unmap(AT - 2 * PAGE, 3), true),
            (unmap(end - PAGE, 9), true),
            (
                Change::Drop {
                    pages: 1,
                    at: 0,
                    own: 0,
                },
                true,
            ),
        ] {
            let mut space = space(true);
            assert!(!space.behind_at(AT, end));
            space.change(change);
            assert!(space.behind());
            assert_eq!(space.behind_at(AT, end), waits, "{change:?}");
        }
    }

    #[test]
    fn nfr4_a_process_that_forks_hears_of_a_range_once_behind_what_came_before() {
        let mut space = space(true);
        // One that needs nothing of the process: here is none that could be given a piece.
        let before = Change::Unmap {
            guest: 5 * PAGE,
            pages: 1,
        };
        let forked = Change::ReadOnly {
            guest: 0,
            pages: 2048,
        };
        space.change(before);
        space.change(forked);
        let queue = space.queue.as_ref().unwrap();
        assert_eq!(queue.take(), [before, forked]);
        // One that finds no room waits, and is not lost or passed by a later one.
        while space.late.is_empty() {
            space.change(forked);
        }
        space.change(before);
        let late: Vec<Change> = space.late.iter().copied().collect();
        assert_eq!(late, [forked, before]);
    }

    #[test]
    fn fr48_pages_freed_side_by_side_go_to_the_process_as_one_change() {
        let mut space = space(false);
        space.change(Change::Drop {
            pages: 1,
            at: 0,
            own: 0,
        });
        space.change(Change::Drop {
            pages: 2,
            at: PAGE,
            own: PAGE,
        });
        space.change(Change::Drop {
            pages: 1,
            at: 3 * PAGE,
            own: 3 * PAGE,
        });
        // Not beside the run before it.
        space.change(Change::Drop {
            pages: 1,
            at: 8 * PAGE,
            own: 8 * PAGE,
        });
        space.change(Change::Unmap { guest: 0, pages: 1 });
        // A change between them keeps them apart.
        space.change(Change::Drop {
            pages: 1,
            at: 9 * PAGE,
            own: 9 * PAGE,
        });
        let late: Vec<Change> = space.late.iter().copied().collect();
        assert_eq!(
            late,
            [
                Change::Drop {
                    pages: 4,
                    at: 0,
                    own: 0
                },
                Change::Drop {
                    pages: 1,
                    at: 8 * PAGE,
                    own: 8 * PAGE,
                },
                Change::Unmap { guest: 0, pages: 1 },
                Change::Drop {
                    pages: 1,
                    at: 9 * PAGE,
                    own: 9 * PAGE,
                },
            ]
        );
    }

    #[test]
    fn fr49_what_is_taken_away_leaves_the_hosts_own_pages() {
        let mut space = space(false);
        space.kept.insert(4 * PAGE, 6 * PAGE);
        space.kept.insert(6 * PAGE, 7 * PAGE);
        space.kept.insert(9 * PAGE, 12 * PAGE);
        let mut left = |guest: u64, pages: u64| -> Vec<(u64, u64)> {
            space.unmap(guest * PAGE, pages);
            (space.late.drain(..))
                .map(|change| match change {
                    Change::Unmap { guest, pages } => (guest / PAGE, pages),
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        assert_eq!(left(0, 20), [(0, 4), (7, 2), (12, 8)], "all of them");
        assert_eq!(left(5, 5), [(7, 2)], "from inside one to inside another");
        assert_eq!(left(4, 3), [], "only the host's");
        assert_eq!(left(7, 2), [(7, 2)], "between them");
        assert_eq!(left(0, 1), [(0, 1)], "before them");
    }

    #[test]
    fn fr49_a_devices_memory_stays_until_the_kernel_says_that_it_goes() {
        let mut space = space(false);
        space.kept.insert(20 * PAGE, 22 * PAGE);
        space.devices.insert(4 * PAGE, 10 * PAGE);
        let left = |space: &mut Space<NoHost>| -> Vec<(u64, u64)> {
            space.unmap(0, 24);
            (space.late.drain(..))
                .map(|change| match change {
                    Change::Unmap { guest, pages } => (guest / PAGE, pages),
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        // As a fork says anew what the process has.
        assert_eq!(left(&mut space), [(0, 4), (10, 10), (22, 2)]);
        // The middle of it goes.
        space.forget_devices(6 * PAGE, 8 * PAGE);
        assert_eq!(left(&mut space), [(0, 4), (6, 2), (10, 10), (22, 2)]);
        space.forget_devices(0, 24 * PAGE);
        assert_eq!(left(&mut space), [(0, 20), (22, 2)], "the host's stay");
    }

    /// A host where a process's own pages are found by the guest's addresses, as on Linux.
    struct ShiftHost;

    /// One where each has its place whatever the guest maps, as on Windows.
    struct StayHost;

    impl Host for StayHost {
        type Process = Shifter;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<Shifter> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    /// A process with one page of its own, which is at `there` once it has applied what is queued.
    struct Shifter {
        queue: Changes,
        there: Mutex<u64>,
        settled: Mutex<u32>,
    }

    impl Host for ShiftHost {
        type Process = Shifter;

        const OWN_UNPLACED: bool = false;

        const OWN_MOVES: bool = true;

        const OWN_COPIES: bool = true;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _begins: Begins,
            _program: Option<&Program>,
        ) -> std::io::Result<Shifter> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    impl Process for Shifter {
        fn channel(&self) -> Arc<Channel> {
            unreachable!("no process starts in these tests")
        }

        #[cfg(feature = "settle-dump")]
        fn channels(&self) -> Vec<Arc<Channel>> {
            Vec::new()
        }

        fn thread(&self) -> std::io::Result<Arc<Channel>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn waits_on(&self, _thread: &Arc<Channel>) -> bool {
            false
        }

        fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
            None
        }

        fn makes_next(self: Arc<Self>) {}

        fn none_waits(&self) {}

        fn settle(&self) -> bool {
            *locked(&self.settled) += 1;
            self.queue.apply(|changes| {
                for change in changes {
                    if let Change::MapOwn { guest, .. } = change {
                        *locked(&self.there) = guest;
                    }
                }
            });
            true
        }

        fn keep(&self, _held: Box<dyn Send + Sync>) {}

        fn host_id(&self) -> u32 {
            0
        }

        fn end(&self, _why: &str) {}

        fn leave(&self) {}

        fn end_now(&self) {}

        fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
            None
        }

        fn over(&self) {}

        fn stop(&self, _place: u32) {}

        fn give_level(&self, _level: Level) -> std::io::Result<()> {
            Ok(())
        }

        // Where the page is not, the host reads zeros and says nothing of it.
        fn own_read(&self, _at: u64, guest: u64, into: &mut [u8]) -> std::io::Result<()> {
            let here = *locked(&self.there) == guest;
            into.fill(if here { 0x5A } else { 0 });
            Ok(())
        }

        fn own_write(&self, _at: u64, _guest: u64, _bytes: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn give_file(&self, _file: u32, _write: bool) -> std::io::Result<u32> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    /// The kernel moves the pages of a new program's arguments to their place on its stack, and
    /// reads them there before the process has applied anything.
    #[test]
    fn fr48_a_page_that_was_moved_is_read_once_it_is_at_its_new_address() {
        const BEFORE: u64 = 0x7000_0000;
        const AFTER: u64 = 0x6000_0000;
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let guests = Guests::with_host(ShiftHost);
        guests.begin(&pool);
        let guest = Arc::new(Shifter {
            queue: Changes::new(pool.clone(), 0, 1),
            there: Mutex::new(BEFORE),
            settled: Mutex::default(),
        });
        let mut space = Space::new(pool.clone(), 0, 1, None, Arc::default());
        space.queue = Some(Changes::new(pool, 0, 1));
        space.guest = Some(guest.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let owners = guests.owners.get().unwrap();
        assert!(owners.ready(VIEW));
        let its = Owner::Space {
            space: 1,
            guest: BEFORE,
        };
        owners.set(VIEW, its);
        let read = || {
            let mut bytes = [1; 4];
            // SAFETY: the bytes are there for the call.
            let done = unsafe { guests.own_bytes(VIEW + 8, bytes.as_mut_ptr(), 4, false) };
            done.then_some(bytes)
        };
        assert_eq!(read(), Some([0x5A; 4]));
        assert_eq!(*locked(&guest.settled), 0, "it is where it was");

        guests.map(1, AFTER, 1, VIEW, Access::READ_WRITE);
        assert_eq!(read(), Some([0x5A; 4]), "the page is on its way");
        assert_eq!(read(), Some([0x5A; 4]));
        assert_eq!(*locked(&guest.settled), 1, "it is there since");
    }

    /// A collector of garbage copies page after page of a process: nobody waits for the process, and
    /// what is written into either page after is not in the copy too early.
    #[test]
    fn nfr4_a_page_of_a_process_is_copied_by_the_process_without_waiting_for_it() {
        const AT: u64 = 0x7000_0000;
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let guests = Guests::with_host(ShiftHost);
        guests.begin(&pool);
        let guest = Arc::new(Shifter {
            queue: Changes::new(pool.clone(), 0, 1),
            there: Mutex::new(AT),
            settled: Mutex::default(),
        });
        let mut space = Space::new(pool.clone(), 0, 1, None, Arc::default());
        space.queue = Some(Changes::new(pool, 0, 1));
        space.guest = Some(guest.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let owners = guests.owners.get().unwrap();
        assert!(owners.ready(VIEW));
        owners.set(
            VIEW,
            Owner::Space {
                space: 1,
                guest: AT,
            },
        );
        let copy = VIEW + PAGE;
        assert!(guests.own_copy_for(copy, VIEW, 1));
        assert_eq!(owners.of(copy), Owner::Space { space: 1, guest: 0 });
        guests.map(1, AT + PAGE, 1, copy, Access::READ_WRITE);
        assert_eq!(*locked(&guest.settled), 0, "nobody waited");
        // The side that queues says what waits: the process's own value counts nothing queued.
        let queued: Vec<Change> = {
            let space = guests.space(1).unwrap();
            let space = locked(&space);
            space.queue.as_ref().unwrap().waiting(None).collect()
        };
        assert_eq!(
            queued,
            [
                Change::Copy {
                    at: copy,
                    from: VIEW
                },
                Change::MapOwn {
                    guest: AT + PAGE,
                    pages: 1,
                    at: copy,
                    own: copy,
                    access: Access::READ_WRITE,
                }
            ]
        );
        let mut byte = 0;
        // SAFETY: the byte is there for the call.
        unsafe { guests.own_bytes(VIEW, &mut byte, 1, true) };
        assert_eq!(*locked(&guest.settled), 1, "the page is written after");
    }

    /// The same where each page of a process's own has its place whether it is mapped or not, as on
    /// Windows: the kernel's process neither reads the page nor writes the copy.
    #[test]
    fn nfr4_a_page_with_a_place_is_copied_by_the_process_without_waiting_for_it() {
        const AT: u64 = 0x7000_0000;
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let guests = Guests::with_host(StayHost);
        guests.begin(&pool);
        let guest = Arc::new(Shifter {
            queue: Changes::new(pool.clone(), 0, 1),
            there: Mutex::new(AT),
            settled: Mutex::default(),
        });
        let mut space = Space::new(pool.clone(), 0, 1, None, Arc::default());
        space.queue = Some(Changes::new(pool, 0, 1));
        space.guest = Some(guest.clone());
        (guests.held().spaces).insert(1, Arc::new(Mutex::new(space)));
        let owners = guests.owners.get().unwrap();
        assert!(owners.ready(VIEW));
        for page in 0..2 {
            let (at, guest) = (VIEW + page * PAGE, AT + page * PAGE);
            owners.set(at, Owner::Space { space: 1, guest });
        }
        let copy = VIEW + 2 * PAGE;
        assert!(guests.own_copy_for(copy, VIEW, 1));
        assert_eq!(owners.of(copy), Owner::Space { space: 1, guest: 0 });
        assert_eq!(*locked(&guest.settled), 0, "nobody waited");
        // The side that queues says what waits: the process's own value counts nothing queued.
        let queued: Vec<Change> = {
            let space = guests.space(1).unwrap();
            let space = locked(&space);
            space.queue.as_ref().unwrap().waiting(None).collect()
        };
        let from = VIEW;
        assert_eq!(queued, [Change::Copy { at: copy, from }]);

        // Another page of the process has no part in it.
        let mut bytes = [0; 2];
        // SAFETY: the bytes are there for each call.
        unsafe { guests.own_bytes(VIEW + PAGE, bytes.as_mut_ptr(), 1, false) };
        assert_eq!(*locked(&guest.settled), 0, "nobody waited for another page");
        // SAFETY: as above.
        unsafe { guests.own_bytes(VIEW, bytes.as_mut_ptr(), 1, true) };
        assert_eq!(*locked(&guest.settled), 1, "the page is written after");
        assert!(guests.own_copy_for(copy + PAGE, VIEW, 1));
        // SAFETY: as above, for the end of one page and the beginning of the copy after it.
        unsafe { guests.own_run(copy + PAGE - 1, bytes.as_mut_ptr(), 2, false) };
        assert_eq!(
            *locked(&guest.settled),
            2,
            "the copy is read once it is one"
        );
    }

    #[test]
    fn fr48_own_pages_are_reachable_once_every_drop_before_is_applied() {
        let mut space = space(true);
        assert!(space.own_reachable(), "nothing was given back");

        space.change(Change::Drop {
            pages: 1,
            at: VIEW,
            own: VIEW,
        });
        assert!(space.late.is_empty(), "the drop went into the queue");
        assert!(!space.own_reachable(), "the drop is not applied");

        space.queue.as_ref().unwrap().apply(|_| ());
        assert!(space.own_reachable(), "the drop is applied");

        // The counters wrap: what is applied is past the last drop.
        space.last_drop = Some(u64::MAX);
        assert!(space.own_reachable());

        // A drop that waits to go into the queue is not applied either.
        space.last_drop = None;
        space.late.push_back(Change::Drop {
            pages: 1,
            at: VIEW,
            own: VIEW,
        });
        assert!(!space.own_reachable());

        // The kernel's code in the process's compartment gave one back by itself.
        space.late.clear();
        assert!(space.own_reachable());
        let words = space.memory.address(space.queue_at).cast::<AtomicU64>();
        // SAFETY: the queue's page is there as long as the space, and is only reached through atomics.
        let word = |at: usize| unsafe { &*words.add(at) };
        let before = word(0).fetch_add(1, Ordering::AcqRel) + 1;
        word(5).store(before, Ordering::Release);
        assert!(!space.own_reachable(), "that drop is not applied");
        word(1).store(before, Ordering::Release);
        assert!(space.own_reachable());

        // With no queue, the process has applied nothing.
        let mut gone = self::space(false);
        gone.last_drop = Some(0);
        assert!(!gone.own_reachable());
    }

    #[test]
    fn fr49_a_call_broken_off_reaches_the_kernel_with_every_argument() {
        // The kernel makes the call again from these: a result among them would be an argument.
        let call = Call {
            number: 98,
            arguments: [0x5000, 0x80, 7, 0, 0x6000, 9],
            next: 0x4000,
        };
        let mut registers: Registers = [0; spaces::REGISTERS];
        let broke = Request::Broke {
            call,
            result: 512u64.wrapping_neg(),
            until: 0,
        };
        let left_with = left(Some(&broke), &mut registers, &mut Owed::Nothing);
        assert_eq!(
            left_with,
            Left::Broken {
                number: 98,
                result: 512u64.wrapping_neg(),
                until: 0,
            }
        );
        let arguments: Vec<u64> = spaces::ARGUMENTS.iter().map(|&at| registers[at]).collect();
        assert_eq!(arguments, call.arguments);
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn fr48_a_threads_request_is_why_it_left_its_code_for_the_kernel() {
        let call = Call {
            number: 202,
            arguments: [1, 2, 3, 4, 5, 6],
            next: 0x4000,
        };
        let mut registers: Registers = [0; spaces::REGISTERS];
        let mut owed = Owed::Nothing;
        let left_with = left(Some(&Request::Syscall(call)), &mut registers, &mut owed);
        assert_eq!(left_with, Left::Syscall);
        assert_eq!(registers[spaces::ORIG_AX], 202);
        let arguments: Vec<u64> = spaces::ARGUMENTS.iter().map(|&at| registers[at]).collect();
        assert_eq!(arguments, [1, 2, 3, 4, 5, 6]);
        assert_eq!(registers[spaces::IP], 0x4000);
        assert!(matches!(owed, Owed::Result), "a call is owed its result");

        let mut owed = Owed::Nothing;
        let mut registers: Registers = [0; spaces::REGISTERS];
        let broke = Request::Broke {
            call,
            result: 516u64.wrapping_neg(),
            until: 7_000,
        };
        assert_eq!(
            left(Some(&broke), &mut registers, &mut owed),
            Left::Broken {
                number: 202,
                result: 516u64.wrapping_neg(),
                until: 7_000,
            }
        );
        assert_eq!(registers[spaces::AX], 516u64.wrapping_neg());
        assert_eq!(registers[spaces::ORIG_AX], 202);
        assert!(matches!(owed, Owed::Result));

        let mut owed = Owed::Nothing;
        let touched = |write, execute| Request::Memory {
            address: 0x1000,
            write,
            execute,
        };
        let access = |read, write, execute| Left::Memory {
            address: 0x1000,
            access: Access {
                read,
                write,
                execute,
            },
        };
        let mut left_for = |request| left(Some(&request), &mut registers, &mut owed);
        assert_eq!(left_for(touched(false, false)), access(true, false, false));
        assert_eq!(left_for(touched(true, false)), access(false, true, false));
        assert_eq!(left_for(touched(false, true)), access(false, false, true));
        // The kernel hears that the host refused the process memory, and of the same touch.
        assert_eq!(
            left_for(Request::Refused {
                address: 0x1000,
                write: true,
                execute: false,
            }),
            Left::Refused {
                address: 0x1000,
                access: Access {
                    read: false,
                    write: true,
                    execute: false,
                },
            }
        );
        assert_eq!(
            left_for(Request::Fault { vector: 14 }),
            Left::Fault { vector: 14 }
        );
        assert_eq!(
            left_for(Request::Debug { status: 0x4000 }),
            Left::Debug { status: 0x4000 }
        );
        assert_eq!(left_for(Request::Stopped), Left::Interrupt);
        // Nothing a thread says on its way back from its code means anything else.
        assert_eq!(left_for(Request::Applied), Left::Gone);
        assert_eq!(left_for(Request::Start { place: 0 }), Left::Gone);
        assert!(
            matches!(owed, Owed::Nothing),
            "only a call is owed a result"
        );
        assert_eq!(left(None, &mut registers, &mut owed), Left::Gone);
    }
}
