//! The connections to the host: the window link, and the two streams of its renderer.
//!
//! The window link is read on a thread of its own, which hands every message to the program's
//! loop. When the host's window manager goes away the thread dials the next one; the apps stay,
//! and their windows are told to the new one from the start. There is a link only while there are
//! apps, so that the host runs nothing for the windows of a distribution that has none.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dsl_base_protocol::{GRAPHICS_PROCESS_LINK, GRAPHICS_WINDOWS_LINK, WINDOWS_LINK};
use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::{decode, guest_connect, local_hello, send_on};
use dsx_transport::stream::{shut_down_both_ways, FramedConnection, StreamSocket};
use dsx_transport::{Connection, FrameSender};
use smithay::reexports::calloop::channel::Sender;

use super::devices::held;
use crate::gfx::Renderer;

/// How the guest's kernel gives the socket of a program of the host: `_IO('H', 0xd0)` on its
/// device.
const CONNECT: libc::c_ulong = (b'H' as libc::c_ulong) << 8 | 0xd0;

/// How long the host may take to answer a hello.
const ANSWER: Duration = Duration::from_secs(5);

/// While the host has no window manager: how long to the next try, which doubles from the first
/// to the last of these. Nothing says when a program of the host starts to listen.
const FIRST_RETRY: Duration = Duration::from_millis(250);
const LAST_RETRY: Duration = Duration::from_secs(8);

/// A connected socket of the host's program `name`.
pub fn dial(name: &str) -> io::Result<OwnedFd> {
    let device = held(name)?;
    loop {
        // SAFETY: the request takes no argument and returns a new descriptor or an error.
        let fd = unsafe { libc::ioctl(device.as_raw_fd(), CONNECT as _) };
        if fd >= 0 {
            // SAFETY: the kernel just made the descriptor for this caller alone.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// How a descriptor of a GPU buffer goes to a program of the host, with the bytes that say what
/// it is: `_IOW('H', 0xd2, struct hosted_link_gift)` on the connected socket.
const GIVE: libc::c_ulong = 1 << 30
    | (std::mem::size_of::<Gift>() as libc::c_ulong) << 16
    | (b'H' as libc::c_ulong) << 8
    | 0xd2;

/// The kernel's `struct hosted_link_gift`.
#[repr(C)]
struct Gift {
    fd: i32,
    length: u32,
    bytes: [u8; 248],
}

/// Sends `bytes` with the host's own descriptor of the GPU buffer `buffer`, after everything
/// sent before.
pub fn give(link: &File, buffer: RawFd, bytes: &[u8]) -> io::Result<()> {
    let mut gift = Gift {
        fd: buffer,
        length: bytes.len() as u32,
        bytes: [0; 248],
    };
    gift.bytes
        .get_mut(..bytes.len())
        .ok_or(io::ErrorKind::InvalidInput)?
        .copy_from_slice(bytes);
    loop {
        // SAFETY: the request reads the structure it is given, which is as long as it says.
        let done = unsafe { libc::ioctl(link.as_raw_fd(), GIVE as _, &gift) };
        if done >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// The key the host's window manager takes lent memory with.
pub type Key = [u64; 2];

/// How the host is lent pages of this program's: `_IOW('H', 0xd1, struct hosted_link_loan)` on
/// the connected socket.
const LEND: libc::c_ulong = 1 << 30
    | (std::mem::size_of::<Loan>() as libc::c_ulong) << 16
    | (b'H' as libc::c_ulong) << 8
    | 0xd1;

/// The host only reads them (`HOSTED_LINK_LEND_READ`).
const LEND_READ: u64 = 1;

/// The kernel's `struct hosted_link_loan`.
#[repr(C)]
struct Loan {
    address: u64,
    length: u64,
    key: Key,
    flags: u64,
}

/// The window link's socket.
struct Socket(UnixStream);

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl StreamSocket for Socket {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
    fn shutdown(&mut self) {
        shut_down_both_ways(|how| self.0.shutdown(how));
    }
    fn try_clone(&self) -> io::Result<Socket> {
        self.0.try_clone().map(Socket)
    }
}

/// What the link's thread tells the program's loop.
pub enum LinkEvent {
    /// A window manager answered; this sends to it.
    Up(Host),
    Message(Box<Body>),
    /// The window manager is gone.
    Down,
    /// None answers, which is said after each try.
    Nobody,
}

#[derive(Default)]
struct Wish {
    wanted: bool,
    /// The connection that is up, or on its way.
    socket: Option<Arc<UnixStream>>,
}

/// Whether there has to be a link, which the program's loop says.
#[derive(Clone, Default)]
pub struct Link(Arc<(Mutex<Wish>, Condvar)>);

impl Link {
    fn wish(&self) -> MutexGuard<'_, Wish> {
        self.0 .0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the thread keep a link up from now on, or end the one there is.
    pub fn want(&self, wanted: bool) {
        let mut wish = self.wish();
        wish.wanted = wanted;
        if let Some(socket) = wish.socket.take_if(|_| !wanted) {
            // Its reader sees the end, as when the window manager goes away.
            shut_down_both_ways(|how| socket.shutdown(how));
        }
        self.0 .1.notify_all();
    }

    /// Waits until a link is wanted. False when one was already.
    fn wait(&self) -> bool {
        let wish = self.wish();
        let waits = !wish.wanted;
        drop((self.0 .1).wait_while(wish, |wish| !wish.wanted));
        waits
    }

    /// Waits for `time`, or until no link is wanted.
    fn pause(&self, time: Duration) {
        let wish = self.wish();
        drop((self.0 .1).wait_timeout_while(wish, time, |wish| wish.wanted));
    }

    /// Waits until no link is wanted.
    fn wait_for_the_last_app(&self) {
        let wish = self.wish();
        drop((self.0 .1).wait_while(wish, |wish| wish.wanted));
    }

    /// Has `socket` be the one that ends when no link is wanted. False when none is already.
    fn is_up(&self, socket: &Arc<UnixStream>) -> bool {
        let mut wish = self.wish();
        wish.socket = wish.wanted.then(|| Arc::clone(socket));
        wish.wanted
    }
}

/// The sending side of the link.
#[derive(Clone)]
pub struct Host {
    sender: Arc<Mutex<Box<dyn FrameSender>>>,
    socket: Arc<UnixStream>,
}

impl Host {
    /// Sends `body`. A failure is not told here: the link's thread sees the end of the same
    /// connection.
    pub fn send(&self, body: Body) {
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        let _ = send_on(&mut **sender, body);
    }

    /// Has the host read these pages of this program's where they are.
    pub fn lend(&self, address: u64, length: u64, key: Key) -> io::Result<()> {
        let loan = Loan {
            address,
            length,
            key,
            flags: LEND_READ,
        };
        loop {
            // SAFETY: the request reads the structure it is given, which is as long as it says.
            let done = unsafe { libc::ioctl(self.socket.as_raw_fd(), LEND as _, &loan) };
            if done >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

/// Why there is no window manager.
#[derive(Debug, PartialEq, Eq)]
enum Unreached {
    /// None listens, or none answers, which another try may change.
    NotYet(String),
    /// No try will change it.
    Never(String),
}

impl From<io::Error> for Unreached {
    fn from(why: io::Error) -> Unreached {
        use io::ErrorKind::{ConnectionRefused, NotFound, PermissionDenied, Unsupported};
        match why.kind() {
            ConnectionRefused => {
                Unreached::NotYet(format!("no window manager on the host yet: {why}"))
            }
            PermissionDenied => Unreached::Never(format!(
                "this program may not reach the host's window manager: {why}"
            )),
            NotFound | Unsupported => Unreached::Never(format!("the host shows no windows: {why}")),
            _ => Unreached::NotYet(format!("the host's window manager is not reached: {why}")),
        }
    }
}

fn connect(link: &Link, distribution: &str) -> Result<(FramedConnection<Socket>, Host), Unreached> {
    let stream = UnixStream::from(dial(WINDOWS_LINK)?);
    let socket = Arc::new(stream.try_clone()?);
    let not_yet = |why: String| Unreached::NotYet(why);
    if !link.is_up(&socket) {
        return Err(not_yet("the last app is gone".to_owned()));
    }
    let mut connection = FramedConnection::new(Socket(stream));
    let build = concat!("dsl-compositor ", env!("CARGO_PKG_VERSION"));
    guest_connect(&mut connection, &local_hello(build, distribution), ANSWER)
        .map_err(|why| not_yet(format!("the host's window manager does not answer: {why}")))?;
    let sender = connection
        .try_clone_sender()
        .ok_or_else(|| not_yet("the window connection cannot be shared".to_owned()))?;
    let sender = Arc::new(Mutex::new(sender));
    Ok((connection, Host { sender, socket }))
}

/// Keeps the link up while one is wanted, until the program's loop is gone.
pub fn start(distribution: String, events: Sender<LinkEvent>) -> io::Result<Link> {
    let link = Link::default();
    let own = link.clone();
    std::thread::Builder::new()
        .name("host-link".to_owned())
        .spawn(move || {
            let mut wait = FIRST_RETRY;
            let mut said = String::new();
            loop {
                if link.wait() {
                    wait = FIRST_RETRY;
                }
                let (mut connection, host) = match connect(&link, &distribution) {
                    Ok(connected) => connected,
                    Err(_) if !link.wish().wanted => continue,
                    Err(why) => {
                        let (why, is_final) = match why {
                            Unreached::NotYet(why) => (why, false),
                            Unreached::Never(why) => (why, true),
                        };
                        if why != said {
                            eprintln!("dsl-compositor: {why}");
                            said = why;
                        }
                        if events.send(LinkEvent::Nobody).is_err() {
                            return;
                        }
                        if is_final {
                            link.wait_for_the_last_app();
                            continue;
                        }
                        link.pause(wait);
                        wait = (wait * 2).min(LAST_RETRY);
                        continue;
                    }
                };
                wait = FIRST_RETRY;
                said.clear();
                if events.send(LinkEvent::Up(host)).is_err() {
                    return;
                }
                while let Ok(frame) = connection.recv(None) {
                    match decode(&frame) {
                        Ok(body) => {
                            if events.send(LinkEvent::Message(Box::new(body))).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            eprintln!("dsl-compositor: dropped a message of the host: {error}")
                        }
                    }
                }
                if events.send(LinkEvent::Down).is_err() {
                    return;
                }
            }
        })
        .map(|_| own)
}

/// The renderer's streams. The first stays open for as long as the renderer is used: its end
/// tells the renderer that this program is gone.
pub struct Graphics {
    pub renderer: Renderer<File>,
    _process: File,
}

impl Graphics {
    pub fn open() -> io::Result<Graphics> {
        let mut process = File::from(dial(GRAPHICS_PROCESS_LINK)?);
        let stream = File::from(dial(GRAPHICS_WINDOWS_LINK)?);
        let renderer = Renderer::open(&mut process, stream)?;
        Ok(Graphics {
            renderer,
            _process: process,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_a_link_ends_with_the_last_app() {
        let link = Link::default();
        let (ours, mut hosts) = UnixStream::pair().unwrap();
        let ours = Arc::new(ours);
        assert!(!link.is_up(&ours), "no app is there yet");

        link.want(true);
        assert!(!link.wait());
        assert!(link.is_up(&ours));
        link.want(true);
        ours.as_ref().write_all(b"w").unwrap();
        hosts.read_exact(&mut [0]).unwrap();

        link.want(false);
        assert_eq!(hosts.read(&mut [0]).unwrap(), 0);
        // Nobody waits out a retry for an app that is gone.
        link.pause(Duration::from_secs(3600));
    }

    #[test]
    fn l_fr4_a_window_manager_that_is_refused_is_not_one_that_does_not_run_yet() {
        let of = |kind: io::ErrorKind| Unreached::from(io::Error::from(kind));
        let not_yet = of(io::ErrorKind::ConnectionRefused);
        assert!(matches!(&not_yet, Unreached::NotYet(why) if why.contains("yet")));
        let refused = of(io::ErrorKind::PermissionDenied);
        assert!(matches!(&refused, Unreached::Never(why) if !why.contains("yet")));
        assert!(matches!(of(io::ErrorKind::NotFound), Unreached::Never(_)));
        assert!(matches!(of(io::ErrorKind::TimedOut), Unreached::NotYet(_)));
    }

    #[test]
    fn l_fr4_who_is_refused_waits_for_the_last_app_and_not_for_another_try() {
        let link = Link::default();
        link.want(true);
        let waits = link.clone();
        let thread = std::thread::spawn(move || waits.wait_for_the_last_app());
        link.want(false);
        thread.join().unwrap();
    }

    #[test]
    fn l_fr4_a_link_waits_for_an_app() {
        let link = Link::default();
        let waits = link.clone();
        let thread = std::thread::spawn(move || waits.wait());
        link.want(true);
        thread.join().unwrap();
    }
}
