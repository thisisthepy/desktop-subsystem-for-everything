//! A guest thread's calls on a host with no compartment: the host process's own code catches
//! each call the host's kernel does not carry out itself ([`crate::pass`]), hands it to the
//! guest's kernel over the thread's channel, and does what the kernel answers, all on the guest
//! thread itself. Nothing here decides anything about the guest: the kernel does.
//!
//! [`carry_out`] is that exchange, whatever the host. What it needs of the thread and its process
//! is a [`Thread`]: the host's own way of reaching the thread's registers and its memory.
//!
//! On Linux, `trap.linux.rs` catches the calls as SIGSYS and runs this from the signal's handler.

#[cfg(target_os = "linux")]
#[path = "trap.linux.rs"]
mod host;
#[cfg(target_os = "linux")]
pub use host::{
    allow_descriptors, enter, files_most, guests_from, kick_signal, live, prepare, Process, Setup,
    Waiting, CODE_AT, SIGNAL_STACK,
};

use crate::channel::{Call, Channel, Frame, Reply, Request, STANDS};
use crate::pass::Narrowed;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use host::sve_length;

/// What the kernel's answers need of a guest thread that waits for them. What they need of its
/// process, its memory, its descriptors and its other threads, the kernel's process has done
/// otherwise: a guest thread may do nothing of that.
pub trait Thread {
    /// The call ends with `result`, as the host's kernel returns it.
    fn set_result(&mut self, result: u64);
    /// Where the registers and the extended state of the thread's code are in the process while the
    /// thread waits: the kernel's process reaches them there, and asks the thread nothing
    /// ([`Channel::stands_at`]).
    fn stands(&self) -> [u64; STANDS];
    /// Runs on with exactly these registers, in the order of the processor's frame
    /// ([`crate::x86_64::FRAME`], [`crate::aarch64::FRAME`]).
    fn set_frame(&mut self, frame: &Frame);
    /// Makes `call` on the host, from the process's own code, and returns what the host's kernel
    /// returned: a value, or an error's number negated.
    fn host(&mut self, call: &Call) -> u64;
    /// Makes the futex call `call` on the host ([`Reply::Wait`]) and returns as [`Thread::host`]
    /// does, with EINTR when the kernel wanted the thread meanwhile.
    fn wait(&mut self, call: &Call, place: u64, until: [u64; 2]) -> u64;
    /// Sends `narrowed` to the kernel from now on, on this thread, as [`Thread::host`] returns.
    fn narrow(&mut self, narrowed: &Narrowed) -> u64;
}

/// What the thread does once the kernel is done with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// It runs the guest's code on, with what the kernel set.
    Run,
    /// The thread ends; the process goes on.
    End,
    /// The process ends with this status.
    Exit(i32),
    /// It cannot go on: the kernel's process is gone, or asked what a thread cannot do.
    Lost(&'static str),
}

/// Tells the kernel `request` and does what it answers, until the thread may run its code again
/// or ends.
pub fn carry_out(channel: &Channel, thread: &mut dyn Thread, mut request: Request) -> After {
    loop {
        channel.stands_at(thread.stands());
        let Some(reply) = channel.request(request) else {
            return After::Lost("the guest's kernel is gone");
        };
        request = match reply {
            Reply::Return(result) => {
                thread.set_result(result);
                return After::Run;
            }
            Reply::Resume => return After::Run,

            Reply::SetFrame(frame) => {
                thread.set_frame(&frame);
                return After::Run;
            }
            // A program of the host cannot give its own threads the processor's debug registers:
            // the kernel's process gives them from outside.
            Reply::SetDebug(_) | Reply::SetDebugPairs(_) => Request::DebugSet { taken: false },
            // Nor its pointer authentication keys, which the host's kernel chooses for it.
            Reply::SetKeys { .. } => Request::KeysSet { taken: false },
            Reply::Pass(call) => {
                let result = thread.host(&call);
                thread.set_result(result);
                return After::Run;
            }
            Reply::Host(call) => Request::Done(thread.host(&call)),
            Reply::Wait { call, place, until } => Request::Done(thread.wait(&call, place, until)),
            Reply::Narrow {
                calls,
                all,
                monotonic,
            } => {
                let mut narrowed = Narrowed::from_words(calls, all);
                if monotonic {
                    narrowed.add_monotonic();
                }
                Request::Done(thread.narrow(&narrowed))
            }
            // The kernel's process does these itself on a host with no compartment, or has a thread
            // do them that runs none of the guest's code.
            Reply::Word { .. }
            | Reply::WantFrame
            | Reply::WantExtended { .. }
            | Reply::SetExtended { .. }
            | Reply::WantState
            | Reply::SetState { .. }
            | Reply::Apply
            | Reply::Renew { .. }
            | Reply::Socket(_)
            | Reply::Spawn(_)
            | Reply::Files(_)
            | Reply::LetGo(_)
            // Nor has it a compartment that is emptied, or that the kernel's code could be in.
            | Reply::Empty
            // Its threads are made by the leader of their process, each for one thread of the guest's.
            | Reply::Again
            | Reply::Enter { .. }
            | Reply::Begin { .. }
            | Reply::GoOutside => {
                return After::Lost("the kernel asked a thread what only the process does")
            }
            Reply::End => return After::End,
            Reply::Exit(status) => return After::Exit(status),
        };
    }
}
