//! Host processes that are made before the guest asks for them. To make one takes the host longer than
//! everything else a short program does, and a guest that starts many waits for each. This says which
//! program is next, when a process is made for it, and when it goes again; how one is made is the
//! host's ([`crate::guests::Host::ahead`]).
//!
//! Three things have one made, and nothing else does:
//!
//! - The kernel begins a process ([`Ahead::begins`]): by a fork, for the program of a child that
//!   shares its maker's memory, or for a new program that cannot run in the host process its own has.
//!   That one is certain. Its host process is made while the kernel copies
//!   its maker, and the first thread finds it there or waits for the rest.
//! - A program starts children one after another. Each of them that has its maker's own name counts.
//!   Once one of them has ended and another begins, the host process of the one after it is made. Each
//!   child that takes it has the next one made.
//! - The user opened an app that has no process ([`Ahead::opens`]).
//!
//! The last two are guesses, and there is at most one process for each maker and one for the app that
//! was opened last. One of them that is not used goes when its maker ends, goes on with another program,
//! has a child of another name or waits for something while it has no child ([`Ahead::waits`]), when
//! another app is opened, when nothing of the guest runs ([`Ahead::rests`]) and when the host's memory
//! runs low ([`Ahead::low`]). Each of these is told by whoever sees it happen: nothing here looks at a
//! clock, and no thread is there while a process waits.
//!
//! A maker whose guess nobody took has to start twice as many children before the next one, up to
//! [`MOST_STARTS`]: so with a shell that somebody types into, which goes back to its prompt each time.
//!
//! A process made ahead has nothing of the guest's in it, and is given to one process only: to one
//! that goes by the name it was made for, and that runs from the same program of the host's.
//!
//! With [`Mode::TakenOver`] no process is made for the next child as the last one begins. The process of
//! a child that ends is the next one's instead, once nothing of the first is left in it: from the child
//! on whose process would have been followed by a made one, and in the place of that one, so there are
//! never two. The kernel says of a child whether it ended by itself and as whom ([`Ahead::keeps`]). One
//! is made behind a child whose process cannot be kept, such as one that answered for names. After
//! [`LOST`] of those in a row it is made as the next child begins, as without this, until a child ends
//! whose process could have been kept. All that ends a guess ends this one too.
//!
//! This is what a kernel does that is told nothing else. A maker with a process that did not empty itself
//! is given no more of them in the same run.

use crate::named::{Named, Running};
use dsx_kernel::waits::{noted, Wait};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// How many children a program starts before the next one's process is made.
const STARTS: u32 = 2;

/// As [`STARTS`], for one whose guesses nobody took.
const MOST_STARTS: u32 = 16;

/// How many children in a row leave no process for the next one, until one is made as a child begins.
/// To begin with the end of the child, as behind the first of them, is late by all that the child ran.
const LOST: u32 = 2;

/// The maker of a process that takes a new program: no space has this number.
const NOBODY: u64 = 0;

/// The variable of the kernel's process that turns this off, for whoever measures what it brings.
pub const VARIABLE: &str = "DSX_PROCESS_AHEAD";

/// What is made ahead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Nothing: each host process is made as the guest's first thread asks for it.
    Off,
    /// What the kernel begins, and no guess.
    Begun,
    /// And the next child's as the last one begins.
    All,
    /// As [`Mode::All`], with the process of the child that just ended as the next one's.
    #[default]
    TakenOver,
}

impl Mode {
    /// What [`VARIABLE`] says: `off`, `begun`, `made`, or anything else for what is done without it.
    pub fn of(said: Option<&str>) -> Self {
        match said {
            Some("off") => Mode::Off,
            Some("begun") => Mode::Begun,
            Some("made") => Mode::All,
            _ => Mode::default(),
        }
    }

    /// What the variable of this process says now.
    pub fn asked() -> Self {
        Self::of(std::env::var(VARIABLE).ok().as_deref())
    }

    fn guesses(self) -> bool {
        matches!(self, Mode::All | Mode::TakenOver)
    }
}

/// Whom a process is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum For {
    /// The process of this space, which the kernel has begun.
    Space(u64),
    /// The next child of the program in this space.
    Next(u64),
    /// The app the user opened.
    Opened,
}

impl For {
    fn is_guess(self) -> bool {
        !matches!(self, For::Space(_))
    }
}

enum Stage<W> {
    /// Which program it is to run from was asked for, in the name of this space.
    Asked(u64),
    Making,
    /// It is the process of a child that ends. The kernel is not done with the child yet.
    Leaving,
    /// Such a process lets go of all that was the child's. The number is the host's of it.
    Emptying(W, u32),
    Made(W),
}

struct One<W> {
    number: u64,
    whom: For,
    name: Option<String>,
    program: Option<Arc<Running>>,
    stage: Stage<W>,
    /// It began as a guess, whoever has it now.
    guessed: bool,
    since: Instant,
}

/// The children of one program.
struct Run {
    /// Those it started since the last guess that nobody took.
    starts: u32,
    /// One of them has ended since.
    ended: bool,
    /// How many it takes for a guess.
    needed: u32,
    /// A child took one.
    taken: bool,
    /// The program waited for something with no child since it started the last one.
    waited: bool,
    /// How many of the last ones in a row left no process that could be the next one's.
    lost: u32,
    /// The process of one of them did not empty itself: no other is asked to.
    full: bool,
}

impl Run {
    /// Whether enough children came one after another for the next one to be guessed.
    fn follows(&self) -> bool {
        self.starts >= self.needed
    }
}

impl Default for Run {
    fn default() -> Self {
        Self {
            starts: 0,
            ended: false,
            needed: STARTS,
            taken: false,
            waited: false,
            lost: 0,
            full: false,
        }
    }
}

struct Known {
    maker: u64,
    name: Option<String>,
    /// Its process could be the next child's.
    leaves: bool,
}

/// How many host processes were made ahead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Those that were guessed.
    pub made: u64,
    /// Of these, those that were not made, but were the process of a child that ended.
    pub kept: u64,
    /// Of these, those a process of the guest took.
    pub used: u64,
    /// And those that nobody took, or that came to nothing.
    pub wrong: u64,
    /// Those the kernel had begun already.
    pub begun: u64,
}

struct State<W> {
    made: u64,
    ones: Vec<One<W>>,
    /// The processes the kernel began, until their space is closed.
    known: BTreeMap<u64, Known>,
    /// The programs that started any, until theirs is.
    runs: BTreeMap<u64, Run>,
    low: bool,
    counts: Counts,
}

impl<W> State<W> {
    /// Whether a child of `maker` that goes by `name` is one of the maker's own kind.
    fn is_own(&self, maker: u64, name: Option<&str>) -> bool {
        self.known.get(&maker).and_then(|it| it.name.as_deref()) == name
    }

    /// The name of the child in `space`, if a process for the next one like it is to be there now that it
    /// ends, and none is.
    fn wants_next(&self, space: u64) -> Option<(u64, Option<String>)> {
        let Known { maker, name, .. } = self.known.get(&space)?;
        let next = For::Next(*maker);
        let wanted =
            self.is_of_run(space) && !self.low && !self.ones.iter().any(|one| one.whom == next);
        wanted.then(|| (*maker, name.clone()))
    }

    /// Whether the child in `space` is one of those that its maker starts one after another.
    fn is_of_run(&self, space: u64) -> bool {
        let Some(Known { maker, name, .. }) = self.known.get(&space) else {
            return false;
        };
        (self.runs.get(maker)).is_some_and(|run| run.follows() && !run.waited)
            && self.is_own(*maker, name.as_deref())
    }

    /// The maker of the child that has the process for `whom`, or is to have it.
    fn run_of(&mut self, whom: For) -> Option<&mut Run> {
        let maker = match whom {
            For::Next(maker) => maker,
            For::Space(space) => self.known.get(&space)?.maker,
            For::Opened => return None,
        };
        self.runs.get_mut(&maker)
    }

    fn add(&mut self, one: One<W>) -> u64 {
        let number = self.made;
        self.made += 1;
        match one.guessed {
            true => self.counts.made += 1,
            false => self.counts.begun += 1,
        }
        self.ones.push(One { number, ..one });
        number
    }

    /// Takes those out that `gone` says. Of a guess, its maker is remembered to have been wrong if
    /// `wrong` says so.
    fn let_go(&mut self, wrong: bool, gone: impl Fn(&One<W>) -> bool) -> Vec<One<W>> {
        let mut out = Vec::new();
        for at in (0..self.ones.len()).rev() {
            if !gone(&self.ones[at]) {
                continue;
            }
            let one = self.ones.swap_remove(at);
            self.counts.wrong += u64::from(one.guessed);
            let run = match one.whom {
                For::Next(maker) if wrong => self.runs.get_mut(&maker),
                _ => None,
            };
            if let Some(run) = run {
                let needed = match run.taken {
                    true => STARTS,
                    false => (run.needed * 2).min(MOST_STARTS),
                };
                *run = Run {
                    needed,
                    ..Run::default()
                };
            }
            out.push(one);
        }
        out
    }
}

type Make<W> = dyn Fn(Option<Arc<Running>>) -> Option<W> + Send + Sync;

/// The host processes that are there before the guest needs them. `W` is one that waits; dropped, it
/// ends.
pub struct Ahead<W> {
    mode: Mode,
    named: Arc<Named>,
    make: Box<Make<W>>,
    state: Mutex<State<W>>,
    /// One was made, or could not be.
    changed: Condvar,
    /// Whether a guess is there: a processor that has nothing to do looks at this and no more.
    guesses: AtomicBool,
}

impl<W: Send + 'static> Ahead<W> {
    /// `make` starts a process that waits, from the program given or else from every other's. It is
    /// called on a thread of its own.
    pub fn new(
        mode: Mode,
        named: Arc<Named>,
        make: impl Fn(Option<Arc<Running>>) -> Option<W> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            mode,
            named,
            make: Box::new(make),
            state: Mutex::new(State {
                made: 0,
                ones: Vec::new(),
                known: BTreeMap::new(),
                runs: BTreeMap::new(),
                low: false,
                counts: Counts::default(),
            }),
            changed: Condvar::new(),
            guesses: AtomicBool::new(false),
        })
    }

    fn state(&self) -> MutexGuard<'_, State<W>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether anything is there that [`Ahead::rests`] would end.
    pub fn guesses(&self) -> bool {
        self.guesses.load(Ordering::Acquire)
    }

    pub fn counts(&self) -> Counts {
        self.state().counts
    }

    /// Lets go of the lock, after what guesses there are changed.
    fn note(&self, state: MutexGuard<'_, State<W>>) {
        let guesses = state.ones.iter().any(|one| one.whom.is_guess());
        self.guesses.store(guesses, Ordering::Release);
    }

    /// The kernel begins a process with the new `space`, which the program of the space `maker` makes
    /// and which goes by `name`. Whether a process is there for the next one it makes, so that the
    /// kernel says when it waits ([`Ahead::waits`]). With [`NOBODY`] as its maker it is no child, and
    /// says nothing of what comes next.
    pub fn begins(self: &Arc<Self>, space: u64, maker: u64, name: Option<&str>) -> bool {
        if self.mode == Mode::Off {
            return false;
        }
        // An answer that comes from here on finds what waits for it.
        let mut state = self.state();
        // Without one yet, it is made once that is there ([`Ahead::answered`]).
        let answered = name.is_none_or(|name| self.named.knows(space, name));
        let program = self.named.of(space);
        let one = |whom: For| One {
            number: 0,
            whom,
            name: name.map(str::to_owned),
            program: program.clone(),
            stage: match answered {
                true => Stage::Making,
                false => Stage::Asked(space),
            },
            guessed: whom.is_guess(),
            since: Instant::now(),
        };
        let (mut begun, mut gone) = (Vec::new(), Vec::new());
        let own = state.is_own(maker, name);
        state.known.insert(
            space,
            Known {
                maker,
                name: name.map(str::to_owned),
                leaves: false,
            },
        );
        let fits = (state.ones.iter_mut()).find(|one| {
            let whose = one.whom == For::Next(maker) || one.whom == For::Opened;
            // The child whose process it is may still be there as this one begins.
            let there = !matches!(one.stage, Stage::Leaving);
            whose && there && one.name.as_deref() == name
        });
        let mut taken = false;
        match fits {
            Some(one) => {
                taken = matches!(one.whom, For::Next(_));
                one.whom = For::Space(space);
            }
            None => {
                let number = state.add(one(For::Space(space)));
                begun.extend(answered.then_some(number));
            }
        }
        if maker == NOBODY {
            self.note(state);
            for number in begun {
                self.makes(number, program.clone());
            }
            return false;
        }
        let next = For::Next(maker);
        if !own {
            // Its children are not all of one kind: which comes next is not known.
            gone = state.let_go(true, |one| one.whom == next);
        }
        let run = state.runs.entry(maker).or_default();
        run.waited = false;
        let mut expects = false;
        if own {
            run.starts = run.starts.saturating_add(1);
            run.taken |= taken;
            // One may be there once this child ends.
            expects = self.mode == Mode::TakenOver && run.follows();
            let follows = run.ended && run.follows();
            let makes = match self.mode {
                Mode::TakenOver => run.lost >= LOST,
                mode => mode == Mode::All,
            };
            let wanted = follows && answered && makes && !state.low;
            if wanted && !state.ones.iter().any(|one| one.whom == next) {
                begun.push(state.add(one(next)));
            }
        }
        expects |= state.ones.iter().any(|one| one.whom == next);
        self.note(state);
        for number in begun {
            self.makes(number, program.clone());
        }
        self.end(gone, "a child of another name");
        expects
    }

    /// The user opened the app whose processes go by `name`, or without one a program that runs from
    /// every other's. `space` is a number that no space has, to ask by.
    pub fn opens(self: &Arc<Self>, name: Option<&str>, space: u64) {
        if !self.mode.guesses() {
            return;
        }
        let mut state = self.state();
        let runs = name.is_some() && state.known.values().any(|it| it.name.as_deref() == name);
        let same =
            (state.ones.iter()).any(|one| one.whom == For::Opened && one.name.as_deref() == name);
        if same {
            return;
        }
        let gone = state.let_go(true, |one| one.whom == For::Opened);
        let mut begins = None;
        if !runs && !state.low {
            let answered = name.is_none_or(|name| self.named.knows(space, name));
            let program = self.named.of(space);
            let number = state.add(One {
                number: 0,
                whom: For::Opened,
                name: name.map(str::to_owned),
                program: program.clone(),
                stage: match answered {
                    true => Stage::Making,
                    false => Stage::Asked(space),
                },
                guessed: true,
                since: Instant::now(),
            });
            begins = answered.then_some((number, program));
        }
        self.note(state);
        self.end(gone, "another app was opened");
        if let Some((number, program)) = begins {
            self.named.forget(space);
            self.makes(number, program);
        }
    }

    /// More is known of the programs that were asked for.
    pub fn answered(self: &Arc<Self>) {
        let mut begins = Vec::new();
        {
            let mut state = self.state();
            for one in &mut state.ones {
                let Stage::Asked(space) = one.stage else {
                    continue;
                };
                if !self.named.knows_already(space) {
                    continue;
                }
                one.program = self.named.of(space);
                one.stage = Stage::Making;
                // The number of a space that was opened is nobody else's.
                let own = (one.whom != For::Space(space)).then_some(space);
                begins.push((one.number, one.program.clone(), own));
            }
        }
        for (number, program, own) in begins {
            if let Some(space) = own {
                self.named.forget(space);
            }
            self.makes(number, program);
        }
    }

    /// Makes the one of `number` on a thread that ends with it. It cannot be made without one: then
    /// the process is made when it is asked for.
    fn makes(self: &Arc<Self>, number: u64, program: Option<Arc<Running>>) {
        let own = self.clone();
        let spawned = std::thread::Builder::new()
            .name("process ahead".into())
            .stack_size(256 << 10)
            .spawn(move || own.made(number, (own.make)(program)));
        if spawned.is_err() {
            self.made(number, None);
        }
    }

    fn made(&self, number: u64, waiting: Option<W>) {
        let mut state = self.state();
        let unused = match (
            waiting,
            state.ones.iter().position(|it| it.number == number),
        ) {
            (Some(waiting), Some(at)) => {
                state.ones[at].stage = Stage::Made(waiting);
                None
            }
            (None, Some(at)) => {
                let failed = state.ones.swap_remove(at);
                state.counts.wrong += u64::from(failed.guessed);
                None
            }
            // Nobody wants it any more.
            (waiting, None) => waiting,
        };
        self.note(state);
        self.changed.notify_all();
        drop(unused);
    }

    /// The program of the space `space`, which the one in `maker` started, ended by itself, and all that
    /// it was allowed to do its maker is too. Its host process runs from `program`. The number to give the
    /// process by once the kernel is done with the child ([`Ahead::empties`]), if it is to be the next
    /// child's. Until then [`Ahead::emptied`] undoes this.
    pub fn keeps(
        &self,
        space: u64,
        maker: u64,
        program: impl FnOnce() -> Option<Arc<Running>>,
    ) -> Option<u64> {
        if self.mode != Mode::TakenOver {
            return None;
        }
        let mut state = self.state();
        let full = (state.runs.get(&maker)).is_none_or(|run| run.full);
        let known = (state.known.get_mut(&space)).filter(|known| known.maker == maker && !full)?;
        // Also when one is there already: from here on none needs to be made as a child begins.
        known.leaves = true;
        let (_, name) = state.wants_next(space)?;
        let number = state.add(One {
            number: 0,
            whom: For::Next(maker),
            name,
            program: program(),
            stage: Stage::Leaving,
            guessed: true,
            since: Instant::now(),
        });
        state.counts.kept += 1;
        self.note(state);
        Some(number)
    }

    /// The kernel is done with the child whose process [`Ahead::keeps`] gave `number`. `waiting` is that
    /// process, `process` its number on the host, and it is about to be told to let go of what was the
    /// child's. `false` when nobody wants it any more: it ended then, as when it is dropped.
    pub fn empties(&self, number: u64, process: u32, waiting: W) -> bool {
        let mut state = self.state();
        let one = (state.ones.iter_mut())
            .find(|one| one.number == number && matches!(one.stage, Stage::Leaving));
        if let Some(one) = one {
            one.stage = Stage::Emptying(waiting, process);
            return true;
        }
        drop(state);
        drop(waiting);
        false
    }

    /// Nothing of the child is left in the process of `number`, or without `done` it does not come to
    /// that: another one is made when it is needed.
    pub fn emptied(&self, number: u64, done: bool) {
        let mut state = self.state();
        let Some(at) = state.ones.iter().position(|one| one.number == number) else {
            return;
        };
        let mut one = state.ones.swap_remove(at);
        let failed = match one.stage {
            Stage::Emptying(waiting, _) if done => {
                one.stage = Stage::Leaving;
                say(&one, "empty");
                one.stage = Stage::Made(waiting);
                state.ones.push(one);
                None
            }
            stage => {
                state.counts.wrong += u64::from(one.guessed);
                if let Some(run) = state.run_of(one.whom) {
                    run.full = true;
                }
                Some(stage)
            }
        };
        self.note(state);
        self.changed.notify_all();
        drop(failed);
    }

    /// The host process of `space`, which runs from `program`, if one was made for it. It waits for
    /// one that is not done yet. `None` when one is to be made now.
    pub fn take(&self, space: u64, program: Option<&Arc<Running>>) -> Option<W> {
        let mut state = self.state();
        loop {
            let at = (state.ones.iter()).position(|one| one.whom == For::Space(space))?;
            let waits = match state.ones[at].stage {
                Stage::Making => Some(None),
                // One that never says that it is done is ended for it.
                Stage::Emptying(_, process) => Some(Some(noted(process, Wait::Empty))),
                _ => None,
            };
            if let Some(_waits) = waits {
                state = (self.changed.wait(state)).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let one = state.ones.swap_remove(at);
            let same = one.program.as_ref().map(Arc::as_ptr) == program.map(Arc::as_ptr);
            let fits = same && matches!(one.stage, Stage::Made(_));
            if one.guessed {
                match fits {
                    true => state.counts.used += 1,
                    false => state.counts.wrong += 1,
                }
            }
            drop(state);
            if !fits {
                self.end(vec![one], "its program is another one now");
                return None;
            }
            say(&one, "used");
            let Stage::Made(waiting) = one.stage else {
                return None;
            };
            return Some(waiting);
        }
    }

    /// The space `space` is closed.
    pub fn closes(self: &Arc<Self>, space: u64) {
        if self.mode == Mode::Off {
            return;
        }
        let mut state = self.state();
        if state.is_of_run(space) {
            let left = state.known.get(&space).is_some_and(|known| known.leaves);
            if let Some(run) = state.run_of(For::Space(space)) {
                run.lost = if left { 0 } else { run.lost.saturating_add(1) };
            }
        }
        // Its process does not go on: one is made for the next child instead, as with every program that
        // its maker starts so.
        let wanted = match self.mode {
            Mode::TakenOver => state.wants_next(space),
            _ => None,
        };
        // With no word yet of what the child was to run from, there is none of the next one either.
        let wanted = wanted
            .filter(|(_, name)| (name.as_ref()).is_none_or(|name| self.named.knows(space, name)));
        let begins = wanted.map(|(maker, name)| {
            let program = self.named.of(space);
            let number = state.add(One {
                number: 0,
                whom: For::Next(maker),
                name,
                program: program.clone(),
                stage: Stage::Making,
                guessed: true,
                since: Instant::now(),
            });
            (number, program)
        });
        let gone = state.let_go(false, |one| {
            one.whom == For::Space(space) || one.whom == For::Next(space)
        });
        state.runs.remove(&space);
        let maker = state.known.remove(&space).map(|it| it.maker);
        if let Some(run) = maker.and_then(|maker| state.runs.get_mut(&maker)) {
            run.ended = true;
        }
        self.note(state);
        self.end(gone, "its maker ended");
        if let Some((number, program)) = begins {
            self.makes(number, program);
        }
    }

    /// The process of the space `from` goes on in the space `to` with another program.
    pub fn passes(&self, from: u64, to: u64) {
        if self.mode == Mode::Off {
            return;
        }
        let mut state = self.state();
        // One that shared its maker's memory until just now was to have a process of its own.
        let gone = state.let_go(false, |one| {
            one.whom == For::Next(from) || one.whom == For::Space(to)
        });
        state.runs.remove(&from);
        if let Some(known) = state.known.remove(&from) {
            state.known.insert(to, known);
        }
        self.note(state);
        self.end(gone, "its maker went on with another program");
    }

    /// The program of the space `maker` waits for something that is no child of its own.
    pub fn waits(&self, maker: u64) {
        if self.mode == Mode::TakenOver {
            // What the kernel still has to do for its last child may come after this.
            if let Some(run) = self.state().runs.get_mut(&maker) {
                run.waited = true;
            }
        }
        self.guess_ends("its maker waits for something else", |whom| {
            whom == For::Next(maker)
        });
    }

    /// Nothing of the guest runs.
    pub fn rests(&self) {
        self.guess_ends("the guest rests", For::is_guess);
    }

    /// The host's memory runs `low`, or does no more.
    pub fn low(&self, low: bool) {
        self.state().low = low;
        if low {
            self.guess_ends("the host's memory is low", For::is_guess);
        }
    }

    fn guess_ends(&self, why: &'static str, whose: impl Fn(For) -> bool) {
        if !self.guesses() {
            return;
        }
        let mut state = self.state();
        let gone = state.let_go(true, |one| whose(one.whom));
        self.note(state);
        self.end(gone, why);
    }

    /// Ends those in `gone` on a thread of its own: whoever says that they are not wanted may be the
    /// kernel's scheduler, and the host takes a while to end a process.
    fn end(&self, gone: Vec<One<W>>, why: &'static str) {
        if gone.is_empty() {
            return;
        }
        for one in &gone {
            say(one, why);
            // The number of a space that was opened is nobody else's.
            if let Stage::Asked(space) = one.stage {
                if one.whom != For::Space(space) {
                    self.named.forget(space);
                }
            }
        }
        // Without a thread they go here, with what it was to be given.
        let _ = std::thread::Builder::new()
            .name("process unused".into())
            .stack_size(256 << 10)
            .spawn(move || drop(gone));
    }
}

/// Says of one that was guessed what became of it, in a build that says where the time goes.
fn say<W>(one: &One<W>, what: &str) {
    if cfg!(feature = "settle-dump") && one.guessed {
        eprintln!(
            "process ahead {} for {:?}: {what} after {} us",
            one.number,
            one.whom,
            one.since.elapsed().as_micros()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::named::Program;
    use std::sync::atomic::AtomicU64;

    /// A process that is none, and counts itself.
    struct Fake(Arc<AtomicU64>);

    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Test {
        ahead: Arc<Ahead<Fake>>,
        named: Arc<Named>,
        /// Those that are there, used or not.
        there: Arc<AtomicU64>,
        /// Whether one can be made.
        works: Arc<AtomicBool>,
    }

    const MAKER: u64 = 1;

    impl Test {
        fn new(mode: Mode) -> Self {
            let named = Arc::new(Named::default());
            let there = Arc::new(AtomicU64::new(0));
            let works = Arc::new(AtomicBool::new(true));
            let make = {
                let (there, works) = (there.clone(), works.clone());
                move |_| {
                    works.load(Ordering::SeqCst).then(|| {
                        there.fetch_add(1, Ordering::SeqCst);
                        Fake(there.clone())
                    })
                }
            };
            Test {
                ahead: Ahead::new(mode, named.clone(), make),
                named,
                there,
                works,
            }
        }

        /// A child of `maker` starts, runs and ends. Whether its process was there already as a guess.
        fn child(&self, space: u64, maker: u64, name: Option<&str>) -> bool {
            let before = self.ahead.counts().used;
            self.ahead.begins(space, maker, name);
            let program = self.named.of(space);
            assert!(self.ahead.take(space, program.as_ref()).is_some());
            self.ahead.closes(space);
            self.ahead.counts().used > before
        }

        /// Waits until `count` processes are there: those that go do so on another thread.
        fn settled(&self, count: u64) {
            while self.there.load(Ordering::SeqCst) != count {
                std::thread::yield_now();
            }
        }

        fn made(&self) -> u64 {
            self.ahead.counts().made
        }

        /// As [`Test::child`], of one that ends by itself: its process is kept if it may be, and is then
        /// empty at once. Whether it is kept.
        fn ends(&self, space: u64, name: Option<&str>) -> bool {
            self.ahead.begins(space, MAKER, name);
            self.ends_now(space)
        }

        fn ends_now(&self, space: u64) -> bool {
            let program = self.named.of(space);
            let its = self
                .ahead
                .take(space, program.as_ref())
                .expect("one was made");
            let kept = self.ahead.keeps(space, MAKER, || program);
            if let Some(number) = kept {
                assert!(self.ahead.empties(number, 7, its));
                self.ahead.emptied(number, true);
            }
            self.ahead.closes(space);
            kept.is_some()
        }
    }

    #[test]
    fn x_fr23_the_process_of_a_child_that_ended_is_the_next_ones_and_none_is_made_for_it() {
        let test = Test::new(Mode::TakenOver);
        assert!(!test.ends(10, None), "one child is no run");
        test.settled(0);
        assert_eq!(test.made(), 0);
        for space in 11..20 {
            assert!(test.ends(space, None));
            // It alone, and never a made one beside it.
            test.settled(1);
        }
        let counts = test.ahead.counts();
        // The first two had one made, and each after them had the one before's.
        assert_eq!((counts.begun, counts.kept, counts.used), (2, 9, 8));
        assert_eq!(counts.made, counts.kept, "one was made as well");
        test.ahead.closes(MAKER);
        test.settled(0);
    }

    #[test]
    fn x_fr23_only_one_process_waits_for_the_next_child() {
        let test = Test::new(Mode::TakenOver);
        for space in 10..14 {
            // From the second on one may be there when its maker waits.
            assert_eq!(test.ahead.begins(space, MAKER, None), space > 10);
        }
        assert!(test.ends_now(10));
        assert!(!test.ends_now(11), "a second one is kept");
        assert!(!test.ends_now(12));
        // That of the first, and the one of the child that did not start yet.
        test.settled(2);
        assert_eq!(test.made(), 1);
        test.ahead.rests();
        test.settled(1);
    }

    #[test]
    fn x_fr23_a_process_goes_to_no_child_of_another_name_or_maker() {
        let test = Test::new(Mode::TakenOver);
        test.ends(10, None);
        assert!(test.ends(11, None));
        // Another program's child.
        test.ahead.begins(20, 2, None);
        assert!(test.ahead.take(20, None).is_some());
        assert_eq!(test.ahead.counts().used, 0);
        // Its own maker's, by another name: nobody has the kept one after that.
        test.ahead.begins(12, MAKER, Some("other"));
        assert!(test.ahead.take(12, None).is_some());
        assert!(!test.ahead.guesses());
        assert_eq!(test.ahead.counts().used, 0);
        assert!(test.ahead.keeps(12, MAKER, || None).is_none());
        test.settled(0);
        // Nor is one kept for somebody who did not start it.
        let test = Test::new(Mode::TakenOver);
        test.ahead.begins(13, MAKER, None);
        test.ahead.begins(14, MAKER, None);
        assert!(test.ahead.keeps(14, 2, || None).is_none());
        assert!(test.ahead.keeps(14, MAKER, || None).is_some());
    }

    #[test]
    fn x_fr23_a_process_goes_to_no_child_that_runs_from_another_program() {
        let test = Test::new(Mode::TakenOver);
        test.ends(10, None);
        assert!(test.ends(11, None));
        test.ahead.begins(12, MAKER, None);
        let program = Program {
            file: "Other.exe".into(),
            above: None,
        };
        let other = Arc::new(Running::new(program, || {}));
        assert!(test.ahead.take(12, Some(&other)).is_none());
        test.settled(0);
    }

    #[test]
    fn x_fr23_a_child_whose_process_cannot_be_kept_has_one_made_behind_it() {
        let test = Test::new(Mode::TakenOver);
        test.child(10, MAKER, None);
        test.settled(0);
        for space in 11..15 {
            // Such as one that a signal ended.
            test.child(space, MAKER, None);
            test.settled(1);
        }
        let counts = test.ahead.counts();
        assert_eq!((counts.made, counts.kept, counts.used), (4, 0, 3));
        // It waited before the kernel was done with its last child.
        test.ahead.begins(15, MAKER, None);
        assert!(test.ahead.take(15, None).is_some());
        test.ahead.waits(MAKER);
        test.ahead.closes(15);
        assert!(!test.ahead.guesses());
        test.settled(0);
    }

    /// Programs with threads, or children that others were forked from: none leaves a process. To make
    /// one only as each ends would have every one of them wait for longer than before.
    #[test]
    fn x_fr23_children_that_leave_no_process_have_the_next_ones_made_as_they_begin() {
        let test = Test::new(Mode::TakenOver);
        for space in 10..13 {
            test.child(space, MAKER, None);
        }
        test.settled(1);
        // Two in a row left none.
        test.ahead.begins(13, MAKER, None);
        assert!(test.ahead.take(13, None).is_some());
        assert_eq!(test.made(), 3, "none is made while the child runs");
        test.settled(1);
        // This one could leave its own. There is one already, and never two.
        assert!(test.ahead.keeps(13, MAKER, || None).is_none());
        test.ahead.closes(13);
        assert_eq!(test.made(), 3);
        // From here on it is as with children that all leave theirs.
        for space in 14..20 {
            assert!(test.ends(space, None));
            test.settled(1);
        }
        let counts = test.ahead.counts();
        assert_eq!((counts.made - counts.kept, counts.kept), (3, 6));
    }

    #[test]
    fn x_fr23_a_maker_whose_childs_process_did_not_empty_itself_is_given_made_ones() {
        let test = Test::new(Mode::TakenOver);
        test.ends(10, None);
        test.ahead.begins(11, MAKER, None);
        let its = test.ahead.take(11, None).unwrap();
        let number = test.ahead.keeps(11, MAKER, || None).unwrap();
        assert!(test.ahead.empties(number, 7, its));
        test.ahead.closes(11);
        // The next child has it already as it fails.
        test.ahead.begins(12, MAKER, None);
        test.ahead.emptied(number, false);
        assert!(test.ahead.take(12, None).is_none());
        assert!(test.ahead.keeps(12, MAKER, || None).is_none());
        test.ahead.closes(12);
        test.settled(1);
        assert!(test.child(13, MAKER, None), "none was made instead");
        assert_eq!(test.ahead.counts().kept, 1);
    }

    #[test]
    fn x_fr23_a_process_that_does_not_empty_itself_is_nobodys() {
        let test = Test::new(Mode::TakenOver);
        test.ends(10, None);
        test.ahead.begins(11, MAKER, None);
        let its = test.ahead.take(11, None).unwrap();
        let number = test.ahead.keeps(11, MAKER, || None).unwrap();
        // The next child begins while the kernel still works for this one.
        assert!(test.ahead.begins(12, MAKER, None));
        assert!(test.ahead.take(12, None).is_some());
        assert_eq!(test.ahead.counts().used, 0);
        assert!(test.ahead.empties(number, 7, its));
        test.ahead.closes(11);
        // Whoever wants it waits until it is empty or gone.
        test.ahead.begins(13, MAKER, None);
        std::thread::scope(|scope| {
            let taken = scope.spawn(|| test.ahead.take(13, None).is_some());
            test.ahead.emptied(number, false);
            assert!(!taken.join().unwrap(), "it was given all the same");
        });
        test.settled(0);
    }

    #[test]
    fn x_fr23_each_event_that_ends_a_guess_ends_a_kept_process() {
        type End<'a> = (&'a str, &'a dyn Fn(&Test));
        let ends: [End<'_>; 5] = [
            ("its maker ended", &|test| test.ahead.closes(MAKER)),
            ("it goes on", &|test| test.ahead.passes(MAKER, 2)),
            ("it waits", &|test| test.ahead.waits(MAKER)),
            ("the guest rests", &|test| test.ahead.rests()),
            ("no memory", &|test| test.ahead.low(true)),
        ];
        for (what, end) in ends {
            for stage in 0..3 {
                let test = Test::new(Mode::TakenOver);
                test.ends(10, None);
                test.ahead.begins(11, MAKER, None);
                let its = test.ahead.take(11, None).unwrap();
                let number = test.ahead.keeps(11, MAKER, || None).unwrap();
                let mut its = Some(its);
                if stage > 0 {
                    assert!(test.ahead.empties(number, 7, its.take().unwrap()));
                }
                if stage > 1 {
                    test.ahead.emptied(number, true);
                }
                assert!(test.ahead.guesses(), "{what}");
                end(&test);
                assert!(!test.ahead.guesses(), "{what}");
                if let Some(its) = its {
                    assert!(!test.ahead.empties(number, 7, its), "{what}");
                }
                // It says so too late.
                test.ahead.emptied(number, true);
                test.settled(0);
            }
        }
    }

    #[test]
    fn x_fr23_the_child_after_one_that_ended_has_the_next_ones_process_made() {
        let test = Test::new(Mode::All);
        assert!(!test.child(10, MAKER, None));
        assert_eq!(test.made(), 0, "one child is no run");
        assert!(!test.child(11, MAKER, None));
        assert_eq!(test.made(), 1);
        for space in 12..20 {
            assert!(test.child(space, MAKER, None));
            // One for the next, and never more.
            test.settled(1);
        }
        let counts = test.ahead.counts();
        assert_eq!((counts.made, counts.used, counts.wrong), (9, 8, 0));
        test.ahead.closes(MAKER);
        test.settled(0);
        assert_eq!(test.ahead.counts().wrong, 1);
    }

    #[test]
    fn x_fr23_a_new_program_that_needs_another_process_is_no_child() {
        let test = Test::new(Mode::All);
        for space in 10..20 {
            assert!(!test.child(space, NOBODY, None));
        }
        let counts = test.ahead.counts();
        assert_eq!((counts.begun, counts.made), (10, 0));
        // What it is called holds for the children of its new program.
        test.ahead.begins(20, NOBODY, Some("app"));
        assert!(test.ahead.take(20, None).is_some());
        for space in 21..24 {
            test.child(space, 20, Some("app"));
        }
        assert_eq!(test.made(), 2);
    }

    #[test]
    fn x_fr23_children_that_run_side_by_side_are_no_run() {
        let test = Test::new(Mode::All);
        for space in 10..14 {
            assert!(!test.ahead.begins(space, MAKER, None));
        }
        assert_eq!(test.made(), 0);
        for space in 10..14 {
            assert!(test.ahead.take(space, None).is_some());
        }
        assert!(test.ahead.take(10, None).is_none(), "given twice");
    }

    #[test]
    fn x_fr23_each_event_that_ends_a_run_ends_its_process() {
        type End<'a> = (&'a str, &'a dyn Fn(&Test));
        let ends: [End<'_>; 6] = [
            ("its maker ended", &|test| test.ahead.closes(MAKER)),
            ("it goes on", &|test| test.ahead.passes(MAKER, 2)),
            ("it waits", &|test| test.ahead.waits(MAKER)),
            ("the guest rests", &|test| test.ahead.rests()),
            ("no memory", &|test| test.ahead.low(true)),
            ("another name", &|test| {
                test.ahead.begins(30, MAKER, Some("other"));
                assert!(test.ahead.take(30, None).is_some());
            }),
        ];
        for (what, end) in ends {
            let test = Test::new(Mode::All);
            test.child(10, MAKER, None);
            test.child(11, MAKER, None);
            test.settled(1);
            assert!(test.ahead.guesses(), "{what}");
            test.ahead.waits(9);
            assert!(test.ahead.guesses(), "somebody else waits");
            end(&test);
            assert!(!test.ahead.guesses(), "{what}");
            test.settled(0);
        }
    }

    #[test]
    fn x_fr23_none_is_guessed_while_the_hosts_memory_is_low() {
        let test = Test::new(Mode::All);
        test.ahead.low(true);
        for space in 10..14 {
            test.child(space, MAKER, None);
        }
        test.ahead.opens(None, 90);
        assert_eq!(test.made(), 0);
        test.ahead.low(false);
        test.child(20, MAKER, None);
        assert_eq!(test.made(), 1);
    }

    #[test]
    fn x_fr23_a_maker_whose_guesses_nobody_takes_has_fewer() {
        let test = Test::new(Mode::All);
        let mut made = Vec::new();
        for space in 10..74 {
            test.child(space, MAKER, None);
            made.push(test.made());
            // As a shell that is back at its prompt.
            test.ahead.waits(MAKER);
        }
        assert_eq!((made[1], made[5], made[13]), (1, 2, 3));
        // Then one of every sixteen.
        assert_eq!(made[29], 4);
        assert_eq!(made[61], 6);
    }

    #[test]
    fn x_fr23_an_apps_process_is_made_when_the_user_opens_it_and_goes_to_no_other() {
        let test = Test::new(Mode::All);
        test.ahead.opens(Some("one"), 90);
        assert!(test.ahead.guesses());
        assert!(!test.child(10, MAKER, Some("other")));
        assert!(!test.child(11, MAKER, None));
        // It was opened again before it started.
        test.ahead.opens(Some("one"), 91);
        assert_eq!(test.made(), 1);
        test.ahead.begins(12, MAKER, Some("one"));
        assert!(test.ahead.take(12, None).is_some());
        assert_eq!(test.ahead.counts().used, 1);
        // It runs: nothing starts when it is opened now.
        test.ahead.opens(Some("one"), 92);
        assert_eq!(test.made(), 1);
        test.ahead.closes(12);
        test.ahead.opens(Some("one"), 93);
        test.ahead.opens(Some("two"), 94);
        let counts = test.ahead.counts();
        assert_eq!((counts.made, counts.wrong), (3, 1));
        test.settled(1);
        test.ahead.rests();
        test.settled(0);
    }

    #[test]
    fn x_fr23_a_process_waits_for_the_word_which_program_it_is_of() {
        let test = Test::new(Mode::All);
        test.named.asks(|_| true);
        let running = |file: &str| {
            let program = Program {
                file: file.into(),
                above: None,
            };
            Some(Running::new(program, || {}))
        };
        test.ahead.opens(Some("one"), 90);
        test.settled(0);
        test.named.answered("one", running("One.exe"));
        test.ahead.answered();
        test.settled(1);
        assert!(!test.ahead.begins(10, MAKER, Some("one")));
        assert!(test.ahead.take(10, test.named.of(10).as_ref()).is_some());
        assert_eq!(test.ahead.counts().used, 1);
        test.ahead.closes(10);
        test.named.forget(10);

        // The program changed since: what was made is of the one before.
        test.ahead.opens(Some("two"), 91);
        test.named.answered("two", running("Two.exe"));
        test.ahead.answered();
        test.ahead.begins(11, MAKER, Some("two"));
        let other = Arc::new(running("Other.exe").unwrap());
        assert!(test.ahead.take(11, Some(&other)).is_none());
        test.settled(0);
    }

    #[test]
    fn x_fr23_one_that_cannot_be_made_leaves_the_request_as_it_is() {
        let test = Test::new(Mode::All);
        test.works.store(false, Ordering::SeqCst);
        test.ahead.begins(10, MAKER, None);
        assert!(test.ahead.take(10, None).is_none());
        test.ahead.closes(10);
        test.ahead.begins(11, MAKER, None);
        assert!(test.ahead.take(11, None).is_none());
        test.ahead.closes(11);
        while test.ahead.guesses() {
            std::thread::yield_now();
        }
        test.works.store(true, Ordering::SeqCst);
        test.child(12, MAKER, None);
        test.settled(1);
    }

    #[test]
    fn x_fr23_a_fork_that_came_to_nothing_leaves_no_process() {
        let test = Test::new(Mode::All);
        test.ahead.begins(10, MAKER, None);
        test.ahead.closes(10);
        test.settled(0);
        // One that shared its maker's memory goes on in the process it has.
        test.ahead.begins(11, MAKER, None);
        test.ahead.passes(MAKER, 11);
        test.settled(0);
        assert!(test.ahead.take(11, None).is_none());
    }

    #[test]
    fn x_fr23_whoever_measures_turns_it_off() {
        assert_eq!(Mode::of(None), Mode::TakenOver);
        assert_eq!(Mode::of(Some("on")), Mode::TakenOver);
        assert_eq!(Mode::of(Some("take-over")), Mode::TakenOver);
        assert_eq!(Mode::of(Some("made")), Mode::All);
        let test = Test::new(Mode::of(Some("off")));
        assert!(!test.ahead.begins(10, MAKER, None));
        assert!(test.ahead.take(10, None).is_none());
        test.ahead.opens(None, 90);
        assert_eq!(test.ahead.counts(), Counts::default());
        let test = Test::new(Mode::of(Some("begun")));
        for space in 10..14 {
            test.child(space, MAKER, None);
        }
        test.ahead.opens(None, 90);
        let counts = test.ahead.counts();
        assert_eq!((counts.made, counts.begun), (0, 4));
    }
}
