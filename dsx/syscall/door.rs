//! The way of a guest thread into the kernel's code in its own compartment, and back.
//!
//! The instructions of the way are each processor's own: `door_x86_64.rs` and `door_aarch64.rs`. What
//! they do is the same. They change from the process's page tables to the kernel's, put the thread's
//! registers on its kernel stack as the kernel's `struct pt_regs`, and enter one function of the
//! kernel's, for a call, for a touch of memory that the process does not have and for an interrupt of the
//! kernel's processor. What is here is what that function, the host and both ways agree on.

#[cfg(target_arch = "aarch64")]
#[path = "door_aarch64.rs"]
mod native;
#[cfg(target_arch = "x86_64")]
#[path = "door_x86_64.rs"]
mod native;

pub use native::*;

/// What the word in the kernel's memory says of where a thread is: in its own code, in the kernel's
/// code in its compartment, or gone from there in the middle of the kernel's work, with its
/// registers in the kernel's memory.
pub const USER: u32 = 0;
pub const INSIDE: u32 = 1;
pub const OUTSIDE: u32 = 2;

/// The kernel's own words of what the two have in common.
const KERNELS_DOOR: &str = include_str!("../kernel/linux/arch/hosted/include/asm/door.h");

/// Where the kernel's code notes how far it is with its work, from the end of the thread's registers on the
/// kernel stack, which is `below_end` bytes from the stack's own: a word near that end. The kernel says
/// where both are.
const fn note(below_end: u64) -> u64 {
    let stack = include_str!("../kernel/linux/arch/hosted/include/asm/stack.h");
    let from_end = said(stack, "HOSTED_STACK_NOTE");
    assert!(
        from_end <= said(stack, "HOSTED_STACK_WORDS"),
        "the kernel's functions use the word for the note as stack"
    );
    assert!(
        from_end * 8 <= below_end,
        "the note lies where the thread's registers go"
    );
    below_end - from_end * 8
}

/// The number that `header` defines `name` as: one alone, or a sum of some.
const fn said(header: &str, name: &str) -> u64 {
    const DEFINES: &[u8] = b"#define ";
    let (header, name) = (header.as_bytes(), name.as_bytes());
    let mut line = 0;
    while line + DEFINES.len() + name.len() < header.len() {
        let mut same = 0;
        while same < DEFINES.len() && header[line + same] == DEFINES[same] {
            same += 1;
        }
        while same >= DEFINES.len()
            && same < DEFINES.len() + name.len()
            && header[line + same] == name[same - DEFINES.len()]
        {
            same += 1;
        }
        let mut at = line + same;
        if same == DEFINES.len() + name.len() && matches!(header[at], b' ' | b'\t') {
            let (mut sum, mut number, mut digits) = (0, 0, 0);
            while at < header.len() && !matches!(header[at], b'\r' | b'\n') {
                match header[at] {
                    digit @ b'0'..=b'9' => {
                        number = number * 10 + (digit - b'0') as u64;
                        digits += 1;
                    }
                    b'+' => {
                        sum += number;
                        number = 0;
                    }
                    b' ' | b'\t' | b'(' | b')' => {}
                    _ => panic!("the kernel's header has more than a sum of numbers there"),
                }
                at += 1;
            }
            assert!(digits > 0, "the kernel's header has no number there");
            return sum + number;
        }
        while line < header.len() && header[line] != b'\n' {
            line += 1;
        }
        line += 1;
    }
    panic!("the kernel's header does not define it")
}

/// Where a thread's kernel work begins. The addresses are the kernel's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Door {
    /// The end of the thread's registers on its kernel stack: `struct pt_regs` is right below it.
    /// On x86-64 the kernel's functions need its last digit to be 8, on ARM64 it is a multiple of 16.
    pub stack: u64,
    /// The 32-bit word that says where the thread is.
    pub state: u64,
    /// The function the thread enters, with the address of its registers as the argument. The
    /// thread goes back to its own code when the function returns, with what the registers say then.
    /// The second argument is 0 for a call. For a touch of memory it is what the processor says of it (the
    /// error code on x86-64, the syndrome on ARM64), which is never 0 for a thread's own code, and the
    /// third is the address.
    /// For a thread that was stopped for an interrupt it is the highest bit alone.
    pub enter: u64,
}

/// The second argument of [`Door::enter`] for a thread that was stopped in its own code, for an interrupt
/// of the kernel's processor. No error code or syndrome has the bit.
pub(crate) const INTERRUPTED: u64 = 1 << 63;

/// What [`Slot::asked`] says: somebody has the thread stop, or a touch is done with and the host has
/// something to do in the thread's process before its code goes on.
pub(crate) const ASKED_STOP: u64 = 1;
pub(crate) const ASKED_TOUCH: u64 = 2;
/// The kernel's code set it (`inside_x86_64.S`, on x86-64): a call took something of the process's memory away,
/// and no other thread's code runs, so the thread does it itself before its own code goes on.
pub(crate) const ASKED_CHANGES: u64 = said(KERNELS_DOOR, "HOSTED_ASKED_CHANGES");
const _: () = assert!(ASKED_CHANGES & (ASKED_STOP | ASKED_TOUCH) == 0);
/// The number that the kernel's code rings with ([`crate::Exit::Rings`]) to have the process apply what is
/// queued for it, in place of a processor's.
pub const RINGS_CHANGES: u64 = said(KERNELS_DOOR, "HOSTED_RINGS_CHANGES");
