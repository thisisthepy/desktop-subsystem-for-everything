//! What a processor of the kernel waits for of a host process of the guest.
//!
//! A processor stops while it waits for such a process's word, and with it whatever the kernel wants
//! of that processor. A process that gives none would stop all of Android, so somebody has to see
//! which process a processor waits for, without asking the processor. Whoever is about to wait notes
//! it ([`noted`]): the process's number on the host and what is wanted of it, as one value in a word
//! that only the processor's own thread writes. The kernel's timer reads it, and only when the
//! processor did not follow a timer up for long (`crate::time`).
//!
//! A thread of this process that is no processor of the kernel notes nothing: it holds up nobody.

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    /// The word of the processor that the calling thread is.
    static WORD: Cell<*const AtomicU64> = const { Cell::new(std::ptr::null()) };
}

/// What is wanted of the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Wait {
    Code = 1,
    Changes,
    Program,
    Registers,
    State,
    Breakpoints,
    Keys,
    Word,
    Call,
    Thread,
    Pages,
    Socket,
    Files,
    Lock,
    Empty,
}

impl Wait {
    const ALL: [Wait; 15] = [
        Wait::Code,
        Wait::Changes,
        Wait::Program,
        Wait::Registers,
        Wait::State,
        Wait::Breakpoints,
        Wait::Keys,
        Wait::Word,
        Wait::Call,
        Wait::Thread,
        Wait::Pages,
        Wait::Socket,
        Wait::Files,
        Wait::Lock,
        Wait::Empty,
    ];

    /// What the process has to do, in words.
    pub fn says(self) -> &'static str {
        match self {
            Wait::Code => "leave the guest's code",
            Wait::Changes => "apply the changes of its memory",
            Wait::Program => "go on with another program",
            Wait::Registers => "give a thread's registers",
            Wait::State => "give or take a thread's vector registers",
            Wait::Breakpoints => "take a thread's breakpoints",
            Wait::Keys => "take a thread's keys",
            Wait::Word => "change a word of its memory",
            Wait::Call => "make a call on the host",
            Wait::Thread => "start a thread",
            Wait::Pages => "let go of the pages of a thread that ended",
            Wait::Socket => "make a socket",
            Wait::Files => "say which pages it holds",
            Wait::Lock => "let go of a lock of the kernel's",
            Wait::Empty => "empty itself for the next child",
        }
    }
}

/// What the word of a processor says that waits, or `None` for one that does not.
pub fn told(word: u64) -> Option<(u32, Wait)> {
    let wait = Wait::ALL.into_iter().find(|&it| it as u64 == word & 0xff)?;
    Some(((word >> 8) as u32, wait))
}

/// Runs `run` on the calling thread as a processor whose waits are noted in `word`.
pub fn noting_in<T>(word: &AtomicU64, run: impl FnOnce() -> T) -> T {
    struct Before(*const AtomicU64);
    impl Drop for Before {
        fn drop(&mut self) {
            WORD.set(self.0);
        }
    }
    let _before = Before(WORD.replace(word));
    run()
}

/// The calling thread waits, until this is dropped, for the process of number `process` on the host.
/// Said also before a lock that is held while somebody waits for the process: whoever holds it may be
/// no processor.
#[must_use]
pub fn noted(process: u32, wait: Wait) -> Noted {
    let word = WORD.get();
    // SAFETY: `noting_in`, which this thread is inside, has the word borrowed.
    let before = unsafe { word.as_ref() }.map_or(0, |word| {
        let before = word.load(Ordering::Relaxed);
        word.store(u64::from(process) << 8 | wait as u64, Ordering::Relaxed);
        before
    });
    Noted {
        word,
        before,
        _this_thread: PhantomData,
    }
}

/// See [`noted`].
pub struct Noted {
    word: *const AtomicU64,
    before: u64,
    _this_thread: PhantomData<*const ()>,
}

impl Drop for Noted {
    fn drop(&mut self) {
        // SAFETY: as in `noted`: a value of this kind stays on the thread, inside that call.
        if let Some(word) = unsafe { self.word.as_ref() } {
            word.store(self.before, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr5_only_a_processor_notes_whom_it_waits_for() {
        let word = AtomicU64::new(0);
        let says = || told(word.load(Ordering::Relaxed));
        drop(noted(7, Wait::Code));
        assert_eq!(says(), None);
        noting_in(&word, || {
            let outer = noted(u32::MAX, Wait::Thread);
            assert_eq!(says(), Some((u32::MAX, Wait::Thread)));
            // One inside another, as before a lock and then for the answer.
            drop(noted(8, Wait::Files));
            assert_eq!(says(), Some((u32::MAX, Wait::Thread)));
            // Another thread is not this processor.
            std::thread::scope(|scope| {
                scope.spawn(|| drop(noted(9, Wait::Code)));
            });
            assert_eq!(says(), Some((u32::MAX, Wait::Thread)));
            drop(outer);
            assert_eq!(says(), None);
        });
        drop(noted(7, Wait::Code));
        assert_eq!(says(), None);
        for (index, wait) in Wait::ALL.into_iter().enumerate() {
            assert_eq!(told(5 << 8 | (index as u64 + 1)), Some((5, wait)));
        }
    }
}
