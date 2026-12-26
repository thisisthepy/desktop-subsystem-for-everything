//! What a service still owes its clients as it ends.
//!
//! A service that ends when its guest does ends while other threads of it answer requests, and its
//! process takes their connections with it. A client would then hear that the connection is closed,
//! and could not know whether what it asked for was done. So each request is counted from when it is
//! read until its answer is sent ([`Answers::take`]), and the service ends once none is counted
//! ([`Answers::end`]). From then on none is taken. A connection that closes without an answer means
//! that its request was not taken, and the client asks the next service.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use dsx_transport::Closer;

#[derive(Default)]
struct Now {
    owed: usize,
    is_over: bool,
    /// The places where requests come in.
    places: Vec<Closer>,
}

/// The requests that a service took and did not answer yet.
#[derive(Default)]
pub struct Answers {
    now: Mutex<Now>,
    answered: Condvar,
}

/// One request, until this is dropped, which is after its answer is sent and before anything that
/// follows it on the connection.
pub struct Owed(Arc<Answers>);

impl Answers {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a request that was read. `None` once the service ends: nothing is to be done for it, and
    /// its connection is to be closed without an answer.
    pub fn take(self: &Arc<Self>) -> Option<Owed> {
        let mut now = self.now();
        if now.is_over {
            return None;
        }
        now.owed += 1;
        Some(Owed(Arc::clone(self)))
    }

    /// Has `place` closed as the service ends, before the last answers are waited for.
    pub fn close_at_end(&self, place: Closer) {
        let mut now = self.now();
        if now.is_over {
            drop(now);
            return place.close();
        }
        now.places.push(place);
    }

    /// Takes no more requests, and sleeps until each one that was taken is answered. Whatever a request
    /// waits for has to be over before this is called.
    pub fn end(&self) {
        let places = {
            let mut now = self.now();
            now.is_over = true;
            std::mem::take(&mut now.places)
        };
        for place in places {
            place.close();
        }
        let owes = |now: &mut Now| now.owed != 0;
        drop(self.answered.wait_while(self.now(), owes));
    }
}

impl Drop for Owed {
    fn drop(&mut self) {
        self.0.now().owed -= 1;
        self.0.answered.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn x_fr30_a_service_ends_once_every_request_it_took_is_answered() {
        let answers = Arc::new(Answers::default());
        let (closes, closed) = channel();
        answers.close_at_end(Closer::new(move || {
            let _ = closes.send(());
        }));
        let owed = [answers.take().unwrap(), answers.take().unwrap()];
        let (ends, ended) = channel();
        let ending = {
            let answers = Arc::clone(&answers);
            std::thread::spawn(move || {
                answers.end();
                ends.send(()).unwrap();
            })
        };
        // No more come in from here on, and none that does is taken.
        closed.recv_timeout(WAIT).unwrap();
        assert!(answers.take().is_none());
        for one in owed {
            let early = ended.recv_timeout(Duration::from_millis(50));
            assert_eq!(early, Err(RecvTimeoutError::Timeout), "one is not answered");
            drop(one);
        }
        ended.recv_timeout(WAIT).unwrap();
        ending.join().unwrap();

        // A place that is opened late is closed at once.
        let (closes, closed) = channel();
        answers.close_at_end(Closer::new(move || {
            let _ = closes.send(());
        }));
        closed.try_recv().unwrap();
    }

    #[test]
    fn x_fr30_a_request_that_ends_in_a_panic_holds_up_no_end() {
        let answers = Arc::new(Answers::default());
        let owed = answers.take().unwrap();
        let panics = std::thread::spawn(move || {
            let _owed = owed;
            panic!("the test's own");
        });
        assert!(panics.join().is_err());
        answers.end();
    }
}
