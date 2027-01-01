//! What the threads of some programs are at, for a test that waits for them and does not get on. Windows says
//! it of every process at once, so nothing is asked of a program that may be stuck itself.

use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::System::Threading::{
    GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
};

#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(class: u32, into: *mut u8, length: u32, needs: *mut u32) -> i32;
}

/// `SystemProcessInformation`, and what it says when the room is too small.
const PROCESSES: u32 = 5;
const TOO_SMALL: i32 = 0xC000_0004_u32 as i32;

// Where the words are in `SYSTEM_PROCESS_INFORMATION` and in the `SYSTEM_THREAD_INFORMATION` after it, on a
// computer with addresses of 64 bits.
const THREADS: usize = 0x04;
const NAME_BYTES: usize = 0x38;
const NAME_AT: usize = 0x40;
const PROCESS: usize = 0x50;
const FIRST_THREAD: usize = 0x100;
const THREAD_LENGTH: usize = 0x50;
const KERNEL_TIME: usize = 0x00;
const USER_TIME: usize = 0x08;
const THREAD: usize = 0x30;
const STATE: usize = 0x44;
const REASON: usize = 0x48;

/// Prints each process whose program has one of the file names `files`, and of each of its threads the name,
/// how long it ran, its state (2 runs, 5 waits) and what it waits for, as Windows numbers them (`KWAIT_REASON`).
pub fn say(files: &[&str]) {
    let Some(all) = processes() else {
        eprintln!("stands: Windows does not say what its processes are at");
        return;
    };
    let bytes = |at: usize, count: usize| all.get(at..at + count).unwrap_or(&[]);
    let short = |at| bytes(at, 2).try_into().map_or(0, u16::from_le_bytes);
    let word = |at| bytes(at, 4).try_into().map_or(0, u32::from_le_bytes);
    let long = |at| bytes(at, 8).try_into().map_or(0, u64::from_le_bytes);
    let mut at = 0;
    loop {
        // The name is in the same answer, which has the address it was written to.
        let name = (long(at + NAME_AT) as usize).checked_sub(all.as_ptr() as usize);
        let name: Vec<u16> = (bytes(name.unwrap_or(all.len()), short(at + NAME_BYTES).into()))
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let name = String::from_utf16_lossy(&name);
        if files.iter().any(|file| file.eq_ignore_ascii_case(&name)) {
            eprintln!("stands: {name} {}", long(at + PROCESS));
            for thread in 0..word(at + THREADS) as usize {
                let from = at + FIRST_THREAD + thread * THREAD_LENGTH;
                let number = long(from + THREAD) as u32;
                // In units of 100 ns.
                let ran = (long(from + KERNEL_TIME) + long(from + USER_TIME)) / 10_000;
                eprintln!(
                    "stands:   thread {number} \"{}\" ran {ran} ms, state {}, waits for {}",
                    called(number),
                    word(from + STATE),
                    word(from + REASON),
                );
            }
        }
        match word(at) {
            0 => return,
            next => at += next as usize,
        }
    }
}

fn processes() -> Option<Vec<u8>> {
    let mut all = vec![0u8; 1 << 20];
    loop {
        let mut needs = 0;
        // SAFETY: room of the length given, which outlives the call.
        let status = unsafe {
            NtQuerySystemInformation(PROCESSES, all.as_mut_ptr(), all.len() as u32, &mut needs)
        };
        match status {
            0.. => return Some(all),
            // More may begin until it is asked again.
            TOO_SMALL => all = vec![0; all.len().max(needs as usize) * 2],
            _ => return None,
        }
    }
}

/// The name that its program gave the thread.
fn called(thread: u32) -> String {
    // SAFETY: the handle is closed here, and what Windows made for the name is freed once, after it was read
    // up to the zero that ends it.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return "?".into();
        }
        let mut name = null_mut();
        let said = GetThreadDescription(handle, &mut name);
        CloseHandle(handle);
        if said < 0 || name.is_null() {
            return String::new();
        }
        let length = (0..).take_while(|&at| *name.add(at) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, length));
        LocalFree(name.cast());
        text
    }
}
