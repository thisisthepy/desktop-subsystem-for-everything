//! What a service has the user told, when it runs in no session of theirs and has no window to say it in: it keeps
//! each notice here, and whoever shows notices in the user's session reads them ([`Board::now`]) and hands back the
//! user's answer ([`Board::answer`]).
//!
//! A notice stays until it is answered or whoever posted it takes it back, so one that nobody could show yet is
//! shown as soon as somebody can.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use dsx_protocol::queue::{Bell, Bells};

use crate::notice::{About, Answer};

type Answered = Box<dyn FnOnce(Answer) + Send>;

/// The notices of one user's guest.
#[derive(Default)]
pub struct Board {
    state: Mutex<State>,
    bells: Bells,
}

#[derive(Default)]
struct State {
    /// The number of the last one. None is used twice, so an answer that comes late counts for no other.
    last: u64,
    all: BTreeMap<u64, (About, Answered)>,
}

/// A notice that is on a board for as long as this is there.
pub struct Posted {
    board: Weak<Board>,
    number: u64,
}

impl Board {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the user told of `about`. `answered` hears the answer, unless the notice was taken back before.
    pub fn post(
        self: &Arc<Self>,
        about: About,
        answered: impl FnOnce(Answer) + Send + 'static,
    ) -> Posted {
        let number = {
            let mut state = self.state();
            state.last += 1;
            let number = state.last;
            state.all.insert(number, (about, Box::new(answered)));
            number
        };
        self.bells.ring();
        Posted {
            board: Arc::downgrade(self),
            number,
        }
    }

    /// Rings `bell` whenever a notice comes or goes.
    pub fn ring_on_change(&self, bell: &Bell) {
        self.bells.add(bell.clone());
    }

    /// The notices there are, by their numbers.
    pub fn now(&self) -> BTreeMap<u64, About> {
        let state = self.state();
        let one = |(number, (about, _)): (&u64, &(About, Answered))| (*number, about.clone());
        state.all.iter().map(one).collect()
    }

    /// The user answered the notice `number`, which goes. One that is gone already is answered for nobody.
    pub fn answer(&self, number: u64, answer: Answer) {
        let gone = self.state().all.remove(&number);
        if let Some((_, answered)) = gone {
            self.bells.ring();
            // With nothing held: it may post another.
            answered(answer);
        }
    }
}

impl Drop for Posted {
    fn drop(&mut self) {
        let Some(board) = self.board.upgrade() else {
            return;
        };
        let gone = board.state().all.remove(&self.number);
        if gone.is_some() {
            board.bells.ring();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn absent(name: &str) -> About {
        About::Absent {
            name: name.into(),
            bytes: 1,
        }
    }

    #[test]
    fn x_fr37_a_notice_stays_until_it_is_answered_or_taken_back() {
        let board = Arc::new(Board::default());
        let (say, said) = channel();
        let post = |name: &'static str| {
            let say = say.clone();
            board.post(absent(name), move |answer| {
                say.send((name, answer)).unwrap()
            })
        };
        let bell = Bell::new();
        board.ring_on_change(&bell);
        let mut seen = 0;
        let (one, two) = (post("one"), post("two"));
        assert!(bell.wait(&mut seen));
        let numbers: Vec<u64> = board.now().into_keys().collect();
        assert_eq!(board.now()[&numbers[0]], absent("one"));

        board.answer(numbers[0], Answer::First);
        assert_eq!(said.try_recv(), Ok(("one", Answer::First)));
        assert_eq!(board.now().into_keys().collect::<Vec<_>>(), numbers[1..]);
        assert!(bell.wait(&mut seen));
        drop(two);
        assert!(board.now().is_empty());
        assert!(bell.wait(&mut seen));

        // Neither is there to answer any more, and a later one has another number.
        numbers
            .iter()
            .for_each(|number| board.answer(*number, Answer::Second));
        drop(one);
        let _three = post("three");
        assert!(!numbers.contains(board.now().keys().next().unwrap()));
        assert!(said.try_recv().is_err());
    }
}
