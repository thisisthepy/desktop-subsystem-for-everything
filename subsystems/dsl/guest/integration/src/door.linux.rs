//! Where the programs of a distribution ask the host something: to open a link ([`crate::links`]), or what a path is
//! on the other side ([`crate::path`]).
//!
//! The guest's first program listens there. It is one more thing that a thread which is there anyway sleeps on, so
//! nothing runs for it before a program asks.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;

use dsx_base::web_link;

/// The place, in every distribution.
pub const DOOR: &str = "/run/dsl/asks";

/// The most programs of one distribution that wait to be heard at once. The others wait until one leaves.
pub const AT_ONCE: usize = 16;

/// An answer begins with one of these. What was asked for follows the first, and the reason the second.
const DONE: u8 = 0;
const FAILED: u8 = 1;

/// The most bytes that are asked and answered: a link's, and any path's.
const MOST: usize = web_link::MAX_BYTES + 1;

/// What a program asks of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// Opens a web link.
    Open(String),
    /// The host's path for a place, as `dsl_run::place` says it.
    ToHost(String),
    /// The place of a path of the host's.
    ToGuest(String),
}

impl Asked {
    fn bytes(&self) -> Vec<u8> {
        let (kind, text) = match self {
            Asked::Open(link) => (b'o', link),
            Asked::ToHost(place) => (b'h', place),
            Asked::ToGuest(path) => (b'g', path),
        };
        [&[kind], text.as_bytes()].concat()
    }

    fn read(bytes: &[u8]) -> Result<Asked, String> {
        let (kind, text) = bytes.split_first().ok_or("nothing is asked")?;
        let text = std::str::from_utf8(text).map_err(|_| "what is asked is no text")?;
        match kind {
            b'o' => Ok(Asked::Open(web_link::checked(text)?.to_owned())),
            b'h' => Ok(Asked::ToHost(text.to_owned())),
            b'g' => Ok(Asked::ToGuest(text.to_owned())),
            _ => Err("something else is asked".into()),
        }
    }
}

/// A socket whose messages stay whole, as nobody waits for the rest of one here.
fn socket(flags: libc::c_int) -> io::Result<OwnedFd> {
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | flags;
    // SAFETY: no pointers; the descriptor is this caller's alone.
    let made = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
    if made < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just made, and nobody else's.
    Ok(unsafe { OwnedFd::from_raw_fd(made) })
}

fn address(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    // SAFETY: zeroes are an address without a path.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= address.sun_path.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    Ok((address, size_of::<libc::sockaddr_un>() as libc::socklen_t))
}

fn done(result: libc::c_int) -> io::Result<()> {
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Where the programs of one distribution ask.
#[derive(Debug)]
pub struct Door(OwnedFd);

impl Door {
    /// Listens at `path`, where any user of the distribution may ask.
    pub fn make(path: &Path) -> io::Result<Door> {
        let listener = socket(libc::SOCK_NONBLOCK)?;
        let (address, size) = address(path)?;
        // SAFETY: an address of this size, which lives through the call.
        done(unsafe { libc::bind(listener.as_raw_fd(), (&raw const address).cast(), size) })?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
        // SAFETY: no pointers.
        done(unsafe { libc::listen(listener.as_raw_fd(), AT_ONCE as libc::c_int) })?;
        Ok(Door(listener))
    }

    /// Can be read while somebody waits to be let in.
    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// A program that came, if there is one.
    pub fn next(&self) -> Option<Asking> {
        let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        let nobody = std::ptr::null_mut();
        // SAFETY: nothing is written about who came.
        let came = unsafe { libc::accept4(self.fd(), nobody, std::ptr::null_mut(), flags) };
        // SAFETY: just made, and nobody else's.
        (came >= 0).then(|| Asking(unsafe { OwnedFd::from_raw_fd(came) }.into()))
    }
}

/// A program that asks something, and waits for the answer. It hears that the host is gone when
/// this is dropped.
#[derive(Debug)]
pub struct Asking(UnixStream);

impl Asking {
    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// What it asks, once [`Asking::fd`] can be read. `None` when it left.
    pub fn asked(&mut self) -> Option<Result<Asked, String>> {
        let mut bytes = vec![0; MOST + 1];
        let length = self.0.read(&mut bytes).ok().filter(|length| *length > 0)?;
        if length > MOST {
            return Some(Err("what is asked is too long".into()));
        }
        Some(Asked::read(&bytes[..length]))
    }

    /// Answers with what was asked for, or why it cannot be. One that left hears nothing.
    pub fn answer(mut self, how: Result<&str, &str>) {
        let (kind, text) = match how {
            Ok(found) => (DONE, found),
            Err(why) => (FAILED, why),
        };
        let mut answer = vec![kind];
        answer.extend(text.bytes().take(MOST - 1));
        let _ = self.0.write(&answer);
    }
}

/// Asks the host, and gives its answer.
pub fn ask(asked: &Asked) -> Result<String, String> {
    ask_at(Path::new(DOOR), asked)
}

fn ask_at(door: &Path, asked: &Asked) -> Result<String, String> {
    let failed = |why: io::Error| format!("the host cannot be asked: {why}");
    let bytes = asked.bytes();
    if bytes.len() > MOST {
        return Err("it is too long".into());
    }
    let host = socket(0).map_err(failed)?;
    let (address, size) = address(door).map_err(failed)?;
    // SAFETY: an address of this size, which lives through the call.
    done(unsafe { libc::connect(host.as_raw_fd(), (&raw const address).cast(), size) })
        .map_err(failed)?;
    let mut host = UnixStream::from(host);
    host.write_all(&bytes).map_err(failed)?;
    let mut answer = vec![0; MOST];
    let length = host.read(&mut answer).map_err(failed)?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    match &answer[..length] {
        [] => Err("the host is gone".into()),
        [DONE, found @ ..] => Ok(text(found)),
        [_, why @ ..] => Err(text(why)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr24_a_program_hears_what_the_host_answers() {
        let place = std::env::temp_dir().join(format!("dsl-asks-{}", std::process::id()));
        let _ = std::fs::remove_file(&place);
        let door = Door::make(&place).unwrap();
        assert!(door.next().is_none());
        let asks = |asked: Asked, answer: Option<Result<&str, &str>>| {
            let from = place.clone();
            let asking = std::thread::spawn(move || ask_at(&from, &asked));
            let wait = |fd| {
                let mut wait = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one structure, which lives through the call.
                assert_eq!(unsafe { libc::poll(&mut wait, 1, 10_000) }, 1);
            };
            wait(door.fd());
            let mut program = door.next().unwrap();
            wait(program.fd());
            let asked = program.asked().unwrap();
            match (&asked, answer) {
                (Ok(_), Some(answer)) => program.answer(answer),
                (Err(why), _) => program.answer(Err(why)),
                (Ok(_), None) => drop(program),
            }
            (asked, asking.join().unwrap())
        };
        let link = Asked::Open("https://example.com/".into());
        let (asked, told) = asks(link.clone(), Some(Ok("")));
        assert_eq!((asked, told), (Ok(link.clone()), Ok(String::new())));
        let (_, told) = asks(link.clone(), Some(Err("no browser")));
        assert_eq!(told, Err("no browser".into()));
        // The host went away meanwhile.
        assert!(asks(link, None).1.is_err());
        // A program that asks past the check is refused here too.
        let (asked, told) = asks(Asked::Open("file:///etc/passwd".into()), Some(Ok("")));
        assert!(asked.is_err() && told.is_err());
        let place_of = Asked::ToHost("drives:c/a".into());
        let (asked, told) = asks(place_of.clone(), Some(Ok("C:\\a")));
        assert_eq!((asked, told), (Ok(place_of), Ok("C:\\a".into())));
        std::fs::remove_file(&place).unwrap();
    }
}
