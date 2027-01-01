//! The host as a program of the guest reaches it: `/dev/host-cuda`, which gives connections to
//! the host's service (`asm/hosted_link.h` of the guest's kernel says how).

use crate::{Connection, Host, BLOCK};
use dsl_cuda_calls::ring::Bell;
use dsl_cuda_calls::{hash, Ask, Hello, Library, LineKind, Said, ARGUMENTS, HANDLE, TAKEN};
use std::cell::UnsafeCell;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::net::UnixStream;

const DEVICE: &str = "/dev/host-cuda";

/// `HOSTED_LINK_CONNECT`, `_IO('H', 0xd0)`.
const CONNECT: libc::Ioctl = 0x48d0;
/// `HOSTED_LINK_LEND`, `_IOW('H', 0xd1, struct hosted_link_loan)`.
const LEND: libc::Ioctl = 0x4028_48d1;
/// `HOSTED_LINK_LEND_READ`.
const READ_ONLY: u64 = 1;

/// `struct hosted_link_loan`.
#[repr(C)]
struct Loan {
    address: u64,
    length: u64,
    key: [u64; 2],
    flags: u64,
}

/// `HOSTED_LINK_LEND_FILE`, `_IOWR('H', 0xd3, struct hosted_link_file)`.
const LEND_FILE: u32 = 0xc030_48d3;

/// `struct hosted_link_file`.
#[repr(C)]
struct FileLoan {
    address: u64,
    length: u64,
    key: [u64; 2],
    least: u64,
    lent: u64,
}

pub struct Device;

struct Socket(UnixStream);

/// What a process that is copied from this one has to let go of: the connections, which would
/// stay open for the host after this process ended, and the libraries' state.
struct Copies {
    lock: UnsafeCell<libc::pthread_mutex_t>,
    held: UnsafeCell<Held>,
}

struct Held {
    asked: bool,
    sockets: Vec<libc::c_int>,
    gone: Vec<extern "C" fn()>,
}

// SAFETY: `held` is only used under the lock.
unsafe impl Sync for Copies {}

static COPIES: Copies = Copies {
    lock: UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER),
    held: UnsafeCell::new(Held {
        asked: false,
        sockets: Vec::new(),
        gone: Vec::new(),
    }),
};

impl Copies {
    fn locked<T>(&self, then: impl FnOnce(&mut Held) -> T) -> T {
        // SAFETY: a lock that is always there, and what it guards.
        unsafe {
            libc::pthread_mutex_lock(self.lock.get());
            let done = then(&mut *self.held.get());
            libc::pthread_mutex_unlock(self.lock.get());
            done
        }
    }
}

extern "C" fn before() {
    // SAFETY: a lock that is always there. `after` or `in_copy` gives it back.
    unsafe { libc::pthread_mutex_lock(COPIES.lock.get()) };
}

extern "C" fn after() {
    // SAFETY: `before` took it on this thread.
    unsafe { libc::pthread_mutex_unlock(COPIES.lock.get()) };
}

extern "C" fn in_copy() {
    // SAFETY: `before` took the lock. The files are this process's copies of the connections,
    // which nothing here uses any more once the libraries know that they were copied. They are
    // replaced and not closed: the libraries still have their numbers, and close them later.
    unsafe {
        let held = &mut *COPIES.held.get();
        for gone in &held.gone {
            gone();
        }
        let nothing = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        for &socket in &held.sockets {
            if nothing < 0 {
                libc::close(socket);
            } else {
                libc::dup3(nothing, socket, libc::O_CLOEXEC);
            }
        }
        if nothing >= 0 {
            libc::close(nothing);
        }
    }
    after();
}

impl Drop for Socket {
    fn drop(&mut self) {
        let this = self.0.as_raw_fd();
        // Before the number can be another file's.
        COPIES.locked(|copies| copies.sockets.retain(|&socket| socket != this));
    }
}

/// Sends all of it. A host that is gone is an error, and no signal, which would end a program that
/// never heard of this connection.
fn send(socket: &UnixStream, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: the bytes are there for the call.
        let sent = unsafe {
            libc::send(
                socket.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        match usize::try_from(sent) {
            Ok(sent) => bytes = &bytes[sent..],
            Err(_) => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

impl Bell for Socket {
    fn ring(&self) -> io::Result<()> {
        send(&self.0, &[1])
    }

    fn wait(&self) -> io::Result<()> {
        (&self.0).read_exact(&mut [0])
    }
}

impl Connection for Socket {
    fn lend(&self, address: u64, length: u64, key: [u64; 2], read_only: bool) -> io::Result<()> {
        let loan = Loan {
            address,
            length,
            key,
            flags: if read_only { READ_ONLY } else { 0 },
        };
        // SAFETY: the kernel reads the loan, and refuses memory this process does not have.
        if unsafe { libc::ioctl(self.0.as_raw_fd(), LEND, &loan) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn lend_file(
        &self,
        address: u64,
        length: u64,
        least: u64,
        key: [u64; 2],
    ) -> io::Result<(u64, bool)> {
        let mut loan = FileLoan {
            address,
            length,
            key,
            least,
            lent: 0,
        };
        // SAFETY: the kernel reads and writes the loan, and refuses memory this process does not have.
        if unsafe { libc::ioctl(self.0.as_raw_fd(), LEND_FILE as libc::Ioctl, &mut loan) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((loan.length, loan.lent != 0))
    }

    fn asked(&self) -> io::Result<Ask> {
        let mut bytes = [0; Ask::LEN];
        (&self.0).read_exact(&mut bytes)?;
        Ok(Ask::from_bytes(&bytes))
    }

    fn answer(&self, answer: u64) -> io::Result<()> {
        send(&self.0, &answer.to_le_bytes())
    }
}

/// A connection to the host, on which nothing was said yet.
fn connection() -> io::Result<UnixStream> {
    let device = File::options().read(true).write(true).open(DEVICE)?;
    // SAFETY: a request without an argument.
    let socket = unsafe { libc::ioctl(device.as_raw_fd(), CONNECT) };
    if socket < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the new file is nobody else's.
    Ok(unsafe { UnixStream::from_raw_fd(socket) })
}

/// Says `hello` and what goes with it, and hears whether the host takes the connection.
fn greet(mut socket: &UnixStream, hello: &[u8], more: &[u8]) -> io::Result<()> {
    send(socket, hello)?;
    send(socket, more)?;
    let mut answer = [0];
    socket.read_exact(&mut answer)?;
    if answer[0] != TAKEN {
        return Err(io::ErrorKind::ConnectionRefused.into());
    }
    Ok(())
}

/// Has the host's `nvidia-smi` answer `arguments`, gives `write` what it says, with whether it is of its
/// errors, and returns what it ended with.
pub fn manager(
    arguments: &[&[u8]],
    mut write: impl FnMut(bool, &[u8]) -> io::Result<()>,
) -> io::Result<i32> {
    let mut asked = Vec::new();
    for argument in arguments {
        asked.extend_from_slice(argument);
        asked.push(0);
    }
    if asked.len() > ARGUMENTS {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let hello = Hello {
        library: Library::Nvml,
        line: LineKind::Manager,
        hash: hash(Library::Nvml).map_err(io::Error::other)?,
        key: [0; 2],
    };
    let mut socket = connection()?;
    greet(&socket, &hello.to_bytes(asked.len() as u64), &asked)?;
    let mut bytes = Vec::new();
    loop {
        let mut head = [0; Said::HEAD];
        let ended = |why: io::Error| match why.kind() {
            io::ErrorKind::UnexpectedEof => io::Error::other("it could not be started"),
            _ => why,
        };
        socket.read_exact(&mut head).map_err(ended)?;
        let (kind, len) = Said::from_head(head);
        bytes.resize(len, 0);
        socket.read_exact(&mut bytes)?;
        match kind {
            Said::OUTPUT => write(false, &bytes)?,
            Said::ERRORS => write(true, &bytes)?,
            _ => {
                let code = bytes.as_slice().try_into();
                return Ok(i32::from_le_bytes(code.map_err(io::Error::other)?));
            }
        }
    }
}

impl Host for Device {
    fn connect(
        &self,
        hello: &[u8; Hello::LEN],
        environment: &[u8],
    ) -> io::Result<Box<dyn Connection>> {
        let socket = Socket(connection()?);
        COPIES.locked(|copies| copies.sockets.push(socket.0.as_raw_fd()));
        greet(&socket.0, hello, environment)?;
        Ok(Box::new(socket))
    }

    /// A process that is copied from this one has the file as well, as it has every other.
    fn hand_over(&self, hello: &[u8; Hello::LEN], name: &[u8; HANDLE]) -> io::Result<i32> {
        let socket = connection()?;
        greet(&socket, hello, name)?;
        // They came with the answer, in one piece.
        if self.handed(socket.as_raw_fd())? != *name {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(socket.into_raw_fd())
    }

    fn handed(&self, file: i32) -> io::Result<[u8; HANDLE]> {
        let mut name = [0; HANDLE];
        // SAFETY: room for as many bytes. Any other file is refused, or has something else in it
        // that the host then does not know. It is left as it was and not waited for.
        let read = unsafe {
            libc::recv(
                file,
                name.as_mut_ptr().cast(),
                name.len(),
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        match usize::try_from(read) {
            Ok(HANDLE) => Ok(name),
            Ok(_) => Err(io::ErrorKind::InvalidData.into()),
            Err(_) => Err(io::Error::last_os_error()),
        }
    }

    fn map(&self, near: u64, len: usize) -> io::Result<*mut u8> {
        // More than asked for, so that a block's beginning is among it; the rest goes back.
        let whole = len.next_multiple_of(BLOCK) + BLOCK;
        let fixed = |at: u64, len: usize, flags: libc::c_int| {
            // SAFETY: new memory; MAP_FIXED_NOREPLACE leaves what is there alone.
            let made = unsafe {
                libc::mmap(
                    at as *mut _,
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | flags,
                    -1,
                    0,
                )
            };
            if made == libc::MAP_FAILED {
                Err(io::Error::last_os_error())
            } else {
                Ok(made.cast::<u8>())
            }
        };
        if near != 0 {
            if let Ok(at) = fixed(near, whole - BLOCK, libc::MAP_FIXED_NOREPLACE) {
                return Ok(at);
            }
        }
        let at = fixed(0, whole, 0)?;
        let before = at.align_offset(BLOCK);
        // SAFETY: parts of what was just mapped that nobody gets.
        unsafe {
            if before > 0 {
                libc::munmap(at.cast(), before);
            }
            libc::munmap(at.add(before + whole - BLOCK).cast(), BLOCK - before);
            Ok(at.add(before))
        }
    }

    unsafe fn unmap(&self, at: *mut u8, len: usize) {
        // SAFETY: the caller's contract.
        unsafe { libc::munmap(at.cast(), len.next_multiple_of(BLOCK)) };
    }

    fn keep(&self, at: u64, len: usize) -> bool {
        // SAFETY: addresses alone, where nothing is.
        let made = unsafe {
            libc::mmap(
                at as *mut _,
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE
                    | libc::MAP_ANONYMOUS
                    | libc::MAP_NORESERVE
                    | libc::MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        made != libc::MAP_FAILED
    }

    fn release(&self, at: u64, len: usize) {
        // SAFETY: what `keep` made, which nobody can have used.
        unsafe { libc::munmap(at as *mut _, len) };
    }

    fn chance(&self) -> io::Result<[u64; 2]> {
        let mut words = [0u64; 2];
        // SAFETY: room for the bytes asked for, which are few enough to come at once.
        let got = unsafe { libc::getrandom(words.as_mut_ptr().cast(), 16, 0) };
        if got != 16 {
            return Err(io::Error::last_os_error());
        }
        Ok(words)
    }

    fn copied(&self, gone: extern "C" fn()) {
        COPIES.locked(|copies| {
            if !copies.asked {
                copies.asked = true;
                // SAFETY: functions that take the lock around the copy, so that the new process
                // has it free, and that close files and store words.
                unsafe { libc::pthread_atfork(Some(before), Some(after), Some(in_copy)) };
            }
            if !copies
                .gone
                .iter()
                .any(|&had| std::ptr::fn_addr_eq(had, gone))
            {
                copies.gone.push(gone);
            }
        });
    }

    fn say(&self, line: &str) {
        eprintln!("DSL: {line}");
    }

    fn print(&self, errors: bool, mut text: &[u8]) {
        extern "C" {
            /// What the program's own C library holds back of its output goes first.
            fn fflush(stream: *mut libc::FILE) -> libc::c_int;
        }
        let file = if errors { 2 } else { 1 };
        // SAFETY: null is every stream, and the bytes are there for the call.
        unsafe {
            fflush(std::ptr::null_mut());
            while !text.is_empty() {
                let written = libc::write(file, text.as_ptr().cast(), text.len());
                match usize::try_from(written) {
                    Ok(written) if written > 0 => text = &text[written..],
                    _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                    // There is nobody to hear it.
                    _ => return,
                }
            }
        }
    }
}
