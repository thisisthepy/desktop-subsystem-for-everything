//! What the guest says of its windows, over the way that the kernel's process has to the guest's programs
//! ([`dsw_nt::link`]): the connection as the core knows one, and whoever takes the news. Until there is somebody who shows
//! the windows, they are said here.

use std::sync::Arc;
use std::time::Duration;

use dsw_nt::link::{Link, Not, LONGEST};
use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::{checked, decode, host_accept, local_hello};
use dsx_transport::{Closer, Connection, FrameSender, TransportError};

/// How long a program that began has to say who it is.
const HELLO: Duration = Duration::from_secs(10);

/// One program of the guest's, by its number.
struct Guest {
    link: Arc<Link>,
    with: u64,
}

fn why(not: Not, len: usize) -> TransportError {
    match not {
        Not::Yet => TransportError::Timeout,
        Not::There => TransportError::Closed,
        Not::Fit => TransportError::FrameTooLarge { len, max: LONGEST },
    }
}

impl Connection for Guest {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        let sent = self.link.send(self.with, frame.to_vec());
        sent.map_err(|not| why(not, frame.len()))
    }

    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        let got = self.link.recv(self.with, timeout);
        got.map_err(|not| why(not, 0))
    }

    fn close(&mut self) {
        self.link.close(self.with);
    }

    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        Some(Box::new(Says(Guest {
            link: Arc::clone(&self.link),
            with: self.with,
        })))
    }

    fn closer(&self) -> Result<Closer, TransportError> {
        let (link, with) = (Arc::clone(&self.link), self.with);
        Ok(Closer::new(move || link.close(with)))
    }
}

/// Another handle that says something. It ends nothing when it goes.
struct Says(Guest);

impl FrameSender for Says {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.0.send(frame)
    }
}

/// Takes the news of every program of the guest's that comes, one after the other, until the guest is over. `hears` gets
/// each that can be. One that cannot ends the connection with whoever said it, and the guest may begin again.
fn take(link: &Arc<Link>, says: &dyn Fn(&str), hears: &mut dyn FnMut(Body)) {
    let mut last = 0;
    while let Ok(with) = link.accept(last, None) {
        last = with;
        let mut guest = Guest {
            link: Arc::clone(link),
            with,
        };
        let own = local_hello(concat!("dsw-kernel ", env!("CARGO_PKG_VERSION")), "");
        match host_accept(&mut guest, &own, HELLO) {
            Ok(peer) => says(&format!("{} tells of the guest's windows", peer.build)),
            Err(why) => {
                says(&format!("nobody tells of the guest's windows: {why}"));
                guest.close();
                continue;
            }
        }
        while let Ok(frame) = guest.recv(None) {
            let body = decode(&frame).map_err(|why| why.to_string());
            let body = body.and_then(|body| checked::news(&body).map(|()| body));
            match body {
                Ok(body) => hears(body),
                Err(why) => {
                    says(&format!("the guest tells of what no window is: {why}"));
                    break;
                }
            }
        }
        guest.close();
    }
}

/// What `body` says, in words.
fn told(body: &Body) -> String {
    match body {
        Body::WindowUpdated(told) => {
            let window = told.window.clone().unwrap_or_default();
            let at = window.bounds.unwrap_or_default();
            format!(
                "the window {} of {} is at {}, {} to {}, {}: {:?}{}",
                window.task_id,
                window.package_name,
                at.left,
                at.top,
                at.right,
                at.bottom,
                window.label,
                if window.focused { ", in front" } else { "" }
            )
        }
        Body::WindowRemoved(gone) => format!("the window {} is gone", gone.task_id),
        Body::WindowCall(asked) => {
            format!("the window {} asks for {:?}", asked.window_id, asked.call)
        }
        Body::WindowOrder(order) => {
            format!("the windows from the front are {:?}", order.window_ids)
        }
        Body::WindowCursor(look) => {
            format!("the pointer over {} is {}", look.window_id, look.shape)
        }
        Body::AppDescribed(app) => format!("{} is called {:?}", app.app_id, app.name),
        _ => "something else".to_owned(),
    }
}

/// Has a thread of its own take the news of the guest of `link`, and say them.
pub fn begin(link: Arc<Link>) {
    std::thread::spawn(move || {
        let says = |what: &str| println!("the windows: {what}");
        take(&link, &says, &mut |body| says(&told(&body)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsw_nt::link;
    use dsx_guest_windows::types::WindowOrder;
    use dsx_guest_windows::{encode, guest_connect};
    use dsx_memory::{Pool, PAGE};
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Mutex;

    /// The guest's end, as the driver has it: by the same requests, out of a guest's memory.
    struct Driver<'a> {
        link: &'a Link,
        memory: Pool,
        /// Gets one whenever the line is raised.
        raised: &'a Mutex<Receiver<()>>,
    }

    /// Ends the link however the test ends, so that whoever waits for a program does too.
    struct Ends<'a>(&'a Link);

    impl Drop for Ends<'_> {
        fn drop(&mut self) {
            self.0.over();
        }
    }

    /// A page whose tables are itself, so that the first pages are at their own places.
    const TABLES: u64 = 0x1000;
    const MESSAGE: u64 = 0x10_0000;

    impl<'a> Driver<'a> {
        fn new(link: &'a Link, raised: &'a Mutex<Receiver<()>>) -> Self {
            let memory = Pool::create(4 << 20).unwrap();
            memory.commit(0, 2 << 20).unwrap();
            // Three tables of one entry, and one large page behind them.
            for (at, entry) in [(0, TABLES + PAGE), (PAGE, TABLES + 2 * PAGE)] {
                memory
                    .write(TABLES + at, &(entry | 3).to_le_bytes())
                    .unwrap();
            }
            let large: u64 = 1 << 7 | 3;
            memory
                .write(TABLES + 2 * PAGE, &large.to_le_bytes())
                .unwrap();
            Driver {
                link,
                memory,
                raised,
            }
        }

        fn asks(&self, what: u64, len: usize) -> u32 {
            let given = [what, 0, len as u64, MESSAGE];
            link::answer(self.link, &self.memory, TABLES, given).0
        }

        fn says(&self, message: &[u8]) -> u32 {
            self.memory.write(MESSAGE, message).unwrap();
            self.asks(1, message.len())
        }
    }

    impl Connection for Driver<'_> {
        fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
            match self.says(frame) {
                0 => Ok(()),
                _ => Err(TransportError::Closed),
            }
        }

        fn recv(&mut self, _: Option<Duration>) -> Result<Vec<u8>, TransportError> {
            loop {
                match self.asks(2, LONGEST) {
                    0 => {
                        let raised = self.raised.lock().unwrap();
                        raised.recv().map_err(|_| TransportError::Closed)?
                    }
                    len if len as usize <= LONGEST => {
                        let mut message = vec![0; len as usize];
                        self.memory.read(MESSAGE, &mut message).unwrap();
                        return Ok(message);
                    }
                    _ => return Err(TransportError::Closed),
                }
            }
        }

        fn close(&mut self) {}

        fn closer(&self) -> Result<Closer, TransportError> {
            Err(TransportError::Closed)
        }
    }

    #[test]
    fn w_fr5_news_of_windows_come_out_of_the_guest_and_a_wrong_one_ends_only_its_connection() {
        let link = Arc::new(Link::default());
        let (raises, raised) = channel();
        let raised = Mutex::new(raised);
        link.begins(Box::new(move || {
            raises.send(()).map_err(std::io::Error::other)
        }));
        let (said, heard) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
        std::thread::scope(|threads| {
            let _ends = Ends(&link);
            let host = Arc::clone(&link);
            let (said, heard) = (&said, &heard);
            threads.spawn(move || {
                let says = |what: &str| said.lock().unwrap().push(what.to_owned());
                take(&host, &says, &mut |body| heard.lock().unwrap().push(body));
            });
            let order = |all: &[i32]| {
                encode(Body::WindowOrder(WindowOrder {
                    window_ids: all.to_vec(),
                }))
            };
            // Each wrong one is behind a good one, and the next program is heard again.
            for wrong in [order(&[1, 1]), vec![0xFF; 9]] {
                let mut guest = Driver::new(&link, &raised);
                assert_eq!(guest.asks(0, 0), 0);
                let own = local_hello("an agent", "");
                guest_connect(&mut guest, &own, HELLO).unwrap();
                guest.send(&order(&[2, 1])).unwrap();
                guest.send(&wrong).unwrap();
                assert_eq!(guest.recv(None), Err(TransportError::Closed));
            }
        });
        assert_eq!(heard.lock().unwrap().len(), 2);
        let said = said.lock().unwrap();
        assert_eq!(said.len(), 4, "{said:?}");
        assert!(said[1].contains("twice"), "{said:?}");
    }
}
