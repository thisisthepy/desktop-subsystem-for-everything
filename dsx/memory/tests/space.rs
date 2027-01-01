//! An address space turns the kernel's changes into what a compartment attaches, and a pool
//! is the same memory in every view.
#![cfg(windows)]

use dsx_memory::{
    Access, AddressSpace, Attach, Change, Changes, FileMemory, Memory, Pool, PAGE, VIEW,
};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::sync::Arc;

const AT: u64 = 0x40_0000;

/// A compartment that only writes down what it is asked to do.
#[derive(Default)]
struct Recorder {
    /// Where this process has the pool.
    pool: Range<usize>,
    calls: RefCell<Vec<String>>,
    /// Where each memory that was released begins in the pool, and its length.
    released: RefCell<Vec<(u64, u64)>>,
}

impl Recorder {
    fn of(pool: &Pool) -> Self {
        let base = pool.address(0) as usize;
        Recorder {
            pool: base..base + pool.len() as usize,
            ..Recorder::default()
        }
    }

    /// Where `memory` begins in the pool. `None` for a view of a file, which the host puts anywhere
    /// beside the pool, below it as well.
    fn in_pool(&self, memory: &Memory) -> Option<u64> {
        let base = memory.base as usize;
        (self.pool.contains(&base)).then(|| (base - self.pool.start) as u64)
    }
}

impl Attach for Recorder {
    type Error = std::io::Error;

    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> std::io::Result<()> {
        let kind = match (access.write, access.execute) {
            (true, _) => "rw",
            (false, true) => "rx",
            (false, false) => "r",
        };
        let (whose, begins) = match self.in_pool(&memory) {
            Some(begins) => ("pool", begins),
            None => ("file", 0),
        };
        self.calls.borrow_mut().push(format!(
            "attach {:#x}+{} {whose} {} {kind}",
            guest,
            len / PAGE,
            (begins + at) / PAGE
        ));
        Ok(())
    }

    fn detach(&self, guest: u64, len: u64) -> std::io::Result<()> {
        self.calls
            .borrow_mut()
            .push(format!("detach {:#x}+{}", guest, len / PAGE));
        Ok(())
    }

    fn settle(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn release(&self, memory: Memory) -> std::io::Result<()> {
        if let Some(at) = self.in_pool(&memory) {
            self.released.borrow_mut().push((at, memory.len));
        }
        Ok(())
    }
}

fn space() -> (AddressSpace, Recorder) {
    let pool = Arc::new(Pool::create(64 * PAGE).unwrap());
    let recorder = Recorder::of(&pool);
    (AddressSpace::new(pool), recorder)
}

fn map(guest: u64, pages: u64, at: u64, access: Access) -> Change {
    Change::Map {
        guest,
        pages,
        at: at * PAGE,
        access,
    }
}

/// A process is given the pieces of the pool that hold pages it has, and each is memory of its
/// own to the compartment: pages that run across two pieces are attached from each, and a piece
/// taken back is released and no part of the process any more.
#[test]
fn fr48_a_process_attaches_only_the_pieces_of_the_pool_it_was_given() {
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(0, 4 * VIEW).unwrap();
    pool.write(2 * VIEW - PAGE, b"one").unwrap();
    pool.write(2 * VIEW, b"two").unwrap();
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let compartment = Recorder::of(&there);
    let mut space = AddressSpace::new(there.clone());
    let give = |at: u64| Change::Give {
        at,
        handle: duplicate(pool.piece(at).unwrap().0) as u64,
        stays: false,
        there: 0,
    };
    let last = 2 * VIEW / PAGE - 1;
    space
        .apply(
            &compartment,
            [
                give(VIEW),
                give(2 * VIEW),
                map(AT, 2, last, Access::READ_WRITE),
            ],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        [
            format!("attach 0x400000+1 pool {last} rw"),
            format!("attach 0x401000+1 pool {} rw", last + 1),
        ]
    );
    let mut read = [0; 3];
    there.read(2 * VIEW, &mut read).unwrap();
    assert_eq!(&read, b"two");
    assert_eq!(pieces(&there), [VIEW, 2 * VIEW], "no other piece is mapped");

    space
        .apply(
            &compartment,
            [
                Change::Unmap {
                    guest: AT,
                    pages: 2,
                },
                Change::Take { at: VIEW },
            ],
        )
        .unwrap();
    assert_eq!(
        *compartment.released.borrow(),
        [(VIEW, VIEW), (2 * VIEW, VIEW), (VIEW, VIEW)],
        "each piece goes from the compartment with its last page, and one taken back again"
    );
    assert_eq!(pieces(&there), [2 * VIEW], "the one that was not taken");

    // A page of the piece the process kept is attached again.
    space
        .apply(&compartment, [map(AT, 1, last + 1, Access::READ)])
        .unwrap();
    assert_eq!(pieces(&there), [2 * VIEW]);
    there.read(2 * VIEW, &mut read).unwrap();
    assert_eq!(&read, b"two");
}

/// The process names each piece that it has no page of any more, once, and has none after the
/// kernel took them: more pieces than fit in one go are named in the next ones. The piece that its
/// queue is in is never one of them, until the queue is another.
#[test]
fn nfr1_a_process_names_the_pieces_it_has_no_page_of() {
    const PIECES: u64 = 80;
    let pool = Arc::new(Pool::create(PIECES * VIEW).unwrap());
    pool.commit(0, PIECES * VIEW).unwrap();
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let give = |at: u64| Change::Give {
        at,
        handle: duplicate(pool.piece(at).unwrap().0) as u64,
        stays: false,
        there: 0,
    };
    let compartment = Recorder::of(&there);
    // SAFETY: the handle is made for this view alone.
    unsafe { there.give(0, duplicate(pool.piece(0).unwrap().0)) }.unwrap();
    let (kernel, queue) = (
        Changes::new(pool.clone(), 0, 2),
        Changes::new(there.clone(), 0, 2),
    );
    let mut space = AddressSpace::new(there.clone());
    let mut apply = |changes: &[Change]| {
        for &change in changes {
            assert!(kernel.push(change));
        }
        queue
            .apply(|taken| space.apply(&compartment, taken))
            .unwrap();
        space.tell_idle(&queue);
        std::iter::from_fn(|| kernel.idle()).collect::<Vec<_>>()
    };
    let of = |piece: u64| piece * VIEW / PAGE;
    // Every piece but the last two has a page attached, the one before the last was given alone.
    for piece in 1..PIECES - 2 {
        let named = apply(&[
            give(piece * VIEW),
            map(AT + piece * PAGE, 1, of(piece), Access::READ),
        ]);
        assert!(named.is_empty(), "piece {piece}: {named:?}");
    }
    let named = apply(&[give((PIECES - 2) * VIEW)]);
    assert_eq!(named, [((PIECES - 2) * VIEW, kernel.written())]);
    assert_eq!(pieces(&there).len() as u64, PIECES - 1);

    let mut named = apply(&[Change::Unmap {
        guest: AT,
        pages: PIECES,
    }]);
    let mut taken = vec![(PIECES - 2) * VIEW];
    while !named.is_empty() {
        let takes: Vec<Change> = (named.iter()).map(|&(at, _)| Change::Take { at }).collect();
        taken.extend(named.iter().map(|&(at, _)| at));
        named = apply(&takes);
    }
    taken.sort_unstable();
    let all: Vec<u64> = (1..PIECES - 1).map(|piece| piece * VIEW).collect();
    assert_eq!(taken, all, "each once, and not the queue's");
    apply(&[Change::Take {
        at: (PIECES - 2) * VIEW,
    }]);
    assert_eq!(pieces(&there), [0]);
}

/// A piece that the kernel's code uses in the process is not named, whatever program the process has: they
/// would take the room of those that the kernel is to hear of.
#[test]
fn x_fr33_a_process_does_not_name_the_pieces_of_the_kernels_code() {
    const PIECES: u64 = 80;
    let pool = Arc::new(Pool::create(PIECES * VIEW).unwrap());
    pool.commit(0, PIECES * VIEW).unwrap();
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let compartment = Recorder::of(&there);
    // SAFETY: the handle is made for this view alone.
    unsafe { there.give(0, duplicate(pool.piece(0).unwrap().0)) }.unwrap();
    let (kernel, queue) = (
        Changes::new(pool.clone(), 0, 2),
        Changes::new(there.clone(), 0, 2),
    );
    let mut space = AddressSpace::new(there.clone());
    let last = (PIECES - 1) * VIEW;
    for at in (1..PIECES).map(|piece| piece * VIEW) {
        assert!(kernel.push(Change::Give {
            at,
            handle: duplicate(pool.piece(at).unwrap().0) as u64,
            stays: at != last,
            there: 0,
        }));
    }
    let apply = |space: &mut AddressSpace| {
        queue
            .apply(|taken| space.apply(&compartment, taken))
            .unwrap();
        space.tell_idle(&queue);
        assert!(queue.hold(), "there was no room for a name");
        std::iter::from_fn(|| kernel.idle())
            .map(|(at, _)| at)
            .collect::<Vec<_>>()
    };
    assert_eq!(apply(&mut space), [last]);
    // The next program's.
    space.clear(&compartment).unwrap();
    assert_eq!(apply(&mut space), [last]);
    // A page of one that the program had for a while: the kernel's code goes on with the piece.
    compartment.released.borrow_mut().clear();
    for change in [
        map(AT, 1, 2 * VIEW / PAGE, Access::READ),
        Change::Unmap {
            guest: AT,
            pages: 1,
        },
    ] {
        assert!(kernel.push(change));
        assert_eq!(apply(&mut space), []);
    }
    assert_eq!(*compartment.released.borrow(), []);
    // One that went and came for the program is as any other.
    assert!(kernel.push(Change::Take { at: VIEW }));
    assert!(kernel.push(Change::Give {
        at: VIEW,
        handle: duplicate(pool.piece(VIEW).unwrap().0) as u64,
        stays: false,
        there: 0,
    }));
    assert_eq!(apply(&mut space), [VIEW]);
}

/// A process that empties itself for the next child has the pieces that the kernel's code alone used, and
/// none with something of the program's: not one that the program had a page of that it might write, whether
/// that is attached still, went, or was the program's before the last one, and not one that was given for
/// the program.
#[test]
fn x_fr23_an_empty_process_has_no_piece_that_the_program_might_write() {
    const PIECES: u64 = 9;
    let pool = Arc::new(Pool::create(PIECES * VIEW).unwrap());
    pool.commit(0, PIECES * VIEW).unwrap();
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let compartment = Recorder::of(&there);
    let mut space = AddressSpace::new(there.clone());
    let give = |piece: u64, stays| Change::Give {
        at: piece * VIEW,
        handle: duplicate(pool.piece(piece * VIEW).unwrap().0) as u64,
        stays,
        there: 0,
    };
    let of = |piece: u64| piece * VIEW / PAGE;
    // The last one was given for a page of the program's.
    let gives = (0..PIECES).map(|piece| give(piece, piece != PIECES - 1));
    space.apply(&compartment, gives).unwrap();
    let unmap = |page: u64| Change::Unmap {
        guest: AT + page * PAGE,
        pages: 1,
    };
    let write = |page: u64, piece: u64| map(AT + page * PAGE, 1, of(piece), Access::READ_WRITE);
    space.apply(&compartment, [write(0, 1)]).unwrap();
    // Another program comes, which only reads what the first one wrote.
    space.clear(&compartment).unwrap();
    let last = [
        write(1, 2),
        write(2, 3),
        unmap(2),
        map(AT, 1, of(4), Access::READ),
        map(AT + 8 * PAGE, 1, of(PIECES - 1), Access::READ),
        // What came where one went has nothing of the program's.
        write(3, 5),
        unmap(3),
        Change::Take { at: 5 * VIEW },
        give(5, true),
    ];
    space.apply(&compartment, last).unwrap();
    let went = space.empty(&compartment, &[7 * VIEW + 5]).unwrap();
    assert_eq!(went, [1, 2, 3, 7, 8].map(|piece| piece * VIEW));
    assert_eq!(pieces(&there), [0, 4, 5, 6].map(|piece| piece * VIEW));
    assert_eq!(space.pages(), 0);
    // It is the next one's: what went can come again, and what stayed can go.
    space
        .apply(&compartment, [give(1, true), Change::Take { at: 0 }])
        .unwrap();
    assert_eq!(space.empty(&compartment, &[]).unwrap(), []);
    assert_eq!(pieces(&there), [1, 4, 5, 6].map(|piece| piece * VIEW));
}

/// A second handle of this process to what `handle` names.
fn duplicate(handle: usize) -> usize {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: a second handle of this process to the same thing.
    let done = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle as HANDLE,
            GetCurrentProcess(),
            &mut own,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    assert_ne!(done, 0);
    own as usize
}

/// Where the pieces of `pool` are that this process has a view of.
fn pieces(pool: &Pool) -> Vec<u64> {
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_MAPPED};
    (0..pool.len())
        .step_by(VIEW as usize)
        .filter(|&at| {
            // SAFETY: zeros are a value of the type, and the call fills it.
            let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the address is only asked about.
            let told = unsafe {
                VirtualQuery(
                    pool.address(at).cast(),
                    &mut about,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            told != 0 && about.Type == MEM_MAPPED
        })
        .collect()
}

#[test]
fn fr48_a_mapping_attaches_the_pool_pages_at_the_guest_address_in_one_call() {
    let (mut space, compartment) = space();
    space
        .apply(&compartment, [map(AT, 8, 3, Access::READ_WRITE)])
        .unwrap();
    assert_eq!(*compartment.calls.borrow(), ["attach 0x400000+8 pool 3 rw"]);
    assert_eq!(space.pages(), 8);
    assert_eq!(
        space.lookup(AT + 5 * PAGE + 17),
        Some((8 * PAGE, Access::READ_WRITE))
    );
    assert_eq!(space.lookup(AT + 8 * PAGE), None);
    assert_eq!(space.lookup(AT - 1), None);
}

#[test]
fn fr48_a_private_copy_of_one_shared_page_leaves_its_neighbours_shared() {
    let (mut space, compartment) = space();
    // After a fork: eight pages shared with the other process, read-only.
    space
        .apply(&compartment, [map(AT, 8, 0, Access::READ)])
        .unwrap();
    compartment.calls.borrow_mut().clear();
    // A write to the third page: the kernel gives this process its own copy, pool page 20.
    space
        .apply(
            &compartment,
            [map(AT + 2 * PAGE, 1, 20, Access::READ_WRITE)],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        ["attach 0x402000+1 pool 20 rw"],
        "the copy takes the shared page's place in one step, and the neighbours are not touched"
    );
    assert_eq!(space.lookup(AT + PAGE), Some((PAGE, Access::READ)));
    assert_eq!(
        space.lookup(AT + 2 * PAGE),
        Some((20 * PAGE, Access::READ_WRITE))
    );
    assert_eq!(space.lookup(AT + 3 * PAGE), Some((3 * PAGE, Access::READ)));
    assert_eq!(space.pages(), 8);
}

#[test]
fn fr48_pages_that_are_attached_as_the_kernel_wants_them_are_left_alone() {
    let (mut space, compartment) = space();
    space
        .apply(&compartment, [map(AT, 8, 0, Access::READ_WRITE)])
        .unwrap();
    compartment.calls.borrow_mut().clear();
    // The kernel tells of the same pages again, whole, in part, and with one page behind them.
    let again = [
        map(AT, 8, 0, Access::READ_WRITE),
        map(AT + 3 * PAGE, 2, 3, Access::READ_WRITE),
        map(AT + 6 * PAGE, 3, 6, Access::READ_WRITE),
    ];
    space.apply(&compartment, again).unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        ["attach 0x408000+1 pool 8 rw"],
        "only the page that was not there is attached"
    );
    assert_eq!(space.pages(), 9);
    compartment.calls.borrow_mut().clear();
    // Another page in the middle, then the whole range as it was: that page alone changes.
    space
        .apply(
            &compartment,
            [
                map(AT + 2 * PAGE, 1, 20, Access::READ_WRITE),
                map(AT, 8, 0, Access::READ_WRITE),
            ],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        [
            "attach 0x402000+1 pool 20 rw",
            "attach 0x402000+1 pool 2 rw"
        ]
    );
    compartment.calls.borrow_mut().clear();
    // The same pages with another access are not as they were.
    space
        .apply(&compartment, [map(AT, 2, 0, Access::READ)])
        .unwrap();
    assert_eq!(*compartment.calls.borrow(), ["attach 0x400000+2 pool 0 r"]);
    assert_eq!(
        space.lookup(AT + 2 * PAGE),
        Some((2 * PAGE, Access::READ_WRITE))
    );
}

#[test]
fn fr48_a_cleared_address_space_has_nothing_attached_and_takes_new_pages() {
    let (mut space, compartment) = space();
    space
        .apply(
            &compartment,
            [
                map(AT, 2, 0, Access::READ),
                map(AT + 2 * PAGE, 1, 9, Access::READ_WRITE),
                map(AT + 8 * PAGE, 1, 10, Access::READ),
            ],
        )
        .unwrap();
    compartment.calls.borrow_mut().clear();
    space.clear(&compartment).unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        [
            "detach 0x400000+2",
            "detach 0x402000+1",
            "detach 0x408000+1"
        ]
    );
    assert_eq!(space.pages(), 0);
    compartment.calls.borrow_mut().clear();
    space
        .apply(&compartment, [map(AT, 1, 0, Access::READ)])
        .unwrap();
    assert_eq!(*compartment.calls.borrow(), ["attach 0x400000+1 pool 0 r"]);
    space.clear(&compartment).unwrap();
    space.clear(&compartment).unwrap();
}

#[test]
fn fr48_an_unmapping_detaches_only_what_is_attached_and_keeps_the_rest() {
    let (mut space, compartment) = space();
    space
        .apply(
            &compartment,
            [
                map(AT, 4, 0, Access::READ_WRITE),
                map(AT + 4 * PAGE, 4, 10, Access::READ_EXECUTE),
            ],
        )
        .unwrap();
    compartment.calls.borrow_mut().clear();
    space
        .apply(
            &compartment,
            [Change::Unmap {
                guest: AT + 3 * PAGE,
                pages: 2,
            }],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        ["detach 0x403000+1", "detach 0x404000+1"]
    );
    assert_eq!(space.pages(), 6);
    assert_eq!(space.lookup(AT + 3 * PAGE), None);
    assert_eq!(space.lookup(AT + 4 * PAGE), None);
    assert_eq!(
        space.lookup(AT + 5 * PAGE),
        Some((11 * PAGE, Access::READ_EXECUTE))
    );
    // Nothing is attached there any more, so there is nothing to detach.
    compartment.calls.borrow_mut().clear();
    space
        .apply(
            &compartment,
            [Change::Unmap {
                guest: AT + 3 * PAGE,
                pages: 2,
            }],
        )
        .unwrap();
    assert!(compartment.calls.borrow().is_empty());
}

#[test]
fn fr48_a_pool_opened_from_its_handle_is_the_same_memory() {
    let pool = Pool::create(16 * PAGE).unwrap();
    pool.commit(2 * PAGE, PAGE).unwrap();
    pool.write(2 * PAGE + 5, b"shared").unwrap();
    let other = opened(&pool);
    let mut read = [0; 6];
    other.read(2 * PAGE + 5, &mut read).unwrap();
    assert_eq!(&read, b"shared");
    // A page the maker committed in a piece the other has is there in the other.
    pool.commit(9 * PAGE, PAGE).unwrap();
    other.write(9 * PAGE, b"later").unwrap();
    pool.copy(9 * PAGE, 2 * PAGE, 5).unwrap();
    pool.read(2 * PAGE, &mut read).unwrap();
    assert_eq!(&read, b"laters");
}

#[test]
fn fr48_a_pool_refuses_what_is_outside_it() {
    assert!(Pool::create(PAGE + 1).is_err());
    let pool = Pool::create(4 * PAGE).unwrap();
    assert!(pool.commit(3 * PAGE, 2 * PAGE).is_err());
    assert!(pool.write(4 * PAGE - 2, b"abc").is_err());
    assert!(pool.read(u64::MAX, &mut [0]).is_err());
}

/// Another view of `pool` in this process, as a guest process has it: given each piece of it
/// that is committed now, through a handle of its own.
fn opened(pool: &dsx_memory::Pool) -> dsx_memory::Pool {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let there = dsx_memory::Pool::open(pool.len()).unwrap();
    for at in (0..pool.len()).step_by(dsx_memory::VIEW as usize) {
        let Some((handle, _)) = pool.piece(at) else {
            continue;
        };
        let mut own: HANDLE = std::ptr::null_mut();
        // SAFETY: a second handle of this process to the same piece.
        let done = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle as HANDLE,
                GetCurrentProcess(),
                &mut own,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        assert_ne!(done, 0);
        // SAFETY: the handle was made above for this view alone.
        unsafe { there.give(at, own as usize) }.unwrap();
    }
    there
}

/// A word of the process (a futex's) is reached where the process has it, in the piece of the
/// pool it was given, and only when it is aligned and attached for writing.
#[test]
fn fr48_a_word_of_the_process_is_reached_where_the_process_has_it() {
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(0, 4 * VIEW).unwrap();
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let compartment = Recorder::of(&there);
    let mut space = AddressSpace::new(there.clone());
    let given = Change::Give {
        at: VIEW,
        handle: duplicate(pool.piece(VIEW).unwrap().0) as u64,
        stays: false,
        there: 0,
    };
    space
        .apply(
            &compartment,
            [
                given,
                map(AT, 1, VIEW / PAGE, Access::READ_WRITE),
                map(AT + PAGE, 1, VIEW / PAGE + 1, Access::READ),
            ],
        )
        .unwrap();
    let word = space.word(AT + 8, true).expect("attached for writing");
    // SAFETY: the word is aligned and in a page of the pool this process has a view of.
    unsafe { word.write_volatile(0x5a6b_7c8d) };
    let mut read = [0; 4];
    pool.read(VIEW + 8, &mut read).unwrap();
    assert_eq!(u32::from_le_bytes(read), 0x5a6b_7c8d, "the same memory");
    assert!(space.word(AT + 2, true).is_none(), "not aligned");
    assert!(space.word(AT + PAGE, true).is_none(), "not to be written");
    // Read, the same page is there: what the process sees of a page it may only read.
    let seen = space.word(AT + PAGE, false).expect("attached for reading");
    // SAFETY: as above, in the next page of the view.
    let seen = unsafe { seen.read_volatile() };
    let mut read = [0; 4];
    pool.read(VIEW + PAGE, &mut read).unwrap();
    assert_eq!(seen, u32::from_le_bytes(read), "the same memory, read");
    assert!(space.word(AT + 2 * PAGE, false).is_none(), "not attached");
}

/// Whether the page that `address` is in is one this process holds.
fn holds(address: *const u32) -> bool {
    use windows_sys::Win32::System::ProcessStatus::{
        QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut one: PSAPI_WORKING_SET_EX_INFORMATION = unsafe { std::mem::zeroed() };
    one.VirtualAddress = address.cast_mut().cast();
    // SAFETY: the buffer is `one`, of the size given, and the process is this one.
    let read = unsafe {
        QueryWorkingSetEx(
            GetCurrentProcess(),
            (&raw mut one).cast(),
            size_of_val(&one) as u32,
        )
    };
    assert_ne!(read, 0);
    // SAFETY: the call filled the attributes; bit 0 says the page is in the working set.
    unsafe { one.VirtualAttributes.Flags & 1 != 0 }
}

/// A process that rests holds no page of a file it only reads, however many views they are in,
/// and reads the same bytes at the same places after. What it wrote it goes on holding.
#[test]
fn nfr1_a_process_that_rests_holds_no_page_of_a_file_it_only_reads() {
    const VIEWS: u64 = 40;
    let path = std::env::temp_dir().join(format!("dsx-space-rest-{}", std::process::id()));
    let bytes: Vec<u8> = (0..VIEWS * VIEW / PAGE)
        .flat_map(|page| [page as u8; PAGE as usize])
        .collect();
    std::fs::write(&path, bytes).unwrap();
    let on_disk = (std::fs::OpenOptions::new().read(true).write(true))
        .open(&path)
        .unwrap();
    let read = FileMemory::of(&on_disk, false).unwrap();
    let written = FileMemory::of(&on_disk, true).unwrap();
    let (mut space, compartment) = space();
    let shown = |guest: u64, pages: u64, file: &FileMemory, access: Access| Change::MapFile {
        guest,
        pages,
        file: file.handle(),
        at: 0,
        access,
    };
    let to_write = AT + VIEWS * VIEW;
    space
        .apply(
            &compartment,
            [
                shown(AT, VIEWS * VIEW / PAGE, &read, Access::READ),
                shown(to_write, 1, &written, Access::READ_WRITE),
            ],
        )
        .unwrap();
    assert!(
        (compartment.calls.borrow().iter()).all(|call| call.contains(" file ")),
        "none of it is the pool's: {:?}",
        compartment.calls.borrow()
    );
    let pages: Vec<*const u32> = (0..VIEWS * VIEW / PAGE)
        .map(|page| space.word(AT + page * PAGE, false).unwrap().cast_const())
        .collect();
    let own = space.word(to_write + 4, true).unwrap();
    let same = || {
        pages.iter().zip(0u64..).all(|(&word, page)| {
            // SAFETY: the word is aligned and in a view the address space keeps.
            let word = unsafe { word.read_volatile() };
            word == u32::from_ne_bytes([page as u8; 4])
        })
    };
    // SAFETY: as above, in the view for writing.
    unsafe { own.write_volatile(0) };
    assert!(same());
    assert!(pages.iter().all(|&page| holds(page)));

    let held = || {
        let (mut held, mut done) = (Vec::new(), None);
        loop {
            done = space.held_files(done, &mut held);
            if done.is_none() {
                return held;
            }
        }
    };
    let all = held();
    assert_eq!(
        all.len() as u64,
        VIEWS + 1,
        "each view, and the one written"
    );
    assert!((all.iter())
        .filter(|one| one.file == read.handle())
        .all(|one| one.pages == u16::MAX && one.at % VIEW == 0));

    let mut done = None;
    let mut steps = 0;
    loop {
        done = space.rest_files(done);
        if done.is_none() {
            break;
        }
        steps += 1;
    }
    assert!(steps > 1, "a step is not all of them");
    assert_eq!(pages.iter().filter(|&&page| holds(page)).count(), 0);
    let left: Vec<u32> = held().iter().map(|one| one.file).collect();
    assert_eq!(left, [written.handle()]);
    assert!(holds(own), "a written page is not sent to the disk for it");
    assert!(same());

    drop((space, read, written, on_disk));
    let _ = std::fs::remove_file(path);
}

/// A program touches the pages of a file here and there. Those that lie near each other are in one
/// view, which goes with the last of them, and each page shows the file's bytes for it.
#[test]
fn nfr4_pages_of_a_file_that_lie_near_each_other_share_a_view() {
    const SHOWN: u64 = 4 * VIEW;
    let path = std::env::temp_dir().join(format!("dsx-space-near-{}", std::process::id()));
    // One whole view, and one that the file ends in.
    let pages = (SHOWN + VIEW) / PAGE + 3;
    let bytes: Vec<u8> = (0..pages)
        .flat_map(|page| [page as u8; PAGE as usize])
        .collect();
    std::fs::write(&path, bytes).unwrap();
    let on_disk = std::fs::File::open(&path).unwrap();
    let file = FileMemory::of(&on_disk, false).unwrap();
    let (mut space, compartment) = space();
    let show = |page: u64, pages: u64| Change::MapFile {
        guest: AT + page * PAGE,
        pages,
        file: file.handle(),
        at: page * PAGE,
        access: Access::READ,
    };
    let part = VIEW / PAGE;
    for at in 0..SHOWN / VIEW {
        space.apply(&compartment, [show(at * part, part)]).unwrap();
        assert_eq!(space.file_views(), 1);
    }
    space
        .apply(&compartment, [show(5 * part, 3), show(4 * part + 1, 2)])
        .unwrap();
    assert_eq!(space.file_views(), 2);
    let there = (0..4 * part)
        .chain([4 * part + 1, 4 * part + 2])
        .chain(5 * part..pages);
    for page in there {
        let word = space.word(AT + page * PAGE, false).unwrap();
        // SAFETY: the word is aligned and in a view the address space keeps.
        let word = unsafe { word.read_volatile() };
        assert_eq!(word, u32::from_ne_bytes([page as u8; 4]));
    }
    assert!(space.apply(&compartment, [show(pages, 1)]).is_err());
    let held = || {
        let (mut held, mut done) = (Vec::new(), None);
        loop {
            done = space.held_files(done, &mut held);
            if done.is_none() {
                return held;
            }
        }
    };
    let parts: Vec<(u64, u16)> = held().iter().map(|one| (one.at, one.pages)).collect();
    assert_eq!(parts[..4], [0, 1, 2, 3].map(|part| (part * VIEW, u16::MAX)));
    assert_eq!(parts[5], (5 * VIEW, 0b111), "none behind the file's end");

    let unmap = |page: u64, pages: u64| Change::Unmap {
        guest: AT + page * PAGE,
        pages,
    };
    space.apply(&compartment, [unmap(0, 4 * part - 1)]).unwrap();
    assert_eq!(space.file_views(), 2);
    space
        .apply(&compartment, [unmap(4 * part - 1, pages)])
        .unwrap();
    assert_eq!(space.file_views(), 0);

    drop((space, file, on_disk));
    let _ = std::fs::remove_file(path);
}

/// A compartment that releases the views of files or refuses to, and writes down which it was
/// asked for.
#[derive(Default)]
struct Refusing {
    /// How many are refused before one is released.
    refused: Cell<usize>,
    asked: RefCell<Vec<*const u8>>,
}

impl Attach for Refusing {
    type Error = std::io::Error;

    unsafe fn attach(&self, _: u64, _: Memory, _: u64, _: u64, _: Access) -> std::io::Result<()> {
        Ok(())
    }

    fn detach(&self, _: u64, _: u64) -> std::io::Result<()> {
        Ok(())
    }

    fn settle(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn release(&self, memory: Memory) -> std::io::Result<()> {
        self.asked.borrow_mut().push(memory.base.cast_const());
        match self.refused.get() {
            0 => Ok(()),
            left => {
                self.refused.set(left - 1);
                Err(std::io::Error::other("refused"))
            }
        }
    }
}

/// A view of a file is dropped only once the compartment released it, whether its pages are taken
/// away or the whole address space is cleared. The others go, and the failure is told.
#[test]
fn x_nfr7_a_view_of_a_file_is_dropped_once_its_release_worked() {
    use windows_sys::Win32::System::Memory::{
        UnmapViewOfFile, VirtualQuery, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
        MEM_MAPPED,
    };
    const SHOWN: u64 = 4 * VIEW;
    let path = std::env::temp_dir().join(format!("dsx-space-refused-{}", std::process::id()));
    std::fs::write(&path, vec![7; 2 * SHOWN as usize]).unwrap();
    let on_disk = std::fs::File::open(&path).unwrap();
    let file = FileMemory::of(&on_disk, false).unwrap();
    let (mut space, _) = space();
    let pages = 2 * SHOWN / PAGE;
    let show = Change::MapFile {
        guest: AT,
        pages,
        file: file.handle(),
        at: 0,
        access: Access::READ,
    };
    let is_mapped = |base: *const u8| {
        // SAFETY: the structure is plain data, and zero is a valid value of it.
        let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the call writes at most the size it is given to `about`.
        let told = unsafe { VirtualQuery(base.cast(), &mut about, size_of_val(&about)) };
        assert_ne!(told, 0);
        about.Type == MEM_MAPPED && about.AllocationBase.cast_const() == base.cast()
    };
    for clear in [false, true] {
        let compartment = Refusing::default();
        space.apply(&compartment, [show]).unwrap();
        assert_eq!(space.file_views(), 2);
        compartment.refused.set(1);
        let done = match clear {
            true => space.clear(&compartment),
            false => space.apply(&compartment, [Change::Unmap { guest: AT, pages }]),
        };
        assert_eq!(done.unwrap_err().to_string(), "refused");
        let asked = compartment.asked.borrow();
        assert_eq!(asked.len(), 2, "the other is released all the same");
        assert!(is_mapped(asked[0]));
        assert_eq!(space.file_views(), 0);
        // It would keep the file from being deleted.
        let left = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: asked[0].cast_mut().cast(),
        };
        // SAFETY: the view is mapped, and nothing is left that reads it.
        assert_ne!(unsafe { UnmapViewOfFile(left) }, 0);
    }
    drop((space, file, on_disk));
    let _ = std::fs::remove_file(path);
}

/// A process that forks may write none of its pages until the kernel says so again. One change
/// says it for a range, whose pages stay attached from where they are; what it could only read, and
/// what is beside the range, is not touched.
#[test]
fn nfr4_a_range_is_read_only_at_once_however_its_pages_lie() {
    let (mut space, compartment) = space();
    space
        .apply(
            &compartment,
            [
                map(AT, 2, 9, Access::READ_WRITE),
                map(AT + 2 * PAGE, 1, 3, Access::READ_WRITE),
                map(AT + 3 * PAGE, 1, 7, Access::READ_EXECUTE),
                map(AT + 5 * PAGE, 1, 5, Access::READ_WRITE),
            ],
        )
        .unwrap();
    let pages = space.pages();
    compartment.calls.borrow_mut().clear();
    compartment.released.borrow_mut().clear();
    // From the second page on, over the one that is not there.
    let change = Change::ReadOnly {
        guest: AT + PAGE,
        pages: 4,
    };
    space.apply(&compartment, [change]).unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        ["attach 0x401000+1 pool 10 r", "attach 0x402000+1 pool 3 r",]
    );
    assert!(compartment.released.borrow().is_empty());
    assert_eq!(space.pages(), pages);
    assert_eq!(space.lookup(AT), Some((9 * PAGE, Access::READ_WRITE)));
    assert_eq!(space.lookup(AT + PAGE), Some((10 * PAGE, Access::READ)));
    assert_eq!(
        space.lookup(AT + 3 * PAGE),
        Some((7 * PAGE, Access::READ_EXECUTE))
    );
    assert_eq!(space.lookup(AT + 4 * PAGE), None);
    assert_eq!(
        space.lookup(AT + 5 * PAGE),
        Some((5 * PAGE, Access::READ_WRITE))
    );
    // Said again, nothing is left to do.
    compartment.calls.borrow_mut().clear();
    space.apply(&compartment, [change]).unwrap();
    assert!(compartment.calls.borrow().is_empty());
}

/// The kernel tells of a page at a time as the process touches them. Pages that lie together, both
/// at the guest's addresses and where they come from, are one record of this process's whatever
/// the order they came in, and each still goes alone.
#[test]
fn nfr1_pages_touched_one_at_a_time_are_one_record_where_they_lie_together() {
    let (mut space, compartment) = space();
    let order = [3, 1, 2, 7, 0, 6, 4, 5];
    for page in order {
        let change = map(AT + page * PAGE, 1, 8 + page, Access::READ_WRITE);
        space.apply(&compartment, [change]).unwrap();
    }
    assert_eq!((space.ranges(), space.pages()), (1, 8));
    for page in 0..8 {
        let there = Some(((8 + page) * PAGE, Access::READ_WRITE));
        assert_eq!(space.lookup(AT + page * PAGE), there);
    }
    // Beside them at the guest's addresses, but from elsewhere, or with another access.
    let beside = [
        map(AT + 8 * PAGE, 1, 30, Access::READ_WRITE),
        map(AT - PAGE, 1, 7, Access::READ),
    ];
    space.apply(&compartment, beside).unwrap();
    assert_eq!((space.ranges(), space.pages()), (3, 10));
    // One in the middle goes, and the rest stays as it was.
    let gone = Change::Unmap {
        guest: AT + 3 * PAGE,
        pages: 1,
    };
    compartment.calls.borrow_mut().clear();
    space.apply(&compartment, [gone]).unwrap();
    assert_eq!(*compartment.calls.borrow(), ["detach 0x403000+1"]);
    assert_eq!((space.ranges(), space.pages()), (4, 9));
    assert_eq!(space.lookup(AT + 3 * PAGE), None);
    let there = Some((12 * PAGE, Access::READ_WRITE));
    assert_eq!(space.lookup(AT + 4 * PAGE), there);
    // The records take what a few of them need.
    assert!((1..=1024).contains(&space.range_bytes()));
    // It comes back, and they are one again.
    let back = map(AT + 3 * PAGE, 1, 11, Access::READ_WRITE);
    space.apply(&compartment, [back]).unwrap();
    assert_eq!((space.ranges(), space.pages()), (3, 10));
}
