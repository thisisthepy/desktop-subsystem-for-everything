//! What runs inside the host process of a guest process on Windows: each guest thread's code
//! runs in the process's compartment.
//!
//! Two more host threads wait for the kernel's word while every guest thread may be busy
//! with its code: one sleeps on the process's line of stops, since only this process can take
//! a thread out of its compartment, and one on the process's control channel, to start the
//! threads the kernel asks for.

#[path = "inside.rs"]
mod inside;
#[path = "spent.mingw.rs"]
mod spent;

use super::{cannot_run, end_with, live_ahead, word_op, Failure, FAILED};
use crate::aside::Aside;
use crate::ending::host::{all_see, has_ended};
use crate::ending::{Leaving, Within};
use crate::priority::Ahead;
use crate::registers;
use crate::socket::for_kernel;
use crate::Start;
use crate::{held, names, stack};
use dsx_base::{heap, wiped_heap};
use dsx_kernel::spaces::WORD_LOAD;
use dsx_memory::file::Held;
use dsx_memory::{AddressSpace, Change, Changes, Pool, VIEW};
use dsx_syscall::channel::no_way;
use dsx_syscall::channel::Back;
use dsx_syscall::stop as stops;
use dsx_syscall::{Channel, Compartment, Exit, Reply, Request, Stops, Thread, ALL_WENT};
use inside::{Inside, Next};
use spent::{clock, Applying, Asked, Passed, Spent, Timed};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::BufRead;
use std::os::windows::io::{AsHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A host thread runs a guest thread's code in the compartment and waits; what it needs of
/// its own stack is small and does not grow with the guest's. The threads that sleep on the
/// line of stops and on the control channel have the same: they reach the compartment too, and
/// the one who reaches a compartment that rests makes it again. Of 736 threads of a running
/// Android none had used more than 56 KiB. What a thread does not use is address space and no
/// memory.
const HOST_STACK: usize = 256 << 10;

/// What the process ends with when it was asked to, as when the kernel's process ends it.
const ENDED: i32 = 1;

/// How long all threads of the process wait before it gives up its compartment, a few MiB of
/// the computer's memory. It maps only the pieces of the pool it was given, which cost the
/// host page tables for those pieces alone, and keeps them. To make it again takes about
/// 10 ms, so a process that works every few seconds keeps them. That a wait is a long one is
/// nothing that happens: only the time says it, so the wait itself ends once for this, and then
/// goes on for as long as it takes.
const LONG: Duration = Duration::from_secs(30);

/// How long nobody ran the process's code when it gives up a compartment with many processors that nobody uses,
/// while some of its threads go on working. What a user sees move or hears has a thread run more often.
const STILL: Duration = Duration::from_millis(100);

/// The whole life of a guest process's host process, from the line the kernel's process
/// started it with to the status it ends with.
///
/// Or that of who answers names for one ([`crate::answers`]), which has nothing of what follows here.
pub fn main(input: impl BufRead) -> i32 {
    if std::env::args_os().nth(1).as_deref() == Some(OsStr::new(crate::answers::ANSWERS)) {
        return crate::answers::run(input);
    }
    let now = Instant::now();
    // Keeps the initializer in the program: nothing else names it.
    std::hint::black_box(&CRT_STARTS);
    crate::crash::follow_kernel();
    crate::crash::end_with_panics();
    let loaded = loaded_in().map(|loaded| Loaded {
        loaded,
        runtime: CRT_STARTED.get().map(|at| now.duration_since(*at)),
        #[cfg(feature = "settle-dump")]
        made_of: MADE_OF.get().copied(),
    });
    let ready = |kernel: [u64; crate::start::KERNEL], platform: Vec<u64>| begin(&kernel, &platform);
    live_ahead(input, ready, |start, begun| match begun {
        // What it took to begin was over before anybody waited.
        Some(begun) => run(start, begun, (Instant::now(), None)),
        None => {
            let begun = begin(&start.kernel, &start.platform)?;
            run(start, begun, (now, loaded))
        }
    })
}

/// When the C runtime ran its first initializer: the system's loader has mapped the program
/// and the libraries it imports by then, and only the runtimes' own start is left before
/// `main`.
static CRT_STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

extern "C" fn crt_started() {
    let _ = CRT_STARTED.set(Instant::now());
    #[cfg(feature = "settle-dump")]
    let _ = MADE_OF.set(MadeOf::now());
}

/// Run by the C runtime among its initializers, before `main`.
#[used]
#[link_section = ".CRT$XCU"]
static CRT_STARTS: extern "C" fn() = crt_started;

/// How long this process took from its creation to `main`, and the part of it after the C
/// runtime's first initializer.
#[derive(Clone, Copy)]
struct Loaded {
    loaded: Duration,
    runtime: Option<Duration>,
    #[cfg(feature = "settle-dump")]
    made_of: Option<MadeOf>,
}

/// What the time until the first initializer was, for a kernel made to be tested.
#[cfg(feature = "settle-dump")]
#[derive(Clone, Copy)]
struct MadeOf {
    /// From the process's creation to its first thread's: what the host did before any of the
    /// process's own code could run.
    before: Duration,
    /// The cycles the thread was on a processor for since: the rest it waited.
    cycles: u64,
    /// The pages that were made or mapped for it, and those it read from a disk with them.
    faults: u32,
}

#[cfg(feature = "settle-dump")]
static MADE_OF: std::sync::OnceLock<MadeOf> = std::sync::OnceLock::new();

#[cfg(feature = "settle-dump")]
impl MadeOf {
    /// Asked on the process's first thread.
    fn now() -> Self {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetThreadTimes,
        };
        use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
        // SAFETY: plain values, for which zeros are values, and calls that fill them, of this
        // process's own pseudo handles. What a call that fails leaves is 0.
        unsafe {
            let mut times: [[FILETIME; 4]; 2] = std::mem::zeroed();
            let [[made, a, b, c], [thread, d, e, f]] = &mut times;
            GetProcessTimes(GetCurrentProcess(), made, a, b, c);
            GetThreadTimes(GetCurrentThread(), thread, d, e, f);
            let at =
                |of: &FILETIME| u64::from(of.dwHighDateTime) << 32 | u64::from(of.dwLowDateTime);
            let before = Duration::from_nanos(at(thread).saturating_sub(at(made)) * 100);
            let mut cycles = 0;
            QueryThreadCycleTime(GetCurrentThread(), &mut cycles);
            let mut memory: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            let len = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, len);
            Self {
                before,
                cycles,
                faults: memory.PageFaultCount,
            }
        }
    }
}

/// The names of the libraries in this process now, also of any that another program of the host
/// put there.
#[cfg(feature = "settle-dump")]
fn libraries() -> String {
    use windows_sys::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleBaseNameW};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut modules = [std::ptr::null_mut(); 64];
    let mut needed = 0;
    // SAFETY: the call writes as many handles as the length says, and how many bytes it has.
    let told = unsafe {
        K32EnumProcessModules(
            GetCurrentProcess(),
            modules.as_mut_ptr(),
            size_of_val(&modules) as u32,
            &mut needed,
        )
    };
    let count = (needed as usize / size_of::<usize>()).min(modules.len());
    (modules.iter().take(if told == 0 { 0 } else { count }))
        .map(|&module| {
            let mut name = [0; 64];
            // SAFETY: the module is this process's, and the name has as many units as said.
            let len = unsafe {
                K32GetModuleBaseNameW(GetCurrentProcess(), module, name.as_mut_ptr(), 64)
            };
            String::from_utf16_lossy(&name[..len as usize])
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// How long this process took from its creation to its own first instruction: the system's
/// loader, the libraries it loads and the runtime's start. `None` when the system does not say.
fn loaded_in() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let none = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (none, none, none, none);
    // SAFETY: four times to write, of this process's own pseudo handle.
    let told = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if told == 0 {
        return None;
    }
    let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    // The system counts in 100 ns from 1601, the clock from 1970.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let now = (now.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    Some(Duration::from_nanos(now.checked_sub(created)? * 100))
}

/// What the first thread's start took on this side, up to its first word to the kernel.
struct Steps {
    loaded: Option<Loaded>,
    line: Duration,
    pool: Duration,
    channels: Duration,
    compartment: Duration,
    threads: Duration,
}

impl Steps {
    /// Said once the kernel answered the first word, so that saying it costs the kernel nothing.
    fn say(&self, seat: Duration, processor: Duration) {
        if !cfg!(feature = "settle-dump") {
            return;
        }
        let us = |step: Duration| step.as_micros();
        eprintln!(
            "guest process {}: to its first word, loader {}, start line {} us, pool {} us, \
             channels {} us, compartment {} us, threads {} us, seat {} us; then its processor {} us",
            std::process::id(),
            self.loaded.map_or_else(
                || "unknown".to_string(),
                |it| match it.runtime {
                    // Created to the first initializer: the time it waited to be resumed, the
                    // system's loader and the libraries it imports; then the runtimes' start.
                    Some(runtime) => format!(
                        "{} us (system {} us, runtime {} us)",
                        us(it.loaded),
                        us(it.loaded.saturating_sub(runtime)),
                        us(runtime)
                    ),
                    None => format!("{} us", us(it.loaded)),
                }
            ),
            us(self.line),
            us(self.pool),
            us(self.channels),
            us(self.compartment),
            us(self.threads),
            us(seat),
            us(processor),
        );
        #[cfg(feature = "settle-dump")]
        if let Some(it) = self.loaded.and_then(|loaded| loaded.made_of) {
            eprintln!(
                "guest process {}: its loader's part: {} us before its first thread was made, then \
                 {} thousand cycles on a processor and {} faults; its libraries: {}",
                std::process::id(),
                us(it.before),
                it.cycles / 1000,
                it.faults,
                libraries()
            );
        }
    }
}

/// What the threads of a guest process share.
struct Process {
    compartment: Arc<Compartment>,
    /// The address space, and the queue the kernel's changes to it come through. A thread
    /// takes the queued changes and applies them under the one lock, so they are applied in
    /// the order the kernel made them.
    /// Threads that the kernel or the guest waits for have it first.
    memory: Aside<(AddressSpace, Arc<Changes>)>,
    /// The same queue, for a thread that only asks whether there is anything to apply.
    queue: RwLock<Arc<Changes>>,
    /// The threads that run the guest's code, by their places in the compartment.
    seated: Mutex<BTreeMap<usize, Seated>>,
    /// The kernel's memory, which holds the queue of a next program.
    pool: Arc<Pool>,
    /// Where it is in the kernel's process ([`Start::kernel`]).
    kernel: [u64; crate::start::KERNEL],
    /// As [`crate::Start::files_end`].
    files_end: u64,
    /// What each thread rings when it asks that the kernel's process let go.
    bell: usize,
    /// What the kernel's processors sleep on ([`Start::rings`]).
    rings: Box<[usize]>,
    /// The host had no memory for a page of the process's own, and no thread told the kernel yet.
    refused: AtomicBool,
    /// What applying them was made of, in a build that says where the time goes.
    applying: Mutex<Applying>,
    /// Where the time of its threads that ended went, in such a build.
    spent: Mutex<Spent>,
    /// What it lets go of in its heap is overwritten since before it had anything of a guest's
    /// ([`Start::empties`]).
    empties: bool,
    /// The stacks of the threads that stay when the program is another one, but for the program's own.
    stay: Mutex<Vec<stack::Whose>>,
    /// Its threads that the kernel began after the first, until they ended, where another program may come.
    began: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// The process's own first thread, and whether it ended as a thread of the guest's.
    first: std::thread::ThreadId,
    first_over: (Mutex<bool>, Condvar),
    /// The way of its threads out of the kernel's work, once it is to end.
    leaving: Leaving,
}

/// A thread that runs the guest's code, as the one that stops it reaches it.
struct Seated {
    thread: OwnedHandle,
    /// It was made to run ahead ([`Ahead::other`]), until the kernel's answer to its request.
    ahead: Arc<AtomicBool>,
    within: Arc<Within>,
    door: Arc<AtomicU64>,
}

/// What [`Seat::door`] is before the thread's calls enter the kernel's code.
const NO_DOOR: u64 = u64::MAX;

/// A thread's place among the [`Process::seated`] ones, until the thread is done.
struct Seat<'a> {
    process: &'a Process,
    place: usize,
    ahead: Arc<AtomicBool>,
    /// Whether it is in the compartment, or left it for a piece of the kernel's memory that the kernel's
    /// work there needs.
    within: Arc<Within>,
    /// Where in the kernel's memory the word is that says where the thread is, or [`NO_DOOR`]: for whoever
    /// hands over what it was at once it is gone.
    door: Arc<AtomicU64>,
}

impl Seat<'_> {
    /// The kernel has the thread's request and answered it: nothing waits for the thread more.
    fn over(&self) {
        if self.ahead.load(Ordering::Acquire) {
            self.ahead.store(false, Ordering::Release);
            Ahead::over();
        }
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.process.seated().remove(&self.place);
        // Nobody waits for a thread that is done, nor for one that failed.
        self.process.leaving.is_out(&self.within);
    }
}

impl Process {
    fn seated(&self) -> MutexGuard<'_, BTreeMap<usize, Seated>> {
        self.seated.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The calling thread runs the guest's code at `place` from now on.
    fn seat(&self, place: usize) -> std::io::Result<Seat<'_>> {
        // SAFETY: the handle stands for the calling thread, for as long as this runs.
        let current = unsafe {
            use windows_sys::Win32::System::Threading::GetCurrentThread;
            BorrowedHandle::borrow_raw(GetCurrentThread() as _)
        };
        let ahead = Arc::new(AtomicBool::new(false));
        let within = Arc::new(Within::default());
        let door = Arc::new(AtomicU64::new(NO_DOOR));
        let seated = Seated {
            thread: current.try_clone_to_owned()?,
            ahead: ahead.clone(),
            within: within.clone(),
            door: door.clone(),
        };
        self.seated().insert(place, seated);
        Ok(Seat {
            process: self,
            place,
            ahead,
            within,
            door,
        })
    }

    /// Has every thread be done with what it does of the kernel's work, and lets none begin more. A
    /// thread that is not among the seated ones calls this, and ends the process then.
    fn finish(&self) {
        if !self.leaving.begin(all_see) {
            self.stays_out();
        }
        let seated: Vec<_> = (self.seated().iter())
            .map(|(&place, seated)| (place, seated.within.clone()))
            .collect();
        let mut threads = Vec::new();
        for (place, within) in seated {
            if !within.is() {
                continue;
            }
            match self.stop(place) {
                Ok(()) => threads.push(within),
                // It never says that it is out. The kernel's process sees what it was at.
                Err(error) => eprintln!("a thread of a guest process cannot be stopped: {error}"),
            }
        }
        self.leaving.wait(&threads);
    }

    /// A thread of the process ended. Unless it did so by itself, this hands over what it was at in the
    /// kernel's code, and the process leaves: its program cannot go on without the thread.
    fn lost(&self) {
        let gone: Vec<_> = (self.seated().iter())
            .filter(|(_, seated)| has_ended(&seated.thread))
            .map(|(&place, seated)| (place, seated.within.clone(), seated.door.clone()))
            .collect();
        if gone.is_empty() {
            return;
        }
        for (place, within, door) in gone {
            eprintln!("a thread of a guest process was ended by something of the host's");
            // One that was not in its compartment may have had what every other thread here needs, the
            // heap too. The kernel's process sees what each of them was at.
            if !matches!(
                inside::takes_over(self, place, door.load(Ordering::Acquire)),
                Ok(true)
            ) {
                crate::ended::now(ENDED);
            }
            self.leaving.is_out(&within);
        }
        self.finish();
        crate::ended::now(ENDED)
    }

    /// Ends the process for `error`, once the threads that did not fail finished the kernel's work. A panic
    /// and an exception do not wait for that: whoever failed so may hold what the others need for it.
    fn fails(&self, error: Failure) -> ! {
        cannot_run(&error);
        self.finish();
        crate::crash::leave(FAILED)
    }

    /// The calling thread runs nothing more: another one ends the process.
    fn stays_out(&self) -> ! {
        loop {
            std::thread::park();
        }
    }

    /// Takes the thread at `place` out of its code. The kernel's processor waits for it to say
    /// so, so it runs ahead until then where its process is a low one.
    fn stop(&self, place: usize) -> Result<(), dsx_syscall::Error> {
        if let Some(seated) = self.seated().get(&place) {
            if Ahead::other(seated.thread.as_handle()) {
                seated.ahead.store(true, Ordering::Release);
            }
        }
        self.compartment.stop(place)
    }

    fn applying(&self) -> MutexGuard<'_, Applying> {
        self.applying
            .lock()
            .unwrap_or_else(|held| held.into_inner())
    }

    fn spent(&self) -> MutexGuard<'_, Spent> {
        self.spent.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Takes in where the time of a thread that ends went.
    fn ended(&self, thread: &Spent) {
        if cfg!(feature = "settle-dump") {
            self.spent().join(thread);
        }
    }

    /// Says where the time of the threads that ended went, as the process ends.
    fn say(&self) {
        if !cfg!(feature = "settle-dump") {
            return;
        }
        // Not under the other lock: a thread that applies changes takes that one inside this.
        let pieces = {
            let memory = self.memory.first();
            self.pool.shown_pieces() + memory.0.file_views()
        };
        self.spent().say(&self.applying(), pieces);
    }

    /// Keeps in mind that `space` has a page left out as the host refused memory for it, for the
    /// next thread that touches one.
    fn note_refused(&self, space: &mut AddressSpace) {
        if space.take_refused() {
            self.refused.store(true, Ordering::Release);
        }
    }

    /// `request` as the kernel is to hear it: a touch may be of the page that was left out.
    fn told(&self, request: Request) -> Request {
        match request {
            Request::Memory {
                address,
                write,
                execute,
            } if self.refused.swap(false, Ordering::AcqRel) => Request::Refused {
                address,
                write,
                execute,
            },
            request => request,
        }
    }

    /// The pages of files and of the kernel's memory that the process holds.
    fn held(&self) -> Vec<Held> {
        let mut held = self.pool.held_pieces();
        let mut done = None;
        loop {
            // Whoever applies changes waits for a few views at most.
            let memory = self.memory.last();
            done = memory.0.held_files(done, &mut held);
            if done.is_none() {
                return held;
            }
        }
    }

    /// Says what the process has of its own for the guest's: what its heap is made of, for a kernel
    /// made to be tested. What its threads' stacks have the host tells whoever asks for them.
    #[cfg(feature = "settle-dump")]
    fn say_own(&self) {
        let (ranges, bytes) = {
            let memory = self.memory.last();
            (memory.0.ranges(), memory.0.range_bytes())
        };
        let takes = self.compartment.takes();
        let (blocks, heap) = heap::takes();
        eprintln!(
            "resident: guest process {}: {ranges} ranges in {bytes} bytes, page tables {} KiB and \
             folded {} bytes, registers of {} threads {} bytes; the heap's blocks {} KiB of {} KiB",
            std::process::id(),
            takes.tables >> 10,
            takes.folded,
            takes.waiting,
            takes.registers,
            blocks >> 10,
            heap >> 10,
        );
    }

    /// Has the process hold no pages of the files it only reads, for as long as `goes_on` says so.
    /// Its code may run meanwhile, and has a page back as it touches it.
    fn rest_files(&self, goes_on: impl Fn() -> bool) {
        let mut done = None;
        while goes_on() {
            let memory = self.memory.last();
            done = memory.0.rest_files(done);
            if done.is_none() {
                return;
            }
        }
    }

    /// Whether every change that the kernel queued holds for a thread that is about to run its code. It
    /// need not have the lock then: whoever has it may still wait for threads that ran before, and says
    /// to the kernel only after that wait that the changes are applied.
    fn caught_up(&self) -> bool {
        (self.queue.read().unwrap_or_else(|held| held.into_inner())).hold()
    }

    /// Whether something that the kernel queued is to be applied by this thread, or it can go on without.
    fn is_behind(&self) -> bool {
        (self.queue.read().unwrap_or_else(|held| held.into_inner())).behind()
    }

    /// Whether pages of the process's own that the program has no more are yet to go back to the host.
    fn owes_pages(&self) -> bool {
        !(self.queue.read().unwrap_or_else(|held| held.into_inner())).drops_applied()
    }

    /// Waits until every other thread that the kernel began is over, each of which it told to end: what
    /// they had on their stacks and in their places is gone then, or can be wiped. Whether there were any.
    fn alone(&self) -> bool {
        let me = std::thread::current().id();
        let first = me == self.first;
        if !first {
            let (over, told) = &self.first_over;
            let mut over = over.lock().unwrap_or_else(|held| held.into_inner());
            while !*over {
                over = told.wait(over).unwrap_or_else(|held| held.into_inner());
            }
        }
        let mut began = self.began.lock().unwrap_or_else(|held| held.into_inner());
        let (mine, others): (Vec<_>, Vec<_>) =
            (began.drain(..)).partition(|it| it.thread().id() == me);
        *began = mine;
        drop(began);
        let any = !first || !others.is_empty();
        for other in others {
            // One that panicked is over too.
            let _ = other.join();
        }
        any
    }

    /// The process's own first thread ended as one of the guest's, and stays for as long as the process.
    fn first_ends(&self) -> std::io::Result<()> {
        // Before it is said: whoever waits for that wipes its stack.
        self.stays()?;
        let (over, told) = &self.first_over;
        *over.lock().unwrap_or_else(|held| held.into_inner()) = true;
        told.notify_all();
        Ok(())
    }

    /// The calling thread stays for the next child's program ([`Process::empty`]).
    fn stays(&self) -> std::io::Result<()> {
        if self.empties {
            let mut stay = self.stay.lock().unwrap_or_else(|held| held.into_inner());
            stay.push(stack::Whose::mine()?);
        }
        Ok(())
    }

    /// Lets go of all that was the program's, whose last thread this was, but for what this thread's
    /// stack still has: its registers, its address space with its own memory in it, every piece of the
    /// kernel's memory that may have something of the program's, those that hold a byte of `kept` too,
    /// and the page tables. The kernel is done with the program and queues nothing more.
    ///
    /// Returns how many of the pieces that the kernel knows of went, which are named in the channel
    /// ([`Request::Emptied`]).
    #[inline(never)]
    fn empty(
        &self,
        thread: &mut Thread<'_>,
        channel: &Channel,
        kept: &[u64],
    ) -> Result<u64, Failure> {
        if !self.empties {
            return Err("the kernel asked a process to empty itself that is one program's".into());
        }
        let others = self.alone();
        let _awake = self.compartment.awake()?;
        thread.begin_anew(registers::START, registers::START)?;
        if others {
            thread.blanks_others()?;
        }
        let mut memory = self.memory.first();
        let none = Arc::new(Changes::none());
        self.next_queue(&none);
        let old = std::mem::replace(&mut memory.1, none);
        let mut went = Vec::new();
        for change in old.take() {
            // What the kernel's code attached goes with all the rest.
            memory.0.note_left(&*self.compartment, &change);
            match change {
                // It was made for this process, which never came to take it.
                Change::Give { at, handle, .. } => {
                    // SAFETY: the kernel's process made the handle for this process alone, and only the
                    // change names it.
                    drop(unsafe { OwnedHandle::from_raw_handle(handle as _) });
                    went.push(at);
                }
                // Another may have been given in its place, which is named then.
                Change::Take { at } => went.push(at),
                _ => {}
            }
        }
        // It lies in one of the pieces that go.
        drop(old);
        let gone = memory
            .0
            .empty(&*self.compartment, &[kept, &went].concat())?;
        went.extend(gone);
        went.sort_unstable();
        went.dedup();
        self.refused.store(false, Ordering::Release);
        self.compartment.shed()?;
        channel.forget();
        let numbers: Option<Vec<u32>> = (went.iter())
            .map(|&at| u32::try_from(at / VIEW).ok())
            .collect();
        let named = numbers.map_or(ALL_WENT, |numbers| channel.leave_pieces(&numbers));
        if named == ALL_WENT {
            // More than can be named: none stays then.
            memory.0.lets_go_of_all(&*self.compartment)?;
        }
        Ok(named)
    }

    /// Overwrites what the stacks of the threads that stay still have of calls that are over, and gives
    /// the host back what the process keeps and does not use.
    #[inline(never)]
    fn wipe(&self) -> std::io::Result<()> {
        let stay = self.stay.lock().unwrap_or_else(|held| held.into_inner());
        stack::wipe(&stay)?;
        heap::give_back();
        Ok(())
    }

    /// The queue of the next program is `changes`, for which the lock is held.
    fn next_queue(&self, changes: &Arc<Changes>) {
        // The kernel's code has no way to the page tables on ARM64 yet.
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the only thread there is is this one, and the queue stays until the next one is given here.
        unsafe {
            self.compartment.count_visits(changes.visits())
        };
        *(self.queue.write()).unwrap_or_else(|held| held.into_inner()) = changes.clone();
    }

    /// Nothing that the kernel queued is applied while this is held.
    fn still(&self) -> impl Sized + '_ {
        self.memory.first()
    }

    /// As [`Process::apply`], for the thread of `channel` between two runs of its code.
    fn applies(&self, channel: &Channel) -> Result<(), Failure> {
        spent::cycled(channel, spent::On::Running);
        self.apply()?.tell(channel);
        spent::cycled(channel, spent::On::Applying);
        Ok(())
    }

    /// Whether the kernel's code in the compartment is to hear of a thread's touches: not while one is to
    /// tell the kernel that the host refused memory.
    fn hears_touches(&self) -> bool {
        !self.refused.load(Ordering::Acquire)
    }

    /// Applies the changes the kernel queued, for code that runs or is about to.
    fn apply(&self) -> Result<Passed, Failure> {
        let began = clock();
        let _awake = self.compartment.awake()?;
        self.apply_as_it_is(began)
    }

    /// Has the compartment take up what came of the kernel's memory for its code, for which the lock of
    /// `space` is held: the thread that asked for it touches it next.
    fn take_up(&self, space: &mut AddressSpace) {
        let came = space.came();
        if !came.is_empty() && self.compartment.has_place_for_kernel() {
            // SAFETY: the lock is held, and the process was given the pieces just now.
            unsafe { inside::host::take_up(&self.compartment, &self.pool, &came) };
        }
    }

    /// Applies the changes the kernel queued, whether the process's code is to run or not. A
    /// compartment that rests goes on resting: the changes hold for it when it is made again.
    /// `began` is when it was asked for, in a build that says where the time goes.
    fn apply_as_it_is(&self, began: Option<Instant>) -> Result<Passed, Failure> {
        let mut memory = self.memory.first();
        let (space, changes) = &mut *memory;
        // Whoever else applies changes waits for this, and the kernel for them.
        let _ahead = (changes.written() != changes.applied())
            .then(Ahead::now)
            .flatten();
        if !cfg!(feature = "settle-dump") {
            let applied = changes.apply_after(|taken, asked| {
                let applied = space.apply_after(&*self.compartment, taken, asked);
                // Before a thread that has no need of the lock may touch such a page.
                self.note_refused(space);
                applied
            });
            space.tell_idle(changes);
            applied?;
            self.take_up(space);
            return Ok(Passed::default());
        }
        let locked = clock();
        let timed = Timed::new(&self.compartment);
        let (mut count, mut let_go, mut last) = (0, 0, None);
        let mut own = spent::Given::default();
        let applied = changes.apply_after(|taken, asked| {
            let counted = taken.inspect(|change| {
                count += 1;
                let_go += u64::from(matches!(change, Change::Take { .. }));
                if let Change::MapOwn { guest, pages, .. } = change {
                    spent::given(*guest, *pages, &mut own);
                }
                last = Some(*change);
            });
            let applied = space.apply_after(&timed, counted, asked);
            self.note_refused(space);
            applied
        });
        let named = space.tell_idle(changes);
        if let Some(began) = began.filter(|began| began.elapsed() >= Duration::from_secs(1)) {
            let (what, took) = timed.longest();
            eprintln!(
                "settle: process {} applied {count} changes after {:?}, with the lock after {:?}; \
                 the last was {last:?}, and {what} took {took:?} at once",
                std::process::id(),
                began.elapsed(),
                locked.map(|at| at - began)
            );
        }
        if applied.is_ok() {
            self.take_up(space);
        }
        let passed = self.applying().applied(began, locked, count, timed);
        applied?;
        Ok(passed.with_pieces(named, let_go).with_own(own))
    }
}

/// A process with a compartment and nothing of a guest's in it: all that is the same for each.
struct Begun {
    compartment: Arc<Compartment>,
    /// The thread that makes the compartment, and is the control's after that.
    controls: std::sync::mpsc::SyncSender<(Arc<Process>, Arc<Channel>)>,
    took: Duration,
}

fn begin(kernel: &[u64; crate::start::KERNEL], platform: &[u64]) -> Result<Begun, Failure> {
    let step = Instant::now();
    if !Compartment::know(platform) {
        return Err("the kernel's process says of this computer what no compartment has".into());
    }
    // The kernel waits for the first thread's word before it goes on with the guest process that
    // started this one, and that word needs no partition, which takes the host longer than all
    // the rest here: another thread makes it from the start, and is the control's after that, for
    // the threads the kernel starts after the first. It says it waits, and the kernel's answer is
    // the next thread to start.
    let compartment = Arc::new(inside::compartment(kernel)?);
    let made = compartment.clone();
    let (controls, controlled) = std::sync::mpsc::sync_channel::<(Arc<Process>, Arc<Channel>)>(1);
    std::thread::Builder::new()
        .name("threads".into())
        .stack_size(HOST_STACK)
        .spawn(move || {
            Ahead::always();
            let making = Instant::now();
            if let Err(error) = made.awake() {
                cannot_run(&error);
                crate::crash::leave(FAILED)
            }
            if cfg!(feature = "settle-dump") {
                eprintln!(
                    "guest process {}: compartment made in {} us, while the kernel went on",
                    std::process::id(),
                    making.elapsed().as_micros()
                );
            }
            // To make the partition took more of the stack than all that comes.
            stack::give_back();
            // Nothing comes when the process cannot start: its first thread says why and ends it.
            if let Ok((process, control)) = controlled.recv() {
                control_loop(&process, &control)
            }
        })?;
    Ok(Begun {
        compartment,
        controls,
        took: step.elapsed(),
    })
}

fn run(
    start: Start,
    begun: Begun,
    (entered, loaded): (Instant, Option<Loaded>),
) -> Result<i32, Failure> {
    let Begun {
        compartment,
        controls,
        took: compartment_took,
    } = begun;
    let line = entered.elapsed().saturating_sub(compartment_took);
    let step = Instant::now();
    // Before anything of a guest's comes.
    let empties = start.empties && wiped_heap::begin();
    // SAFETY: the kernel's process made these handles for this process alone, and nothing
    // else here uses them.
    let pool = unsafe {
        let mut pool = inside::host::pool(start.pool_at, start.pool_len, &start.kernel)?;
        if !start.block.all.is_empty() {
            pool = pool.with_block(start.block.clone())?;
        }
        // The piece that holds the queue is the first one the process has; the queue gives it
        // the others.
        pool.give(start.changes_at - start.changes_at % VIEW, start.pool)?;
        // The pool has all addresses of the kernel's memory for as long as the process lives, and a piece
        // that goes leaves its own reserved.
        compartment.shares_kernel(pool.address(0));
        Arc::new(pool)
    };
    let pool_took = step.elapsed();
    let step = Instant::now();
    // SAFETY: as for the pool.
    let (channel, control, stops) = unsafe {
        (
            Channel::open(start.channel, Channel::SPIN)?,
            Arc::new(Channel::open(start.control, Channel::SPIN)?),
            Stops::open(start.stops)?,
        )
    };
    // SAFETY: the kernel's process made the handle for this process, which never closes it.
    unsafe { channel.rings(start.bell) };
    let channels = step.elapsed();
    let step = Instant::now();
    let changes = Changes::new(pool.clone(), start.changes_at, start.changes_pages);
    let changes = Arc::new(changes);
    let process = Arc::new(Process {
        compartment,
        memory: Aside::new((
            AddressSpace::with_own(pool.clone(), (start.own_at != 0).then_some(start.own_at)),
            changes.clone(),
        )),
        queue: RwLock::new(changes),
        seated: Mutex::default(),
        pool,
        kernel: start.kernel,
        files_end: start.files_end,
        bell: start.bell,
        rings: start.rings.into(),
        refused: AtomicBool::new(false),
        applying: Mutex::default(),
        spent: Mutex::default(),
        empties,
        stay: Mutex::default(),
        began: Mutex::default(),
        first: std::thread::current().id(),
        first_over: Default::default(),
        leaving: Leaving::default(),
    });
    process.next_queue(&process.memory.first().1);
    // It sleeps on the line of stops, since only this process can take a thread out of its
    // compartment, and lets go of memory the kernel is done with while every guest thread waits:
    // the host has a piece of the pool back only when no process has it any more. The thread
    // lives as long as the process: it has no end of its own to wait for.
    let asked = process.clone();
    let told = control.clone();
    std::thread::Builder::new()
        .name("stops".into())
        .stack_size(HOST_STACK)
        .spawn(move || {
            Ahead::always();
            if let Err(error) = asked.stays() {
                cannot_run(&error);
                crate::crash::leave(FAILED)
            }
            loop {
                let stops::Asked {
                    places,
                    apply,
                    leave,
                    lost,
                } = stops.next();
                if lost {
                    asked.lost();
                }
                if leave {
                    asked.finish();
                    crate::ended::now(ENDED);
                }
                for place in places {
                    if let Err(error) = asked.stop(place) {
                        // The kernel waits to hear from a thread that this process cannot stop.
                        asked.fails(error.into())
                    }
                }
                if apply {
                    let applied = asked.apply_as_it_is(clock());
                    asked.compartment.fold();
                    match applied {
                        Ok(passed) => {
                            spent::because(spent::For::Aside);
                            passed.tell(&told)
                        }
                        Err(error) => asked.fails(error),
                    }
                }
            }
        })?;
    controls
        .send((process.clone(), control))
        .map_err(|_| "the thread that waits for the kernel's word is gone")?;
    let steps = Steps {
        loaded,
        line,
        pool: pool_took,
        channels,
        compartment: compartment_took,
        threads: step.elapsed(),
    };
    // The process ends when the kernel says so, on whichever thread it says it, or lets go of
    // it. Until then the first thread is a thread like the others, and may end before them;
    // this thread then waits for the end.
    ends(&process, thread(&process, channel, Some(steps)));
    if let Err(error) = process.first_ends() {
        process.fails(error.into())
    }
    loop {
        std::thread::park();
    }
}

/// As [`end_with`]. When a thread failed, the others finish the kernel's work first.
fn ends(process: &Process, ended: Result<Option<i32>, Failure>) {
    match ended {
        Err(error) => process.fails(error),
        ended => end_with(ended),
    }
}

/// The control's thread, from when the compartment is made: it waits for the kernel's word.
fn control_loop(starts: &Arc<Process>, control: &Channel) -> ! {
    if let Err(error) = starts.stays() {
        cannot_run(&error);
        crate::crash::leave(FAILED)
    }
    loop {
        let started = match control.request(Request::Spawned) {
            Some(Reply::Spawn(handles)) => spawn(starts, handles),
            // The kernel took something away while a thread of the process runs its code.
            // The thread is taken out of the compartment to forget it, and goes on.
            Some(Reply::Apply) => starts.apply().map(|passed| {
                spent::because(spent::For::Aside);
                passed.tell(control);
                control.request(Request::Applied);
            }),
            Some(Reply::Socket(kind)) => {
                // The kernel's process has the handle with that.
                let made = for_kernel(kind);
                control.request(Request::Socket(
                    made.map_err(|error| error.raw_os_error().unwrap_or_default()),
                ));
                Ok(())
            }
            Some(Reply::Files(pipe)) => {
                tell_held(starts, pipe);
                Ok(())
            }
            Some(Reply::LetGo(pipe)) => {
                let_go(starts, pipe);
                Ok(())
            }
            Some(other) => Err(format!("the kernel asked the control for {other:?}").into()),
            // The kernel's process is gone: there is nothing this process can do alone.
            None => crate::crash::leave(FAILED),
        };
        if let Err(error) = started {
            starts.fails(error)
        }
    }
}

/// Says over `pipe` which pages of files and of the kernel's memory the process holds, on a thread
/// that ends with it: the kernel may want the control's meanwhile. The kernel's side sees the end
/// at once when there is no such thread.
fn tell_held(process: &Arc<Process>, pipe: usize) {
    // SAFETY: the kernel's process gave this process the handle, for this alone.
    let mut pipe = unsafe { names::open(pipe) };
    let process = process.clone();
    let _ = std::thread::Builder::new()
        .name("files".into())
        .stack_size(HOST_STACK)
        .spawn(move || {
            let told = held::tell(&process.held(), &mut pipe);
            // Whoever asked has the answer by the end of the pipe, and does not wait for this.
            drop(pipe);
            #[cfg(feature = "settle-dump")]
            process.say_own();
            told
        });
}

/// Has the process hold no page of the files it only reads, on a thread that ends with it: the
/// kernel may want the control's meanwhile. The end of `pipe` says that it is through. Without such a
/// thread the end comes at once, and the process keeps the pages until it rests.
fn let_go(process: &Arc<Process>, pipe: usize) {
    // SAFETY: the kernel's process gave this process the handle, for this alone.
    let pipe = unsafe { names::open(pipe) };
    let process = process.clone();
    let _ = std::thread::Builder::new()
        .name("files let go".into())
        .stack_size(HOST_STACK)
        .spawn(move || {
            process.rest_files(|| true);
            drop(pipe);
        });
}

/// Starts the guest thread whose channel the kernel's process made these handles of.
fn spawn(process: &Arc<Process>, handles: [usize; 3]) -> Result<(), Failure> {
    // SAFETY: the kernel's process made these handles for this process's new thread, and
    // nothing else here uses them.
    let channel = unsafe { Channel::open(handles, Channel::SPIN)? };
    // SAFETY: as for the first thread's: the handle stays open for as long as the process is there.
    unsafe { channel.rings(process.bell) };
    let own = process.clone();
    let began = std::thread::Builder::new()
        .stack_size(HOST_STACK)
        .spawn(move || ends(&own, thread(&own, channel, None)))?;
    if process.empties {
        let mut all = process
            .began
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        // The host keeps something of one that ended for as long as this does.
        all.retain(|one| !one.is_finished());
        all.push(began);
    }
    Ok(())
}

/// How the kernel ends what a thread runs.
enum Over {
    /// The thread ends, and with a status the whole process.
    Thread(Option<i32>),
    /// The thread ends, and the host's thread is to be the process's next one ([`Reply::Again`]).
    Next,
    /// The program ended, and the process waits for the next child's ([`Reply::Empty`]). The kernel has
    /// kept the thread's registers at these bytes of its memory.
    Program(Vec<u64>),
}

/// What a thread has through every program it runs.
struct Life<'a> {
    process: &'a Process,
    channel: &'a Channel,
    place: Seat<'a>,
    /// Its place in the compartment, until it has a processor there.
    seat: Option<dsx_syscall::compartment::Seat<'a>>,
    /// What the first thread's start took, until it is said, and how long its place took.
    steps: Option<Steps>,
    seated: Duration,
    running: Option<Thread<'a>>,
    spent: Spent,
    /// It is there for a thread that the kernel may never begin, until it has its first answer.
    waits: bool,
}

/// One guest thread, from its first request to its end. `Some` is the status the whole
/// process ends with; `None` means only this thread ended.
///
/// The thread says where it is before it is put on a processor: the kernel waits for that word,
/// and the processor (and the compartment's partition, for the first thread) is made while the
/// kernel goes on. `steps` is what the first thread's start took before.
///
/// Once the thread ended, the host's may be the next of the process's ([`Reply::Again`]), in a place of its own
/// and with a new thread's registers.
fn thread(
    process: &Process,
    channel: Channel,
    mut steps: Option<Steps>,
) -> Result<Option<i32>, Failure> {
    // Any but the first may be made before the kernel has a use for it.
    let mut waits = steps.is_none();
    loop {
        match one(process, &channel, steps.take(), waits)? {
            Over::Thread(status) => return Ok(status),
            Over::Next => {
                channel.forget();
                waits = true;
            }
            Over::Program(_) => unreachable!("a thread goes on with the next program itself"),
        }
    }
}

/// One thread of the guest's, as [`thread`] says. It never ends with [`Over::Program`].
fn one(
    process: &Process,
    channel: &Channel,
    steps: Option<Steps>,
    waits: bool,
) -> Result<Over, Failure> {
    let compartment: &Compartment = &process.compartment;
    let step = Instant::now();
    let seat = compartment.seat()?;
    let seated = step.elapsed();
    let mut first = First::Start(seat.place() as u32);
    let mut life = Life {
        process,
        channel,
        place: process.seat(seat.place())?,
        seat: Some(seat),
        steps,
        seated,
        running: None,
        spent: Spent::new(),
        waits,
    };
    loop {
        match program(&mut life, first)? {
            Over::Program(kept) => {
                let Some(thread) = life.running.as_mut() else {
                    return Err("the kernel asked a thread to empty itself that ran nothing".into());
                };
                let went = process.empty(thread, channel, &kept)?;
                // Last: what ran until here is in no call that is still to return.
                stack::clear_ahead();
                process.wipe()?;
                first = First::Emptied { went };
            }
            over => return Ok(over),
        }
    }
}

/// What a thread says before its program runs.
#[derive(Clone, Copy)]
enum First {
    /// [`Request::Start`], with its place.
    Start(u32),
    /// [`Request::Emptied`].
    Emptied { went: u64 },
}

/// Has the thread say `first` and then do what the kernel says, until its program is over. Nothing of
/// the program is on the stack of whoever calls this: a request, which has the program's registers, would be
/// in the caller's place if it were given as one.
#[inline(never)]
fn program(life: &mut Life<'_>, first: First) -> Result<Over, Failure> {
    let mut request = match first {
        First::Start(place) => Request::Start { place },
        First::Emptied { went } => Request::Emptied { went },
    };
    // Nothing is attached and nothing of the process's own is there, until the kernel says what comes next.
    let mut is_empty = matches!(first, First::Emptied { .. });
    let Life {
        process,
        channel,
        place,
        seat,
        steps,
        seated,
        running,
        spent,
        waits,
    } = life;
    let (process, channel): (&Process, &Channel) = (process, channel);
    let compartment: &Compartment = &process.compartment;
    let (waits, withdrew) = (Cell::new(std::mem::take(waits)), Cell::new(false));

    // The last thread that began to wait finds that the others wait for as long already. A wait
    // may end a little early, so this does not ask for all of it.
    let rest = || {
        match compartment.rest(LONG * 9 / 10) {
            // The partition's blocks are free now, and no thread of the process works.
            Ok(true) => {
                heap::give_back();
                process.rest_files(|| compartment.rests() && !channel.answered());
            }
            // Others work, on fewer processors than there were at once some time.
            Ok(false) => {
                if let Err(error) = compartment.rest_with_many(LONG * 9 / 10, STILL) {
                    eprintln!("the guest process keeps processors it does not use: {error}");
                }
            }
            // It is as it was: the process only keeps more than it has to.
            Err(error) => eprintln!("the guest process cannot rest: {error}"),
        }
        // Each thread that waits this long comes here once, also when others of the process work.
        stack::give_back();
        // Nobody began a thread for as long. It costs the host a stack and a thread, and the next is made anew.
        if waits.get() {
            withdrew.set(channel.withdraws());
        }
    };
    let mut inside = Inside::default();
    // What the thread waits on in its processor's place, for the request it is about to say.
    let mut near = None;
    loop {
        // The kernel's process is gone: there is nothing this process can do alone.
        let kind = Asked::of(&request);
        let for_piece = matches!(request, Request::Piece { .. });
        let asked = clock();
        let reply = match near.take() {
            None => channel.request_or_after(request, LONG, &rest),
            Some(event) => match channel.request_near(request, (LONG, &rest), event) {
                Ok(reply) => reply,
                // The kernel's memory has all of what it was at until it runs, whoever ends it.
                Err(Back) if !process.leaving.enters(&place.within) => {
                    channel.request_or_after(Request::Outside, LONG, &rest)
                }
                Err(Back) => {
                    if !running.as_mut().is_some_and(registers::goes_on) {
                        return Err("a thread cannot go on where it left to wait".into());
                    }
                    // What others changed meanwhile comes first, as behind any answer.
                    Some(Reply::Resume)
                }
            },
        };
        spent.waited(kind, asked);
        spent::cycled(channel, spent::On::Waiting);
        let Some(reply) = reply else {
            return Ok(Over::Thread((!withdrew.get()).then_some(FAILED)));
        };
        waits.set(false);
        // One that ends before it ran needs no processor for that.
        match reply {
            Reply::End => {
                process.ended(spent);
                return Ok(Over::Thread(None));
            }
            Reply::Again => {
                process.ended(spent);
                return Ok(Over::Next);
            }
            _ => {}
        }
        if let Some(seat) = seat.take() {
            let step = Instant::now();
            *running = Some(seat.thread(registers::START, registers::START)?);
            if let Some(steps) = steps.take() {
                steps.say(*seated, step.elapsed());
            }
        }
        let Some(thread) = running.as_mut() else {
            return Err("a thread lost its place".into());
        };
        // No code runs after these. The kernel closes the address space of a process that ends
        // before its threads, so there may be no queue of changes to read any more.
        match reply {
            Reply::Exit(status) => {
                process.ended(spent);
                process.say();
                return Ok(Over::Thread(Some(status)));
            }
            Reply::Empty => {
                place.over();
                return Ok(Over::Program(inside.keeps_registers()));
            }
            _ => {}
        }
        // Whatever comes next, the code must not run on an address space the kernel has
        // already changed.
        if matches!(reply, Reply::Apply) || !process.caught_up() {
            let applying = clock();
            spent::because(spent::For::Answer {
                piece: for_piece,
                asked: matches!(reply, Reply::Apply),
            });
            process.apply()?.tell(channel);
            spent.applied(applying);
            spent::cycled(channel, spent::On::Applying);
        }
        place.over();
        let mut next = Next::RunsOn;
        match reply {
            Reply::Return(result) => registers::set_result(thread, result)?,
            Reply::Resume => next = inside.answered(process, channel, thread, true)?,
            Reply::GoOutside => next = inside.answered(process, channel, thread, false)?,
            Reply::Enter { stack, door, enter } => {
                let door = dsx_syscall::door::Door {
                    stack,
                    state: door,
                    enter,
                };
                let entered = inside.enter(thread, &process.kernel, door, compartment)?;
                if no_way::says(entered).is_none() {
                    let at = door.state - process.kernel[0];
                    place.door.store(at, Ordering::Release);
                }
                request = Request::Done(entered);
                continue;
            }
            Reply::Apply => {
                request = Request::Applied;
                continue;
            }
            Reply::WantFrame => {
                request = Request::Frame(registers::frame(thread)?);
                continue;
            }
            Reply::Begin {
                stack,
                door,
                enter,
                state,
                frame,
            } => {
                let door = dsx_syscall::door::Door {
                    stack,
                    state: door,
                    enter,
                };
                let entered = inside.enter(thread, &process.kernel, door, compartment)?;
                if let Some(why) = no_way::says(entered) {
                    return Err(format!("a thread has no way into the kernel: {why}").into());
                }
                let at = door.state - process.kernel[0];
                place.door.store(at, Ordering::Release);
                if state != 0 {
                    let _awake = compartment.awake()?;
                    let area = channel.state_left(state).ok_or("its state was not left")?;
                    if !thread.set_extended(&area)? {
                        return Err("a thread did not take its maker's extended state".into());
                    }
                }
                registers::set_frame(thread, &frame)?;
            }
            Reply::SetFrame(frame) => {
                if !inside.goes_back(process, thread, &frame) {
                    registers::set_frame(thread, &frame)?;
                }
            }
            Reply::WantState => {
                let area = thread.extended()?;
                // One longer than the channel has room for is not told: the kernel hears 0.
                let fits = channel.leave_state(&area);
                request = Request::Extended {
                    at: 0,
                    len: if fits { area.len() as u64 } else { 0 },
                    features: registers::features(thread),
                };
                continue;
            }
            Reply::SetState { len } => {
                let _awake = compartment.awake()?;
                let taken = match channel.state_left(len) {
                    Some(area) => thread.set_extended(&area)?,
                    None => false,
                };
                request = Request::ExtendedSet { taken };
                continue;
            }
            // A processor that refuses them leaves the thread as it was: the kernel hears so. Each
            // kind of processor takes its own kernel's registers alone.
            Reply::SetDebug(words) => {
                request = Request::DebugSet {
                    taken: registers::set_debug(thread, words),
                };
                continue;
            }
            Reply::SetDebugPairs(pairs) => {
                request = Request::DebugSet {
                    taken: registers::set_debug_pairs(thread, &pairs),
                };
                continue;
            }
            Reply::SetKeys { keys, enabled } => {
                request = Request::KeysSet {
                    taken: registers::set_keys(thread, &keys, enabled),
                };
                continue;
            }
            Reply::Renew {
                changes_at,
                changes_pages,
                piece,
            } => {
                let _awake = compartment.awake()?;
                // The new program's thread is this one.
                thread.begin(registers::START, registers::START)?;
                let mut memory = process.memory.first();
                let (space, changes) = &mut *memory;
                if !std::mem::take(&mut is_empty) {
                    space.clear_with(compartment, changes)?;
                }
                if piece != 0 {
                    let at = changes_at - changes_at % VIEW;
                    // One that the kernel freed while the process waited.
                    space.lets_go(compartment, at)?;
                    // SAFETY: the kernel's process made the handle for this process alone, which attached
                    // nothing from there.
                    unsafe { process.pool.give(at, piece as usize)? };
                }
                // The old queue's pages are the kernel's again once this is answered.
                let changes = Changes::new(process.pool.clone(), changes_at, changes_pages);
                memory.1 = Arc::new(changes);
                process.next_queue(&memory.1);
                let (space, changes) = &mut *memory;
                space.tell_idle(changes);
                request = Request::Renewed;
                continue;
            }
            Reply::Word {
                address,
                op,
                operand,
                expected,
            } => {
                let _awake = compartment.awake()?;
                let mut memory = process.memory.first();
                let (space, changes) = &mut *memory;
                changes.apply(|taken| space.apply(compartment, taken))?;
                process.note_refused(space);
                space.tell_idle(changes);
                let held = space.word(address, op != WORD_LOAD).and_then(|word| {
                    // SAFETY: the word is aligned, in a page attached for writing, which stays
                    // while the address space is held; the process's code reaches it at once,
                    // and an atomic is valid for any bytes.
                    let word = unsafe { &*word.cast::<AtomicU32>() };
                    word_op(word, op, operand, expected)
                });
                request = Request::Word(held);
                continue;
            }
            Reply::Socket(kind) => {
                let made = for_kernel(kind);
                request =
                    Request::Socket(made.map_err(|error| error.raw_os_error().unwrap_or_default()));
                continue;
            }
            // Threads start through the control channel, never through a thread's own.
            Reply::Spawn(_) => return Err("the kernel asked a thread to start another".into()),
            Reply::Files(_) => return Err("the kernel asked a thread what it holds".into()),
            Reply::LetGo(_) => return Err("the kernel asked a thread to let go of files".into()),
            // The state goes through the channel: the process may not have that part of the pool.
            Reply::WantExtended { .. } | Reply::SetExtended { .. } => {
                return Err("the kernel asked for the thread's state in the pool".into())
            }
            // Only a host whose kernel is Linux runs a guest's code with no compartment, where the
            // host's kernel carries out calls and holds descriptors of the guest's.
            Reply::Pass(_) | Reply::Host(_) | Reply::Wait { .. } | Reply::Narrow { .. } => {
                return Err("the kernel asked a compartment's thread to pass a call".into())
            }
            Reply::End | Reply::Again | Reply::Exit(_) | Reply::Empty => {
                unreachable!("a program that ends does so above")
            }
        }
        let running = clock();
        // One that waited for a piece of the kernel's memory is at the kernel's work still, and goes on
        // to where it can be left.
        if !place.within.is() && !process.leaving.enters(&place.within) {
            process.stays_out();
        }
        let asked = loop {
            next = match next {
                Next::RunsOn => {
                    inside.runs(process, thread);
                    inside.stamps(process, false);
                    let exit = thread.run()?;
                    inside.stamps(process, true);
                    // It stands in its program's code, with nothing of the kernel's.
                    if matches!(exit, Exit::Stopped) && process.leaving.asked() {
                        process.leaving.is_out(&place.within);
                        process.stays_out();
                    }
                    spent::repeated(channel, thread, &exit);
                    spent::because(spent::For::Exit(&exit));
                    inside.left(process, channel, thread, exit)?
                }
                Next::Left(exit) => break process.told(registers::request(thread, exit)?),
                Next::Piece(from) => break Request::Piece { from },
                Next::Outside => break Request::Outside,
                Next::Waits(event) => {
                    near = Some(event);
                    break Request::Outside;
                }
            };
        };
        if !matches!(asked, Request::Piece { .. }) {
            process.leaving.is_out(&place.within);
        }
        spent.ran(running);
        spent::ran(channel, thread, running);
        request = asked;
        registers::look_at_clock(thread, &request);
        if let Request::Syscall(call) = &request {
            crate::inputs::leave(channel, call, |at, words| {
                (process.memory.free()).is_some_and(|memory| memory.0.own_words(at, words))
            });
        }
        if registers::wanted_whole(&request) {
            channel.leave_frame(&registers::frame(thread)?);
        }
    }
}
