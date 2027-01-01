//! Passes the tarball of a distribution from the guest, which writes it over a link of its own, to the
//! `dsl export` that waits for it. Nothing of it is kept here.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dsl_base_protocol::files::{EXPORT_BYTES, EXPORT_DONE, EXPORT_FAILED, EXPORT_LINK};
use dsx_api::answers::Owed;
use dsx_process::link_listener::Carries;
use dsx_transport::{Closer, Connection};

use crate::channels::{self, Caller};
use crate::integration::listen;
use crate::systems::kernel_of;

/// Whoever asked for a tarball, which is owed to them up to its last frame: the service does not end
/// while some of it is on its way.
struct Asker {
    connection: Box<dyn Connection>,
    _owed: Owed,
}

/// How far the tarball of a distribution is.
enum Export {
    /// Whoever asked for it waits for the guest to begin.
    Waits(Asker),
    /// The guest writes it.
    Passes,
    /// The guest wrote all of it, or said why not: this last frame is still to be passed on.
    Written(Asker, Vec<u8>),
    /// The guest is done with the distribution, and its last frame is not here yet.
    Ended,
}

/// The end of an export, for whoever waits for it.
pub struct Last(Asker, Vec<u8>);

impl Last {
    pub fn say(mut self) {
        // One that left hears nothing.
        let _ = self.0.connection.send(&self.1);
    }
}

/// The tarball of each distribution that is exported.
///
/// Whoever asked for one hears its end once the guest is done with the distribution: what they do next
/// may be to start it, or to export it again.
#[derive(Default)]
pub struct Exports(Mutex<BTreeMap<String, Export>>);

impl Exports {
    fn waiting(&self) -> MutexGuard<'_, BTreeMap<String, Export>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `to` gets the tarball of the distribution `id`, which the guest is asked for after this.
    pub fn wait(&self, id: &str, connection: Box<dyn Connection>, owed: Owed) {
        let to = Asker {
            connection,
            _owed: owed,
        };
        self.waiting().insert(id.to_owned(), Export::Waits(to));
    }

    /// The guest is done with `id`. Gives what whoever waits for its tarball is to hear: that it is
    /// whole, or why none comes.
    #[must_use]
    pub fn ended(&self, id: &str, why: &str) -> Option<Last> {
        let (to, last) = {
            let mut waiting = self.waiting();
            match waiting.remove(id) {
                None => return None,
                Some(Export::Passes | Export::Ended) => {
                    waiting.insert(id.to_owned(), Export::Ended);
                    return None;
                }
                Some(Export::Written(to, last)) => (to, last),
                Some(Export::Waits(to)) => {
                    let why = match why {
                        "" => "the guest ended before it wrote anything",
                        why => why,
                    };
                    (to, [&[EXPORT_FAILED][..], why.as_bytes()].concat())
                }
            }
        };
        Some(Last(to, last))
    }

    /// Who waits for the tarball of `id`, which the guest writes from now on.
    fn begin(&self, id: &str) -> Option<Asker> {
        let mut waiting = self.waiting();
        let Some(Export::Waits(to)) = waiting.remove(id) else {
            return None;
        };
        waiting.insert(id.to_owned(), Export::Passes);
        Some(to)
    }

    /// The guest wrote all of `id`, up to the frame `last`.
    fn written(&self, id: String, mut to: Asker, last: Vec<u8>) {
        {
            let mut waiting = self.waiting();
            match waiting.get(&id) {
                Some(Export::Passes) => {
                    waiting.insert(id, Export::Written(to, last));
                    return;
                }
                Some(Export::Ended) => drop(waiting.remove(&id)),
                // The guest is gone, or somebody asked for the next one already.
                _ => {}
            }
        }
        let _ = to.connection.send(&last);
    }

    /// The kernel `kernel` is gone, and writes none any more. Whoever waits for one hears so as what this
    /// gives is dropped. What was written whole before is whole, and that is still to be said.
    #[must_use]
    pub fn over(&self, kernel: &str) -> Vec<Last> {
        let mut gone = Vec::new();
        let mut waiting = self.waiting();
        for (id, export) in std::mem::take(&mut *waiting) {
            if kernel_of(&id) != kernel {
                waiting.insert(id, export);
            } else if let Export::Written(to, last) = export {
                gone.push(Last(to, last));
            }
        }
        gone
    }

    /// Takes the guest's connections until the closer is used. Gives the link for the kernel's program.
    pub fn serve(self: &Arc<Self>, state: &Path) -> Result<((String, String), Closer), String> {
        let place = channels::link(state, EXPORT_LINK);
        let exports = Arc::clone(self);
        let closer = listen(
            &place,
            Carries::Frames,
            Caller::Guest,
            "exports",
            move |guest| exports.pass(guest),
        )?;
        Ok(((EXPORT_LINK.to_owned(), place), closer))
    }

    /// Passes one tarball on. When whoever waits for it leaves, the guest hears so by the end of its
    /// connection, and writes no more. Its own end follows when it sees this one's.
    fn pass(&self, mut guest: Box<dyn Connection>) {
        let id = guest.recv(None).ok();
        let id = id.and_then(|id| String::from_utf8(id).ok());
        let Some((id, mut to)) = id.and_then(|id| self.begin(&id).map(|to| (id, to))) else {
            return eprintln!("dsl-hostd: the guest wrote a tarball that nobody asked for");
        };
        while let Ok(frame) = guest.recv(None) {
            match frame.first() {
                Some(&(EXPORT_DONE | EXPORT_FAILED)) => return self.written(id, to, frame),
                Some(&EXPORT_BYTES) if to.connection.send(&frame).is_ok() => {}
                _ => break,
            }
        }
        // `to` is closed with this, by which whoever waits hears that it is not whole.
        let mut waiting = self.waiting();
        if let Some(Export::Passes | Export::Ended) = waiting.get(&id) {
            waiting.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_api::answers::Answers;
    use dsx_transport::memory::connection_pair;
    use std::time::Duration;

    fn owed() -> Owed {
        Arc::new(Answers::default()).take().unwrap()
    }

    /// The guest was off, and with it the service, while `dsl export` still wrote its file.
    #[test]
    fn l_fr14_the_service_ends_once_the_last_of_a_tarball_is_passed_on() {
        let exports = Arc::new(Exports::default());
        let answers = Arc::new(Answers::default());
        let (mut command, service) = connection_pair();
        exports.wait("a", Box::new(service), answers.take().unwrap());
        let (mut guest, theirs) = connection_pair();
        guest.send(b"a").unwrap();
        guest.send(&[EXPORT_BYTES, 1]).unwrap();
        let passing = {
            let exports = Arc::clone(&exports);
            std::thread::spawn(move || exports.pass(Box::new(theirs)))
        };
        assert_eq!(command.recv(None).unwrap(), [EXPORT_BYTES, 1]);
        // The guest is done with it, and gone, before its last frame is passed on.
        assert!(exports.ended("a", "").is_none());
        assert!(exports.over("a").is_empty());
        let (ends, ended) = std::sync::mpsc::channel();
        let ending = std::thread::spawn(move || {
            answers.end();
            ends.send(()).unwrap();
        });
        assert!(ended.recv_timeout(Duration::from_millis(50)).is_err());
        guest.send(&[EXPORT_DONE]).unwrap();
        ended.recv().unwrap();
        let last = command.recv(Some(Duration::ZERO)).unwrap();
        assert_eq!(last, [EXPORT_DONE]);
        passing.join().unwrap();
        ending.join().unwrap();
    }

    #[test]
    fn l_fr14_each_tarball_goes_to_whoever_asked_for_it() {
        let exports = Arc::new(Exports::default());
        let mut asked = ["a", "b"].map(|id| {
            let (command, service) = connection_pair();
            exports.wait(id, Box::new(service), owed());
            command
        });
        // `b` begins first.
        for (at, id) in [(1, "b"), (0, "a")] {
            let (mut guest, theirs) = connection_pair();
            let passing = {
                let exports = Arc::clone(&exports);
                std::thread::spawn(move || exports.pass(Box::new(theirs)))
            };
            guest.send(id.as_bytes()).unwrap();
            guest
                .send(&[&[EXPORT_BYTES], id.as_bytes()].concat())
                .unwrap();
            guest.send(&[EXPORT_DONE]).unwrap();
            // The service closes the connection once it passed all of it on.
            assert!(guest.recv(None).is_err());
            let command = &mut asked[at];
            assert_eq!(command.recv(None).unwrap()[1..], *id.as_bytes());
            // It is told of the end once the distribution can start again, whichever comes first here.
            if id == "b" {
                passing.join().unwrap();
                assert!(command.recv(Some(Duration::from_millis(50))).is_err());
                exports.ended(id, "").unwrap().say();
            } else {
                if let Some(last) = exports.ended(id, "") {
                    last.say();
                }
                passing.join().unwrap();
            }
            assert_eq!(command.recv(None).unwrap(), [EXPORT_DONE]);
            assert!(command.recv(None).is_err());
        }
    }

    #[test]
    fn l_fr14_an_export_that_nobody_or_only_one_side_goes_on_with_ends() {
        let exports = Exports::default();
        let (mut command, service) = connection_pair();
        exports.wait("a", Box::new(service), owed());
        exports.ended("a", "no disk").unwrap().say();
        let last = command.recv(None).unwrap();
        assert_eq!((last[0], &last[1..]), (EXPORT_FAILED, &b"no disk"[..]));

        // The command left: the guest is not listened to any longer.
        let (command, service) = connection_pair();
        exports.wait("a", Box::new(service), owed());
        drop(command);
        let (mut guest, theirs) = connection_pair();
        guest.send(b"a").unwrap();
        guest.send(&[EXPORT_BYTES, 1]).unwrap();
        exports.pass(Box::new(theirs));
        assert!(guest.recv(None).is_err());
        assert!(exports.waiting().is_empty());

        // The guest left as it had written all of another one.
        let (mut command, service) = connection_pair();
        exports.wait("b", Box::new(service), owed());
        let (mut guest, theirs) = connection_pair();
        guest.send(b"b").unwrap();
        guest.send(&[EXPORT_DONE]).unwrap();
        exports.pass(Box::new(theirs));
        // One that waits for another kernel goes on waiting.
        let (mut other, service) = connection_pair();
        exports.wait("c", Box::new(service), owed());
        exports.over("b").into_iter().for_each(Last::say);
        assert_eq!(command.recv(None).unwrap(), [EXPORT_DONE]);
        let quiet = other.recv(Some(Duration::ZERO));
        assert_eq!(quiet, Err(dsx_transport::TransportError::Timeout));

        // One whose own kernel is gone hears so.
        assert!(exports.over("c").is_empty());
        assert!(other.recv(None).is_err());
    }
}
