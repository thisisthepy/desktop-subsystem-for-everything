//! The pages of a process that live in its own memory: where they are, what is in them when
//! they move into the pool, and that the host has them back.
#![cfg(windows)]

use dsx_memory::{Access, AddressSpace, Attach, Change, Changes, Memory, Pool, Step, PAGE};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::{Error, Result};
use std::sync::Arc;

const AT: u64 = 0x40_0000;
const PAGES: u64 = 64;

/// A compartment that has, for each page of the guest, the host memory behind it. A thread still
/// knows its way to what was taken away, by the address it had, until it is told to forget.
#[derive(Default)]
struct Pages(
    RefCell<BTreeMap<u64, (usize, Access)>>,
    RefCell<Vec<usize>>,
    Cell<u32>,
    /// How often the host was asked to take pages of the process's own back.
    Cell<u32>,
);

impl Attach for Pages {
    type Error = Error;

    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<()> {
        assert!(at + len <= memory.len);
        for page in (0..len).step_by(PAGE as usize) {
            let there = (memory.base as usize + (at + page) as usize, access);
            assert!(
                !self.1.borrow().contains(&there.0),
                "a thread still knows the way to what was here before"
            );
            if let Some((was, _)) = self.0.borrow_mut().insert(guest + page, there) {
                self.1.borrow_mut().push(was);
            }
        }
        Ok(())
    }

    fn detach(&self, guest: u64, len: u64) -> Result<()> {
        for at in (0..len).step_by(PAGE as usize) {
            let (was, _) = self.0.borrow_mut().remove(&(guest + at)).unwrap();
            self.1.borrow_mut().push(was);
        }
        Ok(())
    }

    fn settle(&self) -> Result<()> {
        self.1.borrow_mut().clear();
        self.2.set(self.2.get() + 1);
        Ok(())
    }

    fn release(&self, _memory: Memory) -> Result<()> {
        Ok(())
    }

    fn host<T>(&self, step: Step, work: impl FnOnce() -> T) -> T {
        self.3
            .set(self.3.get() + u32::from(matches!(step, Step::Drop)));
        work()
    }
}

impl Pages {
    fn byte(&self, guest: u64) -> *mut u8 {
        (self.0.borrow()[&(guest - guest % PAGE)].0 + (guest % PAGE) as usize) as *mut u8
    }

    fn write(&self, guest: u64, byte: u8) {
        // SAFETY: the page is attached, so its memory is there.
        unsafe { self.byte(guest).write_volatile(byte) }
    }

    fn read(&self, guest: u64) -> u8 {
        // SAFETY: as in `write`.
        unsafe { self.byte(guest).read_volatile() }
    }

    fn is_pool(&self, pool: &Pool, guest: u64) -> bool {
        let base = pool.address(0) as usize;
        (base..base + pool.len() as usize).contains(&(self.byte(guest) as usize))
    }
}

fn space() -> (Arc<Pool>, AddressSpace, Pages) {
    let pool = Arc::new(Pool::create(PAGES * PAGE).unwrap());
    pool.commit(0, pool.len()).unwrap();
    (pool.clone(), AddressSpace::new(pool), Pages::default())
}

fn own(guest: u64, pages: u64, at: u64, access: Access) -> Change {
    Change::MapOwn {
        guest,
        pages,
        at: at * PAGE,
        own: at * PAGE,
        access,
    }
}

#[test]
fn fr44_a_page_of_its_own_is_the_processs_memory_and_not_the_pools() {
    let (pool, mut space, code) = space();
    space
        .apply(&code, [own(AT, 2, 5, Access::READ_WRITE)])
        .unwrap();
    assert!(!code.is_pool(&pool, AT) && !code.is_pool(&pool, AT + PAGE));
    assert_eq!(code.read(AT + PAGE + 9), 0, "a new page is zeros");
    code.write(AT + PAGE + 9, 7);
    let mut there = [1];
    pool.read(6 * PAGE + 9, &mut there).unwrap();
    assert_eq!(there, [0], "the pool's page is not touched");

    // Taken away to see whether it is used, put back read-only, and moved: the same bytes.
    let away = Change::Unmap {
        guest: AT + PAGE,
        pages: 1,
    };
    space.apply(&code, [away]).unwrap();
    let back = own(AT + 8 * PAGE, 1, 6, Access::READ);
    space.apply(&code, [back]).unwrap();
    assert_eq!(code.read(AT + 8 * PAGE + 9), 7);
}

#[test]
fn fr44_a_page_brought_into_the_pool_keeps_its_bytes_where_the_code_has_it() {
    let (pool, mut space, code) = space();
    space
        .apply(&code, [own(AT, 4, 5, Access::READ_WRITE)])
        .unwrap();
    for page in 0..4 {
        code.write(AT + page * PAGE, 10 + page as u8);
    }
    // The last of the three is not attached just then.
    let changes = [
        Change::Unmap {
            guest: AT + 3 * PAGE,
            pages: 1,
        },
        Change::Bring {
            guest: AT + PAGE,
            pages: 3,
            at: 6 * PAGE,
            own: 6 * PAGE,
        },
    ];
    space.apply(&code, changes).unwrap();
    let mut there = [0];
    for page in 1..4 {
        pool.read((5 + page) * PAGE, &mut there).unwrap();
        assert_eq!(there, [10 + page as u8]);
    }
    assert!(!code.is_pool(&pool, AT), "its neighbour stays its own");
    assert!(code.is_pool(&pool, AT + PAGE) && code.is_pool(&pool, AT + 2 * PAGE));
    assert_eq!(space.lookup(AT + 3 * PAGE), None);
    assert_eq!(
        space.lookup(AT + PAGE),
        Some((6 * PAGE, Access::READ_WRITE))
    );
    // Both see what the other writes from here on.
    code.write(AT + PAGE, 99);
    pool.read(6 * PAGE, &mut there).unwrap();
    assert_eq!(there, [99]);
}

#[test]
fn fr44_a_dropped_page_is_the_hosts_again_and_comes_back_as_zeros() {
    let (_pool, mut space, code) = space();
    for changes in [
        [
            Change::Unmap {
                guest: AT,
                pages: 1,
            },
            Change::Drop {
                pages: 1,
                at: 5 * PAGE,
                own: 5 * PAGE,
            },
        ]
        .as_slice(),
        &[],
    ] {
        space
            .apply(&code, [own(AT, 1, 5, Access::READ_WRITE)])
            .unwrap();
        assert_eq!(code.read(AT), 0);
        code.write(AT, 7);
        if changes.is_empty() {
            // The process runs another program: nothing of the first is left to it.
            space.clear(&code).unwrap();
        } else {
            space.apply(&code, changes).unwrap();
        }
    }
    space.apply(&code, [own(AT, 1, 5, Access::READ)]).unwrap();
    assert_eq!(code.read(AT), 0);
}

/// The kernel says of each page alone that it is free, in whatever order. The host is asked once
/// for those that lie side by side, and a page whose place is used again meanwhile is a new one.
#[test]
fn nfr4_pages_freed_one_by_one_go_back_to_the_host_together() {
    let (_pool, mut space, code) = space();
    space
        .apply(&code, [own(AT, 12, 4, Access::READ_WRITE)])
        .unwrap();
    for page in 0..12 {
        code.write(AT + page * PAGE, 7);
    }
    let away = Change::Unmap {
        guest: AT,
        pages: 9,
    };
    let drop = |at: u64| Change::Drop {
        pages: 1,
        at: at * PAGE,
        own: at * PAGE,
    };
    // Two runs of four with a page between them that stays.
    let freed = [11, 4, 6, 5, 7, 12, 9, 10].map(drop);
    space.apply(&code, [away].into_iter().chain(freed)).unwrap();
    assert_eq!(code.3.get(), 2);
    space
        .apply(&code, [own(AT, 9, 4, Access::READ_WRITE)])
        .unwrap();
    for page in 0..12 {
        let stays = page == 4 || page >= 9;
        assert_eq!(code.read(AT + page * PAGE), if stays { 7 } else { 0 });
    }

    // One that is used again between two that go is a new page, and is not taken back with them.
    let again = own(AT + 20 * PAGE, 1, 5, Access::READ_WRITE);
    let away = Change::Unmap {
        guest: AT,
        pages: 3,
    };
    space
        .apply(&code, [away, drop(4), drop(5), again, drop(6)])
        .unwrap();
    assert_eq!(code.3.get(), 4);
    code.write(AT + 20 * PAGE, 9);
    assert_eq!(code.read(AT + 20 * PAGE), 9);
}

#[test]
fn fr44_a_process_that_has_no_pages_of_its_own_brings_none() {
    let (pool, mut space, code) = space();
    pool.write(5 * PAGE, &[7]).unwrap();
    let bring = Change::Bring {
        guest: AT,
        pages: 1,
        at: 5 * PAGE,
        own: 5 * PAGE,
    };
    assert!(space.apply(&code, [bring]).is_err());
    let mut there = [0];
    pool.read(5 * PAGE, &mut there).unwrap();
    assert_eq!(there, [7]);
}

#[test]
fn fr48_a_page_is_there_again_only_once_no_thread_knows_the_one_before() {
    let (_pool, mut space, code) = space();
    let unmap = |pages| Change::Unmap { guest: AT, pages };
    let drop = |pages| Change::Drop {
        pages,
        at: 5 * PAGE,
        own: 5 * PAGE,
    };
    space
        .apply(&code, [own(AT, 8, 5, Access::READ_WRITE)])
        .unwrap();
    // All in one go: the new page is at the place in the host that the first one had.
    let before = code.2.get();
    let again = own(AT + 20 * PAGE, 1, 5, Access::READ_WRITE);
    space.apply(&code, [unmap(1), drop(1), again]).unwrap();
    assert_eq!(code.2.get() - before, 2);
    // Telling the threads is dear while they run: many changes are told once.
    let before = code.2.get();
    let changes: Vec<Change> = (1..8)
        .map(|page| Change::Unmap {
            guest: AT + page * PAGE,
            pages: 1,
        })
        .collect();
    space.apply(&code, changes).unwrap();
    assert_eq!(code.2.get() - before, 1);
}

/// A call that takes much away says so a part at a time: these pages are nowhere, and their memory goes back.
/// The threads that run are told once before the memory of all of them goes, and not for each part.
#[test]
fn x_fr33_the_parts_a_call_takes_away_are_told_to_the_threads_together() {
    let (_pool, mut space, code) = space();
    space
        .apply(&code, [own(AT, 8, 4, Access::READ_WRITE)])
        .unwrap();
    for page in 0..8 {
        code.write(AT + page * PAGE, 7);
    }
    let parts = (0..4).flat_map(|part| {
        [
            Change::Unmap {
                guest: AT + 2 * part * PAGE,
                pages: 2,
            },
            Change::Drop {
                pages: 2,
                at: (4 + 2 * part) * PAGE,
                own: (4 + 2 * part) * PAGE,
            },
        ]
    });
    let told = code.2.get();
    space.apply(&code, parts).unwrap();
    assert_eq!(
        code.2.get() - told,
        2,
        "before the memory goes, and at the end"
    );
    assert_eq!(code.3.get(), 1, "they lie side by side");
    space
        .apply(&code, [own(AT, 8, 4, Access::READ_WRITE)])
        .unwrap();
    for page in 0..8 {
        assert_eq!(code.read(AT + page * PAGE), 0);
    }
}

/// Those that begin to run are told as soon as everything is in place, and not before: also what is
/// attached last, and never when a page was left out.
#[test]
fn nfr1_changes_are_said_to_hold_once_all_of_them_are_there() {
    struct Early<'a>(&'a Pages, &'a Cell<bool>);
    impl Attach for Early<'_> {
        type Error = Error;
        unsafe fn attach(&self, to: u64, of: Memory, at: u64, len: u64, how: Access) -> Result<()> {
            assert!(!self.1.get());
            // SAFETY: the caller's contract.
            unsafe { self.0.attach(to, of, at, len, how) }
        }
        fn detach(&self, guest: u64, len: u64) -> Result<()> {
            assert!(!self.1.get());
            self.0.detach(guest, len)
        }
        fn settle(&self) -> Result<()> {
            assert!(!self.1.get());
            self.0.settle()
        }
        fn settle_after(&self, asked: &dyn Fn()) -> Result<()> {
            asked();
            self.0.settle()
        }
        fn release(&self, memory: Memory) -> Result<()> {
            self.0.release(memory)
        }
    }
    let (_pool, mut space, code) = space();
    let said = Cell::new(false);
    let early = Early(&code, &said);
    let changes = [
        own(AT, 1, 5, Access::READ_WRITE),
        Change::Unmap {
            guest: AT,
            pages: 1,
        },
        Change::Drop {
            pages: 1,
            at: 5 * PAGE,
            own: 5 * PAGE,
        },
        own(AT + PAGE, 1, 5, Access::READ_WRITE),
        own(AT + 2 * PAGE, 1, 6, Access::READ),
    ];
    space
        .apply_after(&early, changes, &|| {
            assert_eq!(space_has(&code), [AT + PAGE, AT + 2 * PAGE]);
            assert!(!said.replace(true));
        })
        .unwrap();
    assert!(said.get());
}

/// The addresses of the pages that a thread that begins to run finds.
fn space_has(code: &Pages) -> Vec<u64> {
    code.0.borrow().keys().copied().collect()
}

/// A thread reads what its call names in its own pages alone, and in none it may not read.
#[test]
fn nfr1_words_are_read_only_from_pages_of_its_own_that_may_be_read() {
    let (_pool, mut space, code) = space();
    let hidden = Access {
        read: false,
        write: false,
        execute: false,
    };
    let of_pool = Change::Map {
        guest: AT + 4 * PAGE,
        pages: 1,
        at: 9 * PAGE,
        access: Access::READ_WRITE,
    };
    // The first two lie apart in its memory, and side by side for its code.
    space
        .apply(
            &code,
            [
                own(AT, 1, 5, Access::READ_WRITE),
                own(AT + PAGE, 1, 20, Access::READ),
                own(AT + 3 * PAGE, 1, 6, hidden),
                of_pool,
            ],
        )
        .unwrap();
    code.write(AT + PAGE - 4, 7);
    code.write(AT, 3);
    let mut words = [1; 3];
    assert!(space.own_words(AT + PAGE - 8, &mut words));
    assert_eq!(words, [0, 7, 0]);
    assert!(space.own_words(AT, &mut words));
    assert_eq!(words, [3, 0, 0]);
    // Behind them is nothing, a page may not be read, one is in the pool, and an address is odd.
    for at in [
        AT + 2 * PAGE - 8,
        AT + 3 * PAGE,
        AT + 4 * PAGE,
        AT + 2,
        AT - 4,
    ] {
        assert!(!space.own_words(at, &mut words), "{at:#x}");
    }
}

/// The kernel's code attaches further pages of a piece by itself once the process has room for all of it. The
/// process hears of them later, and takes them away as any other.
#[test]
fn nfr4_a_page_that_the_kernels_code_attached_is_the_processs_as_any_other() {
    let (_pool, mut space, code) = space();
    let whole = |guest: u64, at: u64| Change::Whole {
        guest,
        at: at * PAGE,
        own: at * PAGE,
        filled: false,
    };
    space
        .apply(&code, [own(AT, 1, 1, Access::READ_WRITE), whole(AT, 1)])
        .unwrap();
    code.write(AT, 7);
    // As the kernel's code does: the page two further on in the piece, at another address.
    let there = AT + 9 * PAGE;
    let place = code.0.borrow()[&AT].0 + 2 * PAGE as usize;
    code.0
        .borrow_mut()
        .insert(there, (place, Access::READ_WRITE));
    assert_eq!(code.read(there), 0, "a new page is zeros");
    code.write(there, 9);
    let noted = Change::Noted {
        guest: there,
        pages: 1,
        at: 3 * PAGE,
        own: 3 * PAGE,
        access: Access::READ_WRITE,
    };
    let forked = Change::ReadOnly {
        guest: there,
        pages: 1,
    };
    space.apply(&code, [noted, forked]).unwrap();
    assert_eq!(code.0.borrow()[&there], (place, Access::READ));
    assert_eq!((code.read(AT), code.read(there)), (7, 9));

    // It has the program write there again by itself. The process hears of that later too, so the next fork
    // finds a page that is written.
    for _ in 0..2 {
        code.0
            .borrow_mut()
            .insert(there, (place, Access::READ_WRITE));
        space.apply(&code, [noted, forked]).unwrap();
        assert_eq!(code.0.borrow()[&there], (place, Access::READ));
    }

    // It has the program write there no more by itself, and then again. Nobody waits for either, and nothing is
    // attached for the first.
    let settled = code.2.get();
    code.0
        .borrow_mut()
        .insert(there, (place, Access::READ_WRITE));
    let unwritten = Change::Unwritten {
        guest: there,
        pages: 1,
    };
    space.apply(&code, [noted, unwritten]).unwrap();
    assert_eq!(code.0.borrow()[&there], (place, Access::READ_WRITE));
    space.apply(&code, [forked]).unwrap();
    assert_eq!(
        code.0.borrow()[&there],
        (place, Access::READ_WRITE),
        "the process knew of it"
    );
    assert_eq!(code.2.get(), settled + 2, "once for each time");

    // It takes the page away by itself, and gives another of the piece at the same address. The first goes back
    // to the host, and the second stays.
    code.0.borrow_mut().remove(&there);
    let taken = Change::Taken {
        guest: there,
        pages: 1,
    };
    let dropped = Change::Drop {
        pages: 1,
        at: 3 * PAGE,
        own: 3 * PAGE,
    };
    let next = place + PAGE as usize;
    code.0
        .borrow_mut()
        .insert(there, (next, Access::READ_WRITE));
    let other = Change::Noted {
        guest: there,
        pages: 1,
        at: 4 * PAGE,
        own: 4 * PAGE,
        access: Access::READ_WRITE,
    };
    space.apply(&code, [taken, dropped, other]).unwrap();
    assert_eq!(code.0.borrow()[&there], (next, Access::READ_WRITE));
    code.write(there, 9);
    // As it was before, for what follows.
    let back = [
        Change::Unmap {
            guest: there,
            pages: 1,
        },
        own(there, 1, 3, Access::READ),
    ];
    space.apply(&code, back).unwrap();
    assert_eq!(code.read(there), 0, "the page went back to the host");

    // It goes, and the page comes anew.
    let gone = [
        Change::Unmap {
            guest: there,
            pages: 1,
        },
        Change::Drop {
            pages: 1,
            at: 3 * PAGE,
            own: 3 * PAGE,
        },
        own(there, 1, 3, Access::READ_WRITE),
    ];
    space.apply(&code, gone).unwrap();
    assert_eq!(code.read(there), 0);
    // There is no room to speak of where the page is not.
    space.apply(&code, [whole(AT + 4 * PAGE, 1)]).unwrap();
}

/// The kernel's code takes a page away and gives it back in one go. No thread knows the way to it any more by the
/// time its memory goes.
#[test]
fn x_fr33_a_page_that_goes_at_once_keeps_its_memory_until_it_is_forgotten() {
    /// Whether something was taken away since the threads forgot last.
    struct Known<'a>(&'a Pages, Cell<bool>, Cell<u32>);
    impl Attach for Known<'_> {
        type Error = Error;
        unsafe fn attach(&self, to: u64, of: Memory, at: u64, len: u64, how: Access) -> Result<()> {
            // SAFETY: the caller's contract.
            unsafe { self.0.attach(to, of, at, len, how) }
        }
        fn detach(&self, guest: u64, len: u64) -> Result<()> {
            self.1.set(true);
            self.0.detach(guest, len)
        }
        fn settle(&self) -> Result<()> {
            self.1.set(false);
            self.0.settle()
        }
        fn release(&self, memory: Memory) -> Result<()> {
            self.0.release(memory)
        }
        fn host<T>(&self, step: Step, work: impl FnOnce() -> T) -> T {
            if matches!(step, Step::Drop) {
                assert!(!self.1.get(), "a thread may still know the way");
                self.2.set(self.2.get() + 1);
            }
            work()
        }
    }
    let (_pool, mut space, code) = space();
    let code = Known(&code, Cell::default(), Cell::default());
    space
        .apply(&code, [own(AT, 2, 1, Access::READ_WRITE)])
        .unwrap();
    code.0.write(AT, 7);
    let gone = [
        Change::Unmap {
            guest: AT,
            pages: 2,
        },
        Change::Drop {
            pages: 2,
            at: PAGE,
            own: PAGE,
        },
    ];
    space.apply(&code, gone).unwrap();
    assert_eq!(code.2.get(), 1, "both pages go together");
    space
        .apply(&code, [own(AT, 1, 1, Access::READ_WRITE)])
        .unwrap();
    assert_eq!(code.0.read(AT), 0, "the page comes back as zeros");
}

/// A compartment that counts how often the host is asked to have pages of the process's own be there.
struct Asks<'a>(&'a Pages, Cell<u32>);

impl Attach for Asks<'_> {
    type Error = Error;

    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<()> {
        // SAFETY: the caller's promise is passed on.
        unsafe { self.0.attach(guest, memory, at, len, access) }
    }

    fn detach(&self, guest: u64, len: u64) -> Result<()> {
        self.0.detach(guest, len)
    }

    fn settle(&self) -> Result<()> {
        self.0.settle()
    }

    fn release(&self, memory: Memory) -> Result<()> {
        self.0.release(memory)
    }

    fn host<T>(&self, step: Step, work: impl FnOnce() -> T) -> T {
        (self.1).set(self.1.get() + u32::from(matches!(step, Step::Make)));
        self.0.host(step, work)
    }
}

/// A copy has its memory as it is made. The change that maps it, which comes next, does not ask for it once
/// more; any other page is asked for as ever, also one that was copied and went in between.
#[test]
fn nfr4_a_copy_is_not_asked_for_again_as_it_is_mapped() {
    let (_pool, mut space, code) = space();
    let asks = Asks(&code, Cell::new(0));
    space
        .apply(&asks, [own(AT, 1, 5, Access::READ_WRITE)])
        .unwrap();
    assert_eq!(asks.1.take(), 1);
    code.write(AT + 3, 7);
    let copy = |at: u64| Change::Copy {
        at: at * PAGE,
        from: 5 * PAGE,
    };
    let maps = |page: u64, at: u64| own(AT + page * PAGE, 1, at, Access::READ_WRITE);
    space.apply(&asks, [copy(20), maps(8, 20)]).unwrap();
    assert_eq!(asks.1.take(), 2, "the copy and what it is of");
    assert_eq!(code.read(AT + 8 * PAGE + 3), 7);
    // Another page is mapped first, and the copy after that.
    space
        .apply(&asks, [copy(21), maps(9, 24), maps(10, 21)])
        .unwrap();
    assert_eq!(asks.1.take(), 4);
    assert_eq!(code.read(AT + 10 * PAGE + 3), 7);
    // The copy goes before it is mapped: the page that comes there is a new one.
    let gone = Change::Drop {
        pages: 1,
        at: 23 * PAGE,
        own: 23 * PAGE,
    };
    space.apply(&asks, [copy(23), gone, maps(11, 23)]).unwrap();
    assert_eq!(asks.1.take(), 3);
    assert_eq!(code.read(AT + 11 * PAGE + 3), 0);
}

/// The host is asked once for pages that come one behind the other and lie side by side in its memory, wherever
/// the program has them, and once for a page and the rest of its piece. Pages that go wait for the end, but for
/// one whose place is used again.
#[test]
fn nfr4_the_host_is_asked_once_for_all_the_pages_that_come_together() {
    let (_pool, mut space, code) = space();
    let asks = Asks(&code, Cell::new(0));
    let maps = |page: u64, at: u64| own(AT + page * PAGE, 1, at, Access::READ_WRITE);
    space
        .apply(&asks, [maps(9, 6), maps(3, 4), maps(20, 5), maps(1, 7)])
        .unwrap();
    assert_eq!(asks.1.take(), 1, "they lie side by side");
    for (value, page) in (1..).zip([9, 3, 20, 1]) {
        assert_eq!(code.read(AT + page * PAGE), 0);
        code.write(AT + page * PAGE, value);
    }
    let whole = Change::Whole {
        guest: AT + 30 * PAGE,
        at: 16 * PAGE,
        own: 16 * PAGE,
        filled: false,
    };
    space.apply(&asks, [maps(30, 16), whole]).unwrap();
    assert_eq!(asks.1.take(), 1, "the page and the rest of its piece");

    let unmap = |page: u64| Change::Unmap {
        guest: AT + page * PAGE,
        pages: 1,
    };
    let drop = |at: u64| Change::Drop {
        pages: 1,
        at: at * PAGE,
        own: at * PAGE,
    };
    let (told, gone) = (code.2.get(), code.3.get());
    // The page at 9 and the one at 20 go, others come meanwhile, and then one where the last was.
    let changes = [unmap(9), drop(6), maps(40, 40), unmap(20), drop(5)];
    space.apply(&asks, changes).unwrap();
    assert_eq!(code.3.get() - gone, 1, "they lie side by side");
    assert_eq!(code.2.get() - told, 2);
    space
        .apply(&asks, [unmap(3), drop(4), maps(41, 41), maps(42, 4)])
        .unwrap();
    assert_eq!(code.3.get() - gone, 2);
    assert_eq!(code.read(AT + 42 * PAGE), 0, "a new page");
    assert_eq!(code.read(AT + PAGE), 4, "it stayed");
}

/// Another program comes before the process heard of what the kernel's code attached last: that goes with
/// all the rest.
#[test]
fn nfr4_what_the_kernels_code_attached_last_is_not_there_for_the_next_program() {
    let (pool, mut space, code) = space();
    space
        .apply(&code, [own(AT, 1, 1, Access::READ_WRITE)])
        .unwrap();
    let there = AT + 9 * PAGE;
    let place = code.0.borrow()[&AT].0 + 2 * PAGE as usize;
    code.0
        .borrow_mut()
        .insert(there, (place, Access::READ_WRITE));
    let queue = Changes::new(pool, 0, 1);
    assert!(queue.push(Change::Noted {
        guest: there,
        pages: 1,
        at: 3 * PAGE,
        own: 3 * PAGE,
        access: Access::READ_WRITE,
    }));
    assert!(queue.hold(), "nobody waits for it");
    space.clear_with(&code, &queue).unwrap();
    assert!(code.0.borrow().is_empty(), "the next program has a page");
}

/// The process copies a page of its own among the changes: the copy has what the page held then,
/// whatever becomes of the page after, and no thread that could still write to either is left to.
#[test]
fn nfr4_a_page_of_its_own_is_copied_with_what_it_held_then() {
    let (_pool, mut space, code) = space();
    space
        .apply(&code, [own(AT, 2, 5, Access::READ_WRITE)])
        .unwrap();
    code.write(AT + 3, 7);
    let copy = |at: u64, from: u64| Change::Copy {
        at: at * PAGE,
        from: from * PAGE,
    };
    // A collector of garbage: copies and their maps in one go, with nobody told in between.
    let before = code.2.get();
    let moved = (0..4).flat_map(|page| {
        [
            copy(20 + page, 5),
            own(AT + (8 + page) * PAGE, 1, 20 + page, Access::READ_WRITE),
        ]
    });
    space.apply(&code, moved).unwrap();
    assert_eq!(code.2.get() - before, 1, "the end of the pass alone");
    code.write(AT + 3, 8);
    for page in 0..4 {
        assert_eq!(code.read(AT + (8 + page) * PAGE + 3), 7);
    }
    // The page may be written no more, or is gone, and a thread that ran on does not know that yet.
    let before = code.2.get();
    space
        .apply(
            &code,
            [
                Change::ReadOnly {
                    guest: AT,
                    pages: 1,
                },
                copy(30, 5),
                own(AT, 1, 30, Access::READ_WRITE),
            ],
        )
        .unwrap();
    assert!(
        code.2.get() - before >= 2,
        "a thread could still write to it"
    );
    code.write(AT + 3, 9);
    let drop = Change::Drop {
        pages: 1,
        at: 5 * PAGE,
        own: 5 * PAGE,
    };
    space
        .apply(&code, [copy(31, 5), drop, copy(5, 31)])
        .unwrap();
    space
        .apply(&code, [own(AT + 40 * PAGE, 1, 5, Access::READ)])
        .unwrap();
    assert_eq!(code.read(AT + 40 * PAGE + 3), 8);
    // One that the process never touched is zeros.
    space
        .apply(
            &code,
            [copy(32, 50), own(AT + 41 * PAGE, 1, 32, Access::READ)],
        )
        .unwrap();
    assert_eq!(code.read(AT + 41 * PAGE + 3), 0);
}

/// A page of the pool that the process alone uses goes into its own memory once the kernel is
/// done with it, with what is in it, and is attached from there where it was.
#[test]
fn fr44_a_page_the_kernel_is_done_with_goes_home_with_its_bytes() {
    let (pool, mut space, code) = space();
    let map = Change::Map {
        guest: AT,
        pages: 2,
        at: 5 * PAGE,
        access: Access::READ_WRITE,
    };
    space.apply(&code, [map]).unwrap();
    code.write(AT + PAGE + 3, 42);
    code.write(AT + 3, 41);
    let home = Change::Home {
        guest: AT + PAGE,
        pages: 1,
        at: 6 * PAGE,
        own: 6 * PAGE,
    };
    space.apply(&code, [home]).unwrap();
    assert!(code.is_pool(&pool, AT), "its neighbour stays in the pool");
    assert!(!code.is_pool(&pool, AT + PAGE), "its own memory now");
    assert_eq!(code.read(AT + PAGE + 3), 42);
    assert_eq!(
        space.lookup(AT + PAGE),
        Some((6 * PAGE, Access::READ_WRITE))
    );
    code.write(AT + PAGE + 3, 43);
    let mut there = [0];
    pool.read(6 * PAGE + 3, &mut there).unwrap();
    assert_eq!(there, [42], "the pool's page is not used any more");

    // Brought back, it has what the process wrote.
    let bring = Change::Bring {
        guest: AT + PAGE,
        pages: 1,
        at: 6 * PAGE,
        own: 6 * PAGE,
    };
    space.apply(&code, [bring]).unwrap();
    pool.read(6 * PAGE + 3, &mut there).unwrap();
    assert_eq!(there, [43]);
}

/// An address space whose own pages the kernel's process reaches, and where they are.
fn reached() -> (Arc<Pool>, AddressSpace, Pages, *mut u8) {
    use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_RESERVE, PAGE_READWRITE};
    let pool = Arc::new(Pool::create(PAGES * PAGE).unwrap());
    pool.commit(0, pool.len()).unwrap();
    let len = pool.len() as usize;
    // SAFETY: a new range anywhere the system chooses.
    let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) };
    assert!(!base.is_null());
    let space = AddressSpace::with_own(pool.clone(), Some(base as u64));
    (pool, space, Pages::default(), base.cast())
}

/// The kernel's process puts a page of `byte` at the place of the page `at`, as it does with a
/// copy for the process, which it says nothing of until it maps it.
fn put_there(base: *mut u8, at: u64, byte: u8) {
    use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, PAGE_READWRITE};
    // SAFETY: the page is inside the range `reached` reserved.
    unsafe {
        let place = base.add((at * PAGE) as usize);
        let there = VirtualAlloc(place.cast(), PAGE as usize, MEM_COMMIT, PAGE_READWRITE);
        assert!(!there.is_null());
        place.write_bytes(byte, PAGE as usize);
    }
}

/// The kernel made a copy for a process and did not map it after all. The process has had no
/// page of its own yet when it hears that the page is free. The next page there is zeros.
#[test]
fn fr44_a_page_the_kernel_put_there_and_dropped_is_gone_before_the_process_had_any() {
    let (_pool, mut space, code, base) = reached();
    put_there(base, 5, 7);
    let drop = Change::Drop {
        pages: 1,
        at: 5 * PAGE,
        own: 5 * PAGE,
    };
    space.apply(&code, [drop]).unwrap();
    space
        .apply(&code, [own(AT, 1, 5, Access::READ_WRITE)])
        .unwrap();
    assert_eq!(code.read(AT), 0, "what a page held before it was dropped");
}

/// As above, but the process goes on with another program instead, more than once.
#[test]
fn fr44_a_page_the_kernel_put_there_is_not_the_next_programs() {
    let (_pool, mut space, code, base) = reached();
    for _ in 0..2 {
        put_there(base, 5, 7);
        space.clear(&code).unwrap();
        space
            .apply(&code, [own(AT, 1, 5, Access::READ_WRITE)])
            .unwrap();
        assert_eq!(code.read(AT), 0, "what the program before had");
        assert_eq!(code.byte(AT), base.wrapping_add(5 * PAGE as usize));
        space.clear(&code).unwrap();
    }
}

/// The kernel may touch the copy it made before it maps it: the process brings it, though it
/// has had no page of its own.
#[test]
fn fr44_a_page_the_kernel_put_there_is_brought_before_the_process_had_any() {
    let (pool, mut space, code, base) = reached();
    put_there(base, 5, 7);
    let bring = Change::Bring {
        guest: 0,
        pages: 1,
        at: 5 * PAGE,
        own: 5 * PAGE,
    };
    space.apply(&code, [bring]).unwrap();
    let mut there = [0];
    pool.read(5 * PAGE, &mut there).unwrap();
    assert_eq!(there, [7]);
}
