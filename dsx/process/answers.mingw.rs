//! The program that answers for a guest process, on Windows: its line of questions is the pipe that is its
//! input. The kernel's process makes the ends of the pipes in it itself, as it does in a guest process,
//! and says over the line which handle is for what. The program sets an event when it has answered
//! everything.
//!
//! It starts with a token of its own ([`guests::Whose::Answers`]): the network, and neither the
//! hypervisor nor anything that is the kernel's.

use super::{locked, takes_no_more, Question, ANSWERS};
use crate::above::Above;
use crate::child::{self, Child};
use crate::contain::host::guests;
use crate::kernel::Bell;
use crate::names;
use crate::priority::Level;
use crate::tie::Tie;
use dsx_kernel::links::{Fetch, Fetched, PipeEnd};
use dsx_memory::peer::Right;
use dsx_memory::Peer;
use std::fs::File;
use std::io::{BufRead, Error, ErrorKind, Result, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_NOWAIT};
use windows_sys::Win32::System::Threading::SetEvent;

/// A word over the line: what it is of, and a handle of the program's own.
type Word = [u8; 16];

/// What the first word is of, whose handle is the event that the program sets. Every other is of a
/// [`Question`].
const IDLE: u64 = u64::MAX;

fn word(what: u64, handle: usize) -> Word {
    let mut word = [0; 16];
    word[..8].copy_from_slice(&what.to_le_bytes());
    word[8..].copy_from_slice(&(handle as u64).to_le_bytes());
    word
}

/// What gives the socket of a way that was found: the run that has it.
pub(super) type Given = Arc<Held>;

/// One run of the program.
pub(super) struct Run {
    held: Arc<Held>,
    _idle: Bell,
    /// It ends when this goes, and with the kernel's process, however that ends.
    _tie: Tie,
}

pub(super) struct Held {
    child: Mutex<Child>,
    id: u32,
    peer: Peer,
    /// Until nothing more goes over it.
    line: Mutex<Option<File>>,
}

/// `pipe`, for the guest's connections, which close it.
pub(super) fn end_of(pipe: OwnedHandle) -> PipeEnd {
    (pipe.into_raw_handle() as usize).into()
}

/// What has the socket that a program told of be the kernel's ([`handle`]).
pub(super) fn fetch(given: Given) -> Fetch {
    Box::new(move |handle| given.fetch(handle).map(Fetched::Own))
}

impl Run {
    pub(super) fn start(
        program: &Path,
        above: Option<&Above>,
        stays: Arc<AtomicBool>,
    ) -> Result<Self> {
        let tie = Tie::new()?;
        let above = above.map(|above| &above.0);
        let (child, line) = child::start_as(
            program,
            &[ANSWERS],
            None,
            above,
            &tie.0,
            guests::Whose::Answers,
        )?;
        does_not_wait(&line)?;
        let heard: Arc<OnceLock<Weak<Held>>> = Arc::default();
        let says = heard.clone();
        let rang = Arc::new(OnceLock::<Box<dyn Fn() + Send + Sync>>::new());
        let _ = rang.set(Box::new(move || {
            if stays.load(Ordering::SeqCst) {
                return;
            }
            if let Some(held) = says.get().and_then(Weak::upgrade) {
                held.take_no_more();
            }
        }));
        let idle = Bell::new(&rang)?;
        let peer = Peer::of(&child)?;
        let held = Arc::new(Held {
            id: child.id(),
            child: Mutex::new(child),
            peer,
            line: Mutex::new(Some(line)),
        });
        let _ = heard.set(Arc::downgrade(&held));
        // First of all, so that it has it before it can have answered anything.
        held.say(IDLE, idle.handle(), Right::Set)?;
        Ok(Self {
            held,
            _idle: idle,
            _tie: tie,
        })
    }

    pub(super) fn give(&self, question: Question, pipe: &OwnedHandle) -> Result<Given> {
        self.held
            .say(question as u64, names::value(pipe), Right::Talk)?;
        Ok(self.held.clone())
    }

    pub(super) fn take_no_more(&self) {
        self.held.take_no_more();
    }

    pub(super) fn give_level(&self, level: Level) {
        let given = crate::priority::give(locked(&self.held.child).as_handle(), level);
        if let Err(why) = given {
            eprintln!("who asks names for a guest process could not be made {level:?}: {why}");
        }
    }

    pub(super) fn id(&self) -> u32 {
        self.held.id
    }

    pub(super) fn ended(&self) -> bool {
        !matches!(locked(&self.held.child).try_wait(), Ok(None))
    }

    pub(super) fn end(&self) {
        let mut child = locked(&self.held.child);
        if child.kill().is_ok() {
            // Its file is in use until then.
            let _ = child.wait();
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.end();
    }
}

impl Held {
    /// Gives the program a handle of its own to what `handle` is here, with `right` alone, and tells it so.
    fn say(&self, what: u64, handle: usize, right: Right) -> Result<()> {
        let line = locked(&self.line);
        let mut line = line.as_ref().ok_or_else(takes_no_more)?;
        let theirs = self.peer.give(handle, right)?;
        let said = match line.write(&word(what, theirs)) {
            Ok(16) => return Ok(()),
            // The line has no room, or not for a whole word.
            Ok(0) => ErrorKind::WouldBlock.into(),
            Ok(_) => Error::other("part of a question went to who answers names"),
            Err(error) => error,
        };
        self.peer.take(theirs);
        Err(said)
    }

    /// The program answers what came over its line so far, and then ends.
    fn take_no_more(&self) {
        // Windows keeps what was written until it was read.
        drop(locked(&self.line).take());
    }

    /// A handle of this process's for the socket that the program told as `handle` ([`handle`]).
    fn fetch(&self, handle: usize) -> Result<usize> {
        if handle >> 32 != self.id as usize {
            return Err(ErrorKind::NotFound.into());
        }
        self.peer.fetch(handle & u32::MAX as usize)
    }
}

/// Has a write to `line` that finds no room return at once: nobody here waits for the program.
fn does_not_wait(line: &File) -> Result<()> {
    let mode = PIPE_NOWAIT;
    // SAFETY: an open pipe, whose other two settings stay as they are.
    let set =
        unsafe { SetNamedPipeHandleState(line.as_raw_handle() as HANDLE, &mode, null(), null()) };
    match set {
        0 => Err(Error::last_os_error()),
        _ => Ok(()),
    }
}

/// What the kernel's process fetches the socket `socket` of this process by ([`fetch`]): it says whose it
/// is too, so that nothing else is taken for it once this process ended.
pub(crate) fn handle(socket: u64) -> u64 {
    // Only the low half of a handle means anything.
    u64::from(std::process::id()) << 32 | (socket & u64::from(u32::MAX))
}

/// The line of questions, in the program.
pub(super) struct Line<R>(R);

impl<R: BufRead> Line<R> {
    fn word(&mut self) -> Option<(u64, usize)> {
        let mut word: Word = [0; 16];
        self.0.read_exact(&mut word).ok()?;
        let [what, handle] = [0, 8].map(|at| {
            let half: [u8; 8] = word[at..at + 8].try_into().unwrap_or_default();
            u64::from_le_bytes(half)
        });
        Some((what, handle as usize))
    }

    /// The next question and the end of its pipe, or `None` once the line ended.
    pub(super) fn next(&mut self) -> Option<(u8, Option<(File, crate::proxy::Hand)>)> {
        let (kind, pipe) = self.word()?;
        // SAFETY: the kernel's process gave this process the handle, for this alone.
        let pipe = unsafe { names::open(pipe) };
        Some((kind as u8, Some((pipe, crate::proxy::Hand))))
    }
}

/// Says that this process has answered everything.
pub(super) struct Idle(OwnedHandle);

impl Idle {
    pub(super) fn say(&self) {
        // SAFETY: the event is open for as long as this is there.
        unsafe { SetEvent(self.0.as_raw_handle() as HANDLE) };
    }
}

/// Makes this process one that answers.
pub(super) fn begin<R: BufRead>(input: R) -> Result<(Line<R>, Idle)> {
    let mut line = Line(input);
    match line.word() {
        // SAFETY: the kernel's process gave this process the handle, for this alone.
        Some((IDLE, event)) => Ok((line, unsafe {
            Idle(OwnedHandle::from_raw_handle(event as _))
        })),
        _ => Err(Error::other(
            "this program is started by a guest's kernel, not by hand",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr28_a_line_that_is_full_has_nobody_wait_and_loses_no_question() {
        let (reads, line) = child::pipe().unwrap();
        does_not_wait(&line).unwrap();
        let mut sent = 0;
        while (&line).write(&word(0, sent + 1)).unwrap() == 16 {
            sent += 1;
            assert!(sent < 10_000, "nothing bounds the line");
        }
        assert!(sent >= 64, "{sent}");
        // What was sent is there to be read once the line ended.
        drop(line);
        let mut line = Line(std::io::BufReader::new(File::from(reads)));
        for at in 1..=sent {
            assert_eq!(line.word(), Some((0, at)));
        }
        assert_eq!(line.word(), None);
    }

    #[test]
    fn fr28_a_socket_is_told_with_the_process_that_has_it() {
        let told = handle(0x1234);
        assert_eq!(told >> 32, u64::from(std::process::id()));
        assert_eq!(told as u32, 0x1234);
    }
}
