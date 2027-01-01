//! A guest process that does what no host process of a guest does: it answers something else than
//! it was asked, says that it did what it did not, or does not answer. The kernel's side ends the
//! first two and holds up nobody else for the third.
//!
//! The process here is this test's own program, started again, with nothing of a guest in it. What
//! a hostile one writes into the memory it shares, this program writes in its place.
#![cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]

use dsx_kernel::owners::Owner;
use dsx_kernel::spaces::{
    Left, Registers, SocketKind, Spaces, Told, Until, Waited, NARROWED_WORDS, REGISTERS, SP,
    WORD_SET,
};
use dsx_kernel::waits::{noting_in, told, Wait};
use dsx_memory::{Access, Change, Changes, Pool, PAGE, VIEW};
use dsx_process::guests::{Begins, Guests, Handing, Host, Process};
#[cfg(not(target_os = "linux"))]
use dsx_process::kernel::Watch;
use dsx_process::kernel::{socket_in, Asked, Control, Controls};
use dsx_process::named::Program;
use dsx_process::priority::Level;
use dsx_syscall::channel::{Call, Frame, Socket, ARGUMENTS, FRAME, STANDS};
use dsx_syscall::{Channel, Reply, Request};
use std::ops::Range;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;

const SOON: Duration = Duration::from_secs(20);

/// The end of a process, watched: its channel is closed then. On this host the kernel's side
/// hears of it with everything else it waits for, and only together with a whole guest process.
#[cfg(target_os = "linux")]
struct Watch {
    child: Arc<Mutex<Child>>,
    ended: std::thread::JoinHandle<std::io::Result<std::process::ExitStatus>>,
}

#[cfg(target_os = "linux")]
impl Watch {
    fn start(child: Child, channels: &[&Arc<Channel>], _asked: &Asked) -> std::io::Result<Self> {
        let channels: Vec<Arc<Channel>> = channels.iter().map(|&it| it.clone()).collect();
        let pid = child.id() as libc::id_t;
        let child = Arc::new(Mutex::new(child));
        let watched = child.clone();
        let ended = std::thread::spawn(move || {
            // Not locked while it runs: whoever ends it needs it then.
            // SAFETY: zeros are a valid record, which the call fills.
            let mut about: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let how = libc::WEXITED | libc::WNOWAIT;
            // SAFETY: as above.
            while unsafe { libc::waitid(libc::P_PID, pid, &mut about, how) } != 0 {
                let why = std::io::Error::last_os_error();
                assert_eq!(why.kind(), std::io::ErrorKind::Interrupted);
            }
            let status = watched.lock().unwrap().wait();
            for channel in channels {
                channel.close();
            }
            status
        });
        Ok(Self { child, ended })
    }

    fn child(&self) -> &Arc<Mutex<Child>> {
        &self.child
    }

    fn wait(self) -> std::io::Result<std::process::ExitStatus> {
        self.ended.join().unwrap()
    }
}

/// What the started program runs: it does nothing until its input ends, with the test.
#[test]
#[ignore = "the other tests here start it"]
fn stays() {
    let _ = std::io::read_to_string(std::io::stdin());
}

fn other_process() -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "stays", "--ignored"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

/// Has `said` go over the process's control, one after the other, while the kernel's side does
/// `asked`, and returns whether that process ended before it was let go of.
fn ends(said: Vec<Request>, asked: impl FnOnce(&Control)) -> bool {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let mut child = other_process();
    // It ends with its input, whatever becomes of the test.
    let input = child.stdin.take();
    let watch = Watch::start(child, &[&channel], &Asked::default()).unwrap();
    let control = Control::new(channel.clone(), watch.child().clone());
    let (tell, told) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for request in said {
                if channel.request(request).is_none() {
                    break;
                }
            }
        });
        asked(&control);
        scope.spawn(move || tell.send(watch.wait().is_ok()));
        let ended = told.recv_timeout(Duration::from_secs(2)).is_ok();
        drop(input);
        if !ended {
            told.recv_timeout(SOON).unwrap();
        }
        ended
    })
}

#[test]
fn nfr5_a_process_that_answers_something_else_is_ended() {
    let lies = vec![Request::Spawned, Request::Renewed];
    assert!(ends(lies, |control| assert!(!control.settle())));
    let lies = vec![Request::Applied];
    assert!(ends(lies, |control| assert!(!control.ask(Reply::Files(0)))));
    let honest = vec![Request::Spawned, Request::Applied, Request::Spawned];
    assert!(!ends(honest, |control| assert!(control.settle())));
}

#[test]
fn nfr5_a_process_that_gives_no_socket_when_asked_for_one_is_ended() {
    let kind = Socket {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let mut child = other_process();
    let _input = child.stdin.take();
    let watch = Watch::start(child, &[&channel], &Asked::default()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            channel.request(Request::Start { place: 0 });
            channel.request(Request::Applied);
        });
        assert_eq!(channel.next(), Some(Request::Start { place: 0 }));
        channel.reply(Reply::Socket(kind));
        assert!(socket_in(channel.next(), watch.child()).is_err());
    });
    // The kernel's side holds its end of the input still, so it did not end by itself.
    assert!(!watch.wait().unwrap().success());
}

#[test]
fn nfr5_a_process_that_makes_no_socket_on_its_control_is_ended_or_goes_on() {
    let kind = Socket {
        ipv6: false,
        datagrams: true,
        echoes: false,
    };
    let nothing_taken = |_| -> std::io::Result<()> { panic!("there is no socket") };
    let lies = vec![Request::Spawned, Request::Applied];
    assert!(ends(lies, |control| {
        assert!(control.make(kind, nothing_taken).is_err());
    }));
    // One that the host gives none says so, and does what it is asked next. The number is that of
    // a broken pipe on some hosts, which is no end of the process.
    let refused = vec![
        Request::Spawned,
        Request::Socket(Err(32)),
        Request::Spawned,
        Request::Socket(Ok(7)),
        Request::Spawned,
    ];
    assert!(!ends(refused, |control| {
        assert!(control.make(kind, nothing_taken).is_err());
        assert_eq!(control.make(kind, |socket| Ok(socket + 1)).unwrap(), 8);
    }));
}

/// Whoever asks for one does not wait, whether the process answers or not, and nothing waits for
/// one that never does once the kernel's side has let go of it.
#[test]
fn nfr5_a_process_that_makes_no_socket_holds_up_nobody_and_leaves_nothing_waiting() {
    let kind = Socket {
        ipv6: false,
        datagrams: true,
        echoes: false,
    };
    let of = |channel: &Arc<Channel>| {
        let mut child = other_process();
        let input = child.stdin.take();
        let watch = Watch::start(child, &[channel], &Asked::default()).unwrap();
        (
            Controls::new(channel.clone(), watch.child().clone()),
            watch,
            input,
        )
    };
    let (silent, other) = (
        Arc::new(Channel::create(Channel::SPIN).unwrap()),
        Arc::new(Channel::create(Channel::SPIN).unwrap()),
    );
    let (never, first, input) = of(&silent);
    let (answers, second, other_input) = of(&other);
    let asks = |controls: &Controls, tell: mpsc::Sender<std::io::Result<usize>>| {
        controls.later(move |control| {
            let _ = tell.send(control.and_then(|it| it.make(kind, Ok)));
        });
    };
    let (tell, told) = mpsc::channel();
    asks(&never, tell.clone());
    asks(&never, tell);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for request in [Request::Spawned, Request::Socket(Ok(7)), Request::Spawned] {
                if other.request(request).is_none() {
                    break;
                }
            }
        });
        let (tell, told) = mpsc::channel();
        asks(&answers, tell);
        assert_eq!(told.recv_timeout(SOON).unwrap().unwrap(), 7);
        drop(answers);
    });
    assert!(told.try_recv().is_err());
    assert!(never.is_there());
    drop(never);
    for _ in 0..2 {
        let why = told.recv_timeout(SOON).unwrap().unwrap_err();
        assert_eq!(why.kind(), std::io::ErrorKind::BrokenPipe);
    }
    // Nothing that could tell more is there.
    let more = told.recv_timeout(SOON).map(|made| made.is_ok());
    assert_eq!(more, Err(mpsc::RecvTimeoutError::Disconnected));
    // The processes end with their input.
    drop((input, other_input));
    first.wait().unwrap();
    second.wait().unwrap();
}

/// A gate that is shut until somebody opens it.
#[derive(Default)]
struct Gate(Mutex<bool>, Condvar);

impl Gate {
    fn open(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }

    fn pass(&self) {
        let _open = (self.1)
            .wait_while(self.0.lock().unwrap(), |open| !*open)
            .unwrap();
    }
}

/// How the processes of a [`Fake`] host behave.
#[derive(Default)]
struct Manner {
    /// The process whose number this is answers its control only once `answers` is open.
    silent: AtomicU64,
    answers: Gate,
    /// Somebody waits for the silent one.
    asked: Gate,
    /// Whether the processes say they applied changes that they leave in their queue.
    lies: AtomicBool,
    /// The number of a process that was ended, or 0.
    ended: AtomicU64,
    /// The process whose number this is was ended by somebody else, and the kernel has not heard.
    dead: AtomicU64,
    /// What it was ended for.
    why: Mutex<String>,
    made: AtomicU64,
    /// Whether a thread is let go when its code runs.
    free: AtomicBool,
    /// Whether a thread begins only once `answers` is open.
    late: AtomicBool,
    /// What a thread does that is told to narrow its calls: it says that it did (0), says something
    /// else (1) or nothing any more.
    narrows: AtomicU64,
    /// Told whenever the thread of a process waits for the kernel's side.
    heard: (Mutex<()>, Condvar),
    /// The channel of the process made last.
    channel: Mutex<Option<Arc<Channel>>>,
    /// The memory of the kernel that the process made last shares.
    pool: Mutex<Option<Arc<Pool>>>,
    /// The changes that processes applied, by each time one was asked to, and what a page that was to
    /// come out of the kernel's memory began with then.
    applied: Mutex<Vec<(Vec<Change>, Vec<u8>)>>,
    /// Whether the process was stopped for good, and stands since.
    halted: AtomicBool,
    stands: AtomicBool,
    /// Whether too many threads of the process still leave.
    crowded: AtomicBool,
    /// How often a thread was to leave its code.
    kicked: AtomicU64,
    /// What to call when a process asked or stands.
    on_asked: Asked,
    /// The process whose number this is takes its time to be made: its host begins once `begin` is
    /// open, and its first thread says that it starts once `speak` is.
    slow: AtomicU64,
    begin: Gate,
    speak: Gate,
    /// The host was asked for the slow one, and has given it.
    wanted: Gate,
    given: Gate,
    /// Whether a thread that is let into its code makes a system call there.
    calls: AtomicBool,
    /// Whether the silent process is at the first change of its queue while it does not answer.
    applies: AtomicBool,
    /// What the silent process took from its queue then.
    took: Mutex<Vec<Change>>,
    /// Whether the processes have every piece of the kernel's memory.
    pieces: AtomicBool,
    /// The process whose number this is takes the request for a socket, and says something only once
    /// `answers` is open. `asked` is open once it took it.
    mute: AtomicU64,
    /// The process whose number this is hears what it is told next and says nothing any more.
    /// `asked` is open once it heard it.
    dumb: AtomicU64,
    /// Whether the host takes its time to end a process that the kernel is done with.
    lingers: AtomicBool,
    /// Open once the mute one was told that it ends.
    over: Gate,
    /// What the threads were told, but for their ends.
    told: Mutex<Vec<&'static str>>,
    /// The extended state of every thread, and how much longer than it is a thread says it is.
    state: Mutex<Vec<u8>>,
    longer: AtomicU64,
}

impl Manner {
    /// Waits until the thread on `channel` has asked for something, or its channel is closed.
    fn waits_until_asked(&self, channel: &Channel) {
        let (_held, waited) = (self.heard.1)
            .wait_timeout_while(self.heard.0.lock().unwrap(), SOON, |()| !channel.asked())
            .unwrap();
        assert!(
            !waited.timed_out(),
            "the process's thread asked for nothing in {SOON:?}; its channel is {}",
            channel.stage()
        );
    }

    fn hear(&self) {
        let _held = self.heard.0.lock().unwrap();
        self.heard.1.notify_all();
    }
}

/// The thread of a process of a [`Fake`] host, while it runs. One that panics closes its channel, as a
/// process that ends: nobody waits for it then.
struct Acts(Arc<Manner>, Arc<Channel>);

impl Acts {
    fn request(&self, request: Request) -> Option<Reply> {
        // Said once it waits, by when the request is there.
        let waits = || self.0.hear();
        self.1.request_or_after(request, Duration::ZERO, &waits)
    }
}

impl Drop for Acts {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.1.close();
            self.0.hear();
        }
    }
}

/// The bell of the processes, which their threads ring as a guest process's do, and a thread of this
/// program that hears it for as long as the program runs.
struct Bell {
    rings: usize,
}

impl Bell {
    /// What is `asked` is called whenever it rings.
    fn new(asked: &Asked) -> Self {
        let told = asked.clone();
        let call = move || {
            if let Some(asked) = told.get() {
                asked();
            }
        };
        Self {
            rings: Self::hears(call),
        }
    }

    #[cfg(unix)]
    fn hears(call: impl Fn() + Send + 'static) -> usize {
        use std::io::Read;
        use std::os::fd::IntoRawFd;
        let (mut heard, rings) = std::os::unix::net::UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let mut bytes = [0; 64];
            while heard.read(&mut bytes).is_ok_and(|count| count > 0) {
                call();
            }
        });
        rings.into_raw_fd() as usize
    }

    #[cfg(windows)]
    fn hears(call: impl Fn() + Send + 'static) -> usize {
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
        // SAFETY: a new event without a name, which stays open.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        let event = event as usize;
        std::thread::spawn(move || {
            // SAFETY: as above.
            while unsafe { WaitForSingleObject(event as _, INFINITE) } == 0 {
                call();
            }
        });
        event
    }
}

/// A socket of this program's, as the host's handle of it.
fn a_socket() -> usize {
    let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    #[cfg(unix)]
    return std::os::fd::IntoRawFd::into_raw_fd(socket) as usize;
    #[cfg(windows)]
    return std::os::windows::io::IntoRawSocket::into_raw_socket(socket) as usize;
}

/// A host whose processes are only their answers: each applies its queue, or acts as [`Manner`]
/// says. On one that reaches its processes from outside, a thread makes one call and never says
/// anything again.
struct Fake<const OUTSIDE: bool = false>(Arc<Manner>, Bell);

/// The call that such a thread makes, and what its registers are then.
const CALL: Call = Call {
    number: 39,
    arguments: [0; ARGUMENTS],
    next: AT,
};
const REGISTERS_THEN: Frame = [7; FRAME];

/// Where it says they are, and where its pages of the host's are.
const STANDS_AT: [u64; STANDS] = [THREAD_AT + 8, 0, 0];
const THREAD_AT: u64 = AT + 64 * PAGE;

struct FakeProcess {
    number: u64,
    outside: bool,
    manner: Arc<Manner>,
    channel: Arc<Channel>,
    queue: Changes,
    pool: Arc<Pool>,
    own: Mutex<Vec<u8>>,
    /// Goes with this value, which is as long as the process is there.
    kept: Mutex<Vec<Box<dyn Send + Sync>>>,
}

impl<const OUTSIDE: bool> Host for Fake<OUTSIDE> {
    type Process = FakeProcess;
    const OUTSIDE: bool = OUTSIDE;
    const OWN_UNPLACED: bool = !OUTSIDE;

    fn host_thread_pages(&self) -> u64 {
        u64::from(OUTSIDE)
    }

    fn runs_free(&self) -> bool {
        self.0.free.load(Ordering::SeqCst)
    }

    fn start(
        &self,
        pool: &Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        _begins: Begins,
        _program: Option<&Program>,
    ) -> std::io::Result<FakeProcess> {
        let number = self.0.made.fetch_add(1, Ordering::SeqCst) + 1;
        let slow = self.0.slow.load(Ordering::SeqCst) == number;
        if slow {
            self.0.wanted.open();
            self.0.begin.pass();
        }
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        let theirs = channel.clone();
        *self.0.channel.lock().unwrap() = Some(channel.clone());
        *self.0.pool.lock().unwrap() = Some(pool.clone());
        // Where the kernel's side reaches a process from outside, the test says when it rang.
        if !OUTSIDE {
            // SAFETY: the bell stays open for as long as this program runs.
            unsafe { theirs.rings(self.1.rings) };
        }
        let manner = self.0.clone();
        let queue = Changes::new(pool.clone(), queue_at, queue_pages);
        // The thread says it starts, gives and takes its extended state, and says that it did
        // whatever else it is told.
        std::thread::spawn(move || {
            let acts = Acts(manner.clone(), theirs.clone());
            if manner.late.load(Ordering::SeqCst) {
                manner.answers.pass();
            }
            if slow {
                manner.speak.pass();
            }
            let mut request = Request::Start { place: 0 };
            let mut called = false;
            theirs.stands_at(STANDS_AT);
            while let Some(reply) = acts.request(request) {
                if manner.dumb.load(Ordering::SeqCst) == number {
                    manner.asked.open();
                    return;
                }
                if let Reply::Narrow { .. } = reply {
                    request = match manner.narrows.load(Ordering::SeqCst) {
                        0 => Request::Done(0),
                        1 => Request::Done(1),
                        _ => return,
                    };
                    continue;
                }
                let mute = manner.mute.load(Ordering::SeqCst) == number;
                if !matches!(reply, Reply::End) {
                    manner.told.lock().unwrap().push(reply.name());
                }
                request = match reply {
                    Reply::Apply | Reply::Renew { .. } => {
                        if !manner.lies.load(Ordering::SeqCst) {
                            queue.take();
                        }
                        match reply {
                            Reply::Apply => Request::Applied,
                            _ => Request::Renewed,
                        }
                    }
                    Reply::End => {
                        if mute {
                            manner.over.open();
                        }
                        return;
                    }
                    Reply::Socket(_) => {
                        if mute {
                            manner.asked.open();
                            manner.answers.pass();
                        }
                        Request::Socket(Ok(a_socket()))
                    }
                    _ if called => return,
                    _ if OUTSIDE => Request::Syscall(CALL),
                    Reply::WantState => {
                        let state = manner.state.lock().unwrap();
                        assert!(theirs.leave_state(&state));
                        let len = state.len() as u64 + manner.longer.load(Ordering::SeqCst);
                        Request::Extended {
                            at: 0,
                            len,
                            features: 3,
                        }
                    }
                    Reply::SetState { len } => {
                        *manner.state.lock().unwrap() = theirs.state_left(len).unwrap();
                        Request::ExtendedSet { taken: true }
                    }
                    Reply::SetFrame(_) if manner.calls.load(Ordering::SeqCst) => {
                        Request::Syscall(Call {
                            number: 0,
                            arguments: [0; 6],
                            next: AT,
                        })
                    }
                    _ => Request::Renewed,
                };
                called = OUTSIDE;
            }
        });
        Ok(FakeProcess {
            number,
            outside: OUTSIDE,
            manner: self.0.clone(),
            channel,
            queue: Changes::new(pool.clone(), queue_at, queue_pages),
            pool: pool.clone(),
            own: Mutex::new(vec![0; pool.len() as usize]),
            kept: Mutex::default(),
        })
    }

    fn on_asked(&self, asked: Box<dyn Fn() + Send + Sync>) {
        let _ = self.0.on_asked.set(asked);
    }
}

impl FakeProcess {
    fn dead(&self) -> bool {
        self.manner.dead.load(Ordering::SeqCst) == self.number
    }
}

impl Process for FakeProcess {
    fn channel(&self) -> Arc<Channel> {
        if self.manner.slow.load(Ordering::SeqCst) == self.number {
            self.manner.given.open();
        }
        self.channel.clone()
    }

    #[cfg(feature = "settle-dump")]
    fn channels(&self) -> Vec<Arc<Channel>> {
        vec![self.channel.clone()]
    }

    fn thread(&self) -> std::io::Result<Arc<Channel>> {
        // Where the kernel's side waits for a new thread's first word, there is none.
        if !self.outside {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        // One that never says anything.
        Ok(Arc::new(Channel::create(Channel::SPIN)?))
    }

    fn waits_on(&self, _thread: &Arc<Channel>) -> bool {
        false
    }

    fn waiting(&self) -> Option<(Arc<Channel>, u32)> {
        None
    }

    fn makes_next(self: Arc<Self>) {}

    fn none_waits(&self) {}

    fn halt(&self) {
        self.manner.halted.store(true, Ordering::SeqCst);
    }

    fn crowded(&self) -> bool {
        self.manner.crowded.load(Ordering::SeqCst)
    }

    fn halted(&self) -> bool {
        self.manner.halted.load(Ordering::SeqCst)
    }

    fn stands(&self) -> bool {
        self.manner.stands.load(Ordering::SeqCst)
    }

    fn settle(&self) -> bool {
        if self.halted() || self.dead() {
            return false;
        }
        let silent = self.manner.silent.load(Ordering::SeqCst) == self.number;
        if silent && self.manner.applies.load(Ordering::SeqCst) {
            // As a guest process does it: a record is read when its turn comes.
            let took = self.queue.apply(|changes| {
                self.manner.asked.open();
                self.manner.answers.pass();
                changes.collect::<Vec<_>>()
            });
            self.manner.took.lock().unwrap().extend(took);
            return true;
        }
        if silent {
            self.manner.asked.open();
            self.manner.answers.pass();
        }
        if !self.manner.lies.load(Ordering::SeqCst) {
            let changes = self.queue.take();
            let mut homed = Vec::new();
            for change in &changes {
                if let Change::Home { at, .. } = change {
                    let mut byte = [0];
                    self.pool.read(*at, &mut byte).unwrap();
                    homed.extend(byte);
                }
            }
            self.manner.applied.lock().unwrap().push((changes, homed));
        }
        // It may have been ended while it was waited for.
        !self.dead()
    }

    fn keep(&self, held: Box<dyn Send + Sync>) {
        self.kept.lock().unwrap().push(held);
    }

    fn piece_gone(&self, _at: u64, _made: u64) -> bool {
        self.manner.pieces.load(Ordering::SeqCst)
    }

    fn let_go(&self) -> bool {
        self.manner.pieces.load(Ordering::SeqCst)
    }

    fn apply(&self) -> Option<bool> {
        self.outside.then(|| self.settle())
    }

    fn frame(&self, thread: &Channel, pages: Range<u64>) -> Option<Frame> {
        assert_eq!(pages, THREAD_AT..THREAD_AT + PAGE);
        (thread.stands() == STANDS_AT).then_some(REGISTERS_THEN)
    }

    fn extended(&self, thread: &Channel, pages: Range<u64>) -> Option<(Vec<u8>, u64)> {
        self.frame(thread, pages).map(|_| (vec![7; 512], 3))
    }

    fn set_extended(&self, thread: &Channel, pages: Range<u64>, state: &[u8]) -> bool {
        self.frame(thread, pages).is_some() && state == [7; 512]
    }

    fn host_id(&self) -> u32 {
        self.number as u32
    }

    fn end(&self, why: &str) {
        *self.manner.why.lock().unwrap() = why.to_string();
        self.manner.ended.store(self.number, Ordering::SeqCst);
        self.channel.close();
    }

    fn leave(&self) {
        self.channel.close();
    }

    fn end_now(&self) {
        self.channel.close();
    }

    fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
        None
    }

    fn over(&self) {
        if !self.manner.lingers.load(Ordering::SeqCst) {
            self.channel.close();
        }
    }

    fn socket_said(&self, _place: u32, said: Option<Request>) -> std::io::Result<Handing> {
        match said {
            Some(Request::Socket(Ok(socket))) => Ok(Handing::Made(socket)),
            _ => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn stop(&self, _place: u32) {
        self.manner.kicked.fetch_add(1, Ordering::SeqCst);
    }

    fn give_level(&self, _level: Level) -> std::io::Result<()> {
        Ok(())
    }

    fn own_read(&self, at: u64, _guest: u64, into: &mut [u8]) -> std::io::Result<()> {
        if self.dead() {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let at = at as usize;
        into.copy_from_slice(&self.own.lock().unwrap()[at..at + into.len()]);
        Ok(())
    }

    fn own_write(&self, at: u64, _guest: u64, bytes: &[u8]) -> std::io::Result<()> {
        let at = at as usize;
        self.own.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    fn give_file(&self, _file: u32, _write: bool) -> std::io::Result<u32> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Where the processes have their pages.
const AT: u64 = 0x40_0000;

/// A guest with one process for each of `pages`, which that process has as its own.
fn guest(manner: &Arc<Manner>, pages: &[u64]) -> (Guests<Fake>, Vec<(u64, u64)>) {
    guest_on(manner, pages)
}

/// As [`guest`], on either kind of host.
fn guest_on<const OUTSIDE: bool>(
    manner: &Arc<Manner>,
    pages: &[u64],
) -> (Guests<Fake<OUTSIDE>>, Vec<(u64, u64)>) {
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    guest_in(&pool, manner, pages)
}

/// The same, whose memory is `pool`.
fn guest_in<const OUTSIDE: bool>(
    pool: &Arc<Pool>,
    manner: &Arc<Manner>,
    pages: &[u64],
) -> (Guests<Fake<OUTSIDE>>, Vec<(u64, u64)>) {
    pool.commit(0, VIEW).unwrap();
    let guests = Guests::with_host(Fake(manner.clone(), Bell::new(&manner.on_asked)));
    guests.begin(pool);
    let made = (0..)
        .zip(pages)
        .map(|(queue, &page)| {
            let space = guests.open(queue * PAGE, 1).unwrap();
            let thread = guests.thread_open(space).unwrap();
            assert!(guests.owners().unwrap().ready(page));
            guests.owners().unwrap().set(page, Owner::New);
            guests.map(space, AT, 1, page, Access::READ_WRITE);
            assert_eq!(
                guests.owners().unwrap().of(page),
                Owner::Space { space, guest: AT }
            );
            (space, thread)
        })
        .collect();
    (guests, made)
}

/// Bytes of several pages that the kernel copies at once end where another process's page begins, and
/// the kernel hears how many were done.
#[test]
fn nfr4_a_copy_of_many_pages_ends_before_another_processs_page() {
    const FIRST: u64 = 16 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[FIRST, FIRST + PAGE, FIRST + 3 * PAGE]);
    let copy = |at: u64, bytes: &mut [u8], write| {
        // SAFETY: the bytes are the caller's own.
        unsafe { guests.own_run(at, bytes.as_mut_ptr(), bytes.len() as u64, write) }
    };
    let whole = PAGE as usize;
    assert_eq!(copy(FIRST + 8, &mut vec![1; 2 * whole], true), PAGE - 8);
    let mut second = vec![9; whole];
    assert_eq!(copy(FIRST + PAGE, &mut second, false), PAGE);
    assert_eq!(second, vec![0; whole], "another process's page was written");
    let mut first = vec![9; whole];
    assert_eq!(copy(FIRST, &mut first, false), PAGE);
    assert_eq!((first[7], first[8], first[whole - 1]), (0, 1, 1));
    // The page after the second's is the kernel's, and nothing is done where one is the first.
    assert_eq!(copy(FIRST + PAGE, &mut vec![2; 3 * whole], true), PAGE);
    assert_eq!(copy(FIRST + 2 * PAGE, &mut vec![2; 2 * whole], true), 0);
    for (space, _) in made {
        guests.close(space, false);
    }
}

#[test]
fn nfr5_a_process_that_does_not_answer_holds_up_no_other() {
    const FIRST: u64 = 16 * PAGE;
    const SECOND: u64 = 17 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[FIRST, SECOND]);
    let (silent, other) = (made[0].0, made[1].0);
    manner.silent.store(1, Ordering::SeqCst);
    std::thread::scope(|scope| {
        let guests = &guests;
        let stuck = scope.spawn(move || guests.bring(FIRST, None));
        manner.asked.pass();
        let (tell, told) = mpsc::channel();
        scope.spawn(move || {
            // Everything that a processor of the guest asks for another process.
            let mut word = [7u8; 8];
            // SAFETY: eight bytes of this function's own.
            assert!(unsafe { guests.own_bytes(SECOND, word.as_mut_ptr(), 8, true) });
            assert!(guests.own_copy_for(18 * PAGE, SECOND, other));
            assert!(guests.own_copy_beside(19 * PAGE, SECOND));
            assert!(guests.owners().unwrap().ready(20 * PAGE));
            guests.owners().unwrap().set(20 * PAGE, Owner::New);
            guests.map(other, AT + PAGE, 1, 20 * PAGE, Access::READ_WRITE);
            guests.unmap(other, AT + PAGE, 1);
            guests.settle(other);
            guests.bring(SECOND, None);
            guests.drop_pages(20 * PAGE, 1);
            guests.pieces_gone(&[(VIEW, 1)]);
            guests.memory();
            // And what the kernel says of the silent one without asking it.
            guests.unmap(silent, AT + PAGE, 1);
            let next = guests.open(8 * PAGE, 1).unwrap();
            assert!(guests.thread_open(next).is_some());
            guests.close(next, true);
            let _ = tell.send(());
        });
        let went = told.recv_timeout(SOON);
        manner.answers.open();
        stuck.join().unwrap();
        went.expect("the others waited for a process that does not answer");
    });
    let owners = guests.owners().unwrap();
    assert_eq!(owners.of(FIRST), Owner::Kernel);
    assert_eq!(owners.of(SECOND), Owner::Kernel);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
}

/// What a processor asks of a thread.
type Asks<'a> = &'a (dyn Fn(&Guests<Fake>, u64) + Sync);

/// A processor that waits for a process says so, and goes on once that process is ended for it.
#[test]
fn nfr5_a_processor_goes_on_when_the_process_it_notes_is_ended() {
    let frame = |guests: &Guests<Fake>, thread| {
        let mut registers: Registers = [0; REGISTERS];
        assert!(matches!(
            guests.registers(thread, &mut registers),
            Told::Nothing
        ));
    };
    let run = |guests: &Guests<Fake>, thread| {
        let mut registers: Registers = [0; REGISTERS];
        let left = guests.run(0, thread, &mut registers, true, &AtomicU64::new(0));
        assert_eq!(left, Left::Gone);
    };
    let asks: [(Asks, bool); 3] = [(&frame, false), (&frame, true), (&run, false)];
    for (asks, closes) in asks {
        let manner = Arc::new(Manner::default());
        let (guests, made) = guest(&manner, &[16 * PAGE, 17 * PAGE]);
        let (space, thread) = made[0];
        manner.dumb.store(1, Ordering::SeqCst);
        let word = AtomicU64::new(0);
        std::thread::scope(|scope| {
            let (guests, word) = (&guests, &word);
            let stuck = scope.spawn(move || noting_in(word, || asks(guests, thread)));
            manner.asked.pass();
            // It was told, so this is the wait for its answer.
            while word.load(Ordering::Relaxed) == 0 {
                std::thread::yield_now();
            }
            let (process, _) = told(word.load(Ordering::Relaxed)).expect("it notes nobody");
            assert_eq!(process, 1);
            if closes {
                // The kernel has no use for the process any more, and the processor waits for as long
                // as the host has not ended it.
                manner.lingers.store(true, Ordering::SeqCst);
                guests.close(space, true);
            }
            assert!(!guests.end_silent(3));
            assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
            assert!(guests.end_silent(process));
            stuck.join().unwrap();
        });
        assert_eq!(manner.ended.load(Ordering::SeqCst), 1);
        assert_eq!(told(word.load(Ordering::Relaxed)), None);
    }
}

/// A processor that waits for a process goes on as the kernel closes the process's space: nobody has
/// to find out first that it waits too long.
#[test]
fn nfr5_a_processor_goes_on_when_the_space_of_the_process_it_notes_is_closed() {
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[16 * PAGE, 17 * PAGE]);
    let (space, thread) = made[0];
    manner.dumb.store(1, Ordering::SeqCst);
    let word = AtomicU64::new(0);
    std::thread::scope(|scope| {
        let (guests, word) = (&guests, &word);
        let (tell, went) = mpsc::channel();
        scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            noting_in(word, || {
                assert!(matches!(
                    guests.registers(thread, &mut registers),
                    Told::Nothing
                ));
            });
            let _ = tell.send(());
        });
        manner.asked.pass();
        while word.load(Ordering::Relaxed) == 0 {
            std::thread::yield_now();
        }
        guests.close(space, true);
        let went = went.recv_timeout(SOON);
        // Nobody holds it any more. One that is still waited for ends here, and so does the test.
        assert!(!guests.end_silent(1), "it is waited for still");
        went.expect("the processor waited for a process that the kernel is done with");
    });
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
    assert_eq!(told(word.load(Ordering::Relaxed)), None);
}

/// A processor waits for a process's control that a thread has which is no processor, and says so.
#[test]
fn nfr5_a_processor_that_waits_for_another_threads_answer_notes_the_process() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let mut child = other_process();
    let input = child.stdin.take();
    let process = child.id();
    let watch = Watch::start(child, &[&channel], &Asked::default()).unwrap();
    let control = Control::new(channel.clone(), watch.child().clone());
    let kind = Socket {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    let word = AtomicU64::new(0);
    std::thread::scope(|scope| {
        // The process says that it waits, hears what it is asked, and nothing comes after that.
        let first = scope.spawn(|| control.settle());
        assert_eq!(channel.request(Request::Spawned), Some(Reply::Apply));
        let second = scope.spawn(|| noting_in(&word, || control.make(kind, |_| Ok(()))));
        while word.load(Ordering::Relaxed) == 0 {
            std::thread::yield_now();
        }
        assert_eq!(
            told(word.load(Ordering::Relaxed)),
            Some((process, Wait::Socket))
        );
        drop(input);
        assert!(!first.join().unwrap());
        assert!(second.join().unwrap().is_err());
    });
    assert_eq!(told(word.load(Ordering::Relaxed)), None);
    assert!(watch.wait().is_ok());
}

/// A report of a process that does not answer says what it is with, while somebody waits for it.
#[test]
fn nfr5_what_a_process_is_with_is_told_without_waiting_for_it() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let mut child = other_process();
    let input = child.stdin.take();
    let watch = Watch::start(child, &[&channel], &Asked::default()).unwrap();
    let controls = Controls::new(channel.clone(), watch.child().clone());
    let says = controls.doing();
    assert!(says.contains("is with nothing, nobody has it"), "{says}");
    std::thread::scope(|scope| {
        let settles = scope.spawn(|| controls.settle());
        assert_eq!(channel.request(Request::Spawned), Some(Reply::Apply));
        let says = controls.doing();
        assert!(says.contains("is with Apply, somebody has it"), "{says}");
        drop(input);
        assert!(!settles.join().unwrap());
    });
    assert!(watch.wait().is_ok());
}

/// The kernel is done with a process that somebody waits for, such as whoever gives memory back that the process
/// has. The wait ends with that and not with the process, which the host may still take apart.
#[test]
fn x_nfr2_a_wait_for_a_process_that_is_over_ends_before_the_host_took_it_apart() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let mut child = other_process();
    let input = child.stdin.take();
    let watch = Watch::start(child, &[&channel], &Asked::default()).unwrap();
    let controls = Controls::new(channel.clone(), watch.child().clone());
    std::thread::scope(|scope| {
        let settles = scope.spawn(|| controls.settle());
        assert_eq!(channel.request(Request::Spawned), Some(Reply::Apply));
        controls.over();
        // The process is there still: only its input ends it.
        assert!(!settles.join().unwrap());
        assert!(!controls.is_there());
        assert!(
            controls.is_over(),
            "who waited cannot tell that it may still run"
        );
        assert!(!controls.settle(), "it is asked for nothing more");
    });
    drop(input);
    assert!(watch.wait().is_ok());
}

/// The kernel gives memory back to the host, and a process whose queue is full is asked to apply what
/// is there. While it is at that, the last user of its address space goes, and the kernel zeroes the
/// queues that are its own again for the next process, as a fork does.
#[test]
fn nfr5_a_queue_is_the_kernels_again_only_once_its_process_ended() {
    let manner = Arc::new(Manner::default());
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    let (guests, made) = guest_in::<false>(&pool, &manner, &[16 * PAGE, 17 * PAGE]);
    let (busy, other) = (made[0].0, made[1].0);
    let told = Arc::new(AtomicU64::new(0));
    guests.on_free_queue(Box::new({
        let told = told.clone();
        move || {
            told.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let free = || {
        let mut queues = [u64::MAX; 4];
        let count = guests.free_queues(&mut queues);
        queues[..count].to_vec()
    };
    // More than a queue of one page has room for.
    for page in 0..PAGE / 32 {
        guests.unmap(busy, AT + (16 + 2 * page) * PAGE, 1);
    }
    manner.pieces.store(true, Ordering::SeqCst);
    manner.applies.store(true, Ordering::SeqCst);
    manner.silent.store(1, Ordering::SeqCst);
    let zeros = [0; PAGE as usize];
    std::thread::scope(|scope| {
        let guests = &guests;
        let gives = scope.spawn(move || guests.pieces_gone(&[(VIEW, 1)]));
        manner.asked.pass();
        let early = guests.close(busy, false);
        let mut queues = free();
        if early {
            queues.push(0);
        }
        for &at in &queues {
            pool.write(at, &zeros).unwrap();
        }
        manner.answers.open();
        gives.join().unwrap();
        assert!(
            queues.is_empty(),
            "the queue was the kernel's again while its process read it"
        );
    });
    let took = std::mem::take(&mut *manner.took.lock().unwrap());
    assert!(!took.is_empty());
    let nothing = Change::Unmap { guest: 0, pages: 0 };
    assert!(
        !took.contains(&nothing),
        "the process read a change that the kernel never made"
    );
    // Nobody holds the process any more, so it is gone, and the kernel hears of it.
    assert_eq!(told.load(Ordering::SeqCst), 1);
    assert_eq!(free(), [0]);
    assert_eq!(free(), []);
    // One that nobody else holds is gone with its space, and nothing goes into its queue after.
    assert!(guests.close(other, false));
    pool.write(PAGE, &zeros).unwrap();
    guests.pieces_gone(&[(VIEW, 1)]);
    guests.unmap(other, AT, 1);
    let mut left = [1; PAGE as usize];
    pool.read(PAGE, &mut left).unwrap();
    assert_eq!(left, zeros);
    assert_eq!(told.load(Ordering::SeqCst), 1);
}

/// A call of one process begins and ends while the host makes another process, and again while that
/// one has not said its first word. Neither goes on before the call was answered, so a call that
/// waits for either is never answered, however long it is given.
#[test]
fn nfr1_a_process_is_not_held_up_while_another_is_made() {
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    // Nothing waits in the queue, so the thread is let into its code at once.
    guests.bring(16 * PAGE, None);
    let thread = made[0].1;
    manner.calls.store(true, Ordering::SeqCst);
    manner.slow.store(2, Ordering::SeqCst);
    let next = guests.open(8 * PAGE, 1).unwrap();
    let call = || {
        let mut registers: Registers = [0; REGISTERS];
        guests.run(0, thread, &mut registers, true, &AtomicU64::new(0))
    };
    std::thread::scope(|scope| {
        let making = scope.spawn(|| guests.thread_open(next));
        let steps = [
            (&manner.wanted, &manner.begin),
            (&manner.given, &manner.speak),
        ];
        let answers = steps.map(|(reached, go_on)| {
            reached.pass();
            let (tell, told) = mpsc::channel();
            scope.spawn(move || tell.send(call()));
            let answer = told.recv_timeout(SOON);
            // Also when there was none, for the test to end.
            go_on.open();
            answer
        });
        assert!(making.join().unwrap().is_some());
        assert_eq!(
            answers,
            [Ok(Left::Syscall), Ok(Left::Syscall)],
            "a call waited while the host made another process, or for its first word"
        );
    });
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
}

#[test]
fn fr44_a_page_freed_while_its_process_closes_is_handed_out_again_only_once_it_came() {
    const FREED: u64 = 16 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[FREED]);
    // The process takes its time to bring the page, which a process forked from it still uses.
    manner.silent.store(1, Ordering::SeqCst);
    let early = std::thread::scope(|scope| {
        let guests = &guests;
        let space = made[0].0;
        scope.spawn(move || guests.close(space, true));
        manner.asked.pass();
        let (tell, told) = mpsc::channel();
        scope.spawn(move || {
            // The other process frees the page, and the kernel hands it out as a new one.
            guests.drop_pages(FREED, 1);
            guests.owners().unwrap().set(FREED, Owner::New);
            let _ = tell.send(());
        });
        let early = told.recv_timeout(Duration::from_secs(1)).is_ok();
        manner.answers.open();
        early
    });
    assert!(
        !early,
        "the page was handed out again while its old bytes were still to come into it"
    );
    assert_eq!(
        guests.owners().unwrap().of(FREED),
        Owner::New,
        "the page does not read as zeros any more for whoever got it"
    );
}

/// A page that a driver of the host's may hold is free only once its process let go of it, and
/// whoever wants a claim on it meanwhile does not wait for that process.
#[cfg(target_os = "linux")]
#[test]
fn nfr5_a_held_page_waits_for_its_process_without_a_claim() {
    const FREED: u64 = 16 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[FREED]);
    let space = made[0].0;
    // At a second address it is in the kernel's memory too, where the driver may hold it.
    guests.map(space, AT + PAGE, 1, FREED, Access::READ_WRITE);
    guests.device_holds(space, FREED, 1);
    manner.silent.store(1, Ordering::SeqCst);
    std::thread::scope(|scope| {
        let guests = &guests;
        let (tell, told) = mpsc::channel();
        scope.spawn(move || {
            guests.drop_pages(FREED, 1);
            let _ = tell.send(());
        });
        manner.asked.pass();
        let (claimed, claims) = mpsc::channel();
        scope.spawn(move || {
            guests.bring(FREED, None);
            let _ = claimed.send(());
        });
        let went = claims.recv_timeout(SOON);
        let early = told.try_recv().is_ok();
        manner.answers.open();
        went.expect("a claim on the page waited for a process that does not answer");
        assert!(!early, "the page was free while its process still had it");
    });
    assert_eq!(guests.owners().unwrap().of(FREED), Owner::Kernel);
}

#[test]
fn nfr5_a_process_that_says_it_applied_what_it_did_not_is_ended() {
    const PAGE_AT: u64 = 16 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, _) = guest(&manner, &[PAGE_AT]);
    manner.lies.store(true, Ordering::SeqCst);
    guests.bring(PAGE_AT, None);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 1);
    // It is said what the process was asked and what came.
    let why = manner.why.lock().unwrap().clone();
    let counts: Vec<u64> = why.split(' ').filter_map(|it| it.parse().ok()).collect();
    assert_eq!(counts.len(), 2, "{why}");
    assert!(counts[0] > counts[1], "{why}");
    assert_eq!(guests.owners().unwrap().of(PAGE_AT), Owner::Lost);
}

/// A new program in the process of the old one: the process applies what is queued, more than its queue
/// holds too, and takes the new queue, with one question once all of it is queued.
#[test]
fn nfr4_a_process_goes_on_with_another_program_after_one_question() {
    for unmapped in [3, 1000] {
        let manner = Arc::new(Manner::default());
        let (guests, made) = guest(&manner, &[16 * PAGE]);
        let (space, thread) = made[0];
        let next = guests.open(PAGE, 1).unwrap();
        for page in 0..unmapped {
            guests.unmap(space, AT + (2 + 2 * page) * PAGE, 1);
        }
        manner.told.lock().unwrap().clear();
        guests.pass(space, next, thread);
        let told = manner.told.lock().unwrap().clone();
        let (last, before) = told.split_last().unwrap();
        assert_eq!(*last, "Renew");
        assert!(before.iter().all(|it| *it == "Apply"), "{told:?}");
        assert_eq!(before.is_empty(), unmapped == 3, "{told:?}");
        assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
        assert_eq!(guests.host_ids().get(&next), Some(&1));
        assert_eq!(guests.host_ids().get(&space), None);
    }
}

/// The kernel closes the thread that brought the new program and makes one for it: the host's thread
/// is the same, and the process is asked for no other.
#[test]
fn nfr4_a_new_programs_first_thread_is_the_one_that_brought_it() {
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    let (space, thread) = made[0];
    let next = guests.open(PAGE, 1).unwrap();
    manner.calls.store(true, Ordering::SeqCst);
    let call = |thread| {
        let mut registers: Registers = [0; REGISTERS];
        guests.run(0, thread, &mut registers, true, &AtomicU64::new(0))
    };
    guests.pass(space, next, thread);
    assert!(guests.thread_close(thread));
    guests.close(space, false);
    assert_eq!(call(thread), Left::Gone);
    let first = guests.thread_open(next).unwrap();
    assert_ne!(first, thread);
    assert_eq!(call(first), Left::Syscall);
    // This process starts no thread, and one that ran its program's code is not kept.
    assert!(guests.thread_close(first));
    assert_eq!(guests.thread_open(next), None);
    // The host has the process back also when its new program never ran.
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    let (space, thread) = made[0];
    let next = guests.open(PAGE, 1).unwrap();
    guests.pass(space, next, thread);
    assert!(guests.thread_close(thread));
    guests.close(space, false);
    guests.close(next, false);
    assert_eq!(call(thread), Left::Gone);
    assert!(!guests.host_ids().contains_key(&next));
}

#[test]
fn nfr5_a_process_that_goes_on_with_another_program_and_applied_nothing_is_ended() {
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    let (space, thread) = made[0];
    let next = guests.open(PAGE, 1).unwrap();
    guests.unmap(space, AT + 2 * PAGE, 1);
    manner.lies.store(true, Ordering::SeqCst);
    guests.pass(space, next, thread);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 1);
    assert_eq!(guests.host_ids().get(&next), None);
}

/// A process that does not answer is ended for the processor that waits for it to give up a page. The
/// page's bytes went with it, so what the processor is given is no page of zeros.
#[test]
fn nfr5_a_page_of_a_process_that_was_ended_as_it_did_not_answer_is_lost() {
    const PAGE_AT: u64 = 16 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[PAGE_AT, 17 * PAGE]);
    let other = made[1].0;
    manner.silent.store(1, Ordering::SeqCst);
    std::thread::scope(|scope| {
        let guests = &guests;
        let waits = scope.spawn(move || guests.bring(PAGE_AT, None));
        manner.asked.pass();
        assert!(guests.end_silent(1));
        assert_eq!(manner.ended.load(Ordering::SeqCst), 1);
        manner.dead.store(1, Ordering::SeqCst);
        manner.answers.open();
        waits.join().unwrap();
    });
    let owners = guests.owners().unwrap();
    assert_eq!(owners.of(PAGE_AT), Owner::Lost);
    assert!(!guests.own_copy_for(18 * PAGE, PAGE_AT, other));
    // The kernel has no use for the process any more, and the page is any page once it is free.
    guests.close(made[0].0, true);
    assert_eq!(owners.of(PAGE_AT), Owner::Lost);
    guests.drop_pages(PAGE_AT, 1);
    assert_eq!(owners.of(PAGE_AT), Owner::Kernel);
}

/// Somebody ends a process of the guest, and the kernel hears nothing of it. The bytes of the page
/// that process had are nowhere: another one that has the page too is not shown it, whoever finds
/// that they are gone, until the kernel filled it again.
#[test]
fn fr51_a_page_that_went_with_its_process_is_shown_to_nobody_until_the_kernel_fills_it() {
    const FIRST: u64 = 16 * PAGE;
    const LOST: u64 = 17 * PAGE;
    const OTHER: u64 = 24 * PAGE;
    for closed in [false, true] {
        let manner = Arc::new(Manner::default());
        let (guests, made) = guest(&manner, &[LOST, OTHER]);
        let (dead, other) = (made[0].0, made[1].0);
        let owners = guests.owners().unwrap();
        manner.dead.store(1, Ordering::SeqCst);
        // What the other process takes from its queue is kept.
        manner.silent.store(2, Ordering::SeqCst);
        manner.applies.store(true, Ordering::SeqCst);
        manner.answers.open();
        if closed {
            guests.close(dead, true);
            assert_eq!(owners.of(LOST), Owner::Lost);
        }

        // The page between two that the kernel has.
        let at = AT + PAGE;
        guests.map(other, at, 3, FIRST, Access::READ);
        assert_eq!(owners.of(LOST), Owner::Lost);
        guests.bring(LOST, None);
        assert_eq!(owners.of(LOST), Owner::Lost);
        let mut byte = [7u8];
        // SAFETY: a byte of this function's own.
        assert!(!unsafe { guests.own_bytes(LOST, byte.as_mut_ptr(), 1, false) });
        assert!(!guests.own_copy_for(25 * PAGE, LOST, other));
        assert!(!guests.own_copy_beside(25 * PAGE, LOST));
        assert_eq!(owners.of(25 * PAGE), Owner::Kernel);
        assert_eq!(
            shown(&guests, &manner, at),
            [Some(FIRST), None, Some(18 * PAGE)]
        );

        // The kernel read the page anew.
        owners.set(LOST, Owner::Kernel);
        guests.map(other, at + PAGE, 1, LOST, Access::READ);
        assert_eq!(
            shown(&guests, &manner, at),
            [Some(FIRST), Some(LOST), Some(18 * PAGE)]
        );
        // One that nobody filled is any page again once it is free.
        owners.set(LOST, Owner::Lost);
        guests.drop_pages(LOST, 1);
        assert_eq!(owners.of(LOST), Owner::Kernel);
    }
}

/// The kernel's pages that the second process was shown at the three from `at`, as its queue said.
fn shown(guests: &Guests<Fake>, manner: &Manner, at: u64) -> [Option<u64>; 3] {
    // It applies what waits as a page of its own is asked for.
    const ITS: u64 = 24 * PAGE;
    let owners = guests.owners().unwrap();
    let space = guests.host_ids().into_iter().find(|&(_, id)| id == 2);
    let space = space.unwrap().0;
    owners.set(ITS, Owner::Space { space, guest: AT });
    guests.bring(ITS, None);
    let mut there = [None; 3];
    for change in manner.took.lock().unwrap().iter() {
        let (from, pages, page) = match *change {
            Change::Map {
                guest, pages, at, ..
            } => (guest, pages, Some(at)),
            Change::Unmap { guest, pages } => (guest, pages, None),
            _ => continue,
        };
        for number in 0..pages {
            let guest = from + number * PAGE;
            if (at..at + 3 * PAGE).contains(&guest) {
                there[((guest - at) / PAGE) as usize] = page.map(|at| at + number * PAGE);
            }
        }
    }
    there
}

/// Runs `thread` as the kernel does, until it left its code or is gone.
fn runs<const OUTSIDE: bool>(
    guests: &Guests<Fake<OUTSIDE>>,
    manner: &Manner,
    thread: u64,
    set: bool,
) -> Left {
    let channel = (manner.channel.lock().unwrap().clone()).expect("the process was started");
    let mut registers: Registers = [0; REGISTERS];
    let mut set = set;
    loop {
        let left = guests.run(0, thread, &mut registers, set, &AtomicU64::new(0));
        set = false;
        match left {
            Left::Away => manner.waits_until_asked(&channel),
            Left::Interrupt => {}
            left => return left,
        }
    }
}

/// Has `thread` begin, on a host where it does once it has its pages.
fn begins(guests: &Guests<Fake<true>>, thread: u64) {
    assert!(guests.place_thread_host(thread, THREAD_AT));
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, thread, &mut registers, false, &AtomicU64::new(0));
    assert_eq!(left, Left::Interrupt);
}

/// Does `asked` with a thread that made a call and answers nothing after it, on a host that reaches
/// its processes from outside. It waits for nobody.
fn of_a_silent_thread(asked: impl FnOnce(&Guests<Fake<true>>, u64) + Send) {
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest_on::<true>(&manner, &[16 * PAGE]);
    let thread = made[0].1;
    guests.bring(16 * PAGE, None);
    begins(&guests, thread);
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, thread, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(left, Left::Syscall);
    let channel = (manner.channel.lock().unwrap().clone()).expect("the process was started");
    let (tell, told) = mpsc::channel();
    std::thread::scope(|scope| {
        let guests = &guests;
        scope.spawn(move || {
            asked(guests, thread);
            let _ = tell.send(());
        });
        let went = told.recv_timeout(SOON);
        // Whoever waits for the thread all the same is let go of.
        channel.close();
        went.expect("the kernel waited for a thread that does not answer");
    });
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
}

#[test]
fn nfr5_the_registers_of_a_thread_that_does_not_answer_are_read_all_the_same() {
    of_a_silent_thread(|guests, thread| {
        let mut registers: Registers = [0; REGISTERS];
        assert_eq!(guests.registers(thread, &mut registers), Told::All);
        assert_eq!(registers[SP], 7);
    });
}

#[test]
fn nfr5_the_extended_state_of_a_thread_that_does_not_answer_is_reached_all_the_same() {
    of_a_silent_thread(|guests, thread| {
        let at = 18 * PAGE;
        assert_eq!(guests.extended(thread, at, 100), None);
        assert_eq!(guests.extended(thread, at, PAGE), Some((512, 3)));
        assert!(guests.set_extended(thread, at, 512));
        assert!(!guests.set_extended(thread, at, 100));
    });
}

/// The kernel asks with the lock of a futex held.
#[test]
fn nfr5_a_thread_that_does_not_answer_holds_up_no_futex() {
    of_a_silent_thread(|guests, thread| {
        let done = guests.user_word(thread, 16 * PAGE, WORD_SET, 1, 0);
        assert_eq!(done, None, "the kernel does it itself");
    });
}

/// A thread that is told something before its code runs on, or is only to begin, and does not say that
/// it did: the kernel's processor goes on at once, and only the thread's own task waits.
#[test]
fn nfr5_a_thread_that_does_not_do_what_it_is_told_holds_up_no_processor() {
    let manner = Arc::new(Manner::default());
    manner.free.store(true, Ordering::SeqCst);
    manner.late.store(true, Ordering::SeqCst);
    manner.narrows.store(2, Ordering::SeqCst);
    let (guests, made) = guest_on::<true>(&manner, &[16 * PAGE]);
    let thread = made[0].1;
    let channel = (manner.channel.lock().unwrap().clone()).expect("the process was started");
    let (tell, told) = mpsc::channel();
    std::thread::scope(|scope| {
        let (guests, manner) = (&guests, &manner);
        scope.spawn(move || {
            let run = || {
                let mut registers: Registers = [0; REGISTERS];
                guests.run(0, thread, &mut registers, false, &AtomicU64::new(0))
            };
            let mut seen = vec![guests.place_thread_host(thread, THREAD_AT)];
            seen.push(run() == Left::Away);
            // It is not taken out of what it does before its code: it comes by itself.
            guests.take(thread);
            seen.push(guests.wait(thread, 7) == Waited::Kept);
            manner.answers.open();
            manner.waits_until_asked(&channel);
            seen.push(guests.wait(thread, 7) == Waited::Asked);
            seen.push(run() == Left::Interrupt);
            guests.pass_narrow(thread, &[1; NARROWED_WORDS], false, false, false);
            seen.push(run() == Left::Away);
            seen.push(guests.wait(thread, 7) == Waited::Kept);
            let _ = tell.send(seen);
        });
        let went = told.recv_timeout(SOON);
        // Whoever waits for the thread all the same is let go of.
        manner.answers.open();
        (manner.channel.lock().unwrap().as_ref())
            .expect("the process was started")
            .close();
        assert_eq!(went, Ok(vec![true; 7]));
    });
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
}

#[test]
fn fr49_a_thread_does_what_it_is_told_before_its_code_runs() {
    for (says, left, ended) in [(0, Left::Syscall, 0), (1, Left::Gone, 1)] {
        let manner = Arc::new(Manner::default());
        manner.free.store(true, Ordering::SeqCst);
        manner.narrows.store(says, Ordering::SeqCst);
        let (guests, made) = guest_on::<true>(&manner, &[16 * PAGE]);
        let thread = made[0].1;
        assert!(guests.place_thread_host(thread, THREAD_AT));
        guests.pass_narrow(thread, &[1; NARROWED_WORDS], false, false, false);
        assert_eq!(runs(&guests, &manner, thread, true), left);
        assert_eq!(manner.ended.load(Ordering::SeqCst), ended);
    }
}

/// A thread waits while the kernel copies a page for it and maps the copy, on a host that changes its
/// process's memory from outside: the process is asked once for both, and the kernel's copy is there
/// until then and gone after.
#[test]
fn nfr1_a_copy_for_a_thread_comes_with_its_mapping() {
    const OLD: u64 = 16 * PAGE;
    const COPY: u64 = 18 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest_on::<true>(&manner, &[OLD]);
    let (space, thread) = made[0];
    guests.bring(OLD, None);
    begins(&guests, thread);
    let pool = manner.pool.lock().unwrap().clone().unwrap();
    pool.write(OLD, &[7; PAGE as usize]).unwrap();
    manner.applied.lock().unwrap().clear();
    assert!(guests.own_copy(COPY, OLD, thread));
    assert_eq!(
        guests.owners().unwrap().of(COPY),
        Owner::Space { space, guest: 0 }
    );
    guests.map(space, AT, 1, COPY, Access::READ_WRITE);
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, thread, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(left, Left::Syscall);
    let applied = std::mem::take(&mut *manner.applied.lock().unwrap());
    let with_some: Vec<_> = (applied.iter())
        .filter(|(changes, _)| !changes.is_empty())
        .collect();
    let [(changes, homed)] = with_some[..] else {
        panic!("the process was asked more than once: {applied:?}");
    };
    let maps = |it: &Change| matches!(it, Change::MapOwn { at: COPY, .. });
    assert!(changes.iter().any(maps), "{changes:?}");
    assert_eq!(homed, &[7]);
    let mut left = [1];
    pool.shut(COPY, PAGE, false).unwrap();
    pool.read(COPY, &mut left).unwrap();
    assert_eq!(left, [0], "the kernel's copy stays beside the process's");
    guests.close(space, false);
}

/// The kernel frees a page it copied for a thread before the thread runs on, and has something else
/// there then: that stays, and the process never had it.
#[test]
fn nfr1_what_the_kernel_puts_where_a_copy_was_stays() {
    const OLD: u64 = 16 * PAGE;
    const COPY: u64 = 18 * PAGE;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest_on::<true>(&manner, &[OLD]);
    let (space, thread) = made[0];
    guests.bring(OLD, None);
    begins(&guests, thread);
    let pool = manner.pool.lock().unwrap().clone().unwrap();
    pool.write(OLD, &[7]).unwrap();
    assert!(guests.own_copy(COPY, OLD, thread));
    guests.drop_pages(COPY, 1);
    assert_eq!(guests.owners().unwrap().of(COPY), Owner::Kernel);
    pool.write(COPY, &[9]).unwrap();
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, thread, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(left, Left::Syscall);
    let mut there = [0];
    pool.read(COPY, &mut there).unwrap();
    assert_eq!(there, [9]);
    let applied = std::mem::take(&mut *manner.applied.lock().unwrap());
    let homed: Vec<u8> = (applied.into_iter()).flat_map(|(_, homed)| homed).collect();
    assert_eq!(homed, [7]);
    guests.close(space, false);
}

/// A thread that was let go and asked, whose request is not there any more when the kernel comes for
/// it: `takes` is what the kernel does then, which waits for nothing and ends the process.
fn asks_and_has_not_asked(takes: impl FnOnce(&Guests<Fake>, u64) + Send) {
    let manner = Arc::new(Manner::default());
    manner.free.store(true, Ordering::SeqCst);
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    let thread = made[0].1;
    guests.bring(16 * PAGE, None);
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, thread, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(left, Left::Away);
    let channel = (manner.channel.lock().unwrap().clone()).expect("the process was started");
    manner.waits_until_asked(&channel);
    // Taken here, before the kernel looks.
    assert_eq!(channel.next(), Some(Request::Renewed));
    let (tell, told) = mpsc::channel();
    std::thread::scope(|scope| {
        let guests = &guests;
        scope.spawn(move || {
            takes(guests, thread);
            let _ = tell.send(());
        });
        let went = told.recv_timeout(SOON);
        // Whoever waits for the thread all the same is let go of.
        channel.close();
        went.expect("the kernel waited for a thread that asks nothing");
    });
    assert_eq!(manner.ended.load(Ordering::SeqCst), 1);
}

#[test]
fn nfr5_a_thread_whose_request_is_gone_is_not_waited_for() {
    asks_and_has_not_asked(|guests, thread| {
        let mut registers: Registers = [0; REGISTERS];
        let left = guests.run(0, thread, &mut registers, false, &AtomicU64::new(0));
        assert_eq!(left, Left::Gone);
    });
    asks_and_has_not_asked(|guests, thread| assert!(guests.called(thread) < 0));
}

#[test]
fn nfr5_a_thread_that_leaves_its_code_for_what_no_code_asks_ends_its_process() {
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    // Nothing waits in the queue, so the thread is let into its code at once.
    guests.bring(16 * PAGE, None);
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, made[0].1, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(left, Left::Gone);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 1);
    let why = manner.why.lock().unwrap().clone();
    assert_eq!(why, "a thread left its code, and said Renewed");
}

/// A thread's code runs on and asks for nothing, and the kernel has nobody run it any more: its task goes on
/// once the process stands, and what the process had in its own memory is there to be read.
#[test]
fn nfr5_a_task_goes_on_without_its_thread_once_the_process_stands() {
    const OWN: u64 = 16 * PAGE;
    const TASK: u64 = 5;
    let manner = Arc::new(Manner::default());
    manner.free.store(true, Ordering::SeqCst);
    let (guests, made) = guest_on::<true>(&manner, &[OWN]);
    let (space, thread) = made[0];
    let woke = Arc::new(AtomicU64::new(0));
    let wakes = woke.clone();
    guests.on_wake(Box::new(move || _ = wakes.fetch_add(1, Ordering::SeqCst)));
    // SAFETY: eight bytes of this function's own.
    assert!(unsafe { guests.own_bytes(OWN, [9u8; 8].as_mut_ptr(), 8, true) });

    assert!(guests.place_thread_host(thread, THREAD_AT));
    assert_eq!(runs(&guests, &manner, thread, true), Left::Syscall);
    // It has its answer, and is silent from then on.
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, thread, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(left, Left::Away);
    assert_eq!(guests.wait(thread, TASK), Waited::Kept);

    let heard = || (manner.on_asked.get()).expect("somebody hears")();
    guests.stop(space);
    assert!(manner.halted.load(Ordering::SeqCst));
    heard();
    let mut tasks = [0; 2];
    assert_eq!(guests.woken(&mut tasks), 0, "its code still runs");
    assert_eq!(guests.wait(thread, TASK), Waited::Held);

    manner.stands.store(true, Ordering::SeqCst);
    heard();
    assert_eq!(woke.load(Ordering::SeqCst), 1);
    assert_eq!((guests.woken(&mut tasks), tasks[0]), (1, TASK));
    assert_eq!(guests.wait(thread, TASK), Waited::Asked);
    // A call that it was to make has no answer, which is no fault of its process's.
    assert!(guests.called(thread) < 0);

    guests.bring(OWN, None);
    assert_eq!(guests.owners().unwrap().of(OWN), Owner::Kernel);
    let mut brought = [0; 8];
    let pool = manner.pool.lock().unwrap().clone().unwrap();
    pool.read(OWN, &mut brought).unwrap();
    assert_eq!(brought, [9; 8]);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
}

/// A thread's code runs on while another one has every thread of the process narrowed: the kernel's
/// processor goes on at once, and only the other one's task waits, until the thread left its code or the
/// task is killed.
#[test]
fn nfr5_a_thread_that_stays_in_its_code_keeps_only_the_task_that_narrows_it() {
    const TASK: u64 = 5;
    let manner = Arc::new(Manner::default());
    manner.free.store(true, Ordering::SeqCst);
    let (guests, made) = guest_on::<true>(&manner, &[16 * PAGE, 17 * PAGE]);
    // The channel is that of the process made last.
    let (space, thread) = made[1];
    let channel = (manner.channel.lock().unwrap().clone()).expect("the process was started");
    guests.on_wake(Box::new(|| ()));
    assert!(guests.place_thread_host(thread, THREAD_AT));
    let other = guests.thread_open(space).unwrap();
    let narrows = || guests.pass_narrow(other, &[1; NARROWED_WORDS], false, false, true);
    let waits = |space, task| guests.wait_space(space, Until::Out, task);
    let mut tasks = [0; 2];

    narrows();
    assert_eq!(waits(space, TASK), Waited::Asked, "it is not in its code");
    assert_eq!(runs(&guests, &manner, thread, true), Left::Syscall);
    // It has its answer, and is silent from then on.
    let mut registers: Registers = [0; REGISTERS];
    let left = guests.run(0, thread, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(left, Left::Away);

    assert_eq!(manner.kicked.load(Ordering::SeqCst), 0);
    narrows();
    assert_eq!(manner.kicked.load(Ordering::SeqCst), 1);
    assert_eq!(waits(made[0].0, TASK), Waited::Asked, "another process");
    assert_eq!(waits(space, TASK), Waited::Kept);
    assert_eq!(waits(space, TASK), Waited::Held);
    assert!(guests.wait_space_no_more(TASK), "it was killed");
    assert!(!guests.wait_space_no_more(TASK));
    assert_eq!(waits(space, TASK), Waited::Kept);
    let heard = || (manner.on_asked.get()).expect("somebody hears")();
    heard();
    assert_eq!(guests.woken(&mut tasks), 0, "its code still runs");
    // A closed channel counts as having asked.
    channel.close();
    heard();
    assert_eq!((guests.woken(&mut tasks), tasks[0]), (1, TASK));
    assert!(!guests.wait_space_no_more(TASK));
    assert_eq!(waits(space, TASK), Waited::Asked);
}

/// Threads that were told to end stay: the task of a new one waits until enough have left, and the process
/// is not ended for it.
#[test]
fn nfr5_a_new_thread_waits_until_enough_old_ones_have_left() {
    const TASK: u64 = 5;
    let manner = Arc::new(Manner::default());
    manner.free.store(true, Ordering::SeqCst);
    let (guests, made) = guest_on::<true>(&manner, &[16 * PAGE]);
    let space = made[0].0;
    guests.on_wake(Box::new(|| ()));
    let waits = || guests.wait_space(space, Until::Left, TASK);
    assert_eq!(waits(), Waited::Asked);
    manner.crowded.store(true, Ordering::SeqCst);
    assert_eq!(waits(), Waited::Kept);
    let heard = || (manner.on_asked.get()).expect("somebody hears")();
    heard();
    let mut tasks = [0; 2];
    assert_eq!(guests.woken(&mut tasks), 0);
    manner.crowded.store(false, Ordering::SeqCst);
    heard();
    assert_eq!((guests.woken(&mut tasks), tasks[0]), (1, TASK));
    assert_eq!(waits(), Waited::Asked);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
}

/// A signal's frame needs the thread's extended state twice, going in and coming back. A process
/// that was given a piece of the kernel's memory for it would have to apply that change, which the
/// thread here answers wrongly, and would see what else the piece holds.
#[cfg(not(target_os = "linux"))]
#[test]
fn nfr4_a_threads_extended_state_changes_nothing_of_its_processs_memory() {
    const AREA: u64 = 32 * PAGE;
    const ROOM: u64 = 4 * PAGE;
    let manner = Arc::new(Manner::default());
    let state: Vec<u8> = (0..1099u32).map(|at| at as u8).collect();
    *manner.state.lock().unwrap() = state.clone();
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    let (_, thread) = made[0];

    let told = guests.extended(thread, AREA, ROOM);
    assert_eq!(told, Some((state.len() as u64, 3)));
    let there = guests.set_extended(thread, AREA + 9, 900);
    assert!(there);
    assert_eq!(*manner.state.lock().unwrap(), state[9..909]);

    assert_eq!(guests.extended(thread, AREA, 899), None, "no room for it");
    assert!(!guests.set_extended(thread, AREA, ROOM), "longer than any");
    manner.longer.store(ROOM, Ordering::SeqCst);
    assert_eq!(
        guests.extended(thread, AREA, ROOM),
        None,
        "it says too much"
    );
    manner.longer.store(u64::MAX - 900, Ordering::SeqCst);
    assert_eq!(guests.extended(thread, AREA, u64::MAX), None);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
}

const TCP: SocketKind = SocketKind {
    ipv6: false,
    datagrams: false,
    echoes: false,
};

/// Has the process of `thread` make a socket as the kernel's task `task` does, which sleeps while the
/// process is at it and is woken by `wakes`, and closes the socket.
fn makes_socket(guests: &Guests<Fake>, wakes: &mpsc::Receiver<()>, thread: u64, task: u64) {
    assert!(guests.socket(thread, TCP).is_err(), "there was one already");
    while !guests.make_socket(thread, TCP).unwrap() {
        while guests.wait(thread, task) != Waited::Asked {
            wakes.recv().unwrap();
            let mut woken = [0; 4];
            let count = guests.woken(&mut woken);
            assert!(woken[..count].iter().all(|&it| it == task));
        }
    }
    let socket = guests.socket(thread, TCP).unwrap();
    dsx_kernel::links::give_up(socket, false);
}

/// Everything here is on one thread, which stands for one processor of the kernel's: a process that
/// takes the request for a socket and says nothing holds the task that asked, and nothing else goes
/// without that processor. The kill of that task is not held up either.
#[test]
fn nfr5_a_process_that_does_not_answer_for_a_socket_holds_its_own_task_alone() {
    const SILENT: u64 = 7;
    const OTHER: u64 = 8;
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[16 * PAGE, 17 * PAGE]);
    let (wake, wakes) = mpsc::channel();
    let wake = Mutex::new(wake);
    guests.on_wake(Box::new(move || {
        let _ = wake.lock().unwrap().send(());
    }));
    manner.mute.store(1, Ordering::SeqCst);
    manner.calls.store(true, Ordering::SeqCst);
    let (tell, told) = mpsc::channel();
    let (silent, other) = (made[0], made[1]);
    let processor = std::thread::spawn({
        let manner = manner.clone();
        move || {
            assert!(!guests.make_socket(silent.1, TCP).unwrap());
            manner.asked.pass();
            // The task sleeps, however often it looks.
            assert_eq!(guests.wait(silent.1, SILENT), Waited::Kept);
            assert!(!guests.make_socket(silent.1, TCP).unwrap());
            assert_eq!(guests.wait(silent.1, SILENT), Waited::Held);
            // Whoever looks at that task meanwhile is not held up.
            let mut registers: Registers = [0; REGISTERS];
            assert_ne!(guests.registers(silent.1, &mut registers), Told::Held);

            // Another task on the processor: its process makes a socket, and goes on.
            makes_socket(&guests, &wakes, other.1, OTHER);
            guests.bring(17 * PAGE, None);
            let left = guests.run(0, other.1, &mut registers, true, &AtomicU64::new(0));
            assert_eq!(left, Left::Syscall);

            // The first one is killed.
            assert!(guests.unwait(silent.1, SILENT));
            assert!(
                !guests.thread_close(silent.1),
                "the thread is said to be gone while it is at what it was asked"
            );
            tell.send(()).unwrap();
            guests
        }
    });
    let went = told.recv_timeout(SOON);
    // Also when it was held up, for the test to end.
    manner.answers.open();
    let guests = processor.join().unwrap();
    went.expect("the processor waited for a process that does not answer");
    // It says it now, which nobody waits for: it hears that it ends, and wakes nobody.
    manner.over.pass();
    assert_eq!(guests.woken(&mut [0; 4]), 0);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
    guests.close(silent.0, true);
}

/// A process that takes its time is not ended for it: the kernel's task has its socket in the end.
#[test]
fn nfr5_a_process_that_is_slow_to_make_a_socket_is_waited_for() {
    let manner = Arc::new(Manner::default());
    let (guests, made) = guest(&manner, &[16 * PAGE]);
    let (wake, wakes) = mpsc::channel();
    let wake = Mutex::new(wake);
    guests.on_wake(Box::new(move || {
        let _ = wake.lock().unwrap().send(());
    }));
    manner.mute.store(1, Ordering::SeqCst);
    let thread = made[0].1;
    assert!(!guests.make_socket(thread, TCP).unwrap());
    manner.asked.pass();
    assert_eq!(guests.wait(thread, 7), Waited::Kept);
    manner.answers.open();
    wakes.recv_timeout(SOON).expect("nobody was woken");
    let mut woken = [0; 4];
    assert_eq!(guests.woken(&mut woken), 1);
    assert_eq!(woken[0], 7);
    // The interrupt has the task already.
    assert!(!guests.unwait(thread, 7));
    assert_eq!(guests.wait(thread, 7), Waited::Asked);
    assert!(guests.make_socket(thread, TCP).unwrap());
    dsx_kernel::links::give_up(guests.socket(thread, TCP).unwrap(), false);
    assert_eq!(manner.ended.load(Ordering::SeqCst), 0);
    guests.close(made[0].0, true);
}
