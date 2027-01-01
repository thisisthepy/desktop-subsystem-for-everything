//! The shells of the host's terminals in the guest.
//!
//! A program asks the service for a shell, and the service asks the guest's first program, which
//! answers with a connection for that shell alone. The service then passes what comes on one to
//! the other as it is. It keeps nothing in between: a terminal that takes no more holds up its
//! own shell and no other. A shell that takes no input holds up nothing here: the program sends no
//! more than a window of it that the guest has not answered, and the guest always takes that, so the
//! service hears at once that the program is gone.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dsl_base_protocol::types::OpenShell;
use dsl_base_protocol::{decode, encode, Body, SHELL_LINK};
use dsx_process::link_listener::{Carries, LinkListener};
use dsx_process::terminal::NOT_STARTED;
use dsx_protocol::host_api;
use dsx_protocol::host_api::types::{envelope, ShellExited};
use dsx_transport::accept_wait::{serve_each, Hold};
use dsx_transport::{Connection, FrameSender, Listener, Stop, TransportError};

use crate::channels::{self, Caller};
use crate::session::Session;
use crate::systems::kernel_of;

/// How long the guest may take to say which shell a connection is for, which it does at once.
const FIRST_WORD: Duration = Duration::from_secs(5);

type Opened = Result<Box<dyn Connection>, String>;

#[derive(Default)]
struct Now {
    /// The first program of each kernel's guest, while it is there.
    guests: BTreeMap<String, Box<dyn FrameSender>>,
    /// The number of the last shell.
    last: u64,
    /// The kernel of each shell that is asked for, and who waits for it.
    awaited: BTreeMap<u64, (String, Sender<Opened>)>,
}

/// The shells of this service's guests.
pub struct Shells {
    session: Arc<Session>,
    now: Mutex<Now>,
}

impl Shells {
    pub fn new(session: Arc<Session>) -> Shells {
        Shells {
            session,
            now: Mutex::default(),
        }
    }

    /// The name and the place of the link for the kernel's program.
    pub fn link(state: &Path) -> (String, String) {
        (SHELL_LINK.to_owned(), channels::link(state, SHELL_LINK))
    }

    /// Where the guests connect for each shell, before any starts.
    pub fn listen(state: &Path) -> Result<LinkListener, String> {
        channels::bind(&Shells::link(state).1, Carries::Frames, Caller::Guest)
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the guests' connections on a thread that sleeps until one comes. Each says which shell
    /// it is for on a thread of its own, so one that says nothing holds up no other shell.
    pub fn take(self: &Arc<Self>, mut listener: impl Listener + 'static) -> io::Result<()> {
        let shells = Arc::clone(self);
        let run = move || {
            let accept = |listener: &mut _| Listener::accept(listener, None);
            let failed = |why: &TransportError| {
                if *why != TransportError::Closed {
                    eprintln!("dsl-hostd: a shell of the guest could not connect: {why}");
                }
            };
            let serve = move |hold: Hold, connection| shells.take_one(hold.with(connection));
            let name = "dsl-shell-opens";
            // It lasts as long as the service.
            let over = Stop::new();
            if let Err(why) = serve_each(&mut listener, accept, &over, name, failed, serve) {
                eprintln!("dsl-hostd: no more shells of the guest are taken: {why}");
            }
        };
        std::thread::Builder::new()
            .name("dsl-shells".into())
            .spawn(run)
            .map(drop)
    }

    /// Gives the guest's `connection` to whoever waits for its shell.
    fn take_one(&self, mut connection: Box<dyn Connection>) {
        let first = connection.recv(Some(FIRST_WORD)).ok();
        match first.map(|frame| decode(&frame)) {
            Some(Ok(Body::ShellOpened(opened))) => self.opened(opened.shell, Ok(connection)),
            _ => eprintln!("dsl-hostd: a connection of the guest is for no shell"),
        }
    }

    /// The first program of `kernel`'s guest can be asked for shells.
    pub fn guest_is_there(&self, kernel: &str, guest: Option<Box<dyn FrameSender>>) {
        if let Some(guest) = guest {
            self.now().guests.insert(kernel.to_owned(), guest);
        }
    }

    /// Tells the first program of `kernel`'s guest something else, by the same way: one message at a time.
    pub fn tell_guest(&self, kernel: &str, body: Body) {
        if let Some(guest) = self.now().guests.get_mut(kernel) {
            // One that is gone hears nothing.
            let _ = guest.send(&encode(body));
        }
    }

    /// It cannot any more, and neither can one it was asked for come.
    pub fn guest_is_gone(&self, kernel: &str) {
        let mut now = self.now();
        now.guests.remove(kernel);
        now.awaited.retain(|_, (of, _)| of != kernel);
    }

    /// The guest answered for the shell `number`. One that nobody waits for is closed.
    pub fn opened(&self, number: u64, how: Opened) {
        if let Some((_, waits)) = self.now().awaited.remove(&number) {
            let _ = waits.send(how);
        }
    }

    /// Opens a shell once its distribution is up, and gives the connection that carries it. The
    /// number it is asked for by is chosen here.
    pub fn open(&self, mut asked: OpenShell) -> Opened {
        self.session.wait_until_up(&asked.distribution)?;
        let gone = format!("{} is shut down", asked.distribution);
        let answer = {
            let mut now = self.now();
            now.last += 1;
            let shell = now.last;
            let (answers, answer) = channel();
            let kernel = kernel_of(&asked.distribution).to_owned();
            now.awaited.insert(shell, (kernel.clone(), answers));
            asked.shell = shell;
            let ask = encode(Body::OpenShell(asked));
            let asked = now.guests.get_mut(&kernel).map(|guest| guest.send(&ask));
            if !matches!(asked, Some(Ok(()))) {
                now.awaited.remove(&shell);
                return Err(gone);
            }
            answer
        };
        answer.recv().map_err(|_| gone)?
    }
}

/// Passes what the terminal's program and the shell say to each other until one of them leaves.
pub fn pass(client: Box<dyn Connection>, shell: Box<dyn Connection>) -> Result<(), TransportError> {
    let unshared = || TransportError::Unsupported("sending while receiving".into());
    let mut to_client = client.try_clone_sender().ok_or_else(unshared)?;
    let mut to_shell = shell.try_clone_sender().ok_or_else(unshared)?;
    let (client_leaves, shell_ends) = (client.closer()?, shell.closer()?);
    let (mut client, mut shell) = (client, shell);
    let input = std::thread::Builder::new()
        .name("dsl-shell-in".into())
        .spawn(move || {
            pass_on(&mut *client, &mut *to_shell);
            // The terminal is gone, which the guest hangs the shell up for.
            shell_ends.close();
        })
        .map_err(TransportError::from)?;
    if pass_on(&mut *shell, &mut *to_client) {
        // It ended without a word when its distribution did. After the shell's own end nobody
        // reads this.
        let end = envelope::Body::ShellExited(ShellExited {
            exit_code: NOT_STARTED,
            error: "the distribution shut down".into(),
        });
        let end = host_api::encode(&host_api::types::Envelope { body: Some(end) });
        if to_client.send(&end).is_err() {
            client_leaves.close();
        }
    } else {
        client_leaves.close();
    }
    // The program leaves once it has read the shell's end.
    let _ = input.join();
    Ok(())
}

/// Passes each frame on. True once `from` has no more, and false when `to` takes none.
fn pass_on(from: &mut dyn Connection, to: &mut dyn FrameSender) -> bool {
    loop {
        match from.recv(None) {
            Ok(frame) => {
                if to.send(&frame).is_err() {
                    return false;
                }
            }
            Err(TransportError::Timeout) => {}
            Err(TransportError::Closed) => return true,
            Err(why) => {
                eprintln!("dsl-hostd: a shell's connection was lost: {why}");
                return true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsl_base_protocol::types::ShellOpened;
    use dsx_transport::memory::{connection_pair, pair};
    use dsx_transport::Connector;

    fn asked() -> OpenShell {
        OpenShell {
            distribution: "a".into(),
            command: "true".into(),
            folder: "/srv".into(),
            ..OpenShell::default()
        }
    }

    #[test]
    fn l_fr6_the_guest_answers_for_the_shell_it_was_asked_for() {
        let session = Arc::new(Session::new(&["a".into()], &["a".into()]));
        let shells = Arc::new(Shells::new(Arc::clone(&session)));
        let (service, mut guest) = connection_pair();
        shells.guest_is_there("a", service.try_clone_sender());
        let open = |shells: &Arc<Shells>| {
            let shells = Arc::clone(shells);
            std::thread::spawn(move || shells.open(asked()).map(drop))
        };
        // It waits for the distribution, which starts.
        let waiting = open(&shells);
        session.up("a");
        let Ok(Body::OpenShell(first)) = decode(&guest.recv(None).unwrap()) else {
            panic!("the guest was asked for something else");
        };
        assert_eq!(
            (first.distribution, first.command, first.folder),
            ("a".into(), "true".into(), "/srv".into())
        );
        // One that nobody asked for is let go.
        shells.opened(first.shell + 1, Ok(Box::new(connection_pair().0)));
        shells.opened(first.shell, Ok(Box::new(connection_pair().0)));
        assert_eq!(waiting.join().unwrap(), Ok(()));

        let waiting = open(&shells);
        let Ok(Body::OpenShell(second)) = decode(&guest.recv(None).unwrap()) else {
            panic!("the guest was asked for something else");
        };
        shells.opened(second.shell, Err("no room".into()));
        assert_eq!(waiting.join().unwrap(), Err("no room".into()));

        let waiting = open(&shells);
        guest.recv(None).unwrap();
        // The end of another kernel is none of its business.
        shells.guest_is_gone("b");
        assert!(!waiting.is_finished());
        shells.guest_is_gone("a");
        assert!(waiting.join().unwrap().is_err());
        assert!(shells.open(asked()).is_err());
    }

    #[test]
    fn l_fr6_a_connection_that_says_nothing_holds_up_no_other_shell() {
        let session = Arc::new(Session::new(&["a".into()], &["a".into()]));
        session.up("a");
        let shells = Arc::new(Shells::new(session));
        let (service, mut guest) = connection_pair();
        shells.guest_is_there("a", service.try_clone_sender());
        let (listener, mut connector) = pair();
        shells.take(listener).unwrap();
        let opening = {
            let shells = Arc::clone(&shells);
            std::thread::spawn(move || shells.open(asked()))
        };
        let Ok(Body::OpenShell(wanted)) = decode(&guest.recv(None).unwrap()) else {
            panic!("the guest was asked for something else");
        };
        let mut silent = connector.connect(FIRST_WORD).unwrap();
        let mut for_it = connector.connect(FIRST_WORD).unwrap();
        let shell = wanted.shell;
        let opened = encode(Body::ShellOpened(ShellOpened { shell }));
        for_it.send(&opened).unwrap();
        let mut opened = opening.join().unwrap().unwrap();
        opened.send(b"output").unwrap();
        assert_eq!(for_it.recv(None).unwrap(), b"output");
        // It would have been let go after its time, had the other waited for it.
        let said = silent.recv(Some(Duration::ZERO));
        assert_eq!(said, Err(TransportError::Timeout));
    }

    #[test]
    fn l_fr6_what_is_said_passes_both_ways_and_each_side_hears_the_others_end() {
        let start = || {
            let ((client, service), (shell, guest)) = (connection_pair(), connection_pair());
            let passing = std::thread::spawn(move || pass(Box::new(service), Box::new(shell)));
            (client, guest, passing)
        };
        let (mut client, mut guest, passing) = start();
        client.send(b"keys").unwrap();
        assert_eq!(guest.recv(None).unwrap(), b"keys");
        guest.send(b"output").unwrap();
        guest.close();
        assert_eq!(client.recv(None).unwrap(), b"output");
        let end = host_api::decode(&client.recv(None).unwrap()).unwrap().body;
        assert!(matches!(end, Some(envelope::Body::ShellExited(end)) if !end.error.is_empty()));
        client.close();
        passing.join().unwrap().unwrap();

        let (mut client, mut guest, passing) = start();
        client.close();
        assert_eq!(guest.recv(None), Err(TransportError::Closed));
        passing.join().unwrap().unwrap();
    }
}
