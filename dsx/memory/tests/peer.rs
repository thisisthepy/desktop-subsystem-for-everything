//! What the kernel's process takes of another process's handles, by the numbers that one says.
#![cfg(windows)]

use dsx_memory::peer::{put_own_away, Right};
use dsx_memory::{Peer, Pool, PAGE, VIEW};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE};
use windows_sys::Win32::System::ProcessStatus::{
    K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Held by a test that counts this process's own pages or puts them away.
static OWN: Mutex<()> = Mutex::new(());

/// A process that waits until its input ends.
fn other() -> Child {
    (Command::new("cmd").args(["/d", "/c", "pause"]))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn nfr5_a_number_that_is_no_handle_of_the_other_process_is_refused() {
    let mut child = other();
    let peer = Peer::of(&child).unwrap();
    for at in [0, -1, -2, -3, -4, -5, -6, isize::MIN] {
        for number in [at as usize, at as u32 as usize] {
            let said = peer.fetch(number).unwrap_err();
            assert_eq!(said.kind(), ErrorKind::InvalidInput, "{number:#x}");
            let said = peer.take_over(number).unwrap_err();
            assert_eq!(said.kind(), ErrorKind::InvalidInput, "{number:#x}");
            peer.take(number);
        }
    }
    assert!(child.try_wait().unwrap().is_none(), "it goes on");
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn x_fr7_a_handle_that_is_taken_over_is_gone_from_the_other_process() {
    let mut child = other();
    let peer = Peer::of(&child).unwrap();
    let file = (File::options().read(true).write(true))
        .open("NUL")
        .unwrap();
    let theirs = (peer.give(file.as_raw_handle() as usize, Right::Talk)).unwrap();
    let own = |handle: usize| {
        // SAFETY: made just now, and nobody else has it.
        drop(unsafe { File::from_raw_handle(handle as _) });
    };
    own(peer.fetch(theirs).unwrap());
    // It was only copied, so it is there still.
    own(peer.take_over(theirs).unwrap());
    assert!(peer.fetch(theirs).is_err(), "the other process has it");
    child.kill().unwrap();
    child.wait().unwrap();
}

/// How many of this process's `pages` pages from `at` on are in the computer's memory for it.
fn own_pages(at: u64, pages: usize) -> usize {
    let mut looks: Vec<_> = (0..pages)
        .map(|page| PSAPI_WORKING_SET_EX_INFORMATION {
            VirtualAddress: (at + page as u64 * PAGE) as _,
            ..Default::default()
        })
        .collect();
    // SAFETY: the call reads and writes these structures alone.
    let said = unsafe {
        K32QueryWorkingSetEx(
            GetCurrentProcess(),
            looks.as_mut_ptr().cast(),
            (looks.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
        )
    };
    assert_ne!(said, 0);
    // SAFETY: every form of the union is the same bits, of which the first says that the page is there.
    (looks.iter())
        .filter(|look| unsafe { look.VirtualAttributes.Flags } & 1 != 0)
        .count()
}

#[test]
fn nfr1_memory_that_is_put_away_is_as_it_was_when_it_is_touched_again() {
    let _alone = OWN.lock().unwrap_or_else(PoisonError::into_inner);
    const PAGES: usize = 256;
    let len = PAGES * PAGE as usize;
    // SAFETY: a new reservation of this test's own, which stays for as long as the process.
    let at = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            len,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    assert!(!at.is_null());
    // SAFETY: the memory is there, this long, and this test's alone.
    let bytes = unsafe { std::slice::from_raw_parts_mut(at.cast::<u8>(), len) };
    for (place, byte) in bytes.iter_mut().enumerate() {
        *byte = (place / PAGE as usize) as u8 ^ place as u8;
    }
    // SAFETY: the pseudo handle of this process is always there.
    let own = Peer::of(&unsafe { BorrowedHandle::borrow_raw(-1isize as _) }).unwrap();
    assert_eq!(own_pages(at as u64, PAGES), PAGES);

    // No more than was asked for, from where it was asked for, and it goes on after that.
    let (gone, next) = own.put_away(at as u64, 100 * PAGE).unwrap();
    assert_eq!((gone, next), (100 * PAGE, Some(at as u64 + 100 * PAGE)));
    assert_eq!(own_pages(at as u64, PAGES), PAGES - 100);
    let (gone, _) = own.put_away(next.unwrap(), 156 * PAGE).unwrap();
    assert_eq!(gone, 156 * PAGE);
    assert_eq!(own_pages(at as u64, PAGES), 0);

    for (place, &byte) in bytes.iter().enumerate() {
        assert_eq!(byte, (place / PAGE as usize) as u8 ^ place as u8);
    }
}

#[test]
fn nfr1_what_is_mapped_stays_as_a_process_puts_away_what_it_alone_has() {
    let _alone = OWN.lock().unwrap_or_else(PoisonError::into_inner);
    const PAGES: usize = (VIEW / PAGE) as usize;
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(0, VIEW).unwrap();
    pool.write(0, &[7; VIEW as usize]).unwrap();
    let own = vec![5u8; 64 * PAGE as usize];
    let at = (own.as_ptr() as u64).next_multiple_of(PAGE);

    // The user opened an app meanwhile.
    assert_eq!(put_own_away(&|| false).unwrap(), (0, false));
    assert_eq!(own_pages(at, 63), 63);

    let (gone, whole) = put_own_away(&|| true).unwrap();
    assert!(whole && gone >= 63 * PAGE, "{gone} bytes");
    assert_eq!(own_pages(at, 63), 0);
    // SAFETY: only where it is, which is inside the pool.
    let shown = pool.address(0) as u64;
    assert_eq!(own_pages(shown, PAGES), PAGES);
    assert!(own.iter().all(|&byte| byte == 5));
}

#[test]
fn nfr1_a_process_that_sleeps_does_not_run_for_its_memory_to_be_put_away() {
    let mut child = other();
    let peer = Peer::of(&child).unwrap();
    // It waits once it has said so, and does no more after that.
    let mut said = [0; 1];
    (child.stdout.as_mut().unwrap())
        .read_exact(&mut said)
        .unwrap();
    let mut before = peer.worked().unwrap();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        match peer.worked().unwrap() {
            now if now == before => break,
            now => before = now,
        }
    }
    let (gone, next) = peer.put_away(0, u64::MAX).unwrap();
    assert!(gone > 0 && next.is_none(), "{gone} bytes, then {next:?}");
    let (again, _) = peer.put_away(0, u64::MAX).unwrap();
    assert_eq!(again, 0);
    assert_eq!(peer.worked().unwrap(), before, "it ran");
    // It goes on as it did when its input ends.
    drop(child.stdin.take());
    child.wait().unwrap();
}

/// The kernel's code reads and writes the kernel's memory in every guest process, so a page that the
/// kernel frees is held by others too. Here the other is a second view in this process.
#[test]
fn nfr1_a_freed_page_that_a_process_holds_is_let_go_of_from_outside_and_reads_as_zeros() {
    const PAGES: usize = (VIEW / PAGE) as usize;
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(0, VIEW).unwrap();
    pool.write(0, &[7; VIEW as usize]).unwrap();
    let there = Pool::open(pool.len()).unwrap();
    pool.give_beside(&there, 0).unwrap();
    let base = there.address(0);
    // SAFETY: the piece is shown there for as long as `there` is, and only this thread uses it.
    let read = |page: usize| unsafe { base.add(page * PAGE as usize).read_volatile() };
    let held = |of: &Pool| {
        let mut held = [2; PAGES];
        of.pages_held(0, &mut held);
        held
    };
    for page in 0..PAGES {
        assert_eq!(read(page), 7);
    }
    assert_eq!(held(&there), [1; PAGES]);

    // What the kernel's process alone gives back stays with the other.
    pool.empty(PAGE, 2 * PAGE).unwrap();
    assert_eq!(held(&there)[1..3], [1, 1]);

    // SAFETY: the pseudo handle of this process is always there.
    let own = Peer::of(&unsafe { BorrowedHandle::borrow_raw(-1isize as _) }).unwrap();
    assert!(own.worked().is_some_and(|it| it != 0));
    own.rest(base as u64, VIEW);
    assert_eq!(held(&there), [0; PAGES]);
    pool.empty(PAGE, 2 * PAGE).unwrap();
    let mut kept = [1; PAGES];
    kept[1..3].fill(0);
    assert_eq!(held(&pool), kept);

    // The view is as it was: the freed pages are zeros there, and the others keep what is in them.
    for (page, kept) in kept.into_iter().enumerate() {
        assert_eq!(read(page), 7 * kept, "page {page}");
    }
}
