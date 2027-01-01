//! What a host thread's stack keeps of the computer's memory, which a thread that waits for long
//! gives back.
//!
//! On Linux a guest thread's host thread has its stack in the guest's own layout, and no wait of
//! it ends for this.

#[cfg_attr(windows, path = "stack.mingw.rs")]
#[cfg_attr(target_os = "macos", path = "stack.macos.rs")]
mod host;

pub use host::give_back;
#[cfg(windows)]
pub use host::{clear_ahead, wipe, Whose};

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses `deep` KiB of the stack or a little more, and says a number that only comes of all
    /// of them.
    #[inline(never)]
    fn used(deep: u32) -> u64 {
        let mut here = [0u8; 1 << 10];
        std::hint::black_box(&mut here).fill(deep as u8);
        let below = if deep > 1 { used(deep - 1) } else { 0 };
        below
            + std::hint::black_box(&here)
                .iter()
                .map(|&byte| u64::from(byte))
                .sum::<u64>()
    }

    #[test]
    fn nfr1_a_thread_that_waits_gives_back_the_stack_it_does_not_use() {
        let thread = std::thread::Builder::new().stack_size(1 << 20);
        let waited = thread.spawn(|| {
            let mine = std::hint::black_box([7u8; 9 << 10]);
            let first = used(100);
            #[cfg(windows)]
            {
                let before = host::held();
                assert!(before > 100 << 10);
                let took = host::try_give_back();
                let held = host::held();
                assert!(
                    held <= 64 << 10,
                    "{held} bytes of {before}, and the host took {took:?}"
                );
            }
            #[cfg(not(windows))]
            give_back();
            // What functions have now is as it was, and the rest is there to be used again.
            assert!(std::hint::black_box(&mine).iter().all(|&byte| byte == 7));
            assert_eq!(used(100), first);
            give_back();
            assert_eq!(used(200), used(200));
        });
        waited.unwrap().join().unwrap();
    }

    /// Leaves `mark` in `deep` KiB of the stack, and says where the last of it is.
    #[cfg(windows)]
    #[inline(never)]
    fn marked(mark: u64, deep: u32) -> usize {
        let mut here = [0u64; 128];
        std::hint::black_box(&mut here).fill(mark);
        let at = std::hint::black_box(here.as_ptr()) as usize;
        match deep {
            1 => at,
            _ => std::hint::black_box(marked(mark, deep - 1)),
        }
    }

    /// How often `mark` is in the stack from `low` up to `high`.
    #[cfg(windows)]
    fn marks(mark: u64, low: usize, high: usize) -> usize {
        (low..high)
            .step_by(8)
            // SAFETY: a word of a stack that was used that deep, which stays readable.
            .filter(|&at| unsafe { (at as *const u64).read_volatile() } == mark)
            .count()
    }

    /// What a function has not written yet of its own place on the stack is what a call before it left there.
    #[cfg(windows)]
    #[test]
    fn x_fr23_the_next_functions_find_nothing_of_the_calls_that_are_over() {
        let mark = 0x7_1C3A_55E3;
        let thread = std::thread::Builder::new().stack_size(1 << 20);
        let looks = thread.spawn(move || {
            let low = marked(mark, 12);
            assert!(marks(mark, low, low + (6 << 10)) > 500);
            clear_ahead();
            assert_eq!(marks(mark, low, low + (6 << 10)), 0);
        });
        looks.unwrap().join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn x_fr23_a_wiped_stack_has_nothing_of_the_calls_that_are_over() {
        use std::sync::mpsc::channel;
        // Of the thread that wipes, and of one that waits meanwhile.
        let (say, said) = channel();
        let (go, goes) = channel::<()>();
        let other = std::thread::spawn(move || {
            let low = marked(0x7_1C3A_55E1, 40);
            say.send((Whose::mine().unwrap(), low)).unwrap();
            goes.recv().unwrap();
            assert_eq!(marks(0x7_1C3A_55E1, low, low + (30 << 10)), 0);
        });
        let (whose, theirs) = said.recv().unwrap();
        let mine = std::thread::spawn(move || {
            let kept = std::hint::black_box([0x7_1C3A_55E2u64; 16]);
            let low = marked(0x7_1C3A_55E2, 40);
            assert!(marks(0x7_1C3A_55E2, low, low + (30 << 10)) > 1000);
            assert!(marks(0x7_1C3A_55E1, theirs, theirs + (30 << 10)) > 1000);
            wipe(&[whose]).unwrap();
            assert_eq!(marks(0x7_1C3A_55E2, low, low + (30 << 10)), 0);
            assert!(std::hint::black_box(&kept)
                .iter()
                .all(|&word| word == 0x7_1C3A_55E2));
        });
        mine.join().unwrap();
        go.send(()).unwrap();
        other.join().unwrap();
    }

    /// Calls `call` with `word`, with the stack pointer `down` bytes further down than it is.
    ///
    /// # Safety
    ///
    /// `down` is a multiple of 16, the stack has that much and what `call` needs, touched before,
    /// and `call` may be called with `word`.
    #[cfg(windows)]
    unsafe fn further_down(down: usize, call: extern "C" fn(usize), word: usize) {
        // SAFETY: the stack pointer is as it was afterwards, from a register that a function
        // leaves as it finds it, and all others that a function may change are named. A function
        // on x86_64 has 32 bytes above its return address.
        unsafe {
            #[cfg(target_arch = "x86_64")]
            std::arch::asm!(
                "mov r12, rsp",
                "sub rsp, {down}",
                "call {call}",
                "mov rsp, r12",
                down = in(reg) down + 32,
                call = in(reg) call,
                in("rcx") word,
                out("r12") _,
                clobber_abi("C"),
            );
            #[cfg(target_arch = "aarch64")]
            std::arch::asm!(
                "mov x20, sp",
                "sub sp, sp, {down}",
                "blr {call}",
                "mov sp, x20",
                down = in(reg) down,
                call = in(reg) call,
                in("x0") word,
                out("x20") _,
                clobber_abi("C"),
            );
        }
    }

    /// Gives back the stack below this function, which has words of its own there before and after,
    /// and counts in the word at `at` that they and what it uses again are right.
    #[cfg(windows)]
    extern "C" fn gives_back(at: usize) {
        let mine: [usize; 40] = std::array::from_fn(|index| at ^ index);
        let mine = std::hint::black_box(mine);
        let first = used(24);
        give_back();
        let kept = (std::hint::black_box(&mine).iter().enumerate())
            .all(|(index, &word)| word == at ^ index);
        // SAFETY: the word is the caller's, who waits, and nobody else has it.
        let right = unsafe { &mut *(at as *mut usize) };
        *right += usize::from(kept && used(24) == first);
    }

    /// Where in a page the functions of the thread end is the host's to say, and it differs from
    /// one thread to the next.
    #[test]
    #[cfg(windows)]
    fn nfr1_a_thread_goes_on_wherever_in_a_page_its_stack_ends_as_it_gives_back() {
        let thread = std::thread::Builder::new().stack_size(1 << 20);
        let goes_on = thread.spawn(|| {
            let mine = std::hint::black_box([7u8; 9 << 10]);
            // The stack grows by a page at a time, and the steps below may be larger.
            used(100);
            let mut right = 0usize;
            let places = 4096 / 16;
            for place in 0..places {
                // SAFETY: the stack is large enough and was touched, and the word outlives the call.
                unsafe { further_down(place * 16, gives_back, &raw mut right as usize) };
                assert_eq!(std::hint::black_box(right), place + 1, "at place {place}");
                assert!(std::hint::black_box(&mine).iter().all(|&byte| byte == 7));
            }
        });
        goes_on.unwrap().join().unwrap();
    }
}
