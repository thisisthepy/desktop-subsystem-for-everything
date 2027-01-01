//! The kernel's own code in a guest process's compartment: which
//! compartment has a place for it, how a thread enters it, and what this process does when it
//! leaves in the middle of its work.
//!
//! The kernel's memory is the pool, of which this process has the pieces it was given. A thread that
//! reaches for one of those has it attached and goes on, and asks for another ([`Next::Piece`]). For everything else its registers go into
//! the kernel's memory, and the kernel's process goes on with them ([`Next::Outside`]).
//!
//! A write to a page that the process does not have goes to the kernel's code in the compartment too,
//! without leaving it. For a new page that code queues the change for the process, and the thread that
//! touched the page leaves once and takes it from the host itself, with nobody woken. What others have
//! too is the kernel's process's from the start: it is copied, or a file is asked, and neither is done
//! there.
//!
//! A thread that is stopped in its own code, for an interrupt of the kernel's processor that runs it,
//! goes to the kernel's code there as well, which takes the interrupt.

use super::spent::{self, Leaves, On, Touch};
use super::{registers, Failure, Process};
use dsx_syscall::channel::{no_way, LEFT_WORDS};
#[cfg(windows)]
use dsx_syscall::compartment::LeftBy;
use dsx_syscall::door::{self, Door, OUTSIDE};
#[cfg(windows)]
use dsx_syscall::door::{INSIDE, USER};
use dsx_syscall::inside::{Kernel, Maps};
use dsx_syscall::{Channel, Compartment, Exit, Frame, SyscallTrap, Thread};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[cfg_attr(windows, path = "inside.mingw.rs")]
#[cfg_attr(target_os = "macos", path = "inside.macos.rs")]
pub(super) mod host;

/// The words of the kernel's registers are this many bytes behind the one that says where the
/// thread is.
const WORDS_AT: u64 = 8;
/// Behind them and one word of the kernel's own is what the kernel's code sets before it leaves only
/// because the processor does not say how its counter goes with the host's.
const CLOCK_AT: u64 = WORDS_AT + (LEFT_WORDS as u64 + 1) * 8;
/// Behind that and two words of 32 bits is where a build that counts writes when the program's own code last
/// went on, and behind it when the thread last left its compartment.
#[cfg(all(feature = "settle-dump", target_arch = "x86_64"))]
const RESUMED_AT: u64 = CLOCK_AT + 16;

/// The process's compartment, with a place for the kernel's memory where `kernel` says that it is
/// ([`crate::Start::kernel`]) and the processor has the addresses.
pub(super) fn compartment(kernel: &[u64; crate::start::KERNEL]) -> Result<Compartment, Failure> {
    let [base, len, code, code_end, constants, constants_end, start, count, tables] = *kernel;
    if len != 0 {
        let kernel = Kernel {
            base,
            len,
            code: code..code_end,
            constants: constants..constants_end,
            maps: (count != 0).then_some(Maps {
                start,
                count,
                tables,
            }),
        };
        if let Some(compartment) = Compartment::resting_with(kernel)? {
            return Ok(compartment);
        }
    }
    Ok(Compartment::resting(SyscallTrap::Target)?)
}

/// Hands over what the thread in `place` was at, whose host thread is gone, as it would have done
/// ([`Inside::leave`]). `door` is where the word is that says where it was, in the kernel's memory. `false`
/// when it was not in the compartment: it may have held anything of this process's then.
#[cfg(windows)]
pub(super) fn takes_over(process: &Process, place: usize, door: u64) -> Result<bool, Failure> {
    let left = process.compartment.left_by(place)?;
    if left == LeftBy::Elsewhere {
        return Ok(false);
    }
    // It ran code of the compartment's, so it had no lock of this process.
    let _memory = spent::stood(|| process.still());
    if !process.pool.has_given(door) {
        // Its calls enter no code of the kernel's.
        return Ok(true);
    }
    // SAFETY: the process has the piece while the lock is held, and the thread that wrote there is gone.
    let state = unsafe { &*process.pool.address(door).cast::<AtomicU32>() };
    if state.load(Ordering::Acquire) != INSIDE {
        return Ok(true);
    }
    match left {
        LeftBy::Code(words) => {
            // SAFETY: as in `leave`, for the same words.
            unsafe { write_words(process, door, words) };
            state.store(OUTSIDE, Ordering::Release);
        }
        _ => state.store(USER, Ordering::Release),
    }
    Ok(true)
}

/// Writes the words of a thread that left the kernel's code behind the word at `at`, which says so after
/// that.
///
/// # Safety
///
/// The process has the piece of byte `at`, and the lock of its memory is held.
unsafe fn write_words(process: &Process, at: u64, words: [u64; LEFT_WORDS]) {
    // SAFETY: the kernel keeps the words side by side in one piece of its memory.
    unsafe {
        let to = process.pool.address(at + WORDS_AT).cast::<AtomicU64>();
        for (index, word) in words.into_iter().enumerate() {
            (*to.add(index)).store(word, Ordering::Relaxed);
        }
    }
}

/// The thread, whose word is at `at`, may have left only because the processor does not say how its counter goes
/// with the host's. Or it left to wait in its processor's place: what this returns is the number of what it waits
/// on then.
///
/// # Safety
///
/// As for [`write_words`].
unsafe fn hears_of_clock(process: &Process, thread: &Thread, at: u64) -> Option<u64> {
    let clock = process.pool.address(at + CLOCK_AT).cast::<AtomicU64>();
    // SAFETY: the word is in one piece with those that the caller speaks of.
    match unsafe { (*clock).swap(0, Ordering::Relaxed) } {
        0 => None,
        MISSES => {
            thread.misses_clock();
            None
        }
        waits => Some(waits - WAITS),
    }
}

/// What the kernel's code writes there: that the clock is not known, or from this number on what the thread waits
/// on (`HOSTED_DOOR_WAITS` in `asm/carries.h`).
const MISSES: u64 = 1;
const WAITS: u64 = 2;

/// Gives the host back what the kernel's code took from the program without the thread leaving for it. It leaves
/// now, for something else and maybe to wait for long: nothing that went is held by a process that does nothing.
fn gives_back(process: &Process, channel: &Channel) -> Result<(), Failure> {
    match process.owes_pages() {
        true => process.applies(channel),
        false => Ok(()),
    }
}

/// Why a thread that left its compartment asks the kernel for something, or does not.
pub(super) enum Next {
    /// It left its own code.
    Left(Exit),
    /// It asks for the piece of the kernel's memory from this byte ([`dsx_syscall::Request::Piece`]).
    Piece(u64),
    /// The kernel's process goes on with what it was at ([`dsx_syscall::Request::Outside`]).
    Outside,
    /// As that, but nothing is to be done before somebody rings, and the thread goes on itself when what it
    /// waits on, an event of this process's, is rung first ([`Channel::request_near`]).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Waits(usize),
    /// It goes on where it is.
    RunsOn,
}

/// One thread's way into the kernel's code.
#[derive(Default)]
pub(super) struct Inside {
    /// The address of the kernel's memory in its own process, and of the thread's word there. None
    /// until the thread's calls enter the kernel's code.
    door: Option<(u64, u64)>,
    /// The piece it asked for, and with it the fault that it leaves for once it has it, where that
    /// piece is the one its registers go to.
    wanted: Option<(u64, Option<(u64, u64)>)>,
    /// The piece it reached for last and was to find there. When it does not, it asks for it.
    found: Option<u64>,
    /// The end of the thread's registers on its kernel stack.
    stack: u64,
}

/// Attaches the piece of the kernel's memory from byte `from`, which the process has, and the addresses
/// of those near it: each of them is there from when the process has it, without another attachment.
///
/// # Safety
///
/// The lock of the process's memory is held: no change takes the piece away meanwhile.
unsafe fn attach(process: &Process, channel: &Channel, from: u64) -> Result<(), Failure> {
    spent::cycled(channel, On::Running);
    let began = spent::clock();
    // SAFETY: the caller's contract.
    unsafe { attach_piece(&process.compartment, &process.pool, from) }?;
    spent::attached(channel, began);
    Ok(())
}

/// As [`attach`], which counts it. This is the one place that says how a piece is attached: what of the
/// kernel's is one view for its whole length ([`Pool::block`]) is attached whole, or the rest of it would
/// count as attached and never be found.
///
/// # Safety
///
/// As for [`attach`].
unsafe fn attach_piece(
    compartment: &Compartment,
    pool: &dsx_memory::Pool,
    from: u64,
) -> Result<(), dsx_syscall::Error> {
    match pool.block().is_some_and(|block| block.all.contains(&from)) {
        // SAFETY: the caller's contract.
        true => unsafe {
            compartment.attach_kernel(from, pool.address(from), pool.piece_len(from) as usize)
        },
        // SAFETY: the pool has all addresses of the kernel's memory for as long as the process lives,
        // and a piece that goes leaves its own reserved.
        false => unsafe { host::attach(compartment, pool, from) },
    }
}

/// Whether byte `from` of the kernel's addresses is in the room behind its memory where its own process
/// alone has pages of the host's files. Behind that room is what it maps, which others are given.
fn of_files(process: &Process, from: u64) -> bool {
    (process.pool.len()..process.files_end).contains(&from)
}

impl Inside {
    /// [`dsx_syscall::Reply::Enter`]: what the kernel hears of it, which is the host's number of
    /// this thread, or why there is no way in ([`no_way`]).
    pub(super) fn enter(
        &mut self,
        thread: &mut Thread,
        kernel: &[u64; crate::start::KERNEL],
        door: Door,
        compartment: &Compartment,
    ) -> Result<u64, Failure> {
        if !compartment.has_place_for_kernel() {
            return Ok(match kernel[1] {
                0 => no_way::NOT_TOLD,
                _ => no_way::NO_ROOM,
            });
        }
        thread.open(door)?;
        *self = Self {
            door: Some((kernel[0], door.state)),
            stack: door.stack,
            ..Self::default()
        };
        Ok(host::this_thread())
    }

    /// The bytes of the kernel's memory where its code kept the program's registers for this thread: on
    /// the thread's kernel stack, and what it wrote as it left. None without a way in.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(super) fn keeps_registers(&self) -> Vec<u64> {
        let Some((base, state)) = self.door else {
            return Vec::new();
        };
        let registers = self.stack - door::REGISTERS_LEN;
        vec![state - base, registers - base, self.stack - 1 - base]
    }

    /// Before `thread` runs. The kernel's code there hears of its touches, unless the host had no memory
    /// for a page of the process's: only the kernel's process has the host find some
    /// ([`dsx_syscall::Request::Refused`]), and it is told of the next touch.
    pub(super) fn runs(&self, process: &Process, thread: &mut Thread) {
        if self.door.is_some() {
            thread.hears_touches(process.hears_touches());
        }
    }

    /// Says to the kernel when the thread goes on in its program, if it does, or with `left` that it just
    /// left its compartment, in a build that counts.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(super) fn stamps(&self, _process: &Process, _left: bool) {
        #[cfg(all(feature = "settle-dump", target_arch = "x86_64"))]
        if let Some((base, state)) = self.door {
            let at = state - base;
            let _memory = spent::stood_to_look(|| _process.still());
            if !_process.pool.has_given(at) {
                return;
            }
            // SAFETY: the words are the kernel's for this thread, in one piece with the one that says where
            // it is, which this process has while the lock is held. The counter can always be read.
            unsafe {
                let word = |at| _process.pool.address(at);
                // In the kernel's code the program does not go on yet.
                let own = (*word(at).cast::<AtomicU32>()).load(Ordering::Acquire) == door::USER;
                let to = word(at + RESUMED_AT + if _left { 8 } else { 0 }).cast::<AtomicU64>();
                if _left || own {
                    (*to).store(core::arch::x86_64::_rdtsc(), Ordering::Release);
                }
            }
        }
    }

    /// What comes of `exit`.
    pub(super) fn left(
        &mut self,
        process: &Process,
        channel: &Channel,
        thread: &mut Thread,
        exit: Exit,
    ) -> Result<Next, Failure> {
        match exit {
            // The kernel's code queues what a call or a touch of any thread changed, and goes on without
            // waiting until the process has it. With nothing left to apply it is the kernel that has to
            // hear of the touch: to run on would make it again and again.
            Exit::Memory { .. } if self.door.is_some() && process.is_behind() => {
                spent::touched(channel, Touch::Given);
                process.applies(channel)?;
                Ok(Next::RunsOn)
            }
            Exit::Touched => {
                spent::touched(channel, Touch::Heard);
                spent::touched(channel, Touch::There);
                process.applies(channel)?;
                Ok(Next::RunsOn)
            }
            // The kernel's code took something of the program's memory away and goes on only once no thread of
            // the process has it. This one is out of the compartment, so it waits for the others itself, and
            // the kernel's process has no part in it.
            Exit::Rings {
                number: door::RINGS_CHANGES,
            } => {
                process.applies(channel)?;
                Ok(Next::RunsOn)
            }
            // The kernel's code has an interrupt for a processor of the kernel's that sleeps. The interrupt
            // is in the kernel's memory, and all that is left to do is to wake the processor.
            Exit::Rings { number } => {
                let ring = usize::try_from(number)
                    .ok()
                    .and_then(|number| process.rings.get(number))
                    .ok_or_else(|| format!("the kernel has no processor {number} to wake"))?;
                host::ring(process, *ring)?;
                Ok(Next::RunsOn)
            }
            // What a call took away, with no other thread of the process running: nobody is waited for,
            // and the kernel's process hears nothing of it.
            Exit::Changed => {
                process.applies(channel)?;
                Ok(Next::RunsOn)
            }
            // An interrupt waits for the kernel's processor that runs the thread. The kernel's code takes
            // it on this thread, and the kernel's process goes on with what that cannot do there:
            // another task, a signal.
            Exit::Stopped if self.door.is_some() => {
                if process.is_behind() {
                    process.applies(channel)?;
                }
                if !thread.takes_interrupts()? {
                    return Ok(Next::Left(Exit::Stopped));
                }
                spent::touched(channel, Touch::Stopped);
                Ok(Next::RunsOn)
            }
            // Nobody asks for what is certain not to come.
            Exit::KernelMemory { from } if of_files(process, from) => {
                self.leave(process, channel, thread, Leaves::WithoutPiece, (0, 0))
            }
            Exit::KernelMemory { from } => {
                let from = process.pool.start_of(from);
                let finds = self.finds(process, channel, from)?;
                let [_, _, code, code_end, constants, constants_end, ..] = process.kernel;
                let constant =
                    |at| (code..code_end).contains(&at) || (constants..constants_end).contains(&at);
                spent::reached(
                    channel,
                    from,
                    finds,
                    constant(from),
                    from >= process.pool.len(),
                );
                if finds {
                    return Ok(Next::RunsOn);
                }
                // Also when it is attached, and the thread does not find it all the same. The kernel says
                // no to a thread that asks for the same again, which goes nowhere with it.
                self.wanted = Some((from, None));
                Ok(Next::Piece(from))
            }
            // The kernel's code writes for the program to a page that it just gave it, and that the
            // process has yet to put there. With nothing left to apply it leaves, as with any other.
            Exit::KernelFault { .. } if registers::is_touch(&exit) && process.is_behind() => {
                process.applies(channel)?;
                Ok(Next::RunsOn)
            }
            Exit::KernelFault { .. } => {
                let fault = registers::kernel_fault(&exit);
                self.leave(process, channel, thread, Leaves::Fault, fault)
            }
            Exit::KernelStopped => self.leave(process, channel, thread, Leaves::Stopped, (0, 0)),
            // It wrote all of that itself.
            Exit::Outside => {
                gives_back(process, channel)?;
                let (base, state) =
                    (self.door).ok_or("a thread left the kernel's code with no way in")?;
                // No change takes the words away meanwhile.
                let _memory = spent::stood(|| process.still());
                if process.pool.has_given(state - base) {
                    spent::leaves(channel, Leaves::Itself, self.call(process, base));
                    // SAFETY: the lock is held, and the process has the piece.
                    if let Some(number) = unsafe { hears_of_clock(process, thread, state - base) } {
                        // One that this process was given no event for waits as any other does.
                        let event = usize::try_from(number).ok();
                        if let Some(&event) = event.and_then(|it| process.rings.get(it)) {
                            return Ok(Next::Waits(event));
                        }
                    }
                }
                Ok(Next::Outside)
            }
            exit => Ok(Next::Left(exit)),
        }
    }

    /// Whether the process has the piece from byte `from`, which is attached then: it came for a page of
    /// the program's, or another thread got it meanwhile. Never twice in a row for the same piece, so
    /// that a thread that goes nowhere with it asks the kernel.
    fn finds(&mut self, process: &Process, channel: &Channel, from: u64) -> Result<bool, Failure> {
        if self.found.take() == Some(from) {
            return Ok(false);
        }
        // A piece that the kernel freed goes out of the process after the change that says so was queued,
        // and before the memory is anything else. So this one is the kernel's as it is now.
        if process.is_behind() {
            process.applies(channel)?;
        }
        // No change takes the piece away meanwhile.
        let _memory = spent::stood(|| process.still());
        let compartment = &process.compartment;
        if !process.pool.has_given(from) {
            return Ok(false);
        }
        if !compartment.has_kernel(from) {
            // SAFETY: the lock is held.
            let attached = unsafe { attach(process, channel, from) };
            // The kernel freed it just now, or the change that says so waits for room in the queue. The
            // kernel's process tells which piece is there.
            if attached.is_err() {
                return Ok(false);
            }
        }
        self.found = Some(from);
        Ok(true)
    }

    /// The kernel answered [`Next::Piece`], and the process has the piece if it could be given.
    /// With `go_on` the thread goes on with it in its compartment.
    pub(super) fn answered(
        &mut self,
        process: &Process,
        channel: &Channel,
        thread: &Thread,
        go_on: bool,
    ) -> Result<Next, Failure> {
        let Some((from, left)) = self.wanted.take() else {
            return Ok(Next::RunsOn);
        };
        if let Some(fault) = left {
            if !go_on {
                return Err("the kernel has no place for its own registers".into());
            }
            return self.leave(process, channel, thread, Leaves::Fault, fault);
        }
        if !go_on {
            return self.leave(process, channel, thread, Leaves::WithoutPiece, (0, 0));
        }
        self.found = Some(from);
        // No change takes the piece away meanwhile. One that did before this has the thread ask again.
        let _memory = spent::stood(|| process.still());
        let compartment = &process.compartment;
        if process.pool.has_given(from) && !compartment.has_kernel(from) {
            // SAFETY: the lock is held.
            unsafe { attach(process, channel, from) }?;
        }
        Ok(Next::RunsOn)
    }

    /// Leaves the kernel's code where it is: all of its registers go into the kernel's memory, and with
    /// them the address and the error code of the fault, where one is why.
    fn leave(
        &mut self,
        process: &Process,
        channel: &Channel,
        thread: &Thread,
        why: Leaves,
        (address, code): (u64, u64),
    ) -> Result<Next, Failure> {
        let (base, state) = self
            .door
            .ok_or("a thread is in the kernel's code with no way in")?;
        let Some(words) = thread.left_words(address, code)? else {
            let at = registers::stands_at(thread)?;
            return Err(format!(
                "a thread cannot leave on its way into the kernel's code or back: at {at:#x}, for \
                 {why:?} at {address:#x}, error code {code:#x}; {}",
                thread.stuck()
            )
            .into());
        };
        gives_back(process, channel)?;
        let at = state - base;
        // It is attached, unless a change took it away since the thread entered.
        let _memory = spent::stood(|| process.still());
        if !process.pool.has_given(at) {
            let from = process.pool.start_of(at);
            self.wanted = Some((from, Some((address, code))));
            return Ok(Next::Piece(from));
        }
        spent::leaves(channel, why, self.call(process, base));
        // SAFETY: the kernel keeps the words and those around them for this thread, side by side in
        // one piece of its memory, which this process has while the lock is held.
        unsafe {
            hears_of_clock(process, thread, at);
            write_words(process, at, words);
            // Whoever sees that it left finds the words.
            (*process.pool.address(at).cast::<AtomicU32>()).store(OUTSIDE, Ordering::Release);
        }
        Ok(Next::Outside)
    }

    /// The kernel's process is done with what the thread left its compartment for, and `thread` is to go on
    /// with `frame`. Where it can it does that by itself, with the frame on its kernel stack. Otherwise this
    /// is `false`, and nothing is done.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(super) fn goes_back(&self, process: &Process, thread: &mut Thread, frame: &Frame) -> bool {
        let Some((base, _)) = self.door else {
            return false;
        };
        // No change takes the stack away meanwhile, and the thread asks for it as for any other piece if one does
        // before it is there.
        let _memory = spent::stood(|| process.still());
        registers::goes_back(thread, frame, |stack, words| {
            let at = stack - base;
            let last = at + (words.len() as u64 - 1) * 8;
            if !process.pool.has_given(at) || !process.pool.has_given(last) {
                return false;
            }
            for (word, at) in words.iter().zip((at..).step_by(8)) {
                // SAFETY: the thread's registers are there on its kernel stack whenever it is in the kernel's
                // code, and it is not. This process has the pieces while the lock is held.
                unsafe {
                    (*process.pool.address(at).cast::<AtomicU64>()).store(*word, Ordering::Relaxed)
                };
            }
            true
        })
    }

    /// What the thread's registers in the kernel's memory, which begins at `base` in the kernel's process,
    /// have for the number of the call it is in, in a build that counts. The lock of the process's memory
    /// is held.
    fn call(&self, _process: &Process, _base: u64) -> Option<u64> {
        #[cfg(feature = "settle-dump")]
        {
            // Where that is in the kernel's `struct pt_regs`.
            let at = self.stack - door::REGISTERS_LEN + door::NUMBER_AT - _base;
            // SAFETY: the kernel keeps the thread's registers there, and the process has the piece while
            // the lock is held.
            (_process.pool.has_given(at)).then(|| unsafe {
                (*_process.pool.address(at).cast::<AtomicU64>()).load(Ordering::Relaxed)
            })
        }
        #[cfg(not(feature = "settle-dump"))]
        None
    }
}

const _: () = assert!(CLOCK_AT + 32 <= door::TOGETHER);
