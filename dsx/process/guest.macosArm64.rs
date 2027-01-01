//! What runs inside the host process of a guest process on macOS: each guest thread's code
//! runs in the process's compartment of Hypervisor.framework, as on Windows.
//!
//! The process maps the pieces of the pool that the kernel's process gives it: the one that holds
//! its queue of changes when it meets it ([dsx_memory::peer::meet]), and the others as the queue
//! says. It lets go of each that the kernel is done with, and keeps its own pages in one memory
//! entry of its own. The files the kernel's changes name come over the files' socket, each to the
//! descriptor the change names it by; whatever else is handed over comes over the handing socket.
//!
//! Two more host threads wait for the kernel's word while every guest thread may be busy
//! with its code: one sleeps on the process's line of stops, since only this process can take
//! a thread out of its compartment, and one on the process's control channel, to start the
//! threads the kernel asks for, and those that answer names. The first also lets go of memory the
//! kernel is done with while every guest thread waits: the host has a piece of the pool back
//! only when no process maps it any more.

#[path = "inside.rs"]
mod inside;
#[path = "spent.macos.rs"]
mod spent;

use super::{cannot_run, end_with, live, word_op, Failure, FAILED};
use crate::ending::{Leaving, Within};
use crate::kernel::{receive, send_all, BELL, CONTROL_PLACE, FILES_SOCKET, HAND_SOCKET};
use crate::registers;
use crate::socket::HostSocket;
use crate::Start;
use dsx_kernel::spaces::WORD_LOAD;
use dsx_memory::{AddressSpace, Changes, OwnPages, Pool};
use dsx_syscall::channel::{no_way, Socket};
use dsx_syscall::door::Door;
use dsx_syscall::{Channel, Compartment, Exit, Reply, Request, Stops, SyscallTrap};
use inside::{Inside, Next};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::BufRead;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// A host thread runs a guest thread's code in the compartment and waits; what it needs of
/// its own stack is small and does not grow with the guest's. The threads that sleep on the
/// line of stops and on the control channel have the same: they reach the compartment too, and
/// the one who reaches a compartment that rests makes it again, which takes the host about
/// 70 KiB of the stack. What a thread does not use is address space and no memory.
const HOST_STACK: usize = 256 << 10;

/// How long all threads of the process wait before it gives up its compartment, a few MiB of
/// the computer's memory. It maps only the pieces of the pool it was given, which cost the
/// host page tables for those pieces alone, and keeps them. To make it again takes about
/// 10 ms, so a process that works every few seconds keeps them. That a wait is a long one is
/// nothing that happens: only the time says it, so the wait itself ends once for this, and then
/// goes on for as long as it takes.
const LONG: Duration = Duration::from_secs(30);

/// The whole life of a guest process's host process, from the line the kernel's process
/// started it with to the status it ends with. Or that of who answers names for one
/// ([`crate::answers`]), which has nothing of what follows here.
pub fn main(input: impl BufRead) -> i32 {
    if std::env::args_os().nth(1).as_deref() == Some(OsStr::new(crate::answers::ANSWERS)) {
        return crate::answers::run(input);
    }
    crate::crash::follow_kernel();
    crate::crash::end_with_panics();
    live(input, run)
}

/// What the threads of a guest process share.
struct Process {
    compartment: Compartment,
    /// The address space, and the queue the kernel's changes to it come through. A thread
    /// takes the queued changes and applies them under the one lock, so they are applied in
    /// the order the kernel made them.
    memory: Mutex<(AddressSpace, Changes)>,
    /// The kernel's memory, where it has a thread's extended state written and read.
    pool: Arc<Pool>,
    /// Where it is in the kernel's process ([`Start::kernel`]).
    kernel: [u64; crate::start::KERNEL],
    /// As [`crate::Start::files_end`].
    files_end: u64,
    /// Where each of the kernel's processors has its word of interrupts ([`Start::rings`]).
    rings: Box<[usize]>,
    /// The threads that run the guest's code, by their places in the compartment: whether each is there.
    seated: Mutex<BTreeMap<usize, Arc<Within>>>,
    /// The way of its threads out of the kernel's work, once it is to end.
    leaving: Leaving,
}

/// A thread's place among the [`Process::seated`] ones, until the thread is done.
struct Seat<'a> {
    process: &'a Process,
    place: usize,
    within: Arc<Within>,
}

impl Seat<'_> {
    /// The thread is about to enter its compartment. `false` when the process ends.
    ///
    /// This host has no way to have every processor go through a barrier, as [`Leaving`] asks of who has
    /// the process leave: the thread does so itself, and looks again behind it. Next to entering the
    /// compartment that takes nothing.
    fn enters(&self) -> bool {
        let leaving = &self.process.leaving;
        if !leaving.enters(&self.within) {
            return false;
        }
        fence(Ordering::SeqCst);
        if leaving.asked() {
            leaving.is_out(&self.within);
            return false;
        }
        true
    }

    /// The thread is out, and nothing of the kernel's is left to do for it here.
    fn is_out(&self) {
        let leaving = &self.process.leaving;
        leaving.is_out(&self.within);
        fence(Ordering::SeqCst);
        if leaving.asked() {
            // Who waits may have looked before the first was seen, and this may not have seen that one waits.
            leaving.is_out(&self.within);
        }
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.process.seated().remove(&self.place);
        // Nobody waits for a thread that is done, nor for one that failed.
        self.is_out();
    }
}

impl Process {
    fn seated(&self) -> MutexGuard<'_, BTreeMap<usize, Arc<Within>>> {
        self.seated.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn held(&self) -> MutexGuard<'_, (AddressSpace, Changes)> {
        self.memory.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The calling thread runs the guest's code at `place` from now on.
    fn seat(&self, place: usize) -> Seat<'_> {
        let within = Arc::new(Within::default());
        self.seated().insert(place, within.clone());
        Seat {
            process: self,
            place,
            within,
        }
    }

    /// Has every thread be done with what it does of the kernel's work, and lets none begin more. A thread
    /// that is not among the seated ones calls this, and ends the process then.
    fn finish(&self) {
        if !self.leaving.begin(|| fence(Ordering::SeqCst)) {
            stays_out();
        }
        let seated: Vec<_> = (self.seated().iter())
            .map(|(&place, within)| (place, within.clone()))
            .collect();
        let mut threads = Vec::new();
        for (place, within) in seated {
            if !within.is() {
                continue;
            }
            match self.compartment.stop(place) {
                Ok(()) => threads.push(within),
                // It never says that it is out. The kernel's process sees what it was at.
                Err(error) => eprintln!("a thread of a guest process cannot be stopped: {error}"),
            }
        }
        self.leaving.wait(&threads);
    }

    /// Ends the process for `error`, once the threads that did not fail finished the kernel's work.
    fn fails(&self, error: Failure) -> ! {
        cannot_run(&error);
        self.finish();
        crate::crash::leave(FAILED)
    }

    /// Nothing that the kernel queued is applied while this is held.
    fn still(&self) -> impl Sized + '_ {
        self.held()
    }

    /// As [`Process::apply`], for the thread of `channel` between two runs of its code.
    fn applies(&self, _channel: &Channel) -> Result<(), Failure> {
        self.apply()
    }

    /// Whether pages of the process's own that the program has no more are yet to go back to the host.
    fn owes_pages(&self) -> bool {
        !self.held().1.drops_applied()
    }

    /// Whether something that the kernel queued is to be applied by this thread, or it can go on without.
    fn is_behind(&self) -> bool {
        self.held().1.behind()
    }

    /// The kernel's code in the compartment hears of each touch of a thread's: a new page goes where the
    /// kernel's process offers a place for one.
    fn hears_touches(&self) -> bool {
        true
    }

    /// Applies the changes the kernel queued, for code that runs or is about to.
    fn apply(&self) -> Result<(), Failure> {
        let _awake = self.compartment.awake()?;
        self.apply_as_it_is()
    }

    /// Applies the changes the kernel queued, whether the process's code is to run or not. A
    /// compartment that rests goes on resting: the changes hold for it when it is made again.
    fn apply_as_it_is(&self) -> Result<(), Failure> {
        let mut memory = self.memory.lock().unwrap_or_else(|held| held.into_inner());
        let (space, changes) = &mut *memory;
        follow(space, changes, &self.compartment)
    }
}

/// The calling thread runs nothing more: another one ends the process.
fn stays_out() -> ! {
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

/// Applies the changes in the queue `changes` to `space`, with the files they name.
fn follow(
    space: &mut AddressSpace,
    changes: &Changes,
    compartment: &Compartment,
) -> Result<(), Failure> {
    changes.apply_with_files(
        space,
        |_| {
            take_files();
            Ok(())
        },
        |space, taken| Ok(space.apply(compartment, taken)?),
    )
}

/// Puts the files the kernel's process sent for its queued changes at the descriptors they are
/// named by, and closes those it took back. The kernel sent them before it queued the changes.
fn take_files() {
    while let Some((number, file)) = receive::<4>(FILES_SOCKET, true) {
        let number = u32::from_ne_bytes(number) as i32;
        match file {
            // SAFETY: the number is one the kernel's process keeps for this file alone.
            Some(file) => unsafe {
                libc::dup2(file.as_raw_fd(), number);
                libc::fcntl(number, libc::F_SETFD, libc::FD_CLOEXEC);
            },
            // SAFETY: as above.
            None => unsafe {
                libc::close(number);
            },
        }
    }
}

/// The descriptor the kernel's process handed over just before its request.
fn handed() -> Result<OwnedFd, Failure> {
    match receive::<1>(HAND_SOCKET, false) {
        Some((_, Some(fd))) => Ok(fd),
        _ => Err("the kernel's process handed nothing over".into()),
    }
}

fn run(start: Start) -> Result<i32, Failure> {
    // SAFETY: the kernel's process made these handles for this process alone, and nothing
    // else here uses them.
    crate::tie::follow_parent()?;
    let (channel, control, stops) = unsafe {
        (
            Channel::open([start.channel[0], 0, 0], Channel::SPIN)?,
            Channel::open(start.control, Channel::SPIN)?,
            Stops::open(start.stops)?,
        )
    };
    // SAFETY: the descriptor the process was started with for this, which it never closes.
    unsafe { channel.rings(BELL as usize) };
    // The process's own pages go into an entry that the kernel's process made and reaches too.
    // It is answered with the piece of the pool that holds the queue as well.
    let (pieces, own) = dsx_memory::peer::meet()?;
    let own = OwnPages::of(own, start.pool_len)?;
    let reach = start.kernel[1].max(start.pool_len);
    let mut pool = Pool::open_with_window(pieces, start.pool_len, reach)?;
    if !start.block.all.is_empty() {
        pool = pool.with_block(start.block.clone())?;
    }
    let pool = Arc::new(pool);
    let changes = Changes::new(pool.clone(), start.changes_at, start.changes_pages);
    let process = Arc::new(Process {
        compartment: match start.kernel[1] {
            0 => Compartment::new(SyscallTrap::Target)?,
            _ => inside::compartment(&start.kernel)?,
        },
        memory: Mutex::new((AddressSpace::with_own_pages(pool.clone(), own), changes)),
        pool,
        kernel: start.kernel,
        files_end: start.files_end,
        rings: start.rings.into(),
        seated: Mutex::default(),
        leaving: Leaving::default(),
    });
    // The thread lives as long as the process: it has no end of its own to wait for.
    let asked = process.clone();
    std::thread::Builder::new()
        .name("stops".into())
        .stack_size(HOST_STACK)
        .spawn(move || loop {
            let dsx_syscall::stop::Asked {
                places,
                apply,
                leave,
                // Nothing on this host ends one thread of a process alone.
                lost: _,
            } = stops.next();
            if leave {
                asked.finish();
                crate::ended::now(FAILED)
            }
            for place in places {
                if let Err(error) = asked.compartment.stop(place) {
                    // The kernel waits to hear from a thread that this process cannot stop.
                    asked.fails(error.into())
                }
            }
            if apply {
                let applied = asked.apply_as_it_is();
                asked.compartment.fold();
                if let Err(error) = applied {
                    asked.fails(error)
                }
            }
        })?;
    // The threads the kernel starts after the first. The thread says it waits, and the
    // kernel's answer is the next thread to start.
    let starts = process.clone();
    std::thread::Builder::new()
        .name("threads".into())
        .stack_size(HOST_STACK)
        .spawn(move || loop {
            let started = match control.request(Request::Spawned) {
                Some(Reply::Spawn(_)) => handed().and_then(|fd| spawn(&starts, fd)),
                // The kernel took something away while a thread of the process runs its code.
                // The thread is taken out of the compartment to forget it, and goes on.
                Some(Reply::Apply) => starts.apply().map(|()| {
                    control.request(Request::Applied);
                }),
                Some(Reply::Socket(kind)) => {
                    // It is closed before the control does what it is asked next.
                    let made = send_socket(kind, CONTROL_PLACE);
                    control.request(Request::Socket(match &made {
                        Ok(_) => Ok(0),
                        Err(error) => Err(error.raw_os_error().unwrap_or_default()),
                    }));
                    Ok(())
                }
                Some(other) => Err(format!("the kernel asked the control for {other:?}").into()),
                // The kernel's process is gone: there is nothing this process can do alone.
                None => std::process::exit(FAILED),
            };
            if let Err(error) = started {
                starts.fails(error)
            }
        })?;
    // The process ends when the kernel says so, on whichever thread it says it, or lets go of
    // it. Until then the first thread is a thread like the others, and may end before them;
    // this thread then waits for the end.
    ends(&process, thread(&process, channel));
    loop {
        std::thread::park();
    }
}

/// Makes a socket, which goes over the handing socket behind `place`, where the one is that was asked
/// for it. The kernel's process takes it there once it hears that it was made.
fn send_socket(kind: Socket, place: u32) -> std::io::Result<HostSocket> {
    let socket = HostSocket::new(kind)?;
    let handle = socket.handle() as i32;
    send_all(HAND_SOCKET, &place.to_ne_bytes(), Some(handle))?;
    Ok(socket)
}

/// Starts the guest thread whose channel the kernel's process handed over as d.
fn spawn(process: &Arc<Process>, fd: OwnedFd) -> Result<(), Failure> {
    // SAFETY: the kernel's process handed the descriptor over for this process's new thread, and
    // nothing else here uses it.
    let channel = unsafe { Channel::open([fd.into_raw_fd() as usize, 0, 0], Channel::SPIN)? };
    // SAFETY: the descriptor the process was started with for this, which it never closes.
    unsafe { channel.rings(BELL as usize) };
    let process = process.clone();
    std::thread::Builder::new()
        .stack_size(HOST_STACK)
        .spawn(move || ends(&process, thread(&process, channel)))?;
    Ok(())
}

/// One guest thread, from its first request to its end. `Some` is the status the whole
/// process ends with; `None` means only this thread ended.
fn thread(process: &Process, channel: Channel) -> Result<Option<i32>, Failure> {
    let compartment = &process.compartment;
    let mut thread = compartment.thread(registers::START, registers::START)?;

    // The last thread that began to wait finds that the others wait for as long already. A wait
    // may end a little early, so this does not ask for all of it.
    let rest = || {
        if let Err(error) = compartment.rest(LONG * 9 / 10) {
            // It is as it was: the process only keeps more than it has to.
            eprintln!("the guest process cannot rest: {error}");
        }
        // Each thread that waits this long comes here once, also when others of the process work.
        crate::stack::give_back();
    };
    let mut request = Request::Start {
        place: thread.place() as u32,
    };
    let seat = process.seat(thread.place());
    let mut inside = Inside::default();
    // The socket the kernel takes a handle of before it answers.
    let mut _made = None;
    loop {
        // The kernel's process is gone: there is nothing this process can do alone.
        let Some(reply) = channel.request_or_after(request, LONG, &rest) else {
            return Ok(Some(FAILED));
        };
        _made = None;
        // No code runs after these. The kernel closes the address space of a process that ends
        // before its threads, so there may be no queue of changes to read any more.
        match reply {
            Reply::End => return Ok(None),
            Reply::Exit(status) => return Ok(Some(status)),
            _ => {}
        }
        // Whatever comes next, the code must not run on an address space the kernel has
        // already changed.
        process.apply()?;
        let mut next = Next::RunsOn;
        match reply {
            Reply::Return(result) => registers::set_result(&thread, result)?,
            Reply::Resume => next = inside.answered(process, &channel, &thread, true)?,
            Reply::GoOutside => next = inside.answered(process, &channel, &thread, false)?,
            Reply::Enter { stack, door, enter } => {
                let door = Door {
                    stack,
                    state: door,
                    enter,
                };
                let entered = inside.enter(&mut thread, &process.kernel, door, compartment)?;
                request = Request::Done(entered);
                continue;
            }
            Reply::Apply => {
                request = Request::Applied;
                continue;
            }
            Reply::WantFrame => {
                request = Request::Frame(registers::frame(&thread)?);
                continue;
            }
            Reply::SetFrame(frame) => registers::set_frame(&mut thread, &frame)?,
            Reply::Begin {
                stack,
                door,
                enter,
                state,
                frame,
            } => {
                let door = Door {
                    stack,
                    state: door,
                    enter,
                };
                let entered = inside.enter(&mut thread, &process.kernel, door, compartment)?;
                if let Some(why) = no_way::says(entered) {
                    return Err(format!("a thread has no way into the kernel: {why}").into());
                }
                if state != 0 {
                    let _awake = compartment.awake()?;
                    let area = channel.state_left(state).ok_or("its state was not left")?;
                    if !thread.set_extended(&area)? {
                        return Err("a thread did not take its maker's extended state".into());
                    }
                }
                registers::set_frame(&mut thread, &frame)?;
            }
            Reply::WantState => {
                let area = thread.extended()?;
                // One longer than the channel has room for is not told: the kernel hears 0.
                let fits = channel.leave_state(&area);
                request = Request::Extended {
                    at: 0,
                    len: if fits { area.len() as u64 } else { 0 },
                    features: registers::features(&thread),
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
                    taken: registers::set_debug(&thread, words),
                };
                continue;
            }
            Reply::SetDebugPairs(pairs) => {
                request = Request::DebugSet {
                    taken: registers::set_debug_pairs(&thread, &pairs),
                };
                continue;
            }
            Reply::SetKeys { keys, enabled } => {
                request = Request::KeysSet {
                    taken: registers::set_keys(&thread, &keys, enabled),
                };
                continue;
            }
            Reply::Renew {
                changes_at,
                changes_pages,
                ..
            } => {
                let _awake = compartment.awake()?;
                // The new program's thread is this one.
                thread.begin(registers::START, registers::START)?;
                let mut memory = process
                    .memory
                    .lock()
                    .unwrap_or_else(|held| held.into_inner());
                memory.0.clear(compartment)?;
                // The old queue's pages are the kernel's again once this is answered.
                memory.1 = Changes::new(process.pool.clone(), changes_at, changes_pages);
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
                let mut memory = process
                    .memory
                    .lock()
                    .unwrap_or_else(|held| held.into_inner());
                let (space, changes) = &mut *memory;
                follow(space, changes, compartment)?;
                let held = space.word(address, op != WORD_LOAD).and_then(|word| {
                    // SAFETY: the word is aligned, in a page attached for it, which stays
                    // while the address space is held; the process's code reaches it at once,
                    // and an atomic is valid for any bytes.
                    let word = unsafe { &*word.cast::<AtomicU32>() };
                    word_op(word, op, operand, expected)
                });
                request = Request::Word(held);
                continue;
            }
            Reply::Socket(kind) => {
                request = Request::Socket(match send_socket(kind, thread.place() as u32) {
                    Ok(socket) => {
                        _made = Some(socket);
                        Ok(0)
                    }
                    Err(error) => Err(error.raw_os_error().unwrap_or_default()),
                });
                continue;
            }
            // A process of this host is made anew for each program.
            Reply::Empty => return Err("the kernel asked for an empty process".into()),
            // Threads start through the control channel, never through a thread's own.
            Reply::Spawn(_) => return Err("the kernel asked a thread to start another".into()),
            Reply::Files(_) => return Err("the kernel asked a thread what it holds".into()),
            Reply::LetGo(_) => return Err("the kernel asked a thread to let go of files".into()),
            Reply::Again => return Err("the kernel asked a thread to be the next one".into()),
            // The state goes through the channel: the process may not have that part of the pool.
            Reply::WantExtended { .. } | Reply::SetExtended { .. } => {
                return Err("the kernel asked for the thread's state in the pool".into())
            }
            // Only a host whose kernel is Linux runs a guest's code with no compartment, where the
            // host's kernel carries out calls and holds descriptors of the guest's.
            Reply::Pass(_) | Reply::Host(_) | Reply::Wait { .. } | Reply::Narrow { .. } => {
                return Err("the kernel asked a compartment's thread to pass a call".into())
            }
            Reply::End | Reply::Exit(_) => unreachable!("a thread that ends does so above"),
        }
        // One that waited for a piece of the kernel's memory is at the kernel's work still, and goes on to
        // where it can be left.
        if !seat.within.is() && !seat.enters() {
            stays_out();
        }
        let asked = loop {
            next = match next {
                Next::RunsOn => {
                    inside.runs(process, &mut thread);
                    let exit = thread.run()?;
                    // It stands in its program's code, with nothing of the kernel's.
                    if matches!(exit, Exit::Stopped) && process.leaving.asked() {
                        seat.is_out();
                        stays_out();
                    }
                    inside.left(process, &channel, &mut thread, exit)?
                }
                Next::Left(exit) => break registers::request(&thread, exit)?,
                Next::Piece(from) => break Request::Piece { from },
                Next::Outside => break Request::Outside,
                // No thread waits in its processor's place here, and the kernel's process has it as any other.
                Next::Waits(_) => break Request::Outside,
            };
        };
        if !matches!(asked, Request::Piece { .. }) {
            seat.is_out();
        }
        request = asked;
        if let Request::Syscall(call) = &request {
            crate::inputs::leave(&channel, call, |at, words| {
                (process.memory.try_lock()).is_ok_and(|memory| memory.0.own_words(at, words))
            });
        }
        if registers::wanted_whole(&request) {
            channel.leave_frame(&registers::frame(&thread)?);
        }
    }
}
