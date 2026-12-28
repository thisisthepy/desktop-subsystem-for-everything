//! A window that lies right behind its pool: one range of addresses holds all that the kernel has,
//! and another process is given the window's own memory in pieces, as it is the pool's.
#![cfg(windows)]

use dsx_memory::table::Table;
use dsx_memory::{Access, AddressSpace, Attach, Change, Memory, Peer, Pool, Window, PAGE, VIEW};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const LEN: u64 = 4 * VIEW;
const ROOM: u64 = 2 * VIEW;
/// Where the window begins, from the pool's first page.
const BEHIND: u64 = LEN + ROOM;
const MIB: u64 = 1 << 20;

fn both(window: u64) -> (Pool, Window) {
    Pool::for_kernel_with_window(LEN, ROOM, window, 0, 1 << 20).unwrap()
}

fn duplicate(handle: usize) -> usize {
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: a second handle of this process to the same object.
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

/// Has `there`, the pool as another process has it, have the piece of `pool` at `at`.
fn give(pool: &Pool, there: &Pool, at: u64) {
    let (handle, _) = pool.piece(at).expect("there is a piece");
    // SAFETY: the handle is made for this view alone.
    unsafe { there.give(at, duplicate(handle)) }.unwrap();
}

/// The bytes of this process's own that the host has in memory for it.
fn held() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut read: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&read) as u32;
    // SAFETY: the buffer is `read`, of the size given, and the process is this one.
    assert_ne!(
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut read, size) },
        0
    );
    read.WorkingSetSize as u64
}

#[test]
fn x_fr33_one_range_of_addresses_holds_the_pool_and_its_window() {
    let (pool, window) = both(16 * VIEW);
    assert_eq!(pool.inside_len(), BEHIND + 16 * VIEW);
    assert_eq!(window.address(), pool.address(BEHIND));
    assert_eq!(window.address() as u64 % PAGE, 0);
    assert_eq!(pool.address(0) as u64 % (1 << 20), 0);
    // The window shows pages beside its own memory as any does.
    window.own(0, 8 * VIEW).unwrap();
    pool.commit(0, PAGE).unwrap();
    pool.write(0, &[9]).unwrap();
    (window.show(8 * VIEW, &pool, 0, PAGE, Access::READ_WRITE)).unwrap();
    // SAFETY: the page is shown, and was just written.
    let read = unsafe { window.address().add(8 * VIEW as usize).read_volatile() };
    assert_eq!(read, 9);
    assert!(
        pool.piece(BEHIND + 8 * VIEW).is_none(),
        "a page that is shown is the pool's"
    );
    // Either may go first, with all that is in it.
    window.commit(3 * VIEW, VIEW).unwrap();
    drop(window);
    assert_eq!(
        pool.address(BEHIND),
        pool.address(0).wrapping_add(BEHIND as usize)
    );
    drop(pool);
    let (pool, window) = both(VIEW);
    window.own(0, VIEW).unwrap();
    window.commit(0, PAGE).unwrap();
    drop(pool);
    // SAFETY: the page is committed.
    unsafe { window.address().write_volatile(1) };
}

#[test]
fn x_fr33_another_process_is_given_the_windows_own_memory_in_pieces() {
    let (pool, window) = both(16 * VIEW);
    window.own(VIEW, 8 * VIEW).unwrap();
    let at = BEHIND + 3 * VIEW;
    assert!(pool.piece(at).is_none(), "nothing is there before a commit");
    window.commit(3 * VIEW, VIEW).unwrap();
    // SAFETY: the page is committed.
    unsafe {
        window
            .address()
            .add(3 * VIEW as usize + 5)
            .write_volatile(7)
    };
    assert!(pool.piece(at - VIEW).is_none() && pool.piece(at + VIEW).is_none());
    assert_eq!(pool.piece(at), pool.piece(at + VIEW - 1));

    let there = Pool::open_with_window(pool.len(), pool.inside_len()).unwrap();
    assert_eq!(there.inside_len(), pool.inside_len());
    give(&pool, &there, at);
    // SAFETY: the piece was just given, and is committed.
    let read = unsafe { there.address(at + 5).read_volatile() };
    assert_eq!(read, 7);
    // Both have the same memory from now on.
    // SAFETY: as above.
    unsafe { there.address(at + 6).write_volatile(8) };
    // SAFETY: the page is committed.
    let read = unsafe { window.address().add(3 * VIEW as usize + 6).read_volatile() };
    assert_eq!(read, 8);
    there.take(at).unwrap();
    // A process that was opened without the window has no place for it.
    let without = Pool::open(pool.len()).unwrap();
    assert!(without.take(at).is_err());
}

#[test]
fn x_fr33_a_table_behind_the_window_takes_what_is_in_use_of_it() {
    let len = 3 * VIEW;
    let (pool, window) = Pool::for_kernel_with_window(LEN, ROOM, 16 * VIEW, len, 1 << 20).unwrap();
    let from = BEHIND + 16 * VIEW;
    // Behind the table is one piece more, which says what is there of the pool.
    assert_eq!(pool.inside_len(), from + len + VIEW);
    assert!(Table::beside(&pool, len as usize + 1).is_err());
    let table = Table::beside(&pool, len as usize).unwrap();
    assert_eq!(table.address(), pool.address(from));
    let page = PAGE as usize;
    let at = |number: usize| table.address().wrapping_add(number * page).cast::<u64>();
    assert!(pool.piece(from).is_none(), "nothing is there yet");

    // Two pages of the second piece: the host sets no more aside.
    let first = (VIEW / PAGE) as usize;
    table.have(first * page, page).unwrap();
    table.have((first + 5) * page, page).unwrap();
    assert_eq!(table.promised(0), 2 * PAGE);
    let place = from + VIEW;
    assert!(pool.piece(from).is_none() && pool.piece(place + VIEW).is_none());
    // SAFETY: the pages are there, and this test alone has the table.
    unsafe {
        assert_eq!(at(first).read_volatile(), 0);
        at(first).write_volatile(7);
        at(first + 5).write_volatile(8);
    }
    let there = Pool::open_with_window(pool.len(), pool.inside_len()).unwrap();
    give(&pool, &there, place);
    // SAFETY: the piece was just given, and the page is there.
    let read = |place| unsafe { there.address(place).cast::<u64>().read_volatile() };
    assert_eq!(read(place), 7);

    // One goes, and is empty when it comes back. The other stays, also for who has the piece.
    let (_, had) = pool.piece(place).unwrap();
    // SAFETY: nobody touches the page before it is there again.
    let gone = unsafe { table.let_go(first * page, page) }.unwrap();
    assert_eq!(gone, [(place, had)]);
    there.take(place).unwrap();
    table.release(&gone).unwrap();
    give(&pool, &there, place);
    assert_eq!(read(place + 5 * PAGE), 8);
    // The host may have left there what the page had at any time before.
    // SAFETY: the page's memory went, and the page is still promised, so it can be written.
    unsafe { at(first).write_volatile(7) };
    table.have(first * page, page).unwrap();
    assert_eq!(read(place), 0);
    // A page that came keeps its promise until its piece goes.
    table.have((first + 6) * page, page).unwrap();
    // SAFETY: as above.
    let gone = unsafe { table.let_go((first + 6) * page, page) }.unwrap();
    table.release(&gone).unwrap();
    assert_eq!(table.promised(2 * PAGE), PAGE);

    // The piece stays until every other process let go of it, and is the same if a page comes first.
    // SAFETY: as above.
    let gone = unsafe { table.let_go(first * page, 6 * page) }.unwrap();
    assert!(pool.piece(place).is_some());
    table.have(first * page, page).unwrap();
    // SAFETY: the page is there.
    unsafe { at(first).write_volatile(9) };
    assert_eq!(read(place), 9);
    table.release(&gone).unwrap();
    assert!(pool.piece(place).is_some());
    // SAFETY: as above.
    let gone = unsafe { table.let_go(first * page, page) }.unwrap();
    there.take(place).unwrap();
    table.release(&gone).unwrap();
    assert!(pool.piece(place).is_none());
    assert_eq!(table.promised(0), 0);

    // The window has its own memory beside it, and any of the three may go first.
    window.own(0, VIEW).unwrap();
    window.commit(0, VIEW).unwrap();
    assert!(pool.piece(BEHIND).is_some());
    drop(pool);
    table.have(0, page).unwrap();
    drop(window);
    // SAFETY: the page is there.
    unsafe { at(0).write_volatile(1) };
}

/// The kernel's code in another process asks which parts of the memory are there, as the kernel does.
#[test]
fn x_fr33_which_memory_is_there_is_told_behind_the_table() {
    let (pool, _window) = Pool::for_kernel_with_window(LEN, ROOM, VIEW, VIEW, 1 << 20).unwrap();
    let place = BEHIND + 2 * VIEW;
    assert_eq!(pool.parts() as u64, pool.address(place) as u64);
    let there = Pool::open_with_window(pool.len(), pool.inside_len()).unwrap();
    give(&pool, &there, place);
    // SAFETY: the piece was just given, and its first page is there.
    let says = || unsafe { there.address(place).cast::<u64>().read_volatile() };
    assert_eq!(says(), 0);
    pool.commit(VIEW, PAGE).unwrap();
    assert_eq!(says(), 2);
    pool.discard(VIEW, VIEW).unwrap();
    assert_eq!(says(), 0);
}

/// The maker takes a piece out of a process that has it, and the process goes on with its own books:
/// it lets go of a piece that is not there any more, or is given another in its place.
#[test]
fn x_fr33_a_piece_is_taken_out_of_a_process_from_outside() {
    use std::os::windows::io::{BorrowedHandle, RawHandle};
    let (pool, window) = both(16 * VIEW);
    window.own(0, 2 * VIEW).unwrap();
    window.commit(0, 2 * VIEW).unwrap();
    pool.commit(0, VIEW).unwrap();
    // This process is its own peer here.
    // SAFETY: the pseudo handle of this process is always there.
    let own = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess() as RawHandle) };
    let peer = Peer::of(&own).unwrap();
    let base = peer.reserve_pool(pool.inside_len()).unwrap();
    // SAFETY: the addresses were just reserved for this.
    let there = unsafe { Pool::open_at(base, pool.len(), pool.inside_len()) }.unwrap();
    assert_eq!(there.address(0) as u64, base);
    let places = [0, BEHIND, BEHIND + VIEW];
    for at in places {
        assert!(!peer.take_piece(base + at), "nothing is there yet");
        give(&pool, &there, at);
    }
    for at in places {
        assert!(peer.take_piece(base + at));
        assert!(!peer.take_piece(base + at), "it went");
    }
    // SAFETY: the pages are committed, and this process alone uses them.
    unsafe { pool.address(BEHIND).write_volatile(5) };
    // Another in its place, before the process heard that the first went.
    give(&pool, &there, BEHIND);
    // SAFETY: the piece was just given, and is committed.
    assert_eq!(unsafe { there.address(BEHIND).read_volatile() }, 5);
    for at in places {
        there.take(at).unwrap();
        assert!(!there.has_given(at));
    }
    give(&pool, &there, 0);
}

/// What a compartment is asked to let go of.
struct Nothing;

impl Attach for Nothing {
    type Error = std::io::Error;

    unsafe fn attach(
        &self,
        _guest: u64,
        _memory: Memory,
        _at: u64,
        _len: u64,
        _access: Access,
    ) -> std::io::Result<()> {
        Ok(())
    }

    fn detach(&self, _guest: u64, _len: u64) -> std::io::Result<()> {
        Ok(())
    }

    fn settle(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn release(&self, memory: Memory) -> std::io::Result<()> {
        assert_eq!(memory.len, VIEW);
        Ok(())
    }
}

#[test]
fn x_fr33_the_queue_gives_and_takes_the_windows_pieces_too() {
    let (pool, window) = both(4 * VIEW);
    window.own(0, 4 * VIEW).unwrap();
    window.commit(3 * VIEW, PAGE).unwrap();
    let there = Arc::new(Pool::open_with_window(pool.len(), pool.inside_len()).unwrap());
    let mut space = AddressSpace::new(there.clone());
    let at = BEHIND + 3 * VIEW;
    let handle = duplicate(pool.piece(at).unwrap().0) as u64;
    space
        .apply(
            &Nothing,
            [Change::Give {
                at,
                handle,
                stays: false,
                there: 0,
            }],
        )
        .unwrap();
    // SAFETY: the piece was just given, and is committed.
    assert_eq!(unsafe { there.address(at).read_volatile() }, 0);
    space.apply(&Nothing, [Change::Take { at }]).unwrap();
}

#[test]
fn x_nfr5_what_is_given_back_is_let_go_of_by_every_process() {
    let (pool, window) = both(16 * VIEW);
    window.own(0, 8 * VIEW).unwrap();
    window.commit(0, 3 * VIEW).unwrap();
    let (_, first) = pool.piece(BEHIND).unwrap();
    let (_, second) = pool.piece(BEHIND + VIEW).unwrap();
    // SAFETY: the page is committed.
    unsafe { window.address().write_volatile(6) };

    // All of a piece but its first page: the piece stays, with that page as it was, and is another
    // to who had it.
    let gone = window.give_back(&pool, PAGE, VIEW - PAGE).unwrap();
    assert_eq!(gone, [(BEHIND, first)]);
    let (_, again) = pool.piece(BEHIND).expect("it stays");
    assert!(again != first && again != second);
    // SAFETY: both pages are still committed.
    let (kept, back) = unsafe {
        (
            window.address().read_volatile(),
            window.address().add(PAGE as usize).read_volatile(),
        )
    };
    assert_eq!((kept, back), (6, 0));

    // A whole one is another to who had it as well. The kernel goes on reading there: the records of a
    // free block of 32 MiB are several pieces, and it looks at them with nobody asked for them again.
    // SAFETY: the piece is committed.
    unsafe { window.address().add(VIEW as usize).write_volatile(7) };
    let gone = window.give_back(&pool, VIEW, VIEW).unwrap();
    assert_eq!(gone, [(BEHIND + VIEW, second)]);
    let (_, other) = pool.piece(BEHIND + VIEW).expect("it stays");
    assert_ne!(other, second);
    // SAFETY: it still is.
    assert_eq!(
        unsafe { window.address().add(VIEW as usize).read_volatile() },
        0
    );
    assert!(pool.piece(BEHIND + 2 * VIEW).is_some(), "it was not named");

    // Memory that is this process's alone is nobody's to let go of.
    let alone = Window::reserve(4 * VIEW).unwrap();
    alone.own(0, 4 * VIEW).unwrap();
    alone.commit(0, VIEW).unwrap();
    assert_eq!(alone.give_back(&pool, PAGE, PAGE).unwrap(), []);
}

#[test]
fn x_nfr5_a_window_behind_its_pool_holds_what_is_used_of_it() {
    const USED: u64 = 32 * MIB;
    let (_pool, window) = both(256 * MIB);
    let before = held();
    window.own(0, 256 * MIB).unwrap();
    window.commit(0, USED).unwrap();
    let there = held();
    assert!(
        there < before + 4 * MIB,
        "pieces that nobody touched took memory: {before}, then {there}"
    );
    for page in 0..USED / PAGE {
        // SAFETY: the page is committed.
        unsafe {
            window
                .address()
                .add((page * PAGE) as usize)
                .write_volatile(5)
        };
    }
    let used = held();
    assert!(used >= there + USED - 4 * MIB, "{there}, then {used}");
    // As the records of free memory go back: all but the first page of each piece.
    for piece in 0..USED / VIEW {
        (window.discard(piece * VIEW + PAGE, VIEW - PAGE)).unwrap();
    }
    let after = held();
    assert!(
        after < there + USED / (VIEW / PAGE) + 4 * MIB,
        "the host still holds what was given back: {there}, {used}, then {after}"
    );
}
