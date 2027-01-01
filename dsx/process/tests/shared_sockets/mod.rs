//! The sockets that a guest's host process makes for the kernel's process on macOS. The host keeps
//! whether a socket's calls wait, and how long its close does, in the socket itself, so whoever
//! else has it decides that for the kernel's process too, at any moment. So the kernel's process
//! uses one only when nobody else has it, and lets go of the others without waiting. It takes no
//! descriptor that it did not ask for either. The same holds for the sockets of the ways to proxies,
//! which come from who asks the host for the process ([`dsx_process::answers`]).
//!
//! The guest process here is this test's own program, started again, which hands sockets over as
//! [`Manner`] says: no compartment is needed, so it runs on a Mac without a hypervisor too.

use dsx_kernel::links::{Links, PipeEnd, BROKEN, BYTES, ENDED, SPACE};
use dsx_kernel::networks::own_addresses;
use dsx_kernel::spaces::{SocketKind, Spaces, Waited};
use dsx_memory::{Pool, PAGE};
use dsx_process::answers::Answers;
use dsx_process::contain::Container;
use dsx_process::guests::{Guests, Handing, Process};
use dsx_process::kernel::{Asked, Guest, BELL, CHANNEL, FILES_SOCKET, HAND_SOCKET};
use dsx_syscall::channel::Socket;
use dsx_syscall::{Channel, Reply, Request};
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the program that answers is started with.
const ANSWERS: &str = "--answers";
/// Set for the guest process: what it does.
const MANNER: &str = "DSX_TEST_MANNER";
/// Set for the guest process that connects: where to.
const TO: &str = "DSX_TEST_TO";
/// Set for the run of this test in a container.
const INSIDE: &str = "DSX_TEST_IN_SANDBOX";

/// How long a close waits that the guest process had wait.
const LINGER: Duration = Duration::from_secs(60);
/// Far less, and far more than a close that does not wait takes.
const SOON: Duration = Duration::from_secs(20);

/// `SO_LINGER` in seconds (`<sys/socket.h>`): macOS counts the other in hundredths.
const SO_LINGER_SEC: libc::c_int = 0x1080;

const TCP: Socket = Socket {
    ipv6: false,
    datagrams: false,
    echoes: false,
};

/// How the guest process hands a socket over.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Manner {
    /// As it is written to: it closes its own when the kernel's process says so.
    Honest,
    /// It has the socket's calls and its close wait before that.
    Lingers,
    /// It does not close its own.
    Keeps,
    /// It closes its own, and has another in a message to itself.
    Hides,
    /// It sends two for one.
    Two,
    /// It leaves connected sockets, whose close waits, on both lines to the kernel's process.
    Leaves,
    /// It sends one behind another thread's place.
    Misplaces,
    /// It takes the request for one and says nothing.
    Mute,
    /// It hands it over, and says nothing when it is to close its own.
    MuteLater,
}

/// What the program that answers for a guest process does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answering {
    /// It sends descriptors with what it says over the pipes it answers names and a proxy's
    /// requests over.
    Litters,
    /// As it is written to: it is the program itself.
    Finds,
    /// It says that it let go of the socket of a way, and has it still.
    KeepsWay,
    /// It says nothing when it is to let go of the first one's.
    MuteWay,
    /// It hands the first one's over once nobody wants it any more.
    LateWay,
}

const MANNERS: [Manner; 9] = [
    Manner::Honest,
    Manner::Lingers,
    Manner::Keeps,
    Manner::Hides,
    Manner::Two,
    Manner::Leaves,
    Manner::Misplaces,
    Manner::Mute,
    Manner::MuteLater,
];

const ANSWERINGS: [Answering; 5] = [
    Answering::Litters,
    Answering::Finds,
    Answering::KeepsWay,
    Answering::MuteWay,
    Answering::LateWay,
];

/// The place that the guest process's one thread says it is at.
const PLACE: u32 = 0;

/// Sends `fds` over the Unix socket `socket`, behind the thread's place.
fn send(socket: RawFd, fds: &[RawFd]) {
    send_with(socket, &PLACE.to_ne_bytes(), fds).unwrap();
}

/// As [`send`], behind `bytes`, or the host's refusal.
fn send_with(socket: RawFd, bytes: &[u8], fds: &[RawFd]) -> std::io::Result<()> {
    let mut part = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    let mut control = [0u64; 8];
    let length = size_of_val(fds) as u32;
    // SAFETY: a zeroed message is valid; what is set below points at this frame's own room, which
    // holds a header with a few descriptors.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = libc::CMSG_SPACE(length);
        assert!(message.msg_controllen as usize <= size_of_val(&control));
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(length);
        for (index, &fd) in fds.iter().enumerate() {
            let place = libc::CMSG_DATA(header).cast::<RawFd>().add(index);
            place.write_unaligned(fd);
        }
        match libc::sendmsg(socket, &message, 0) {
            sent if sent == bytes.len() as isize => Ok(()),
            _ => Err(Error::last_os_error()),
        }
    }
}

/// The next question over the line, which is this program's input: its kind, the number of a request to
/// a proxy, and the pipe that it is answered over, to read from and to write to. `None` at the end.
fn question() -> Option<(u8, u32, [File; 2])> {
    let mut bytes = [0u8; 5];
    let mut part = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut control = [0u64; 8];
    // SAFETY: as in `send_with`; the descriptors that came are nobody else's.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = size_of_val(&control) as libc::socklen_t;
        match libc::recvmsg(libc::STDIN_FILENO, &mut message, 0) {
            0 => return None,
            came => assert_eq!(came, 5, "{}", Error::last_os_error()),
        }
        let header = libc::CMSG_FIRSTHDR(&message);
        assert!(!header.is_null(), "no pipe came");
        assert_eq!((*header).cmsg_len, libc::CMSG_LEN(8));
        let pipe = [0, 1].map(|at| {
            let fd = libc::CMSG_DATA(header).cast::<RawFd>().add(at);
            File::from_raw_fd(fd.read_unaligned())
        });
        let [kind, number @ ..] = bytes;
        Some((kind, u32::from_ne_bytes(number), pipe))
    }
}

/// What who answers says over the pipe of names: a message, behind its length.
const ANSWER: &[u8] = b"\0\x06answer";
/// What it says over the pipe of a proxy's request: no socket, and what the program is told.
const TOLD: &[u8] = b"no way";

/// Says `bytes` over `pipe`, a byte at a time, each with descriptors where the host takes them, and
/// waits until the kernel's process closed its side.
fn litters([mut reads, mut writes]: [File; 2], bytes: &[u8]) {
    for &byte in bytes {
        if send_with(writes.as_raw_fd(), &[byte], &[0, 1, 2]).is_err() {
            writes.write_all(&[byte]).unwrap();
        }
    }
    reads.read_to_end(&mut Vec::new()).unwrap();
}

/// The kind of a question that asks for the way of a request to a proxy.
const PROXY: u8 = 2;

/// The program that answers for a guest process, and does not do as it is written to.
fn answers(manner: Answering) {
    // It ends though the test did not end it.
    // SAFETY: a plain call.
    unsafe { libc::alarm(120) };
    let mut honest = false;
    while let Some((kind, number, pipe)) = question() {
        if manner == Answering::Litters {
            let length = (TOLD.len() as u32).to_le_bytes();
            match kind {
                PROXY => litters(pipe, &[&[0; 8], &length[..], TOLD].concat()),
                _ => litters(pipe, ANSWER),
            }
            continue;
        }
        let how = (!std::mem::replace(&mut honest, true)).then_some(manner);
        std::thread::spawn(move || finds_badly(how, number, pipe));
    }
}

/// Finds the way of request `number` to [`TO`], and does as `manner` says, or as the program does with
/// a way that it found.
fn finds_badly(manner: Option<Answering>, number: u32, [mut reads, mut writes]: [File; 2]) {
    if manner == Some(Answering::LateWay) {
        // The end: nobody waits for the way any more.
        reads.read_to_end(&mut Vec::new()).unwrap();
    } else {
        let mut length = [0; 4];
        reads.read_exact(&mut length).unwrap();
        let mut head = vec![0; u32::from_le_bytes(length) as usize];
        reads.read_exact(&mut head).unwrap();
    }
    let to: SocketAddr = std::env::var(TO).unwrap().parse().unwrap();
    let stream = TcpStream::connect(to).unwrap();
    let behind = number.to_ne_bytes();
    send_with(libc::STDIN_FILENO, &behind, &[stream.as_raw_fd()]).unwrap();
    if manner == Some(Answering::LateWay) {
        return;
    }
    let told = if manner.is_some() { TOLD } else { MADE };
    let length = (told.len() as u32).to_le_bytes();
    let said = [&u64::from(number).to_le_bytes()[..], &length, told].concat();
    writes.write_all(&said).unwrap();
    // It is to let go of the socket, and of the pipe after that.
    let wanted = reads.read(&mut [0]).unwrap() != 0;
    match manner {
        None => {
            if !wanted {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            drop(stream);
            return;
        }
        Some(Answering::KeepsWay) => drop((reads, writes)),
        _ => {}
    }
    loop {
        std::thread::park();
    }
}

/// Has the calls of `socket` wait, and its last close until the other side took everything.
fn has_it_wait(socket: RawFd) {
    let long = libc::linger {
        l_onoff: 1,
        l_linger: LINGER.as_secs() as libc::c_int,
    };
    // SAFETY: an open descriptor and a value of the size said.
    unsafe {
        let set = libc::setsockopt(
            socket,
            libc::SOL_SOCKET,
            SO_LINGER_SEC,
            std::ptr::from_ref(&long).cast(),
            size_of::<libc::linger>() as libc::socklen_t,
        );
        assert_eq!(set, 0, "{}", Error::last_os_error());
        assert_eq!(libc::fcntl(socket, libc::F_SETFL, 0), 0);
    }
}

/// Writes to `stream` until its other side, which reads nothing, has no more room.
fn fill(stream: &mut TcpStream) {
    stream.set_nonblocking(true).unwrap();
    let bytes = [0u8; 65536];
    loop {
        match stream.write(&bytes) {
            Ok(_) => {}
            Err(full) if full.kind() == ErrorKind::WouldBlock => return,
            Err(error) => panic!("{error}"),
        }
    }
}

fn tcp() -> OwnedFd {
    // SAFETY: plain values, and a descriptor made just now.
    unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(socket >= 0, "{}", Error::last_os_error());
        OwnedFd::from_raw_fd(socket)
    }
}

/// The guest process. It does not return.
fn acts(manner: Manner) -> ! {
    // It ends though the test did not end it.
    // SAFETY: a plain call.
    unsafe { libc::alarm(120) };
    // SAFETY: the descriptor the process was started with for this.
    let channel = unsafe { Channel::open([CHANNEL as usize, 0, 0], Channel::SPIN) }.unwrap();
    // SAFETY: as above, and it stays open.
    unsafe { channel.rings(BELL as usize) };
    let mut own = Vec::new();
    let mut streams = Vec::new();
    let mut hidden = Vec::new();
    if manner == Manner::Leaves {
        let to: SocketAddr = std::env::var(TO).unwrap().parse().unwrap();
        for line in [HAND_SOCKET, FILES_SOCKET] {
            let mut stream = TcpStream::connect(to).unwrap();
            fill(&mut stream);
            has_it_wait(stream.as_raw_fd());
            send(line, &[stream.as_raw_fd()]);
            streams.push(stream);
        }
    }
    let mut request = Request::Start { place: PLACE };
    while let Some(reply) = channel.request(request) {
        if manner == Manner::Mute && matches!(reply, Reply::Socket(_))
            || manner == Manner::MuteLater && reply == Reply::Apply
        {
            loop {
                std::thread::park();
            }
        }
        request = match reply {
            Reply::Socket(_) => {
                let socket = tcp();
                let fd = socket.as_raw_fd();
                if manner == Manner::Lingers {
                    has_it_wait(fd);
                }
                match manner {
                    Manner::Two => {
                        let another = tcp();
                        send(HAND_SOCKET, &[fd, another.as_raw_fd()]);
                        own.push(another);
                    }
                    Manner::Misplaces => {
                        let another = (PLACE + 1).to_ne_bytes();
                        send_with(HAND_SOCKET, &another, &[fd]).unwrap()
                    }
                    _ => send(HAND_SOCKET, &[fd]),
                }
                own.push(socket);
                Request::Socket(Ok(0))
            }
            Reply::Apply => {
                if manner == Manner::Hides {
                    let (ours, theirs) = UnixStream::pair().unwrap();
                    send(ours.as_raw_fd(), &[own[0].as_raw_fd()]);
                    hidden.push((ours, theirs));
                }
                if manner != Manner::Keeps {
                    own.clear();
                }
                Request::Applied
            }
            _ => break,
        };
    }
    std::process::exit(0)
}

/// Starts the guest process that acts as `manner` says, up to its first word.
fn guest(manner: Manner) -> Guest {
    std::env::set_var(MANNER, format!("{manner:?}"));
    let pool = Arc::new(Pool::create(64 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    let guest = Guest::start(
        &std::env::current_exe().unwrap(),
        &pool,
        0,
        1,
        &Asked::default(),
    )
    .unwrap();
    std::env::remove_var(MANNER);
    assert_eq!(guest.channel.next(), Some(Request::Start { place: 0 }));
    guest
}

/// Asks `guest` for a socket.
fn socket(guest: &Guest) -> std::io::Result<OwnedFd> {
    guest.asks_socket(PLACE);
    let mut reply = Reply::Socket(TCP);
    loop {
        guest.channel.reply(reply);
        match guest.socket_said(PLACE, guest.channel.next())? {
            Handing::Shared => reply = Reply::Apply,
            // SAFETY: the caller's own now.
            Handing::Made(socket) => return Ok(unsafe { OwnedFd::from_raw_fd(socket as RawFd) }),
        }
    }
}

/// On this one thread, which stands for a processor of the kernel's, a process that says nothing
/// holds the task that waits for it, and another process makes its socket meanwhile. Then the task of
/// the first is killed, and its process.
fn holds_its_own_task_alone() {
    const KIND: SocketKind = SocketKind {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    for manner in [Manner::Mute, Manner::MuteLater] {
        let pool = Arc::new(Pool::create(64 * PAGE).unwrap());
        pool.commit(0, 4 * PAGE).unwrap();
        let guests = Guests::new(std::env::current_exe().unwrap());
        guests.begin(&pool);
        let (wake, wakes) = mpsc::channel();
        let wake = Mutex::new(wake);
        guests.on_wake(Box::new(move || {
            let _ = wake.lock().unwrap().send(());
        }));
        let start = |queue: u64, manner: Manner| {
            std::env::set_var(MANNER, format!("{manner:?}"));
            let space = guests.open(queue * PAGE, 1).unwrap();
            let thread = guests.thread_open(space).unwrap();
            std::env::remove_var(MANNER);
            (space, thread)
        };
        let silent = start(0, manner);
        let honest = start(1, Manner::Honest);
        // Sleeps until a thread rang, and gives the tasks to wake.
        let sleep = || {
            wakes.recv_timeout(SOON).expect("nobody was woken");
            let mut woken = [0; 4];
            let count = guests.woken(&mut woken);
            woken[..count].to_vec()
        };

        assert!(!guests.make_socket(silent.1, KIND).unwrap());
        if manner == Manner::MuteLater {
            // It says that it made the socket, and nothing after that.
            while guests.wait(silent.1, 7) != Waited::Asked {
                sleep();
            }
            assert!(!guests.make_socket(silent.1, KIND).unwrap());
        }
        assert_eq!(guests.wait(silent.1, 7), Waited::Kept, "{manner:?}");
        while !guests.make_socket(honest.1, KIND).unwrap() {
            while guests.wait(honest.1, 8) != Waited::Asked {
                assert!(sleep().iter().all(|&it| it == 8), "{manner:?}");
            }
        }
        let socket = guests.socket(honest.1, KIND).unwrap();
        // SAFETY: this program's own now.
        drop(unsafe { OwnedFd::from_raw_fd(socket as RawFd) });

        assert!(guests.unwait(silent.1, 7), "{manner:?}");
        assert!(!guests.thread_close(silent.1), "{manner:?}");
        guests.close(silent.0, true);
        assert!(guests.thread_close(honest.1), "{manner:?}");
        guests.close(honest.0, true);
    }
}

/// What needs no connection, which the sandbox lets no program inside make to this computer.
fn hands_over() {
    for manner in [Manner::Honest, Manner::Lingers] {
        let guest = guest(manner);
        let socket = socket(&guest).unwrap_or_else(|why| panic!("{manner:?}: {why}"));
        // SAFETY: a plain query of an open descriptor.
        let flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFL) };
        assert_ne!(flags & libc::O_NONBLOCK, 0, "{manner:?}: its calls wait");
        // The thread goes on, and gives another.
        self::socket(&guest).unwrap();
        guest.channel.reply(Reply::End);
        assert!(guest.wait().unwrap().success(), "{manner:?}");
    }
    for manner in [Manner::Keeps, Manner::Hides, Manner::Two, Manner::Misplaces] {
        let guest = guest(manner);
        assert!(
            socket(&guest).is_err(),
            "{manner:?}: the kernel's process took a socket that another process can have wait"
        );
        assert!(!guest.wait().unwrap().success(), "{manner:?}: it goes on");
    }
}

/// The guest's connections, with the host's word that there is something to look at.
struct Program {
    links: Links,
    raised: Receiver<()>,
}

impl Program {
    fn new() -> Self {
        let (raise, raised) = mpsc::channel();
        let raise = Mutex::new(raise);
        let links = Links::new(&[], move || {
            let _ = raise.lock().unwrap().send(());
        });
        Self { links, raised }
    }

    /// Sleeps until `link` is in one of `states`, and says which it is in.
    fn wait(&self, link: u64, states: u64) -> u64 {
        loop {
            let mut news = [0; 4];
            while self.links.news(&mut news) > 0 {}
            let state = self.links.state(link);
            if state & states != 0 {
                return state;
            }
            self.raised.recv_timeout(SOON).expect("nobody was told");
        }
    }

    fn send(&self, link: u64, bytes: &[u8]) {
        assert_eq!(self.wait(link, SPACE | BROKEN) & BROKEN, 0);
        let (to, room) = self.links.space(link);
        assert!(bytes.len() <= room);
        // SAFETY: the room is this side's until it says `sent`.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        self.links.sent(link, bytes.len());
    }

    fn receive(&self, link: u64, length: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        while bytes.len() < length && self.wait(link, BYTES | ENDED) & BYTES != 0 {
            let (from, count) = self.links.waiting(link);
            // SAFETY: the bytes stay until this side says `taken`.
            bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(from, count) });
            self.links.taken(link, count);
        }
        bytes
    }
}

/// How many descriptors this process has.
fn descriptors() -> usize {
    // SAFETY: a plain query of numbers, which need not be descriptors.
    let open = |&fd: &RawFd| unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1;
    (0..4096).filter(open).count()
}

/// Who answers for a guest process as `manner` says. The process itself is no part of it.
fn answered(manner: Answering) -> Answers {
    // It is started with the first question.
    std::env::set_var(MANNER, format!("{manner:?}"));
    Answers::new(std::env::current_exe().unwrap())
}

/// Has a name and a proxy's request answered, and takes what is said as the guest's kernel does.
fn asks(answers: &Answers, program: &Program) {
    let names: PipeEnd = answers.names(false).unwrap();
    let link = program.links.over(names).unwrap();
    assert_eq!(program.receive(link, ANSWER.len()), ANSWER);
    program.links.close(link);

    let (proxy, fetch) = answers.proxy().unwrap();
    let link = program.links.through(proxy, fetch).unwrap();
    program.send(link, b"GET http://nowhere/ HTTP/1.1\r\n\r\n");
    assert_eq!(program.receive(link, TOLD.len()), TOLD);
    program.links.close(link);
}

/// Whether `happens` within [`SOON`].
fn soon(mut happens: impl FnMut() -> bool) -> bool {
    let began = Instant::now();
    while !happens() {
        if began.elapsed() > SOON {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Descriptors that nobody asked for, over the pipes that only bytes are to come over.
fn takes_none() {
    let answers = answered(Answering::Litters);
    let program = Program::new();
    // What the process keeps for its connections is there from the first on, and the program that
    // answers never says that it is through, so it is the same one all along.
    asks(&answers, &program);
    std::thread::sleep(Duration::from_millis(200));
    let before = descriptors();
    asks(&answers, &program);
    assert!(
        soon(|| descriptors() == before),
        "descriptors of who answers stayed open in the kernel's process"
    );
}

/// What a program is told of a connection that was made for it.
const MADE: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";

/// Connections through the host's proxy, or past it as the host's settings say: who answers for the
/// guest process finds the way, and the kernel's process has its socket once that let go of it.
fn goes_through() {
    const REFUSED: &[u8] = b"HTTP/1.1 403 ";
    // The way is found to no address of the loopback, so the other side has one of the Mac's own.
    let own = (own_addresses().unwrap().into_iter())
        .find(|it| matches!(it, IpAddr::V4(it) if !it.is_loopback() && !it.is_link_local()))
        .expect("this Mac is on no network");
    let other = TcpListener::bind((own, 0)).unwrap();
    let to = other.local_addr().unwrap();
    std::env::set_var(TO, to.to_string());
    let program = Program::new();
    let asks_for = |answers: &Answers, to: SocketAddr| {
        let (pipe, fetch) = answers.proxy().unwrap();
        let link = program.links.through(pipe, fetch).unwrap();
        let head = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\nhello");
        program.send(link, head.as_bytes());
        link
    };
    let asks = |answers: &Answers| asks_for(answers, to);
    // What goes over a connection whose way is found as the program is written to.
    let goes = |answers: &Answers, says_end: Duration| {
        let link = asks(answers);
        let mut ended = true;
        assert_eq!(program.receive(link, MADE.len()), MADE);
        // Those of the others come here too, and end with their processes or say nothing.
        let mut there = loop {
            let (mut there, _) = other.accept().unwrap();
            there.set_read_timeout(Some(says_end)).unwrap();
            let mut five = [0; 5];
            match there.read_exact(&mut five) {
                Ok(()) => {
                    assert_eq!(&five, b"hello");
                    break there;
                }
                Err(error) => ended &= error.kind() != ErrorKind::WouldBlock,
            }
        };
        there.write_all(b"there").unwrap();
        assert_eq!(program.receive(link, 5), b"there");
        program.links.close(link);
        ended
    };
    let moment = Duration::from_millis(500);

    let finds = answered(Answering::Finds);
    goes(&finds, moment);
    // A request whose way is refused has no socket, and the next one goes on.
    let refused = asks_for(&finds, (Ipv4Addr::LOCALHOST, to.port()).into());
    let told = program.receive(refused, REFUSED.len());
    assert!(told.starts_with(REFUSED), "{told:?}");
    program.links.close(refused);
    // What nobody wants any more ends, whether the process has its socket already or not.
    for _ in 0..20 {
        program.links.close(asks(&finds));
        assert!(goes(&finds, Duration::from_secs(20)), "one stays");
    }
    drop(finds);

    let keeps = answered(Answering::KeepsWay);
    let link = asks(&keeps);
    assert_eq!(program.receive(link, TOLD.len() + 1), TOLD);
    assert!(soon(|| keeps.runs().is_empty()), "it goes on");
    program.links.close(link);
    drop(keeps);

    let mute = answered(Answering::MuteWay);
    let waits = asks(&mute);
    goes(&mute, moment);
    assert_eq!(program.links.state(waits) & (BYTES | ENDED), 0);
    program.links.close(waits);
    goes(&mute, moment);
    drop(mute);

    let late = answered(Answering::LateWay);
    program.links.close(asks(&late));
    goes(&late, moment);
    goes(&late, moment);
    drop(late);
    std::env::remove_var(TO);
    std::env::remove_var(MANNER);
}

/// Closes that would wait.
fn lets_go() {
    // It takes nobody and reads nothing, so everything sent to it stays with who sent it.
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let to = other.local_addr().unwrap();

    let honest = guest(Manner::Lingers);
    let socket = socket(&honest).unwrap();
    let SocketAddr::V4(at) = to else {
        unreachable!("an address of IPv4 was asked for")
    };
    // SAFETY: zeros are no address, which is filled; the call reads as much as is said.
    unsafe {
        let mut address: libc::sockaddr_in = std::mem::zeroed();
        address.sin_len = size_of::<libc::sockaddr_in>() as u8;
        address.sin_family = libc::AF_INET as libc::sa_family_t;
        address.sin_port = at.port().to_be();
        address.sin_addr.s_addr = u32::from_ne_bytes(at.ip().octets());
        let length = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        let asked = libc::connect(
            socket.as_raw_fd(),
            std::ptr::from_ref(&address).cast(),
            length,
        );
        let error = Error::last_os_error();
        assert!(asked == 0 || error.raw_os_error() == Some(libc::EINPROGRESS));
        let mut made = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        let soon = SOON.as_millis() as libc::c_int;
        assert_eq!(libc::poll(&mut made, 1, soon), 1);
    }
    let mut stream = TcpStream::from(socket);
    fill(&mut stream);
    let began = Instant::now();
    drop(stream);
    let took = began.elapsed();
    assert!(took < SOON, "the close waited for {took:?}");
    honest.channel.reply(Reply::End);
    honest.wait().unwrap();

    std::env::set_var(TO, to.to_string());
    let leaves = guest(Manner::Leaves);
    std::env::remove_var(TO);
    Process::end(&leaves, "the test ends it");
    let began = Instant::now();
    // Everything of the process is let go of before this returns.
    leaves.wait().unwrap();
    let took = began.elapsed();
    assert!(took < SOON, "letting go of the process waited for {took:?}");
}

/// The host's sandbox, which the kernel's process and the guest processes run in, lets the
/// kernel's process make a socket its own.
fn in_the_sandbox() {
    let own = std::env::current_exe().unwrap();
    let container = Container::open("dsx-test-sockets").unwrap();
    container.admit(own.parent().unwrap()).unwrap();
    let (mut output, written) = UnixStream::pair().unwrap();
    let written = File::from(OwnedFd::from(written));
    std::env::set_var(INSIDE, "1");
    let run = container
        .start_into(&own, &[], &File::open("/dev/null").unwrap(), &written)
        .unwrap();
    std::env::remove_var(INSIDE);
    drop(written);
    let mut said = String::new();
    output.read_to_string(&mut said).unwrap();
    assert_eq!(run.wait().unwrap(), 0, "in the sandbox: {said}");
}

/// The only test of this program, so nothing else reads the environment meanwhile, and nothing else
/// starts a process that would have a copy of a socket for a moment.
fn nfr5_a_guest_process_cannot_have_the_kernel_wait_on_a_socket_on_macos() {
    hands_over();
    takes_none();
    holds_its_own_task_alone();
    if std::env::var_os(INSIDE).is_none() {
        lets_go();
        goes_through();
        in_the_sandbox();
    }
}

/// This program is the guest process of the test too, and who answers for it.
pub fn main() {
    let manner = std::env::var(MANNER).unwrap_or_default();
    if std::env::args().nth(1).as_deref() == Some(ANSWERS) {
        let known = ANSWERINGS
            .into_iter()
            .find(|it| format!("{it:?}") == manner);
        match known.unwrap() {
            Answering::Finds => std::process::exit(dsx_process::programs::guest()),
            other => return answers(other),
        }
    }
    if let Some(known) = MANNERS.into_iter().find(|it| format!("{it:?}") == manner) {
        acts(known);
    }
    nfr5_a_guest_process_cannot_have_the_kernel_wait_on_a_socket_on_macos();
    println!("test nfr5_a_guest_process_cannot_have_the_kernel_wait_on_a_socket_on_macos ... ok");
}
