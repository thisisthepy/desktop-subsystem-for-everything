//! Whether what a guest process writes stays, after the kernel's process gave the memory of a page back.
//!
//! The kernel's process gives a page of its memory back with `DiscardVirtualMemory`, and a guest process whose
//! compartment has the page may keep it mapped. The page is used again then, and the code in the compartment
//! writes to it. If Windows does not hear of that write, it may take the page for one that nobody changed when
//! memory is short, and what was written is lost. This asks Windows, with the memory as a kernel has it
//! ([`Pool::for_kernel_with_window`]) in this process, the same pieces given to a second one, and there a partition
//! whose processor reads and writes the pages with no exit between.
//!
//!   lost try
//!   lost fill [<MiB to leave free>] [must]
//!
//! `try` goes through all cases once and fills nothing, which takes some seconds: whether this program itself works.
//! With memory to spare every page reads as written last, and it fails where one does not. `fill` fills the
//! computer's memory five times: this is for a disposable computer that nobody uses. With `must` a lost write makes
//! it fail, and so does a run in which no page left memory, which says nothing.
//!
//! What goes wrong with the program itself ends both processes, with the case, the last line that the second one was
//! told and what became of it.
//!
//! Each page has a value of its own, in its first, its middle and its last word, that says when it was written: before
//! the pages were put away the first time (`put away earlier`), before they were given back (`as given back`), and
//! after (`as written last`). Everything but the last is a lost write. A page that was dropped and reads as
//! zeros comes back quickly, so it does not count as one that had left memory: the case that gives nothing back
//! says how many do.

#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "../../memory/examples/common/leaves.rs"]
mod leaves;

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() {
    let mut words = std::env::args().skip(1);
    let word = words.next();
    match word.as_deref() {
        Some("guest") => guest::main(words.map(|it| it.parse().expect("a number")).collect()),
        Some("try") => kernel::tries(),
        Some("fill") => {
            let words: Vec<String> = words.collect();
            let leave = words.iter().find_map(|it| it.parse().ok()).unwrap_or(256);
            kernel::main(leave << 20, words.iter().any(|it| it == "must"));
        }
        _ => {
            println!("lost try");
            println!("for a computer that nobody uses, whose memory it fills: lost fill [<MiB to leave free>] [must]");
        }
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    println!("only Windows on x86-64 has a partition with processors for this code");
}

/// What both processes know.
#[cfg(all(windows, target_arch = "x86_64"))]
mod both {
    use dsx_memory::VIEW;

    /// Where byte 0 of the kernel's memory is in the partition.
    pub const MEMORY_AT: u64 = 0x1000_0000;
    /// The piece whose first two words the kernel's process and the partition's processor speak by: the first is 1
    /// once the processor wrote its pages, and the second is one of the next three.
    pub const CONTROL: u64 = 0;
    /// The processor waits.
    pub const WAIT: u32 = 0;
    /// It writes its pages for the last time.
    pub const WRITE: u32 = 1;
    /// It halts without that.
    pub const HALT: u32 = 2;
    /// Where the processor puts what it read, a word for each page.
    pub const RESULTS: u64 = VIEW;

    /// Where the processor begins: it writes its pages and waits, it waits, it writes them for the last time, it
    /// reads them.
    pub const FIRST: u64 = 0;
    pub const WAITING: u64 = 0x2B;
    pub const LAST: u64 = 0x39;
    pub const READS: u64 = 0x5E;

    /// What a line of the guest's process begins with that answers what it was told, and one that says why the
    /// processor left the partition. The processor runs while the process does other things.
    pub const DID: &str = "did: ";
    pub const RAN: &str = "ran: ";
}

/// The process that has the partition. It does what it is told line by line, and says of each what became of it. The
/// processor runs on a thread of its own, so the process does the rest meanwhile, as pieces come and go while a
/// guest's code runs. It ends with its input, whatever the processor does.
#[cfg(all(windows, target_arch = "x86_64"))]
mod guest {
    use super::both::*;
    use dsx_memory::{Pool, PAGE, VIEW};
    use std::collections::BTreeSet;
    use std::io::BufRead;
    use std::ptr::null;
    use std::sync::mpsc::{channel, Sender};
    use windows_sys::Win32::System::Hypervisor::*;
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE,
    };

    const CODE_AT: u64 = 0x1000;

    /// For a 32-bit processor. esi and ecx are where its pages begin and end, edi the control words, eax the value of
    /// its first page the first time and ebx the last, each page's being one more than the one before. With edx it
    /// writes the pages again and again until it is told to go on.
    #[rustfmt::skip]
    const CODE: [u8; 0x73] = [
        // first: ebp = esi; esp = eax
        0x89, 0xF5, 0x89, 0xC4,
        // 4: [ebp] = [ebp + 0x800] = [ebp + 0xffc] = esp; [ebp + 0x400] += 0; esp += 1; ebp += 0x1000
        0x89, 0x65, 0x00, 0x89, 0xA5, 0x00, 0x08, 0x00, 0x00, 0x89, 0xA5, 0xFC, 0x0F, 0x00, 0x00,
        0x83, 0x85, 0x00, 0x04, 0x00, 0x00, 0x00, 0x44, 0x81, 0xC5, 0x00, 0x10, 0x00, 0x00,
        // if ebp != ecx goto 4; [edi] = 1
        0x39, 0xCD, 0x75, 0xDF, 0xC7, 0x07, 0x01, 0x00, 0x00, 0x00,
        // waiting: pause; if [edi + 4] != 0 goto last; if edx == 0 goto waiting; goto first
        0xF3, 0x90, 0x83, 0x7F, 0x04, 0x00, 0x75, 0x06, 0x85, 0xD2, 0x74, 0xF4, 0xEB, 0xC7,
        // last: if [edi + 4] == 2 goto halt; ebp = esi; esp = ebx
        0x83, 0x7F, 0x04, 0x02, 0x74, 0x1E, 0x89, 0xF5, 0x89, 0xDC,
        // 0x43: [ebp] = [ebp + 0x800] = [ebp + 0xffc] = esp; esp += 1; ebp += 0x1000; if ebp != ecx goto 0x43
        0x89, 0x65, 0x00, 0x89, 0xA5, 0x00, 0x08, 0x00, 0x00, 0x89, 0xA5, 0xFC, 0x0F, 0x00, 0x00,
        0x44, 0x81, 0xC5, 0x00, 0x10, 0x00, 0x00, 0x39, 0xCD, 0x75, 0xE6,
        // halt: hlt
        0xF4,
        // reads: ebp = esi
        0x89, 0xF5,
        // 0x60: [edi] = [ebp]; edi += 4; ebp += 0x1000; if ebp != ecx goto 0x60; hlt
        0x8B, 0x45, 0x00, 0x89, 0x07, 0x83, 0xC7, 0x04, 0x81, 0xC5, 0x00, 0x10, 0x00, 0x00,
        0x39, 0xCD, 0x75, 0xEE, 0xF4,
    ];

    const ALL: WHV_MAP_GPA_RANGE_FLAGS =
        WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagWrite | WHvMapGpaRangeFlagExecute;

    fn check(what: &str, result: i32) {
        assert!(result >= 0, "{what}: {result:#x}");
    }

    /// What the processor is to do: where it begins, and the numbers [`run`] takes.
    type Runs = (u64, [u64; 5]);

    struct Partition {
        made: WHV_PARTITION_HANDLE,
        /// The host took the addresses of all that the kernel has at once.
        whole: bool,
        processor: Sender<Runs>,
    }

    impl Partition {
        fn new(pool: &Pool, given: &BTreeSet<u64>) -> Self {
            let (made, whole) = partition(pool);
            let (processor, runs) = channel::<Runs>();
            std::thread::spawn(move || {
                for (ip, numbers) in runs {
                    println!("{RAN}{}", run(made, ip, numbers));
                }
            });
            let partition = Self {
                made,
                whole,
                processor,
            };
            given.iter().for_each(|&at| partition.given(pool, at));
            partition
        }

        /// Attaches a piece that the process was given, where the addresses are not attached already.
        fn given(&self, pool: &Pool, at: u64) {
            if !self.whole {
                let piece = pool.address(at).cast();
                // SAFETY: the piece is there until it is taken, and is detached before.
                let done = unsafe { WHvMapGpaRange(self.made, piece, MEMORY_AT + at, VIEW, ALL) };
                check("attach a piece", done);
            }
        }

        fn taken(&self, at: u64) {
            if !self.whole {
                // SAFETY: only the partition loses the piece.
                let done = unsafe { WHvUnmapGpaRange(self.made, MEMORY_AT + at, VIEW) };
                check("detach a piece", done);
            }
        }
    }

    /// The partition, with the addresses of all that the kernel has attached at once, as a compartment has the
    /// kernel's memory: pieces come and go under them. Or says that the host did not take them so.
    fn partition(pool: &Pool) -> (WHV_PARTITION_HANDLE, bool) {
        // SAFETY: each call has what it is documented to take. The pool and the code stay until the process ends.
        unsafe {
            let mut made = 0;
            check("create", WHvCreatePartition(&mut made));
            let count = 1u32;
            check(
                "count",
                WHvSetPartitionProperty(
                    made,
                    WHvPartitionPropertyCodeProcessorCount,
                    (&raw const count).cast(),
                    4,
                ),
            );
            check("setup", WHvSetupPartition(made));
            let code = VirtualAlloc(
                null(),
                PAGE as usize,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!code.is_null(), "{}", std::io::Error::last_os_error());
            std::ptr::copy_nonoverlapping(CODE.as_ptr(), code.cast(), CODE.len());
            check("code", WHvMapGpaRange(made, code, CODE_AT, PAGE, ALL));
            let base = pool.address(0).cast();
            let done = WHvMapGpaRange(made, base, MEMORY_AT, pool.inside_len(), ALL);
            if done < 0 {
                eprintln!("the host refused the addresses of all pieces at once ({done:#x}): each is attached by itself");
            }
            check("processor", WHvCreateVirtualProcessor(made, 0, 0));
            (made, done >= 0)
        }
    }

    /// Runs the code from `ip` until it halts, and says so, or why it left.
    fn run(
        partition: WHV_PARTITION_HANDLE,
        ip: u64,
        [at, len, first, last, busy]: [u64; 5],
    ) -> String {
        #[repr(align(16))]
        struct Values([WHV_REGISTER_VALUE; 12]);
        let segment = |attributes: u16| {
            let mut value = WHV_REGISTER_VALUE::default();
            value.Segment.Limit = u32::MAX;
            value.Segment.Anonymous.Attributes = attributes;
            value
        };
        let word = |word: u64| WHV_REGISTER_VALUE { Reg64: word };
        let speaks = if ip == READS { RESULTS } else { CONTROL };
        let names = [
            WHvX64RegisterCs,
            WHvX64RegisterDs,
            WHvX64RegisterSs,
            WHvX64RegisterCr0,
            WHvX64RegisterRip,
            WHvX64RegisterRflags,
            WHvX64RegisterRsi,
            WHvX64RegisterRcx,
            WHvX64RegisterRdi,
            WHvX64RegisterRax,
            WHvX64RegisterRbx,
            WHvX64RegisterRdx,
        ];
        let values = Values([
            // Code and data of all 4 GiB, for a processor in protected mode without page tables.
            segment(0xC09B),
            segment(0xC093),
            segment(0xC093),
            word(0x11),
            word(CODE_AT + ip),
            word(2),
            word(MEMORY_AT + at),
            word(MEMORY_AT + at + len),
            word(MEMORY_AT + speaks),
            word(first),
            word(last),
            word(busy),
        ]);
        // SAFETY: as in `partition`, and the processor runs nowhere else.
        let exit = unsafe {
            let count = names.len() as u32;
            check(
                "set",
                WHvSetVirtualProcessorRegisters(
                    partition,
                    0,
                    names.as_ptr(),
                    count,
                    values.0.as_ptr(),
                ),
            );
            let mut exit = WHV_RUN_VP_EXIT_CONTEXT::default();
            let len = size_of_val(&exit) as u32;
            check(
                "run",
                WHvRunVirtualProcessor(partition, 0, (&raw mut exit).cast(), len),
            );
            exit
        };
        let rip = exit.VpContext.Rip;
        match exit.ExitReason {
            reason if reason == WHvRunVpExitReasonX64Halt => "halted".into(),
            reason if reason == WHvRunVpExitReasonMemoryAccess => {
                // SAFETY: what the structure holds for this reason.
                let at = unsafe { exit.Anonymous.MemoryAccess.Gpa };
                format!("left at {rip:#x} for the memory at {at:#x}")
            }
            reason => format!("left at {rip:#x} for reason {reason:#x}"),
        }
    }

    /// Has the hypervisor take up the pages for writing, as a compartment does with pages that are in memory.
    fn takes_up(partition: WHV_PARTITION_HANDLE, at: u64, len: u64) -> String {
        const AVOID_HARD_FAULTS: u32 = 1 << 1;
        let range = WHV_MEMORY_RANGE_ENTRY {
            GuestAddress: MEMORY_AT + at,
            SizeInBytes: len,
        };
        let how = WHV_ADVISE_GPA_RANGE_POPULATE {
            Flags: WHV_ADVISE_GPA_RANGE_POPULATE_FLAGS {
                AsUINT32: AVOID_HARD_FAULTS,
            },
            AccessType: WHvMemoryAccessWrite,
        };
        // SAFETY: both live across the call.
        let done = unsafe {
            WHvAdviseGpaRange(
                partition,
                &range,
                1,
                WHvAdviseGpaRangeCodePopulate,
                (&raw const how).cast(),
                size_of_val(&how) as u32,
            )
        };
        format!("taken up: {done:#x}")
    }

    pub fn main(lens: Vec<u64>) {
        let [len, all] = lens[..] else {
            panic!("how long the pool is, and all that is behind it")
        };
        // Also a thread that is not the first ends the process, and with it what the other one waits for.
        let says = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |why| {
            says(why);
            std::process::exit(101);
        }));
        let pool = Pool::open_with_window(len, all).expect("addresses for the pool");
        let mut made: Option<Partition> = None;
        let mut given = BTreeSet::new();
        println!("{DID}{}", pool.address(0) as u64);
        for line in std::io::stdin().lock().lines() {
            let line = line.expect("a line");
            let mut words = line.split(' ');
            let what = words.next().unwrap_or_default();
            let numbers: Vec<u64> = words.map(|it| it.parse().expect("a number")).collect();
            let said = match (what, &numbers[..]) {
                ("give", &[at, handle]) => {
                    // SAFETY: the handle was made for this view alone.
                    match unsafe { pool.give(at, handle as usize) } {
                        Ok(()) => {
                            given.insert(at);
                            if let Some(made) = &made {
                                made.given(&pool, at);
                            }
                            "given".into()
                        }
                        Err(why) => why.to_string(),
                    }
                }
                ("take", &[at]) => {
                    given.remove(&at);
                    if let Some(made) = &made {
                        made.taken(at);
                    }
                    pool.take(at)
                        .map_or_else(|why| why.to_string(), |()| "taken".into())
                }
                ("up", &[at, len]) => {
                    let made = made.get_or_insert_with(|| Partition::new(&pool, &given));
                    takes_up(made.made, at, len)
                }
                ("run", &[ip, at, len, first, last, busy]) => {
                    let made = made.get_or_insert_with(|| Partition::new(&pool, &given));
                    let runs = (ip, [at, len, first, last, busy]);
                    made.processor.send(runs).expect("the processor's thread");
                    // The thread answers.
                    continue;
                }
                ("write", &[at, len, value]) => {
                    debug_assert!(at % VIEW == 0);
                    for page in 0..len / PAGE {
                        // SAFETY: the process was given the pieces.
                        unsafe {
                            super::write(pool.address(at + page * PAGE), value as u32 + page as u32)
                        };
                    }
                    "written".into()
                }
                _ => panic!("{line}"),
            };
            println!("{DID}{said}");
        }
        // The one that told it things is gone. The processor may still run.
        std::process::exit(0);
    }
}

/// Writes `value` where the processor's code does in a page.
///
/// # Safety
/// The page is there, and nobody else writes to it.
#[cfg(all(windows, target_arch = "x86_64"))]
unsafe fn write(page: *mut u8, value: u32) {
    for at in [0, 0x800, 0xFFC] {
        // SAFETY: inside the page.
        unsafe { page.add(at).cast::<u32>().write_volatile(value) };
    }
}

/// The process that has the kernel's memory.
#[cfg(all(windows, target_arch = "x86_64"))]
mod kernel {
    use super::both::*;
    use super::leaves::{fill, in_memory, touches};
    use dsx_memory::{Pool, Window, PAGE, VIEW};
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
    use windows_sys::Win32::System::Memory::{
        DiscardVirtualMemory, SetProcessWorkingSetSizeEx, VirtualAlloc, VirtualUnlockEx,
        MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
    };

    /// Pages of each case.
    const PAGES: u64 = 2048;
    const LEN: u64 = PAGES * PAGE;
    /// The cases begin behind the control words and the results.
    const CASES_AT: u64 = 2 * VIEW;
    /// One page of so many is read at once after the last write.
    const LOOKED_AT: u64 = 8;

    /// How long the guest's process and its processor may take for one thing.
    const LIMIT: Duration = Duration::from_secs(60);

    /// What is being done, the last line that the guest's process was told, and the handle of that process: what is
    /// said when something goes wrong.
    static NOW: Mutex<String> = Mutex::new(String::new());
    static TOLD: Mutex<String> = Mutex::new(String::new());
    static GUEST: AtomicUsize = AtomicUsize::new(0);

    fn set(what: &Mutex<String>, to: String) {
        *what.lock().unwrap_or_else(|held| held.into_inner()) = to;
    }

    /// Has a panic say where it was and what became of the guest's process, and end both processes.
    fn ends_both() {
        let says = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |why| {
            says(why);
            let text = |of: &Mutex<String>| of.try_lock().map(|it| it.clone()).unwrap_or_default();
            eprintln!("it was at: {}", text(&NOW));
            eprintln!("the guest's process was told last: {}", text(&TOLD));
            let guest = GUEST.load(Ordering::Relaxed) as HANDLE;
            if !guest.is_null() {
                // SAFETY: the handle of a process this one started, open until the number above is 0 again.
                unsafe {
                    // One that is ending has closed its output a little before.
                    if WaitForSingleObject(guest, 2000) == 0 {
                        let mut code = 0;
                        GetExitCodeProcess(guest, &mut code);
                        eprintln!("the guest's process ended with {code:#x}");
                    } else {
                        eprintln!("the guest's process is still there, and is ended now");
                        TerminateProcess(guest, 1);
                    }
                }
            }
            std::process::exit(101);
        }));
    }

    /// Whose the pages are, and how their memory goes back.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Goes {
        /// Pages of the pool, which stay.
        Not,
        /// Pages of the pool, one at a time out of pieces that stay ([`Pool::give_back`]).
        Page,
        /// Whole pieces of the pool, which come again.
        Piece,
        /// Pages of the kernel's records, one at a time under a lock of the kernel's ([`Window::empty`]).
        Records,
        /// The same as the other processes let go of the piece after it ([`Window::give_back`]).
        RecordsLetGo,
        /// Memory of the kernel's process alone, as a stack of a thread of the host's.
        Private,
    }

    impl Goes {
        fn is_records(self) -> bool {
            matches!(self, Goes::Records | Goes::RecordsLetGo)
        }
    }

    /// Who writes the pages, before they go and after.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum By {
        /// The partition's processor.
        Guest,
        /// The kernel's process.
        Kernel,
        /// Both, first the kernel's process.
        Both,
        /// The guest's process, by its own view and not in the partition.
        Process,
    }

    /// What else there is to it.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum With {
        /// The processor runs all the while, and touches nothing.
        Nothing,
        /// It writes to the pages all the while.
        Busy,
        /// It left the partition before the pages go, and comes back after.
        Halted,
        /// The hypervisor took the pages up, once the kernel's process wrote them and before the processor did.
        TakenUp,
        /// The guest's process let go of the pieces before the pages go, and has them again after.
        TakenAway,
        /// The kernel's process takes the pages out of the guest's working set once they went.
        Rested,
    }

    type Case = (&'static str, Goes, By, By, With);

    const CASES: [Case; 16] = {
        use {By::*, Goes::*, With::*};
        [
            ("control: nothing goes", Not, Guest, Guest, Nothing),
            (
                "control: the piece was let go of before",
                Page,
                Guest,
                Guest,
                TakenAway,
            ),
            ("a page, the guest writes", Page, Guest, Guest, Nothing),
            (
                "a page, while the guest writes to it",
                Page,
                Guest,
                Guest,
                Busy,
            ),
            (
                "a page, the guest left and came back",
                Page,
                Guest,
                Guest,
                Halted,
            ),
            ("a page that was taken up", Page, Both, Guest, TakenUp),
            (
                "a page, both wrote it, the guest writes",
                Page,
                Both,
                Guest,
                Nothing,
            ),
            (
                "a page, only the kernel wrote it, the guest writes",
                Page,
                Kernel,
                Guest,
                Nothing,
            ),
            ("a page, the kernel writes", Page, Guest, Kernel, Nothing),
            (
                "a page, the guest's process writes",
                Page,
                Guest,
                Process,
                Nothing,
            ),
            (
                "a page, taken out of the guest after it went",
                Page,
                Guest,
                Guest,
                Rested,
            ),
            (
                "a piece, the guest writes to the next one",
                Piece,
                Guest,
                Guest,
                Nothing,
            ),
            (
                "records under a lock, the guest writes",
                Records,
                Guest,
                Guest,
                Nothing,
            ),
            (
                "records under a lock, the kernel writes",
                Records,
                Guest,
                Kernel,
                Nothing,
            ),
            (
                "records, let go of after it",
                RecordsLetGo,
                Guest,
                Guest,
                Nothing,
            ),
            (
                "memory of the kernel's process alone",
                Private,
                Kernel,
                Kernel,
                Nothing,
            ),
        ]
    };

    struct Guest {
        child: Child,
        to: ChildStdin,
        /// Its answers to what it was told.
        did: Receiver<String>,
        /// Why its processor left, each time it did.
        ran: Receiver<String>,
        /// One of those that came before it was asked for.
        early: Option<String>,
        /// Where the pool begins in it.
        base: u64,
    }

    impl Guest {
        fn start(pool: &Pool) -> Self {
            let mut child = Command::new(std::env::current_exe().expect("this program"))
                .args(["guest", &pool.len().to_string()])
                .arg(pool.inside_len().to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("a second process");
            let to = child.stdin.take().expect("it is piped");
            GUEST.store(child.as_raw_handle() as usize, Ordering::Relaxed);
            let from = BufReader::new(child.stdout.take().expect("it is piped"));
            let ((does, did), (runs, ran)) = (channel(), channel());
            // It ends with the other process's output, and nobody hears any more then.
            std::thread::spawn(move || {
                for line in from.lines().map_while(Result::ok) {
                    let _ = match (line.strip_prefix(DID), line.strip_prefix(RAN)) {
                        (Some(said), _) => does.send(said.to_string()),
                        (_, Some(said)) => runs.send(said.to_string()),
                        _ => does.send(line),
                    };
                }
            });
            let mut guest = Self {
                child,
                to,
                did,
                ran,
                early: None,
                base: 0,
            };
            guest.base = guest.hears().parse().expect("where its pool begins");
            guest
        }

        fn tell(&mut self, line: &str) {
            set(&TOLD, line.into());
            writeln!(self.to, "{line}").expect("the guest's process is there");
        }

        fn heard(from: &Receiver<String>, what: &str) -> String {
            match from.recv_timeout(LIMIT) {
                Ok(said) => said,
                Err(RecvTimeoutError::Timeout) => panic!("{what} did not come in {LIMIT:?}"),
                Err(RecvTimeoutError::Disconnected) => panic!("the guest's process ended"),
            }
        }

        /// The answer to what it was told.
        fn hears(&self) -> String {
            Self::heard(&self.did, "an answer of the guest's process")
        }

        /// Waits until its processor leaves the partition, which it does only to halt.
        fn has_halted(&mut self) {
            let said = (self.early.take())
                .unwrap_or_else(|| Self::heard(&self.ran, "the end of the processor's run"));
            assert_eq!(said, "halted", "what the processor did");
        }

        fn ask(&mut self, line: &str, right: &str) {
            self.tell(line);
            let said = self.hears();
            assert!(said.starts_with(right), "{line}: {said}");
        }

        fn handle(&self) -> HANDLE {
            self.child.as_raw_handle() as HANDLE
        }

        /// Gives it each piece of the `len` bytes from `at`.
        fn give(&mut self, pool: &Pool, at: u64, len: u64) {
            for at in (at..at + len).step_by(VIEW as usize) {
                let (piece, _) = pool.piece(at).expect("there is a piece");
                let mut its: HANDLE = std::ptr::null_mut();
                // SAFETY: a handle of the other process's to a section of this one's.
                let done = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        piece as HANDLE,
                        self.handle(),
                        &mut its,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
                self.ask(&format!("give {at} {}", its as usize), "given");
            }
        }

        fn take(&mut self, at: u64, len: u64) {
            for at in (at..at + len).step_by(VIEW as usize) {
                self.ask(&format!("take {at}"), "taken");
            }
        }
    }

    impl Drop for Guest {
        fn drop(&mut self) {
            GUEST.store(0, Ordering::Relaxed);
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// One time through all cases, with memory of its own.
    struct Round {
        pool: Pool,
        window: Window,
        private: *mut u8,
        guest: Guest,
    }

    /// What was in a page: as many as were as written last, zeros, as given back, put away earlier, anything else.
    type Found = [usize; 5];

    /// The values of the first page of case `number`, by when it is written: 1, 2 and 3.
    fn value(when: u32, number: usize) -> u32 {
        when << 28 | (number as u32) << 16
    }

    fn sort(found: &mut Found, number: usize, page: u64, words: &[u32]) {
        let is = |value: u32| words.iter().all(|&word| word == value);
        let of = |when| value(when, number) + page as u32;
        found[if is(of(3)) {
            0
        } else if is(0) {
            1
        } else if is(of(2)) {
            2
        } else if is(of(1)) {
            3
        } else {
            4
        }] += 1;
    }

    impl Round {
        fn new() -> Self {
            let all = CASES.len() as u64 * LEN;
            let (pool, window) =
                Pool::for_kernel_with_window(CASES_AT + all, VIEW, all, 0, 4 << 20)
                    .expect("a kernel's memory");
            window.own(0, all).expect("the window's own memory");
            pool.commit(0, CASES_AT).expect("the control words");
            let mut guest = Guest::start(&pool);
            guest.give(&pool, 0, CASES_AT);
            // SAFETY: new memory of this process's own, which stays.
            let private = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    LEN as usize,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            assert!(!private.is_null(), "{}", std::io::Error::last_os_error());
            let mut round = Self {
                pool,
                window,
                private: private.cast(),
                guest,
            };
            for (number, case) in CASES.iter().enumerate() {
                let from = number as u64 * LEN;
                match case.1 {
                    Goes::Private => continue,
                    goes if goes.is_records() => round.window.commit(from, LEN),
                    _ => round.pool.commit(CASES_AT + from, LEN),
                }
                .expect("the pages of a case");
                let at = round.at(number);
                round.guest.give(&round.pool, at, LEN);
            }
            round
        }

        /// Where the pages of a case begin, counted from the pool's first.
        fn at(&self, number: usize) -> u64 {
            let from = number as u64 * LEN;
            match CASES[number].1.is_records() {
                true => self.pool.len() + self.pool.room() + from,
                false => CASES_AT + from,
            }
        }

        fn view(&self, number: usize) -> *mut u8 {
            match CASES[number].1 {
                Goes::Private => self.private,
                _ => self.pool.address(self.at(number)),
            }
        }

        fn write(&self, number: usize, when: u32) {
            for page in 0..PAGES {
                // SAFETY: a page of the case, which nobody else writes to now.
                unsafe {
                    let at = self.view(number).add((page * PAGE) as usize);
                    super::write(at, value(when, number) + page as u32);
                }
            }
        }

        fn control(&self, word: usize) -> *mut u32 {
            // SAFETY: the first words of the pool, which are there.
            unsafe { self.pool.address(CONTROL).cast::<u32>().add(word) }
        }

        fn release(&self, how: u32) {
            // SAFETY: as above. The processor reads the word.
            unsafe { self.control(1).write_volatile(how) };
        }

        /// Has the processor begin at `ip` with the pages of the case.
        fn begins(&mut self, number: usize, ip: u64, when: u32, busy: bool) {
            // SAFETY: as above.
            unsafe { self.control(0).write_volatile(0) };
            let (at, first, last) = (self.at(number), value(when, number), value(3, number));
            (self.guest).tell(&format!(
                "run {ip} {at} {LEN} {first} {last} {}",
                u8::from(busy)
            ));
        }

        fn has_written(&mut self) {
            let since = Instant::now();
            // SAFETY: as above.
            let written = |round: &Self| unsafe { round.control(0).read_volatile() } != 0;
            while !written(self) {
                match self.guest.ran.try_recv() {
                    Ok(said) => {
                        assert!(written(self), "the processor {said} before it had written");
                        self.guest.early = Some(said);
                    }
                    Err(TryRecvError::Disconnected) => panic!("the guest's process ended"),
                    Err(TryRecvError::Empty) => {}
                }
                assert!(
                    since.elapsed() < LIMIT,
                    "the processor did not get through its pages"
                );
                std::thread::yield_now();
            }
        }

        /// Writes the pages of the case, as the ones whose memory is put away before anything else.
        fn stores(&mut self, number: usize) {
            let (_, _, before, _, _) = CASES[number];
            if before != By::Guest {
                self.write(number, 1);
            }
            if before != By::Kernel {
                self.release(HALT);
                self.begins(number, FIRST, 1, false);
                self.guest.has_halted();
            }
        }

        fn gives_back(&self, number: usize) {
            let (at, goes) = (self.at(number), CASES[number].1);
            let step = if goes == Goes::Piece { VIEW } else { PAGE };
            for from in (0..LEN).step_by(step as usize) {
                let own = number as u64 * LEN + from;
                match goes {
                    Goes::Not => return,
                    Goes::Page | Goes::Piece => {
                        let gone = self.pool.give_back(at + from, step).expect("it goes");
                        assert_eq!(gone.len(), usize::from(goes == Goes::Piece));
                    }
                    Goes::Records => self.window.empty(own, step).expect("it goes"),
                    Goes::RecordsLetGo => {
                        let gone = self.window.give_back(&self.pool, own, step);
                        assert_eq!(gone.expect("it goes").len(), 1);
                    }
                    Goes::Private => {
                        // SAFETY: a page of this process's own, whose contents nobody needs.
                        let error = unsafe {
                            DiscardVirtualMemory(
                                self.private.add(from as usize).cast(),
                                step as usize,
                            )
                        };
                        assert_eq!(error, 0);
                    }
                }
            }
        }

        /// The pages of the case are written, go, and are written again. Says how many of those that are looked at
        /// at once are not as written. With `looks` this process reads them before they go too, which it otherwise
        /// leaves alone: they are as written then, or this program does not work.
        fn goes(&mut self, number: usize, looks: bool) -> usize {
            let (_, goes, before, after, with) = CASES[number];
            let at = self.at(number);
            let runs = before != By::Kernel || after != By::Kernel;
            let step = |what: &str| set(&NOW, format!("{}: {what}", CASES[number].0));
            step("written before its memory goes");
            if before != By::Guest {
                self.write(number, 2);
            }
            if with == With::TakenUp {
                // The pages are in memory now. Where the host has no such call the processor's touch does it.
                self.guest.tell(&format!("up {at} {LEN}"));
                println!("{}: {}", CASES[number].0, self.guest.hears());
            }
            if runs {
                self.release(if with == With::Halted { HALT } else { WAIT });
                match before {
                    By::Kernel => self.begins(number, WAITING, 2, false),
                    _ => {
                        self.begins(number, FIRST, 2, with == With::Busy);
                        self.has_written();
                    }
                }
                if with == With::Halted {
                    self.guest.has_halted();
                }
            }
            if looks {
                let found = self.finds(number, 1);
                assert_eq!(found[2], PAGES as usize, "pages as given back: {found:?}");
            }
            step("its memory goes");
            if with == With::TakenAway {
                self.guest.take(at, LEN);
            }
            self.gives_back(number);
            match (goes, with) {
                (Goes::Piece, _) => {
                    self.pool.commit(at, LEN).expect("the next pieces");
                    self.guest.take(at, LEN);
                    self.guest.give(&self.pool, at, LEN);
                }
                (Goes::RecordsLetGo, _) => {
                    self.guest.take(at, LEN);
                    self.guest.give(&self.pool, at, LEN);
                }
                (_, With::TakenAway) => self.guest.give(&self.pool, at, LEN),
                (_, With::Rested) => {
                    for from in (0..LEN).step_by(VIEW as usize) {
                        let there = self.guest.base + at + from;
                        // SAFETY: the call changes only which pages the other process holds.
                        unsafe {
                            VirtualUnlockEx(self.guest.handle(), there as *const _, VIEW as usize)
                        };
                    }
                }
                _ => {}
            }
            step("written for the last time");
            match after {
                By::Guest if with == With::Halted => {
                    self.release(WRITE);
                    self.begins(number, LAST, 2, false);
                    self.guest.has_halted();
                }
                By::Guest => {
                    self.release(WRITE);
                    self.guest.has_halted();
                }
                By::Process => {
                    self.release(HALT);
                    self.guest.has_halted();
                    (self.guest).ask(&format!("write {at} {LEN} {}", value(3, number)), "written");
                }
                By::Kernel | By::Both => {
                    self.write(number, 3);
                    if runs {
                        self.release(HALT);
                        self.guest.has_halted();
                    }
                }
            }
            (PAGES / LOOKED_AT) as usize - self.finds(number, LOOKED_AT)[0]
        }

        /// What this process finds in one of so many pages of the case.
        fn finds(&self, number: usize, one_of: u64) -> Found {
            let mut found = Found::default();
            for page in (0..PAGES).step_by(one_of as usize) {
                sort(&mut found, number, page, &self.words(number, page));
            }
            found
        }

        fn words(&self, number: usize, page: u64) -> [u32; 3] {
            [0, 0x800, 0xFFC].map(|at| {
                // SAFETY: a page of the case.
                unsafe {
                    let page = self.view(number).add((page * PAGE) as usize);
                    page.add(at).cast::<u32>().read_volatile()
                }
            })
        }

        /// What the processor finds in the pages of the case.
        fn guest_finds(&mut self, number: usize) -> Found {
            set(
                &NOW,
                format!("{}: the guest's code reads it", CASES[number].0),
            );
            self.begins(number, READS, 0, false);
            self.guest.has_halted();
            let mut found = Found::default();
            for page in 0..PAGES {
                // SAFETY: the processor wrote a word for each page there, and halted.
                let word = unsafe {
                    let results = self.pool.address(RESULTS).cast::<u32>();
                    results.add(page as usize).read_volatile()
                };
                sort(&mut found, number, page, &[word]);
            }
            found
        }

        /// The pages of both processes leave their working sets, if `asked`, and other memory takes their place.
        fn leaves(&self, leave: u64, asked: bool) {
            for process in [self.guest.handle(), unsafe { GetCurrentProcess() }] {
                if asked {
                    // SAFETY: only the working set is emptied.
                    unsafe { SetProcessWorkingSetSizeEx(process, usize::MAX, usize::MAX, 0) };
                }
            }
            fill(leave);
        }

        /// How many of the pages of the case Windows has in this process's working set, and in each of the four
        /// places that two bits of its answer tell apart for the others. What those bits say is not documented.
        fn places(&self, number: usize) -> [usize; 5] {
            let mut pages: Vec<_> = (0..PAGES)
                .map(|page| PSAPI_WORKING_SET_EX_INFORMATION {
                    VirtualAddress: self
                        .view(number)
                        .wrapping_add((page * PAGE) as usize)
                        .cast(),
                    ..Default::default()
                })
                .collect();
            // SAFETY: room of the size that is said.
            let told = unsafe {
                K32QueryWorkingSetEx(
                    GetCurrentProcess(),
                    pages.as_mut_ptr().cast(),
                    size_of_val(&pages[..]) as u32,
                )
            };
            assert_ne!(told, 0, "{}", std::io::Error::last_os_error());
            let mut places = [0; 5];
            for page in pages {
                // SAFETY: both views of the union are the same word.
                let flags = unsafe { page.VirtualAttributes.Flags };
                places[match flags & 1 {
                    1 => 0,
                    _ => 1 + (flags >> 22 & 3),
                }] += 1;
            }
            places
        }
    }

    fn said([last, zeros, back, earlier, else_]: Found) -> String {
        format!("{last} as written last, {zeros} zeros, {back} as given back, {earlier} put away earlier, {else_} something else")
    }

    /// Says which case begins, so that the last one said is the one something went wrong in.
    fn begins(what: &str, number: usize) {
        println!(
            "{what} {} of {}: {}",
            number + 1,
            CASES.len(),
            CASES[number].0
        );
        set(&NOW, format!("{what} {}", CASES[number].0));
        let _ = std::io::stdout().flush();
    }

    /// With `stores` each page is in the paging file already as it is written and goes. With `asked` the processes'
    /// working sets are emptied, and otherwise Windows takes from them what it wants.
    fn round(leave: u64, stores: bool, asked: bool) -> (usize, usize) {
        println!(
            "== the pages were {}put away before; {}",
            if stores { "" } else { "not " },
            if asked {
                "both processes let go of them"
            } else {
                "Windows takes them by itself"
            }
        );
        let mut round = Round::new();
        if stores {
            for number in 0..CASES.len() {
                begins("puts away", number);
                round.stores(number);
            }
            set(&NOW, "other memory takes the place of the pages".into());
            round.leaves(leave, true);
        }
        let mut at_once = Vec::new();
        for number in 0..CASES.len() {
            begins("does", number);
            at_once.push(round.goes(number, false));
        }
        set(&NOW, "other memory takes the place of the pages".into());
        // SAFETY: only the working set is emptied.
        unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0) };
        let most = in_memory(round.view(0), PAGES as usize);
        round.leaves(leave, asked);
        let (mut lost, mut left) = (0, 0);
        for (number, case) in CASES.iter().enumerate() {
            begins("looks at", number);
            let places = round.places(number);
            let took = touches(round.view(number), PAGES as usize);
            let away = took.iter().filter(|&&took| took > most).count();
            let kernel = round.finds(number, 1);
            let guest = (case.1 != Goes::Private).then(|| round.guest_finds(number));
            let bad = PAGES as usize - kernel[0].min(guest.map_or(kernel[0], |guest| guest[0]));
            lost += bad.max(at_once[number]);
            left += away;
            println!(
                "{} {}: at least {away} of {PAGES} pages had left memory (slower than {most:?}; in the \
                 working set and by place {places:?})\n    the kernel's process: {}\n    the guest's code: {}\n    \
                 at once after the last write {} of {} were not as written",
                if bad.max(at_once[number]) == 0 { "kept" } else { "LOST" },
                case.0,
                said(kernel),
                guest.map_or("has none".into(), said),
                at_once[number],
                PAGES / LOOKED_AT
            );
        }
        (lost, left)
    }

    fn says_processor() {
        println!(
            "processor: {}",
            std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default()
        );
    }

    /// Every case once, with memory to spare.
    pub fn tries() {
        ends_both();
        says_processor();
        let since = Instant::now();
        set(&NOW, "both processes begin".into());
        let mut round = Round::new();
        let all = [PAGES as usize, 0, 0, 0, 0];
        let mut wrong = 0;
        for (number, case) in CASES.iter().enumerate() {
            begins("tries", number);
            round.stores(number);
            let at_once = round.goes(number, true);
            let kernel = round.finds(number, 1);
            let guest = match case.1 {
                Goes::Private => all,
                _ => round.guest_finds(number),
            };
            if at_once == 0 && kernel == all && guest == all {
                println!("    as written last");
                continue;
            }
            wrong += 1;
            println!(
                "    WRONG\n    the kernel's process: {}\n    the guest's code: {}\n    at once after the last \
                 write {at_once} of {} were not as written",
                said(kernel),
                said(guest),
                PAGES / LOOKED_AT
            );
        }
        set(&NOW, "both processes end".into());
        drop(round);
        println!(
            "{wrong} of {} cases were wrong, in {:.1} s{}",
            CASES.len(),
            since.elapsed().as_secs_f32(),
            if wrong == 0 { ": the probe works" } else { "" }
        );
        if wrong > 0 {
            std::process::exit(1);
        }
    }

    pub fn main(leave: u64, must: bool) {
        ends_both();
        says_processor();
        let (mut lost, mut left) = (0, 0);
        for (stores, asked) in [(false, true), (true, true), (true, false)] {
            let (its, went) = round(leave, stores, asked);
            lost += its;
            left += went;
        }
        println!(
            "lost: {lost} writes; at least {left} of {} pages had left memory{}",
            3 * CASES.len() as u64 * PAGES,
            if left == 0 {
                ", so this says nothing"
            } else {
                ""
            }
        );
        if must && (lost > 0 || left == 0) {
            std::process::exit(1);
        }
    }
}
