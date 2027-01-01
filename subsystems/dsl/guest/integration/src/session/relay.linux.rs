//! The program of a user's login that carries the connections of a shell's programs to the services of the
//! user's own systemd: bytes, and the open files that go with them.

use std::io::{self, ErrorKind, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use super::runtime;

/// How much is carried at once.
const PART: usize = 16 * 1024;
/// Room for a header and as many files as the kernel sends in one message, aligned as the header is.
type Beside = [u64; 130];

/// The sockets that systemd passed to this program.
pub fn passed() -> Result<Vec<UnixListener>, String> {
    let count = std::env::var("LISTEN_FDS").ok();
    let count: i32 = (count.and_then(|count| count.parse().ok()))
        .filter(|count| *count > 0)
        .ok_or("systemd gave no socket to serve")?;
    // The first descriptor systemd passes is 3.
    let all = (3..3 + count).map(|fd| {
        // SAFETY: a plain call on a descriptor that is open, and one that nothing else in this program has.
        let listener = unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            UnixListener::from_raw_fd(fd)
        };
        listener.set_nonblocking(true).map(|()| listener)
    });
    all.collect::<io::Result<_>>()
        .map_err(|error| error.to_string())
}

/// Serves whoever connects to one of `listeners`, each on a thread of its own, and ends this program with the
/// last one: systemd starts it again for the next.
pub fn until_the_last(
    listeners: &[UnixListener],
    serve: impl Fn(UnixStream, usize) + Send + Sync + 'static,
) -> ! {
    let serve = Arc::new(serve);
    let clients = Arc::new(Mutex::new(0usize));
    loop {
        let mut wanted: Vec<libc::pollfd> = (listeners.iter())
            .map(|listener| libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: a list of this length, which lives through the call.
        unsafe { libc::poll(wanted.as_mut_ptr(), wanted.len() as libc::nfds_t, -1) };
        for (at, listener) in listeners.iter().enumerate() {
            // One is taken and counted in one step, so the last one's end never ends this program with a
            // new one in hand; one that waits stays with systemd.
            let mut count = clients.lock().unwrap_or_else(PoisonError::into_inner);
            let Ok((socket, _)) = listener.accept() else {
                continue;
            };
            *count += 1;
            drop(count);
            let (serve, clients) = (Arc::clone(&serve), Arc::clone(&clients));
            std::thread::spawn(move || {
                if socket.set_nonblocking(false).is_ok() {
                    serve(socket, at);
                }
                let mut count = clients.lock().unwrap_or_else(PoisonError::into_inner);
                *count -= 1;
                if *count == 0 {
                    std::process::exit(0);
                }
            });
        }
    }
}

/// Carries every connection to the socket of the same name in the user's folder for what runs. The login that
/// this program runs in started the user's own systemd, which listens there by now.
pub fn main() -> Result<(), String> {
    // SAFETY: takes nothing and cannot fail.
    let runtime = PathBuf::from(runtime(unsafe { libc::getuid() }));
    let listeners = passed()?;
    let places: Vec<PathBuf> = (listeners.iter())
        .map(|listener| {
            let place = listener.local_addr().ok()?;
            Some(runtime.join(place.as_pathname()?.file_name()?))
        })
        .collect::<Option<_>>()
        .ok_or("systemd gave a socket without a name")?;
    until_the_last(&listeners, move |program, at| match service(&places[at]) {
        Ok(service) => carry(&program, &service),
        Err(why) => eprintln!(
            "dsl-integration: {} is not reached: {why}",
            places[at].display()
        ),
    })
}

/// A connection to the service at `place`. While nobody listens there the name leads back to this program.
fn service(place: &Path) -> io::Result<UnixStream> {
    if !(std::fs::symlink_metadata(place)?.file_type()).is_socket() {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "the user's systemd does not listen there",
        ));
    }
    UnixStream::connect(place)
}

/// Carries all that each of the two says to the other, until both have ended.
fn carry(one: &UnixStream, other: &UnixStream) {
    std::thread::scope(|scope| {
        scope.spawn(|| one_way(other, one));
        one_way(one, other);
    });
}

fn one_way(from: &UnixStream, to: &UnixStream) {
    let mut part = vec![0u8; PART];
    let done = loop {
        match pass(from, to, &mut part) {
            Ok(true) => {}
            // It is gone, and hears no answer either.
            Ok(false) if has_left(from) => break Err(ErrorKind::BrokenPipe.into()),
            Ok(false) => break to.shutdown(Shutdown::Write),
            Err(why) => break Err(why),
        }
    };
    if done.is_err() {
        // One of them is gone, and the other is to hear of it.
        for end in [from, to] {
            let _ = end.shutdown(Shutdown::Both);
        }
    }
}

/// Whether the other end of `socket` is closed both ways.
fn has_left(socket: &UnixStream) -> bool {
    let mut asked = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: one entry, as the count says; it returns at once.
    unsafe { libc::poll(&mut asked, 1, 0) > 0 && asked.revents & libc::POLLHUP != 0 }
}

/// Carries what is there next. False once `from` says nothing more.
fn pass(from: &UnixStream, mut to: &UnixStream, part: &mut [u8]) -> io::Result<bool> {
    let (read, files) = receive(from, part)?;
    if read == 0 {
        return Ok(false);
    }
    let mut sent = 0;
    if !files.is_empty() {
        // The files go with the first of the bytes that they came with.
        sent = send(to, &part[..read], &files)?;
    }
    to.write_all(&part[sent..read])?;
    Ok(true)
}

/// Repeats a call that a signal interrupted.
fn again(mut call: impl FnMut() -> isize) -> io::Result<usize> {
    loop {
        match usize::try_from(call()) {
            Ok(count) => return Ok(count),
            Err(_) => {
                let why = io::Error::last_os_error();
                if why.kind() != ErrorKind::Interrupted {
                    return Err(why);
                }
            }
        }
    }
}

fn receive(from: &UnixStream, part: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut room = libc::iovec {
        iov_base: part.as_mut_ptr().cast(),
        iov_len: part.len(),
    };
    let mut beside: Beside = [0; 130];
    // SAFETY: plain data, for which zero is the start.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut room;
    message.msg_iovlen = 1;
    message.msg_control = beside.as_mut_ptr().cast();
    message.msg_controllen = size_of::<Beside>() as _;
    // SAFETY: the message's room is this frame's and the caller's, of the sizes it says.
    let read =
        again(|| unsafe { libc::recvmsg(from.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) })?;
    let mut files = Vec::new();
    // SAFETY: the kernel filled the message; a header it gives is whole, and the descriptors in it are this
    // program's alone.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<libc::c_int>();
                let bytes = (*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for at in 0..bytes / size_of::<libc::c_int>() {
                    files.push(OwnedFd::from_raw_fd(data.add(at).read_unaligned()));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if message.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::other("a file was lost on the way"));
    }
    Ok((read, files))
}

fn send(to: &UnixStream, bytes: &[u8], files: &[OwnedFd]) -> io::Result<usize> {
    let numbers: Vec<libc::c_int> = files.iter().map(AsRawFd::as_raw_fd).collect();
    let mut data = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    let mut beside: Beside = [0; 130];
    let length = size_of_val(numbers.as_slice()) as u32;
    // SAFETY: plain sums.
    let (room, whole) = unsafe { (libc::CMSG_SPACE(length), libc::CMSG_LEN(length)) };
    if room as usize > size_of::<Beside>() {
        return Err(io::Error::other("too many files at once"));
    }
    // SAFETY: plain data, for which zero is the start.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut data;
    message.msg_iovlen = 1;
    message.msg_control = beside.as_mut_ptr().cast();
    message.msg_controllen = room as _;
    // SAFETY: the room holds a header and that many descriptors, which are written in it.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = whole as _;
        let place = libc::CMSG_DATA(header).cast::<libc::c_int>();
        for (at, number) in numbers.iter().enumerate() {
            place.add(at).write_unaligned(*number);
        }
    }
    // SAFETY: a message of this frame's and the caller's, which the call only reads.
    again(|| unsafe { libc::sendmsg(to.as_raw_fd(), &message, libc::MSG_NOSIGNAL) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Read;

    #[test]
    fn l_fr6_bytes_and_open_files_reach_the_users_service_and_its_answer_the_program() {
        let (mut program, taken) = UnixStream::pair().unwrap();
        let (reached, mut service) = UnixStream::pair().unwrap();
        let carries = std::thread::spawn(move || carry(&taken, &reached));

        let path = std::env::temp_dir().join(format!("dsl-relay-{}", std::process::id()));
        std::fs::write(&path, "the program's").unwrap();
        let files: Vec<OwnedFd> = (0..3).map(|_| File::open(&path).unwrap().into()).collect();
        assert_eq!(send(&program, b"with files", &files).unwrap(), 10);
        let mut part = [0; 64];
        let (read, came) = receive(&service, &mut part).unwrap();
        assert_eq!((&part[..read], came.len()), (&b"with files"[..], 3));
        let mut text = String::new();
        let first = came.into_iter().next().unwrap();
        File::from(first).read_to_string(&mut text).unwrap();
        assert_eq!(text, "the program's");
        std::fs::remove_file(path).unwrap();

        // The program has said all, and still hears more than is carried at once.
        program.shutdown(Shutdown::Write).unwrap();
        assert_eq!(service.read(&mut part).unwrap(), 0);
        let answer: Vec<u8> = (0..5 * PART).map(|at| (at ^ (at >> 8)) as u8).collect();
        let sent = answer.clone();
        let answers = std::thread::spawn(move || service.write_all(&sent));
        let mut heard = Vec::new();
        program.read_to_end(&mut heard).unwrap();
        answers.join().unwrap().unwrap();
        assert!(heard == answer);
        // Then nothing of the connection is left.
        carries.join().unwrap();
    }

    #[test]
    fn l_fr6_a_program_that_is_gone_ends_its_connection_to_the_service() {
        let (program, taken) = UnixStream::pair().unwrap();
        let (reached, mut service) = UnixStream::pair().unwrap();
        let carries = std::thread::spawn(move || carry(&taken, &reached));
        drop(program);
        assert_eq!(service.read(&mut [0; 8]).unwrap(), 0);
        // It goes whether or not the service lets go of it.
        carries.join().unwrap();
    }

    #[test]
    fn l_fr6_a_name_that_leads_back_is_not_followed() {
        let folder = std::env::temp_dir().join(format!("dsl-relay-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir(&folder).unwrap();
        let own = UnixListener::bind(folder.join("own")).unwrap();
        std::os::unix::fs::symlink(folder.join("own"), folder.join("bus")).unwrap();
        assert!(service(&folder.join("bus")).is_err());
        assert!(service(&folder.join("own")).is_ok());
        drop(own);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
