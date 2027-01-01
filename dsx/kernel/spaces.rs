//! The address spaces of a guest's processes, as the kernel's host keeps them.
//!
//! The kernel keeps every process's page tables, and no processor reads them. Each address
//! space the kernel makes has a counterpart on the host that holds what is attached for the
//! processes that live in it, and the kernel tells the host of every page that appears,
//! changes or goes. The code of a process runs on the host too: the kernel asks the host to
//! run a thread of a space and hears why the thread left its code. [`Spaces`] is what a host
//! answers those calls with.

use crate::owners::{Owner, Owners};
use dsx_memory::{Access, Pool};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, OnceLock};

/// The processor's own counter, which the kernel and the programs of a guest process both read.
#[derive(Debug, Clone, Copy)]
pub struct Counter {
    /// How often it counts in a second.
    pub frequency: u64,
    /// How many counts a guest process's may be behind the kernel's.
    pub slack: u64,
    /// What a processor whose counter may be used says beside it: never 0, and nearly always
    /// another number after a sleep of the computer.
    pub epoch: fn() -> u32,
    /// How long the computer slept since it started: another number after each sleep.
    pub slept: fn() -> u64,
    /// What the kernel's says now.
    pub now: fn() -> u64,
}

/// What [`Spaces::registers`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// Nothing: the thread is gone, or was let go and runs its own code.
    Nothing,
    /// Every register of the thread.
    All,
    /// The system call that the host's kernel carries out for the thread, which was let go, as if
    /// the thread had left for it, and the thread's stack pointer: nothing else.
    Waits,
    /// Nothing: a processor runs the thread's code, or another call about the thread is not over.
    /// It is never waited for here, as its code may run for any time.
    Held,
}

/// Where the kernel's memory is in its process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelPlace {
    /// The address of its first byte, and how long all of it is that the kernel has there.
    pub base: u64,
    pub len: u64,
    /// The kernel's code and its read-only data, counted from the first byte, in whole pages.
    pub code: std::ops::Range<u64>,
    pub constants: std::ops::Range<u64>,
}

/// The kernel's own mappings (vmalloc) as its code in a compartment finds them: `count` GiB of
/// addresses from `start` on, which begin at a whole GiB. Byte `tables` of the kernel's memory begins
/// the processor's tables for them, one page for each GiB, which the kernel writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KernelMaps {
    pub start: u64,
    pub count: u64,
    pub tables: u64,
}

/// Where a thread's system calls enter the kernel's code in its compartment, by the kernel's
/// addresses: the end of its registers on its kernel stack, its `struct hosted_door`, and the
/// function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entrance {
    pub stack: u64,
    pub door: u64,
    pub enter: u64,
}

impl Entrance {
    /// Where the 32-bit word of `struct hosted_door` is that is not 0 while the thread waits for the
    /// lock of its queue of changes, or has it (`HOSTED_DOOR_TURN`).
    pub const TURN: u64 = if cfg!(target_arch = "aarch64") {
        320
    } else {
        200
    };

    /// Where the one is that says whether the thread is in its program's code or in the kernel's.
    pub const STATE: u64 = 0;
}

/// What a processor of the kernel's sleeps on, or a program's thread in its place ([`Spaces::kernel_rings`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ring {
    /// The host's number of it in this process.
    pub number: usize,
    /// Programs' threads sleep on it: a guest's process has to be let wait for it, and not only set it.
    pub is_slept_on: bool,
}

/// What the kernel's host does for the address spaces of the guest's processes. The kernel
/// calls it from its own thread, with a space named by the number [`Spaces::open`] gave.
pub trait Spaces: Sync {
    /// The kernel is about to start, with `memory` as its physical memory. What the kernel
    /// later calls a place in its memory is a byte of this pool.
    fn begin(&self, memory: &Arc<Pool>);

    /// Whether the kernel's code runs in the compartments of the guest's processes on this host, for
    /// their own system calls ([`Spaces::enters`]). Elsewhere each call leaves its process for the
    /// kernel's.
    fn runs_kernel(&self) -> bool {
        false
    }

    /// Which kind of its indirect branches and returns the kernel's image is to use, by the image's numbers
    /// ([`crate::image::Image::uses_branches`]). 0 are the processor's own instructions, for a host where no
    /// program shares a compartment with the kernel's code, and for a processor that needs no others.
    fn branches(&self) -> u32;

    /// The kernel's memory is at `place` in this process, for a host that runs its code in the guest's
    /// processes ([`Spaces::runs_kernel`]). `false` when it has no place there: the kernel does not
    /// start then.
    fn kernel_inside(&self, _place: &KernelPlace) -> bool {
        false
    }

    /// The kernel's code in a compartment may have an interrupt for a processor that sleeps. Processor n
    /// sleeps on the event of this process whose number is that of `rings[n]`, which is good for as long as the
    /// kernel runs: the guest's processes started from here on are to set it when that code halts with n
    /// (`dsx_syscall::Exit::Rings`). `false` where they do not.
    ///
    /// Where programs' threads may carry processors as many handles follow, on which the threads sleep that do, and
    /// one more, for a time that is asked for before the one that the kernel's process sleeps until.
    fn kernel_rings(&self, _rings: &[Ring]) -> bool {
        false
    }

    /// The kernel keeps the processor's tables for its own mappings at `maps`: the compartments made
    /// from here on have them too. Where the kernel's memory begins in each compartment, by which the
    /// tables name its pages. `None` where the compartments have too few addresses for it: the kernel
    /// says so and ends. A host that can make no compartment now is no reason to end: it gives a place
    /// that no compartment will use, and says why when a program is to start.
    fn kernel_maps(&self, _maps: &KernelMaps) -> Option<u64> {
        None
    }

    /// From here on the system calls of `thread`, which waits for the kernel, enter the kernel's code
    /// in its compartment as `door` says. `false` when the thread is gone, or has no way in, for which
    /// its process is ended.
    fn enters(&self, _thread: u64, _door: Entrance) -> bool {
        false
    }

    /// The addresses a guest process has on this host, from the first to the one after the
    /// last: what its compartments give. The kernel hands out nothing outside them.
    fn addresses(&self) -> (u64, u64);

    /// A new, empty address space. `None` when the host cannot hold another, which the
    /// kernel reports to whoever asked for the process as being out of memory.
    ///
    /// The kernel gives the space `queue_pages` zeroed pages of its memory from `queue_at`,
    /// which are the host's to use until the space is closed and its process gone
    /// ([`Spaces::close`]).
    fn open(&self, queue_at: u64, queue_pages: u64) -> Option<u64>;

    /// Where the bytes of each page of the kernel's memory are, on a host that puts some into
    /// the memory of the process that uses them. `None` when all stay in the kernel's.
    fn owners(&self) -> Option<&Owners> {
        None
    }

    /// The `len` bytes of the kernel's memory from `at` are free and stay so during the call:
    /// what [`Spaces::owners`] keeps of nothing but them, and was told of before
    /// ([`Owners::leave`]), goes back to the host ([`Owners::let_go`]), while nobody looks at it.
    fn free_owners(&self, at: u64, len: u64);

    /// The kernel is about to touch what is in the page at `at` of its memory. When this
    /// returns, the bytes are there, and they stay there, or the page's entry says that they are
    /// lost ([`Owner::Lost`]) and the page holds zeros. `thread` waits for the kernel just now and
    /// no other processor runs it, so the host may have it do what is to be done.
    fn bring(&self, _at: u64, _thread: Option<u64>) {}

    /// Reads (`write` false) or writes `len` bytes at `bytes` from byte `at` of the kernel's
    /// memory, inside one page, where the page's bytes are: in the memory of the process that
    /// alone uses it. `false` when the host did not: the page is not such a page, or cannot be
    /// reached there now, and the kernel brings it ([`Spaces::bring`]) and does it itself.
    ///
    /// # Safety
    ///
    /// `bytes` is valid for `len` bytes, for reading or for writing as `write` says.
    unsafe fn own_bytes(&self, _at: u64, _bytes: *mut u8, _len: u64, _write: bool) -> bool {
        false
    }

    /// As [`Spaces::own_bytes`] for bytes of any number of pages, as far as they lie side by side in
    /// the memory of one process. How many of the bytes were done, from the first on: all, or those up
    /// to the end of a page.
    ///
    /// # Safety
    ///
    /// As [`Spaces::own_bytes`].
    unsafe fn own_run(&self, _at: u64, _bytes: *mut u8, _len: u64, _write: bool) -> u64 {
        0
    }

    /// Puts a copy of the page at `from` of the kernel's memory into the page at `to`, which the
    /// kernel just took for the process of `thread` alone: in that process's memory, so `to`
    /// is its own from here on. `false` when the host did not, and the kernel copies the page
    /// itself. `from` may be `to`: the kernel filled the page itself, and it moves there.
    fn own_copy(&self, _to: u64, _from: u64, _thread: u64) -> bool {
        false
    }

    /// As [`Spaces::own_copy`], for the space `space` (one the kernel calls 1 and up, less 1):
    /// one whose process does not run now, as the child of a fork. A space with no process yet
    /// has the copy made in the kernel's memory, and taken into its process's memory when that
    /// starts.
    fn own_copy_for(&self, _to: u64, _from: u64, _space: u64) -> bool {
        false
    }

    /// As [`Spaces::own_copy`], for the process whose own page `from` is: the kernel moves the
    /// page to `to` (as it does to put pages together), and the copy stays in that process's
    /// memory. `false` when `from` is not a process's own page, or the host did not.
    fn own_copy_beside(&self, _to: u64, _from: u64) -> bool {
        false
    }

    /// Moves the page at `at` of the kernel's memory, which the process of `space` alone maps,
    /// at `guest`, into that process's memory, where it is its own from then on: the kernel had
    /// the bytes brought to use them, and is done. `false` when the host did not, and the page
    /// stays the kernel's.
    fn own_home(&self, _at: u64, _space: u64, _guest: u64) -> bool {
        false
    }

    /// The piece of the kernel's memory at `at` holds pages of the space `space` alone, which
    /// only its process and the kernel map, or with `None` does not any more. The host counts
    /// such a piece as that process's own memory while no other process was given it.
    fn own_piece(&self, _at: u64, _space: Option<u64>) {}

    /// Has `thread`, which waits in the kernel, do a futex's atomic operation on the word at
    /// `address` of its process, where the word is ([`WORD_CMPXCHG`] or a `FUTEX_OP_*` with
    /// `operand`), and returns what the word held before. `None` when it did not, and the kernel
    /// does it in its own memory.
    fn user_word(
        &self,
        _thread: u64,
        _address: u64,
        _op: u32,
        _operand: u32,
        _expected: u32,
    ) -> Option<u32> {
        None
    }

    /// Reads the bytes from `address` of the memory of `thread`'s process into `bytes`, if the thread
    /// left all of them with the call it is in, as it saw them when it made it. `None` when it has
    /// nothing with that call, or not any more. The kernel knows that the page may be read.
    fn input(&self, _thread: u64, _address: u64, _bytes: &mut [u8]) -> Option<bool> {
        None
    }

    /// Has the process of `thread`, which is in a call that the kernel carries out, make a socket
    /// for the kernel. `true` once it is there, for [`Spaces::socket`] to take. `false` when
    /// `thread` was let go to do it, as [`Left::Away`] says: this is to be asked again once the
    /// thread said something ([`Spaces::wait`]), as often as it takes. This waits for nothing, so a
    /// process that never answers holds the task that waits for it, and no processor.
    fn make_socket(&self, thread: u64, kind: SocketKind) -> std::io::Result<bool> {
        self.make_several(thread, kind, 1)
    }

    /// As [`Spaces::make_socket`], for a call that takes `count` of them. They are made one after the
    /// other.
    fn make_several(
        &self,
        _thread: u64,
        _kind: SocketKind,
        _count: usize,
    ) -> std::io::Result<bool> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// What has the process of `thread` make sockets as [`Spaces::make_socket`] does, and waits for none.
    /// `thread` may be any thread, also one that runs, and the process makes them whatever its threads
    /// do, on any thread's behalf. What is to be done with a socket is told once: with
    /// [`std::io::ErrorKind::BrokenPipe`] or [`std::io::ErrorKind::NotFound`] when the process is
    /// gone, which is also what this fails with then. Each time one is asked for, that says whether it
    /// is for IPv6, whatever `kind` says of it.
    fn sockets(&self, _thread: u64, _kind: SocketKind) -> std::io::Result<crate::apart::Later> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The socket of the host's that the process of `thread` made ([`Spaces::make_socket`]): to the
    /// host, what is done with it is done by that process. The handle is this process's own, and
    /// the caller's to close. A guest process may have given any handle that it has.
    /// [`std::io::ErrorKind::WouldBlock`] when there is none of that kind yet. One that nobody took
    /// is closed when the thread goes on.
    fn socket(&self, _thread: u64, _kind: SocketKind) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The process of `thread` answers the names that a program of the guest asks for, with the
    /// host's resolver: to the host it is that process that asks. Returns one end of a pipe, this
    /// process's own and the caller's to close, which a DNS message goes over behind its length in
    /// two bytes, and each answer back so. With `datagrams`, an answer is one that the program takes
    /// in a datagram. `thread` may be any thread, also one that runs.
    fn names(&self, _thread: u64, _datagrams: bool) -> std::io::Result<crate::links::PipeEnd> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The process of `thread` finds the way for a program of the guest that speaks to a proxy, as
    /// the host has it for each destination: it is the process that the host sees go there.
    /// Returns one end of a pipe, this process's own and the caller's to close, and what has a
    /// socket that the process gives over it be this process's ([`crate::links::Links::through`]).
    /// `thread` may be any thread, also one that runs.
    fn proxy(&self, _thread: u64) -> std::io::Result<(crate::links::PipeEnd, crate::links::Fetch)> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The `pages` pages from `at` are free: no space has them, and their bytes are lost.
    fn drop_pages(&self, _at: u64, _pages: u64) {}

    /// The kernel's code in a compartment gave a process each of the pages at `pages` as a new one, and
    /// the kernel's memory may hold there what it held before. The host has that back for those whose
    /// bytes are in a process's memory now. The others are somebody's again, and stay as they are.
    fn left_behind(&self, _pages: &[u64]) {}

    /// The pieces of the kernel's memory at these places, each with its number
    /// ([`dsx_memory::Pool::piece`]), are gone: every page of them was free. A process that was
    /// given one lets go of it, also when all its threads wait, and so does one of the pages of
    /// its own that are free. Without a piece it is about those alone.
    fn pieces_gone(&self, _gone: &[(u64, u64)]) {}

    /// Has `close` take away each of `pieces` of the kernel's memory that holds nothing. Each is where
    /// it is, and a bit for each of its pages whose bytes are elsewhere: the kernel holds those pages,
    /// and has the piece's others, which are free, to itself. `close` is called where the bytes of none
    /// of those pages are in the piece, and says as [`Spaces::pieces_gone`] takes it what went, or
    /// `None` when it stays. The second word of each piece that went is 0 then. How many went.
    ///
    /// None of those pages comes back into the kernel's memory before every process that has such a
    /// piece has let go of it: its kernel's code would find there what the memory was before.
    fn pieces_away(
        &self,
        _pieces: &mut [[u64; 2]],
        _close: &mut dyn FnMut(u64) -> Option<Vec<(u64, u64)>>,
    ) -> u64 {
        0
    }

    /// The kernel has no use for the space any more. Nothing of it is named again. With
    /// `shared`, another space may have pages that this one had, and the bytes of those are
    /// brought into the kernel's memory first.
    ///
    /// `true` when the pages of the space's queue are the kernel's again. `false` when its process
    /// has yet to end, which this does not wait for: the process may read and write them until
    /// then, and [`Spaces::free_queues`] names them once it is gone.
    fn close(&self, space: u64, shared: bool) -> bool;

    /// The queues of closed spaces whose processes are gone since the kernel last called, by where
    /// each begins, as many as fit in `queues`. How many; those left over come with the next call.
    fn free_queues(&self, _queues: &mut [u64]) -> usize {
        0
    }

    /// What the host calls once there is one more of them. Called once, before any space is closed.
    fn on_free_queue(&self, _told: Box<dyn Fn() + Send + Sync>) {}

    /// `pages` pages of the kernel's physical memory from byte `at` appear at the address
    /// `guest`, replacing whatever was there, for the process to use as `access` says.
    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access);

    /// Nothing is at `guest` for `pages` pages any more.
    fn unmap(&self, space: u64, guest: u64, pages: u64);

    /// The process may not write what it has in the `pages` pages from `guest` any more. Every
    /// page stays where it is, and none comes.
    fn read_only(&self, space: u64, guest: u64, pages: u64);

    /// The kernel took pages away from the space, or some of what a process may do with them,
    /// and needs it to be so now: it uses the pages for something else next. When this
    /// returns, every change before it holds for every thread of the space, also for one
    /// whose code runs on another processor. Without this call such a thread has the changes
    /// when it next leaves its code.
    fn settle(&self, space: u64);

    /// The host is about to let go of a file whose pages it showed the kernel: the one with the
    /// handle `file` in this process ([`Pool::file_at`]). No space has a page of it any more,
    /// and when this returns no guest process holds it, whether its threads run or not: the
    /// host shortens no file that a process holds.
    fn forget_file(&self, file: u32);

    /// The process whose only thread is `thread` leaves the space `from` for `to`, in which
    /// nothing has run: it runs another program. The host may go on with what it has for the
    /// process instead of making it anew. Nothing of `from` is in `to`, and the kernel closes
    /// `from` and the thread as it does in any case.
    fn pass(&self, _from: u64, _to: u64, _thread: u64) {}

    /// A new thread to run code in `space`. `None` when the host cannot run one, which ends
    /// the process that asked.
    fn thread_open(&self, space: u64) -> Option<u64>;

    /// The kernel has no use for the thread any more. `false` when the host's thread may use its
    /// pages of the host's still ([`Spaces::place_thread_host`]): it was let go and has not said
    /// anything since, and nobody waits for that. They stay its own then, for as long as the process
    /// is there.
    fn thread_close(&self, thread: u64) -> bool;

    /// Runs the thread's code until it needs the kernel, and says why it left. With `set`
    /// the thread runs on with exactly `registers`; without, as it stands, and if it left
    /// for a system call, with `registers[AX]` as the call's result.
    ///
    /// When it leaves for a system call, the host writes the number at [`ORIG_AX`], the
    /// arguments ([`ARGUMENTS`]) and where the thread goes on ([`IP`]), and nothing else.
    ///
    /// `processor` is the kernel's processor that runs the thread: each runs one thread at
    /// a time, from its own thread of the host process, and several may run at once.
    ///
    /// It returns [`Left::Interrupt`] when an interrupt waits for that processor. `waiting`
    /// is its word of waiting interrupts: the host reads it once it is ready to hear
    /// [`Spaces::interrupt`] for this processor, and does not run the code if it is not 0.
    /// One that arrives later comes through `interrupt`.
    fn run(
        &self,
        processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        waiting: &AtomicU64,
    ) -> Left;

    /// As [`Spaces::run`], on a host that lets threads go: the processor stays near the thread while
    /// its code runs, so that the thread's next request finds it there and no task waits for it. It
    /// leaves when an interrupt waits, and the thread runs on ([`Left::RunsOn`]): the kernel calls
    /// this again to come back to it, or [`Spaces::run`] to let it go. A thread that waits in a call
    /// of the host's is let go at once.
    fn run_near(
        &self,
        processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        waiting: &AtomicU64,
    ) -> Left {
        self.run(processor, thread, registers, set, waiting)
    }

    /// An interrupt waits for the kernel's `processor` now. If a thread's code runs on it,
    /// the host takes the thread out of it, and its `run` returns [`Left::Interrupt`]. Called
    /// from a thread of the host that is not that processor's.
    fn interrupt(&self, processor: usize);

    /// Ends the process of number `process` on the host, which a processor waited for too long
    /// ([`crate::waits`]). `false` when there is none. Whoever waits for it goes on then as when it
    /// ends by itself. Called from a thread that is no processor.
    fn end_silent(&self, _process: u32) -> bool {
        false
    }

    /// What the thread of the kernel's `processor` is with, in words, for a report of a processor
    /// that takes no interrupts. Called from another processor's thread. It waits for nothing.
    fn doing(&self, _processor: usize) -> String {
        String::new()
    }

    /// What is known of the process of number `process` on the host, which a processor waits for too
    /// long, in words: what it was asked, and where its threads are. Called from a thread that is no
    /// processor. It waits for nothing.
    fn silent(&self, _process: u32) -> String {
        String::new()
    }

    /// What is known of the page that the program of `space` has at `guest` and the kernel at byte `at` of its
    /// memory, in words: where it is, and what was done to it last. For a report of a page that has not what a
    /// program wrote. It waits for whoever changes the process's memory. Only where a host is made to be
    /// tested is anything known.
    fn page_said(&self, _space: u64, _guest: u64, _at: u64) -> String {
        String::new()
    }

    /// The kernel's task `task` is about to wait for `thread`, whose `run` said [`Left::Away`].
    /// [`Waited::Asked`] when the thread has asked for something already (or is gone): the task
    /// runs it again at once. Otherwise the host keeps `task` in mind, and once the thread asks
    /// it calls what [`Spaces::on_wake`] gave and has [`Spaces::woken`] give `task` once:
    /// [`Waited::Kept`] for a task it keeps now, [`Waited::Held`] for one it kept already.
    fn wait(&self, _thread: u64, _task: u64) -> Waited {
        Waited::Asked
    }

    /// The kernel's task `task` waits for `thread` no more, though it said nothing: the task is
    /// killed. Whether the host kept it until now ([`Waited::Kept`]): [`Spaces::woken`] does not
    /// give it then.
    fn unwait(&self, _thread: u64, _task: u64) -> bool {
        false
    }

    /// The nanoseconds `thread` ran while it was away, in its own code and in the host's kernel,
    /// since this was last asked: [`Spaces::wait`] said that it asked. No processor of the kernel's
    /// was with it, so the kernel saw nothing of them. 0 on a host that lets no thread go.
    fn ran(&self, thread: u64) -> [u64; 2];

    /// What [`Spaces::ran`] would give by now for `thread`, which is away, also while it runs on. It
    /// takes nothing, and is never more than what [`Spaces::ran`] gives later. 0 for a thread that is
    /// not away.
    fn runs(&self, _thread: u64) -> [u64; 2] {
        [0; 2]
    }

    /// The kernel wants `thread`, which is away, back before it asks by itself: the host takes
    /// it out of its code, or out of a call the host's kernel makes for it, and it asks then.
    fn take(&self, _thread: u64) {}

    /// The kernel's task `task` is about to wait for the threads of `space`, as `until` says, and is given
    /// back as by [`Spaces::wait`], whose answers these are: [`Waited::Asked`] when there is nothing to wait
    /// for.
    fn wait_space(&self, _space: u64, _until: Until, _task: u64) -> Waited {
        Waited::Asked
    }

    /// `task` waits no more, though what [`Spaces::wait_space`] kept it for is not over. `true` when it was
    /// kept still: [`Spaces::woken`] does not give it then.
    fn wait_space_no_more(&self, _task: u64) -> bool {
        false
    }

    /// The kernel's page at `at` holds zeros for good, and is what a process is shown, to be read, where
    /// it reads memory that it never wrote. Said once, before any process runs.
    fn zeros_at(&self, _at: u64) {}

    /// None of the kernel's tasks runs the code of `space` any more, and some of them wait for threads of
    /// it that are away: the host stops its process for good and those tasks are woken as if the threads
    /// had asked, once none of its code runs. The process's memory stays until the space is closed.
    fn stop(&self, _space: u64) {}

    /// The tasks whose threads asked since the kernel last called, as many as fit in `tasks`.
    /// How many; those left over come with the next call.
    fn woken(&self, _tasks: &mut [u64]) -> usize {
        0
    }

    /// The nanoseconds the host process of `thread` ran until now, all its threads together, as the
    /// host counts them. 0 when it is gone, and on a host that lets no thread go.
    fn clock(&self, _thread: u64) -> u64 {
        0
    }

    /// Has [`Spaces::rung`] give `owner` once the host process of `thread` ran for `at` nanoseconds
    /// ([`Spaces::clock`]), after what [`Spaces::on_wake`] gave was called. It does so once, and in
    /// place of what was asked for `owner` and that process before; with 0 for `at`, never. 0, or a
    /// negative error number.
    fn alarm(&self, _thread: u64, _owner: u64, _at: u64) -> i64 {
        NOT_SUPPORTED
    }

    /// The owners whose time came since the kernel last called, as many as fit in `owners`. How
    /// many; those left over come with the next call.
    fn rung(&self, _owners: &mut [u64]) -> usize {
        0
    }

    /// `task` waited for something else than a process, and that is there: [`Spaces::woken`] gives it.
    fn wakes(&self, _task: u64) {}

    /// What the host calls once a task waits no more ([`Spaces::wait`]): it has the kernel ask
    /// [`Spaces::woken`] and [`Spaces::rung`] which. Called once, before any thread runs.
    fn on_wake(&self, _wake: Box<dyn Fn() + Send + Sync>) {}

    /// Whether a process that the kernel let go of has not ended yet: its memory is still to come
    /// back. Always `false` on a host that refuses no memory.
    fn leaving(&self) -> bool {
        false
    }

    /// What the host calls each time a guest process is gone, and its memory with it. The last one
    /// given holds. Never called on a host that refuses no memory.
    fn on_ended(&self, _ended: Box<dyn Fn() + Send + Sync>) {}

    /// What the host calls each time a process is gone whose space the kernel has not closed: something
    /// of the host's ended it, and the kernel is to end the program ([`Spaces::gone`]). Called once,
    /// before any thread runs.
    fn on_gone(&self, gone: Box<dyn Fn() + Send + Sync>);

    /// The spaces of those since the kernel last called, as many as fit in `spaces`. How many; those left
    /// over come with the next call.
    fn gone(&self, spaces: &mut [u64]) -> usize;

    /// The process of `space`, which has none on the host yet, goes by `name`, that whoever made it
    /// gave. `false` while the host asks which program it runs such a process from: what
    /// [`Spaces::on_named`] gave is called once it knows, and the kernel asks again. One without a
    /// program of its own is known too.
    fn named(&self, _space: u64, _name: &str) -> bool {
        true
    }

    /// What the host calls when it knows more of its programs. Called once, before the kernel
    /// starts.
    fn on_named(&self, _told: Box<dyn Fn() + Send + Sync>) {}

    /// The process of the new `space` is to have a process of its own on the host, which
    /// [`Spaces::thread_open`] asks for once its first thread is there. The program of the space
    /// `maker` makes it, and it goes by `name`. The host may start one while the kernel copies the
    /// maker. Whether one waits for the next that `maker` makes too: the kernel says then when that
    /// one waits ([`Spaces::waits`]).
    ///
    /// `maker` is 0 where nobody makes it: a process that is there already takes a new program that
    /// cannot run in the host process it has.
    fn begins(&self, _space: u64, _maker: u64, _name: Option<&str>) -> bool {
        false
    }

    /// The program of the space `space` ended by itself, without a signal, and its maker, whose space is
    /// `maker`, has the same users, groups, capabilities, security label, system call filters and
    /// namespaces. All that the space had to do with others is done, and its only thread's
    /// [`Spaces::thread_close`] and then [`Spaces::close`] follow, in this order. `true` when the host
    /// keeps the process for the next child of the maker, once both are done and nothing of this one is
    /// left in it. The kernel says of the next child whether it is like the maker still: if it is not, it
    /// calls [`Spaces::waits`] before [`Spaces::begins`].
    fn leaves(&self, _space: u64, _maker: u64) -> bool {
        false
    }

    /// The program of the space `maker` waits for something, and has no child that could end. Called
    /// from inside the kernel's scheduler.
    fn waits(&self, _maker: u64) {}

    /// None of the kernel's processors has anything to do. Called from the last of them that ran out
    /// of it.
    fn rests(&self) {}

    /// The host's memory runs `low`, or does no more. Called when that changes, on a host that says
    /// so by itself.
    fn memory_low(&self, _low: bool) {}

    /// Writes all the thread's registers: every one but [`ORIG_AX`], [`CS`] and [`SS`], which
    /// are the kernel's to say. Of a thread that was let go ([`Left::Away`]), which nobody can
    /// ask, it writes what [`Told::Waits`] says.
    fn registers(&self, thread: u64, registers: &mut Registers) -> Told;

    /// Writes the thread's extended state (its floating point and vector registers, as an
    /// XSAVE area in the standard form) into the kernel's memory at offset `at`, where
    /// `capacity` bytes are free for it. Returns the area's length and the parts it has, as
    /// the bits of XCR0. `None` when the thread is gone or the area does not fit.
    fn extended(&self, thread: u64, at: u64, capacity: u64) -> Option<(u64, u64)>;

    /// Replaces the thread's extended state with the `len` bytes of a standard XSAVE area in
    /// the kernel's memory at offset `at`. `false`, with the thread as it was, when the
    /// thread is gone or the area is not one it can have.
    fn set_extended(&self, thread: u64, at: u64, len: u64) -> bool;

    /// Gives the thread the debug registers `registers` ([`DEBUG_WORDS`]): on x86-64 DR0 to
    /// DR3, then DR7; on ARM64 each breakpoint's value and control register for sixteen, then
    /// each watchpoint's, in pairs. It has them from its next run on. `false`, with the thread
    /// as it was, when the thread is gone or its processor does not take them.
    fn set_debug(&self, _thread: u64, _registers: [u64; DEBUG_WORDS]) -> bool {
        false
    }

    /// Gives the ARM64 thread its pointer authentication keys ([`KEY_WORDS`]: each key low then
    /// high, APIA, APIB, APDA, APDB and APGA) and turns on those of the first four that `enabled`
    /// names, a bit each in that order. It has them from its next run on. `false`, with the
    /// thread as it was, when the thread is gone or its processor gives it no keys of its own.
    fn set_keys(&self, _thread: u64, _keys: [u64; KEY_WORDS], _enabled: u64) -> bool {
        false
    }

    /// The length in bytes of the SVE vector registers a guest thread has: one for every
    /// thread, 0 when a thread has no SVE.
    fn vector_length(&self) -> u64 {
        0
    }

    /// How many breakpoints and watchpoints a thread may have ([`Spaces::set_debug`]), where the
    /// host has a say in it beside its processor: none of either where it gives a program none.
    fn breakpoints(&self) -> Option<(u8, u8)> {
        None
    }

    /// Whether the calls of the ARM64 thread that the host's kernel carries out itself may be
    /// passed tagged addresses from its next run on, if that kernel lets a program ask for it.
    /// `false` when the thread is gone or its processor has none.
    fn pass_tagged(&self, _thread: u64, _on: bool) -> bool {
        false
    }

    /// Whether the host's kernel carries out some of a guest process's calls itself, once the
    /// kernel checked what they use: a host whose kernel is Linux, where a guest process runs
    /// as an ordinary process of it. The calls below are only made when it does.
    ///
    /// A process that does keeps a table of the rights each of its descriptors has, which its
    /// own threads read before each call (`dsx_syscall::pass`). A new process starts with no
    /// rights and no host descriptors of the guest's, also one made by fork or one whose host
    /// process goes on with a new program (`pass`): everything the old one was given goes.
    fn passes(&self) -> bool {
        false
    }

    /// The process of guest thread `thread` holds `file` at its descriptor `fd` as well, and the
    /// host's kernel carries out the calls on it that `rights` name (`dsx_syscall::pass`'s
    /// rights). The thread puts the descriptor in place before it runs on, and the rights hold
    /// only from then: until then no thread of the process uses them. 0, or the error's number
    /// negated.
    fn pass_file(&self, _thread: u64, _fd: u64, _file: &std::fs::File, _rights: u8) -> i64 {
        NOT_SUPPORTED
    }

    /// The process of guest thread `thread` maps `length` bytes of `file` from `offset` at its
    /// address `address`, shared, with `access` (`HOSTED_ACCESS_*`), as the host's kernel maps
    /// that file: a device's memory, such as a GPU's buffer, which only the host's kernel can
    /// map. The kernel has set the range aside for it and maps no page there itself: the mapping
    /// stays whatever [`Spaces::unmap`] names, until [`Spaces::unmap_file`]. It replaces what was
    /// mapped there before. 0, or the error's number negated.
    fn map_file(
        &self,
        _thread: u64,
        _address: u64,
        _length: u64,
        _file: &std::fs::File,
        _offset: u64,
        _access: u64,
    ) -> i64 {
        NOT_SUPPORTED
    }

    /// The process of `space` has nothing of a file that [`Spaces::map_file`] mapped in the
    /// `length` bytes from `address` any more, once [`Spaces::settle`] returned.
    fn unmap_file(&self, _space: u64, _address: u64, _length: u64) {}

    /// Reads (`write` false) or writes `len` bytes at `bytes` from the address `address` of the
    /// process of `space`, in a range where it has a device's memory ([`Spaces::map_file`]),
    /// which the kernel has no page of and the device gives this process nothing of. `false` when
    /// the host did not.
    ///
    /// # Safety
    ///
    /// `bytes` is valid for `len` bytes, for reading or for writing as `write` says.
    unsafe fn device_bytes(
        &self,
        _space: u64,
        _address: u64,
        _bytes: *mut u8,
        _len: u64,
        _write: bool,
    ) -> bool {
        false
    }

    /// The process of `space` has a driver of the host's use memory by its address from now on, so
    /// the driver may hold any page of the kernel's that the process has: the `pages` pages from
    /// byte `at`, which it has already, and all it is given after. As such a page is free
    /// ([`Spaces::drop_pages`]), what the driver may hold leaves the kernel's memory.
    fn device_holds(&self, _space: u64, _at: u64, _pages: u64) {}

    /// The process of guest thread `thread` holds `file` among its own descriptors, where no
    /// descriptor of the guest's is, for a call the thread then makes with it
    /// ([`Spaces::call_away`]): its number there, or the error's number negated. It is there
    /// until [`Spaces::drop_own`].
    fn give_file(&self, _thread: u64, _file: &std::fs::File) -> i64 {
        NOT_SUPPORTED
    }

    /// Guest thread `thread`, which is in a system call the kernel carries out, makes the call
    /// `number` with `arguments` on the host itself: one the kernel checked and that only the
    /// host's kernel can carry out where the guest's code is, as a request on a device whose
    /// argument points into the process's memory. 1 when the thread is let go meanwhile, as
    /// after [`Spaces::run`] said [`Left::Away`]: the kernel's task waits for it with
    /// [`Spaces::wait`], holding no processor, and then takes what the call returned with
    /// [`Spaces::called`]. 0 when [`Spaces::called`] waits for it itself, on a host whose
    /// threads are not let go. The error's number negated when the call was not made.
    fn call_away(&self, _thread: u64, _number: u64, _arguments: [u64; 6]) -> i64 {
        NOT_SUPPORTED
    }

    /// As [`Spaces::call_away`], for a call on a futex that the kernel took from the thread, in the
    /// host's own queues, which hold every waiter. Its argument `place` is to point at the time
    /// `until`, in seconds and nanoseconds, kept where the host has room for it; with `place` 6
    /// the call has none. [`Spaces::take`] ends the wait, and the call has then failed with EINTR.
    fn futex_away(
        &self,
        _thread: u64,
        _number: u64,
        _arguments: [u64; 6],
        _place: u64,
        _until: [u64; 2],
    ) -> i64 {
        NOT_SUPPORTED
    }

    /// What the call that [`Spaces::call_away`] had guest thread `thread` make returned, as a
    /// raw system call returns it. Called once the thread asked.
    fn called(&self, _thread: u64) -> i64 {
        NOT_SUPPORTED
    }

    /// The process of guest thread `thread` closes its own descriptor `own`
    /// ([`Spaces::give_file`]), or one the host's kernel made for it in a call
    /// ([`Spaces::fetch_file`]).
    fn drop_own(&self, _thread: u64, _own: u64) {}

    /// The file that the host's kernel made at descriptor `fd` of the process of guest thread
    /// `thread`, in a call the thread made for the kernel ([`Spaces::call_away`]), as a file of
    /// this process's. The process keeps its descriptor until [`Spaces::drop_own`].
    fn fetch_file(&self, _thread: u64, _fd: u64) -> std::io::Result<std::fs::File> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The rights descriptor `fd` of the process of `space` has from now on. Rights taken
    /// away are gone when this returns.
    fn pass_rights(&self, _space: u64, _fd: u64, _rights: u8) {}

    /// The process of guest thread `thread` closes its host descriptor `fd` before the thread
    /// runs on.
    fn pass_close(&self, _thread: u64, _fd: u64) {}

    /// The device request `command` on descriptor `fd` of the process of `space` passes from
    /// now on. `false` when the process's table holds no more requests.
    fn pass_command(&self, _space: u64, _fd: u64, _command: u32) -> bool {
        false
    }

    /// Which calls that may pass the guest's own seccomp filter `program` (classic BPF, one
    /// instruction a word) does not let through whatever their arguments: the bits it sets in
    /// `narrowed`, by number. `true` when that is every call, or when the host cannot tell.
    fn pass_judge(&self, _program: &[u64], _narrowed: &mut [u64; NARROWED_WORDS]) -> bool {
        true
    }

    /// Guest thread `thread`, and with `all_threads` every thread of its process, sends the
    /// calls `narrowed` names, and with `all` every call, to the kernel from before it runs on.
    /// With `monotonic` the thread, and never its process with it, also sends those that name a
    /// time on the monotonic clock.
    fn pass_narrow(
        &self,
        _thread: u64,
        _narrowed: &[u64; NARROWED_WORDS],
        _all: bool,
        _monotonic: bool,
        _all_threads: bool,
    ) {
    }

    /// The process of `space`, which no thread was opened in yet, begins registered with the
    /// commands of membarrier() in `barriers`: bit n is command 1 << n.
    fn register_barriers(&self, _space: u64, _barriers: u64) {}

    /// How many pages of its own the host has in each guest process: where a process's own code
    /// hands its calls to the kernel (a host that [`Spaces::passes`]), that code is at addresses
    /// of the process. The kernel sets them aside in every program's memory map, where it gives
    /// the program nothing, and says where ([`Spaces::place_host`]). 0 for a host that has none
    /// there, as one with compartments.
    fn host_pages(&self) -> u64 {
        0
    }

    /// As [`Spaces::host_pages`], for each thread of a guest process
    /// ([`Spaces::place_thread_host`]).
    fn host_thread_pages(&self) -> u64 {
        0
    }

    /// The processor's counter as a guest process reads it, where the kernel's process can read
    /// the same one: the guest's programs then read the time without the kernel. `None` where
    /// they cannot.
    fn counter(&self) -> Option<Counter> {
        None
    }

    /// How many bytes before the end of [`Spaces::host_pages`] a guest process has the host's own
    /// function for the time (`clock_gettime`), on a host whose kernel answers that call of a
    /// guest thread itself ([`Spaces::passes`]). 0 where it has none.
    fn host_clock(&self) -> u64 {
        0
    }

    /// The process of `space` is now this to the user of the guest, also before it has a thread:
    /// the host gives it the priority that goes with it. Called once for each change, with the
    /// kernel's locks held: the host only sets it.
    fn state(&self, space: u64, state: State);

    /// The host's pages of the process of `space` are at `address` from now on. The kernel
    /// never maps a page there, and the host keeps its own there whatever [`Spaces::unmap`]
    /// names.
    fn place_host(&self, _space: u64, _address: u64) {}

    /// The host's pages of guest thread `thread` are at `address`, from before the thread first
    /// runs. They stay there after it is closed until [`Spaces::free_thread_pages`] says otherwise.
    ///
    /// `true` when the thread only begins with that. Nothing is asked of it then until
    /// [`Spaces::run`] says that it is there, before any of its code runs: with [`Left::Away`] while
    /// it is not, and then with [`Left::Interrupt`].
    fn place_thread_host(&self, _thread: u64, _address: u64) -> bool {
        false
    }

    /// Where a closed thread of `space` had its pages of the host's, once nothing of the host's is
    /// there any more. Each is said once. Nobody waits for the host thread: a guest process may keep
    /// one from ending, and keeps no more than those addresses of its own by it.
    fn free_thread_pages(&self, _space: u64) -> Option<u64> {
        None
    }
}

/// What a process is to the user of the guest, as the guest's own manager of its programs says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    /// The user works with it. Each process begins so.
    #[default]
    Front,
    /// The user notices it beside the one they work with: it shows another window, or plays what they
    /// hear, or serves one that does.
    Noticed,
    /// It works where the user does not notice it.
    Background,
    /// It does nothing, and is kept to start fast.
    Cached,
    /// It is a part of the guest that works for every program, and shows and plays nothing itself.
    /// It goes as fast as one in front, whose calls it answers.
    Unseen,
    /// It has windows, of which the user sees none, and it is not heard. A guest that says nothing else of its
    /// processes says this one.
    Away,
}

impl State {
    /// The state the kernel says by its number (`HOSTED_STATE_*`).
    pub fn of(number: u64) -> State {
        match number {
            0 => State::Front,
            1 => State::Background,
            3 => State::Unseen,
            4 => State::Noticed,
            5 => State::Away,
            _ => State::Cached,
        }
    }
}

/// How many words a set of calls takes, a bit for each by its number (`HOSTED_NARROWED_WORDS`).
pub const NARROWED_WORDS: usize = 8;

/// EOPNOTSUPP negated, for a host that passes no call.
pub(crate) const NOT_SUPPORTED: i64 = -95;

/// A thread's registers as the kernel keeps them: its `struct pt_regs`, in the order the
/// processor's programs and debuggers know, then its thread pointers. On x86-64 those are the
/// FS base and the GS base; on ARM64 TPIDR_EL0 and TPIDR2_EL0.
pub type Registers = [u64; REGISTERS];
#[cfg(target_arch = "x86_64")]
pub const REGISTERS: usize = 23;
#[cfg(target_arch = "aarch64")]
pub const REGISTERS: usize = 38;

/// How many words of debug registers the kernel gives a thread ([`Spaces::set_debug`]): DR0 to
/// DR3 and DR7 on x86-64, and on ARM64 the value and control registers of sixteen breakpoints
/// and of sixteen watchpoints.
#[cfg(target_arch = "x86_64")]
pub const DEBUG_WORDS: usize = 5;
#[cfg(target_arch = "aarch64")]
pub const DEBUG_WORDS: usize = 64;

/// How many words of pointer authentication keys the kernel gives an ARM64 thread
/// ([`Spaces::set_keys`]): five keys of two words each.
pub const KEY_WORDS: usize = 10;

/// The operations on a word of a process ([`Spaces::user_word`]): the futex's own (`FUTEX_OP_*`),
/// and a compare and exchange.
pub const WORD_SET: u32 = 0;
pub const WORD_ADD: u32 = 1;
pub const WORD_OR: u32 = 2;
pub const WORD_ANDN: u32 = 3;
pub const WORD_XOR: u32 = 4;
pub const WORD_CMPXCHG: u32 = 16;
/// Reads the word as the process sees it, writing nothing: a check of what the process has
/// mapped against the kernel's page.
pub const WORD_LOAD: u32 = 17;

#[cfg(target_arch = "x86_64")]
pub const R15: usize = 0;
#[cfg(target_arch = "x86_64")]
pub const R14: usize = 1;
#[cfg(target_arch = "x86_64")]
pub const R13: usize = 2;
#[cfg(target_arch = "x86_64")]
pub const R12: usize = 3;
#[cfg(target_arch = "x86_64")]
pub const BP: usize = 4;
#[cfg(target_arch = "x86_64")]
pub const BX: usize = 5;
#[cfg(target_arch = "x86_64")]
pub const R11: usize = 6;
#[cfg(target_arch = "x86_64")]
pub const R10: usize = 7;
#[cfg(target_arch = "x86_64")]
pub const R9: usize = 8;
#[cfg(target_arch = "x86_64")]
pub const R8: usize = 9;
#[cfg(target_arch = "x86_64")]
pub const AX: usize = 10;
#[cfg(target_arch = "x86_64")]
pub const CX: usize = 11;
#[cfg(target_arch = "x86_64")]
pub const DX: usize = 12;
#[cfg(target_arch = "x86_64")]
pub const SI: usize = 13;
#[cfg(target_arch = "x86_64")]
pub const DI: usize = 14;
/// The number of the system call the thread left for.
#[cfg(target_arch = "x86_64")]
pub const ORIG_AX: usize = 15;
#[cfg(target_arch = "x86_64")]
pub const IP: usize = 16;
#[cfg(target_arch = "x86_64")]
pub const CS: usize = 17;
#[cfg(target_arch = "x86_64")]
pub const FLAGS: usize = 18;
#[cfg(target_arch = "x86_64")]
pub const SP: usize = 19;
#[cfg(target_arch = "x86_64")]
pub const SS: usize = 20;
#[cfg(target_arch = "x86_64")]
pub const FS_BASE: usize = 21;
#[cfg(target_arch = "x86_64")]
pub const GS_BASE: usize = 22;

/// Where a system call's six arguments are, in their order.
#[cfg(target_arch = "x86_64")]
pub const ARGUMENTS: [usize; 6] = [DI, SI, DX, R10, R8, R9];

/// The places of an ARM64 thread's registers: x0 to x30 at their own number, then these.
#[cfg(target_arch = "aarch64")]
pub const SP: usize = 31;
#[cfg(target_arch = "aarch64")]
pub const PC: usize = 32;
#[cfg(target_arch = "aarch64")]
pub const PSTATE: usize = 33;
/// The first argument of the system call the thread left for, which its result replaces in x0.
/// The kernel keeps it; the host never writes it.
#[cfg(target_arch = "aarch64")]
pub const ORIG_X0: usize = 34;
/// The number of that call, or -1. The kernel keeps it too.
#[cfg(target_arch = "aarch64")]
pub const SYSCALLNO: usize = 35;
#[cfg(target_arch = "aarch64")]
pub const TPIDR: usize = 36;
#[cfg(target_arch = "aarch64")]
pub const TPIDR2: usize = 37;
/// Where an ARM64 system call's number is: x8.
#[cfg(target_arch = "aarch64")]
pub const NUMBER: usize = 8;
/// Where an ARM64 system call's six arguments are, in their order: x0 to x5.
#[cfg(target_arch = "aarch64")]
pub const ARGUMENTS: [usize; 6] = [0, 1, 2, 3, 4, 5];

/// Why a thread left its code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// It made a system call.
    Syscall,
    /// It touched `address` in a way nothing attached there allows.
    Memory { address: u64, access: Access },
    /// As `Memory`, in a process that the host had no memory for: a page of its own that the
    /// kernel mapped is not attached for that. The kernel makes room, and maps it again.
    Refused { address: u64, access: Access },
    /// The processor raised the exception `vector`.
    #[cfg(target_arch = "x86_64")]
    Fault { vector: u64 },
    /// The processor raised the debug exception (vector 1), and said of it `status`, as the
    /// bits of DR6: which breakpoint it met, or that it ran one instruction.
    #[cfg(target_arch = "x86_64")]
    Debug { status: u64 },
    /// The processor raised an exception, and said of it `syndrome` (ESR) and the address it
    /// was about, `address` (FAR), 0 where the exception has none. Breakpoints, watchpoints and
    /// steps are such exceptions too, told apart by their syndrome.
    #[cfg(target_arch = "aarch64")]
    Fault { syndrome: u64, address: u64 },
    /// An interrupt waits for the kernel.
    Interrupt,
    /// The thread was let go: its code runs on the host with no processor of the kernel's, and
    /// so do the calls the host's kernel makes for it. The kernel's task waits until the thread
    /// asks for something ([`Spaces::wait`]) and runs it again then, which brings what it asked.
    Away,
    /// An interrupt waits for the kernel, and the thread runs on meanwhile ([`Spaces::run_near`]). It
    /// has had its answer: the kernel runs it again before anything else is asked of it.
    RunsOn,
    /// The host's kernel broke off the call `number`, which it carried out for the thread
    /// itself, when the kernel asked to have the thread. The call returned `result` (one of
    /// Linux's codes for a call to make again, negated), and the registers stand after its
    /// instruction with every argument of the call, for the kernel to keep the one whose register
    /// the result takes. Where that code is of a wait on a futex that goes on to its end, `until` is
    /// that moment in nanoseconds on the host's clock the call names, and 0 otherwise.
    Broken {
        number: u64,
        result: u64,
        until: u64,
    },
    /// The kernel's code that ran for the thread in its compartment left it in the middle of a call,
    /// with its registers where [`Spaces::enters`] said. The kernel goes on from there.
    Inside,
    /// The host cannot run the thread any more.
    Gone,
}

/// What a task of the kernel's waits for in a whole process ([`Spaces::wait_space`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// Each thread that [`Spaces::pass_narrow`] took out of its code for another one has left it.
    Out,
    /// So few of its threads that were told to end are still there that it may have a new one.
    Left,
}

/// What a socket is for that a guest process makes for the kernel ([`Spaces::make_socket`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SocketKind {
    /// For IPv6, and otherwise for IPv4.
    pub ipv6: bool,
    /// For UDP, and otherwise for TCP.
    pub datagrams: bool,
    /// A handle for echo requests of ICMP, and neither of the two.
    pub echoes: bool,
}

/// What [`Spaces::wait`] says of a thread that is away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    /// It asked for something, or is gone: the task runs it again now.
    Asked,
    /// The host keeps the task in mind from now on, and gives it once the thread asks.
    Kept,
    /// The host kept the task in mind already.
    Held,
}

/// A host that holds no guest processes. The kernel starts and runs its own threads; a
/// process it is asked for fails as out of memory.
pub struct NoSpaces;

/// The addresses of a process with 48 bits of addresses (four levels of page table on x86-64,
/// and on ARM64 with 4 KiB pages): what a host without compartments says it gives.
#[cfg(target_arch = "x86_64")]
pub const WHOLE: (u64, u64) = (0, 0x7fff_ffff_f000);
#[cfg(target_arch = "aarch64")]
pub const WHOLE: (u64, u64) = (0, 1 << 48);

impl Spaces for NoSpaces {
    fn begin(&self, _memory: &Arc<Pool>) {}

    fn branches(&self) -> u32 {
        0
    }

    /// No process of a host's runs, and none ends.
    fn on_gone(&self, _gone: Box<dyn Fn() + Send + Sync>) {}

    fn gone(&self, _spaces: &mut [u64]) -> usize {
        0
    }

    fn free_owners(&self, _at: u64, _len: u64) {}

    fn addresses(&self) -> (u64, u64) {
        WHOLE
    }

    fn open(&self, _queue_at: u64, _queue_pages: u64) -> Option<u64> {
        None
    }

    fn close(&self, _space: u64, _shared: bool) -> bool {
        true
    }

    fn map(&self, _space: u64, _guest: u64, _pages: u64, _at: u64, _access: Access) {}

    fn unmap(&self, _space: u64, _guest: u64, _pages: u64) {}

    fn read_only(&self, _space: u64, _guest: u64, _pages: u64) {}

    fn settle(&self, _space: u64) {}

    fn forget_file(&self, _file: u32) {}

    /// There is no process to give a priority.
    fn state(&self, _space: u64, _state: State) {}

    fn thread_open(&self, _space: u64) -> Option<u64> {
        None
    }

    fn thread_close(&self, _thread: u64) -> bool {
        true
    }

    /// No thread runs, and none is away.
    fn ran(&self, _thread: u64) -> [u64; 2] {
        [0; 2]
    }

    fn run(
        &self,
        _processor: usize,
        _thread: u64,
        _registers: &mut Registers,
        _set: bool,
        _waiting: &AtomicU64,
    ) -> Left {
        Left::Gone
    }

    fn interrupt(&self, _processor: usize) {}

    fn registers(&self, _thread: u64, _registers: &mut Registers) -> Told {
        Told::Nothing
    }

    fn extended(&self, _thread: u64, _at: u64, _capacity: u64) -> Option<(u64, u64)> {
        None
    }

    fn set_extended(&self, _thread: u64, _at: u64, _len: u64) -> bool {
        false
    }
}

/// One page of an address space: where in the kernel's physical memory it is, and what the
/// process may do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub at: u64,
    pub access: Access,
}

/// Address spaces kept as a record only: what the kernel said is where, with no process
/// behind it. It shows what a kernel asks of its host, and is what a host without
/// compartments has.
#[derive(Default)]
pub struct Recorded {
    spaces: Mutex<Record>,
    keeps_owners: bool,
    owners: OnceLock<(Arc<Pool>, Owners)>,
}

#[derive(Default)]
struct Record {
    made: u64,
    open: BTreeMap<u64, BTreeMap<u64, Page>>,
}

impl Recorded {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spaces of a host whose processes have pages in memory of their own, so that the kernel
    /// reads and writes the entries of who has a page ([`Spaces::owners`]).
    pub fn with_owners() -> Self {
        Self {
            keeps_owners: true,
            ..Self::default()
        }
    }

    /// How many spaces were ever opened.
    pub fn made(&self) -> u64 {
        self.record().made
    }

    /// The spaces that are open now.
    pub fn open_now(&self) -> Vec<u64> {
        self.record().open.keys().copied().collect()
    }

    /// The pages of `space` by their address, or `None` when no such space is open.
    pub fn pages(&self, space: u64) -> Option<Vec<(u64, Page)>> {
        let record = self.record();
        let pages = record.open.get(&space)?;
        Some(pages.iter().map(|(guest, page)| (*guest, *page)).collect())
    }

    fn record(&self) -> std::sync::MutexGuard<'_, Record> {
        self.spaces.lock().unwrap_or_else(|held| held.into_inner())
    }
}

const PAGE: u64 = dsx_memory::PAGE;

impl Spaces for Recorded {
    fn begin(&self, memory: &Arc<Pool>) {
        if self.keeps_owners {
            let _ = (self.owners).set((memory.clone(), Owners::beside(memory)));
        }
    }

    fn branches(&self) -> u32 {
        0
    }

    /// No process of a host's runs, and none ends.
    fn on_gone(&self, _gone: Box<dyn Fn() + Send + Sync>) {}

    fn gone(&self, _spaces: &mut [u64]) -> usize {
        0
    }

    fn owners(&self) -> Option<&Owners> {
        self.owners.get().map(|(_, owners)| owners)
    }

    fn free_owners(&self, at: u64, len: u64) {
        // As in the calls below, nobody else of this process looks at an entry meanwhile.
        let _record = self.record();
        if let Some((_, owners)) = self.owners.get() {
            // No process was given any of the table.
            owners.free_pieces(&owners.let_go(at, len));
        }
    }

    // With no process there is nowhere else for a page's bytes: it is new or here.
    fn bring(&self, at: u64, _thread: Option<u64>) {
        let _record = self.record();
        if let Some((memory, owners)) = self.owners.get() {
            if owners.of(at) == Owner::New {
                let zeros = [0; PAGE as usize];
                (memory
                    .commit(at, PAGE)
                    .and_then(|()| memory.write(at, &zeros)))
                .expect("the page is in the kernel's memory");
                owners.set(at, Owner::Kernel);
            }
        }
    }

    fn pieces_away(
        &self,
        pieces: &mut [[u64; 2]],
        close: &mut dyn FnMut(u64) -> Option<Vec<(u64, u64)>>,
    ) -> u64 {
        let _record = self.record();
        let Some((_, owners)) = self.owners.get() else {
            return 0;
        };
        let mut went = 0;
        for [at, away] in pieces {
            if owners.are_away(*at, *away) && close(*at).is_some() {
                *away = 0;
                went += 1;
            }
        }
        went
    }

    fn drop_pages(&self, at: u64, pages: u64) {
        let _record = self.record();
        if let Some((_, owners)) = self.owners.get() {
            for page in 0..pages {
                owners.set(at + page * PAGE, Owner::Kernel);
            }
        }
    }

    fn addresses(&self) -> (u64, u64) {
        WHOLE
    }

    fn open(&self, _queue_at: u64, _queue_pages: u64) -> Option<u64> {
        let mut record = self.record();
        record.made += 1;
        let space = record.made;
        record.open.insert(space, BTreeMap::new());
        Some(space)
    }

    fn close(&self, space: u64, _shared: bool) -> bool {
        self.record().open.remove(&space);
        true
    }

    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access) {
        if let Some(held) = self.record().open.get_mut(&space) {
            for page in 0..pages {
                held.insert(
                    guest + page * PAGE,
                    Page {
                        at: at + page * PAGE,
                        access,
                    },
                );
            }
        }
    }

    fn unmap(&self, space: u64, guest: u64, pages: u64) {
        if let Some(held) = self.record().open.get_mut(&space) {
            for page in 0..pages {
                held.remove(&(guest + page * PAGE));
            }
        }
    }

    fn read_only(&self, space: u64, guest: u64, pages: u64) {
        if let Some(held) = self.record().open.get_mut(&space) {
            for (_, page) in held.range_mut(guest..guest + pages * PAGE) {
                page.access = page.access.unwritten();
            }
        }
    }

    // A record runs no code.
    fn settle(&self, _space: u64) {}

    fn forget_file(&self, _file: u32) {}

    /// There is no process to give a priority.
    fn state(&self, _space: u64, _state: State) {}

    fn thread_open(&self, _space: u64) -> Option<u64> {
        None
    }

    fn thread_close(&self, _thread: u64) -> bool {
        true
    }

    /// No thread runs, and none is away.
    fn ran(&self, _thread: u64) -> [u64; 2] {
        [0; 2]
    }

    fn run(
        &self,
        _processor: usize,
        _thread: u64,
        _registers: &mut Registers,
        _set: bool,
        _waiting: &AtomicU64,
    ) -> Left {
        Left::Gone
    }

    fn interrupt(&self, _processor: usize) {}

    fn registers(&self, _thread: u64, _registers: &mut Registers) -> Told {
        Told::Nothing
    }

    fn extended(&self, _thread: u64, _at: u64, _capacity: u64) -> Option<(u64, u64)> {
        None
    }

    fn set_extended(&self, _thread: u64, _at: u64, _len: u64) -> bool {
        false
    }
}
