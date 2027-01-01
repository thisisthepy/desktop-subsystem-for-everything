//! How the kernel's process starts a guest process on Windows and reaches it: the host process
//! runs the guest's code in a compartment, and is handed handles of its own to the pieces of
//! the pool it maps, to its threads' channels and to its line of stops.

use super::{locked, socket_in, Asked, Controls};
use crate::above::Above;
use crate::answers::Answers;
use crate::child::{self, Child};
use crate::ending::host::ThreadEnd;
use crate::guests::Handing;
use crate::held;
use crate::named::Program;
use crate::names;
use crate::pieces::Pieces;
use crate::priority::Level;
use crate::tie::Tie;
use crate::Start;
use dsx_kernel::apart::Done;
use dsx_kernel::links::{Fetch, PipeEnd};
use dsx_kernel::spaces::Ring;
use dsx_memory::file::Held;
use dsx_memory::peer::Right;
use dsx_memory::{Changes, Peer, Pool, PAGE, VIEW};
use dsx_syscall::channel::Socket;
use dsx_syscall::{Channel, Compartment, Reply, Request, Stops};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Result, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::ExitStatus;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Instant;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    CloseThreadpoolWait, CreateEventW, CreateThreadpoolWait, SetEvent, SetThreadpoolWait,
    TrySubmitThreadpoolCallback, WaitForSingleObject, INFINITE, PTP_CALLBACK_INSTANCE, PTP_WAIT,
};

/// A guest process, from the kernel's side.
pub struct Guest {
    /// The channel of the process's first thread.
    pub channel: Arc<Channel>,
    /// The process's queue of address space changes. The kernel pushes a change here and
    /// then answers the thread; the thread applies what is queued before its code runs.
    pub changes: Changes,
    peer: Arc<Peer>,
    /// The host's number of the process.
    pid: u32,
    /// Where the process's own pages are: the page at byte `at` of the pool is at `own_at + at`.
    own_at: u64,
    /// Where the process's view of the pool is ([`Start::pool_at`]), or 0 when this process does not
    /// know.
    pool_at: u64,
    /// What it is given at once ([`Start::block`]), to read alone.
    block: std::ops::Range<u64>,
    /// The pieces of the pool the process was given ([`Guest::give_piece`]), by where each is.
    pieces: Mutex<Pieces>,
    /// How much the process had worked ([`Peer::worked`]) before it was last made to hold no page of
    /// the kernel's memory, and once it last held none of the files it reads.
    rested: AtomicU64,
    rested_files: AtomicU64,
    /// How much the process had worked before all of its own memory was last put away.
    away: Mutex<Option<u64>>,
    /// Counts the process among those the kernel let go of from when this goes until it ended.
    _left: Option<LetGo>,
    /// The process lives while this does: it ends when the kernel's side drops it, and when
    /// the kernel's process ends, however that happens.
    _tie: Tie,
    /// The process's control channel.
    control: Controls,
    /// The process's line of stops.
    stops: Arc<Stops>,
    _bell: Bell,
    /// The process's end, and the channels of its threads that it closes.
    watch: Watch,
    /// The thread that is to be the process's next one, and what is told as it is there.
    waits: Mutex<NextThread>,
    next_made: Condvar,
    /// Who asks the host for names and the ways of proxies for the process.
    answers: Answers,
    /// How long each step of its start took ([`crate::guests::Process::start_steps`]).
    steps: String,
}

/// The thread of a process's that waits to be its next one. There is one at most.
#[derive(Default)]
struct NextThread {
    /// Its channel. One that waited for long is gone, and only its channel is here still.
    channel: Option<Arc<Channel>>,
    /// One is being made.
    made: bool,
    /// A thread of the process ended since the last one began: those that end are the next ones then, and none is
    /// made ahead.
    ended: bool,
}

/// Has a thread of the host's own pool run `work`. When the host has none, nothing runs, and `work` is dropped.
fn beside(work: impl FnOnce() + Send + 'static) {
    type Work = Box<dyn FnOnce() + Send>;
    unsafe extern "system" fn runs(_: PTP_CALLBACK_INSTANCE, work: *mut std::ffi::c_void) {
        // SAFETY: the box that was given away below, once.
        let work = unsafe { Box::from_raw(work.cast::<Work>()) };
        // Nothing may unwind into the host's code.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    }
    let work: *mut Work = Box::into_raw(Box::new(Box::new(work)));
    // SAFETY: the callback takes the box, and nothing here uses it any more.
    if unsafe { TrySubmitThreadpoolCallback(Some(runs), work.cast(), null()) } == 0 {
        // SAFETY: nobody else has it.
        drop(unsafe { Box::from_raw(work) });
    }
}

/// The host processes of guest processes that the kernel let go of and that have not ended yet: the
/// host has their memory back only then.
#[derive(Default)]
pub struct Ends {
    /// Below 0 for a moment when a process ends as the kernel lets go of it.
    leaving: AtomicI64,
    told: Mutex<Option<Arc<Told>>>,
}

type Told = dyn Fn() + Send + Sync;

impl Ends {
    /// Whether one is on its way out.
    pub fn leaving(&self) -> bool {
        self.leaving.load(Ordering::Acquire) > 0
    }

    /// Calls `told` each time a process is gone, in place of what was given before.
    pub fn tell(&self, told: Box<dyn Fn() + Send + Sync>) {
        *locked(&self.told) = Some(told.into());
    }
}

/// How far the end of one process is, as [`Ends`] counts it.
struct Ending {
    ends: Arc<Ends>,
    state: AtomicU8,
}

impl Ending {
    const RUNS: u8 = 0;
    const LET_GO: u8 = 1;
    const ENDED: u8 = 2;

    fn ended(&self) {
        if self.state.swap(Self::ENDED, Ordering::AcqRel) == Self::LET_GO {
            self.ends.leaving.fetch_sub(1, Ordering::AcqRel);
        }
        let told = locked(&self.ends.told).clone();
        if let Some(told) = told {
            told();
        }
    }
}

/// The kernel's hold on a process, for the count of those it let go of.
struct LetGo(Arc<Ending>);

impl Drop for LetGo {
    fn drop(&mut self) {
        let Ending { ends, state } = &*self.0;
        let was = state.compare_exchange(
            Ending::RUNS,
            Ending::LET_GO,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        if was.is_ok() {
            ends.leaving.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// The time each step of a start takes, as one line of text.
struct Steps {
    last: Instant,
    text: String,
}

impl Steps {
    fn new() -> Self {
        Self {
            last: Instant::now(),
            text: String::new(),
        }
    }

    fn done(&mut self, step: &str) {
        let now = Instant::now();
        let took = now - self.last;
        self.last = now;
        if !self.text.is_empty() {
            self.text.push_str(", ");
        }
        self.text
            .push_str(&format!("{step} {} us", took.as_micros()));
    }
}

/// The bell of a guest process: an event that it sets when a thread asks that the kernel's side let
/// go ([`Channel::let_go`]). Who answers names for one has a bell too ([`Answers`]). The host's thread pool waits for it, as for the process's end, and calls
/// what the kernel's side gave for all processes ([`Asked`]). Dropped, nothing more is heard of it.
pub(crate) struct Bell(Arc<Rung>);

struct Rung {
    event: OwnedHandle,
    asked: Asked,
    /// The kernel's side is done with the bell.
    over: AtomicBool,
}

impl Rung {
    fn event(&self) -> HANDLE {
        self.event.as_raw_handle() as HANDLE
    }
}

impl Bell {
    /// This process's handle of the event, to give another one that sets it.
    pub(crate) fn handle(&self) -> usize {
        self.0.event() as usize
    }

    pub(crate) fn new(asked: &Asked) -> Result<Self> {
        // SAFETY: an event without a name that wakes one wait each time it is set, this
        // function's own.
        let event = unsafe {
            let event = CreateEventW(null(), 0, 0, null());
            if event.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(event as _)
        };
        let rung = Arc::new(Rung {
            event,
            asked: asked.clone(),
            over: AtomicBool::new(false),
        });
        let theirs = Arc::into_raw(rung.clone()).cast_mut().cast();
        // SAFETY: the callback takes back the reference given here, once.
        let wait = unsafe { CreateThreadpoolWait(Some(rang), theirs, null()) };
        if wait == 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: the reference was not given to anybody.
            drop(unsafe { Arc::from_raw(theirs.cast::<Rung>()) });
            return Err(error);
        }
        // SAFETY: the event stays open while the callback's reference is there.
        unsafe { SetThreadpoolWait(wait, rung.event(), null()) };
        Ok(Self(rung))
    }
}

impl Drop for Bell {
    fn drop(&mut self) {
        // The callback runs once more, and lets go of its own.
        self.0.over.store(true, Ordering::Release);
        // SAFETY: the event is open.
        unsafe { SetEvent(self.0.event()) };
    }
}

/// The host's thread pool calls this each time a process rang, and one last time for a [`Bell`] that
/// was dropped.
unsafe extern "system" fn rang(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    wait: PTP_WAIT,
    _result: u32,
) {
    let context = context.cast_const().cast::<Rung>();
    // SAFETY: the reference [`Bell::new`] gave, which only the last call takes back.
    let rung = unsafe { &*context };
    if rung.over.load(Ordering::Acquire) {
        // SAFETY: the wait is not set again, and the host frees it once this callback returns. The
        // reference is taken back once.
        unsafe {
            CloseThreadpoolWait(wait);
            drop(Arc::from_raw(context));
        }
        return;
    }
    if let Some(asked) = rung.asked.get() {
        asked();
    }
    // One that was set meanwhile is heard now.
    // SAFETY: the event stays open while this callback's reference is there.
    unsafe { SetThreadpoolWait(wait, rung.event(), null()) };
}

/// The end of a guest process's host process, watched. When the process ends, for whatever
/// reason, every channel of its threads that the kernel's side still holds is closed: no
/// thread of the kernel that waits for a request of one of them waits for ever.
///
/// The host's thread pool waits for the end, with the waits of every other guest process: no
/// thread waits for one process alone. The wait ends only with the process, which the tie ends
/// when the kernel's side lets go of it, so it is never taken back.
pub struct Watch(Arc<Watched>);

struct Watched {
    /// The channels of the process's threads, for as long as the kernel's side holds them.
    channels: Mutex<Vec<Weak<Channel>>>,
    child: Arc<Mutex<Child>>,
    ended: Mutex<Option<Result<ExitStatus>>>,
    told: Condvar,
    ending: Mutex<Option<Arc<Ending>>>,
    /// What is let go of once the process ended ([`Watch::keep`]).
    kept: Mutex<Vec<Box<dyn Send + Sync>>>,
    asked: Asked,
}

impl Watch {
    /// Watches `child`, whose channels so far are `channels`. Once they are closed, `asked` is
    /// called: whoever waits for a word of its threads hears that none comes.
    pub fn start(
        child: impl Into<Child>,
        channels: &[&Arc<Channel>],
        asked: &Asked,
    ) -> Result<Self> {
        let child = child.into();
        let process = child.as_raw_handle() as HANDLE;
        let watched = Arc::new(Watched {
            channels: Mutex::new(
                channels
                    .iter()
                    .map(|channel| Arc::downgrade(channel))
                    .collect(),
            ),
            child: Arc::new(Mutex::new(child)),
            ended: Mutex::new(None),
            told: Condvar::new(),
            ending: Mutex::new(None),
            kept: Mutex::default(),
            asked: asked.clone(),
        });
        let theirs = Arc::into_raw(watched.clone()).cast_mut().cast();
        // SAFETY: the callback takes back the reference given here, once.
        let wait = unsafe { CreateThreadpoolWait(Some(ended), theirs, null()) };
        if wait == 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: the reference was not given to anybody.
            drop(unsafe { Arc::from_raw(theirs.cast::<Watched>()) });
            return Err(error);
        }
        // SAFETY: the process's handle stays open while `watched` holds the child, which the
        // callback's reference keeps until the wait has ended.
        unsafe { SetThreadpoolWait(wait, process, null()) };
        Ok(Self(watched))
    }

    /// The process that is watched.
    pub fn child(&self) -> &Arc<Mutex<Child>> {
        &self.0.child
    }

    /// The channels that the kernel's side still holds.
    #[cfg(feature = "settle-dump")]
    pub fn channels(&self) -> Vec<Arc<Channel>> {
        (locked(&self.0.channels).iter())
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// Closes `channel` too when the process ends. Those the kernel's side let go of are
    /// forgotten here.
    pub fn add(&self, channel: &Arc<Channel>) {
        let mut channels = locked(&self.0.channels);
        channels.retain(|known| known.strong_count() > 0);
        channels.push(Arc::downgrade(channel));
    }

    /// Keeps `held` until the process has ended, and lets go of it at once when it has.
    pub fn keep(&self, held: Box<dyn Send + Sync>) {
        // As in [`Guest::counted`]: either this finds the process ended, or its end finds this.
        let ended = locked(&self.0.ended);
        if ended.is_none() {
            locked(&self.0.kept).push(held);
        } else {
            drop(ended);
            drop(held);
        }
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(self) -> Result<ExitStatus> {
        let mut ended = locked(&self.0.ended);
        loop {
            if let Some(status) = ended.take() {
                return status;
            }
            ended = (self.0.told.wait(ended)).unwrap_or_else(|held| held.into_inner());
        }
    }
}

/// The host's thread pool calls this once, when the process ended.
unsafe extern "system" fn ended(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    wait: PTP_WAIT,
    _result: u32,
) {
    // SAFETY: the reference [`Watch::start`] gave, taken back once.
    let watched = unsafe { Arc::from_raw(context.cast_const().cast::<Watched>()) };
    let (number, status) = {
        let mut child = locked(&watched.child);
        (child.id(), child.wait())
    };
    // The guest's process is killed with it, which is all that the guest's kernel can say: what
    // the host ended it for is said here.
    let code = status.as_ref().ok().and_then(ExitStatus::code);
    if let Some(why) = code.and_then(|code| crate::ended::by_the_host(code as u32)) {
        eprintln!("the host process {number} of a guest process was ended by the host: {why}");
    }
    for channel in locked(&watched.channels).iter() {
        if let Some(channel) = channel.upgrade() {
            channel.close();
        }
    }
    if let Some(asked) = watched.asked.get() {
        asked();
    }
    // With the lock that [`Guest::counted`] and [`Watch::keep`] look with: either they find the
    // process ended, or this finds what they left.
    let (ending, kept) = {
        let mut ended = locked(&watched.ended);
        *ended = Some(status);
        let kept = std::mem::take(&mut *locked(&watched.kept));
        (locked(&watched.ending).take(), kept)
    };
    drop(kept);
    if let Some(ending) = ending {
        ending.ended();
    }
    watched.told.notify_all();
    // SAFETY: the wait is this callback's own and is not set again. The host frees it once
    // this callback returns.
    unsafe { CloseThreadpoolWait(wait) };
}

/// The host process of a guest process that was not told yet which one it is. It ends when this goes.
pub struct Waiting {
    pool: Arc<Pool>,
    channel: Arc<Channel>,
    control: Arc<Channel>,
    stops: Arc<Stops>,
    bell: Bell,
    tie: Tie,
    peer: Peer,
    /// Where its line is written ([`Start`]).
    input: File,
    /// Its own handles of what every guest process has, and what else its line says of these.
    start: Start,
    watch: Watch,
    pid: u32,
    answers: Answers,
    steps: Steps,
}

impl Waiting {
    /// Starts one as [`Guest::start_under`] does. With `ahead` it is told so: it makes its compartment
    /// and waits for whatever comes next, which may take any time. `kernel` is
    /// [`Start::kernel`], and `rings` this process's handles of what [`Start::rings`] are.
    pub fn start(
        above: Option<&Above>,
        program: &Path,
        pool: &Arc<Pool>,
        asked: &Asked,
        kernel: [u64; crate::start::KERNEL],
        rings: &[Ring],
        ahead: bool,
    ) -> Result<Self> {
        let mut steps = Steps::new();
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        let control = Arc::new(Channel::create(Channel::SPIN)?);
        let stops = Arc::new(Stops::create()?);
        let bell = Bell::new(asked)?;
        steps.done("channels");
        // It is tied as it starts: at no moment could it go on alone, and when this fails below it
        // ends, as it was not told what it is.
        let tie = Tie::new()?;
        let above = above.map(|above| &above.0);
        let (child, mut input) = child::start(program, crate::crash::for_guests(), above, &tie.0)?;
        steps.done("host process");
        let platform = Compartment::platform().map_err(std::io::Error::other)?;
        if ahead {
            input.write_all(crate::start::ahead_line(&kernel, &platform).as_bytes())?;
        }
        let pid = child.id();
        let peer = Peer::of(&child)?;
        let start = Start {
            pool: 0,
            pool_len: pool.len(),
            channel: give(&peer, &channel)?,
            control: give(&peer, &control)?,
            stops: {
                let [marks, asked] = stops.handles();
                [
                    peer.give(marks, Right::MapWrite)?,
                    peer.give(asked, Right::Wait)?,
                ]
            },
            bell: peer.give(bell.0.event() as usize, Right::Set)?,
            changes_at: 0,
            changes_pages: 0,
            // The addresses take no memory: the process commits a page there when it is its own.
            own_at: peer.reserve(pool.len())?,
            pool_at: match kernel[1] {
                0 => 0,
                // As much as it opens (`inside::pool`).
                len => peer.reserve_pool(len.max(pool.len()))?,
            },
            block: (pool.block().cloned()).unwrap_or_default(),
            files_end: pool.len() + pool.room(),
            empties: false,
            barriers: 0,
            kernel,
            rings: (rings.iter())
                .map(|ring| peer.give(ring.number, right_of(ring)))
                .collect::<Result<_>>()?,
            platform,
        };
        steps.done("handles");
        // When the process ends, for whatever reason, no thread of the kernel that waits for
        // a request of one of its threads must wait for ever.
        let watch = Watch::start(child, &[&channel, &control], asked)?;
        steps.done("watch");
        Ok(Self {
            pool: pool.clone(),
            channel,
            control,
            stops,
            bell,
            tie,
            peer,
            input,
            start,
            watch,
            pid,
            answers: Answers::new(program.to_path_buf()),
            steps,
        })
    }

    /// The process may be another child's once its program ended ([`Start::empties`]).
    pub fn empties(mut self, empties: bool) -> Self {
        self.start.empties = empties;
        self
    }

    /// The process is an app's, whose program is `program`.
    pub fn of_app(mut self, program: &Program) -> Self {
        self.answers = Answers::of_app(program.file.clone(), program.above.clone());
        self
    }

    /// Keeps `held` until the process has ended.
    pub fn keep(&self, held: Box<dyn Send + Sync>) {
        self.watch.keep(held)
    }

    /// The host's number of the process.
    pub fn host_id(&self) -> u32 {
        self.pid
    }

    /// Has the process be the one whose queue of changes is in `changes_pages` committed, zeroed pages
    /// of the pool from `changes_at`. An error when it is not there any more.
    pub fn begin(mut self, changes_at: u64, changes_pages: u64) -> Result<Guest> {
        // One that waited may have ended, and its last handles still take what is written.
        if locked(self.watch.child()).try_wait()?.is_some() {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let piece = changes_at - changes_at % VIEW;
        if changes_at % VIEW + changes_pages * PAGE > VIEW {
            return Err(std::io::Error::other(
                "a guest process's queue of changes is not inside one piece of the pool",
            ));
        }
        let (handle, made) = (self.pool)
            .piece(piece)
            .ok_or_else(|| std::io::Error::other("the queue's pages are not committed"))?;
        self.start.pool = self.peer.give(handle, Right::MapWrite)?;
        (self.start.changes_at, self.start.changes_pages) = (changes_at, changes_pages);
        (self.input).write_all(self.start.to_line().as_bytes())?;
        self.steps.done("its line");
        let mut pieces = Pieces::default();
        pieces.give(piece, made);
        // Nobody answers for a process that ended, whoever has this one still.
        self.watch.keep(self.answers.end_with());
        Ok(Guest {
            steps: self.steps.text,
            channel: self.channel,
            changes: Changes::new(self.pool, changes_at, changes_pages),
            peer: Arc::new(self.peer),
            pid: self.pid,
            own_at: self.start.own_at,
            pool_at: self.start.pool_at,
            block: self.start.block.all.clone(),
            pieces: Mutex::new(pieces),
            rested: AtomicU64::new(0),
            rested_files: AtomicU64::new(0),
            waits: Mutex::default(),
            next_made: Condvar::new(),
            away: Mutex::default(),
            answers: self.answers,
            _left: None,
            _tie: self.tie,
            control: Controls::new(self.control, self.watch.child().clone()),
            stops: self.stops,
            _bell: self.bell,
            watch: self.watch,
        })
    }
}

impl Guest {
    /// Starts `program`, the host process of a guest process, over `pool`. The process's
    /// queue of changes is in `changes_pages` committed, zeroed pages of the pool from
    /// `changes_at`.
    ///
    /// The process is given handles of its own to the piece of the pool that holds its queue,
    /// to its first thread's channel and to its line of stops, and inherits none but its input and
    /// outputs. It maps no other piece of the pool until it is given one through its queue. Its
    /// first thread then sends [`dsx_syscall::Request::Start`] and waits for its registers.
    ///
    /// `kernel` is [`Start::kernel`].
    ///
    /// `asked` is called whenever a thread asks that was let go ([`Channel::let_go`]), and when
    /// the process ended.
    pub fn start(
        program: &Path,
        pool: &Arc<Pool>,
        changes_at: u64,
        changes_pages: u64,
        kernel: [u64; crate::start::KERNEL],
        asked: &Asked,
    ) -> Result<Self> {
        let changes = (changes_at, changes_pages);
        Self::start_under(None, program, pool, changes, kernel, asked)
    }

    /// [`Guest::start`], where the process is a child of `above`, if there is one, and not of this
    /// process. It ends with this one all the same.
    pub fn start_under(
        above: Option<&Above>,
        program: &Path,
        pool: &Arc<Pool>,
        (changes_at, changes_pages): (u64, u64),
        kernel: [u64; crate::start::KERNEL],
        asked: &Asked,
    ) -> Result<Self> {
        Waiting::start(above, program, pool, asked, kernel, &[], false)?
            .begin(changes_at, changes_pages)
    }

    /// The process, counted in `ends` from when the kernel lets go of it until it ended.
    pub fn counted(mut self, ends: &Arc<Ends>) -> Self {
        let ending = Arc::new(Ending {
            ends: ends.clone(),
            state: AtomicU8::new(Ending::RUNS),
        });
        let runs = {
            let watched = &self.watch.0;
            let ended = locked(&watched.ended);
            if ended.is_none() {
                *locked(&watched.ending) = Some(ending.clone());
            }
            ended.is_none()
        };
        if runs {
            self._left = Some(LetGo(ending));
        }
        self
    }

    /// Reads the bytes of the process's own memory that stand for those from byte `at` of the
    /// pool into `into`. A page the process has not taken yet is there as zeros first, as it would be
    /// when the process takes it.
    pub fn own_read(&self, at: u64, into: &mut [u8]) -> Result<()> {
        let address = self.own_at + at;
        if self.peer.read(address, into).is_err() {
            self.own_pages(at, into.len())?;
            self.peer.read(address, into)?;
        }
        Ok(())
    }

    /// As [`Guest::own_read`], writing `bytes` there.
    pub fn own_write(&self, at: u64, bytes: &[u8]) -> Result<()> {
        let address = self.own_at + at;
        if self.peer.write(address, bytes).is_err() {
            self.own_pages(at, bytes.len())?;
            self.peer.write(address, bytes)?;
        }
        Ok(())
    }

    /// Whether the process has the piece of the pool at `at` whose number is `made`.
    pub fn has_piece(&self, at: u64, made: u64) -> bool {
        self.pieces().made(at) == Some(made)
    }

    /// Gives the process a handle of its own to the piece at `at` of the pool, whose handle here
    /// is `handle` and whose number is `made`, and returns its value there. The process maps
    /// it when it applies the [`dsx_memory::Change::Give`] that carries it, and closes it then:
    /// its view keeps the piece, until the [`dsx_memory::Change::Take`] that follows when the
    /// piece goes or the process uses it no more.
    pub fn give_piece(&self, at: u64, handle: usize, made: u64) -> Result<u64> {
        let right = match self.block.contains(&at) {
            true => Right::MapRead,
            false => Right::MapWrite,
        };
        let theirs = self.peer.give(handle, right)?;
        self.pieces().give(at, made);
        Ok(theirs as u64)
    }

    /// Where each piece of the pool is that the process was given.
    pub fn given(&self) -> Vec<u64> {
        self.pieces().all()
    }

    fn pieces(&self) -> std::sync::MutexGuard<'_, Pieces> {
        self.pieces.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Has the process's own page for byte `at` of the pool be there. One that is keeps what is
    /// in it, so this is the same as the process taking it itself.
    fn own_have(&self, at: u64) -> Result<()> {
        self.own_pages(at, 1)
    }

    /// As [`Guest::own_have`] for every page that has one of the `len` bytes from `at`.
    fn own_pages(&self, at: u64, len: usize) -> Result<()> {
        let first = at / PAGE * PAGE;
        let end = (at + len as u64).div_ceil(PAGE) * PAGE;
        self.peer.commit(self.own_at + first, end - first)
    }

    /// Asks the thread that said `place` in its [`dsx_syscall::Request::Start`] to stop. If
    /// its code runs, it leaves it and says [`dsx_syscall::Request::Stopped`] on its channel;
    /// if it is on its way to the kernel or waits there, that follows the request it makes or
    /// has made. This returns at once, and the thread's request is the news that it stopped.
    ///
    /// It is how the kernel reaches a thread that asks for nothing: to hand it a signal, or
    /// to have it take a change of its address space that another thread made.
    pub fn stop(&self, place: u32) {
        self.stops.stop(place as usize);
    }

    /// Starts another thread of the process and returns its channel. The new thread sends
    /// [`dsx_syscall::Request::Start`] on it and waits for its registers.
    ///
    /// The process is asked on its control channel ([`Control`]).
    pub fn thread(&self) -> Result<Arc<Channel>> {
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        let handles = give(&self.peer, &channel)?;
        self.watch.add(&channel);
        if !self.control.ask(Reply::Spawn(handles)) {
            return Err(std::io::Error::other(
                "the guest process does not take new threads",
            ));
        }
        Ok(channel)
    }

    /// Has the process apply what is queued in [`Guest::changes`] and returns when it did:
    /// the changes then hold for all its threads, also for those whose code runs, which go on
    /// running. `false` when the process is gone, and with it whatever its threads had.
    pub fn settle(&self) -> bool {
        self.control.settle()
    }

    /// Gives the process a handle of its own to the file that this process's `file` names
    /// ([`dsx_memory::FileMemory::handle`]), to read it or to `write` it too, and returns its value
    /// there.
    pub fn give_file(&self, file: u32, write: bool) -> Result<u32> {
        let right = if write {
            Right::MapWrite
        } else {
            Right::MapRead
        };
        // Only the low half of a handle means anything, in a program of either width.
        Ok(self.peer.give(file as usize, right)? as u32)
    }

    /// Takes back what [`Guest::give_file`] gave. The process applied the changes
    /// ([`Guest::settle`]) that detach the last page of the file.
    pub fn take_file(&self, file: u32) {
        self.peer.take(file as usize);
    }

    /// Who asks the host for names and the ways of proxies for the process.
    pub fn answers(&self) -> &Answers {
        &self.answers
    }

    /// The pages that the process holds of files, by its own handles of them, and of the kernel's
    /// memory. It is asked on its
    /// control channel, which is answered also while its compartment rests.
    pub fn held(&self) -> Result<Vec<Held>> {
        let (ours, theirs) = names::pair()?;
        let pipe = self.peer.give(names::value(&theirs), Right::Talk)?;
        // The end comes when the process's own handle is closed, so there is no other.
        drop(theirs);
        if !self.control.ask(Reply::Files(pipe)) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        held::hear(&mut std::fs::File::from(ours))
    }

    /// Has the process hold no page of the files it only reads, until it touches it again. Returns
    /// once it is through with them, or gone.
    pub fn rest_files(&self) -> Result<()> {
        let (ours, theirs) = names::pair()?;
        let pipe = self.peer.give(names::value(&theirs), Right::Talk)?;
        // The end comes when the process's own handle is closed, so there is no other.
        drop(theirs);
        if !self.control.ask(Reply::LetGo(pipe)) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        // It writes nothing: this returns at the end.
        File::from(ours).read(&mut [0]).map(drop)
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

    fn start_steps(&self) -> &str {
        &self.steps
    }

    #[cfg(feature = "settle-dump")]
    fn channels(&self) -> Vec<Arc<Channel>> {
        self.watch.channels()
    }

    fn thread(&self) -> Result<Arc<Channel>> {
        Guest::thread(self)
    }

    fn waits_on(&self, thread: &Arc<Channel>) -> bool {
        let mut waits = locked(&self.waits);
        waits.ended = true;
        let one = waits.made || waits.channel.as_ref().is_some_and(|it| !it.closed());
        if one || thread.closed() || self.control.is_over() {
            return false;
        }
        waits.channel = Some(thread.clone());
        true
    }

    fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
        let channel = {
            let waits = locked(&self.waits);
            // One that is being made is there sooner than another one would be.
            let waits = self.next_made.wait_while(waits, |it| it.made);
            let mut waits = waits.unwrap_or_else(|held| held.into_inner());
            waits.channel.take()?
        };
        // It says so as soon as it is done with the thread that ended. `None` when it went, or the process.
        let said = channel.next()?;
        let Request::Start { place } = said else {
            let said = said.told();
            crate::guests::Process::end(
                self,
                &format!("a thread was told to be the next one, and said {said}"),
            );
            return None;
        };
        // What the last one ran at the end is not the next one's.
        channel.ran();
        #[cfg(feature = "settle-dump")]
        channel.counts_anew();
        Some((channel, place))
    }

    fn makes_next(self: Arc<Self>) {
        {
            let mut waits = locked(&self.waits);
            let one = waits.made || waits.channel.as_ref().is_some_and(|it| !it.closed());
            if std::mem::take(&mut waits.ended) || one || self.control.is_over() {
                return;
            }
            waits.made = true;
        }
        /// Says that nobody makes one any more, also when nobody did.
        struct Made(Arc<Guest>, Option<Arc<Channel>>);
        impl Made {
            fn is(&mut self, channel: Option<Arc<Channel>>) {
                self.1 = channel;
            }
        }
        impl Drop for Made {
            fn drop(&mut self) {
                let mut waits = locked(&self.0.waits);
                waits.made = false;
                waits.channel = self.1.take();
                self.0.next_made.notify_all();
            }
        }
        let mut made = Made(self, None);
        beside(move || {
            let channel = Guest::thread(&made.0).ok();
            made.is(channel);
        });
    }

    fn waits_no_more(&self) -> Option<Arc<Channel>> {
        let waits = locked(&self.waits);
        // One that is being made belongs to the program that ends too, and is there in a moment.
        let waits = self.next_made.wait_while(waits, |it| it.made);
        let mut waits = waits.unwrap_or_else(|held| held.into_inner());
        waits.channel.take()
    }

    fn none_waits(&self) {
        if let Some((channel, _)) = self.waiting() {
            channel.reply(Reply::End);
        }
    }

    fn settle(&self) -> bool {
        Guest::settle(self)
    }

    fn is_told_to_end(&self) -> bool {
        self.control.is_over()
    }

    #[cfg(feature = "settle-dump")]
    fn settle_noting(&self, long: std::time::Duration, note: &dyn Fn(&str)) -> bool {
        self.control.settle_noting(long, note)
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
        locked(self.watch.child()).runs_on();
    }

    fn end_now(&self) {
        super::over(self.watch.child());
        // The child is not locked meanwhile: whoever hears of its end locks it. Its handle stays open as
        // long as this does.
        let process = locked(self.watch.child()).as_raw_handle() as HANDLE;
        // SAFETY: an open handle with every right.
        unsafe { WaitForSingleObject(process, INFINITE) };
    }

    fn on_thread_end(&self, thread: u32) -> Option<Box<dyn Send + Sync>> {
        let end = ThreadEnd::of(&locked(self.watch.child()), thread, &self.stops)?;
        Some(Box::new(end))
    }

    fn doing(&self) -> String {
        self.control.doing()
    }

    fn over(&self) {
        super::over(self.watch.child());
        self.control.over();
    }

    fn stop(&self, place: u32) {
        Guest::stop(self, place)
    }

    fn give_level(&self, level: Level) -> Result<()> {
        self.answers.give_level(level);
        // The child's own handle, which stays this process's as long as the child is held.
        crate::priority::give(locked(&self.watch.0.child).as_handle(), level)
    }

    fn own_read(&self, at: u64, _guest: u64, into: &mut [u8]) -> Result<()> {
        Guest::own_read(self, at, into)
    }

    fn own_write(&self, at: u64, _guest: u64, bytes: &[u8]) -> Result<()> {
        Guest::own_write(self, at, bytes)
    }

    fn own_have(&self, at: u64) -> Result<()> {
        Guest::own_have(self, at)
    }

    fn give_file(&self, file: u32, write: bool) -> Result<u32> {
        Guest::give_file(self, file, write)
    }

    fn files_say_who_writes(&self) -> bool {
        true
    }

    fn held(&self) -> Result<Vec<Held>> {
        Guest::held(self)
    }

    fn rest_files(&self) -> std::io::Result<()> {
        // One that did not run since holds none, and goes on sleeping.
        let rested = self.rested_files.load(Ordering::Relaxed);
        if self.peer.worked().is_some_and(|it| it == rested) {
            return Ok(());
        }
        Guest::rest_files(self)?;
        let worked = self.peer.worked().unwrap_or(0);
        self.rested_files.store(worked, Ordering::Relaxed);
        Ok(())
    }

    fn take_file(&self, file: u32) {
        Guest::take_file(self, file)
    }

    fn holds_piece(&self, pool: &Pool, piece: u64) -> bool {
        (pool.piece(piece)).is_some_and(|(_, made)| self.has_piece(piece, made))
    }

    fn piece_to_give(&self, pool: &Pool, piece: u64) -> Option<(usize, u64)> {
        if piece < pool.len() && pool.piece(piece).is_none() {
            // The kernel committed the pages before it named them; a piece that went since
            // is made again, as the kernel's own touch would.
            let _ = pool.commit(piece, VIEW.min(pool.len() - piece));
        }
        (pool.piece(piece)).filter(|&(_, made)| !self.has_piece(piece, made))
    }

    fn give_piece(&self, piece: u64, handle: usize, made: u64) -> Result<u64> {
        Guest::give_piece(self, piece, handle, made)
    }

    fn give_beside(&self, pool: &Pool, piece: u64) -> Option<u64> {
        if pool.block().is_some_and(|block| block.all.contains(&piece)) {
            return None;
        }
        pool.with_piece(piece, |handle, made| {
            Guest::give_piece(self, piece, handle, made).ok()
        })?
    }

    fn has_any_piece(&self, piece: u64) -> bool {
        self.pieces().made(piece).is_some()
    }

    fn piece_taken(&self, piece: u64) {
        self.pieces().forget(piece)
    }

    fn piece_named(&self, piece: u64, number: u64) {
        self.pieces().name(piece, number)
    }

    fn piece_idle(&self, piece: u64, applied: u64) -> bool {
        self.pieces().idle(piece, applied)
    }

    fn piece_held(&self, piece: u64) {
        self.pieces().hold(piece)
    }

    fn piece_released(&self, piece: u64) -> bool {
        self.pieces().release(piece)
    }

    fn piece_kept(&self, piece: u64) {
        self.pieces().keep(piece)
    }

    fn renewed(&self) {
        self.pieces().renew()
    }

    fn emptied(&self, went: Option<&[u64]>) {
        match went {
            Some(went) => self.pieces().empty(went),
            None => *self.pieces() = Pieces::default(),
        }
    }

    fn drop_old_pieces(&self, pool: &Pool) -> Vec<u64> {
        // Looked up first: whoever gives a piece holds the pool's and then these.
        let now: BTreeMap<u64, u64> = (Guest::given(self).into_iter())
            .filter_map(|at| Some((at, pool.piece(at)?.1)))
            .collect();
        self.pieces().drop_old(|at| now.get(&at).copied())
    }

    fn piece_gone(&self, piece: u64, made: u64) -> bool {
        self.pieces().gone(piece, made)
    }

    fn piece_shut(&self, piece: u64) -> Option<bool> {
        #[cfg(feature = "settle-dump")]
        if dsx_kernel::pressure::pieces_are_told() {
            // As one that is not there: the process is waited for until it let go of it.
            return Some(false);
        }
        (self.pool_at != 0).then(|| self.peer.take_piece(self.pool_at + piece))
    }

    fn rest_pieces(&self) -> usize {
        let worked = self.peer.worked();
        if self.pool_at == 0 || worked.is_some_and(|it| it == self.rested.load(Ordering::Relaxed)) {
            return 0;
        }
        let mut pieces = Guest::given(self);
        // The kernel's code and constants are nobody's to free.
        pieces.retain(|piece| !self.block.contains(piece));
        for piece in &pieces {
            self.peer.rest(self.pool_at + piece, VIEW);
        }
        // What it had worked before: whatever it touched meanwhile is let go of the next time.
        self.rested.store(worked.unwrap_or(0), Ordering::Relaxed);
        pieces.len()
    }

    fn worked(&self) -> Option<u64> {
        self.peer.worked()
    }

    fn put_away(&self, goes_on: &dyn Fn() -> bool) -> Result<(u64, bool)> {
        let worked = self.peer.worked();
        let mut away = self.away.lock().unwrap_or_else(|held| held.into_inner());
        if worked.is_some() && worked == *away {
            return Ok((0, true));
        }
        let (gone, whole) = self.peer.put_all_away(goes_on)?;
        if whole {
            // What it had worked as this began: it may have touched some of it again meanwhile.
            *away = worked;
        }
        Ok((gone, whole))
    }

    fn let_go(&self) -> bool {
        self.stops.apply();
        true
    }

    fn given(&self) -> Vec<u64> {
        Guest::given(self)
    }

    fn socket_said(&self, _place: u32, said: Option<Request>) -> Result<Handing> {
        let theirs = socket_in(said, self.watch.child())?;
        self.peer.take_over(theirs).map(Handing::Made)
    }

    fn forgets_socket(&self, _place: u32) -> Box<dyn FnOnce(Option<Request>) + Send> {
        let peer = self.peer.clone();
        Box::new(move |said| {
            if let Some(Request::Socket(Ok(theirs))) = said {
                peer.take(theirs);
            }
        })
    }

    fn make_socket(&self, kind: Socket, done: Done) {
        // The process is let go of meanwhile when the kernel has no use for it.
        let peer = self.peer.clone();
        self.control.later(move |control| {
            done(control.and_then(|it| it.make(kind, |socket| peer.take_over(socket))));
        });
    }

    fn is_there(&self) -> bool {
        self.control.is_there()
    }

    fn names(&self, datagrams: bool) -> Result<PipeEnd> {
        self.answers.names(datagrams)
    }

    fn proxy(self: Arc<Self>) -> Result<(PipeEnd, Fetch)> {
        self.answers.proxy()
    }
}

/// The process's own handles of `channel`: it sets the event the kernel sleeps on, and sleeps on
/// the other.
/// What a guest's process may do with `ring`. A thread of it that sleeps in a processor's place waits for one.
fn right_of(ring: &Ring) -> Right {
    match ring.is_slept_on {
        true => Right::SetAndWait,
        false => Right::Set,
    }
}

fn give(peer: &Peer, channel: &Channel) -> Result<[usize; 3]> {
    let [call, kernel, caller] = channel.handles();
    Ok([
        peer.give(call, Right::MapWrite)?,
        peer.give(kernel, Right::Set)?,
        peer.give(caller, Right::Wait)?,
    ])
}
