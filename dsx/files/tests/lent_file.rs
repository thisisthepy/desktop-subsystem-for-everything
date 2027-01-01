//! A part of a file that a program of the host borrows.
#![cfg(windows)]

use dsx_files::lent_file::{BorrowedFile, LentFile, MappedFile};
use std::fs::File;
use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_DUP_HANDLE};

fn this_process() -> OwnedHandle {
    // SAFETY: a handle of this process's own, which the value then closes.
    unsafe {
        let handle = OpenProcess(PROCESS_DUP_HANDLE, 0, GetCurrentProcessId());
        assert!(!handle.is_null());
        OwnedHandle::from_raw_handle(handle.cast())
    }
}

const PAGE: usize = 4096;
const PAGES: usize = 4;

#[repr(C, align(4096))]
struct Room([u8; PAGES * PAGE]);

#[test]
fn x_nfr7_a_borrower_reads_the_part_that_was_lent_and_no_more() {
    let path = std::env::temp_dir().join(format!("dsx-lent-file-{}", std::process::id()));
    let bytes: Vec<u8> = (0..20 * PAGE + 77).map(|at| (at / 5) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let file = File::options().read(true).write(true).open(&path).unwrap();
    file.sync_all().unwrap();
    // In the middle of a page, and up to the end of the file.
    let from = PAGE + 100;
    let address = 0x7f00_0000_1064;
    for past_cache in [false, true] {
        for len in [9 * PAGE + 5, bytes.len() - from] {
            let (lent, own) =
                LentFile::new(&file, address, from as u64, len as u64, past_cache).unwrap();
            let told = LentFile::read(&mut lent.to_bytes().as_slice()).unwrap();
            assert_eq!(told, lent);
            let mut borrowed = BorrowedFile::new(&told, this_process().as_handle(), 2).unwrap();
            // The borrower has it, whatever the lender does.
            drop(own);
            assert_eq!(borrowed.len(), len as u64);
            let mut rooms = [
                Box::new(Room([0; PAGES * PAGE])),
                Box::new(Room([0; PAGES * PAGE])),
            ];
            let (mut at, mut found) = (0, Vec::<u8>::new());
            while at < len {
                // Two at a time, the second from where the first ends.
                let first = PAGES * PAGE - (from + at) % PAGE;
                let places = [at, at + first];
                for (piece, &place) in places.iter().enumerate() {
                    let room = rooms[piece].0.as_mut_ptr();
                    // SAFETY: the room is only looked at once the read has ended.
                    let begun = unsafe { borrowed.begin(piece, place as u64, room, PAGES * PAGE) };
                    assert_eq!(begun.is_ok(), place < len);
                }
                for (piece, &place) in places.iter().enumerate().filter(|(_, at)| **at < len) {
                    let (before, count) = borrowed.end(piece, place as u64).unwrap();
                    found.extend(&rooms[piece].0[before..before + count]);
                    at = place + count;
                }
            }
            assert!(found == bytes[from..from + len], "{past_cache} {len}");
        }
    }
    // It became shorter after it was lent.
    let (lent, _own) = LentFile::new(&file, address, 0, bytes.len() as u64, true).unwrap();
    let mut borrowed = BorrowedFile::new(&lent, this_process().as_handle(), 1).unwrap();
    file.set_len(2 * PAGE as u64).unwrap();
    let mut room = Box::new(Room([0; PAGES * PAGE]));
    for (at, count) in [(0, 2 * PAGE), (8 * PAGE, 0)] {
        // SAFETY: as above.
        unsafe { borrowed.begin(0, at as u64, room.0.as_mut_ptr(), PAGES * PAGE) }.unwrap();
        assert_eq!(borrowed.end(0, at as u64).unwrap(), (0, count));
    }
    // One that nobody waits for ends with the loan.
    // SAFETY: the room lives longer than the loan.
    unsafe { borrowed.begin(0, 0, room.0.as_mut_ptr(), PAGES * PAGE) }.unwrap();
    drop(borrowed);
    drop(file);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn lfr8_a_borrower_has_the_part_as_memory_and_no_copy_of_it() {
    let path = std::env::temp_dir().join(format!("dsx-mapped-file-{}", std::process::id()));
    // More than one of the places a view may begin at.
    let bytes: Vec<u8> = (0..200_077usize).map(|at| (at / 3) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let file = File::options().read(true).write(true).open(&path).unwrap();
    for (from, len) in [(0, bytes.len()), (70_001, 100_000), (150_000, 50_077)] {
        let (lent, own) =
            LentFile::new(&file, 0x7f00_0000_1000, from as u64, len as u64, false).unwrap();
        let mapped = MappedFile::new(&lent, this_process().as_handle()).unwrap();
        // The borrower has it, whatever the lender does.
        drop(own);
        assert_eq!(mapped.len(), len as u64);
        // SAFETY: as many bytes, which nobody writes meanwhile.
        let there = unsafe { std::slice::from_raw_parts(mapped.as_ptr(), len) };
        assert!(there == &bytes[from..from + len], "{from} {len}");
    }
    // More than the file has.
    let (lent, _own) = LentFile::new(&file, 0x7f00_0000_1000, 0, 1 << 20, false).unwrap();
    assert!(MappedFile::new(&lent, this_process().as_handle()).is_err());
    drop(file);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn x_nfr7_a_loan_of_a_file_that_is_none_is_refused() {
    let words = |words: [u64; 6]| words.map(u64::to_le_bytes).concat();
    let right = [LentFile::MARK, 0x1000, 10, 0, 1, 4];
    assert!(LentFile::read(&mut words(right).as_slice()).is_ok());
    let wrong = |place: usize, word: u64| {
        let mut wrong = right;
        wrong[place] = word;
        LentFile::read(&mut words(wrong).as_slice()).is_err()
    };
    assert!(wrong(0, 0x1000));
    assert!(wrong(1, u64::MAX - 4));
    assert!(wrong(2, 0));
    assert!(wrong(3, i64::MAX as u64));
    assert!(wrong(4, 2));
    assert!(LentFile::read(&mut &words(right)[..40]).is_err());
}
