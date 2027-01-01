//! The compositors of the running distributions, each with a connection of its own.
//!
//! Every connection is read on one thread and written on another, so neither a distribution
//! that takes nothing nor one that says much holds up the desktop or another distribution.

use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::{decode, encode, host_accept, local_hello};
use dsx_protocol::queue::{channel, Sender};
use dsx_transport::accept_wait::serve_each;
use dsx_transport::{Closer, Connection, Listener, Stop};

/// How long a compositor may take to say who it is.
const HELLO: Duration = Duration::from_secs(5);

/// One distribution's compositor. Its number is never used again.
#[derive(Clone)]
pub struct Guest {
    pub id: u32,
    pub distribution: String,
    link: Sender<Body>,
    closer: Closer,
}

impl Guest {
    /// Sends `body`, in order after everything sent before. A guest that is gone hears nothing.
    pub fn tell(&self, body: Body) {
        let _ = self.link.send(body);
    }

    /// One that nobody serves, for tests of who hears it.
    #[cfg(test)]
    pub fn named(id: u32, distribution: &str) -> Guest {
        Guest {
            id,
            distribution: distribution.to_owned(),
            link: channel().0,
            closer: Closer::new(|| {}),
        }
    }

    /// Ends the connection; [`GuestEvent::Gone`] follows.
    pub fn close(&self) {
        self.closer.close();
    }
}

impl fmt::Debug for Guest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Guest({}, {})", self.id, self.distribution)
    }
}

/// What the compositors do and say. A guest's own events come in the order it caused them.
#[derive(Debug)]
pub enum GuestEvent {
    /// One connected that is not DSL's compositor of this build, and is gone again.
    Refused,
    Up(Guest),
    Said(u32, Body),
    Gone(u32),
}

/// Who hears the guests.
pub trait Hears: Send + Sync + 'static {
    fn hear(&self, event: GuestEvent);
}

/// Serves every compositor that connects to `listener` until `stop`.
pub fn serve(listener: &mut dyn Listener, stop: &Stop, hears: &Arc<dyn Hears>) {
    let (hears, ends) = (Arc::clone(hears), stop.clone());
    let ended = serve_each(
        listener,
        |listener| listener.accept(None),
        stop,
        "dsl-windows-guest",
        |error| eprintln!("dsl: a distribution's windows do not connect: {error}"),
        move |_hold, connection| attend(connection, &*hears, &ends),
    );
    if let Err(error) = ended {
        eprintln!("dsl: no more windows are taken from the distributions: {error}");
    }
}

/// Reads one connection to its end.
fn attend(mut connection: Box<dyn Connection>, hears: &dyn Hears, stop: &Stop) {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let local = local_hello(concat!("dsl-hostd ", env!("CARGO_PKG_VERSION")), "");
    let hello = match host_accept(&mut *connection, &local, HELLO) {
        Ok(hello) => hello,
        Err(error) => {
            eprintln!("dsl: {error}");
            hears.hear(GuestEvent::Refused);
            return;
        }
    };
    let (Some(mut sender), Ok(closer)) = (connection.try_clone_sender(), connection.closer())
    else {
        eprintln!("dsl: the window connection cannot be read and written at once");
        hears.hear(GuestEvent::Refused);
        return;
    };
    let _closing = stop.close_on_stop(closer.clone());
    let (link, queued) = channel::<Body>();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let ends = closer.clone();
    let writer = std::thread::Builder::new()
        .name("dsl-windows-tell".into())
        .spawn(move || {
            while let Ok(body) = queued.recv() {
                if sender.send(&encode(body)).is_err() {
                    ends.close();
                    break;
                }
            }
        });
    if let Err(error) = writer {
        eprintln!("dsl: a distribution's windows are not served: {error}");
        hears.hear(GuestEvent::Refused);
        return;
    }
    hears.hear(GuestEvent::Up(Guest {
        id,
        distribution: hello.guest,
        link,
        closer,
    }));
    while let Ok(frame) = connection.recv(None) {
        match decode(&frame) {
            Ok(body) => hears.hear(GuestEvent::Said(id, body)),
            Err(error) => {
                // What follows on this connection cannot be trusted either.
                eprintln!("dsl: a distribution's compositor is not understood: {error}");
                break;
            }
        }
    }
    connection.close();
    hears.hear(GuestEvent::Gone(id));
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use dsx_guest_windows::guest_connect;
    use dsx_guest_windows::types::Monitors;
    use dsx_protocol::control::RequestTaskFrame;
    use dsx_transport::memory::pair;
    use dsx_transport::Connector;
    use std::sync::mpsc;
    use std::sync::Mutex;

    const WAIT: Duration = Duration::from_secs(20);

    struct Ear(Mutex<mpsc::Sender<GuestEvent>>);

    impl Hears for Ear {
        fn hear(&self, event: GuestEvent) {
            let _ = self.0.lock().unwrap().send(event);
        }
    }

    /// A guest that keeps what it is told, for the tests of what is sent to it.
    pub fn listening(id: u32) -> (Guest, dsx_protocol::queue::Receiver<Body>) {
        let (link, told) = channel();
        let guest = Guest {
            id,
            distribution: format!("distribution-{id}"),
            link,
            closer: Closer::new(|| {}),
        };
        (guest, told)
    }

    #[test]
    fn lfr4_each_distribution_has_a_connection_of_its_own() {
        let (mut listener, mut connector) = pair();
        let (sender, heard) = mpsc::channel();
        let stop = Stop::new();
        let stopping = stop.clone();
        let serving = std::thread::spawn(move || {
            let hears: Arc<dyn Hears> = Arc::new(Ear(Mutex::new(sender)));
            serve(&mut listener, &stopping, &hears);
        });
        let mut connect = |name: &str| {
            let mut connection = connector.connect(WAIT).unwrap();
            guest_connect(&mut *connection, &local_hello("test", name), WAIT).unwrap();
            let Ok(GuestEvent::Up(guest)) = heard.recv_timeout(WAIT) else {
                panic!("the compositor is not announced");
            };
            assert_eq!(guest.distribution, name);
            (connection, guest)
        };
        let (mut ubuntu, on_ubuntu) = connect("ubuntu");
        let (mut mint, on_mint) = connect("mint");
        assert_ne!(on_ubuntu.id, on_mint.id);

        let asked = Body::RequestFrame(RequestTaskFrame { task_id: 7 });
        mint.send(&encode(asked.clone())).unwrap();
        match heard.recv_timeout(WAIT) {
            Ok(GuestEvent::Said(id, body)) => assert_eq!((id, body), (on_mint.id, asked)),
            other => panic!("{other:?}"),
        }
        let told = Body::Monitors(Monitors::default());
        on_ubuntu.tell(told.clone());
        assert_eq!(decode(&ubuntu.recv(Some(WAIT)).unwrap()).unwrap(), told);

        // A message that means nothing ends that connection alone.
        ubuntu.send(&[0xff, 0xff, 0xff]).unwrap();
        assert!(matches!(heard.recv_timeout(WAIT), Ok(GuestEvent::Gone(id)) if id == on_ubuntu.id));
        on_mint.tell(told.clone());
        assert_eq!(decode(&mint.recv(Some(WAIT)).unwrap()).unwrap(), told);
        stop.stop();
        serving.join().unwrap();
    }
}
