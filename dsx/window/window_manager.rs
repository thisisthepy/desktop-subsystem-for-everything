//! Keeping a user's window manager running while their guest runs.
//!
//! The window manager hosts the renderer, and the guest cannot finish booting without it. The
//! service runs in no user's session, so a platform says how to look for the program in the
//! user's session and how to start it there ([`WindowManagerHost`]); when to do so is decided
//! here. Nobody looks at it on a clock: the platform says when it ended and when the user signed in, and one that was
//! started but does not come up is started again at one time that is known ([`WindowManagerKeeper::again`]). What it says while the guest waits names the subsystem and its guest as the
//! subsystem's [`Identity`] gives them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dsx_base::identity::Identity;
use dsx_process::process_end::ProcessEnd;

/// Said when the window manager may have ended, or the user it waits for may have signed in. It never blocks.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// Why the window manager was not started, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStarted {
    /// The user has no session on this computer to run it in. The platform says when they sign in.
    NobodySignedIn(String),
    Failed(String),
}

/// The user's window manager, as a platform reaches it.
pub trait WindowManagerHost: Send {
    /// Whether it runs and serves. It must not take long.
    fn running(&mut self) -> bool;
    /// Starts it in the user's session.
    fn start(&mut self) -> Result<(), NotStarted>;
    /// Has `changed` said from now on when the one ends that [`Self::running`] found or [`Self::start`] started, and
    /// when the user signs in after a start that found nobody signed in.
    fn tell(&mut self, changed: Changed);
}

/// The window manager's program, whose end is heard of, for a [`WindowManagerHost`].
pub struct Followed {
    changed: Arc<Mutex<Changed>>,
    one: Option<One>,
}

struct One {
    process: u32,
    is_over: Arc<AtomicBool>,
    _end: ProcessEnd,
}

impl Default for Followed {
    fn default() -> Self {
        Followed {
            changed: Arc::new(Mutex::new(Arc::new(|| {}))),
            one: None,
        }
    }
}

impl Followed {
    /// Has `changed` said from now on, also of the program that is followed already.
    pub fn tell(&mut self, changed: Changed) {
        *self.changed.lock().unwrap_or_else(PoisonError::into_inner) = changed;
    }

    /// Says that something changed, on any thread.
    pub fn changed(&self) -> impl Fn() + Send + Sync + 'static {
        let changed = Arc::clone(&self.changed);
        move || {
            let changed = Arc::clone(&changed.lock().unwrap_or_else(PoisonError::into_inner));
            changed()
        }
    }

    /// Whether a program is followed that has not ended.
    pub fn is_there(&self) -> bool {
        (self.one.as_ref()).is_some_and(|one| !one.is_over.load(Ordering::Acquire))
    }

    /// Hears of the end of `process` from now on, and no more of the one before.
    pub fn follow(&mut self, process: u32) {
        if self.is_there() && self.one.as_ref().is_some_and(|one| one.process == process) {
            return;
        }
        let is_over = Arc::new(AtomicBool::new(false));
        let ended = {
            let (is_over, changed) = (Arc::clone(&is_over), self.changed());
            move || {
                is_over.store(true, Ordering::Release);
                changed();
            }
        };
        match ProcessEnd::of(process, ended) {
            Ok(end) => {
                self.one = Some(One {
                    process,
                    is_over,
                    _end: end,
                });
            }
            Err(why) => eprintln!("window manager: nobody says when it ends: {why}"),
        }
    }
}

/// How long a started window manager is given to serve before it is started again. Each start
/// that does not last doubles this, up to [`MAX_RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(10);
const MAX_RETRY: Duration = Duration::from_secs(60);
/// How soon a start that could not be made is tried again.
const FAILED_RETRY: Duration = Duration::from_secs(5);
/// A window manager that has served this long no longer counts as one that keeps exiting.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// How many starts in a row may fail to last before it is called a window manager that keeps
/// exiting rather than one that is on its way.
const KEEPS_EXITING_AFTER: u32 = 3;

/// Starts the window manager when it is not running, and backs off when it does not stay up.
pub struct WindowManagerKeeper<H> {
    host: H,
    /// The subsystem's names, for what it says while the guest waits.
    identity: Identity,
    /// Starts since it last served for [`STABLE_AFTER`].
    starts: u32,
    up_since: Option<Instant>,
    next_start: Option<Instant>,
    /// What to say until the next start.
    waiting: String,
}

impl<H: WindowManagerHost> WindowManagerKeeper<H> {
    pub fn new(host: H, identity: Identity) -> WindowManagerKeeper<H> {
        WindowManagerKeeper {
            host,
            identity,
            starts: 0,
            up_since: None,
            next_start: None,
            waiting: String::new(),
        }
    }

    /// Looks at the window manager at `now`, and starts it when it is time to. `None` when it
    /// serves; otherwise why the guest has to wait for it.
    pub fn check(&mut self, now: Instant) -> Option<String> {
        if self.host.running() {
            self.up_since.get_or_insert(now);
            self.next_start = None;
            return None;
        }
        let since = self.up_since.take();
        if since.is_some_and(|since| now.duration_since(since) >= STABLE_AFTER) {
            self.starts = 0;
        }
        if self.next_start.is_some_and(|next| now < next) {
            return Some(self.waiting.clone());
        }
        let Identity { short, guest, .. } = self.identity;
        match self.host.start() {
            Ok(()) => {
                self.starts += 1;
                self.next_start = Some(now + retry_after(self.starts));
                self.waiting = if self.starts > KEEPS_EXITING_AFTER {
                    format!(
                        "the {short} Window Manager keeps exiting (started {} times), and {guest} \
                         cannot boot without its renderer. Its log says why",
                        self.starts
                    )
                } else {
                    format!("the {short} Window Manager is starting; {guest} needs its renderer")
                };
                eprintln!("window manager: started it (start {})", self.starts);
            }
            Err(not) => {
                let (next, why) = match not {
                    NotStarted::NobodySignedIn(why) => (None, why),
                    NotStarted::Failed(why) => (Some(now + FAILED_RETRY), why),
                };
                self.next_start = next;
                self.waiting = format!(
                    "the {short} Window Manager is not running and cannot be started, and {guest} \
                     cannot boot without its renderer: {why}"
                );
            }
        }
        Some(self.waiting.clone())
    }
}

impl<H: WindowManagerHost> Kept for WindowManagerKeeper<H> {
    fn missing(&mut self) -> Option<String> {
        self.check(Instant::now())
    }

    fn again(&self) -> Option<Instant> {
        self.next_start
    }

    fn tell(&mut self, changed: Changed) {
        self.host.tell(changed);
    }
}

/// What is kept running because a guest cannot run without it.
pub trait Kept: Send {
    /// Why the guest has to wait for it, or `None` when it is there. It is started when it is not.
    fn missing(&mut self) -> Option<String>;
    /// The one time at which to ask again though nobody said that anything changed: one that was started has not come
    /// up by then. After that time and another question it is a later one, or none.
    fn again(&self) -> Option<Instant>;
    /// Has `changed` said from now on each time that the answer may be another.
    fn tell(&mut self, changed: Changed);
}

fn retry_after(starts: u32) -> Duration {
    FIRST_RETRY
        .saturating_mul(1 << starts.saturating_sub(1).min(8))
        .min(MAX_RETRY)
}
