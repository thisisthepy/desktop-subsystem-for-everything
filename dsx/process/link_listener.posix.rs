// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! The place as a Unix socket that only the user's programs open. The other side of every
//! connection is asked who it is, which the host answers.

use super::Carries;
use dsx_files::folder::Passing;
use dsx_kernel::links::{open_own, Keeper};
use dsx_transport::stream::{
    accept_when_ready, shut_down_both_ways, FramedConnection, RawStreamConnection, Readiness,
    StreamSocket,
};
use dsx_transport::{socket_path, Closer, Connection, Listener, TransportError};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// One end of a connection.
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

/// The user at the other end of `stream`.
fn user_of(stream: &UnixStream) -> io::Result<libc::uid_t> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: plain data; the call fills it, and is told its size.
        let mut who: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: as above.
        let told = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::from_mut(&mut who).cast(),
                &mut length,
            )
        };
        if told != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(who.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut user, mut group) = (0, 0);
        // SAFETY: the call writes the two numbers.
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(user)
    }
}

/// The process at the other end of `stream`.
pub fn peer_process(stream: &UnixStream) -> io::Result<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        // SAFETY: zero is a valid ucred; getsockopt fills it in.
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: SO_PEERCRED writes one ucred into a buffer of the size given.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::from_mut(&mut cred).cast(),
                &mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.pid as u32)
    }
    #[cfg(not(target_os = "linux"))]
    {
        /// `SOL_LOCAL` and `LOCAL_PEERPID`, which macOS's headers give.
        const SOL_LOCAL: libc::c_int = 0;
        const LOCAL_PEERPID: libc::c_int = 2;
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: the option writes one pid into a buffer of the size given.
        let result = unsafe {
            libc::getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERPID,
                std::ptr::from_mut(&mut pid).cast(),
                &mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid as u32)
    }
}

/// Fails when the other end of `stream` is another user's program.
fn of_this_user(stream: UnixStream) -> io::Result<UnixStream> {
    // SAFETY: has no arguments and cannot fail.
    if user_of(&stream)? != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stream)
}

/// Listens at a socket file, which goes when this is dropped.
pub struct LinkListener {
    listener: UnixListener,
    place: PathBuf,
    carries: Carries,
    /// Written by the closer and never read, so that every wait after it ends too.
    stop: (Arc<UnixStream>, UnixStream),
}

impl LinkListener {
    /// Listens at `place`, a path no other program listens at. A file that a program left when
    /// it ended is replaced. The programs of a container are the user's here, and whoever starts
    /// it shows them the socket, so there is nothing to do for `_inside`.
    pub fn bind(place: &str, carries: Carries, _inside: Option<&str>) -> io::Result<LinkListener> {
        let place = Path::new(place);
        match std::fs::symlink_metadata(place) {
            Ok(there) if there.file_type().is_socket() => match socket_path::connect(place) {
                Ok(_) => return Err(io::ErrorKind::AddrInUse.into()),
                Err(_) => std::fs::remove_file(place)?,
            },
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = socket_path::bind(place)?;
        std::fs::set_permissions(place, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let (rings, hears) = UnixStream::pair()?;
        Ok(LinkListener {
            listener,
            place: place.to_owned(),
            carries,
            stop: (Arc::new(rings), hears),
        })
    }
}

impl Drop for LinkListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.place);
    }
}

fn readiness(stop: i32, listening: i32, timeout: Option<Duration>) -> io::Result<Readiness> {
    let mut waits = [stop, listening].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let millis = timeout.map_or(-1, |left| {
        left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32
    });
    // SAFETY: two entries, which outlive the call.
    if unsafe { libc::poll(waits.as_mut_ptr(), 2, millis) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(Readiness::Ready);
        }
        return Err(error);
    }
    Ok(match waits.map(|wait| wait.revents != 0) {
        [true, _] => Readiness::Closed,
        [_, true] => Readiness::Ready,
        _ => Readiness::TimedOut,
    })
}

impl LinkListener {
    /// The next program that connects.
    fn stream(&mut self, timeout: Option<Duration>) -> Result<UnixStream, TransportError> {
        let (stop, listening) = (self.stop.1.as_raw_fd(), self.listener.as_raw_fd());
        let stream = accept_when_ready(
            timeout,
            || of_this_user(self.listener.accept()?.0),
            |left| readiness(stop, listening, left),
        )?;
        // macOS hands a connection the listener's own mode.
        stream.set_nonblocking(false)?;
        Ok(stream)
    }

    /// Waits for a program to connect, and gives a connection that takes open files to it.
    pub fn accept_passing(&mut self) -> Result<Passing, TransportError> {
        self.stream(None).map(Passing::new)
    }

    /// Listens at `place` for a program that gives open files to this one. Whoever opened them with an
    /// administrator's rights gave them to a program of the user's here, which comes with them.
    pub fn bind_for_administrators(place: &str) -> io::Result<LinkListener> {
        LinkListener::bind(place, Carries::Bytes, None)
    }

    /// Waits for a program to connect that gives open files to this one.
    pub fn accept_given(&mut self) -> Result<Passing, TransportError> {
        self.accept_passing()
    }

    /// Waits for a program of the guest to connect that shares memory of its own
    /// ([`take_memory`]).
    pub fn accept_sharing(&mut self) -> Result<UnixStream, TransportError> {
        self.stream(None)
    }

    /// [`Self::accept_passing`], for a program that answers one process alone: a connection of any
    /// process that `is_it` does not know is closed unread.
    pub fn accept_passing_of(
        &mut self,
        is_it: &mut dyn FnMut(u32) -> bool,
    ) -> Result<Passing, TransportError> {
        loop {
            let stream = self.stream(None)?;
            if peer_process(&stream).is_ok_and(&mut *is_it) {
                return Ok(Passing::new(stream));
            }
        }
    }
}

impl Listener for LinkListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let stream = self.stream(timeout)?;
        Ok(match self.carries {
            Carries::Frames => Box::new(FramedConnection::new(Socket(stream))),
            Carries::Bytes => Box::new(RawStreamConnection::new(Socket(stream))),
        })
    }

    fn closer(&self) -> Closer {
        let rings = Arc::clone(&self.stop.0);
        Closer::new(move || {
            let _ = (&*rings).write(&[1]);
        })
    }
}

/// The memory a program of the guest shares over `stream`, before anything else is read of it: a file
/// that has it from its start on.
pub fn take_memory(stream: &mut UnixStream) -> io::Result<OwnedFd> {
    dsx_kernel::links::lent::receive_pieces(stream)?
        .map(dsx_kernel::links::lent::Pieces::into_file)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no memory came with it"))
}

/// Connects a program of the user to the place, which must be one of the user's own.
pub fn connect(place: &str) -> io::Result<Box<dyn Connection>> {
    let stream = of_this_user(socket_path::connect(place)?)?;
    Ok(Box::new(FramedConnection::new(Socket(stream))))
}

/// [`connect`], for a connection that brings open files, to a program that is `keeper`'s.
pub fn connect_passing(place: &str, keeper: Keeper) -> io::Result<Passing> {
    let stream = UnixStream::from(open_own(place, keeper)?);
    // It is opened as the guest's connections are, which nothing waits in.
    stream.set_nonblocking(false)?;
    Ok(Passing::new(stream))
}
