//! How the kernel's process starts a guest process and reaches it.
//!
//! What is the same on every host is here: the process's control channel ([`Control`]), and how
//! what a thread says that was asked for a socket is taken ([`socket_in`]). How a host starts the
//! process and hands it what it shares with the kernel's process is in that host's file: on
//! Windows, `kernel.mingw.rs`, with `Guest`; on Linux, `kernel.linux.rs`.
//!
//! This file names no host's interface and is built wherever a guest thread's channel is; the
//! host's files where guest processes run now, on x86_64 and ARM64: in compartments on Windows, and
//! as the host processes themselves on Linux.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "kernel.mingw.rs"]
mod host;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "kernel.linux.rs"]
mod host;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "kernel.macos.rs"]
mod host;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub use host::*;

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
use crate::child::Child;
use dsx_kernel::waits::{noted, Wait};
use dsx_syscall::channel::Socket;
use dsx_syscall::{Channel, Reply, Request};
use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Result};
#[cfg(not(any(windows, all(target_os = "macos", target_arch = "aarch64"))))]
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};

/// What is called whenever a guest process rings its bell or ends ([`crate::guests::Host::on_asked`]).
pub type Asked = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

/// What a process that is told `reply` has to do before it says something again.
pub(crate) fn wait_of(reply: &Reply) -> Wait {
    match reply {
        Reply::Return(_) | Reply::Resume | Reply::SetFrame(_) | Reply::Pass(_) => Wait::Code,
        Reply::Begin { .. } => Wait::Code,
        Reply::End | Reply::Again | Reply::Exit(_) => Wait::Code,
        Reply::Apply => Wait::Changes,
        Reply::Renew { .. } => Wait::Program,
        Reply::Empty => Wait::Empty,
        Reply::WantFrame => Wait::Registers,
        Reply::WantExtended { .. } | Reply::SetExtended { .. } => Wait::State,
        Reply::WantState | Reply::SetState { .. } => Wait::State,
        Reply::SetDebug(_) | Reply::SetDebugPairs(_) => Wait::Breakpoints,
        Reply::SetKeys { .. } => Wait::Keys,
        Reply::Word { .. } => Wait::Word,
        Reply::Host(_) | Reply::Wait { .. } => Wait::Call,
        Reply::Narrow { .. } => Wait::Call,
        Reply::Spawn(_) => Wait::Thread,
        Reply::Socket(_) => Wait::Socket,
        Reply::Files(_) | Reply::LetGo(_) => Wait::Files,
        Reply::Enter { .. } | Reply::GoOutside => Wait::Registers,
    }
}

/// Ends the guest process `child`, which did what no host process of a guest does, or gave no word for
/// long, and says so with `why`: what it was asked, and what came. Its channels close then, as they do
/// when it ends by itself. This waits for nothing.
pub(crate) fn end(child: &Mutex<Child>, why: &str) {
    let mut child = locked(child);
    let number = child.id();
    // It fails, or does nothing, for a process that has ended.
    let _ = child.kill();
    eprintln!(
        "the host process {number} of a guest process did not do as it was asked, and is ended: {why}"
    );
}

/// Ends the guest process `child`, which the kernel is done with. The host returns from it once
/// every thread of the process is told to go, which is before it runs more of the process's code.
pub(crate) fn over(child: &Mutex<Child>) {
    // It fails, or does nothing, for a process that has ended.
    let _ = locked(child).kill();
}

/// A guest process's control channel: one thread of the process waits on it, apart from the
/// guest's threads. It starts a thread, applies the queued changes or makes a socket when the kernel's
/// side asks. One caller at a time.
///
/// The process is asked here and not on a channel of one of its threads: those belong to
/// whoever runs that thread, and with more than one processor another one may be running it
/// right now. The control's thread says [`Request::Spawned`] whenever it waits.
///
/// A process that says something else there than it was asked is ended.
pub struct Control {
    channel: Mutex<Arc<Channel>>,
    child: Arc<Mutex<Child>>,
    /// The process's number on the host.
    process: u32,
}

/// What is asked on a control by nobody who waits. It gets an error when nobody can ask.
type Job = Box<dyn FnOnce(Result<&Control>) + Send>;

#[derive(Default)]
struct Jobs {
    waiting: VecDeque<Job>,
    /// A thread asks for them, one after the other.
    going: bool,
}

/// The control of a process that the kernel's side has. When it lets go of the process, the channel
/// is closed, so whoever waits for an answer there goes on.
pub struct Controls {
    channel: Arc<Channel>,
    control: Arc<Control>,
    jobs: Arc<Mutex<Jobs>>,
    over: AtomicBool,
}

impl std::ops::Deref for Controls {
    type Target = Control;

    fn deref(&self) -> &Control {
        &self.control
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.channel.close();
    }
}

impl Controls {
    /// As [`Control::new`].
    pub fn new(channel: Arc<Channel>, child: Arc<Mutex<Child>>) -> Self {
        Self {
            channel: channel.clone(),
            control: Arc::new(Control::new(channel, child)),
            jobs: Arc::default(),
            over: AtomicBool::new(false),
        }
    }

    /// How often the process, by any of its threads, went through its queue of changes, how many
    /// there were, and how long it took in nanoseconds.
    #[cfg(feature = "settle-dump")]
    pub fn passes(&self) -> [u64; 3] {
        use dsx_syscall::channel::counts::Work;
        [Work::Passes, Work::Changes, Work::Applied].map(|work| self.channel.work(work))
    }

    /// Whether the process may still be asked.
    pub fn is_there(&self) -> bool {
        !self.channel.closed()
    }

    /// The host was told to end the process ([`over`]). Whoever waits for its answer goes on now. The host takes its
    /// memory apart first, for up to seconds, before it says that the process ended.
    ///
    /// A thread of the process may run on for a moment, until the processor it is on has heard. So who gives
    /// memory that the process has to somebody else looks at [`Controls::is_over`], and waits for the end.
    pub fn over(&self) {
        // First: whoever goes on for the other finds it.
        self.over.store(true, Ordering::SeqCst);
        self.channel.close();
    }

    /// Whether the process was told to end by [`Controls::over`].
    pub fn is_over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    /// What the control is with, in words, for a report of a process that does not answer. It waits
    /// for nothing.
    pub fn doing(&self) -> String {
        fn state<T>(lock: &Mutex<T>, held: &'static str, free: &'static str) -> &'static str {
            match lock.try_lock() {
                Err(TryLockError::WouldBlock) => held,
                _ => free,
            }
        }
        let jobs = match self.jobs.try_lock() {
            Ok(jobs) => format!("{} wait, one is asked: {}", jobs.waiting.len(), jobs.going),
            Err(_) => "somebody holds them".into(),
        };
        format!(
            "its control is with {}, {} it, its channel is {}, and the kernel's side {}; requests \
             that nobody waits for: {jobs}",
            self.channel.answer_had().unwrap_or("nothing"),
            state(&self.control.channel, "somebody has", "nobody has"),
            self.channel.stage(),
            self.channel.kernel_side(),
        )
    }

    /// Has `job` ask once those before it did, and does not wait for it. It is called once, also when
    /// the process is gone. A thread waits for the process as long as there is something to ask,
    /// and is not there otherwise.
    pub fn later(&self, job: impl FnOnce(Result<&Control>) + Send + 'static) {
        {
            let mut jobs = locked(&self.jobs);
            jobs.waiting.push_back(Box::new(job));
            if std::mem::replace(&mut jobs.going, true) {
                return;
            }
        }
        let (control, jobs) = (self.control.clone(), self.jobs.clone());
        let next = |jobs: &Mutex<Jobs>| {
            let mut jobs = locked(jobs);
            let next = jobs.waiting.pop_front();
            jobs.going = next.is_some();
            next
        };
        let asks = move || {
            while let Some(job) = next(&jobs) {
                job(Ok(&control));
            }
        };
        let thread = std::thread::Builder::new().name("dsx-asks".into());
        if thread.spawn(asks).is_err() {
            while let Some(job) = next(&self.jobs) {
                job(Err(ErrorKind::OutOfMemory.into()));
            }
        }
    }
}

impl Control {
    /// The control on `channel` of the process `child`.
    pub fn new(channel: Arc<Channel>, child: Arc<Mutex<Child>>) -> Self {
        let process = locked(&child).id();
        Self {
            channel: Mutex::new(channel),
            child,
            process,
        }
    }

    /// Whether the control's thread says `wanted`, once it says something.
    fn says(&self, control: &Channel, wanted: Request) -> bool {
        self.said(control.next(), wanted)
    }

    /// Whether `said`, what the control's thread said, is `wanted`.
    fn said(&self, said: Option<Request>, wanted: Request) -> bool {
        match said {
            Some(said) if said == wanted => true,
            Some(said) => {
                let (wanted, said) = (wanted.told(), said.told());
                end(
                    &self.child,
                    &format!("its control was to say {wanted}, and said {said}"),
                );
                false
            }
            None => false,
        }
    }

    /// Waits for the control's thread to say it waits, and gives it `reply`. `false` when the
    /// process is gone.
    pub fn ask(&self, reply: Reply) -> bool {
        // Before the lock: a thread that is no processor may have it, and wait.
        let _waits = noted(self.process, wait_of(&reply));
        let control = locked(&self.channel);
        if !self.says(&control, Request::Spawned) {
            return false;
        }
        control.reply(reply);
        true
    }

    /// As [`Control::ask`], and returns once the control says it did what `reply` asks.
    fn done(&self, reply: Reply) -> bool {
        let _waits = noted(self.process, wait_of(&reply));
        let control = locked(&self.channel);
        if !self.says(&control, Request::Spawned) {
            return false;
        }
        control.reply(reply);
        if !self.says(&control, Request::Applied) {
            return false;
        }
        control.reply(Reply::Resume);
        true
    }

    /// Has the control's thread make a socket, and returns what `take` makes of the process's own
    /// handle of it, which the process closes after that where `take` does not. No thread of the guest has to wait for it.
    ///
    /// When the process is gone, or did something else, that is [`ErrorKind::BrokenPipe`], and it is
    /// asked for nothing more.
    pub fn make<T>(&self, kind: Socket, take: impl FnOnce(usize) -> Result<T>) -> Result<T> {
        let _waits = noted(self.process, Wait::Socket);
        let control = locked(&self.channel);
        let made = (self.says(&control, Request::Spawned))
            .then(|| control.reply(Reply::Socket(kind)))
            .and_then(|()| made_socket(control.next(), &self.child));
        // Without an answer there is nobody to go on.
        let Some(made) = made else {
            control.close();
            return Err(ErrorKind::BrokenPipe.into());
        };
        let taken = made.and_then(take);
        control.reply(Reply::Resume);
        taken
    }

    /// [`Control::settle`] that calls `note` with where the control's thread is, each time a
    /// step of it waits longer than `long`.
    #[cfg(feature = "settle-dump")]
    pub fn settle_noting(&self, long: std::time::Duration, note: &dyn Fn(&str)) -> bool {
        let _waits = noted(self.process, Wait::Changes);
        let control = locked(&self.channel);
        let late = |step: &'static str| {
            let control = &control;
            move || {
                note(&format!(
                    "{step}; the control channel is {}",
                    control.stage()
                ))
            }
        };
        let waits = late("waiting for the control thread to wait");
        if !self.said(control.next_or_after(long, &waits), Request::Spawned) {
            return false;
        }
        control.reply(Reply::Apply);
        let applies = late("asked it to apply");
        if !self.said(control.next_or_after(long, &applies), Request::Applied) {
            return false;
        }
        control.reply(Reply::Resume);
        true
    }

    /// Has the process apply what is queued for it and returns when it did: the changes then
    /// hold for all its threads, also for those whose code runs, which go on running. `false`
    /// when the process is gone, and with it whatever its threads had.
    pub fn settle(&self) -> bool {
        self.done(Reply::Apply)
    }
}

/// The socket of the process's that `said` names, which is what a thread said that was asked for one
/// ([`Reply::Socket`]), or `None` when it is gone: the process's own handle of it, which it closes
/// when it has its next reply, and on Windows leaves to whoever hears of it. `child`, the process, is ended when it said anything else.
pub fn socket_in(said: Option<Request>, child: &Mutex<Child>) -> Result<usize> {
    made_socket(said, child).unwrap_or_else(|| Err(ErrorKind::BrokenPipe.into()))
}

/// [`socket_in`], and `None` when the process said nothing about a socket or is gone.
fn made_socket(said: Option<Request>, child: &Mutex<Child>) -> Option<Result<usize>> {
    match said? {
        Request::Socket(made) => Some(made.map_err(Error::from_raw_os_error)),
        said => {
            let said = said.told();
            end(
                child,
                &format!("it was asked for a socket, and said {said}"),
            );
            None
        }
    }
}
