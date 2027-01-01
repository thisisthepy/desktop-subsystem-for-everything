//! Who answers names and finds the way through a proxy for a guest process: another run of the
//! process's own program, for as long as there are questions, and while the app that asks is in front.
//!
//! The program is the host process of a guest process as this package builds it, or the one that
//! `DSX_TEST_PROCESS_HOST` names, such as the static one that a subsystem ships. No guest runs in it
//! here, so this needs no hypervisor.
#![cfg(any(
    all(
        any(windows, target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]

use dsx_kernel::links::{Fetch, Fetched, PipeEnd};
use dsx_names::wire::{self, Name, Rcode, Rdata, TYPE_A};
use dsx_process::answers::Answers;
use dsx_process::priority::Level;
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Result, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::fd::{FromRawFd, RawFd};
#[cfg(windows)]
use std::os::windows::io::{FromRawHandle, FromRawSocket};
use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

/// How long anything here may take before the test says that it does not happen.
const AT_MOST: Duration = Duration::from_secs(20);

/// The apps of these tests.
const APPS: [&str; 10] = [
    "names-one",
    "names-two",
    "proxy-one",
    "ends-one",
    "dies-one",
    "flood-one",
    "flood-two",
    "time-one",
    "front-one",
    "level-one",
];

/// Runs `test`, which waits for other processes, for [`AT_MOST`] three times over at the longest.
fn in_time(test: impl FnOnce() + Send + 'static) {
    let (tell, told) = mpsc::channel();
    let run = std::thread::spawn(move || {
        test();
        let _ = tell.send(());
    });
    match told.recv_timeout(3 * AT_MOST) {
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("something here never comes"),
        // It is through, or it failed and says so.
        _ => run
            .join()
            .unwrap_or_else(|why| std::panic::resume_unwind(why)),
    }
}

/// The program of an app called `name`: a copy, so that the host tells it from the others.
///
/// The first test that asks makes every copy, and the others wait for that. The tests run at once,
/// and the host starts no program that anybody has open to write: a process that one test starts
/// has, until it runs its program, every file that another test is writing just then.
fn program_of(name: &str) -> PathBuf {
    static MADE: OnceLock<HashMap<&str, PathBuf>> = OnceLock::new();
    MADE.get_or_init(|| APPS.map(|app| (app, copy_for(app))).into())[name].clone()
}

fn copy_for(name: &str) -> PathBuf {
    let program = std::env::var_os("DSX_TEST_PROCESS_HOST").map_or_else(
        || env!("CARGO_BIN_EXE_dsx-process-host").into(),
        PathBuf::from,
    );
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("answers");
    std::fs::create_dir_all(&folder).unwrap();
    let copy = folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    // One of an earlier run may run still, and then cannot be written over.
    let _ = std::fs::remove_file(&copy);
    std::fs::copy(program, &copy).unwrap();
    copy.canonicalize().unwrap()
}

/// The program that the host says process `pid` runs.
fn runs(pid: u32) -> PathBuf {
    #[cfg(target_os = "linux")]
    return std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: room of the size given.
        let length =
            unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
        assert!(length > 0, "{}", std::io::Error::last_os_error());
        path.truncate(length as usize);
        std::ffi::OsString::from_vec(path).into()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        // SAFETY: the handle is this function's own, closed once, and there is room as said.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
            let told = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length);
            CloseHandle(process);
            assert_ne!(told, 0, "{}", std::io::Error::last_os_error());
        }
        let path = std::ffi::OsString::from_wide(&path[..length as usize]);
        PathBuf::from(path).canonicalize().unwrap()
    }
}

/// Ends process `pid`, as the host does with one that did wrong.
fn kill(pid: u32) {
    #[cfg(unix)]
    // SAFETY: plain values; it is a child of this process, which did not wait for it.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
    #[cfg(windows)]
    // SAFETY: the handle is this function's own, closed once.
    unsafe {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
        assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
        assert_ne!(TerminateProcess(process, 1), 0);
        CloseHandle(process);
    }
}

/// This process's end of a pipe.
struct Pipe {
    reads: File,
    writes: Option<File>,
}

impl Pipe {
    fn of(end: PipeEnd) -> Self {
        let file = |it: usize| {
            // SAFETY: the handle is this test's, which was given it to close it.
            #[cfg(unix)]
            let file = unsafe { File::from_raw_fd(it as RawFd) };
            // SAFETY: as above.
            #[cfg(windows)]
            let file = unsafe { File::from_raw_handle(it as _) };
            file
        };
        Self {
            reads: file(end.reads),
            writes: end.writes.map(file),
        }
    }
}

impl Read for Pipe {
    fn read(&mut self, into: &mut [u8]) -> Result<usize> {
        self.reads.read(into)
    }
}

impl Write for Pipe {
    fn write(&mut self, from: &[u8]) -> Result<usize> {
        self.writes.as_mut().unwrap_or(&mut self.reads).write(from)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn names(answers: &Answers, datagrams: bool) -> Result<Pipe> {
    answers.names(datagrams).map(Pipe::of)
}

fn proxy(answers: &Answers) -> Result<(Pipe, Fetch)> {
    answers.proxy().map(|(pipe, fetch)| (Pipe::of(pipe), fetch))
}

/// Has `answers` answer a question whole. Its program runs until the pipe this returns is dropped.
fn answering(answers: &Answers) -> Pipe {
    let mut pipe = names(answers, false).unwrap();
    localhost(&mut pipe);
    pipe
}

/// Whether `happens` within [`AT_MOST`].
fn soon(mut happens: impl FnMut() -> bool) -> bool {
    let begun = Instant::now();
    while !happens() {
        if begun.elapsed() > AT_MOST {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Asks for the address of `localhost` over `pipe`, which every host knows.
fn localhost(pipe: &mut Pipe) {
    let name = Name::from_dotted("localhost").unwrap();
    let query = wire::encode(&wire::query(7, &name, TYPE_A));
    let length = u16::try_from(query.len()).unwrap().to_be_bytes();
    pipe.write_all(&[&length, &query[..]].concat()).unwrap();
    let mut length = [0; 2];
    pipe.read_exact(&mut length).unwrap();
    let mut answer = vec![0; u16::from_be_bytes(length).into()];
    pipe.read_exact(&mut answer).unwrap();
    let answer = wire::parse(&answer).unwrap();
    assert_eq!((answer.id, answer.rcode), (7, Rcode::NoError));
    let here = Rdata::Raw(vec![127, 0, 0, 1]);
    assert!(answer.answers.iter().any(|one| one.data == here));
}

#[test]
fn fr28_a_name_is_asked_by_the_program_of_the_app_that_asks() {
    in_time(|| {
        let programs = ["names-one", "names-two"].map(program_of);
        let [one, two] = programs.each_ref().map(|it| Answers::new(it.clone()));
        assert!(one.runs().is_empty() && two.runs().is_empty());

        let mut stream = names(&one, false).unwrap();
        localhost(&mut stream);
        // The pipe is open, so who answered still runs: the app's own program and no other.
        let [run] = one.runs()[..] else {
            panic!("one run answers");
        };
        assert_eq!(runs(run), programs[0]);
        assert!(two.runs().is_empty());

        let mut datagram = names(&two, true).unwrap();
        localhost(&mut datagram);
        let [other] = two.runs()[..] else {
            panic!("one run answers");
        };
        assert_eq!(runs(other), programs[1]);
        assert_eq!(one.runs(), [run]);
        // More questions of one app at once take one run of its program.
        localhost(&mut names(&two, true).unwrap());
        assert_eq!(two.runs(), [other]);
    });
}

/// Where a connection is asked for, and who takes it: a proxy, where the environment can name one, and
/// then the destination is another computer. One on this computer itself is refused, as that is the
/// guest to the guest's programs, so elsewhere it is this computer's address on its network.
fn way() -> Option<(String, TcpListener)> {
    #[cfg(unix)]
    {
        let there = TcpListener::bind("127.0.0.1:0").unwrap();
        // No program outside keeps the settings, and the environment names this test as the proxy.
        std::env::set_var("DSX_PROXY_SETTINGS", "/nowhere");
        for name in ["http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
            std::env::remove_var(name);
            std::env::remove_var(name.to_uppercase());
        }
        let proxy = format!("http://{}", there.local_addr().unwrap());
        std::env::set_var("https_proxy", proxy);
        Some(("192.0.2.1:443".into(), there))
    }
    #[cfg(windows)]
    {
        // The address that it would speak to another computer with. Nothing is sent.
        let own = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        own.connect("192.0.2.1:443").ok()?;
        let there = TcpListener::bind((own.local_addr().unwrap().ip(), 0)).unwrap();
        Some((there.local_addr().unwrap().to_string(), there))
    }
}

/// Has the kernel's process, which this test stands for, have the socket `handle` for itself.
fn taken(pipe: &mut Pipe, fetch: Fetch, handle: u64) -> TcpStream {
    let socket = match fetch(handle as usize).unwrap() {
        Fetched::Own(socket) => socket,
        Fetched::Shared(alone) => {
            pipe.write_all(&[0]).unwrap();
            assert_eq!(pipe.read(&mut [0]).unwrap(), 0, "it lets go of its own");
            alone().unwrap()
        }
    };
    // SAFETY: fetched just now, and the caller's own.
    #[cfg(unix)]
    let stream = unsafe { TcpStream::from_raw_fd(socket as RawFd) };
    // SAFETY: as above.
    #[cfg(windows)]
    let stream = unsafe { TcpStream::from_raw_socket(socket as _) };
    stream.set_nonblocking(false).unwrap();
    stream
}

#[test]
fn fr28_the_way_through_a_proxy_is_made_by_the_program_of_the_app_that_asks() {
    let Some((to, there)) = way() else {
        eprintln!("skipped: this computer is on no network");
        return;
    };
    in_time(move || finds_a_way(&to, &there));
}

fn finds_a_way(to: &str, there: &TcpListener) {
    let answers = Answers::new(program_of("proxy-one"));
    let (mut pipe, fetch) = proxy(&answers).unwrap();
    let head = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n");
    let length = u32::try_from(head.len()).unwrap().to_le_bytes();
    pipe.write_all(&[&length, head.as_bytes()].concat())
        .unwrap();
    let (mut other, from): (TcpStream, SocketAddr) = there.accept().unwrap();
    if cfg!(unix) {
        let mut asked = Vec::new();
        while !asked.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            other
                .read_exact(&mut byte)
                .expect("the proxy was not asked for the destination");
            asked.extend(byte);
        }
        let asked = String::from_utf8(asked).unwrap();
        assert!(asked.starts_with(&format!("CONNECT {to} ")), "{asked}");
        other.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
    }
    let mut numbers = [0; 12];
    pipe.read_exact(&mut numbers).unwrap();
    let handle = u64::from_le_bytes(numbers[..8].try_into().unwrap());
    let mut told = vec![0; u32::from_le_bytes(numbers[8..].try_into().unwrap()) as usize];
    pipe.read_exact(&mut told).unwrap();
    let told = String::from_utf8(told).unwrap();
    assert!(told.starts_with("HTTP/1.1 200"), "{told}");

    // The socket is one of the app's program, which made it.
    let [run] = answers.runs()[..] else {
        panic!("one run of the app's program finds the way");
    };
    if cfg!(not(target_os = "macos")) {
        assert_eq!(handle >> 32, u64::from(run));
    }
    let mut made = taken(&mut pipe, fetch, handle);
    assert_eq!(made.local_addr().unwrap(), from);
    // It is this process's own once who made it is gone.
    drop(pipe);
    assert!(soon(|| answers.runs().is_empty()));
    made.write_all(b"on").unwrap();
    let mut came = [0; 2];
    other
        .read_exact(&mut came)
        .expect("what was said over the app's socket did not come");
    assert_eq!(&came, b"on");
}

#[test]
fn fr28_who_answers_names_ends_with_the_last_question() {
    in_time(|| {
        let answers = Answers::new(program_of("ends-one"));
        assert!(answers.runs().is_empty(), "nobody asked yet");
        let mut first = names(&answers, false).unwrap();
        let mut last = names(&answers, true).unwrap();
        localhost(&mut first);
        drop(first);
        localhost(&mut last);
        assert_eq!(answers.runs().len(), 1);
        drop(last);
        assert!(soon(|| answers.runs().is_empty()));
        // One after the other, wherever the one before is on its way out.
        for _ in 0..100 {
            localhost(&mut names(&answers, true).unwrap());
        }
        assert!(soon(|| answers.runs().is_empty()));
        // And with its guest process, whatever it is in the middle of.
        let answered = answering(&answers);
        let mut asking = names(&answers, false).unwrap();
        assert_eq!(answers.runs().len(), 1);
        drop(answers);
        assert_ne!(asking.read(&mut [0; 2]).unwrap_or(0), 2);
        drop(answered);
    });
}

/// An app in front is likely to ask again, and its next question is not to wait for a start.
#[test]
fn fr28_who_answers_waits_for_an_app_as_long_as_it_is_in_front() {
    in_time(|| {
        let answers = Answers::of_app(program_of("front-one"), None);
        answers.give_level(Level::Usual);
        assert!(answers.runs().is_empty(), "nobody asked yet");
        localhost(&mut names(&answers, true).unwrap());
        let [run] = answers.runs()[..] else {
            panic!("one run answers");
        };
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(5));
            localhost(&mut names(&answers, true).unwrap());
        }
        assert_eq!(answers.runs(), [run], "it was started again");
        // Behind the others it goes, and what it was asked before that is answered.
        let mut before = names(&answers, true).unwrap();
        answers.give_level(Level::Low);
        localhost(&mut before);
        drop(before);
        assert!(soon(|| answers.runs().is_empty()));
        // From then on each goes with its last question.
        localhost(&mut names(&answers, true).unwrap());
        assert!(soon(|| answers.runs().is_empty()));
    });
}

/// Each question goes to a run that is told to end at any moment, and none is lost for that.
#[test]
fn fr28_no_question_is_lost_while_an_app_goes_to_the_front_and_back() {
    in_time(|| {
        let answers = Answers::of_app(program_of("level-one"), None);
        let over = std::sync::atomic::AtomicBool::new(false);
        let order = std::sync::atomic::Ordering::Relaxed;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(order) {
                    for level in [Level::Usual, Level::Low] {
                        answers.give_level(level);
                        std::thread::yield_now();
                    }
                }
            });
            for _ in 0..60 {
                localhost(&mut names(&answers, true).unwrap());
            }
            over.store(true, order);
        });
    });
}

#[test]
fn fr28_who_asks_hears_at_once_that_who_answers_died() {
    in_time(|| {
        let program = program_of("dies-one");
        for question in 0..3 {
            let answers = Answers::new(program.clone());
            let _answered = answering(&answers);
            // It holds the question, whose bytes did not all come yet.
            let mut asking = match question {
                0 => names(&answers, false).unwrap(),
                1 => names(&answers, true).unwrap(),
                _ => proxy(&answers).unwrap().0,
            };
            asking.write_all(&[0]).unwrap();
            let [run] = answers.runs()[..] else {
                panic!("one run of the app's program answers");
            };
            kill(run);
            let killed = Instant::now();
            match asking.read(&mut [0; 2]) {
                Ok(0) => {}
                Err(error)
                    if [ErrorKind::ConnectionReset, ErrorKind::BrokenPipe]
                        .contains(&error.kind()) => {}
                other => panic!("the pipe did not end: {other:?}"),
            }
            assert!(killed.elapsed() < Duration::from_secs(1));
            // The next question has another run answer it.
            localhost(&mut names(&answers, false).unwrap());
        }
    });
}

#[test]
fn fr28_a_flood_of_questions_is_refused_and_costs_the_app_that_asks_alone() {
    in_time(|| {
        let [flooded, other] = ["flood-one", "flood-two"].map(|it| Answers::new(program_of(it)));
        let _answered = answering(&flooded);
        // Each waits for a question's bytes, which never come.
        let mut waiting = Vec::new();
        let refused = loop {
            match names(&flooded, true) {
                Ok(pipe) => waiting.push(pipe),
                Err(error) => break error,
            }
            assert!(waiting.len() < 5000, "nothing bounds the questions");
        };
        // As many descriptors as a process may have bound them as well, on a host with few.
        println!(
            "{} questions of one app waited at once: {refused}",
            waiting.len()
        );
        assert!(waiting.len() >= 64);
        // One run of its program has them all, on a bounded number of threads.
        let [_run] = flooded.runs()[..] else {
            panic!("one run of the app's program has the questions");
        };
        #[cfg(target_os = "linux")]
        {
            assert_eq!(refused.kind(), ErrorKind::WouldBlock, "{refused}");
            let threads = std::fs::read_dir(format!("/proc/{_run}/task")).unwrap();
            assert!(threads.count() <= 64 + 1);
        }
        // This process has room for the other's again.
        waiting.truncate(64);
        // Another app is answered meanwhile.
        localhost(&mut names(&other, true).unwrap());
        // And this one again, once it asks less.
        drop(waiting);
        assert!(soon(|| match names(&flooded, true) {
            Ok(mut pipe) => {
                localhost(&mut pipe);
                true
            }
            Err(_) => false,
        }));
    });
}

/// The first question starts a program and the next ones do not. What that costs is printed, for
/// the record: a bound here would say how busy the computer is.
#[test]
fn fr28_what_the_first_question_takes_longer_is_measured() {
    in_time(|| {
        let answers = Answers::new(program_of("time-one"));
        let time = |question: &dyn Fn()| {
            let begun = Instant::now();
            question();
            begun.elapsed()
        };
        let once = || localhost(&mut names(&answers, true).unwrap());
        let mut first = Vec::new();
        let mut next = Vec::new();
        for _ in 0..30 {
            assert!(soon(|| answers.runs().is_empty()));
            first.push(time(&once));
            // This one stays open, so the program runs on for those after it.
            let _held = names(&answers, false).unwrap();
            once();
            next.push(time(&once));
        }
        first.sort();
        next.sort();
        let (first, next) = (first[first.len() / 2], next[next.len() / 2]);
        println!(
            "a name asked first: {first:?} from the start of the program to the answer; asked \
             while it runs: {next:?}; the first takes {:?} longer (medians of 30)",
            first.saturating_sub(next)
        );
    });
}
