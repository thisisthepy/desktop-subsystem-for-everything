//! The program that answers for a guest process, on macOS: its line of questions is one of a pair of
//! connected Unix sockets, which is its input. Each question comes with both ends of its two pipes, and
//! the sockets of the ways it finds go back over the same line, each behind the number of its request.
//! It writes to a pipe of its own when it has answered everything.
//!
//! It is in the sandbox that the guest processes are in, as each program that the kernel's process
//! starts is: the host lets none of them take on another.

use super::{locked, takes_no_more, Question, ANSWERS};
use crate::above::Above;
use crate::child::Child;
use crate::kernel::{self, Hands, Wanted, CHANNEL};
use crate::names::{one_way, Ends};
use crate::priority::Level;
use crate::process_end::ProcessEnd;
use crate::tie::follow_parent;
use dsx_kernel::links::{hear, Fetch, Fetched, Hearing, PipeEnd};
use std::io::{BufRead, Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// What gives the socket of a way that was found. A question of names has none.
pub(super) type Given = Option<Wanted>;

/// One run of the program.
pub(super) struct Run {
    held: Arc<Held>,
    _idle: Hearing,
    _end: ProcessEnd,
}

struct Held {
    child: Arc<Mutex<Child>>,
    id: u32,
    /// Its line, with what it hands over.
    hands: Arc<Hands>,
    /// Nothing more goes over the line.
    over: Mutex<bool>,
    ended: Arc<AtomicBool>,
}

/// `pipe`, for the guest's connections, which close it.
pub(super) fn end_of(pipe: Ends) -> PipeEnd {
    let (reads, writes) = pipe.into_parts();
    PipeEnd {
        reads: reads.into_raw_fd() as usize,
        writes: Some(writes.into_raw_fd() as usize),
    }
}

/// What has the socket that a program handed over be the kernel's.
pub(super) fn fetch(given: Given) -> Fetch {
    Box::new(move |handle| {
        let wanted = given.ok_or(ErrorKind::NotFound)?;
        wanted.came(handle)?;
        Ok(Fetched::Shared(Box::new(move || {
            Ok(wanted.alone()?.into_raw_fd() as usize)
        })))
    })
}

impl Run {
    pub(super) fn start(
        program: &Path,
        _above: Option<&Above>,
        stays: Arc<AtomicBool>,
    ) -> Result<Self> {
        let (line, theirs) = kernel::pair()?;
        let (says, says_theirs) = one_way()?;
        // Nobody waits at either end.
        kernel::at_once(&says)?;
        kernel::at_once(&says_theirs)?;
        let child = kernel::start_child(
            program,
            &[ANSWERS],
            theirs.as_raw_fd(),
            &[says_theirs.as_raw_fd()],
        )?;
        drop((theirs, says_theirs));
        let id = child.id();
        let child = Arc::new(Mutex::new(child));
        let ended = Arc::new(AtomicBool::new(false));
        let held = Arc::new(Held {
            hands: Hands::new(line, child.clone()),
            child: child.clone(),
            id,
            over: Mutex::new(false),
            ended: ended.clone(),
        });
        let idle = Arc::downgrade(&held);
        let heard = hear(says, move |fd| {
            let Some(held) = idle.upgrade() else {
                return false;
            };
            let mut said = [0u8; 16];
            // SAFETY: the room is this frame's, and the pipe has no call of it wait.
            let came = unsafe { libc::read(fd, said.as_mut_ptr().cast(), said.len()) };
            if came > 0 && !stays.load(Ordering::SeqCst) {
                held.take_no_more();
            }
            came > 0 || (came < 0 && Error::last_os_error().kind() == ErrorKind::WouldBlock)
        });
        let followed = heard.and_then(|idle| {
            let end = ProcessEnd::of(id, move || {
                let alone = !ended.swap(true, Ordering::AcqRel);
                // The host keeps an ended process until its maker looked.
                match locked(&child).wait() {
                    Ok(status) if status.success() || !alone => {}
                    how => eprintln!(
                        "the process {id} that asked names for a guest process ended: {how:?}"
                    ),
                }
            })?;
            Ok((idle, end))
        });
        match followed {
            Ok((idle, end)) => Ok(Self {
                held,
                _idle: idle,
                _end: end,
            }),
            Err(error) => {
                held.end();
                Err(error)
            }
        }
    }

    pub(super) fn give(&self, question: Question, pipe: &Ends) -> Result<Given> {
        let over = locked(&self.held.over);
        if *over || self.ended() {
            return Err(takes_no_more());
        }
        let hands = &self.held.hands;
        let wanted = (question == Question::Proxy).then(|| hands.wants());
        let number = wanted.as_ref().map_or(0, Wanted::number);
        let sent = hands.give(&told(question, number), &pipe.numbers());
        if let Err(error) = sent {
            if let Some(wanted) = wanted {
                wanted.never_asked();
            }
            return Err(error);
        }
        Ok(wanted)
    }

    pub(super) fn take_no_more(&self) {
        self.held.take_no_more();
    }

    pub(super) fn give_level(&self, level: Level) {
        let child = locked(&self.held.child);
        // Its number is no other process's as long as nobody waited for its end.
        if !self.ended() {
            if let Err(why) = crate::priority::give(child.id() as libc::pid_t, level) {
                eprintln!("who asks names for a guest process could not be made {level:?}: {why}");
            }
        }
    }

    pub(super) fn id(&self) -> u32 {
        self.held.id
    }

    pub(super) fn ended(&self) -> bool {
        self.held.ended.load(Ordering::Acquire)
    }

    pub(super) fn end(&self) {
        self.held.end();
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // What it left on its line is let go of behind this, once nobody else has it.
        self.end();
    }
}

impl Held {
    /// The program answers what came over its line so far, and then ends.
    fn take_no_more(&self) {
        let mut over = locked(&self.over);
        if !std::mem::replace(&mut *over, true) {
            self.hands.gives_no_more();
        }
    }

    fn end(&self) {
        self.ended.store(true, Ordering::Release);
        let mut child = locked(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// A question as it goes over the line: its kind, and the number of a request to a proxy.
fn told(question: Question, number: u32) -> [u8; QUESTION] {
    let mut told = [question as u8; QUESTION];
    told[1..].copy_from_slice(&number.to_ne_bytes());
    told
}

const QUESTION: usize = 5;

/// Where the line goes: behind every pipe that a question is answered on. The host lets go of what an
/// ended process had from the last number to the first. So whoever finds that a pipe ended with the
/// process finds that it takes no more questions either, and starts another run for the next.
const LINE_FROM: RawFd = 1000;

/// The line, for the threads that hand sockets over.
static LINE: OnceLock<RawFd> = OnceLock::new();

/// Hands the socket `fd` of the way of request `number` to the kernel's process, or says that there is none.
pub(crate) fn hand_over(number: u32, fd: Option<RawFd>) -> Result<()> {
    let line = *LINE.get().ok_or(ErrorKind::NotConnected)?;
    kernel::send_all(line, &number.to_ne_bytes(), fd)
}

/// The line of questions, in the program.
pub(super) struct Line(RawFd);

impl Line {
    /// The next question and its pipes, or `None` once the line ended.
    pub(super) fn next(&mut self) -> Option<(u8, Option<(Ends, crate::proxy::Hand)>)> {
        let (got, told, mut came) = kernel::receive_every::<QUESTION>(self.0, false);
        if got != QUESTION as isize {
            return None;
        }
        let [kind, number @ ..] = told;
        let hand = crate::proxy::Hand::of(u32::from_ne_bytes(number));
        let writes = came.pop();
        let pipe = (came.pop().zip(writes)).map(|(reads, writes)| Ends::new(reads, writes));
        Some((kind, pipe.map(|pipe| (pipe, hand))))
    }
}

/// Says that this process has answered everything.
pub(super) struct Idle(OwnedFd);

impl Idle {
    pub(super) fn say(&self) {
        // A kernel's process that did not hear of it yet, or is gone, needs no other word.
        // SAFETY: a byte of this frame's, and a pipe of this value's, which has no write wait.
        unsafe { libc::write(self.0.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
    }
}

/// Makes this process one that answers.
pub(super) fn begin(_input: impl BufRead) -> Result<(Line, Idle)> {
    follow_parent()?;
    // SAFETY: plain values, room for the limits, and descriptors that the process was started with.
    let (line, idle) = unsafe {
        let mut most: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut most) == 0 {
            let wanted = LINE_FROM as libc::rlim_t + 24;
            most.rlim_cur = most.rlim_cur.max(wanted.min(most.rlim_max));
            libc::setrlimit(libc::RLIMIT_NOFILE, &most);
        }
        let line = libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, LINE_FROM);
        // The input is the output for errors then, so that the line ends with its one other end.
        if line < 0 || libc::dup2(libc::STDERR_FILENO, libc::STDIN_FILENO) < 0 {
            return Err(Error::last_os_error());
        }
        (line, OwnedFd::from_raw_fd(CHANNEL))
    };
    let _ = LINE.set(line);
    Ok((Line(line), Idle(idle)))
}
