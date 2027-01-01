//! A connection over a Unix socket that carries open files beside bytes: the kernel puts a file
//! that one process sends into the other. Each message is a frame of the transport
//! ([`dsx_transport::stream`]), so the other end of one without a file may read frames alone.

use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use dsx_transport::stream::shut_down_both_ways;
use dsx_transport::Closer;

use super::LONGEST;

/// One end of such a connection.
pub struct Passing {
    stream: UnixStream,
}

/// Room for one descriptor beside the bytes, aligned as the host's structure is.
type Beside = [u64; 4];

/// How many bytes of it one descriptor takes, so that no second one is taken.
fn one() -> usize {
    // SAFETY: a plain sum.
    unsafe { libc::CMSG_LEN(size_of::<libc::c_int>() as u32) as usize }
}

impl Passing {
    pub fn new(stream: UnixStream) -> Passing {
        Passing { stream }
    }

    /// What ends the connection from another thread, whatever waits on it.
    pub fn closer(&self) -> Result<Closer> {
        let stream = self.stream.try_clone()?;
        Ok(Closer::new(move || {
            shut_down_both_ways(|how| stream.shutdown(how));
        }))
    }

    /// Sends `bytes`, and `file` with them.
    pub fn send(&mut self, bytes: &[u8], file: Option<&File>) -> Result<()> {
        let mut frame = (bytes.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(bytes);
        let Some(file) = file else {
            return self.stream.write_all(&frame);
        };
        let mut part = libc::iovec {
            iov_base: frame.as_mut_ptr().cast(),
            iov_len: frame.len(),
        };
        let mut beside: Beside = [0; 4];
        // SAFETY: plain data, for which zero is the start.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = beside.as_mut_ptr().cast();
        message.msg_controllen = one() as _;
        // SAFETY: the room holds a header and one descriptor, which are written in it.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = one() as _;
            libc::CMSG_DATA(header)
                .cast::<libc::c_int>()
                .write_unaligned(file.as_raw_fd());
        }
        let sent = loop {
            // SAFETY: a message of this frame's, which the call only reads.
            let sent = unsafe { libc::sendmsg(self.stream.as_raw_fd(), &message, 0) };
            match usize::try_from(sent) {
                Ok(sent) => break sent,
                Err(_) => {
                    let why = Error::last_os_error();
                    if why.kind() != ErrorKind::Interrupted {
                        return Err(why);
                    }
                }
            }
        };
        // The file went with the first of the bytes.
        self.stream.write_all(&frame[sent..])
    }

    /// What the other end sent next, and the file with it. `None` once it has gone.
    pub fn receive(&mut self) -> Result<Option<(Vec<u8>, Option<File>)>> {
        let mut length = [0u8; 4];
        let (read, file) = message(&self.stream, &mut length)?;
        if read == 0 {
            return Ok(None);
        }
        self.stream.read_exact(&mut length[read..])?;
        let length = u32::from_le_bytes(length) as usize;
        if length > LONGEST {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; length];
        self.stream.read_exact(&mut bytes)?;
        Ok(Some((bytes, file)))
    }
}

/// The open file that a program of the host's sends over `stream` with some byte, or nothing when it ends
/// without one.
pub fn file_from(stream: &UnixStream) -> Result<Option<File>> {
    message(stream, &mut [0]).map(|(_, file)| file)
}

/// What comes next over `stream`: how many bytes of `into`, 0 at its end, and the file with the first of them.
fn message(stream: &UnixStream, into: &mut [u8]) -> Result<(usize, Option<File>)> {
    let mut part = libc::iovec {
        iov_base: into.as_mut_ptr().cast(),
        iov_len: into.len(),
    };
    let mut beside: Beside = [0; 4];
    // SAFETY: plain data, for which zero is the start.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut part;
    message.msg_iovlen = 1;
    message.msg_control = beside.as_mut_ptr().cast();
    message.msg_controllen = one() as _;
    // A program this process starts is given no file of these.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let how = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let how = 0;
    let read = loop {
        // SAFETY: the message's room is this frame's, of the sizes it says.
        let read = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut message, how) };
        match usize::try_from(read) {
            Ok(0) => return Ok((0, None)),
            Ok(read) => break read,
            Err(_) => {
                let why = Error::last_os_error();
                if why.kind() != ErrorKind::Interrupted {
                    return Err(why);
                }
            }
        }
    };
    // SAFETY: the host filled the message; a header it gives is whole.
    let file = unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        let came = !header.is_null()
            && (*header).cmsg_level == libc::SOL_SOCKET
            && (*header).cmsg_type == libc::SCM_RIGHTS
            && (*header).cmsg_len as usize >= one();
        came.then(|| {
            let number = libc::CMSG_DATA(header)
                .cast::<libc::c_int>()
                .read_unaligned();
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            libc::fcntl(number, libc::F_SETFD, libc::FD_CLOEXEC);
            File::from(OwnedFd::from_raw_fd(number))
        })
    };
    if message.msg_flags & libc::MSG_CTRUNC != 0 {
        // A second file, or one this process has no room for: it is lost, and with it what the
        // bytes are about.
        return Err(Error::other("a file was lost on the way"));
    }
    Ok((read, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr21_an_open_file_goes_with_the_bytes_and_none_is_left_over() {
        let (one, other) = UnixStream::pair().unwrap();
        let (mut one, mut other) = (Passing::new(one), Passing::new(other));
        let path = std::env::temp_dir().join(format!("dsx-passing-{}", std::process::id()));
        std::fs::write(&path, b"the host's").unwrap();
        let file = File::open(&path).unwrap();
        one.send(b"first", Some(&file)).unwrap();
        one.send(b"second", None).unwrap();
        drop(one);
        let (bytes, came) = other.receive().unwrap().unwrap();
        assert_eq!(bytes, b"first");
        let mut text = String::new();
        came.unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "the host's");
        let (bytes, came) = other.receive().unwrap().unwrap();
        assert_eq!((bytes.as_slice(), came.is_none()), (&b"second"[..], true));
        assert!(other.receive().unwrap().is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn x_fr21_a_message_with_more_files_than_one_is_refused() {
        let (one, other) = UnixStream::pair().unwrap();
        let frame = [1u8, 0, 0, 0, 7];
        let files = [one.as_raw_fd(); 2];
        let mut part = libc::iovec {
            iov_base: frame.as_ptr().cast_mut().cast(),
            iov_len: frame.len(),
        };
        let mut beside: Beside = [0; 4];
        // SAFETY: plain data, for which zero is the start; the room holds a header and two
        // descriptors, which are written in it, and the call only reads them.
        let sent = unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &mut part;
            message.msg_iovlen = 1;
            message.msg_control = beside.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(size_of_val(&files) as u32) as _;
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of_val(&files) as u32) as _;
            (libc::CMSG_DATA(header).cast::<[libc::c_int; 2]>()).write_unaligned(files);
            libc::sendmsg(one.as_raw_fd(), &message, 0)
        };
        assert_eq!(sent, frame.len() as isize);
        assert!(Passing::new(other).receive().is_err());
    }
}
