//! A process's address space in a compartment: the pages the kernel maps are the pages the
//! code sees, and a write to a shared page gets a private copy.
//!
//! This needs the computer's hypervisor. Where it is off, the test says so and passes without
//! running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_memory::{AddressSpace, Attach, Change, Pool, PAGE, VIEW};
use dsx_syscall::x86_64::Reg;
use dsx_syscall::{Access, Compartment, Exit, SyscallTrap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::VirtualUnlock;

/// The hypervisor's turn, for one test at a time: Windows lets a process hold one compartment at a time.
/// `None` where the hypervisor is off.
fn hypervisor() -> Option<std::sync::MutexGuard<'static, ()>> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if Compartment::available() {
        let turn = ONE_AT_A_TIME.lock();
        return Some(turn.unwrap_or_else(|poisoned| poisoned.into_inner()));
    }
    eprintln!("skipped: this computer's hypervisor is off");
    None
}

const CODE_AT: u64 = 0x40_0000;
const DATA_AT: u64 = 0x60_0000;

// Pool pages.
const CODE: u64 = 0;
const SHARED: u64 = PAGE;
const COPY: u64 = 2 * PAGE;

#[test]
fn fr48_a_write_to_a_shared_page_lands_in_a_private_copy() {
    let Some(_turn) = hypervisor() else { return };
    // mov al, [DATA_AT]; inc al; mov [DATA_AT], al; syscall
    let code = [
        0x8A, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xFE, 0xC0, 0x88, 0x04, 0x25, 0x00, 0x00, 0x60,
        0x00, 0x0F, 0x05,
    ];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(CODE, &code).unwrap();
    pool.write(SHARED, &[41]).unwrap();

    let compartment = Compartment::new(SyscallTrap::Target).unwrap();
    let mut space = AddressSpace::new(pool.clone());
    // As after a fork: the data page is shared with another process, so it is read-only.
    space
        .apply(
            &compartment,
            [
                Change::Map {
                    guest: CODE_AT,
                    pages: 1,
                    at: CODE,
                    access: Access::READ_EXECUTE,
                },
                Change::Map {
                    guest: DATA_AT,
                    pages: 1,
                    at: SHARED,
                    access: Access::READ,
                },
            ],
        )
        .unwrap();
    let mut thread = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();

    // The read goes through; the write leaves the compartment.
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: DATA_AT,
            write: true,
            execute: false
        }
    );
    // What the kernel does: copy the page, and map the copy writable for this process only.
    let (shared, access) = space.lookup(DATA_AT).unwrap();
    assert_eq!((shared, access), (SHARED, Access::READ));
    pool.copy(shared, COPY, PAGE).unwrap();
    space
        .apply(
            &compartment,
            [Change::Map {
                guest: DATA_AT,
                pages: 1,
                at: COPY,
                access: Access::READ_WRITE,
            }],
        )
        .unwrap();

    // The same instruction runs again and the code goes on to its system call.
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let mut byte = [0];
    pool.read(COPY, &mut byte).unwrap();
    assert_eq!(byte, [42], "the write is in the private copy");
    pool.read(SHARED, &mut byte).unwrap();
    assert_eq!(byte, [41], "the other process's page is as it was");

    // Unmapped, the page is gone for the code: the same code faults at its first read.
    space
        .apply(
            &compartment,
            [Change::Unmap {
                guest: DATA_AT,
                pages: 1,
            }],
        )
        .unwrap();
    let mut again = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();
    let exit = again.run().unwrap();
    let gone = Exit::Memory {
        address: DATA_AT,
        write: false,
        execute: false,
    };
    if exit != gone {
        // Which page the code still reached says what the hypervisor kept: the copy counts one
        // more when the last mapping stayed, the shared page when the first one came back.
        let (mut copy, mut shared) = ([0], [0]);
        pool.read(COPY, &mut copy).unwrap();
        pool.read(SHARED, &mut shared).unwrap();
        let second = Attach::detach(&compartment, DATA_AT, PAGE).is_ok();
        // A process has one compartment at a time, so this one ends before the cases start.
        drop(again);
        drop(thread);
        drop(compartment);
        let cases = [
            (
                "writable, touched, another thread",
                after_unmap(Access::READ_WRITE, true, false, false),
            ),
            (
                "writable, touched, the same thread",
                after_unmap(Access::READ_WRITE, true, false, true),
            ),
            (
                "writable, never touched",
                after_unmap(Access::READ_WRITE, false, false, false),
            ),
            (
                "read-only, read",
                after_unmap(Access::READ, true, false, false),
            ),
            (
                "read-only, read, then a copy",
                after_unmap(Access::READ, true, true, false),
            ),
            (
                "writable, touched, then a copy",
                after_unmap(Access::READ_WRITE, true, true, false),
            ),
            (
                "writable, touched, a thread made before the touch",
                after_unmap_how(How::MadeBefore),
            ),
            (
                "writable, touched, unmapped twice",
                after_unmap_how(How::UnmappedTwice),
            ),
            (
                "writable, touched, the first thread run again first",
                after_unmap_how(How::FirstRunsAgain),
            ),
            (
                "writable, touched, another page mapped and unmapped after",
                after_unmap_how(How::OtherPageAfter),
            ),
        ]
        .map(|(case, exit)| format!("{case}: {exit}"))
        .join("; ");
        eprintln!("what code reaches after an unmapping, case by case: {cases}");
        panic!(
            "the page is still there after it was unmapped: the code left with {exit:?}, not \
             {gone:?}; the copy holds {} (42 before), the shared page {} (41 before), and \
             detaching the page a second time {}",
            copy[0],
            shared[0],
            if second { "succeeded" } else { "failed" }
        );
    }
}

/// What the code leaves with when it reads the data page after the page was unmapped, in a
/// compartment of its own: the page first mapped with `first`, `touched` by the code or not,
/// replaced by a writable copy or not, and read again by the same thread's processor or by
/// another one.
fn after_unmap(first: Access, touched: bool, copied: bool, same_thread: bool) -> String {
    let code = [
        0x8A, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xFE, 0xC0, 0x88, 0x04, 0x25, 0x00, 0x00, 0x60,
        0x00, 0x0F, 0x05,
    ];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(CODE, &code).unwrap();
    let compartment = Compartment::new(SyscallTrap::Target).unwrap();
    let mut space = AddressSpace::new(pool.clone());
    let map = |guest, at, access| Change::Map {
        guest,
        pages: 1,
        at,
        access,
    };
    space
        .apply(
            &compartment,
            [
                map(CODE_AT, CODE, Access::READ_EXECUTE),
                map(DATA_AT, SHARED, first),
            ],
        )
        .unwrap();
    let mut thread = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();
    if touched {
        thread.run().unwrap();
    }
    if copied {
        pool.copy(SHARED, COPY, PAGE).unwrap();
        space
            .apply(&compartment, [map(DATA_AT, COPY, Access::READ_WRITE)])
            .unwrap();
        thread.run().unwrap();
    }
    space
        .apply(
            &compartment,
            [Change::Unmap {
                guest: DATA_AT,
                pages: 1,
            }],
        )
        .unwrap();
    if same_thread {
        drop(thread);
        let mut again = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();
        format!("{:?}", again.run().unwrap())
    } else {
        let mut again = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();
        format!("{:?}", again.run().unwrap())
    }
}

/// What is done differently around the unmapping in [`after_unmap_how`].
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// The thread that reads afterwards exists before the first one touches the page.
    MadeBefore,
    /// The page is detached a second time.
    UnmappedTwice,
    /// The first thread runs again after the unmapping, before the other one.
    FirstRunsAgain,
    /// Another page is attached at another address and detached again after the unmapping.
    OtherPageAfter,
}

/// As [`after_unmap`] for a writable page the first thread touched and another thread reads,
/// with one thing done differently.
fn after_unmap_how(how: How) -> String {
    let code = [
        0x8A, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xFE, 0xC0, 0x88, 0x04, 0x25, 0x00, 0x00, 0x60,
        0x00, 0x0F, 0x05,
    ];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(CODE, &code).unwrap();
    let compartment = Compartment::new(SyscallTrap::Target).unwrap();
    let mut space = AddressSpace::new(pool.clone());
    let map = |guest, at, access| Change::Map {
        guest,
        pages: 1,
        at,
        access,
    };
    let unmap = |guest| Change::Unmap { guest, pages: 1 };
    space
        .apply(
            &compartment,
            [
                map(CODE_AT, CODE, Access::READ_EXECUTE),
                map(DATA_AT, SHARED, Access::READ_WRITE),
            ],
        )
        .unwrap();
    let mut thread = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();
    let mut before =
        (how == How::MadeBefore).then(|| compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap());
    thread.run().unwrap();
    space.apply(&compartment, [unmap(DATA_AT)]).unwrap();
    let mut first_again = String::new();
    match how {
        How::UnmappedTwice => {
            let second = Attach::detach(&compartment, DATA_AT, PAGE);
            first_again = format!(" (the second detach: {second:?})");
        }
        How::FirstRunsAgain => {
            drop(thread);
            let mut same = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();
            first_again = format!(" (the first processor: {:?})", same.run().unwrap());
            thread = same;
        }
        How::OtherPageAfter => {
            space
                .apply(
                    &compartment,
                    [map(DATA_AT + 0x10_0000, 3 * PAGE, Access::READ_WRITE)],
                )
                .unwrap();
            space
                .apply(&compartment, [unmap(DATA_AT + 0x10_0000)])
                .unwrap();
        }
        How::MadeBefore => {}
    }
    let exit = match before.as_mut() {
        Some(made) => made.run().unwrap(),
        None => compartment
            .thread(CODE_AT, CODE_AT + 0x800)
            .unwrap()
            .run()
            .unwrap(),
    };
    drop(thread);
    format!("{exit:?}{first_again}")
}

/// Code in the compartment writes to its pages over and over, and reads what it wrote the time before.
/// Meanwhile the host is told that this process holds none of them, and the pages between them, which are
/// free, are written by the kernel's process and given back. Nobody but the code may change what is in
/// its own, and it is never shown a page that became somebody else's.
///
/// It goes on until the pages went so many times, and not until the code wrote so often: how often that gets to
/// write while its pages go is a matter of chance and of the computer, from a second to four minutes on the same
/// kind. Every other time they go once the code had them all again, or most times would find none there.
#[test]
fn x_fr33_what_code_writes_stays_while_its_pages_are_let_go_of_and_those_beside_go() {
    const PAGES: u64 = 8;
    const TIMES: u32 = 10_000;
    /// How long the code may take to get through its pages once.
    const TOO_LONG: Duration = Duration::from_secs(30);
    let Some(_turn) = hypervisor() else { return };
    // Behind the code, in its page: not 0 once the code is to end.
    const ENDS: u64 = CODE + 0x800;
    // ebx = 0
    // outer: esi = DATA_AT; ecx = PAGES
    // inner: if [rsi] != rbx goto end; [rsi] = [rsi + 0xff8] = rbx + 1; rsi += 2 pages; loop
    // rbx += 1; if [CODE_AT + 0x800] == 0 goto outer
    // end: syscall
    let code = [
        0x31, 0xDB, 0xBE, 0x00, 0x00, 0x60, 0x00, 0xB9, 0x08, 0x00, 0x00, 0x00, 0x48, 0x39, 0x1E,
        0x75, 0x26, 0x48, 0x8D, 0x43, 0x01, 0x48, 0x89, 0x06, 0x48, 0x89, 0x86, 0xF8, 0x0F, 0x00,
        0x00, 0x48, 0x81, 0xC6, 0x00, 0x20, 0x00, 0x00, 0xFF, 0xC9, 0x75, 0xE2, 0x48, 0xFF, 0xC3,
        0x83, 0x3C, 0x25, 0x00, 0x08, 0x40, 0x00, 0x00, 0x74, 0xCB, 0x0F, 0x05,
    ];

    // The kernel's process has `pool`, and the guest's the same memory at other addresses.
    let pool = Pool::create(2 * VIEW).unwrap();
    pool.commit(0, 2 * VIEW).unwrap();
    pool.write(CODE, &code).unwrap();
    let guests = Arc::new(Pool::open(pool.len()).unwrap());
    for piece in [0, VIEW] {
        pool.give_beside(&guests, piece).unwrap();
    }
    let compartment = Compartment::new(SyscallTrap::Target).unwrap();
    let mut space = AddressSpace::new(guests.clone());
    let map = |guest, pages, at, access| Change::Map {
        guest,
        pages,
        at,
        access,
    };
    space
        .apply(
            &compartment,
            [
                map(CODE_AT, 1, CODE, Access::READ_EXECUTE),
                map(DATA_AT, 2 * PAGES, VIEW, Access::READ_WRITE),
            ],
        )
        .unwrap();
    let mut thread = compartment.thread(CODE_AT, CODE_AT + 0x800).unwrap();

    let over = AtomicBool::new(false);
    let base = guests.address(VIEW) as usize;
    // The last word that the code writes each time it goes through its pages.
    let written = || {
        let mut last = [0; 8];
        (pool.read(VIEW + 2 * (PAGES - 1) * PAGE + 0xFF8, &mut last)).unwrap();
        u64::from_le_bytes(last)
    };
    let (exit, (times, why)) = std::thread::scope(|threads| {
        let takes = threads.spawn(|| {
            let (mut times, mut why) = (0, "");
            'all: while times < TIMES {
                if times % 2 == 0 {
                    // It writes the last page last, so all of them are there again after two times.
                    let (before, since) = (written(), Instant::now());
                    while written() < before + 2 {
                        if over.load(Ordering::Relaxed) {
                            break 'all;
                        }
                        if since.elapsed() > TOO_LONG {
                            why = ", as it wrote no more";
                            break 'all;
                        }
                        std::thread::yield_now();
                    }
                }
                // SAFETY: the pages are not locked, so this takes them out of the working set and no more.
                unsafe { VirtualUnlock(base as *const _, (2 * PAGES * PAGE) as usize) };
                for page in 0..PAGES {
                    let beside = VIEW + (2 * page + 1) * PAGE;
                    pool.write(beside, &[b'a'; PAGE as usize]).unwrap();
                    pool.empty(beside, PAGE).unwrap();
                }
                // Somebody else takes what the host has free now.
                std::hint::black_box(vec![b'b'; 1 << 20]);
                times += 1;
            }
            pool.write(ENDS, &[1]).unwrap();
            (times, why)
        });
        let exit = thread.run();
        over.store(true, Ordering::Relaxed);
        (exit, takes.join().unwrap())
    });
    assert_eq!(exit.unwrap(), Exit::Syscall);
    let said = thread.get(&[Reg::Rbx, Reg::Rsi]).unwrap();
    assert_eq!(
        (times, said[1]),
        (TIMES, DATA_AT + 2 * PAGES * PAGE),
        "how often the pages went, and where the code ended after {} rounds: at a page that was not as it \
         left it, or behind the last{why}",
        said[0]
    );
    for page in 0..PAGES {
        for word in [0, 0xFF8] {
            let mut last = [0; 8];
            (pool.read(VIEW + 2 * page * PAGE + word, &mut last)).unwrap();
            assert_eq!(u64::from_le_bytes(last), said[0], "page {page}");
        }
    }
}
