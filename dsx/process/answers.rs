//! Who answers names and finds the way through a proxy for a guest process: another run of the program
//! that the guest process is a run of.
//!
//! The host knows who asks by the program, so the program is the guest process's own, and what filters
//! or routes by it sees both alike. It is not the guest process itself, which runs the guest's code and
//! has the memory that comes with it: a resolver and what finds a proxy read what programs and other
//! computers wrote, and that is read where there is nothing of the guest's.
//!
//! [`Answers`] is the kernel's side. It starts the program ([`ANSWERS`]) when a question comes and none
//! runs, and gives it the end of a pipe for each question, over its line of questions. It is given
//! nothing else: no memory of the guest's, no channel, no file, no compartment. A guest process that
//! asks nothing costs nothing here.
//!
//! The program ([`run`]) says when it has answered all that it was asked. The kernel's side then ends
//! the line of questions, unless the process is an app in front: that one is likely to ask again, and a
//! start takes the host longer than most answers. Its line ends when it is in front no more, when the
//! guest rests or the computer is short of memory ([`rest`]), and with the process. A program whose line
//! ended still answers what came over it before, and then ends, so no question is lost whenever that is.
//!
//! This file names no host's interface. How the program is started, what its line is and what the
//! host refuses it is in the host's file.

#[cfg_attr(windows, path = "answers.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "answers.linux.rs")]
#[cfg_attr(target_os = "macos", path = "answers.macos.rs")]
mod host;

#[cfg(target_os = "macos")]
pub(crate) use host::hand_over;
#[cfg(any(target_os = "linux", windows))]
pub(crate) use host::handle;

use crate::above::Above;
use crate::names;
use crate::priority::Level;
use dsx_kernel::links::{Fetch, PipeEnd};
use std::io::{BufRead, Error, ErrorKind, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};

/// What the program is started with to answer.
pub(crate) const ANSWERS: &str = "--answers";

/// The questions one program has the host look at together. More wait in its line, and what the line
/// has no room for is refused.
const AT_A_TIME: usize = 64;

/// What the resolver's and the proxies' own calls need, with what they load the first time.
const STACK: usize = 256 << 10;

/// What is asked over a pipe, as the byte that comes with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Question {
    /// Names, for a program that speaks to the server in a stream.
    NamesInStream = 0,
    /// Names, for one that sends datagrams.
    NamesInDatagrams = 1,
    /// The way for a request to a proxy.
    Proxy = 2,
}

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

/// Who answers for one guest process. Dropped, it answers no more, whatever it is in the middle of.
pub struct Answers(Arc<Shared>);

struct Shared {
    program: PathBuf,
    /// The process that the program is a child of, where the guest process is one of its.
    above: Option<Arc<Above>>,
    /// The guest process is an app's.
    app: bool,
    /// Its line goes on when it has answered everything: the app is in front.
    stays: Arc<AtomicBool>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The last takes questions, if one does. Those before it finish theirs.
    running: Vec<Arc<host::Run>>,
    /// What the guest process has, and who answers for it too.
    level: Option<Level>,
    /// The guest process is gone.
    over: bool,
    /// That the program does not start was said.
    said: bool,
}

/// Those that had a program answer, for [`rest`].
static ASKED: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// Has every program that answers end once it has answered what it was asked: the guest rests, or the
/// computer is short of memory. The next question starts one again.
pub(crate) fn rest() {
    let asked: Vec<_> = locked(&ASKED).iter().filter_map(Weak::upgrade).collect();
    for one in asked {
        // One that is held is being asked just now.
        if let Ok(state) = one.state.try_lock() {
            state.take_no_more();
        }
    }
}

impl State {
    fn take_no_more(&self) {
        for one in &self.running {
            one.take_no_more();
        }
    }
}

impl Answers {
    /// For a guest process that is a run of `program`. Nothing is started yet.
    pub fn new(program: PathBuf) -> Self {
        Self::made(program, None, false)
    }

    /// The same for an app's process, which is a child of `above` where there is one. While the app is
    /// in front, who answers waits for its next question.
    pub fn of_app(program: PathBuf, above: Option<Arc<Above>>) -> Self {
        Self::made(program, above, true)
    }

    fn made(program: PathBuf, above: Option<Arc<Above>>, app: bool) -> Self {
        Self(Arc::new(Shared {
            program,
            above,
            app,
            stays: Arc::default(),
            state: Mutex::default(),
        }))
    }

    /// Who answers has the priority of who asks, now and when it starts.
    pub fn give_level(&self, level: Level) {
        let shared = &*self.0;
        let mut state = locked(&shared.state);
        state.level = Some(level);
        let stays = shared.app && matches!(level, Level::Usual | Level::Raised);
        // Before the lines end below: one that has nothing to do just now looks at this after it said so.
        if shared.stays.swap(stays, Ordering::SeqCst) && !stays {
            state.take_no_more();
        }
        for one in &state.running {
            one.give_level(level);
        }
    }

    /// Has names answered that a program asks for, in datagrams or in a stream, and returns the
    /// kernel's end of the pipe they go over ([`dsx_kernel::spaces::Spaces::names`]).
    pub fn names(&self, datagrams: bool) -> Result<PipeEnd> {
        let question = match datagrams {
            true => Question::NamesInDatagrams,
            false => Question::NamesInStream,
        };
        Ok(self.ask(question)?.0)
    }

    /// Has the way found for a request to a proxy, and returns the kernel's end of the pipe it goes over,
    /// and what has the socket found be the kernel's ([`dsx_kernel::spaces::Spaces::proxy`]).
    pub fn proxy(&self) -> Result<(PipeEnd, Fetch)> {
        let (pipe, given) = self.ask(Question::Proxy)?;
        Ok((pipe, host::fetch(given)))
    }

    /// The host's numbers of the programs that answer now.
    pub fn runs(&self) -> Vec<u32> {
        let state = locked(&self.0.state);
        let there = state.running.iter().filter(|one| !one.ended());
        there.map(|one| one.id()).collect()
    }

    /// Ends whoever answers when it is dropped, for good: for what is let go of once the guest process
    /// ended. On Linux the kernel's side lets go of these themselves then.
    #[cfg(any(windows, target_os = "macos", test))]
    pub(crate) fn end_with(&self) -> Box<dyn Send + Sync> {
        Box::new(Self(self.0.clone()))
    }

    /// Has `question` answered. The pipe ends at once when the program does. [`ErrorKind::WouldBlock`]
    /// when more questions wait already than the program's line holds.
    fn ask(&self, question: Question) -> Result<(PipeEnd, host::Given)> {
        let shared = &self.0;
        let mut state = locked(&shared.state);
        if state.over {
            return Err(ErrorKind::BrokenPipe.into());
        }
        let (ours, theirs) = names::pair()?;
        state.running.retain(|one| !one.ended());
        if let Some(last) = state.running.last() {
            match last.give(question, &theirs) {
                Ok(given) => return Ok((host::end_of(ours), given)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Err(error),
                // It takes no more.
                Err(_) => {}
            }
        }
        // One whose process above is gone is shown apart from the others, and is as good.
        let above = shared.above.as_deref().filter(|above| above.runs());
        let started = host::Run::start(&shared.program, above, shared.stays.clone());
        let next = Arc::new(started.inspect_err(|why| {
            if !std::mem::replace(&mut state.said, true) {
                eprintln!(
                    "nobody asks the host for names for a guest process of {}: {why}",
                    shared.program.display()
                );
            }
        })?);
        if let Some(level) = state.level {
            next.give_level(level);
        }
        let given = next.give(question, &theirs)?;
        if state.running.is_empty() {
            let mut asked = locked(&ASKED);
            asked.retain(|one| one.strong_count() > 0 && !std::ptr::eq(one.as_ptr(), &**shared));
            asked.push(Arc::downgrade(shared));
        }
        state.running.push(next);
        Ok((host::end_of(ours), given))
    }
}

impl Drop for Answers {
    fn drop(&mut self) {
        let mut state = locked(&self.0.state);
        state.over = true;
        for one in state.running.drain(..) {
            // Whoever still wants a socket of its holds it too.
            one.end();
        }
    }
}

/// The questions this process answers now.
struct Open {
    count: Mutex<usize>,
    fewer: Condvar,
    idle: host::Idle,
}

/// One of them, for as long as it is.
struct One(Arc<Open>);

impl Drop for One {
    fn drop(&mut self) {
        let mut count = locked(&self.0.count);
        *count -= 1;
        if *count == 0 {
            // Whoever asks may ask on: what comes before the line ends is answered.
            self.0.idle.say();
        }
        self.0.fewer.notify_one();
    }
}

/// The whole life of the program that answers: it takes the questions that come over its line until that
/// ends, and has answered them all. Returns the status it ends with.
pub(crate) fn run(input: impl BufRead) -> i32 {
    match answer_all(input) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("names cannot be asked for a guest process: {error}");
            crate::guest::FAILED
        }
    }
}

fn answer_all(input: impl BufRead) -> Result<()> {
    let (mut line, idle) = host::begin(input)?;
    let open = Arc::new(Open {
        count: Mutex::new(0),
        fewer: Condvar::new(),
        idle,
    });
    loop {
        {
            let count = locked(&open.count);
            let _room = (open.fewer.wait_while(count, |count| *count >= AT_A_TIME))
                .unwrap_or_else(|held| held.into_inner());
        }
        let Some((kind, asked)) = line.next() else {
            break;
        };
        *locked(&open.count) += 1;
        let one = One(open.clone());
        let Some((mut pipe, hand)) = asked else {
            continue;
        };
        // Where no thread can be made, the pipe ends, and so does the question.
        let _ = std::thread::Builder::new()
            .name("answers".into())
            .stack_size(STACK)
            .spawn(move || {
                let _one = one;
                if kind == Question::Proxy as u8 {
                    let _ = crate::proxy::find(&mut pipe, hand);
                } else {
                    names::serve(&mut pipe, kind == Question::NamesInDatagrams as u8);
                }
            });
    }
    let count = locked(&open.count);
    let _none = open.fewer.wait_while(count, |count| *count > 0);
    Ok(())
}

/// Why a program that ended is asked no more.
fn takes_no_more() -> Error {
    ErrorKind::BrokenPipe.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr28_who_answers_waits_for_an_app_in_front_and_for_nobody_else() {
        let program = || PathBuf::from("app");
        let stays = |answers: &Answers| answers.0.stays.load(Ordering::SeqCst);
        let app = Answers::of_app(program(), None);
        assert!(!stays(&app), "nobody said yet that it is in front");
        for (level, waits) in [
            (Level::Usual, true),
            (Level::Low, false),
            (Level::Raised, true),
            (Level::Lowest, false),
        ] {
            app.give_level(level);
            assert_eq!(stays(&app), waits, "{level:?}");
        }
        let other = Answers::new(program());
        other.give_level(Level::Usual);
        assert!(!stays(&other), "it is no app");
        assert!(app.runs().is_empty() && other.runs().is_empty());
    }

    #[test]
    fn fr28_nobody_is_asked_for_a_process_that_ended() {
        let answers = Answers::new("no-such-program".into());
        drop(answers.end_with());
        let refused = answers.names(true).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::BrokenPipe);
    }
}
