//! An address space whose process lets its private memory be changed from outside: what the guest finds
//! is what it finds without that, and the process is asked for less.
#![cfg(target_os = "linux")]

mod local;

use dsx_memory::outside::{offer, Outside};
use dsx_memory::{
    Access, AddressSpace, Calls, Change, Empties, Looked, Pool, PoolFile, Room, Shows, PAGE,
};
use std::io::{Error, Result};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

const POOL: u64 = 48 * PAGE;
const GUEST: u64 = 96 * PAGE;

/// Addresses of this process that take no memory, for the test alone.
fn reserve(len: u64) -> u64 {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    let none = std::ptr::null_mut();
    // SAFETY: a new mapping anywhere the host chooses; nothing of this process is touched.
    let at = unsafe { libc::mmap(none, len as usize, libc::PROT_NONE, flags, -1, 0) };
    assert_ne!(at, libc::MAP_FAILED);
    at as u64
}

/// Where a guest is: [`GUEST`] bytes of addresses that take no memory. Addresses are looked after up to the next
/// multiple of 32 MiB at a time, for which the process is asked each time. A guest over such a place would be asked
/// for in two parts, wherever the host happened to put it, so none is.
fn guest_place() -> u64 {
    const LOOKED: u64 = 32 << 20;
    let at = reserve(2 * GUEST);
    let next = at.next_multiple_of(LOOKED);
    match next < at + GUEST {
        true => next,
        false => at,
    }
}

/// The calls of the process, counted.
struct Counted {
    inner: local::Local,
    count: Arc<AtomicU32>,
    /// An address at which nobody may find or leave anything after any call. 0 for none.
    bare: Arc<AtomicU64>,
    /// Where it was asked last to let pages go.
    emptied: Arc<AtomicU64>,
    /// An address that somebody reads as soon as it can be, once. 0 for none.
    read_soon: Arc<AtomicU64>,
}

impl Counted {
    fn one(&mut self) -> &mut local::Local {
        self.count.fetch_add(1, Ordering::Relaxed);
        &mut self.inner
    }

    fn is_bare(&self) {
        let at = self.bare.load(Ordering::Relaxed);
        if at != 0 {
            let mut bytes = [1; 8];
            assert!(copy(false, at, bytes.as_mut_ptr()).is_err(), "a read");
            assert!(copy(true, at, bytes.as_mut_ptr()).is_err(), "a write");
        }
    }
}

impl Calls for Counted {
    fn map(&mut self, address: u64, len: u64, access: Access, shows: Shows) -> Result<()> {
        self.one().map(address, len, access, shows)?;
        self.is_bare();
        Ok(())
    }
    fn protect(&mut self, address: u64, len: u64, access: Access) -> Result<()> {
        self.one().protect(address, len, access)?;
        self.is_bare();
        Ok(())
    }
    fn move_pages(&mut self, from: u64, len: u64, to: u64) -> Result<()> {
        self.one().move_pages(from, len, to)
    }
    fn empty(&mut self, address: u64, len: u64) -> Result<()> {
        self.emptied.store(address, Ordering::Relaxed);
        self.one().empty(address, len)
    }
    fn save(&mut self, from: u64, len: u64, at: u64) -> Result<()> {
        self.one().save(from, len, at)
    }
    fn load(&mut self, at: u64, len: u64, to: u64) -> Result<()> {
        self.one().load(at, len, to)
    }
    // The process is not asked for these.
    fn read(&mut self, from: u64, into: &mut [u8]) -> Result<()> {
        self.inner.read(from, into)
    }
    fn copy(&mut self, from: u64, to: u64) -> Result<()> {
        self.inner.copy(from, to)
    }
    fn zero(&mut self, at: u64, len: u64) -> Result<()> {
        self.inner.zero(at, len)
    }
    fn give_file(&mut self, number: u32, file: RawFd) -> Result<()> {
        self.one().give_file(number, file)
    }
    fn take_file(&mut self, number: u32) -> Result<()> {
        self.one().take_file(number)
    }
    fn finish(&mut self) -> Result<()> {
        let at = self.read_soon.load(Ordering::Relaxed);
        let mut bytes = [1; 8];
        if at != 0 && copy(false, at, bytes.as_mut_ptr()).is_ok() {
            self.read_soon.store(0, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// The page of the pool that holds zeros for good.
const ZEROS: u64 = POOL - PAGE;

struct Guest {
    pool: Arc<Pool>,
    space: AddressSpace,
    count: Arc<AtomicU32>,
    bare: Arc<AtomicU64>,
    emptied: Arc<AtomicU64>,
    read_soon: Arc<AtomicU64>,
    at: u64,
}

/// A guest whose memory is changed from outside where the host lets it, if `looked`.
fn guest(looked: bool) -> Guest {
    guest_with(looked, false)
}

/// As [`guest`], with a place that pages go away to, if `away`.
fn guest_with(looked: bool, away: bool) -> Guest {
    let pool = Arc::new(Pool::create(POOL).unwrap());
    // SAFETY: a plain call; the copy is the guest's own descriptor of the pool's file.
    let copy = unsafe { libc::dup(pool.handle() as libc::c_int) };
    assert!(copy >= 0);
    // SAFETY: the descriptor was made above and nothing else uses it.
    let file = Arc::new(unsafe { PoolFile::open(copy as usize, POOL) });
    let room = Room::new(reserve(Room::len_for(POOL)), POOL);
    let at = guest_place();
    let (count, bare) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU64::new(0)));
    let emptied = Arc::new(AtomicU64::new(0));
    let read_soon = Arc::new(AtomicU64::new(0));
    let calls = Box::new(Counted {
        // SAFETY: the room and the guest's addresses were set aside above for this alone.
        inner: unsafe { local::Local::new(file) }.unwrap(),
        count: count.clone(),
        bare: bare.clone(),
        emptied: emptied.clone(),
        read_soon: read_soon.clone(),
    });
    let calls: Box<dyn Calls> = match looked {
        true => {
            let place = room.away();
            let looked = Looked::new(
                calls,
                at..at + GUEST,
                Box::new(move || {
                    let outside = offer().ok()?;
                    if away {
                        looks_after(&outside, place);
                    }
                    Some(outside)
                }),
            );
            Box::new(match away {
                true => looked.with_away(room.away()),
                false => looked,
            })
        }
        false => calls,
    };
    let mut space = AddressSpace::new(calls, room).unwrap();
    space.zeros_at(ZEROS);
    Guest {
        pool,
        space,
        count,
        bare,
        emptied,
        read_soon,
        at,
    }
}

/// What the process does for the place that pages go away to.
fn looks_after(outside: &Outside, place: std::ops::Range<u64>) {
    let (at, len) = (place.start, place.end - place.start);
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED;
    let rights = libc::PROT_READ | libc::PROT_WRITE;
    // SAFETY: the place is the test's room's.
    let made = unsafe { libc::mmap(at as *mut _, len as usize, rights, flags, -1, 0) };
    assert_eq!(made as u64, at);
    outside.look_after(at, len).unwrap();
}

/// What the host lets be done from outside: nothing (`None`), or whether the right to write too.
fn host_lets() -> Option<bool> {
    let lets = offer().map(|it| it.protects());
    println!("this host lets a process's memory be changed from outside: {lets:?}");
    lets.ok()
}

impl Guest {
    fn page(&self, index: u64) -> u64 {
        self.at + index * PAGE
    }

    /// How many calls the process was asked for, to apply `changes`.
    fn asks(&mut self, changes: &[Change]) -> u32 {
        let before = self.count.load(Ordering::Relaxed);
        self.space.apply(changes).unwrap();
        self.count.load(Ordering::Relaxed) - before
    }

    /// As [`Guest::asks`], while none of the guest's code runs.
    fn asks_still(&mut self, changes: &[Change]) -> u32 {
        let before = self.count.load(Ordering::Relaxed);
        self.space.apply_where(changes, || true).unwrap();
        self.count.load(Ordering::Relaxed) - before
    }

    /// The first bytes of the page at `at`, as the guest's code would find them. It is asked of the
    /// host, for which the page's rights are as for the code.
    fn read(&self, at: u64) -> Option<[u8; 8]> {
        let mut bytes = [0; 8];
        copy(false, at, bytes.as_mut_ptr()).ok().map(|()| bytes)
    }

    /// Writes there as the guest's code would, if it may.
    fn write(&self, at: u64, mut bytes: [u8; 8]) -> bool {
        copy(true, at, bytes.as_mut_ptr()).is_ok()
    }
}

/// Copies eight bytes between `here` and `at`, in this process, with the rights that its pages have.
fn copy(write: bool, at: u64, here: *mut u8) -> Result<()> {
    let part = |at: *mut libc::c_void| libc::iovec {
        iov_base: at,
        iov_len: 8,
    };
    let (ours, theirs) = (part(here.cast()), part(at as *mut libc::c_void));
    // SAFETY: `here` has eight bytes, and `at` is the test's guest's.
    let done = unsafe {
        let pid = libc::getpid();
        match write {
            true => libc::process_vm_writev(pid, &ours, 1, &theirs, 1, 0),
            false => libc::process_vm_readv(pid, &ours, 1, &theirs, 1, 0),
        }
    };
    match done {
        8 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}

fn own(guest: u64, pages: u64, at: u64, access: Access) -> Change {
    Change::MapOwn {
        guest,
        pages,
        at,
        own: at,
        access,
    }
}

const BOTH: Access = Access::READ_WRITE;

/// Fresh pages come, may not be written for a while and may again, and the process is asked for nothing.
#[test]
fn nfr1_fresh_pages_come_without_the_process() {
    let Some(protects) = host_lets() else {
        return;
    };
    let mut g = guest(true);
    let (first, second) = (g.page(3), g.page(4));
    g.asks(&[own(first, 1, 0, BOTH)]);
    assert_eq!(g.read(first), Some([0; 8]));
    assert!(g.write(first, [7; 8]));
    assert_eq!(g.read(second), None, "nothing is there yet");
    assert_eq!(g.asks(&[own(second, 1, PAGE, BOTH)]), 0);
    assert_eq!(g.asks(&[own(g.page(8), 5, 8 * PAGE, BOTH)]), 0);
    assert!(g.write(g.page(12), [9; 8]));
    if protects {
        assert_eq!(g.asks(&[own(first, 1, 0, Access::READ)]), 0);
        assert!(!g.write(first, [1; 8]));
        assert_eq!(g.read(first), Some([7; 8]));
        assert_eq!(g.asks(&[own(first, 1, 0, BOTH)]), 0);
        assert!(g.write(first, [8; 8]));
        // One that comes to be read only is never writable in between.
        assert_eq!(g.asks(&[own(g.page(20), 1, 20 * PAGE, Access::READ)]), 0);
        assert!(!g.write(g.page(20), [1; 8]));
    }
    // A page that went makes room for a fresh one.
    let drop = Change::Drop {
        pages: 1,
        at: PAGE,
        own: PAGE,
    };
    assert!(g.write(second, [3; 8]));
    assert_eq!(g.asks(&[drop]), 1);
    assert_eq!(g.read(second), None);
    assert_eq!(g.asks(&[own(second, 1, 30 * PAGE, BOTH)]), 0);
    assert_eq!(g.read(second), Some([0; 8]));
}

/// A new process shares all that this one has: no page may be written then, those of the pool with the
/// others, and the process is asked for the pool's alone.
#[test]
fn nfr1_a_process_that_is_shared_is_asked_only_for_what_is_the_pools() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    for index in 0..40 {
        let access = if index % 2 == 0 { BOTH } else { Access::READ };
        let to = own(g.page(index), 1, index * PAGE, access);
        g.space.apply([to]).unwrap();
    }
    let shared = Change::Map {
        guest: g.page(7),
        pages: 1,
        at: 45 * PAGE,
        access: BOTH,
    };
    g.space.apply([shared]).unwrap();
    assert!(g.write(g.page(7), [1; 8]) && g.write(g.page(38), [2; 8]));
    let all = Change::ReadOnly {
        guest: g.page(0),
        pages: GUEST / PAGE,
    };
    assert_eq!(g.asks(&[all]), 1);
    for index in 0..40 {
        assert!(!g.write(g.page(index), [3; 8]), "page {index}");
        assert!(g.read(g.page(index)).is_some());
    }
    // The first write to a page that is no longer shared.
    assert_eq!(g.asks(&[own(g.page(38), 1, 38 * PAGE, BOTH)]), 0);
    assert_eq!(g.read(g.page(38)), Some([2; 8]));
    assert!(g.write(g.page(38), [4; 8]) && !g.write(g.page(36), [4; 8]));
}

/// Memory that a program reads before it writes it reads as zeros and is not written, and the first
/// write there finds a page of the program's own, all with nothing asked of the process.
#[test]
fn nfr1_memory_that_is_read_before_it_is_written_asks_nothing_of_the_process() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    // The addresses are looked after from here on.
    g.asks(&[own(g.page(3), 1, 0, BOTH)]);
    let zeros = |guest| Change::Map {
        guest,
        pages: 1,
        at: ZEROS,
        access: Access::READ,
    };
    let unmap = |guest, pages| Change::Unmap { guest, pages };
    let (first, second) = (g.page(4), g.page(5));
    assert_eq!(g.asks_still(&[zeros(first), zeros(second)]), 0);
    assert_eq!([g.read(first), g.read(second)], [Some([0; 8]); 2]);
    assert!(!g.write(first, [1; 8]) && !g.write(second, [1; 8]));
    assert_eq!(g.space.lookup(first), Some((ZEROS, Access::READ)));

    // The first write to one of them.
    let write = [unmap(first, 1), own(first, 1, PAGE, BOTH)];
    assert_eq!(g.asks(&write), 0);
    assert_eq!(g.read(first), Some([0; 8]));
    assert!(g.write(first, [7; 8]) && !g.write(second, [7; 8]));
    assert_eq!(g.read(first), Some([7; 8]));
    // Both go, and nothing is left of either.
    let drop = Change::Drop {
        pages: 1,
        at: PAGE,
        own: PAGE,
    };
    assert_eq!(g.asks(&[unmap(first, 1), drop]), 1);
    assert_eq!(g.asks(&[unmap(second, 1)]), 1);
    assert_eq!([g.read(first), g.read(second)], [None; 2]);
    assert_eq!(g.asks_still(&[zeros(first)]), 0);
    assert_eq!(g.read(first), Some([0; 8]));

    // While other code of the process may run, the page is the pool's.
    assert_ne!(g.asks(&[zeros(second)]), 0);
    assert_eq!(g.read(second), Some([0; 8]));
    assert!(!g.write(second, [1; 8]));
    // With another right than to be read it is as any other page.
    let runs = Access {
        execute: true,
        ..Access::READ
    };
    let run = Change::Map {
        guest: first,
        pages: 1,
        at: ZEROS,
        access: runs,
    };
    g.asks_still(&[run]);
    assert_eq!(g.read(first), Some([0; 8]));
    assert!(!g.write(first, [1; 8]));
    g.asks_still(&[unmap(first, 1)]);
    assert_eq!(g.read(first), None);
    let mut pool = [1; 8];
    g.pool.read(ZEROS, &mut pool).unwrap();
    assert_eq!(pool, [0; 8]);
}

/// A collector of garbage moves what it keeps: each copy is there with what its page held, wherever that
/// was, and the process is asked for nothing where its memory is changed from outside.
#[test]
fn nfr4_a_copy_of_a_page_asks_nothing_of_the_process() {
    let lets = host_lets();
    for looked in [false, true] {
        let mut g = guest(looked);
        let copy = |at: u64, from: u64| Change::Copy {
            at: at * PAGE,
            from: from * PAGE,
        };
        let (from, to) = (g.page(3), g.page(4));
        g.asks(&[own(from, 1, 0, BOTH)]);
        assert!(g.write(from, [7; 8]));
        // One that is made goes on to be copied before anything of the process's ran.
        let copies = [
            copy(1, 0),
            own(to, 1, PAGE, BOTH),
            copy(2, 1),
            own(g.page(5), 1, 2 * PAGE, BOTH),
        ];
        let asked = g.asks(&copies);
        assert!(asked == 0 || !looked || lets.is_none(), "{asked} calls");
        assert!(g.write(from, [8; 8]));
        assert_eq!([g.read(to), g.read(g.page(5))], [Some([7; 8]); 2]);
        assert!(g.write(to, [9; 8]));
        assert_eq!(g.read(g.page(5)), Some([7; 8]));

        // The copy takes the place of the page itself, and may only be read.
        g.asks(&[copy(6, 0), own(from, 1, 6 * PAGE, Access::READ)]);
        assert_eq!(g.read(from), Some([8; 8]));
        assert!(!g.write(from, [1; 8]));
        // That sent the page onto its place, where it is copied from. What the page has goes after.
        let drop = Change::Drop {
            pages: 1,
            at: 0,
            own: 0,
        };
        g.asks(&[copy(8, 0), own(g.page(8), 1, 8 * PAGE, BOTH), drop]);
        assert_eq!(g.read(g.page(8)), Some([8; 8]));
        // One that is not mapped is on its place too, and one of a page that never was is zeros.
        g.asks(&[copy(9, 8), copy(10, 40)]);
        assert!(g.write(g.page(8), [1; 8]));
        let nine = own(g.page(9), 1, 9 * PAGE, BOTH);
        g.asks(&[nine, own(g.page(10), 1, 10 * PAGE, BOTH)]);
        assert_eq!(g.read(g.page(9)), Some([8; 8]));
        assert_eq!(g.read(g.page(10)), Some([0; 8]));
    }
}

/// Eight pages side by side whose places in the pool are not, each with its own number in it.
fn apart(g: &mut Guest) -> [Change; 8] {
    let places = [30, 9, 22, 3, 41, 17, 12, 36];
    let pages =
        std::array::from_fn(|index| own(g.page(20 + index as u64), 1, places[index] * PAGE, BOTH));
    g.asks(&pages);
    for index in 0..8 {
        assert!(g.write(g.page(20 + index), [index as u8 + 1; 8]));
    }
    pages
}

/// The page that `mapped` maps is free.
fn frees(mapped: &Change) -> Change {
    let Change::MapOwn { at, .. } = *mapped else {
        panic!("it maps no page of the process's own: {mapped:?}");
    };
    Change::Drop {
        pages: 1,
        at,
        own: at,
    }
}

/// A collector of garbage gives back what it moved everything out of. The kernel takes many addresses away at
/// once and then says page by page which are free, as their places in the pool lie apart. They go together, in
/// whatever order that is said, and with the addresses where it comes with them.
#[test]
fn nfr4_pages_that_lie_apart_in_the_pool_go_together() {
    for looked in [false, true] {
        for (order, most) in [([0, 1, 2, 3, 4, 5, 6, 7], 1), ([7, 6, 5, 4, 3, 2, 1, 0], 2)] {
            for at_once in [true, false] {
                let mut g = guest(looked);
                let pages = apart(&mut g);
                let gone = Change::Unmap {
                    guest: g.page(20),
                    pages: 8,
                };
                let free = order.map(|index: usize| frees(&pages[index]));
                let asked = match at_once {
                    true => {
                        let all: Vec<Change> = [gone].into_iter().chain(free).collect();
                        g.asks(&all)
                    }
                    false => {
                        let first = g.asks(&[gone]);
                        assert!(first == 1, "{first} calls to keep them out of reach");
                        first + g.asks(&free) - 1
                    }
                };
                // Where the host looks after the addresses, they are given back and made ready as well.
                let most = if looked { 4 } else { most };
                assert!(asked <= most, "{asked} calls: {looked} {order:?} {at_once}");
                for index in 19..29 {
                    assert_eq!(g.read(g.page(index)), None, "page {index}");
                }
                g.asks(&pages);
                for index in 20..28 {
                    assert_eq!(g.read(g.page(index)), Some([0; 8]), "page {index}");
                }
            }
        }
    }
}

/// Of the pages whose addresses go, those that are not free yet keep what is in them, also when a page that is
/// free is in between.
#[test]
fn nfr4_a_page_that_is_kept_among_those_that_go_has_its_bytes() {
    for looked in [false, true] {
        for free in [&[0, 1, 2][..], &[1, 2, 5], &[7], &[3, 0]] {
            let mut g = guest(looked);
            let pages = apart(&mut g);
            let gone = Change::Unmap {
                guest: g.page(20),
                pages: 8,
            };
            let frees = free.iter().map(|&index| frees(&pages[index]));
            let changes: Vec<Change> = [gone].into_iter().chain(frees).collect();
            g.asks(&changes);
            for index in 20..28 {
                assert_eq!(g.read(g.page(index)), None, "page {index}");
            }
            g.asks(&pages);
            for index in 0..8 {
                let kept = if free.contains(&index) {
                    0
                } else {
                    index as u8 + 1
                };
                let found = g.read(g.page(20 + index as u64));
                assert_eq!(found, Some([kept; 8]), "page {index}, free {free:?}");
            }
        }
    }
}

/// A pass that ends with an error leaves nothing for the next one, whatever it had still to ask for.
#[test]
fn nfr5_a_pass_that_failed_leaves_nothing_to_the_next() {
    // It names a page behind the pool's end.
    let wrong = own(GUEST, 1, POOL, BOTH);
    for left in 0..4 {
        let mut g = guest(false);
        let pages = apart(&mut g);
        let gone = Change::Unmap {
            guest: g.page(20),
            pages: 8,
        };
        let Change::MapOwn { at, .. } = pages[0] else {
            panic!("it maps a page");
        };
        let before = match left {
            // Addresses that go, pages that are free there, and one that is to move.
            0 => vec![gone],
            1 => vec![gone, frees(&pages[3]), frees(&pages[4])],
            2 => vec![gone, own(g.page(40), 1, at, BOTH)],
            _ => vec![Change::Copy {
                at: 45 * PAGE,
                from: at,
            }],
        };
        let all: Vec<Change> = before.iter().copied().chain([wrong]).collect();
        g.space.apply(&all).unwrap_err();
        assert_eq!(g.asks(&[]), 0, "after {before:?}");
    }
}

/// A program moves many of its pages at once, as a collector of garbage does before it begins. They are moved
/// together, wherever in the pool they are, and also by less than there are of them.
#[test]
fn nfr4_pages_that_lie_apart_in_the_pool_move_together() {
    for looked in [false, true] {
        for by in [12, 1, 3, 8] {
            let mut g = guest(looked);
            let pages = apart(&mut g);
            let gone = Change::Unmap {
                guest: g.page(20),
                pages: 8,
            };
            let moved = pages.map(|page| match page {
                Change::MapOwn { guest, at, .. } => own(guest + by * PAGE, 1, at, BOTH),
                other => other,
            });
            let changes: Vec<Change> = [gone].into_iter().chain(moved).collect();
            let asked = g.asks(&changes);
            if by >= 8 && !looked {
                // Kept out of reach, moved, nothing left there, and to be written again.
                assert!(asked <= 4, "{asked} calls to move them by {by}");
            }
            for index in 0..8 {
                let (from, to) = (g.page(20 + index), g.page(20 + index + by));
                assert_eq!(
                    g.read(to),
                    Some([index as u8 + 1; 8]),
                    "page {index} by {by}"
                );
                assert!(g.write(to, [index as u8 + 9; 8]));
                if index < by {
                    assert_eq!(g.read(from), None, "page {index} by {by}");
                }
            }
        }
    }
}

/// The first write to a page that another process shares finds a copy in its place, and the page itself is
/// kept for the other one. The process is asked for the places those are kept at, once for many.
#[test]
fn nfr1_the_first_write_to_a_shared_page_asks_nothing_of_the_process() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    let pages: Vec<u64> = (0..6).map(|index| g.page(3 + index)).collect();
    for (index, &at) in (0u8..).zip(&pages) {
        g.space
            .apply([own(at, 1, u64::from(index) * PAGE, BOTH)])
            .unwrap();
        assert!(g.write(at, [index + 1; 8]));
    }
    let shares = Change::ReadOnly {
        guest: g.page(0),
        pages: GUEST / PAGE,
    };
    assert_eq!(g.asks(&[shares]), 0);
    let writes = |index: u64, access| {
        let at = (20 + index) * PAGE;
        [
            Change::Copy {
                at,
                from: index * PAGE,
            },
            Change::Unmap {
                guest: pages[index as usize],
                pages: 1,
            },
            own(pages[index as usize], 1, at, access),
        ]
    };
    assert_ne!(g.asks(&writes(0, BOTH)), 0, "the places are not there yet");
    for index in 1..5 {
        assert_eq!(g.asks(&writes(index, BOTH)), 0, "page {index}");
    }
    assert_eq!(g.asks(&writes(5, Access::READ)), 0);
    assert!(!g.write(pages[5], [9; 8]));
    for index in 0..5u8 {
        let at = pages[usize::from(index)];
        assert_eq!(g.read(at), Some([index + 1; 8]));
        assert!(g.write(at, [50 + index; 8]));
    }
    // What was shared is as it was, wherever it goes next and whatever may be done with it there.
    for (index, access) in [(0u8, BOTH), (1, Access::READ)] {
        let to = g.page(40 + u64::from(index));
        g.space
            .apply([own(to, 1, u64::from(index) * PAGE, access)])
            .unwrap();
        assert_eq!(g.read(to), Some([index + 1; 8]));
        assert_eq!(g.write(to, [index + 1; 8]), access.write);
        assert_eq!(g.read(pages[usize::from(index)]), Some([50 + index; 8]));
    }
    // One that went leaves its place for another.
    let drop = Change::Drop {
        pages: 1,
        at: 2 * PAGE,
        own: 2 * PAGE,
    };
    assert_eq!(g.asks(&[drop]), 1);
    let again = [
        own(g.page(60), 1, 2 * PAGE, Access::READ),
        Change::Copy {
            at: 30 * PAGE,
            from: 2 * PAGE,
        },
        own(g.page(60), 1, 30 * PAGE, BOTH),
    ];
    assert_eq!(g.asks(&again), 0);
    assert_eq!(g.read(g.page(60)), Some([0; 8]));
}

/// The one thread of a process, which takes pages away before its code runs on.
#[derive(Default)]
struct Lone(std::sync::Mutex<Option<(u64, u64)>>);

impl Lone {
    /// Its code runs on.
    fn runs(&self) -> bool {
        let Some((at, len)) = self.0.lock().unwrap().take() else {
            return false;
        };
        // SAFETY: the pages are the test's guest's.
        let done = unsafe { libc::madvise(at as *mut _, len as usize, libc::MADV_DONTNEED) };
        assert_eq!(done, 0);
        true
    }
}

impl Empties for Lone {
    fn empties(&self, at: u64, len: u64) -> bool {
        let mut goes = self.0.lock().unwrap();
        let free = goes.is_none();
        if free {
            *goes = Some((at, len));
        }
        free
    }

    fn takes_back(&self) -> Result<bool> {
        Ok(self.0.lock().unwrap().take().is_some())
    }
}

/// What a program lets go of its one thread takes away on its way back to the program, and no other is
/// asked. Something that comes to the same place before that finds it empty.
#[test]
fn nfr1_what_goes_from_a_lone_thread_asks_nothing_of_another() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    let thread = Arc::new(Lone::default());
    let (at, pages) = (g.page(3), 3);
    let goes = [
        Change::Unmap { guest: at, pages },
        Change::Drop {
            pages,
            at: 0,
            own: 0,
        },
    ];
    let by = |g: &mut Guest, changes: &[Change]| {
        g.space.calls().goes_by(Some(thread.clone()));
        let asked = g.asks_still(changes);
        g.space.calls().goes_by(None);
        asked
    };
    g.asks(&[own(at, pages, 0, BOTH)]);
    for round in 1..=3u8 {
        assert!(g.write(g.page(5), [round; 8]));
        assert_eq!(by(&mut g, &goes), 0);
        assert!(thread.runs());
        assert_eq!([3, 4, 5].map(|page| g.read(g.page(page))), [None; 3]);
        assert_eq!(by(&mut g, &[own(at, pages, 0, BOTH)]), 0);
        assert_eq!(g.read(g.page(5)), Some([0; 8]));
    }
    // Another change of the same pass, or the next one, brings something there.
    assert!(g.write(at, [7; 8]));
    let again = own(at, 1, 9 * PAGE, BOTH);
    by(&mut g, &[goes[0], goes[1], again]);
    assert_eq!(g.read(at), Some([0; 8]));
    assert!(g.write(at, [8; 8]));
    thread.runs();
    assert_eq!(g.read(at), Some([8; 8]));
    let drop = Change::Drop {
        pages: 1,
        at: 9 * PAGE,
        own: 9 * PAGE,
    };
    assert_eq!(by(&mut g, &[drop]), 0);
    assert_ne!(g.asks(&[own(at, 1, 10 * PAGE, BOTH)]), 0);
    assert_eq!(g.read(at), Some([0; 8]));
    assert!(!thread.runs());
    // Nothing of it is left either when the program makes place for the next one.
    let drop = Change::Drop {
        pages: 1,
        at: 10 * PAGE,
        own: 10 * PAGE,
    };
    assert_eq!(by(&mut g, &[drop]), 0);
    g.space.clear().unwrap();
    assert!(!thread.runs());
    assert_eq!(g.read(at), None);
}

/// What a program with several threads lets go of is gone at once, without the process: its pages wait
/// somewhere else for it to give them back. Where the host moves none, the process does it all.
#[test]
fn nfr1_what_goes_from_a_program_with_threads_waits_for_no_thread() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest_with(true, true);
    let place = g.space.room().away();
    let moves = offer().unwrap().moves();
    let (at, pages) = (g.page(3), 5);
    for round in 1..=40u8 {
        g.asks(&[own(at, pages, 0, BOTH)]);
        for page in 0..pages {
            assert_eq!(g.read(at + page * PAGE), Some([0; 8]), "round {round}");
            assert!(g.write(at + page * PAGE, [round; 8]));
        }
        g.asks(&[
            Change::Unmap { guest: at, pages },
            Change::Drop {
                pages,
                at: 0,
                own: 0,
            },
        ]);
        for page in 0..pages {
            assert_eq!(g.read(at + page * PAGE), None, "round {round}");
        }
        let from = g.emptied.load(Ordering::Relaxed);
        assert_eq!(from == place.start, moves, "round {round}");
        assert_eq!(g.read(place.start), None);
    }
}

/// Pages that came to their place with the process's help lose the right to be written without it, as when
/// the program forks.
#[test]
fn nfr1_a_fork_asks_nothing_for_pages_that_were_moved() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    // It is taken from its place and goes to another one, which the process does.
    let (first, second) = (g.page(3), g.page(60));
    g.asks(&[own(first, 1, 0, BOTH)]);
    assert!(g.write(first, [7; 8]));
    g.asks(&[Change::Unmap {
        guest: first,
        pages: 1,
    }]);
    assert_ne!(g.asks(&[own(second, 1, 0, BOTH)]), 0);
    let all = Change::ReadOnly {
        guest: g.page(0),
        pages: GUEST / PAGE,
    };
    assert_eq!(g.asks(&[all]), 0);
    assert_eq!(g.read(second), Some([7; 8]));
    assert!(!g.write(second, [1; 8]));
    assert_eq!(g.asks(&[own(second, 1, 0, BOTH)]), 0);
    assert!(g.write(second, [2; 8]));
}

/// A page that no thread touched yet, where the process was asked for it, is zeros still once the program
/// forked, and so is a copy of it.
#[test]
fn nfr1_a_page_that_nobody_touched_is_zeros_after_a_fork() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    // Between these is too little to be looked after.
    for index in [3, 10] {
        let beside = Change::Map {
            guest: g.page(index),
            pages: 1,
            at: (40 + index % 3) * PAGE,
            access: BOTH,
        };
        g.asks(&[beside]);
    }
    let first = g.page(5);
    assert_ne!(g.asks(&[own(first, 3, 0, BOTH)]), 0);
    assert!(g.write(g.page(6), [7; 8]));
    let all = Change::ReadOnly {
        guest: first,
        pages: 3,
    };
    assert_eq!(g.asks(&[all]), 0);
    let copy = Change::Copy {
        at: 20 * PAGE,
        from: 2 * PAGE,
    };
    g.asks(&[copy, own(g.page(60), 1, 20 * PAGE, BOTH)]);
    assert_eq!(g.read(g.page(60)), Some([0; 8]));
    for (index, has) in [(5, 0), (6, 7), (7, 0)] {
        assert_eq!(g.read(g.page(index)), Some([has; 8]));
        assert!(!g.write(g.page(index), [1; 8]));
    }
    assert_eq!(g.asks(&[own(first, 3, 0, BOTH)]), 0);
    assert!(g.write(first, [2; 8]));
}

/// How many of the host's mappings lie among the guest's addresses.
fn mappings(g: &Guest) -> usize {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let ends = |line: &str| -> (u64, u64) {
        let (from, to) = line.split_once(' ').unwrap().0.split_once('-').unwrap();
        let number = |it| u64::from_str_radix(it, 16).unwrap();
        (number(from), number(to))
    };
    (maps.lines().map(ends))
        .filter(|&(from, to)| from < g.at + GUEST && to > g.at)
        .count()
}

/// Which of the `pages` pages from `at` the host has memory or its page of zeros at.
fn there(at: u64, pages: u64) -> Vec<bool> {
    let mut is = vec![0u8; pages as usize];
    // SAFETY: the call writes a byte for each page.
    let done = unsafe { libc::mincore(at as *mut _, (pages * PAGE) as usize, is.as_mut_ptr()) };
    assert_eq!(done, 0);
    is.into_iter().map(|it| it & 1 != 0).collect()
}

/// A guest with 32 new pages that came at once from its page 16 on, the pool's first. It wrote to the third.
fn guest_with_run() -> (Guest, u64) {
    let mut g = guest(true);
    let at = g.page(16);
    // The addresses are looked after from here on.
    g.asks(&[own(g.page(80), 1, 40 * PAGE, BOTH)]);
    assert_eq!(g.asks(&[own(at, 32, 0, BOTH)]), 0);
    assert_eq!(there(at, 32), [false; 32], "nothing touched them");
    assert!(g.write(at + 2 * PAGE, [7; 8]));
    (g, at)
}

/// New pages that come many at a time are the host's to fill, and take memory where they are touched. A fork
/// finds each of them there, touched or not, and none that can be written.
#[test]
fn nfr1_a_fork_finds_the_pages_of_a_run_that_nobody_touched() {
    if host_lets() != Some(true) {
        return;
    }
    let (mut g, at) = guest_with_run();
    let shares = Change::ReadOnly {
        guest: g.page(0),
        pages: GUEST / PAGE,
    };
    assert_eq!(g.asks(&[shares]), 0);
    for page in 0..32 {
        let has = if page == 2 { [7; 8] } else { [0; 8] };
        assert!(!g.write(at + page * PAGE, [1; 8]), "page {page}");
        assert_eq!(g.read(at + page * PAGE), Some(has), "page {page}");
    }
    // The first write after it to one that was touched, and to one that was not.
    for (index, copy) in [(2, 33), (9, 34)] {
        let page = at + index * PAGE;
        let before = g.read(page);
        g.asks(&[
            Change::Copy {
                at: copy * PAGE,
                from: index * PAGE,
            },
            Change::Unmap {
                guest: page,
                pages: 1,
            },
            own(page, 1, copy * PAGE, BOTH),
        ]);
        assert_eq!(g.read(page), before);
        assert!(g.write(page, [9; 8]));
        let shared = g.space.room().shelf(index * PAGE);
        assert_eq!(g.read(shared), before, "what the other process has");
    }
    assert!(!g.write(at + 10 * PAGE, [1; 8]));
}

/// The rights of a part of such pages change as those of any, and the rest stays as it was.
#[test]
fn nfr1_a_run_that_nobody_touched_takes_other_rights() {
    if host_lets() != Some(true) {
        return;
    }
    let (mut g, at) = guest_with_run();
    let part = at + 8 * PAGE;
    assert_eq!(g.asks(&[own(part, 8, 8 * PAGE, Access::READ)]), 0);
    for page in 0..32 {
        let read_only = (8..16).contains(&page);
        assert!(g.read(at + page * PAGE).is_some(), "page {page}");
        assert_eq!(g.write(at + page * PAGE, [page as u8; 8]), !read_only);
    }
    assert_eq!(g.asks(&[own(part, 8, 8 * PAGE, BOTH)]), 0);
    assert!(g.write(part, [1; 8]) && g.write(part + 7 * PAGE, [1; 8]));
    // Kept with no access for a while, and back.
    let away = Change::Unmap {
        guest: at,
        pages: 32,
    };
    g.asks(&[away]);
    for page in 0..32 {
        assert_eq!(g.read(at + page * PAGE), None, "page {page}");
    }
    g.asks(&[own(at, 32, 0, BOTH)]);
    assert_eq!(g.read(at + 20 * PAGE), Some([20; 8]));
    assert_eq!(g.read(part), Some([1; 8]));
}

/// What of such pages goes is gone, touched or not: a touch after that is one of nothing, and the next pages
/// there are new ones. The host has no more mappings for it in the end than before.
#[test]
fn nfr1_a_run_that_went_leaves_nothing_that_the_host_fills() {
    if host_lets() != Some(true) {
        return;
    }
    let (mut g, at) = guest_with_run();
    println!("mappings with one run: {}", mappings(&g));
    let goes = |guest: u64, pages: u64, at: u64| {
        [
            Change::Unmap { guest, pages },
            Change::Drop { pages, at, own: at },
        ]
    };
    // From the middle first.
    g.asks(&goes(at + 8 * PAGE, 8, 8 * PAGE));
    println!("... and a part of it gone: {}", mappings(&g));
    for page in 0..32 {
        let gone = (8..16).contains(&page);
        assert_eq!(g.write(at + page * PAGE, [3; 8]), !gone, "page {page}");
        assert_eq!(g.read(at + page * PAGE).is_none(), gone, "page {page}");
    }
    g.asks(&goes(at, 8, 0));
    g.asks(&goes(at + 16 * PAGE, 16, 16 * PAGE));
    for page in 0..32 {
        assert_eq!(g.read(at + page * PAGE), None, "page {page}");
        assert!(!g.write(at + page * PAGE, [3; 8]), "page {page}");
    }
    let empty = mappings(&g);
    println!("... and all of it gone: {empty}");
    for round in 0..8 {
        assert_eq!(g.asks(&[own(at, 32, 0, BOTH)]), 0);
        assert_eq!(g.read(at + 5 * PAGE), Some([0; 8]), "round {round}");
        assert!(g.write(at + 5 * PAGE, [round; 8]));
        g.asks(&goes(at, 32, 0));
        assert!(!g.write(at + 6 * PAGE, [3; 8]));
        let now = mappings(&g);
        assert!(now <= empty + 1, "{now} after {empty}, round {round}");
    }
}

/// A place that a page was moved away from is as before once another page came and went there: the process is
/// asked no more for what comes next.
#[test]
fn nfr1_a_place_that_a_page_left_is_looked_after_again() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    let (here, there) = (g.page(3), g.page(60));
    let unmap = |guest| Change::Unmap { guest, pages: 1 };
    g.asks(&[own(here, 1, 0, BOTH)]);
    assert!(g.write(here, [7; 8]));
    g.asks(&[unmap(here)]);
    g.asks(&[own(there, 1, 0, BOTH)]);
    assert_eq!([g.read(here), g.read(there)], [None, Some([7; 8])]);
    g.asks(&[own(here, 1, PAGE, BOTH)]);
    assert_eq!(g.read(here), Some([0; 8]));
    assert!(g.write(here, [8; 8]));
    for (guest, at) in [(here, PAGE), (there, 0)] {
        let drop = Change::Drop {
            pages: 1,
            at,
            own: at,
        };
        assert_eq!(g.asks(&[unmap(guest), drop]), 1);
        assert_eq!(g.read(guest), None);
        assert_eq!(g.asks(&[own(guest, 1, 5 * PAGE + at, BOTH)]), 0);
        assert_eq!(g.read(guest), Some([0; 8]));
    }
}

/// A page that comes back to the place it was first at leaves everything beside it as it was: nothing is
/// there where the kernel has nothing, and other pages still come there.
#[test]
fn nfr1_a_page_that_comes_back_to_its_place_leaves_the_others_looked_after() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    let (first, second) = (g.page(3), g.page(40));
    let unmap = |guest| Change::Unmap { guest, pages: 1 };
    let shares = |g: &Guest| Change::ReadOnly {
        guest: g.page(0),
        pages: GUEST / PAGE,
    };
    let copy = |at: u64, from: u64| Change::Copy {
        at: at * PAGE,
        from: from * PAGE,
    };
    g.asks(&[own(first, 1, 2 * PAGE, BOTH)]);
    assert!(g.write(first, [7; 8]));
    // The first write after a fork has one with its bytes come to the page's place.
    g.asks(&[shares(&g)]);
    g.asks(&[copy(20, 2), unmap(first), own(first, 1, 20 * PAGE, BOTH)]);
    // It goes to the program, which forks, and something else comes there: it is back on its place.
    g.asks(&[own(second, 1, 2 * PAGE, BOTH)]);
    g.asks(&[shares(&g)]);
    g.asks(&[own(second, 1, 2 * PAGE, BOTH)]);
    assert!(g.write(second, [8; 8]));
    g.asks(&[own(second, 1, 5 * PAGE, BOTH)]);
    let room = g.space.room();
    assert_eq!(g.read(room.shelf(2 * PAGE)), Some([8; 8]));
    for other in [1, 3, 25] {
        assert_eq!(g.read(room.shelf(other * PAGE)), None, "place {other}");
    }
    assert_eq!(g.read(second), Some([0; 8]));
    // Others come to their places as before.
    g.asks(&[own(g.page(6), 1, 6 * PAGE, BOTH)]);
    assert!(g.write(g.page(6), [9; 8]));
    g.asks(&[shares(&g)]);
    let at = g.page(6);
    g.asks(&[copy(21, 6), unmap(at), own(at, 1, 21 * PAGE, BOTH)]);
    assert_eq!(g.read(room.shelf(6 * PAGE)), Some([9; 8]));

    // The same among the guest's own addresses.
    let (here, there) = (g.page(50), g.page(70));
    g.asks(&[own(here, 1, 30 * PAGE, BOTH)]);
    assert!(g.write(here, [6; 8]));
    for to in [there, here, there, here] {
        let from = if to == here { there } else { here };
        g.asks(&[unmap(from)]);
        g.asks(&[own(to, 1, 30 * PAGE, BOTH)]);
        g.asks(&[shares(&g)]);
        g.asks(&[own(to, 1, 30 * PAGE, BOTH)]);
        assert_eq!(g.read(to), Some([6; 8]));
        for beside in [here - PAGE, here + PAGE, there - PAGE, there + PAGE] {
            assert_eq!(g.read(beside), None, "{beside:#x}");
        }
    }
    g.asks(&[own(here + PAGE, 1, 31 * PAGE, BOTH)]);
    assert_eq!(g.read(here + PAGE), Some([0; 8]));
}

/// The page that a program touched and those that come with it lie apart in the pool, and are one run of new
/// pages all the same: they are left to the host together, and a change of their rights finds all of them.
#[test]
fn nfr1_new_pages_that_come_in_two_parts_are_left_to_the_host_as_one() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    let at = g.page(16);
    let before = mappings(&g);
    // The first call of the process looks after what is around.
    g.asks(&[own(at, 1, 40 * PAGE, BOTH), own(at + PAGE, 15, 0, BOTH)]);
    println!(
        "mappings before {before}, and with the run {}",
        mappings(&g)
    );
    let mut entries = [1u8; 16];
    // SAFETY: the pages are this process's, and the call writes a byte for each.
    let told = unsafe { libc::mincore(at as *mut _, 16 * PAGE as usize, entries.as_mut_ptr()) };
    assert_eq!(told, 0);
    assert_eq!(entries.map(|it| it & 1), [0; 16], "nobody touched one");
    assert!(g.write(at + 3 * PAGE, [3; 8]));
    for page in 0..16 {
        let wanted = if page == 3 { [3; 8] } else { [0; 8] };
        assert_eq!(g.read(at + page * PAGE), Some(wanted), "page {page}");
    }
    let read_only = [
        own(at, 1, 40 * PAGE, Access::READ),
        own(at + PAGE, 15, 0, Access::READ),
    ];
    g.asks(&read_only);
    for page in 0..16 {
        assert!(!g.write(at + page * PAGE, [9; 8]), "page {page}");
    }
    assert_eq!(g.read(at + 3 * PAGE), Some([3; 8]));
    // Fewer than are worth it come as before.
    let few = g.page(60);
    g.asks(&[
        own(few, 1, 41 * PAGE, BOTH),
        own(few + PAGE, 3, 20 * PAGE, BOTH),
    ]);
    for page in 0..4 {
        assert!(g.write(few + page * PAGE, [page as u8; 8]));
    }
}

/// The first write after a fork has a copy come beside a page that was away and is back where it was first. The
/// page it is of is on its place by then.
#[test]
fn nfr5_a_copy_comes_beside_a_page_that_came_back_to_its_place() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    let (here, there, other) = (g.page(50), g.page(70), g.page(3));
    let unmap = |guest| Change::Unmap { guest, pages: 1 };
    let shares = Change::ReadOnly {
        guest: g.page(0),
        pages: GUEST / PAGE,
    };
    // What is copied later. Something else comes where it was.
    g.asks(&[own(other, 1, 2 * PAGE, BOTH)]);
    assert!(g.write(other, [7; 8]));
    g.asks(&[own(other, 1, 5 * PAGE, BOTH)]);
    // Looked after where it came to, which the change of its rights has done, and moved back.
    g.asks(&[own(here, 1, 30 * PAGE, BOTH)]);
    assert!(g.write(here, [6; 8]));
    for (from, to) in [(here, there), (there, here), (here, there), (there, here)] {
        g.asks(&[unmap(from)]);
        g.asks(&[own(to, 1, 30 * PAGE, BOTH)]);
        g.asks(&[shares]);
        g.asks(&[own(to, 1, 30 * PAGE, BOTH)]);
    }
    for (beside, at) in [(here + PAGE, 22), (here - PAGE, 23)] {
        let copy = Change::Copy {
            at: at * PAGE,
            from: 2 * PAGE,
        };
        g.asks(&[copy, own(beside, 1, at * PAGE, BOTH)]);
        assert_eq!(g.read(beside), Some([7; 8]), "{beside:#x}");
        assert!(g.write(beside, [at as u8; 8]));
    }
    assert_eq!(g.read(here), Some([6; 8]));
    assert_eq!(g.read(g.space.room().shelf(2 * PAGE)), Some([7; 8]));
}

/// Two threads write to a page they share at the same time, and the kernel copies it for each. The copies' places
/// lie side by side, and each has what the page held: also the one that is mapped, whichever that is.
#[test]
fn nfr5_two_copies_of_one_page_whose_places_lie_side_by_side_both_have_its_bytes() {
    let lets = host_lets();
    for looked in [false, true] {
        for mapped in [20, 21] {
            let mut g = guest(looked);
            let (at, other) = (g.page(3), g.page(4));
            g.asks(&[own(at, 1, 0, BOTH), own(other, 1, 5 * PAGE, BOTH)]);
            assert!(g.write(at, [7; 8]) && g.write(other, [6; 8]));
            let copy = |to: u64, from: u64| Change::Copy {
                at: to * PAGE,
                from,
            };
            let unmap = |guest| Change::Unmap { guest, pages: 1 };
            // The places around are looked after from here on.
            g.asks(&[
                own(at, 1, 0, Access::READ),
                own(other, 1, 5 * PAGE, Access::READ),
                copy(30, 5 * PAGE),
                unmap(other),
                own(other, 1, 30 * PAGE, BOTH),
            ]);
            g.asks(&[copy(20, 0), copy(21, 0), unmap(at)]);
            g.asks(&[own(at, 1, mapped * PAGE, BOTH)]);
            assert_eq!(g.read(at), Some([7; 8]), "changed from outside: {lets:?}");
            assert!(g.write(at, [8; 8]));
            let left = g.space.room().shelf((41 - mapped) * PAGE);
            assert_eq!(g.read(left), Some([7; 8]));
        }
    }
}

/// Whoever reads an address in the moment before it is looked after has the host put a page there. The first
/// page of the guest's comes there all the same, and is its own.
#[test]
fn nfr5_a_page_that_came_before_its_address_was_looked_after_is_in_nobodys_way() {
    if host_lets() != Some(true) {
        return;
    }
    let zeros = |guest| Change::Map {
        guest,
        pages: 1,
        at: ZEROS,
        access: Access::READ,
    };
    for write in [false, true] {
        let mut g = guest(true);
        let at = g.page(3);
        g.read_soon.store(at, Ordering::Relaxed);
        g.asks_still(&[match write {
            true => own(at, 1, 0, BOTH),
            false => zeros(at),
        }]);
        assert_eq!(g.read_soon.load(Ordering::Relaxed), 0, "it was read before");
        assert_eq!(g.read(at), Some([0; 8]));
        assert_eq!(g.write(at, [7; 8]), write);
        // Nothing came to be where the guest has nothing.
        assert_eq!(g.read(at + PAGE), None);
    }
}

/// The kernel's process looks for a page on its place first, at any time: while the places are made ready
/// for another page, it finds nothing there and leaves nothing, whether the program's code runs or not.
#[test]
fn nfr1_a_place_without_its_page_is_bare_while_others_are_made_ready() {
    if host_lets() != Some(true) {
        return;
    }
    let mut g = guest(true);
    let at = g.page(3);
    g.asks(&[own(at, 1, 0, BOTH)]);
    assert!(g.write(at, [7; 8]));
    g.asks(&[own(at, 1, 0, Access::READ)]);
    let other = g.space.room().shelf(25 * PAGE);
    g.bare.store(other, Ordering::Relaxed);
    let copy = Change::Copy {
        at: 20 * PAGE,
        from: 0,
    };
    let unmap = Change::Unmap {
        guest: at,
        pages: 1,
    };
    assert_ne!(
        g.asks_still(&[copy, unmap, own(at, 1, 20 * PAGE, BOTH)]),
        0,
        "the places are not there yet"
    );
    assert_eq!(g.read(at), Some([7; 8]));
    assert_eq!(g.read(other), None);
}

/// A process that was just started may not run yet, and its first thread's pages wait for none of it.
#[test]
fn nfr1_way_is_made_with_nothing_asked_of_a_process_that_has_nothing_there() {
    /// Fails when it is waited for.
    struct Starts;
    impl Calls for Starts {
        fn map(&mut self, _: u64, _: u64, _: Access, _: Shows) -> Result<()> {
            Ok(())
        }
        fn protect(&mut self, _: u64, _: u64, _: Access) -> Result<()> {
            Ok(())
        }
        fn move_pages(&mut self, _: u64, _: u64, _: u64) -> Result<()> {
            Ok(())
        }
        fn empty(&mut self, _: u64, _: u64) -> Result<()> {
            Ok(())
        }
        fn save(&mut self, _: u64, _: u64, _: u64) -> Result<()> {
            Ok(())
        }
        fn load(&mut self, _: u64, _: u64, _: u64) -> Result<()> {
            Ok(())
        }
        fn read(&mut self, _: u64, _: &mut [u8]) -> Result<()> {
            Err(Error::other("waited for"))
        }
        fn copy(&mut self, _: u64, _: u64) -> Result<()> {
            Err(Error::other("waited for"))
        }
        fn zero(&mut self, _: u64, _: u64) -> Result<()> {
            Ok(())
        }
        fn give_file(&mut self, _: u32, _: RawFd) -> Result<()> {
            Ok(())
        }
        fn take_file(&mut self, _: u32) -> Result<()> {
            Ok(())
        }
        fn finish(&mut self) -> Result<()> {
            Err(Error::other("waited for"))
        }
    }
    let mut space = AddressSpace::new(Box::new(Starts), Room::new(GUEST * 4, POOL)).unwrap();
    space.make_way(8 * PAGE, 4).unwrap();
    space.keep(8 * PAGE, 4 * PAGE);
    let there = own(9 * PAGE, 1, 0, BOTH);
    let error = space.apply([there]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

/// A page that something else takes the place of, and one that goes for good, take one call to the host.
#[test]
fn nfr1_what_is_mapped_over_or_dropped_is_not_unmapped_first() {
    let mut g = guest(false);
    let at = g.page(3);
    let unmap = |pages| Change::Unmap { guest: at, pages };
    let drop = |pages, at| Change::Drop { pages, at, own: at };
    let shared = Change::Map {
        guest: at,
        pages: 1,
        at: 40 * PAGE,
        access: Access::READ,
    };
    g.pool.write(40 * PAGE, &[4; 8]).unwrap();
    assert_eq!(g.asks(&[shared]), 1);
    assert_eq!(g.read(at), Some([4; 8]));
    // The first write to a page that was only read.
    assert_eq!(g.asks(&[unmap(1), own(at, 1, 0, BOTH)]), 1);
    assert_eq!(g.read(at), Some([0; 8]));
    assert!(g.write(at, [7; 8]));
    assert_eq!(g.asks(&[unmap(1), drop(1, 0)]), 1);
    assert_eq!(g.read(at), None);
    assert_eq!(g.space.lookup(at), None);

    // Several at once, and the same places come back empty.
    assert_eq!(g.asks(&[own(at, 4, 0, BOTH)]), 1);
    assert!(g.write(g.page(6), [7; 8]));
    assert_eq!(g.asks(&[unmap(4), drop(4, 0)]), 1);
    assert_eq!(g.read(g.page(6)), None);
    g.space.apply([own(at, 4, 0, BOTH)]).unwrap();
    assert_eq!(g.read(g.page(6)), Some([0; 8]));

    // Not all of what is unmapped goes: the rest is kept for the kernel.
    assert!(g.write(at, [1; 8]) && g.write(g.page(4), [2; 8]));
    g.space.apply([unmap(4), drop(1, 0)]).unwrap();
    for page in 3..7 {
        assert_eq!(g.read(g.page(page)), None);
    }
    g.space.apply([own(g.page(4), 1, PAGE, BOTH)]).unwrap();
    assert_eq!(g.read(g.page(4)), Some([2; 8]));

    // Nor does another page's end take this one's bytes.
    g.space.apply([unmap(4), drop(1, 2 * PAGE)]).unwrap();
    g.space.apply([own(at, 1, PAGE, BOTH)]).unwrap();
    assert_eq!(g.read(at), Some([2; 8]));
}

/// Something that the process maps itself stays, whatever comes beside it.
#[test]
fn fr49_what_the_process_mapped_itself_is_left_alone() {
    let mut g = guest(true);
    let theirs = g.page(40);
    g.space.apply([own(g.page(41), 1, 0, BOTH)]).unwrap();
    for _ in 0..2 {
        g.space.make_way(theirs, 1).unwrap();
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
        let both = libc::PROT_READ | libc::PROT_WRITE;
        let len = PAGE as usize;
        // SAFETY: the page is the test's guest's.
        let made = unsafe { libc::mmap(theirs as *mut _, len, both, flags, -1, 0) };
        assert_eq!(made as u64, theirs);
        assert!(g.write(theirs, [5; 8]));
        g.space.apply([own(g.page(39), 1, PAGE, BOTH)]).unwrap();
        g.space.apply([own(g.page(20), 1, 2 * PAGE, BOTH)]).unwrap();
        assert_eq!(g.read(theirs), Some([5; 8]));
        // The next program has the addresses, and this one's are gone.
        g.space
            .apply([Change::Unmap {
                guest: theirs,
                pages: 1,
            }])
            .unwrap();
        assert_eq!(g.read(theirs), None);
        g.space.clear().unwrap();
        for index in 0..GUEST / PAGE {
            assert_eq!(g.read(g.page(index)), None);
        }
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % end
    }
}

/// Where the kernel has each page of the pool: what it is, and at which of the guest's pages.
#[derive(Clone, Default)]
struct Known {
    own: bool,
    at: Vec<u64>,
}

/// Changes as the kernel makes them, one after another: what the guest's code finds and may do is the
/// same whether its memory is changed from outside or by a thread of the process.
#[test]
fn fr49_a_guest_finds_the_same_however_its_memory_is_changed() {
    host_lets();
    let accesses = [
        BOTH,
        BOTH,
        BOTH,
        Access::READ,
        Access {
            execute: true,
            ..Access::READ
        },
        Access {
            execute: true,
            ..BOTH
        },
    ];
    for seed in 1..=6 {
        let mut random = Random(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed));
        let mut both = [guest(false), guest(true)];
        let pages = GUEST / PAGE;
        let mut known = vec![Known::default(); (POOL / PAGE) as usize];
        for step in 0..600u64 {
            let page = random.below(ZEROS / PAGE);
            let mut to = random.below(pages);
            let access = accesses[random.below(accesses.len() as u64) as usize];
            let what = random.below(14).min(12);
            // Several pages side by side, each as the first.
            let count = match random.below(4) {
                0 => 1 + random.below(6),
                _ => 1,
            };
            let count = count.min(ZEROS / PAGE - page).min(pages - to);
            let count = if what >= 11 { 1 } else { count };
            // The page that a copy is, which is nobody's yet. It mostly goes where the first one is.
            let fresh = random.below(ZEROS / PAGE);
            if what == 12 {
                if known[fresh as usize].own || !known[fresh as usize].at.is_empty() {
                    continue;
                }
                match known[page as usize].at.first() {
                    Some(&at) if random.below(4) != 0 => to = at,
                    _ => {}
                }
            }
            let run = page as usize..(page + count) as usize;
            let mut unmaps = Vec::new();
            let is_own = known[page as usize].own;
            let alike = known[run.clone()].iter().all(|it| it.own == is_own);
            if !alike {
                continue;
            }
            let mapped_over = |known: &mut Vec<Known>| {
                for it in known.iter_mut() {
                    it.at.retain(|at| !(to..to + count).contains(at));
                }
            };
            let change = |guest: u64| match what {
                0..=4 => Some(match is_own || what < 4 {
                    true => own(guest, count, page * PAGE, access),
                    false => Change::Map {
                        guest,
                        pages: count,
                        at: page * PAGE,
                        access,
                    },
                }),
                5 | 6 => Some(Change::Unmap {
                    guest,
                    pages: count,
                }),
                7 if is_own => Some(Change::Bring {
                    guest: 0,
                    pages: count,
                    at: page * PAGE,
                    own: page * PAGE,
                }),
                8 if !is_own => Some(Change::Home {
                    guest,
                    pages: count,
                    at: page * PAGE,
                    own: page * PAGE,
                }),
                9 if is_own => Some(Change::Drop {
                    pages: count,
                    at: page * PAGE,
                    own: page * PAGE,
                }),
                // As when a new process shares the memory: whatever is there.
                10 => Some(Change::ReadOnly {
                    guest,
                    pages: (pages - to).min(count * 8),
                }),
                // What is read and was never written.
                11 => Some(Change::Map {
                    guest,
                    pages: 1,
                    at: ZEROS,
                    access: Access::READ,
                }),
                12 if is_own => Some(own(guest, 1, fresh * PAGE, access)),
                _ => None,
            };
            if change(0).is_none() {
                continue;
            }
            match what {
                0..=4 => {
                    let becomes_own = is_own || what < 4;
                    // The kernel makes a page the process's own while nobody else has it.
                    if becomes_own && !is_own {
                        for it in &mut known[run.clone()] {
                            unmaps.append(&mut it.at);
                        }
                    }
                    mapped_over(&mut known);
                    for (index, it) in known[run].iter_mut().enumerate() {
                        it.own = becomes_own;
                        it.at.push(to + index as u64);
                    }
                }
                5 | 6 | 11 => mapped_over(&mut known),
                10 => {}
                12 => {
                    mapped_over(&mut known);
                    known[fresh as usize] = Known {
                        own: true,
                        at: vec![to],
                    };
                }
                7 => known[run].iter_mut().for_each(|it| it.own = false),
                8 => {
                    for (index, it) in known[run].iter_mut().enumerate() {
                        // One place is left at most, and it is the one that is named.
                        let named = to + index as u64;
                        unmaps.extend(it.at.iter().filter(|&&at| at != named));
                        it.at.retain(|&at| at == named);
                        it.own = true;
                    }
                }
                _ => {
                    for it in &mut known[run] {
                        unmaps.append(&mut it.at);
                        it.own = false;
                    }
                }
            }
            let mut found = Vec::new();
            for g in &mut both {
                let mut changes: Vec<Change> = (unmaps.iter())
                    .map(|&at| Change::Unmap {
                        guest: g.page(at),
                        pages: 1,
                    })
                    .collect();
                if what == 12 {
                    changes.push(Change::Copy {
                        at: fresh * PAGE,
                        from: page * PAGE,
                    });
                    changes.push(Change::Unmap {
                        guest: g.page(to),
                        pages: 1,
                    });
                }
                changes.extend(change(g.page(to)));
                // No code of the guest's runs here.
                g.space.apply_where(&changes, || true).unwrap();
                let pages = (0..pages).map(|index| {
                    let at = g.page(index);
                    let had = g.read(at);
                    let bytes = had.unwrap_or_default();
                    // What is written is told from every other write.
                    let mark = [(step % 251) as u8, index as u8, seed as u8, 1, 1, 1, 1, 1];
                    let written = g.write(at, if index % 5 == step % 5 { mark } else { bytes });
                    (had, written, g.space.lookup(at).map(|it| it.1))
                });
                let pages: Vec<_> = pages.collect();
                let mut pool = vec![0; POOL as usize];
                g.pool.read(0, &mut pool).unwrap();
                found.push((pages, pool));
            }
            let looked = found.pop().unwrap();
            let asked = found.pop().unwrap();
            for (index, (one, other)) in asked.0.iter().zip(&looked.0).enumerate() {
                assert_eq!(one, other, "page {index} at step {step} of {seed}");
            }
            assert!(asked.1 == looked.1, "the pool at step {step} of {seed}");
        }
        let counts = both.map(|g| g.count.load(Ordering::Relaxed));
        println!("calls asked of the process: {counts:?}");
    }
}
