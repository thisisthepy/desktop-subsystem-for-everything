//! The way a system call takes from a guest process to the guest's kernel and back.
//!
//! The kernel is another host process, so a call crosses a process boundary twice. A channel
//! is one call's worth of memory that both processes map, and one channel serves one guest
//! thread: the thread that left the compartment writes into it why it left (a [`Request`]),
//! the kernel's thread for that guest thread reads it and writes what the guest thread does
//! next (a [`Reply`]).
//!
//! Each side first waits for the other by reading the shared memory for a short, bounded time,
//! and only then sleeps until the other side wakes it. While calls follow each other closely,
//! neither side sleeps, and a call costs no trip through the host's scheduler. When they stop,
//! both sides are asleep and nothing runs.
//!
//! To wait awake for a side that sleeps, or for one that works for longer than it takes to hand over,
//! costs both a processor and the time the host takes to find another one for the thread that wakes. So
//! where the host has one call that wakes the other side and sleeps, a side that finds the other asleep
//! hands over with it, and one that knows its wait to be long sleeps at once. What they know is how long
//! the kernel's side worked for a call and how long the thread ran before it asked the next thing, which
//! each writes beside what it says. Only calls for which both are short keep the two sides awake.

use std::cell::Cell;
use std::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

#[cfg(windows)]
#[path = "channel.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "channel.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "channel.macos.rs"]
mod host;

#[cfg(feature = "counts")]
#[path = "counts.rs"]
pub mod counts;

/// How many arguments a system call carries.
pub const ARGUMENTS: usize = 6;

/// One system call: its number and its arguments, as the guest's code left them in registers,
/// and the address of the instruction behind it. The kernel's filters of calls may ask where a
/// call was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub number: u64,
    pub arguments: [u64; ARGUMENTS],
    pub next: u64,
}

/// How many registers a frame has room for: enough for every processor this runs on.
pub const FRAME: usize = 40;

/// A thread's registers, in the order its processor's module gives.
pub type Frame = [u64; FRAME];

/// How many words an ARM64 thread's debug registers are ([`Reply::SetDebugPairs`]).
pub const DEBUG_PAIRS: usize = 64;

/// How many words an ARM64 thread's pointer authentication keys are ([`Reply::SetKeys`]): five
/// keys of two words each.
pub const KEYS: usize = 10;

/// How many words the shared memory has for a request or a reply: room for the longest.
const WORDS: usize = if FRAME > DEBUG_PAIRS {
    FRAME
} else {
    DEBUG_PAIRS
};

/// Why a guest thread left its compartment, or what it has done since the kernel's last
/// reply.
///
/// A frame is carried in the value itself, not behind a pointer: on a host whose guest threads
/// are taken in by a signal (Linux), the thread's side runs in the signal's handler, which takes
/// no memory from the heap.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The thread exists and has no registers yet. `place` is where in the process's
    /// compartment it runs: what the kernel marks on the process's line of stops
    /// ([`crate::Stops::stop`]) to stop this thread.
    Start { place: u32 },
    /// The code made a system call.
    Syscall(Call),
    /// The host's kernel broke off `call`, which it carried out for the code itself, when the
    /// kernel asked to have the thread: the call returned `result` (`-ERESTARTSYS` or
    /// `-ERESTART_RESTARTBLOCK`, as a raw call returns an error), and the registers stand after its
    /// instruction. The kernel makes it again or ends it as Linux does with a call a signal broke
    /// off: again, it is the host's kernel that makes it. With `-ERESTART_RESTARTBLOCK` the call
    /// is a wait on a futex until `until`, in nanoseconds on the host's clock the call names, and
    /// goes on to that moment. For any other call `until` is 0.
    Broke { call: Call, result: u64, until: u64 },
    /// The code touched an address in a way nothing attached there allows.
    Memory {
        address: u64,
        write: bool,
        execute: bool,
    },
    /// As [`Request::Memory`], in a process that the host has no memory for: a page of its own that
    /// the kernel mapped is not attached for that, and this may be the touch of it. The kernel makes
    /// room, and maps it again.
    Refused {
        address: u64,
        write: bool,
        execute: bool,
    },
    /// The processor raised an exception: an x86-64 one, by its vector.
    Fault { vector: u8 },
    /// The ARM64 processor raised an exception, which `syndrome` says (ESR_EL1, with its
    /// class in bits 26 to 31) and which touched `address` (FAR_EL1) when its class has one.
    Exception { syndrome: u64, address: u64 },
    /// The processor raised the debug exception, and said `status` of it, as the bits of DR6:
    /// which breakpoint the code met, or that it ran one instruction.
    Debug { status: u64 },
    /// Whether the thread took the debug registers the kernel gave ([`Reply::SetDebug`]). It
    /// does not when its processor refuses them, and is then as it was.
    DebugSet { taken: bool },
    /// Whether the ARM64 thread took the pointer authentication keys the kernel gave
    /// ([`Reply::SetKeys`]). It does not when its processor gives it no keys of its own, and is
    /// then as it was.
    KeysSet { taken: bool },
    /// The changes to the address space that the kernel asked to have applied are applied.
    Applied,
    /// The frame the kernel asked for.
    Frame(Frame),
    /// Said on a process's control channel: the process waits for the next thread to start
    /// ([`Reply::Spawn`]). The thread it started before runs, and waits on its own channel.
    Spawned,
    /// The thread's extended state is where the kernel asked for it, `len` bytes
    /// of an XSAVE area in the standard form, with the parts `features` names (as the bits
    /// of XCR0). `len` is 0 when the place the kernel gave does not hold the area.
    ///
    /// On a host whose guest processes do not have the pool (Linux) it is at `at` of the process,
    /// and stays there until the next reply. `at` is 0 on every other host.
    Extended { at: u64, len: u64, features: u64 },
    /// Whether the thread took the extended state the kernel gave. It does not when the area
    /// is not one the thread can have, and is then as it was.
    ExtendedSet { taken: bool },
    /// The process has nothing in its address space any more and takes its changes from the
    /// queue that [`Reply::Renew`] named.
    Renewed,
    /// Nothing of the program that ended is left in the process, and it waits for the next one's
    /// ([`Reply::Empty`]). It let go of `went` pieces of the kernel's memory, which it names in the channel
    /// ([`Channel::leave_pieces`]), and still has the others, which the kernel's code uses. With
    /// [`ALL_WENT`] it has none.
    Emptied { went: u64 },
    /// The socket the kernel asked for, as a handle of the process, or the host's error number
    /// when it has none. The process closes its handle when it has the next reply.
    Socket(Result<usize, i32>),
    /// What the word the kernel asked about held before the thread changed it
    /// ([`Reply::Word`]), or `None` when no page the process may write is there.
    Word(Option<u32>),
    /// What the host's kernel returned for a call the kernel had the thread make
    /// ([`Reply::Host`]), or for a filter it had it add ([`Reply::Narrow`]): the value, or the
    /// error's number negated, as a raw system call returns it.
    Done(u64),
    /// The kernel's own code, which runs for the thread in its compartment ([`Reply::Enter`]),
    /// reached for the 64 KiB from byte `from` of the kernel's memory, which the process does not
    /// have. [`Reply::Resume`] says that the queued changes give it them, and [`Reply::GoOutside`]
    /// that the kernel's process goes on instead.
    Piece { from: u64 },
    /// The kernel's own code left the compartment in the middle of its work, with all of its
    /// registers where [`Reply::Enter`] said. The kernel's process goes on from there, and the
    /// thread hears where its own code goes on ([`Reply::SetFrame`]).
    Outside,
    /// The kernel asked the thread to stop, and it left its code between two instructions.
    ///
    /// A stop that meets a thread on its way to the kernel for another reason is not lost:
    /// that request comes first, and this one follows it, at the latest when the thread's
    /// code would run on. So after a stop the kernel always hears from the thread, and may
    /// hear this once more than it still cares for; [`Reply::Resume`] is the answer then.
    Stopped,
}

/// The calls that take away memory a program has or change its rights: munmap(), mprotect(),
/// mremap() and madvise(), by the guest's numbers.
const MEMORY_CALLS: [u64; 4] = if cfg!(target_arch = "x86_64") {
    [11, 10, 25, 28]
} else {
    [215, 226, 216, 233]
};

impl Request {
    /// Whether what the kernel answers with is nearly always a change of the process's memory, and
    /// soon: a touch of a page that is not there, or a call that changes the memory map.
    fn changes_memory(&self) -> bool {
        match self {
            Request::Memory { .. } => true,
            Request::Syscall(call) => MEMORY_CALLS.contains(&call.number),
            _ => false,
        }
    }
}

/// What a guest thread does next. Before it runs code again, it applies the changes the
/// kernel queued for its process's address space. A frame is carried in the value, as in
/// [`Request`].
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Return from the system call with this result.
    Return(u64),
    /// Run on as the thread stands: after a fault the kernel mended.
    Resume,
    /// Apply the queued changes now and say [`Request::Applied`]: the kernel needs room in
    /// the queue before it can go on with the same call. Also sent on a process's control
    /// channel, when what is queued must hold for a thread whose code runs meanwhile.
    Apply,
    /// Send the thread's frame.
    WantFrame,
    /// Run on with exactly this frame.
    SetFrame(Frame),
    /// [`Reply::Enter`] with these three, [`Reply::SetState`] with the first `state` bytes the kernel left in
    /// the channel, where that is not 0, and [`Reply::SetFrame`], with nothing said in between: a program's
    /// first thread begins, on a thread of the host's that had a way into the kernel's code before. One
    /// that cannot do any of it ends its process.
    Begin {
        stack: u64,
        door: u64,
        enter: u64,
        state: u64,
        frame: Frame,
    },
    /// Write the thread's extended state (its floating point and vector registers, as an
    /// XSAVE area in the standard form) into the pool at `at`, where `len` bytes are free
    /// for it, and say [`Request::Extended`]. It is what a signal's frame holds.
    WantExtended { at: u64, len: u64 },
    /// Replace the thread's extended state with the `len` bytes of a standard XSAVE area in
    /// the pool at `at`, and say [`Request::ExtendedSet`]: a signal's handler returned. On a host
    /// whose guest processes do not have the pool, `at` is where [`Request::Extended`] said the
    /// state is, and the kernel's process wrote the bytes there.
    SetExtended { at: u64, len: u64 },
    /// As [`Reply::WantExtended`], but leave the area in the channel ([`Channel::leave_state`]):
    /// from a kernel whose process maps only the parts of the pool that its guest reaches.
    WantState,
    /// As [`Reply::SetExtended`], with the first `len` bytes the kernel left in the channel.
    SetState { len: u64 },
    /// Give the thread these debug registers, DR0 to DR3 and then DR7, from its next run on,
    /// and say [`Request::DebugSet`]: a debugger set a breakpoint or a watchpoint.
    SetDebug([u64; 5]),
    /// Give the ARM64 thread these debug registers from its next run on, and say
    /// [`Request::DebugSet`]: each breakpoint's value and control register (DBGBVR<n>_EL1,
    /// DBGBCR<n>_EL1) for sixteen, then each watchpoint's (DBGWVR<n>_EL1, DBGWCR<n>_EL1) for
    /// sixteen, with those the processor does not have at 0.
    SetDebugPairs([u64; DEBUG_PAIRS]),
    /// Give the ARM64 thread these pointer authentication keys from its next run on, and say
    /// [`Request::KeysSet`]: each key low then high, APIA, APIB, APDA, APDB and APGA. `enabled`
    /// turns on those of the first four that sign and authenticate, a bit each in that order.
    SetKeys { keys: [u64; KEYS], enabled: u64 },
    /// The process runs another program from here on, in an address space of its own: let go
    /// of everything attached, take changes from the empty queue in `changes_pages` pages of
    /// the pool from `changes_at`, and say [`Request::Renewed`]. The thread is the process's
    /// only one, and is as a new one from then on: nothing of the old program's registers is left.
    ///
    /// After [`Reply::Empty`] the process may not have the queue's piece of the pool, and `piece` is its
    /// own handle of it then, which takes the place of what it has there. It is 0 for a process that has
    /// the piece already.
    Renew {
        changes_at: u64,
        changes_pages: u64,
        piece: u64,
    },
    /// The program ended by itself, and the process is to wait for the next child of the same parent:
    /// let go of all that was the program's, its memory, its registers, the files' handles, and what
    /// this side of the channel and the process's own memory still say of them, and then say
    /// [`Request::Emptied`]. The kernel's work for the program is all done. [`Reply::Renew`] or the end
    /// of the process comes next. A process that cannot ends itself.
    ///
    /// What of the kernel's memory only the kernel's code used there may stay: it is the same for every
    /// program, and no program reaches it.
    Empty,
    /// Start another thread of the process on the channel these handles open (the process's
    /// own, from [`Channel::handles`] as the kernel's side gave them to it). Sent on the
    /// process's control channel only, which then says [`Request::Spawned`] again. The new
    /// thread asks for its registers with [`Request::Start`].
    Spawn([usize; 3]),
    /// Make a socket of the host's and say [`Request::Socket`]. To the host it is this process
    /// that reaches the network with it, whoever uses it then. On the process's control channel
    /// [`Reply::Resume`] comes next, when the kernel's process has its own.
    Socket(Socket),
    /// Say over this pipe, one end of it as a handle of the process, which is to close it, which
    /// pages of files the process holds. Sent on the process's control channel only, which then
    /// says [`Request::Spawned`] again at once, and only where the kernel's process cannot learn it
    /// from the host.
    Files(usize),
    /// Hold no page of a file that the process only reads, until its code touches it again, and
    /// close this pipe, one end of it as a handle of the process, when that is done. Sent on the
    /// process's control channel only, which then says [`Request::Spawned`] again at once.
    LetGo(usize),
    /// Do an atomic operation on the 4 bytes at `address` of the process, in its memory, and say
    /// [`Request::Word`]: a futex's operation (`op` 0 to 4: set, add, or, and not, exclusive or,
    /// with `operand`), or with `op` 16 a compare and exchange that writes `operand` where the
    /// word holds `expected`. The changes queued for the process are applied before.
    Word {
        address: u64,
        op: u32,
        operand: u32,
        expected: u32,
    },
    /// The thread ends. The process and its other threads go on.
    End,
    /// As [`Reply::End`], but the host's thread stays, and is the next one that the process begins: it says
    /// [`Request::Start`] on the same channel. Nothing of the thread before it is left in its registers. One
    /// that nobody needs for long closes the channel ([`Channel::withdraws`]) and goes.
    Again,
    /// Make the call on the host after all, as the guest's code made it or with what the kernel
    /// changed in it, and return to the guest's code with what the host's kernel returns: the
    /// kernel checked it, and the host executes it. Only a host whose kernel is Linux sends it,
    /// where a guest process's code runs with no compartment.
    Pass(Call),
    /// Make this call on the host from the process's own code and say [`Request::Done`]: what the
    /// kernel needs the host process to do for it, such as closing the host's descriptor of a
    /// guest descriptor that is gone. Only a host whose kernel is Linux sends it.
    Host(Call),
    /// Make this futex call on the host from the process's own code and say [`Request::Done`]:
    /// one the kernel took, whose word's waiters are in the host's queues. With `place` 6 it is
    /// made as it is; otherwise its argument `place` points at a time of the process's own code,
    /// `until`, in seconds and nanoseconds. A thread the kernel wants meanwhile
    /// ([`crate::Stops::stop`]) leaves its wait, which has then failed with EINTR. Only a host
    /// whose kernel is Linux sends it.
    Wait {
        call: Call,
        place: u64,
        until: [u64; 2],
    },
    /// Send these calls, which the list passes, to the kernel from now on, on this thread, and say
    /// [`Request::Done`]: the guest's own seccomp filter might not allow them, or a debugger follows
    /// the thread. `calls` is a bit for each call's number, and `all` all calls. `monotonic` is
    /// those that name a time on the monotonic clock: the thread is in a time namespace. Only a host
    /// whose kernel is Linux sends it.
    Narrow {
        calls: [u64; NARROWED],
        all: bool,
        monotonic: bool,
    },
    /// The process ends with this status, whatever its other threads are doing.
    Exit(i32),
    /// From here on the thread's system calls enter the kernel's own code in the compartment. Say
    /// [`Request::Done`], with the host's number of the thread, or why there is no way in ([`no_way`]).
    /// The addresses are of the kernel's memory.
    ///
    /// `enter` is the function they enter, with the thread's registers on the stack that ends at
    /// `stack`. At `door` is the word that says where the thread is (`door::USER` and those after
    /// it), and 8 bytes on are the [`LEFT_WORDS`] words for the registers of the kernel's code
    /// when it leaves the compartment.
    Enter { stack: u64, door: u64, enter: u64 },
    /// The kernel's code does not go on in the compartment: say [`Request::Outside`].
    GoOutside,
}

/// What [`Reply::Enter`] is answered with when the thread has no way into the kernel's code. A thread's number
/// has 32 bits, and these are above them.
pub mod no_way {
    /// The process was not told where the kernel's memory is as it started.
    pub const NOT_TOLD: u64 = 1 << 32;
    /// A compartment of this computer has too few addresses for the kernel's memory.
    pub const NO_ROOM: u64 = 2 << 32;

    /// `answer` in words, or `None` when it is a thread's number.
    pub fn says(answer: u64) -> Option<&'static str> {
        match answer {
            1..NOT_TOLD => None,
            NOT_TOLD => Some("the process was not told where the kernel's memory is as it started"),
            NO_ROOM => Some("a compartment has too few addresses for the kernel's memory"),
            _ => Some("the process says no reason"),
        }
    }
}

/// The registers of the kernel's code that left a compartment in the middle of its work: the general
/// ones, the instruction pointer, the flags, the address of the last page fault, an exception's error
/// code, and the bases of FS and GS that the thread's own code has. On ARM64 the syndrome of an exception
/// comes before its address, and the last is the thread pointer of the thread's own code.
pub const LEFT_WORDS: usize = if cfg!(target_arch = "aarch64") {
    37
} else {
    22
};

impl Reply {
    /// Which reply it is, without what it carries: for telling what a thread was asked.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Return(..) => "Return",
            Self::Resume => "Resume",
            Self::Apply => "Apply",
            Self::WantFrame => "WantFrame",
            Self::SetFrame(..) => "SetFrame",
            Self::Begin { .. } => "Begin",
            Self::WantExtended { .. } => "WantExtended",
            Self::SetExtended { .. } => "SetExtended",
            Self::WantState => "WantState",
            Self::SetState { .. } => "SetState",
            Self::SetDebug(..) => "SetDebug",
            Self::SetDebugPairs(..) => "SetDebugPairs",
            Self::SetKeys { .. } => "SetKeys",
            Self::Renew { .. } => "Renew",
            Self::Empty => "Empty",
            Self::Spawn(..) => "Spawn",
            Self::Socket(..) => "Socket",
            Self::Files(..) => "Files",
            Self::LetGo(..) => "LetGo",
            Self::Word { .. } => "Word",
            Self::End => "End",
            Self::Again => "Again",
            Self::Pass(..) => "Pass",
            Self::Host(..) => "Host",
            Self::Wait { .. } => "Wait",
            Self::Narrow { .. } => "Narrow",
            Self::Exit(..) => "Exit",
            Self::Enter { .. } => "Enter",
            Self::GoOutside => "GoOutside",
        }
    }
}

impl Request {
    /// The request as a message tells it: with what it carries where that is a few words, and as its
    /// name alone where it is a call or a thread's registers.
    pub fn told(&self) -> String {
        const SHORT: usize = 80;
        let mut told = format!("{self:?}");
        if told.len() > SHORT {
            let name = told.find(|it: char| !it.is_alphanumeric());
            told.truncate(name.unwrap_or(SHORT));
        }
        told
    }
}

/// How many words [`Reply::Narrow`] names its calls in.
pub const NARROWED: usize = 8;

/// What a socket of the host's is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Socket {
    pub ipv6: bool,
    /// UDP, not TCP.
    pub datagrams: bool,
    /// No socket: a handle for echo requests of ICMP, which the host sends for any program.
    pub echoes: bool,
}

/// The most bytes of a thread's extended state that go through its channel: all that a thread of a
/// compartment has. An x86-64 one's parts ([`crate::extended::USER`]) end with those of the
/// protection keys, at byte 2696, and an ARM64 one's records are 528 bytes and, with SVE registers
/// of up to 512 bits, 2200 more. The channel's page has the room.
pub const STATE: usize = 2752;

/// [`Request::Emptied`] of a process that has no piece of the kernel's memory any more.
pub const ALL_WENT: u64 = u64::MAX;

const WANT_STATE: u32 = 25;
const SET_STATE: u32 = 26;
const START: u32 = 1;
const SYSCALL: u32 = 2;
const MEMORY: u32 = 3;
const FAULT: u32 = 4;
const APPLIED: u32 = 5;
const FRAME_SENT: u32 = 6;
const SPAWNED: u32 = 7;
const STOPPED: u32 = 8;
const EXTENDED: u32 = 9;
const EXTENDED_SET: u32 = 10;
const RENEWED: u32 = 11;
const SOCKET_MADE: u32 = 12;
const NO_SOCKET: u32 = 13;
const WORD_HELD: u32 = 14;
const NO_WORD: u32 = 15;
const DEBUG: u32 = 16;
const DEBUG_SET: u32 = 17;
const DONE: u32 = 18;
const BROKE: u32 = 19;
const EXCEPTION: u32 = 20;
const KEYS_SET: u32 = 21;
const REFUSED: u32 = 22;
const PIECE: u32 = 23;
const OUTSIDE: u32 = 24;
const EMPTIED: u32 = 25;

const RETURN: u32 = 1;
const RESUME: u32 = 2;
const APPLY: u32 = 3;
const WANT_FRAME: u32 = 4;
const SET_FRAME: u32 = 5;
const EXIT: u32 = 6;
const SPAWN: u32 = 7;
const END: u32 = 8;
const WANT_EXTENDED: u32 = 9;
const SET_EXTENDED: u32 = 10;
const RENEW: u32 = 11;
const SOCKET: u32 = 12;
const WORD: u32 = 15;
const SET_DEBUG: u32 = 16;
const PASS: u32 = 17;
const HOST: u32 = 18;
const NARROW: u32 = 19;
const SET_DEBUG_PAIRS: u32 = 20;
const SET_KEYS: u32 = 21;
const WAIT: u32 = 22;
const FILES: u32 = 27;
const LET_GO: u32 = 28;
const ENTER: u32 = 29;
const GO_OUTSIDE: u32 = 30;
const EMPTY: u32 = 31;
const AGAIN: u32 = 32;
const BEGIN: u32 = 33;

const IDLE: u32 = 0;
const CALLED: u32 = 1;
const TAKEN: u32 = 2;
const ANSWERED: u32 = 3;
const CLOSED: u32 = 4;
/// As [`CALLED`], of a thread that may take back what it asked ([`Channel::request_near`]). Whoever of the
/// two sides puts another state in the place of this one has what the thread left.
const NEARBY: u32 = 5;

/// What the kernel's word of sleep holds while the thread runs free ([`Channel::let_go`]): the
/// thread's side rings its process's bell when it asks, rather than waking a sleeper. A thread
/// whose side cannot ring a bell is never let go.
pub const AWAY: u32 = 2;

/// How long a thread that was let go runs, in nanoseconds, before the host is asked again how much
/// of it was its kernel's. The host itself finds that out at its ticks, which are no closer.
const PARTED: u64 = 1_000_000;

/// What `in_host` of a [`Slot`] is for a thread that ran in the host's kernel alone.
const WHOLE: u64 = 1 << 16;

/// What both processes map. A fresh mapping is all zeroes, which is an idle channel.
#[repr(C, align(64))]
pub(crate) struct Slot {
    state: AtomicU32,
    kernel_asleep: AtomicU32,
    caller_asleep: AtomicU32,
    // Which request, then which reply, and the words that belong to it.
    kind: AtomicU32,
    words: [AtomicU64; WORDS],
    // The thread's extended state on its way to the kernel or back, touched only then.
    state_of: [AtomicU64; STATE / 8],
    // The thread's registers beside its request, and whether they are there ([`Channel::leave_frame`]).
    frame_there: AtomicU32,
    // How many pieces of the thread's memory are in `state_of` ([`Channel::leave_inputs`]).
    inputs_there: AtomicU32,
    frame_of: [AtomicU64; FRAME],
    // The call the thread has the host's kernel make, and how often it began or ended one: odd
    // while it is in one ([`Channel::waits_in`]).
    waits: AtomicU32,
    waits_in: [AtomicU64; 3 + ARGUMENTS],
    // Where the registers of the thread that asks are ([`Channel::stands_at`]).
    stands: [AtomicU64; STANDS],
    // Of a thread the kernel let go: what its clock said when it had its last answer, and what it
    // ran since, until the kernel's side has it ([`Channel::ran`]).
    used: AtomicU64,
    ran: [AtomicU64; 2],
    // How the host shared out the thread's time when it was last asked, how long the thread ran
    // since then, and the part of the host's kernel between the last two times, of [`WHOLE`].
    parts: [AtomicU64; 2],
    unparted: AtomicU64,
    in_host: AtomicU64,
    // How long the thread was at something else before this request, and how long the kernel's side
    // was at the last one, in nanoseconds. A guest process may write anything there: it is only ever
    // the choice between a short wait awake and none.
    ran_for: AtomicU32,
    // [`UNTIMED`] when the kernel's side did not look: the thread's own clock says it then.
    worked: AtomicU32,
    // Whether the thread expects its answer to take long, and so sleeps for it.
    expects_long: AtomicU32,
    // The kernel's side was rung beside the channel, and found nothing asked ([`Channel::reply_and_next_beside`]).
    rung: AtomicU32,
    // Odd while the thread waits for an event beside its answer, or may ([`Channel::request_near`]), and one more
    // each time.
    beside: AtomicU32,
    #[cfg(feature = "counts")]
    counts: counts::Kept,
}

impl Slot {
    /// Counts what the calling thread, which was let go, ran since it had its last answer. How long
    /// that is its own clock says to the moment. How much of it was the host's kernel's is what the
    /// host says of the last [`PARTED`] or more: asking that takes longer than the clock does.
    fn count(&self) {
        // From here on when it is let go only after it had its next answer ([`Channel::will_ring`]).
        let now = host::used();
        let ran = now.saturating_sub(self.used.swap(now, Ordering::Relaxed));
        let unparted = (self.unparted.load(Ordering::Relaxed)).saturating_add(ran);
        let asks = unparted >= PARTED;
        self.unparted
            .store(if asks { 0 } else { unparted }, Ordering::Relaxed);
        if asks {
            let now = host::parts();
            let before = (self.parts.each_ref()).map(|part| part.load(Ordering::Relaxed));
            for (part, now) in self.parts.iter().zip(now) {
                part.store(now, Ordering::Relaxed);
            }
            if let Some(part) = part_in_host(before, now) {
                self.in_host.store(part, Ordering::Relaxed);
            }
        }
        let in_host = share(ran, self.in_host.load(Ordering::Relaxed));
        // Whoever finds them here finds that the thread is no longer let go ([`Channel::runs`]).
        self.ran[0].fetch_add(ran - in_host, Ordering::Release);
        self.ran[1].fetch_add(in_host, Ordering::Release);
    }
}

/// How much of the time between two answers of [`host::parts`] was the host's kernel's, of
/// [`WHOLE`]. `None` when there was none between them.
fn part_in_host(before: [u64; 2], now: [u64; 2]) -> Option<u64> {
    let [own, host] = [0, 1].map(|at| u128::from(now[at].saturating_sub(before[at])));
    let part = (host * u128::from(WHOLE)).checked_div(own + host)?;
    u64::try_from(part).ok()
}

/// `part` of `ran`, which is never more than all of it: the words are in the guest's reach.
fn share(ran: u64, part: u64) -> u64 {
    (u128::from(ran) * u128::from(part.min(WHOLE)) / u128::from(WHOLE)) as u64
}

/// How many words a thread says of where its registers are ([`Channel::stands_at`]).
pub const STANDS: usize = 3;

/// Which of the two sleepers a wake is for.
#[derive(Clone, Copy)]
pub(crate) enum Side {
    Kernel,
    Caller,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Kernel => Self::Caller,
            Self::Caller => Self::Kernel,
        }
    }
}

/// What one end remembers of how the channel is used, in its own process's memory: when it last had
/// something from the other side, and what was followed by a long wait when it was last said.
#[derive(Default)]
struct Pace {
    /// By [`Side`]: when it last had something from the other side, or said something to it.
    since: [AtomicU64; 2],
    /// Whether the kernel's side times its work for the request it has.
    timed: AtomicBool,
    /// By [`Side`]: a bit for each of [`SAID`] things.
    long: [[AtomicU64; 2]; 2],
    /// Which of them the kernel's side answered last.
    answered: AtomicU32,
}

/// What the kernel's side says of its work for a request that it took awake for a thread that stays awake:
/// the thread's own wait is as long as that, and is timed anyway. So a call for which both stay awake
/// takes two looks at the host's clock and not four.
const UNTIMED: u32 = u32::MAX;

/// How many things are told apart: system calls by the end of their numbers, then every other request,
/// then every answer after which the thread runs none of its code.
const SAID: u32 = 128;

/// What a request is among [`SAID`] things.
fn asked_of(kind: u32, first: u64) -> u32 {
    match kind {
        SYSCALL => first as u32 % 64,
        _ => 64 + kind % 32,
    }
}

/// What an answer to `asked` is among them. When the code runs on, what it does then goes with what it
/// asked; else with what its process is asked now.
fn answer_of(kind: u32, asked: u32) -> u32 {
    match kind {
        RETURN | RESUME | SET_FRAME | BEGIN => asked,
        _ => 96 + kind % 32,
    }
}

impl Pace {
    /// `side` has something from the other now, or has said something. How long the last time is ago, in
    /// nanoseconds.
    fn turns(&self, side: Side) -> u32 {
        let now = host::now();
        let since = self.since[side as usize].swap(now, Ordering::Relaxed);
        now.saturating_sub(since).min(u64::from(UNTIMED) - 1) as u32
    }

    /// `side` said `what`, and the other was at it for `took`.
    fn learn(&self, side: Side, what: u32, took: u32) {
        let (word, bit) = self.place(side, what);
        let was = word.load(Ordering::Relaxed);
        let is = if long(took) { was | bit } else { was & !bit };
        if is != was {
            word.store(is, Ordering::Relaxed);
        }
    }

    /// Whether the other side was at `what` for long when `side` said it last.
    fn is_long(&self, side: Side, what: u32) -> bool {
        let (word, bit) = self.place(side, what);
        word.load(Ordering::Relaxed) & bit != 0
    }

    fn place(&self, side: Side, what: u32) -> (&AtomicU64, u64) {
        let what = what % SAID;
        (
            &self.long[side as usize][what as usize / 64],
            1 << (what % 64),
        )
    }
}

/// Whether to hand over costs less than to wait awake for `took` nanoseconds.
fn long(took: u32) -> bool {
    u128::from(took) >= Channel::HANDED.as_nanos()
}

/// How a side waits ([`Channel::wait`]).
#[derive(Clone, Copy)]
struct Waits {
    /// For a short time awake, before it sleeps.
    awake: bool,
    /// The other side sleeps, and this one has not woken it for what it said.
    owes: bool,
    /// For that short time once more, from when the kernel's side is seen to work on what was asked.
    twice: bool,
    /// What else ends the sleep, as the host knows it. No side waits awake or hands over with one.
    beside: Option<usize>,
}

/// A side that owes no wake and waits awake before it sleeps.
const NEAR: Waits = Waits {
    awake: true,
    owes: false,
    twice: false,
    beside: None,
};

/// The thread was rung and has its request back ([`Channel::request_near`]): the kernel's side knows nothing of
/// it, and is with the answer before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Back;

/// What a thread that asks as [`Channel::request_near`] waits for beside its answer.
struct Beside<'a> {
    event: usize,
    back: &'a Cell<bool>,
}

/// What ended a side's sleep that had something beside its own event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Woken {
    Itself,
    Beside,
    /// The time was over.
    Late,
    /// The host does not let it sleep so, and it did not.
    Refused,
}

/// Why the kernel's side stays no longer near a thread that runs on ([`Channel::stay`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stayed {
    /// The thread asked for something, or the channel is closed: [`Channel::next`] does not wait.
    Asked,
    /// Something else wants the kernel's side.
    Broken,
    /// The thread waits in a call of the host's ([`Channel::waits_in`]).
    Waits,
}

#[cfg(target_os = "linux")]
pub use host::{Channels, Order};

/// One end of a channel. The same type serves both ends: the guest thread's side uses
/// [`Channel::request`], the kernel's side [`Channel::next`] and [`Channel::reply`].
pub struct Channel {
    shared: host::Shared,
    spin: Duration,
    pace: Pace,
}

impl Channel {
    /// How long a side reads the shared memory before it sleeps, unless told otherwise. It is
    /// a few times what the other side needs to answer a call that does not block.
    pub const SPIN: Duration = Duration::from_micros(20);

    /// What it costs to hand over to the other side and to be handed back, in time and on the two sides'
    /// processors together: 6 to 12 us on a PC with Windows (examples/cost.rs). A side that waits awake
    /// for longer than that costs more than one that sleeps at once.
    const HANDED: Duration = Duration::from_micros(10);

    /// Makes a channel. `spin` is how long this end waits awake before it sleeps.
    pub fn create(spin: Duration) -> std::io::Result<Self> {
        Ok(Self {
            shared: host::Shared::create()?,
            spin,
            pace: Pace::default(),
        })
    }

    /// This process's handles of the channel. Another process opens the channel's other end
    /// from handles of its own to the same three things, which whoever started it gives it.
    pub fn handles(&self) -> [usize; 3] {
        self.shared.handles()
    }

    /// Opens a channel from the handles its maker gave.
    ///
    /// # Safety
    ///
    /// `handles` are this process's own handles of a channel, from [`Channel::handles`] of the
    /// process that made it, and nothing else uses or closes them.
    pub unsafe fn open(handles: [usize; 3], spin: Duration) -> std::io::Result<Self> {
        Ok(Self {
            // SAFETY: the caller's contract.
            shared: unsafe { host::Shared::open(handles)? },
            spin,
            pace: Pace::default(),
        })
    }

    fn slot(&self) -> &Slot {
        self.shared.slot()
    }

    fn put(&self, kind: u32, words: &[u64]) {
        let slot = self.slot();
        for (to, &from) in slot.words.iter().zip(words) {
            to.store(from, Ordering::Relaxed);
        }
        slot.kind.store(kind, Ordering::Relaxed);
    }

    fn word(&self, index: usize) -> u64 {
        self.slot().words[index].load(Ordering::Relaxed)
    }

    /// Writes a call: its number, its arguments, and where it goes on.
    fn put_call(&self, kind: u32, call: &Call) {
        let mut words = [0; 2 + ARGUMENTS];
        words[0] = call.number;
        words[1..=ARGUMENTS].copy_from_slice(&call.arguments);
        words[1 + ARGUMENTS] = call.next;
        self.put(kind, &words);
    }

    /// Reads what [`Channel::put_call`] wrote.
    fn read_call(&self) -> Call {
        Call {
            number: self.word(0),
            arguments: std::array::from_fn(|index| self.word(index + 1)),
            next: self.word(1 + ARGUMENTS),
        }
    }

    /// Leaves `area`, a thread's extended state, for the other side: the thread before it says
    /// [`Request::Extended`], the kernel's side before [`Reply::SetState`]. `false`, with nothing
    /// left there, when it is longer than [`STATE`].
    pub fn leave_state(&self, area: &[u8]) -> bool {
        if area.len() > STATE {
            return false;
        }
        // It takes their place.
        self.slot().inputs_there.store(0, Ordering::Relaxed);
        for (to, from) in self.slot().state_of.iter().zip(area.chunks(8)) {
            let mut word = [0; 8];
            word[..from.len()].copy_from_slice(from);
            to.store(u64::from_le_bytes(word), Ordering::Relaxed);
        }
        true
    }

    /// The `len` bytes the other side left ([`Channel::leave_state`]). `None` for more than there
    /// can be: the number comes from the other process.
    pub fn state_left(&self, len: u64) -> Option<Vec<u8>> {
        let len = usize::try_from(len).ok().filter(|&len| len <= STATE)?;
        let words = self.slot().state_of[..len.div_ceil(8)].iter();
        let mut area: Vec<u8> = words
            .flat_map(|word| word.load(Ordering::Relaxed).to_le_bytes())
            .collect();
        area.truncate(len);
        Some(area)
    }

    /// Leaves the numbers of `pieces` for the other side, before [`Request::Emptied`], and says how many
    /// there are. [`ALL_WENT`], with nothing left there, when they are more than there is room for.
    pub fn leave_pieces(&self, pieces: &[u32]) -> u64 {
        let area: Vec<u8> = pieces.iter().flat_map(|it| it.to_le_bytes()).collect();
        match self.leave_state(&area) {
            true => pieces.len() as u64,
            false => ALL_WENT,
        }
    }

    /// The numbers that the other side left ([`Channel::leave_pieces`]). `None` for more than there can
    /// be, as with [`ALL_WENT`].
    pub fn pieces_left(&self, count: u64) -> Option<Vec<u32>> {
        let area = self.state_left(count.checked_mul(4)?)?;
        let numbers = area.chunks_exact(4);
        Some(
            numbers
                .map(|it| u32::from_le_bytes([it[0], it[1], it[2], it[3]]))
                .collect(),
        )
    }

    /// Forgets all that the thread and the kernel said here for a program that ended, before the
    /// thread asks again: what a request or an answer held, and what was left beside them. What says
    /// how the channel is used stays. For a thread that has just had [`Reply::Empty`]
    /// or [`Reply::Again`].
    pub fn forget(&self) {
        let slot = self.slot();
        slot.frame_there.store(0, Ordering::Relaxed);
        slot.inputs_there.store(0, Ordering::Relaxed);
        let words = slot.words.iter().chain(&slot.frame_of);
        for word in words.chain(&slot.waits_in) {
            word.store(0, Ordering::Relaxed);
        }
        // Most of it was never touched, and to write there would have it take memory.
        for word in &slot.state_of {
            if word.load(Ordering::Relaxed) != 0 {
                word.store(0, Ordering::Relaxed);
            }
        }
    }

    /// Leaves words of the thread's memory beside the call it makes next, each piece with its address:
    /// what the kernel reads for that call in any case, which then does not have to be read out of this
    /// process. They lie where the thread's extended state goes, which nobody needs until the kernel
    /// asks for it, and are gone with the first answer. `false`, with nothing left there, when they are
    /// more than there is room for.
    pub fn leave_inputs(&self, pieces: &[(u64, &[u32])]) -> bool {
        let slot = self.slot();
        let taken = pieces.iter().map(|(_, words)| 2 + words.len().div_ceil(2));
        if taken.sum::<usize>() > slot.state_of.len() {
            return false;
        }
        let words = pieces.iter().flat_map(|(address, words)| {
            let pairs = (words.chunks(2))
                .map(|pair| u64::from(pair[0]) | u64::from(*pair.get(1).unwrap_or(&0)) << 32);
            [*address, 4 * words.len() as u64].into_iter().chain(pairs)
        });
        for (to, word) in slot.state_of.iter().zip(words) {
            to.store(word, Ordering::Relaxed);
        }
        // Seen with the request, which is stored after it.
        slot.inputs_there
            .store(pieces.len() as u32, Ordering::Relaxed);
        true
    }

    /// Reads the bytes from `address` of the thread's memory into `bytes`, if the thread left all of
    /// them beside its call ([`Channel::leave_inputs`]). `None` when it left nothing. Everything here is
    /// the other process's word, and may change at any time, as its memory may.
    pub fn input(&self, address: u64, bytes: &mut [u8]) -> Option<bool> {
        let slot = self.slot();
        let pieces = slot.inputs_there.load(Ordering::Relaxed);
        if pieces == 0 {
            return None;
        }
        let mut rest = &slot.state_of[..];
        for _ in 0..pieces {
            let [from, len, after @ ..] = rest else { break };
            let from = from.load(Ordering::Relaxed);
            let len = usize::try_from(len.load(Ordering::Relaxed)).unwrap_or(usize::MAX);
            let Some((words, next)) = after.split_at_checked(len.div_ceil(8)) else {
                break;
            };
            rest = next;
            let first = address.checked_sub(from).map(usize::try_from);
            let Some(Ok(first)) = first else { continue };
            if first > len || len - first < bytes.len() {
                continue;
            }
            for (at, byte) in (first..).zip(bytes) {
                *byte = words[at / 8].load(Ordering::Relaxed).to_le_bytes()[at % 8];
            }
            return Some(true);
        }
        Some(false)
    }

    /// Leaves the thread's registers beside the request it makes next, for one that the kernel reads
    /// all of them for in any case: it does not have to ask for them then ([`Reply::WantFrame`]).
    pub fn leave_frame(&self, frame: &Frame) {
        let slot = self.slot();
        for (to, from) in slot.frame_of.iter().zip(frame) {
            to.store(*from, Ordering::Relaxed);
        }
        // Seen with the request, which is stored after it.
        slot.frame_there.store(1, Ordering::Relaxed);
    }

    /// The registers the thread left beside the request that waits for its answer, if it did: what
    /// it would say to [`Reply::WantFrame`].
    pub fn frame_left(&self) -> Option<Frame> {
        let slot = self.slot();
        (slot.frame_there.load(Ordering::Relaxed) == 1)
            .then(|| std::array::from_fn(|index| slot.frame_of[index].load(Ordering::Relaxed)))
    }

    fn frame(&self) -> Frame {
        std::array::from_fn(|index| self.word(index))
    }

    /// Tells the kernel's side why the thread left its compartment and waits for what it does
    /// next. `None` when the channel is closed, before or during the wait.
    pub fn request(&self, request: Request) -> Option<Reply> {
        self.ask(request, None, None)
    }

    /// [`Channel::request`] that calls `meanwhile` once if the answer takes longer than `long`.
    pub fn request_or_after(
        &self,
        request: Request,
        long: Duration,
        meanwhile: &dyn Fn(),
    ) -> Option<Reply> {
        self.ask(request, Some((long, meanwhile)), None)
    }

    /// As [`Channel::request_or_after`], and the kernel's side is not woken for the request: it takes it when it
    /// is woken by something else ([`Channel::reply_and_next_beside`]). Until then the thread waits for `beside`
    /// as well, an event of the host's, and has the request back once that is rung.
    pub fn request_near(
        &self,
        request: Request,
        (long, meanwhile): (Duration, &dyn Fn()),
        beside: usize,
    ) -> Result<Option<Reply>, Back> {
        let back = Cell::new(false);
        let near = Beside {
            event: beside,
            back: &back,
        };
        let reply = self.ask(request, Some((long, meanwhile)), Some(near));
        match back.get() {
            true => Err(Back),
            false => Ok(reply),
        }
    }

    /// Whether the thread runs, or is about to: it waits for nothing of the kernel's side's. One that wrote what
    /// it changed before it asks this, and one that has its request back, see each other.
    pub fn runs_its_code(&self) -> bool {
        fence(Ordering::SeqCst);
        matches!(self.slot().state.load(Ordering::SeqCst), IDLE | ANSWERED)
    }

    /// Whether the wait of the last request is over: there is an answer, or the channel is
    /// closed. For what [`Channel::request_or_after`] calls, which the answer waits for.
    pub fn answered(&self) -> bool {
        let state = self.slot().state.load(Ordering::SeqCst);
        state == ANSWERED || state == CLOSED
    }

    fn ask(
        &self,
        request: Request,
        late: Option<(Duration, &dyn Fn())>,
        near: Option<Beside<'_>>,
    ) -> Option<Reply> {
        let slot = self.slot();
        let changes_memory = request.changes_memory();
        #[cfg(feature = "counts")]
        let asking = counts::Asking::of(&request);
        match &request {
            Request::Start { place } => self.put(START, &[*place as u64]),
            Request::Syscall(call) => self.put_call(SYSCALL, call),
            Request::Broke {
                call,
                result,
                until,
            } => {
                let mut words = [0; 4 + ARGUMENTS];
                words[0] = call.number;
                words[1..=ARGUMENTS].copy_from_slice(&call.arguments);
                words[1 + ARGUMENTS] = call.next;
                words[2 + ARGUMENTS] = *result;
                words[3 + ARGUMENTS] = *until;
                self.put(BROKE, &words);
            }
            Request::Memory {
                address,
                write,
                execute,
            } => self.put(MEMORY, &[*address, *write as u64, *execute as u64]),
            Request::Refused {
                address,
                write,
                execute,
            } => self.put(REFUSED, &[*address, *write as u64, *execute as u64]),
            Request::Fault { vector } => self.put(FAULT, &[*vector as u64]),
            Request::Exception { syndrome, address } => {
                self.put(EXCEPTION, &[*syndrome, *address]);
            }
            Request::Debug { status } => self.put(DEBUG, &[*status]),
            Request::DebugSet { taken } => self.put(DEBUG_SET, &[*taken as u64]),
            Request::KeysSet { taken } => self.put(KEYS_SET, &[*taken as u64]),
            Request::Applied => self.put(APPLIED, &[]),
            Request::Frame(frame) => self.put(FRAME_SENT, frame),
            Request::Spawned => self.put(SPAWNED, &[]),
            Request::Stopped => self.put(STOPPED, &[]),
            Request::Renewed => self.put(RENEWED, &[]),
            Request::Emptied { went } => self.put(EMPTIED, &[*went]),
            Request::Extended { at, len, features } => {
                self.put(EXTENDED, &[*len, *features, *at]);
            }
            Request::ExtendedSet { taken } => self.put(EXTENDED_SET, &[*taken as u64]),
            Request::Socket(Ok(socket)) => self.put(SOCKET_MADE, &[*socket as u64]),
            Request::Socket(Err(error)) => self.put(NO_SOCKET, &[*error as u32 as u64]),
            Request::Word(Some(held)) => self.put(WORD_HELD, &[u64::from(*held)]),
            Request::Word(None) => self.put(NO_WORD, &[]),
            Request::Done(result) => self.put(DONE, &[*result]),
            Request::Piece { from } => self.put(PIECE, &[*from]),
            Request::Outside => self.put(OUTSIDE, &[]),
        }
        let what = asked_of(slot.kind.load(Ordering::Relaxed), self.word(0));
        if host::HANDS_OVER {
            (slot.ran_for).store(self.pace.turns(Side::Caller), Ordering::Relaxed);
            let long = self.pace.is_long(Side::Caller, what);
            slot.expects_long.store(long.into(), Ordering::Relaxed);
        }
        // The mark of the reply this thread had last, which nobody changes until it asks. It is
        // taken before the request can be seen: once it is, the kernel's side may answer and let
        // the thread go again before this returns, and that mark is for the next request.
        let away = slot.kernel_asleep.load(Ordering::SeqCst) == AWAY;
        #[cfg(test)]
        tests::looked();
        if away {
            slot.kernel_asleep.store(0, Ordering::SeqCst);
            slot.count();
        }
        #[cfg(feature = "counts")]
        slot.counts.asks();
        let is_near = near.is_some();
        if is_near {
            // Before the kernel's side can have the request: from then on it asks.
            slot.beside.fetch_add(1, Ordering::SeqCst);
        }
        let asked = slot.state.compare_exchange(
            IDLE,
            if is_near { NEARBY } else { CALLED },
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        if asked.is_err() {
            if is_near {
                slot.beside.fetch_add(1, Ordering::SeqCst);
            }
            return None;
        }
        // The kernel's side may have let the thread go since the look above ([`Channel::go`]). The
        // mark stays then: it may be there for the next request already. If it is not, the kernel's
        // side takes it away with the request ([`Channel::next`]). One that has the request already
        // needs no bell for it.
        let mut waits = NEAR;
        if let Some(near) = &near {
            // The kernel's side says that it was rung and then looks for the request, and this does it the
            // other way round.
            if slot.rung.swap(0, Ordering::SeqCst) != 0 {
                self.calls();
            }
            waits.awake = false;
            waits.beside = Some(near.event);
        } else if away {
            self.shared.ring();
        } else {
            match self.finds_asleep(Side::Kernel) {
                Ok(()) if host::HANDS_OVER => {
                    waits = Waits {
                        awake: false,
                        owes: true,
                        twice: false,
                        beside: None,
                    }
                }
                Ok(()) => self.shared.wake(Side::Kernel),
                Err(AWAY) if self.unheard() => self.shared.ring(),
                // It is awake, and stays so while this is short.
                Err(_) => waits.awake = !self.pace.is_long(Side::Caller, what),
            }
        }
        // Another thread of this process is to change its memory before the answer comes.
        waits.twice = changes_memory && self.shared.wake_mapper();
        self.shared.wake_leader();
        let over = |state| state == ANSWERED || state == CLOSED;
        let (mut state, mut _slept) = self.wait(Side::Caller, waits, late, over);
        if let Some(near) = near {
            // It was rung, or the kernel's side has the request.
            let back = !over(state) && self.has_back();
            // From here on nobody's ring is taken by this thread. Until the kernel's side sees that, no other
            // thread is to be rung with the same event.
            slot.beside.fetch_add(1, Ordering::SeqCst);
            if back {
                near.back.set(true);
                return None;
            }
            if !over(state) {
                waits.beside = None;
                (state, _slept) = self.wait(Side::Caller, waits, late, over);
            }
        }
        if state == CLOSED {
            return None;
        }
        if host::HANDS_OVER {
            let waited = self.pace.turns(Side::Caller);
            let took = match slot.worked.load(Ordering::Relaxed) {
                UNTIMED => waited,
                worked => worked,
            };
            self.pace.learn(Side::Caller, what, took);
        }
        #[cfg(feature = "counts")]
        {
            let returned = slot.kind.load(Ordering::Relaxed) == RETURN;
            (slot.counts).has(asking, _slept, returned.then(|| self.word(0)));
        }
        let reply = match slot.kind.load(Ordering::Relaxed) {
            RETURN => Reply::Return(self.word(0)),
            RESUME => Reply::Resume,
            APPLY => Reply::Apply,
            WANT_FRAME => Reply::WantFrame,
            SET_FRAME => Reply::SetFrame(self.frame()),
            BEGIN => Reply::Begin {
                stack: self.word(FRAME),
                door: self.word(FRAME + 1),
                enter: self.word(FRAME + 2),
                state: self.word(FRAME + 3),
                frame: self.frame(),
            },
            EXIT => Reply::Exit(self.word(0) as i32),
            SPAWN => Reply::Spawn(std::array::from_fn(|index| self.word(index) as usize)),
            END => Reply::End,
            AGAIN => Reply::Again,
            WANT_EXTENDED => Reply::WantExtended {
                at: self.word(0),
                len: self.word(1),
            },
            SET_EXTENDED => Reply::SetExtended {
                at: self.word(0),
                len: self.word(1),
            },
            WANT_STATE => Reply::WantState,
            SET_STATE => Reply::SetState { len: self.word(0) },
            RENEW => Reply::Renew {
                changes_at: self.word(0),
                changes_pages: self.word(1),
                piece: self.word(2),
            },
            EMPTY => Reply::Empty,
            SOCKET => Reply::Socket(Socket {
                ipv6: self.word(0) != 0,
                datagrams: self.word(1) != 0,
                echoes: self.word(2) != 0,
            }),
            FILES => Reply::Files(self.word(0) as usize),
            LET_GO => Reply::LetGo(self.word(0) as usize),
            ENTER => Reply::Enter {
                stack: self.word(0),
                door: self.word(1),
                enter: self.word(2),
            },
            GO_OUTSIDE => Reply::GoOutside,
            SET_DEBUG => Reply::SetDebug(std::array::from_fn(|index| self.word(index))),
            SET_DEBUG_PAIRS => Reply::SetDebugPairs(std::array::from_fn(|index| self.word(index))),
            SET_KEYS => Reply::SetKeys {
                keys: std::array::from_fn(|index| self.word(index)),
                enabled: self.word(KEYS),
            },
            PASS => Reply::Pass(self.read_call()),
            HOST => Reply::Host(self.read_call()),
            WAIT => Reply::Wait {
                call: self.read_call(),
                place: self.word(2 + ARGUMENTS),
                until: [self.word(3 + ARGUMENTS), self.word(4 + ARGUMENTS)],
            },
            NARROW => Reply::Narrow {
                calls: std::array::from_fn(|index| self.word(index)),
                all: self.word(NARROWED) & 1 != 0,
                monotonic: self.word(NARROWED) & 2 != 0,
            },
            WORD => Reply::Word {
                address: self.word(0),
                op: self.word(1) as u32,
                operand: self.word(2) as u32,
                expected: self.word(3) as u32,
            },
            // The kernel's side writes nothing else; if it did, the thread cannot go on.
            _ => return None,
        };
        // The kernel may let the thread go with this answer, or while it runs on after it. It is
        // there before the answer is seen as taken, for who looks meanwhile ([`Channel::runs`]).
        // Where no thread is let go while its code runs, one is all the same that is to make
        // something for the kernel. The mark is there before that answer.
        if host::LETS_GO || slot.kernel_asleep.load(Ordering::SeqCst) == AWAY {
            slot.used.store(host::used(), Ordering::Relaxed);
        }
        slot.state
            .compare_exchange(ANSWERED, IDLE, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        Some(reply)
    }

    /// The thread that asks as [`Channel::request_near`] leaves its request to the kernel's side, which is woken
    /// if it sleeps. Nothing when it has it already.
    fn calls(&self) {
        let called = (self.slot().state).compare_exchange(
            NEARBY,
            CALLED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        if called.is_ok() {
            let _ = self.wake(Side::Kernel);
        }
    }

    /// The thread takes its request back. `false` when the kernel's side has it, or the channel is closed.
    fn has_back(&self) -> bool {
        let slot = self.slot();
        let back = slot
            .state
            .compare_exchange(NEARBY, IDLE, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        if back {
            slot.caller_asleep.store(0, Ordering::SeqCst);
            // Whoever rang the kernel's side until now wrote why before, and the thread looks for that next.
            slot.rung.store(0, Ordering::SeqCst);
        }
        back
    }

    /// Waits for the guest thread's next request. `None` when the channel is closed.
    ///
    /// The request of a thread that was let go ([`Channel::let_go`]) is taken once it is there
    /// ([`Channel::asked`]), and not waited for here: this side would sleep as one that did not let
    /// the thread go, and the thread would neither ring nor count what it ran.
    pub fn next(&self) -> Option<Request> {
        self.take(None)
    }

    /// [`Channel::next`] that calls `meanwhile` once if the request takes longer than `long`.
    pub fn next_or_after(&self, long: Duration, meanwhile: &dyn Fn()) -> Option<Request> {
        self.take(Some((long, meanwhile)))
    }

    /// What a thread that was let go asked, once [`Channel::asked`] says that it did. This waits for
    /// nothing: `None` when nothing is asked, also of a process that took back what it said, or when
    /// the channel is closed ([`Channel::closed`]).
    pub fn next_asked(&self) -> Option<Request> {
        self.taken(false)
    }

    /// Closes the channel, unless the kernel's side took the last request already: that is answered then.
    /// For what [`Channel::request_or_after`] calls. Whether it is closed now by this.
    pub fn withdraws(&self) -> bool {
        (self.slot().state)
            .compare_exchange(CALLED, CLOSED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// The thread is another one of the guest's from here on ([`Reply::Again`]).
    #[cfg(feature = "counts")]
    pub fn counts_anew(&self) {
        self.slot().counts.begins_anew();
    }

    /// Whether the channel is closed ([`Channel::close`]).
    pub fn closed(&self) -> bool {
        self.slot().state.load(Ordering::SeqCst) == CLOSED
    }

    /// Where the channel is, in words: what a side that waits on it longer than it should can
    /// say about the other side.
    pub fn stage(&self) -> &'static str {
        match self.slot().state.load(Ordering::SeqCst) {
            IDLE => "idle: the thread took the last answer and has not asked again",
            CALLED => "called: the thread asked and the kernel's side has not taken it",
            TAKEN => "taken: the kernel's side took the request and has not answered",
            ANSWERED => "answered: the thread has not taken the answer yet",
            NEARBY => "nearby: the thread left something and may take it back",
            CLOSED => "closed",
            _ => "in no known state",
        }
    }

    /// The answer that the thread is with, by its name ([`Reply::name`]): the last one, until the
    /// thread asks again. `None` when it waits for one, or had none yet. For a report of a thread that
    /// does not ask again; the thread's process may have written anything there.
    pub fn answer_had(&self) -> Option<&'static str> {
        let slot = self.slot();
        if !matches!(slot.state.load(Ordering::SeqCst), IDLE | ANSWERED) {
            return None;
        }
        Some(match slot.kind.load(Ordering::Relaxed) {
            RETURN => "Return",
            RESUME => "Resume",
            APPLY => "Apply",
            WANT_FRAME => "WantFrame",
            SET_FRAME => "SetFrame",
            BEGIN => "Begin",
            EXIT => "Exit",
            SPAWN => "Spawn",
            END => "End",
            AGAIN => "Again",
            WANT_EXTENDED => "WantExtended",
            SET_EXTENDED => "SetExtended",
            WANT_STATE => "WantState",
            SET_STATE => "SetState",
            RENEW => "Renew",
            EMPTY => "Empty",
            SOCKET => "Socket",
            FILES => "Files",
            LET_GO => "LetGo",
            WORD => "Word",
            SET_DEBUG => "SetDebug",
            SET_DEBUG_PAIRS => "SetDebugPairs",
            SET_KEYS => "SetKeys",
            PASS => "Pass",
            HOST => "Host",
            WAIT => "Wait",
            NARROW => "Narrow",
            _ => return None,
        })
    }

    /// What the kernel's side does, in words, for a report of one that stands still: beside
    /// [`Channel::stage`] it tells a wait for the thread from a wake that never came.
    pub fn kernel_side(&self) -> &'static str {
        match self.slot().kernel_asleep.load(Ordering::SeqCst) {
            0 => "awake, or being woken",
            1 => "asleep",
            AWAY => "not with the thread, which it let go",
            _ => "in no known state",
        }
    }

    fn take(&self, late: Option<(Duration, &dyn Fn())>) -> Option<Request> {
        self.take_as(NEAR, late)
    }

    fn take_as(&self, waits: Waits, late: Option<(Duration, &dyn Fn())>) -> Option<Request> {
        let (_, slept) = self.wait(Side::Kernel, waits, late, |state| {
            state == CALLED || state == CLOSED
        });
        self.taken(slept)
    }

    /// The request that is there, if one is. `slept`: this side slept until it came.
    fn taken(&self, slept: bool) -> Option<Request> {
        let slot = self.slot();
        // A request is taken once: until it is answered, the next wait is for the one after.
        slot.state
            .compare_exchange(CALLED, TAKEN, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        #[cfg(feature = "counts")]
        slot.counts.takes(slept);
        if host::HANDS_OVER {
            let last = self.pace.answered.load(Ordering::Relaxed);
            let ran_for = slot.ran_for.load(Ordering::Relaxed);
            self.pace.learn(Side::Kernel, last, ran_for);
            // A side that sleeps for the other, or is slept for, counts the time to wake in what it waits.
            let timed = slept || slot.expects_long.load(Ordering::Relaxed) != 0;
            self.pace.timed.store(timed, Ordering::Relaxed);
            if timed {
                self.pace.turns(Side::Kernel);
            }
        }
        // A mark that the request found too late to take away ([`Channel::go`]). It is not for the
        // next one: this side may wait for that here, and a thread that found the mark would ring
        // and wake nobody. The thread sees this no later than the answer.
        slot.kernel_asleep.store(0, Ordering::Relaxed);
        Some(match slot.kind.load(Ordering::Relaxed) {
            START => Request::Start {
                place: self.word(0) as u32,
            },
            SYSCALL => Request::Syscall(self.read_call()),
            BROKE => Request::Broke {
                call: self.read_call(),
                result: self.word(2 + ARGUMENTS),
                until: self.word(3 + ARGUMENTS),
            },
            DONE => Request::Done(self.word(0)),
            PIECE => Request::Piece { from: self.word(0) },
            OUTSIDE => Request::Outside,
            MEMORY => Request::Memory {
                address: self.word(0),
                write: self.word(1) != 0,
                execute: self.word(2) != 0,
            },
            REFUSED => Request::Refused {
                address: self.word(0),
                write: self.word(1) != 0,
                execute: self.word(2) != 0,
            },
            APPLIED => Request::Applied,
            FRAME_SENT => Request::Frame(self.frame()),
            SPAWNED => Request::Spawned,
            STOPPED => Request::Stopped,
            RENEWED => Request::Renewed,
            EMPTIED => Request::Emptied { went: self.word(0) },
            EXTENDED => Request::Extended {
                at: self.word(2),
                len: self.word(0),
                features: self.word(1),
            },
            EXTENDED_SET => Request::ExtendedSet {
                taken: self.word(0) != 0,
            },
            SOCKET_MADE => Request::Socket(Ok(self.word(0) as usize)),
            NO_SOCKET => Request::Socket(Err(self.word(0) as i32)),
            WORD_HELD => Request::Word(Some(self.word(0) as u32)),
            NO_WORD => Request::Word(None),
            DEBUG => Request::Debug {
                status: self.word(0),
            },
            DEBUG_SET => Request::DebugSet {
                taken: self.word(0) != 0,
            },
            KEYS_SET => Request::KeysSet {
                taken: self.word(0) != 0,
            },
            // A guest process writes what it likes into its own channel: what is no request
            // is treated as the fault it is.
            FAULT => Request::Fault {
                vector: self.word(0) as u8,
            },
            EXCEPTION => Request::Exception {
                syndrome: self.word(0),
                address: self.word(1),
            },
            _ => Request::Fault { vector: u8::MAX },
        })
    }

    /// Answers the request [`Channel::next`] returned.
    pub fn reply(&self, reply: Reply) {
        let (asleep, _) = self.say(reply);
        if asleep {
            self.shared.wake(Side::Caller);
        }
    }

    /// [`Channel::reply`] and then [`Channel::next`], for a kernel's side that does nothing in between.
    /// Where the host has one call for it, the thread is handed its answer with the same call that this
    /// side sleeps with, unless the two follow each other so closely that it pays to stay awake.
    ///
    /// Nothing that ends this wait depends on how the thread was woken. Its next request does, and
    /// whoever stops the thread for an interrupt has it make one; and [`Channel::close`], which whoever
    /// sees the process end does. They wake this side by what this side says of itself and by its own
    /// event, as they do in [`Channel::next`].
    pub fn reply_and_next(&self, reply: Reply) -> Option<Request> {
        let (asleep, close) = self.say(reply);
        let awake = !host::HANDS_OVER || close;
        if asleep && awake {
            self.shared.wake(Side::Caller);
        }
        let owes = asleep && !awake;
        let waits = Waits {
            awake,
            owes,
            twice: false,
            beside: None,
        };
        self.take_as(waits, None)
    }

    /// As [`Channel::reply_and_next`], of a thread that may ask as [`Channel::request_near`]. The kernel's side
    /// sleeps for `beside` as well, an event of the host's, and takes such a request only once that is rung. A
    /// ring that comes before the thread asked is kept.
    pub fn reply_and_next_beside(&self, reply: Reply, beside: usize) -> Option<Request> {
        let (asleep, close) = self.say(reply);
        if asleep {
            self.shared.wake(Side::Caller);
        }
        self.take_beside_as(beside, close)
    }

    /// The second half of [`Channel::reply_and_next_beside`].
    #[cfg(all(test, windows))]
    fn take_beside(&self, beside: usize) -> Option<Request> {
        self.take_beside_as(beside, false)
    }

    fn take_beside_as(&self, beside: usize, awake: bool) -> Option<Request> {
        let waits = Waits {
            awake,
            owes: false,
            twice: false,
            beside: Some(beside),
        };
        let ready = |state| state == CALLED || state == CLOSED;
        loop {
            let (state, slept) = self.wait(Side::Kernel, waits, None, ready);
            if ready(state) {
                return self.taken(slept);
            }
            let slot = self.slot();
            slot.rung.store(1, Ordering::SeqCst);
            let _ =
                (slot.state).compare_exchange(NEARBY, CALLED, Ordering::SeqCst, Ordering::SeqCst);
        }
    }

    /// The kernel's side took what a thread left that waits for an event beside its answer
    /// ([`Channel::request_near`]). That event is for the next thread that sleeps in the same processor's place, so
    /// this one is woken to wait for its answer alone. What this returns is there for as long as it may take a
    /// ring of that event ([`Channel::waits_beside`]). `None` when it waits for no such event.
    pub fn leaves_beside(&self) -> Option<u32> {
        let waits = self.slot().beside.load(Ordering::SeqCst);
        if waits % 2 == 0 {
            return None;
        }
        // It says that it sleeps and then looks whether the kernel's side has the request, which that has by now.
        let _ = self.wake(Side::Caller);
        Some(waits)
    }

    /// Whether the thread may still take a ring of the event that it waited for as [`Channel::leaves_beside`]
    /// returned `waits`.
    pub fn waits_beside(&self, waits: u32) -> bool {
        self.slot().beside.load(Ordering::SeqCst) == waits
    }

    /// Writes the answer, and says whether the thread sleeps and is to be woken for it, and whether the
    /// call and what follows it are short, so that the next one finds this side awake if it stays so.
    fn say(&self, reply: Reply) -> (bool, bool) {
        let asked = asked_of(self.slot().kind.load(Ordering::Relaxed), self.word(0));
        self.lay(&reply);
        let mut close = false;
        let timed = self.pace.timed.load(Ordering::Relaxed);
        if host::HANDS_OVER {
            let worked = match timed {
                true => self.pace.turns(Side::Kernel),
                false => UNTIMED,
            };
            self.slot().worked.store(worked, Ordering::Relaxed);
            let what = answer_of(self.slot().kind.load(Ordering::Relaxed), asked);
            self.pace.answered.store(what, Ordering::Relaxed);
            close = !(timed && long(worked)) && !self.pace.is_long(Side::Kernel, what);
        }
        let answered = (self.slot().state)
            .compare_exchange(TAKEN, ANSWERED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        let asleep = answered && self.finds_asleep(Side::Caller).is_ok();
        // A thread that meant to stay awake and sleeps by now waited for long.
        (asleep, close && (timed || !asleep))
    }

    /// Writes the answer, which the thread does not see before it is told that it is there.
    fn lay(&self, reply: &Reply) {
        // What it left was for this request alone.
        self.slot().frame_there.store(0, Ordering::Relaxed);
        self.slot().inputs_there.store(0, Ordering::Relaxed);
        match reply {
            Reply::Return(result) => self.put(RETURN, &[*result]),
            Reply::Resume => self.put(RESUME, &[]),
            Reply::Apply => self.put(APPLY, &[]),
            Reply::WantFrame => self.put(WANT_FRAME, &[]),
            Reply::SetFrame(frame) => self.put(SET_FRAME, frame),
            Reply::Begin {
                stack,
                door,
                enter,
                state,
                frame,
            } => {
                let mut words = [0; FRAME + 4];
                words[..FRAME].copy_from_slice(frame);
                words[FRAME..].copy_from_slice(&[*stack, *door, *enter, *state]);
                self.put(BEGIN, &words)
            }
            Reply::Exit(status) => self.put(EXIT, &[*status as u64]),
            Reply::Enter { stack, door, enter } => self.put(ENTER, &[*stack, *door, *enter]),
            Reply::GoOutside => self.put(GO_OUTSIDE, &[]),
            Reply::Spawn(handles) => self.put(SPAWN, &handles.map(|handle| handle as u64)),
            Reply::End => self.put(END, &[]),
            Reply::Again => self.put(AGAIN, &[]),
            Reply::Socket(socket) => {
                let words = [socket.ipv6, socket.datagrams, socket.echoes].map(u64::from);
                self.put(SOCKET, &words);
            }
            Reply::Files(pipe) => self.put(FILES, &[*pipe as u64]),
            Reply::LetGo(pipe) => self.put(LET_GO, &[*pipe as u64]),
            Reply::SetDebug(registers) => self.put(SET_DEBUG, &registers[..]),
            Reply::SetDebugPairs(registers) => self.put(SET_DEBUG_PAIRS, &registers[..]),
            Reply::SetKeys { keys, enabled } => {
                let mut words = [0; KEYS + 1];
                words[..KEYS].copy_from_slice(keys);
                words[KEYS] = *enabled;
                self.put(SET_KEYS, &words);
            }
            Reply::Word {
                address,
                op,
                operand,
                expected,
            } => self.put(
                WORD,
                &[
                    *address,
                    u64::from(*op),
                    u64::from(*operand),
                    u64::from(*expected),
                ],
            ),
            Reply::WantExtended { at, len } => self.put(WANT_EXTENDED, &[*at, *len]),
            Reply::SetExtended { at, len } => self.put(SET_EXTENDED, &[*at, *len]),
            Reply::WantState => self.put(WANT_STATE, &[]),
            Reply::SetState { len } => self.put(SET_STATE, &[*len]),
            Reply::Renew {
                changes_at,
                changes_pages,
                piece,
            } => self.put(RENEW, &[*changes_at, *changes_pages, *piece]),
            Reply::Empty => self.put(EMPTY, &[]),
            Reply::Pass(call) => self.put_call(PASS, call),
            Reply::Host(call) => self.put_call(HOST, call),
            Reply::Wait { call, place, until } => {
                let mut words = [0; 5 + ARGUMENTS];
                words[0] = call.number;
                words[1..=ARGUMENTS].copy_from_slice(&call.arguments);
                words[1 + ARGUMENTS] = call.next;
                words[2 + ARGUMENTS] = *place;
                words[3 + ARGUMENTS..].copy_from_slice(until);
                self.put(WAIT, &words);
            }
            Reply::Narrow {
                calls,
                all,
                monotonic,
            } => {
                let mut words = [0; NARROWED + 1];
                words[..NARROWED].copy_from_slice(calls);
                words[NARROWED] = u64::from(*all) | u64::from(*monotonic) << 1;
                self.put(NARROW, &words);
            }
        }
        #[cfg(feature = "counts")]
        self.slot().counts.answers();
    }

    /// [`Channel::reply`], after which the kernel's side does not wait for the thread's next
    /// request: the thread runs free. When the thread next asks, its side sees [`AWAY`] in the
    /// kernel's word of sleep and rings its process's bell instead of waking a sleeper, and
    /// the kernel's process looks at [`Channel::asked`] then.
    pub fn let_go(&self, reply: Reply) {
        // Before the reply: the thread may ask again as soon as it has it.
        self.will_ring();
        self.reply(reply);
    }

    /// Whether the thread asks within the moment that a side waits awake, or has: the kernel's side
    /// waits no longer. When it does not, [`Channel::will_ring`] has it heard of.
    pub fn asks_soon(&self) -> bool {
        // Nor is it to ring for what this side sees by itself.
        let _ =
            self.asleep(Side::Kernel)
                .compare_exchange(AWAY, 0, Ordering::SeqCst, Ordering::SeqCst);
        let start = self.shared.now();
        loop {
            for _ in 0..32 {
                if self.asked() {
                    return true;
                }
                std::hint::spin_loop();
            }
            if self.shared.now() - start >= self.spin {
                return self.asked();
            }
        }
    }

    /// The thread, which was answered, rings its process's bell when it next asks, as after
    /// [`Channel::let_go`]. It may have asked just before without: whoever is to wait looks at
    /// [`Channel::asked`] first. One that is about to ask then sees this once it has.
    pub fn will_ring(&self) {
        self.asleep(Side::Kernel).store(AWAY, Ordering::SeqCst);
    }

    /// Whether the kernel's side let the thread go while it was asking, and has not taken what it asked:
    /// it waits for the bell. The kernel's side says so and then looks for a request, and the thread
    /// asks and then looks here. One of the two always sees the other.
    fn unheard(&self) -> bool {
        self.asleep(Side::Kernel).load(Ordering::SeqCst) == AWAY
            && self.slot().state.load(Ordering::SeqCst) == CALLED
    }

    /// [`Channel::reply`], after which the kernel's side stays near while the thread runs on: it
    /// waits in [`Channel::stay`], and may let the thread go meanwhile ([`Channel::go`]).
    pub fn reply_near(&self, reply: Reply) {
        self.reply(reply);
    }

    /// Waits near a thread that runs on ([`Channel::reply_near`]) until it asks, until it waits in a
    /// call of the host's, or until `broken` says that something else wants the kernel's side, whose
    /// news [`Channel::break_off`] brings. It takes nothing and tells the thread nothing.
    pub fn stay(&self, broken: impl Fn() -> bool) -> Stayed {
        let asleep = self.asleep(Side::Kernel);
        loop {
            // Whoever has news stores it first and then looks at this word, and this side does it
            // the other way round: one of the two always sees the other.
            asleep.store(1, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            let news = if self.asked() {
                Some(Stayed::Asked)
            } else if broken() {
                Some(Stayed::Broken)
            } else if self.slot().waits.load(Ordering::SeqCst) % 2 == 1 {
                Some(Stayed::Waits)
            } else {
                None
            };
            if let Some(news) = news {
                asleep.store(0, Ordering::SeqCst);
                return news;
            }
            self.shared.sleep(Side::Kernel, None);
        }
    }

    /// Has [`Channel::stay`] look at what its `broken` says, which changed before.
    pub fn break_off(&self) {
        // The change is seen before the word is read, as in [`Channel::stay`] the other way round.
        fence(Ordering::SeqCst);
        let _ = self.wake(Side::Kernel);
    }

    /// Lets a thread go that the kernel's side stayed near ([`Channel::stay`]), as if it had been
    /// with its last answer ([`Channel::let_go`]). `false` when it asked already: its request is to
    /// be taken now, and nothing of what it ran is left for [`Channel::ran`].
    pub fn go(&self) -> bool {
        let asleep = self.asleep(Side::Kernel);
        asleep.store(AWAY, Ordering::SeqCst);
        // The thread stores its request first and then looks for the mark.
        if !self.asked() {
            return true;
        }
        // It may have found the mark, taken it away and counted its time.
        asleep.store(0, Ordering::SeqCst);
        self.ran();
        false
    }

    /// The nanoseconds a thread that was let go ran since this was last asked, in its own code and
    /// in the host's kernel, as the host counted them: not what it slept, nor what it waited for
    /// answers. For the kernel's side, once the thread asked ([`Channel::asked`]). The thread's
    /// process wrote them, and may have written anything.
    pub fn ran(&self) -> [u64; 2] {
        self.slot()
            .ran
            .each_ref()
            .map(|ran| ran.swap(0, Ordering::Relaxed))
    }

    /// What [`Channel::ran`] would give by now, also for a thread that was let go and runs on. It
    /// takes nothing, and it is never more than what [`Channel::ran`] gives once the thread asked.
    /// `now` says how many nanoseconds the thread ran since it began, not more than it did, and is
    /// only asked for a thread that runs on. What it ran since its last answer is shared out as the
    /// host last did.
    pub fn runs(&self, now: impl FnOnce() -> Option<u64>) -> [u64; 2] {
        let slot = self.slot();
        // Before the look at whether it runs on: it counts these once it does no more.
        let [own, host] = slot.ran.each_ref().map(|ran| ran.load(Ordering::Acquire));
        let runs_on = || {
            slot.state.load(Ordering::SeqCst) == IDLE
                && slot.kernel_asleep.load(Ordering::SeqCst) == AWAY
        };
        if !runs_on() {
            return [own, host];
        }
        let from = slot.used.load(Ordering::Acquire);
        // It may have asked meanwhile. What it ran is counted then, or about to be.
        let Some(now) = now().filter(|_| runs_on()) else {
            return [own, host];
        };
        let more = now.saturating_sub(from);
        let in_host = share(more, slot.in_host.load(Ordering::Relaxed));
        [
            own.saturating_add(more - in_host),
            host.saturating_add(in_host),
        ]
    }

    /// Whether the thread asked for something that the kernel's side has not taken yet, or the
    /// channel is closed: [`Channel::next`] does not wait then.
    pub fn asked(&self) -> bool {
        matches!(self.slot().state.load(Ordering::SeqCst), CALLED | CLOSED)
    }

    /// The registers of the thread's code are where `words` say while it waits for the answer to its
    /// next request, for a kernel's side that reads them itself. Said before each request: a few
    /// stores.
    pub fn stands_at(&self, words: [u64; STANDS]) {
        for (to, word) in self.slot().stands.iter().zip(words) {
            to.store(word, Ordering::Relaxed);
        }
    }

    /// What the thread said last with [`Channel::stands_at`]. It is about the request the kernel's
    /// side has taken and not answered.
    pub fn stands(&self) -> [u64; STANDS] {
        std::array::from_fn(|index| self.slot().stands[index].load(Ordering::Relaxed))
    }

    /// The thread has the host's kernel make `call` now, in which it may wait, with its stack at
    /// `stack`: for a kernel's side that let it go and is asked what the thread does
    /// ([`Channel::waiting`]). A few stores before a call that may sleep; a kernel's side that stayed
    /// near ([`Channel::stay`]) is woken, once.
    pub fn waits_in(&self, call: &Call, stack: u64) {
        let slot = self.slot();
        let count = slot.waits.load(Ordering::Relaxed);
        // Whoever reads one of the words below finds the count that ended the call before, too.
        fence(Ordering::Release);
        let [number, next, at, arguments @ ..] = &slot.waits_in;
        number.store(call.number, Ordering::Relaxed);
        next.store(call.next, Ordering::Relaxed);
        at.store(stack, Ordering::Relaxed);
        for (to, &from) in arguments.iter().zip(&call.arguments) {
            to.store(from, Ordering::Relaxed);
        }
        slot.waits.store(count | 1, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        // A kernel's side that stayed near does not wait for as long as the host's kernel does.
        let _ = self.wake(Side::Kernel);
    }

    /// The call of [`Channel::waits_in`] is over.
    pub fn waits_no_more(&self) {
        let waits = &self.slot().waits;
        // Odd before, and even from here on.
        waits.store(
            waits.load(Ordering::Relaxed).wrapping_add(1),
            Ordering::Release,
        );
    }

    /// The call the thread is in on the host, and where its stack is. `None` when it runs its own
    /// code or goes from one to the other. It asks the thread nothing, which hears nothing while it
    /// was let go ([`Channel::let_go`]).
    pub fn waiting(&self) -> Option<(Call, u64)> {
        let slot = self.slot();
        let count = slot.waits.load(Ordering::Acquire);
        if count % 2 == 0 {
            return None;
        }
        let words: [u64; 3 + ARGUMENTS] =
            std::array::from_fn(|index| slot.waits_in[index].load(Ordering::Relaxed));
        fence(Ordering::Acquire);
        if slot.waits.load(Ordering::Relaxed) != count {
            return None;
        }
        let call = Call {
            number: words[0],
            arguments: std::array::from_fn(|index| words[3 + index]),
            next: words[1],
        };
        Some((call, words[2]))
    }

    /// Sends a system call and waits for its result: [`Channel::request`] for a kernel's side
    /// that answers a call with [`Reply::Return`] alone. `None` for any other reply.
    pub fn call(&self, call: Call) -> Option<u64> {
        match self.request(Request::Syscall(call))? {
            Reply::Return(result) => Some(result),
            _ => None,
        }
    }

    /// Answers a system call with its result.
    pub fn answer(&self, result: u64) {
        self.reply(Reply::Return(result));
    }

    /// Closes the channel for both ends: a side that waits returns, and no call is taken any
    /// more. Either end may close it, and so may whoever sees the other process end.
    pub fn close(&self) {
        let slot = self.slot();
        slot.state.store(CLOSED, Ordering::SeqCst);
        slot.kernel_asleep.store(0, Ordering::SeqCst);
        slot.caller_asleep.store(0, Ordering::SeqCst);
        self.shared.wake(Side::Kernel);
        self.shared.wake(Side::Caller);
    }

    fn asleep(&self, side: Side) -> &AtomicU32 {
        match side {
            Side::Kernel => &self.slot().kernel_asleep,
            Side::Caller => &self.slot().caller_asleep,
        }
    }

    /// Wakes `side` if it sleeps. It costs a call into the host only then. Any other word there
    /// stays ([`AWAY`]), and is returned: `side` may have gone on already and said something new.
    fn wake(&self, side: Side) -> Result<(), u32> {
        self.finds_asleep(side).map(|()| self.shared.wake(side))
    }

    /// Whether `side` sleeps, or is about to. It counts as awake from here on, and whoever finds it so
    /// wakes it.
    fn finds_asleep(&self, side: Side) -> Result<(), u32> {
        (self.asleep(side))
            .compare_exchange(1, 0, Ordering::SeqCst, Ordering::SeqCst)
            .map(drop)
    }

    /// Has the thread's side ring `bell`, a descriptor of the process's own, when it asks while
    /// the kernel let it go ([`Channel::let_go`]): what the kernel's process hears, as the host
    /// has it (an eventfd, an event, the end of a pipe that is written to).
    ///
    /// # Safety
    ///
    /// `bell` stays open for as long as the channel is used.
    pub unsafe fn rings(&self, bell: usize) {
        self.shared.rings(bell);
    }

    /// The calling thread leaves the kernel's code in its compartment in the middle of call `call`: its
    /// next request is counted with that call's number.
    #[cfg(feature = "counts")]
    pub fn leaves_in(&self, call: u64) {
        self.slot().counts.leaves_in(call);
    }

    /// Adds `more` to what the thread did beside its requests.
    #[cfg(feature = "counts")]
    pub fn did(&self, work: counts::Work, more: u64) {
        self.slot().counts.did(work, more);
    }

    /// Adds passes that applied the kernel's changes for `why`.
    #[cfg(feature = "counts")]
    pub fn passed(&self, why: counts::Why, passes: counts::Passes) {
        self.slot().counts.passed(why, passes);
    }

    /// How much of `work` the thread did until now, from either end.
    #[cfg(feature = "counts")]
    pub fn work(&self, work: counts::Work) -> u64 {
        self.slot().counts.work(work)
    }

    /// Where the thread's time went until now, from either end.
    #[cfg(feature = "counts")]
    pub fn counts(&self) -> counts::Counts {
        self.slot().counts.read()
    }

    /// Waits as `side` until the state is one `ready` accepts, and returns it, with whether it
    /// slept for it. `late` is what to do once if that takes longer than the time with it. With
    /// `waits.twice` the time awake begins again, once, when the kernel's side is seen to have taken
    /// the request.
    ///
    /// No wake is lost when a side hands over (`waits.owes`). It has said what it has to say, and then
    /// says that it sleeps, before it wakes the other. A side that is woken so and says something finds
    /// that this one sleeps, and sets its event. If this side does not sleep yet by then, the event stays
    /// set until it does. One that says something before it is woken does so before this side looks at
    /// the state for the last time, or finds that this side sleeps. And the wake that is owed is given in
    /// each case: with the sleep, or before this returns without one.
    fn wait(
        &self,
        side: Side,
        waits: Waits,
        mut late: Option<(Duration, &dyn Fn())>,
        ready: impl Fn(u32) -> bool,
    ) -> (u32, bool) {
        let state = &self.slot().state;
        let mut owes = waits.owes;
        let now = state.load(Ordering::SeqCst);
        if ready(now) {
            if owes {
                self.shared.wake(side.other());
            }
            return (now, false);
        }
        if waits.awake && !self.spin.is_zero() {
            let mut start = self.shared.now();
            let mut once_more = waits.twice;
            loop {
                for _ in 0..32 {
                    let now = state.load(Ordering::SeqCst);
                    if ready(now) {
                        return (now, false);
                    }
                    std::hint::spin_loop();
                }
                if once_more && state.load(Ordering::SeqCst) == TAKEN {
                    once_more = false;
                    start = self.shared.now();
                }
                if self.shared.now() - start >= self.spin {
                    break;
                }
            }
        }
        let asleep = self.asleep(side);
        let mut slept = false;
        loop {
            // The other side stores the state and then reads this flag; this side stores the
            // flag and then reads the state. One of the two always sees the other.
            asleep.store(1, Ordering::SeqCst);
            let now = state.load(Ordering::SeqCst);
            if ready(now) {
                asleep.store(0, Ordering::SeqCst);
                if owes {
                    self.shared.wake(side.other());
                }
                return (now, slept);
            }
            // What a thread may take back is gone: whoever rings beside rings for another one.
            let takes_back = matches!(side, Side::Caller) && waits.beside.is_some();
            if takes_back && now != NEARBY {
                asleep.store(0, Ordering::SeqCst);
                return (now, slept);
            }
            slept = true;
            let most = late.map(|(long, _)| long);
            let woken = if let Some(beside) = waits.beside {
                match self.shared.sleep_beside(side, beside, most) {
                    Woken::Beside => return (state.load(Ordering::SeqCst), slept),
                    // The host does not let it wait for both. The thread's request goes to the kernel's side as
                    // any other, and each sleeps for the other alone.
                    Woken::Refused => {
                        if matches!(side, Side::Caller) {
                            self.calls();
                            return (state.load(Ordering::SeqCst), slept);
                        }
                        self.shared.sleep(side, most)
                    }
                    woken => woken == Woken::Itself,
                }
            } else if std::mem::take(&mut owes) {
                self.shared.hand_over(side, most)
            } else {
                self.shared.sleep(side, most)
            };
            if !woken {
                if let Some((_, meanwhile)) = late.take() {
                    meanwhile();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{answer_of, asked_of, Call, Channel, Pace, Reply, Request, Side, Stayed};
    use super::{ARGUMENTS, AWAY, CALLED, IDLE, NEAR, RESUME, RETURN, STATE, SYSCALL, WANT_FRAME};
    use std::cell::RefCell;
    use std::sync::atomic::Ordering;
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    type Hold = Box<dyn FnMut()>;

    thread_local! {
        /// What the calling thread does once its request has looked for [`super::AWAY`].
        static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) };
    }

    pub(super) fn looked() {
        HOLD.with_borrow_mut(|hold| hold.as_mut().map(|hold| hold()));
    }

    /// All that a thread begins with goes in one answer, and what was left beside it stays there.
    #[test]
    fn x_nfr4_a_thread_begins_with_one_answer() {
        let channel = Channel::create(Duration::ZERO).unwrap();
        let begins = || Reply::Begin {
            stack: 1,
            door: 2,
            enter: 3,
            state: 5,
            frame: std::array::from_fn(|index| index as u64 + 10),
        };
        std::thread::scope(|scope| {
            let asks = scope.spawn(|| channel.request(Request::Renewed));
            assert_eq!(channel.next(), Some(Request::Renewed));
            assert!(channel.leave_state(&[1, 2, 3, 4, 5]));
            channel.reply(begins());
            assert_eq!(asks.join().unwrap(), Some(begins()));
        });
        assert_eq!(channel.state_left(5), Some(vec![1, 2, 3, 4, 5]));
    }

    /// What a program and the kernel said here is not there for the next program of the process, and the
    /// channel works on.
    #[test]
    fn x_fr23_a_channel_says_nothing_of_a_program_that_ended() {
        const MARK: u64 = 0x5EC4_E7DA_7A5E_C4E7;
        let channel = Channel::create(Duration::ZERO).unwrap();
        let slot = channel.slot();
        let words = || {
            let said = slot.words.iter().chain(&slot.frame_of);
            said.chain(&slot.waits_in).chain(&slot.state_of)
        };
        words().for_each(|word| word.store(MARK, Ordering::Relaxed));
        channel.forget();
        assert!(words().all(|word| word.load(Ordering::Relaxed) == 0));
        assert_eq!(slot.frame_there.load(Ordering::Relaxed), 0);
        assert_eq!(slot.inputs_there.load(Ordering::Relaxed), 0);
        std::thread::scope(|scope| {
            assert_eq!(channel.leave_pieces(&[7, 0x1_0002]), 2);
            let asks = scope.spawn(|| channel.request(Request::Emptied { went: 2 }));
            assert_eq!(channel.next(), Some(Request::Emptied { went: 2 }));
            assert_eq!(channel.pieces_left(2), Some(vec![7, 0x1_0002]));
            assert_eq!(channel.leave_pieces(&[0; STATE / 4 + 1]), super::ALL_WENT);
            assert_eq!(channel.pieces_left(super::ALL_WENT), None);
            channel.reply(Reply::Resume);
            assert_eq!(asks.join().unwrap(), Some(Reply::Resume));
        });
    }

    /// The kernel's side lets a thread go just after its request looked whether it did. The request
    /// is found, and the kernel's side then asks the thread for something, and sleeps just after the
    /// thread looked again: the answer wakes it.
    #[test]
    fn nfr5_an_answer_wakes_the_kernels_side_that_let_the_thread_go_too_late_for_its_request() {
        let channel = Arc::new(Channel::create(Duration::ZERO).unwrap());
        let (at_look, looks) = mpsc::channel();
        let (go_on, goes_on) = mpsc::channel::<()>();
        let caller = std::thread::spawn({
            let channel = channel.clone();
            move || {
                let call = |number| {
                    Request::Syscall(Call {
                        number,
                        arguments: [0; ARGUMENTS],
                        next: 0,
                    })
                };
                assert_eq!(channel.request(call(1)), Some(Reply::Resume));
                HOLD.set(Some(Box::new(move || {
                    let _ = at_look.send(());
                    let _ = goes_on.recv();
                })));
                assert_eq!(channel.request(call(2)), Some(Reply::Apply));
                channel.request(Request::Applied)
            }
        });
        assert!(matches!(channel.next(), Some(Request::Syscall(_))));
        channel.reply_near(Reply::Resume);
        looks.recv().unwrap();
        assert_eq!(channel.stay(|| true), Stayed::Broken);
        assert!(channel.go(), "the thread has not asked yet");
        go_on.send(()).unwrap();
        while !channel.asked() {
            std::thread::yield_now();
        }
        assert!(matches!(channel.next(), Some(Request::Syscall(_))));

        let (said, says) = mpsc::channel();
        let kernel = std::thread::spawn({
            let channel = channel.clone();
            move || {
                channel.reply(Reply::Apply);
                let _ = said.send(channel.next());
            }
        });
        looks.recv().unwrap();
        // The kernel's side says that it sleeps, and only then does the thread go on.
        while channel.asleep(Side::Kernel).load(Ordering::SeqCst) != 1 {
            std::thread::yield_now();
        }
        go_on.send(()).unwrap();
        // Long enough for any computer: without the wake it never comes.
        let answer = says.recv_timeout(Duration::from_secs(10));
        channel.close();
        kernel.join().unwrap();
        assert_eq!(caller.join().unwrap(), None);
        assert_eq!(answer, Ok(Some(Request::Applied)));
    }

    /// What a thread left beside a call is there for that call alone, and only the bytes it left.
    #[test]
    fn nfr1_words_of_the_threads_memory_beside_its_call_are_there_until_the_answer() {
        let channel = Channel::create(Duration::ZERO).unwrap();
        let mut bytes = [0; 4];
        assert_eq!(channel.input(0x1000, &mut bytes), None);
        let left: [(u64, &[u32]); 2] = [(0x1000, &[0x04030201, 0x08070605, 9]), (0x2000, &[7])];
        assert!(channel.leave_inputs(&left));
        assert_eq!(channel.input(0x1003, &mut bytes), Some(true));
        assert_eq!(bytes, [4, 5, 6, 7]);
        assert_eq!(channel.input(0x1008, &mut bytes), Some(true));
        assert_eq!(bytes, [9, 0, 0, 0]);
        assert_eq!(channel.input(0x2000, &mut bytes), Some(true));
        assert_eq!(bytes, [7, 0, 0, 0]);
        // One byte is another's.
        for beside in [0xFFF, 0x1009, 0x1FFF, 0x2001, 0, u64::MAX] {
            assert_eq!(
                channel.input(beside, &mut bytes),
                Some(false),
                "{beside:#x}"
            );
        }
        // The state takes their place, and an answer ends them.
        assert!(channel.leave_state(&[1; 64]));
        assert_eq!(channel.input(0x1000, &mut bytes), None);
        assert!(channel.leave_inputs(&left));
        channel.say(Reply::Resume);
        assert_eq!(channel.input(0x1000, &mut bytes), None);
        let many = [0; STATE / 4];
        assert!(!channel.leave_inputs(&[(0x1000, &many)]));
        assert_eq!(channel.input(0x1000, &mut bytes), None);
    }

    /// The process writes what it likes where its words are said to be: the kernel's side reads nothing
    /// outside of them.
    #[test]
    fn nfr5_lengths_a_process_made_up_do_not_lead_the_kernels_side_out_of_the_channel() {
        let channel = Channel::create(Duration::ZERO).unwrap();
        let slot = channel.slot();
        let mut bytes = [0; 4];
        for len in [STATE as u64 - 15, STATE as u64, u64::MAX - 6, u64::MAX] {
            for pieces in [1, 2, u32::MAX] {
                assert!(channel.leave_inputs(&[(0x1000, &[1, 2])]));
                slot.state_of[1].store(len, Ordering::Relaxed);
                slot.inputs_there.store(pieces, Ordering::Relaxed);
                assert_eq!(channel.input(0x1000, &mut bytes), Some(false), "{len:#x}");
                assert_eq!(channel.input(u64::MAX, &mut bytes), Some(false), "{len:#x}");
            }
        }
        // As many empty ones as it says, up to where the room ends.
        for word in &slot.state_of {
            word.store(0, Ordering::Relaxed);
        }
        assert_eq!(channel.input(0, &mut bytes), Some(false));
    }

    fn number(number: u64) -> Request {
        Request::Syscall(Call {
            number,
            arguments: [0; ARGUMENTS],
            next: 0,
        })
    }

    /// Whether `side` says that it sleeps, within a time that is long for any computer.
    fn sleeps(channel: &Channel, side: Side) -> bool {
        let from = std::time::Instant::now();
        while channel.asleep(side).load(Ordering::SeqCst) != 1 {
            if from.elapsed() > Duration::from_secs(20) {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    /// An event of the host's that is set by itself until a wait takes it.
    #[cfg(windows)]
    fn event() -> std::os::windows::io::OwnedHandle {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Threading::CreateEventW;
        // SAFETY: an event with no name, and the handle is the result's alone.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            assert!(!event.is_null());
            std::os::windows::io::OwnedHandle::from_raw_handle(event as _)
        }
    }

    #[cfg(windows)]
    fn rings(event: &std::os::windows::io::OwnedHandle) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the event is open.
        let rung =
            unsafe { windows_sys::Win32::System::Threading::SetEvent(event.as_raw_handle() as _) };
        assert_ne!(rung, 0);
    }

    #[cfg(windows)]
    fn number_of(event: &std::os::windows::io::OwnedHandle) -> usize {
        use std::os::windows::io::AsRawHandle;
        event.as_raw_handle() as usize
    }

    #[cfg(windows)]
    const AWHILE: (Duration, &dyn Fn()) = (Duration::from_secs(60), &|| ());

    /// The kernel's side waits awake as the thread leaves something that it may take back, and goes to sleep for
    /// all that. It has the thread's next request, and none of the one that was taken back.
    #[cfg(windows)]
    #[test]
    fn nfr4_the_kernels_side_leaves_what_may_be_taken_back() {
        let channel = Channel::create(Duration::from_millis(5)).unwrap();
        let (own, near) = (event(), event());
        std::thread::scope(|scope| {
            let kernel = scope.spawn(|| {
                assert_eq!(channel.next(), Some(number(1)));
                channel.reply_and_next_beside(Reply::Return(1), number_of(&own))
            });
            assert_eq!(channel.request(number(1)), Some(Reply::Return(1)));
            for _ in 0..100 {
                let waker = scope.spawn(|| {
                    while channel.asleep(Side::Caller).load(Ordering::SeqCst) == 0 {
                        std::hint::spin_loop();
                    }
                    assert!(!channel.runs_its_code());
                    rings(&near);
                });
                let back = channel.request_near(Request::Outside, AWHILE, number_of(&near));
                assert_eq!(back, Err(super::Back));
                assert!(channel.runs_its_code());
                waker.join().unwrap();
            }
            let last = scope.spawn(|| channel.request(number(2)));
            assert_eq!(kernel.join().unwrap(), Some(number(2)));
            channel.reply(Reply::Return(2));
            assert_eq!(last.join().unwrap(), Some(Reply::Return(2)));
        });
    }

    /// Whoever rings the kernel's side may do so before the thread has said that it waits. The request is that
    /// side's then as well.
    #[cfg(windows)]
    #[test]
    fn nfr4_a_ring_before_the_thread_waits_is_not_lost() {
        let channel = Channel::create(Duration::ZERO).unwrap();
        let (own, near) = (event(), event());
        std::thread::scope(|scope| {
            let kernel = scope.spawn(|| {
                assert_eq!(channel.next(), Some(number(1)));
                channel.reply_and_next_beside(Reply::Return(1), number_of(&own))
            });
            assert_eq!(channel.request(number(1)), Some(Reply::Return(1)));
            rings(&own);
            // Until that side saw it, and sleeps again.
            while channel.slot().rung.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            let waits =
                scope.spawn(|| channel.request_near(Request::Outside, AWHILE, number_of(&near)));
            assert_eq!(kernel.join().unwrap(), Some(Request::Outside));
            // What rings the thread now comes too late: the kernel's side has what it left.
            rings(&near);
            std::thread::sleep(Duration::from_millis(5));
            channel.reply(Reply::Return(3));
            assert_eq!(waits.join().unwrap(), Ok(Some(Reply::Return(3))));
        });
    }

    /// A thread that the host does not let wait for the event has its request taken by the kernel's side at once,
    /// and sleeps until the answer: it neither goes round nor waits for a ring that it cannot have.
    #[cfg(windows)]
    #[test]
    fn nfr4_a_thread_that_may_not_wait_for_the_event_asks_as_any_other() {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::DuplicateHandle;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, EVENT_MODIFY_STATE};
        let near = event();
        let mut sets = std::ptr::null_mut();
        // SAFETY: the event is open, and the copy is this test's own.
        let sets = unsafe {
            let this = GetCurrentProcess();
            let own = near.as_raw_handle() as _;
            let done = DuplicateHandle(this, own, this, &mut sets, EVENT_MODIFY_STATE, 0, 0);
            assert_ne!(done, 0);
            OwnedHandle::from_raw_handle(sets as _)
        };
        let channel = Channel::create(Duration::ZERO).unwrap();
        std::thread::scope(|scope| {
            let waits =
                scope.spawn(|| channel.request_near(Request::Outside, AWHILE, number_of(&sets)));
            // Nobody rings anything.
            assert_eq!(channel.next(), Some(Request::Outside));
            channel.reply(Reply::Return(4));
            assert_eq!(waits.join().unwrap(), Ok(Some(Reply::Return(4))));
        });
    }

    /// A thread whose request the kernel's side took waits for its answer alone, for as long as that takes. A ring
    /// is for the thread that waits for the same event after it, and gets there without the first one's help.
    #[cfg(windows)]
    #[test]
    fn nfr4_a_ring_is_not_for_a_thread_that_waited_for_the_same_event_before() {
        let [first, second] = [0; 2].map(|_| Channel::create(Duration::ZERO).unwrap());
        let (own, near) = (event(), event());
        std::thread::scope(|scope| {
            for time in 0..200 {
                let waits =
                    scope.spawn(|| first.request_near(Request::Outside, AWHILE, number_of(&near)));
                // The kernel's side is rung for something else, and has what the thread left.
                rings(&own);
                assert_eq!(first.take_beside(number_of(&own)), Some(Request::Outside));
                // It may have seen that by itself.
                while (first.leaves_beside()).is_some_and(|waits| first.waits_beside(waits)) {
                    std::thread::yield_now();
                }
                assert_eq!(first.leaves_beside(), None);
                let next =
                    scope.spawn(|| second.request_near(Request::Outside, AWHILE, number_of(&near)));
                while second.asleep(Side::Caller).load(Ordering::SeqCst) == 0 {
                    std::thread::yield_now();
                }
                rings(&near);
                assert_eq!(next.join().unwrap(), Err(super::Back), "{time}");
                assert!(!waits.is_finished());
                first.reply(Reply::Return(time));
                assert_eq!(waits.join().unwrap(), Ok(Some(Reply::Return(time))));
            }
        });
    }

    /// Both sides are rung at once, again and again: one of them has what the thread left, and never both.
    #[cfg(windows)]
    #[test]
    fn x_nfr5_what_a_thread_may_take_back_is_had_by_one_side_alone() {
        const TIMES: u64 = 2000;
        let channel = Channel::create(Duration::ZERO).unwrap();
        let (own, near) = (event(), event());
        std::thread::scope(|scope| {
            let kernel = scope.spawn(|| {
                let (mut had, mut said) = (0, channel.next());
                loop {
                    match said {
                        Some(Request::Outside) => had += 1,
                        Some(Request::Syscall(_)) => {}
                        None => return had,
                        other => panic!("{other:?}"),
                    }
                    said = channel.reply_and_next_beside(Reply::Resume, number_of(&own));
                }
            });
            assert_eq!(channel.request(number(1)), Some(Reply::Resume));
            let (mut back, mut answered) = (0, 0);
            for time in 0..TIMES {
                let ringer = scope.spawn(|| {
                    rings(&own);
                    rings(&near);
                });
                match channel.request_near(Request::Outside, AWHILE, number_of(&near)) {
                    Err(super::Back) => back += 1,
                    Ok(Some(Reply::Resume)) => answered += 1,
                    Ok(other) => panic!("{time}: {other:?}"),
                }
                ringer.join().unwrap();
            }
            channel.close();
            assert_eq!(kernel.join().unwrap(), answered);
            assert_eq!(back + answered, TIMES);
        });
    }

    #[cfg(windows)]
    #[test]
    fn x_fr35_a_thread_that_waits_near_hears_that_its_channel_closed() {
        let channel = Channel::create(Duration::ZERO).unwrap();
        let near = event();
        std::thread::scope(|scope| {
            let waits =
                scope.spawn(|| channel.request_near(Request::Outside, AWHILE, number_of(&near)));
            while channel.asleep(Side::Caller).load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            channel.close();
            assert_eq!(waits.join().unwrap(), Ok(None));
        });
    }

    /// Both sides would wait awake for an hour. The thread finds the kernel's side asleep, and that one
    /// finds the thread asleep after some work: each sleeps at once, and the other hears it.
    #[cfg(windows)]
    #[test]
    fn nfr4_a_side_that_finds_the_other_asleep_hands_over_to_it() {
        let channel = Channel::create(Duration::from_secs(3600)).unwrap();
        std::thread::scope(|scope| {
            let kernel = scope.spawn(|| {
                let asleep = super::Waits {
                    awake: false,
                    owes: false,
                    twice: false,
                    beside: None,
                };
                let first = channel.take_as(asleep, None);
                let caller = sleeps(&channel, Side::Caller);
                // Longer than a hand-over.
                std::thread::sleep(Duration::from_millis(2));
                (first, caller, channel.reply_and_next(Reply::Return(7)))
            });
            let kernel_slept = sleeps(&channel, Side::Kernel);
            let answer = channel.request(number(1));
            let handed = sleeps(&channel, Side::Kernel);
            let guest = scope.spawn(|| channel.request(number(2)));
            let (first, caller, second) = kernel.join().unwrap();
            channel.close();
            assert!(kernel_slept, "the kernel's side does not sleep");
            assert_eq!(first, Some(number(1)));
            assert!(caller, "the thread waited awake for a side that slept");
            assert_eq!(answer, Some(Reply::Return(7)));
            assert!(handed, "the kernel's side stayed awake after long work");
            assert_eq!(second, Some(number(2)));
            assert_eq!(guest.join().unwrap(), None);
        });
    }

    /// A thread that waits for nothing certain goes by itself, and only while nobody took what it said:
    /// whoever takes it finds a thread that is there, or a closed channel.
    #[test]
    fn nfr4_a_request_is_withdrawn_until_the_kernels_side_has_it() {
        let channel = Channel::create(Duration::ZERO).unwrap();
        let start = Request::Start { place: 3 };
        let short = Duration::from_millis(1);
        let (says, taken) = mpsc::channel();
        std::thread::scope(|scope| {
            let kernel = scope.spawn(|| {
                let first = channel.next();
                says.send(()).unwrap();
                first
            });
            let answered = channel.request_or_after(start.clone(), short, &|| {
                taken.recv().unwrap();
                assert!(!channel.withdraws());
                channel.reply(Reply::Again);
            });
            assert_eq!(answered, Some(Reply::Again));
            assert_eq!(kernel.join().unwrap(), Some(start.clone()));
        });
        let left = channel.request_or_after(start, short, &|| assert!(channel.withdraws()));
        assert_eq!(left, None);
        assert!(channel.closed());
        assert_eq!(channel.next(), None);
        assert!(!channel.withdraws());
    }

    /// What a side knows of the last time decides, for each thing that is said on its own.
    #[test]
    fn nfr4_a_wait_is_expected_as_long_as_the_same_took_before() {
        let pace = Pace::default();
        let [reads, opens] = [0, 257].map(|number| asked_of(SYSCALL, number));
        assert_ne!(reads, opens);
        assert!(!pace.is_long(Side::Caller, opens));
        pace.learn(Side::Caller, opens, 50_000);
        assert!(pace.is_long(Side::Caller, opens));
        assert!(!pace.is_long(Side::Caller, reads));
        assert!(!pace.is_long(Side::Kernel, opens));
        pace.learn(Side::Caller, opens, 3_000);
        assert!(!pace.is_long(Side::Caller, opens));
        // What the code does after an answer goes with the call, and what its process is asked does not.
        for answer in [RETURN, RESUME] {
            assert_eq!(answer_of(answer, opens), opens);
        }
        assert_ne!(answer_of(WANT_FRAME, opens), opens);
        assert_ne!(
            answer_of(WANT_FRAME, opens),
            answer_of(WANT_FRAME + 1, opens)
        );
        pace.learn(Side::Kernel, u32::MAX, u32::MAX);
        assert!(pace.is_long(Side::Kernel, u32::MAX));
    }

    /// The kernel's side looks at the clock only for a request that one of the two sleeps for.
    #[cfg(windows)]
    #[test]
    fn nfr4_a_call_both_sides_stay_awake_for_is_timed_by_the_thread_alone() {
        let channel = Channel::create(Duration::from_secs(3600)).unwrap();
        let what = asked_of(SYSCALL, 1);
        let worked = || channel.slot().worked.load(Ordering::Relaxed);
        std::thread::scope(|scope| {
            let kernel = scope.spawn(|| {
                while channel.next().is_some() {
                    channel.reply(Reply::Return(7));
                }
            });
            let mut said = Vec::new();
            for long in [0, 50_000, 0] {
                channel.pace.learn(Side::Caller, what, long);
                let answer = channel.request(number(1));
                said.push((answer, worked() == super::UNTIMED));
            }
            channel.close();
            kernel.join().unwrap();
            let seven = || Some(Reply::Return(7));
            assert_eq!(said, [(seven(), true), (seven(), false), (seven(), true)]);
        });
    }

    /// Both sides work for a while that changes each time, so that each finds the other awake, asleep,
    /// and on its way to either. Every call has its own answer.
    #[test]
    fn nfr4_no_call_is_lost_whichever_side_sleeps_first() {
        const CALLS: u64 = 20_000;
        for spin in [Duration::ZERO, Channel::SPIN] {
            let channel = Channel::create(spin).unwrap();
            let work = |seed: u64| {
                let long = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
                let from = std::time::Instant::now();
                while from.elapsed() < Duration::from_micros(long / 2) {
                    std::hint::spin_loop();
                }
            };
            let (ends, ended) = mpsc::channel::<()>();
            std::thread::scope(|scope| {
                let channel = &channel;
                // One that is lost would be waited for for ever.
                scope.spawn(move || {
                    let _ = ended.recv_timeout(Duration::from_secs(60));
                    channel.close();
                });
                let kernel = scope.spawn(move || {
                    let mut asked = channel.next();
                    let mut served = 0;
                    while let Some(Request::Syscall(call)) = asked {
                        work(call.number * 2 + 1);
                        served += 1;
                        asked = channel.reply_and_next(Reply::Return(call.number * 3));
                    }
                    served
                });
                let mut had = 0;
                for call in 0..CALLS {
                    work(call * 2);
                    if channel.request(number(call)) != Some(Reply::Return(call * 3)) {
                        break;
                    }
                    had += 1;
                }
                drop(ends);
                assert_eq!((had, kernel.join().unwrap()), (CALLS, CALLS));
            });
        }
    }

    /// The thread was handed its answer, and its process writes what it likes: that nobody sleeps, or
    /// everybody, that no time went by, or all of it, and it wakes both sides again and again. The
    /// kernel's side takes nothing for a request, and still hears that the process is gone.
    #[test]
    fn nfr5_a_process_cannot_keep_a_side_that_handed_over_from_its_other_wakes() {
        for word in [0, 1, AWAY, 7, u32::MAX] {
            let channel = Channel::create(Channel::SPIN).unwrap();
            let slot = channel.slot();
            let (said, says) = mpsc::channel();
            std::thread::scope(|scope| {
                let guest = scope.spawn(|| channel.request(number(1)));
                assert_eq!(channel.next(), Some(number(1)));
                assert!(sleeps(&channel, Side::Caller));
                scope.spawn(|| {
                    // Longer than a hand-over.
                    std::thread::sleep(Duration::from_millis(1));
                    let _ = said.send(channel.reply_and_next(Reply::Return(5)));
                });
                assert_eq!(guest.join().unwrap(), Some(Reply::Return(5)));
                assert!(sleeps(&channel, Side::Kernel));
                for round in 0..1000u32 {
                    slot.kernel_asleep.store(word, Ordering::SeqCst);
                    slot.caller_asleep.store(word, Ordering::SeqCst);
                    slot.ran_for.store(word, Ordering::Relaxed);
                    slot.worked.store(word, Ordering::Relaxed);
                    slot.expects_long.store(word, Ordering::Relaxed);
                    if round % 2 == 0 {
                        channel.shared.wake(Side::Kernel);
                        channel.shared.wake(Side::Caller);
                    }
                }
                assert_eq!(says.try_recv(), Err(mpsc::TryRecvError::Empty));
                // Last it says that the kernel's side does not sleep.
                slot.kernel_asleep.store(word, Ordering::SeqCst);
                channel.close();
                assert_eq!(says.recv_timeout(Duration::from_secs(20)), Ok(None));
            });
        }
    }

    /// A process writes what it likes into the memory it shares with the kernel's.
    #[test]
    fn nfr5_a_request_that_was_taken_back_is_not_waited_for() {
        let channel = Channel::create(Channel::SPIN).unwrap();
        std::thread::scope(|scope| {
            let guest = scope.spawn(|| channel.request(Request::Start { place: 0 }));
            channel.wait(Side::Kernel, NEAR, None, |state| state == CALLED);
            assert!(channel.asked());
            channel.slot().state.store(IDLE, Ordering::SeqCst);
            assert_eq!(channel.next_asked(), None);
            assert!(!channel.closed());
            channel.close();
            assert_eq!(channel.next_asked(), None);
            assert!(channel.closed());
            assert_eq!(guest.join().unwrap(), None);
        });
    }
}
