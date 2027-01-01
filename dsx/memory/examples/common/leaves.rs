//! How pages leave the computer's memory, for the examples that ask Windows what becomes of them.

use std::ptr::null;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::{
    VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const PAGE: usize = 4096;
const PIECE: usize = 64 << 20;

pub fn memory() -> MEMORYSTATUSEX {
    // SAFETY: a plain structure of the size it says, which the call fills.
    unsafe {
        let mut now: MEMORYSTATUSEX = std::mem::zeroed();
        now.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        assert_ne!(GlobalMemoryStatusEx(&mut now), 0);
        now
    }
}

/// Memory of this process filled with what cannot be compressed. It goes with the value.
pub struct Filler {
    pieces: Vec<*mut u64>,
    seed: u64,
}

impl Filler {
    pub fn new() -> Self {
        Self {
            pieces: Vec::new(),
            seed: 0x9e37_79b9_7f4a_7c15,
        }
    }

    /// Fills [`PIECE`] bytes more, or says `false` where Windows has none.
    pub fn more(&mut self) -> bool {
        // SAFETY: new memory of this value's own.
        let piece =
            unsafe { VirtualAlloc(null(), PIECE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        if piece.is_null() {
            return false;
        }
        for at in 0..PIECE / 8 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            // SAFETY: inside the piece.
            unsafe { piece.cast::<u64>().add(at).write_volatile(self.seed) };
        }
        self.pieces.push(piece.cast());
        true
    }

    /// Writes to each page of piece `number`, counted around, so that it is in memory again.
    #[allow(dead_code)]
    pub fn touch(&mut self, number: usize) {
        let Some(&piece) = self.pieces.get(number % self.pieces.len().max(1)) else {
            return;
        };
        for page in 0..PIECE / PAGE {
            // SAFETY: inside the piece.
            unsafe {
                let word = piece.add(page * PAGE / 8);
                word.write_volatile(word.read_volatile().wrapping_add(1));
            }
        }
    }

    pub fn mib(&self) -> usize {
        (self.pieces.len() * PIECE) >> 20
    }
}

impl Drop for Filler {
    fn drop(&mut self) {
        for piece in self.pieces.drain(..) {
            // SAFETY: made by this value, and used by nobody else.
            unsafe { VirtualFree(piece.cast(), 0, MEM_RELEASE) };
        }
    }
}

/// Has other memory take the place of what is not in use: all but `leave` bytes of the computer's are filled,
/// and some more than that.
#[allow(dead_code)]
pub fn fill(leave: u64) {
    let (mut filler, since, mut more) = (Filler::new(), Instant::now(), 0);
    while more < 16 {
        // What Windows has yet to write out counts as used for a while.
        more += usize::from(memory().ullAvailPhys <= leave);
        if !filler.more() {
            break;
        }
    }
    let now = memory();
    println!(
        "filled {} MiB in {:.1} s; {} MiB free, {} MiB promised beyond that",
        filler.mib(),
        since.elapsed().as_secs_f32(),
        now.ullAvailPhys >> 20,
        (now.ullTotalPageFile - now.ullAvailPageFile)
            .saturating_sub(now.ullTotalPhys - now.ullAvailPhys)
            >> 20
    );
}

/// How long the first touch of each of `pages` pages takes, from `view` on, which are there to be read.
#[allow(dead_code)]
pub fn touches(view: *const u8, pages: usize) -> Vec<Duration> {
    let touch = |page: usize| {
        let since = Instant::now();
        // SAFETY: the caller's view has the page.
        unsafe { view.add(page * PAGE).read_volatile() };
        since.elapsed()
    };
    (0..pages).map(touch).collect()
}

/// How long the touch of a page takes at most that is in memory and in no working set: all but one of a hundred of
/// the `pages` that begin at `view`, which are in memory and were just taken out of this process's.
#[allow(dead_code)]
pub fn in_memory(view: *const u8, pages: usize) -> Duration {
    let mut took = touches(view, pages);
    took.sort();
    took[pages - pages / 100]
}
