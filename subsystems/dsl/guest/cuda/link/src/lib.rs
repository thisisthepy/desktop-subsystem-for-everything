//! How a library of the guest (`libcuda.so.1`, `libnvidia-ml.so.1`) calls the host's.
//!
//! Each thread that calls has a line of its own to the host: a ring in the library's memory,
//! which is lent to the host, and a connection that wakes whoever sleeps
//! ([`dsl_cuda_calls::ring`]). The process has one more connection, which lasts as long as it
//! uses the library: the host's side of the process ends with it, and the host asks over it for
//! functions of the program to be run.
//!
//! How the host is reached is a [`Host`]: `/dev/host-cuda` in the guest (`host.linux.rs`), and
//! the other half itself in a test.

use dsl_cuda_calls::generate::{ERRORS, MORE, OUTPUT, PART, PRINTED};
use dsl_cuda_calls::ring::{Bell, Looks, Producer, Region, Tickets, LONGEST, REGION, REPLY, SPIN};
use dsl_cuda_calls::wire::{Malformed, Reader, Writer};
use dsl_cuda_calls::{environment, Ask, Hello, Library, LineKind, HANDLE};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
#[path = "host.linux.rs"]
mod system;
#[cfg(target_os = "linux")]
pub use system::manager;

mod chosen;
pub use chosen::chosen;

/// How the host is reached.
pub trait Host: Send + Sync {
    /// Makes a connection, on which `hello` and what goes with it was said and which the host
    /// took.
    fn connect(
        &self,
        hello: &[u8; Hello::LEN],
        environment: &[u8],
    ) -> io::Result<Box<dyn Connection>>;
    /// `len` bytes of new memory, zeros, at `near` when nothing is there. Whole blocks of
    /// [`BLOCK`], which begin at one.
    fn map(&self, near: u64, len: usize) -> io::Result<*mut u8>;
    /// # Safety
    ///
    /// The memory is what [`Host::map`] gave, and nobody uses it any more.
    unsafe fn unmap(&self, at: *mut u8, len: usize);
    /// Keeps addresses the device's memory has from being given to anything else of the program.
    fn keep(&self, at: u64, len: usize) -> bool;
    /// Gives back what [`Host::keep`] kept.
    fn release(&self, at: u64, len: usize);
    /// Makes a connection that stands for memory of the GPU, as a file of this process
    /// ([`LineKind::Shared`]), on which `hello` and `name` were said.
    fn hand_over(&self, hello: &[u8; Hello::LEN], name: &[u8; HANDLE]) -> io::Result<i32>;
    /// The name in such a file, which stays there.
    fn handed(&self, file: i32) -> io::Result<[u8; HANDLE]>;
    /// Two words nobody can guess.
    fn chance(&self) -> io::Result<[u64; 2]>;
    /// Has `gone` called in a process that was copied from this one.
    fn copied(&self, gone: extern "C" fn());
    /// Where a line for the person goes.
    fn say(&self, line: &str);
    /// Writes what the program's kernels printed, to its standard error or its standard output.
    fn print(&self, errors: bool, text: &[u8]);
}

/// A connection to the host.
pub trait Connection: Bell + Send + Sync {
    /// Lends the host whole pages of this process.
    fn lend(&self, address: u64, len: u64, key: [u64; 2], read_only: bool) -> io::Result<()>;
    /// Lends the host the part of a file that this process has in its memory at `address`, for it to read
    /// itself, unless that is less than `least` bytes. How many bytes from there on are alike, and whether they are
    /// lent.
    fn lend_file(
        &self,
        address: u64,
        len: u64,
        least: u64,
        key: [u64; 2],
    ) -> io::Result<(u64, bool)>;
    /// Waits for the host's next question.
    fn asked(&self) -> io::Result<Ask>;
    /// Answers it.
    fn answer(&self, answer: u64) -> io::Result<()>;
}

/// What memory is lent in at best: the host has memory in blocks of this size.
pub const BLOCK: usize = 64 << 10;

/// What a library returns for what goes wrong on the way, in its own numbers.
#[derive(Clone, Copy)]
pub struct Errors {
    /// The host's library cannot do it.
    pub unsupported: i32,
    /// The connection to the host ended.
    pub lost: i32,
    /// There never was one.
    pub nothing: i32,
    /// This process was copied from one that used the library.
    pub copied: i32,
}

/// Who runs the functions of the program that the host asks for.
pub type Answer = Arc<dyn Fn(Ask) -> u64 + Send + Sync>;

/// One library's lines to the host.
pub struct Lines {
    library: Library,
    hash: u64,
    errors: Errors,
    /// Calls [`Lines::gone`] or [`Lines::anew`] of these lines.
    gone: extern "C" fn(),
    process: Mutex<Option<Arc<Process>>>,
    /// This process was copied from one that used the library: nothing here works in it.
    copied: AtomicBool,
    /// How often this process was copied from one that used the library and goes on using it.
    anew: AtomicU64,
    /// Grows when what is remembered of memory, and of functions, may be wrong.
    memory: AtomicU64,
    functions: AtomicU64,
    said: Mutex<BTreeSet<String>>,
}

/// What a process has of the host.
pub struct Process {
    pub host: Arc<dyn Host>,
    pub key: [u64; 2],
    connection: Arc<dyn Connection>,
    tickets: Tickets,
    listens: AtomicBool,
    /// [`Lines::copies`] when it was made.
    of: u64,
}

/// A thread's line.
struct Line {
    process: Arc<Process>,
    connection: Box<dyn Connection>,
    producer: Producer,
    memory: *mut u8,
    /// Room for the arguments of the next call.
    writer: Writer,
    looks: Looks,
}

impl Drop for Line {
    fn drop(&mut self) {
        // What was written still has to run; then the host has no use for the ring.
        let _ = self
            .producer
            .reach(&self.connection, SPIN, self.producer.place());
        // SAFETY: this line's own memory, which only it uses. The host, which may have it a
        // little longer, has pages that stay until it lets go.
        unsafe { self.process.host.unmap(self.memory, REGION) };
    }
}

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|held| held.into_inner())
}

/// Which host, for every library here. Set by a test before the first call.
static HOST: Mutex<Option<Arc<dyn Host>>> = Mutex::new(None);

/// Has every library reach `host` from now on.
pub fn reach(host: Arc<dyn Host>) {
    *locked(&HOST) = Some(host);
}

fn host() -> Option<Arc<dyn Host>> {
    #[cfg(target_os = "linux")]
    return Some(Arc::clone(
        locked(&HOST).get_or_insert_with(|| Arc::new(system::Device)),
    ));
    #[cfg(not(target_os = "linux"))]
    locked(&HOST).clone()
}

/// Writes a line for the person, as a program's driver does.
pub fn say(line: &str) {
    if let Some(host) = host() {
        host.say(line);
    }
}

impl Lines {
    pub const fn new(library: Library, hash: u64, errors: Errors, gone: extern "C" fn()) -> Self {
        Self {
            library,
            hash,
            errors,
            gone,
            process: Mutex::new(None),
            copied: AtomicBool::new(false),
            anew: AtomicU64::new(0),
            memory: AtomicU64::new(0),
            functions: AtomicU64::new(0),
            said: Mutex::new(BTreeSet::new()),
        }
    }

    /// The process's own connection, made when there is none.
    pub fn process(&self) -> Result<Arc<Process>, i32> {
        if self.copied.load(Ordering::Relaxed) {
            return Err(self.errors.copied);
        }
        let mut process = locked(&self.process);
        let of = self.copies();
        if let Some(process) = process.as_ref().filter(|process| process.of == of) {
            return Ok(Arc::clone(process));
        }
        let made = || {
            let host = host().ok_or(io::ErrorKind::NotFound)?;
            let key = host.chance()?;
            // The driver's start is the host's, but what it starts with is the program's.
            let environment = match self.library {
                Library::Cuda => environment(|name| {
                    let value = std::env::var_os(name);
                    let value = value.map(|value| value.to_string_lossy().into_owned());
                    chosen::variable(chosen(), name, value)
                }),
                Library::Nvml => Vec::new(),
            };
            let hello = self.hello(LineKind::Process, key, environment.len() as u64);
            let connection = Arc::from(host.connect(&hello, &environment)?);
            host.copied(self.gone);
            io::Result::Ok(Arc::new(Process {
                host,
                key,
                connection,
                tickets: Tickets::new(),
                listens: AtomicBool::new(false),
                of,
            }))
        };
        let made = made().map_err(|_| self.errors.nothing)?;
        Ok(Arc::clone(process.insert(made)))
    }

    fn hello(&self, line: LineKind, key: [u64; 2], more: u64) -> [u8; Hello::LEN] {
        let hello = Hello {
            library: self.library,
            line,
            hash: self.hash,
            key,
        };
        hello.to_bytes(more)
    }

    fn line(&self) -> Result<Line, i32> {
        let process = self.process()?;
        let made = || {
            let memory = process.host.map(0, REGION)?;
            let hello = self.hello(LineKind::Thread, process.key, memory as u64);
            // Over the process's line, which ends when the host does not get the memory.
            let connected = process.host.connect(&hello, &[]).and_then(|connection| {
                let (at, len) = (memory as u64, REGION as u64);
                process.connection.lend(at, len, process.key, false)?;
                Ok(connection)
            });
            match connected {
                Ok(connection) => io::Result::Ok(Line {
                    // SAFETY: new memory of that size, and the line unmaps it when it ends.
                    producer: Producer::new(unsafe { Region::new(memory) }),
                    process: Arc::clone(&process),
                    connection,
                    memory,
                    writer: Writer::default(),
                    looks: Looks::default(),
                }),
                Err(error) => {
                    // SAFETY: made just now.
                    unsafe { process.host.unmap(memory, REGION) };
                    Err(error)
                }
            }
        };
        made().map_err(|_| self.errors.lost)
    }

    /// Calls function `number` of the host's side with what `put` writes, and has `take` read
    /// what it gave back. A call that does not wait returns the error of an earlier one that did
    /// not, if there is one, as the driver itself does.
    pub fn call(
        &'static self,
        number: u32,
        waits: bool,
        forget: u32,
        put: &mut dyn FnMut(&mut Writer),
        take: &mut dyn FnMut(&mut Reader<'_>) -> Result<(), Malformed>,
    ) -> i32 {
        let result = self.with_line(|line| line.call(&self.errors, number, waits, put, take));
        if forget > 0 {
            self.memory.fetch_add(1, Ordering::SeqCst);
        }
        if forget > 1 {
            self.functions.fetch_add(1, Ordering::SeqCst);
        }
        result
    }

    fn with_line(&'static self, call: impl FnOnce(&mut Line) -> i32) -> i32 {
        thread_local! {
            /// This thread's lines, one for each library it called.
            static LINES: RefCell<Vec<(*const Lines, Line)>> = const { RefCell::new(Vec::new()) };
        }
        if self.copied.load(Ordering::Relaxed) {
            return self.errors.copied;
        }
        let mut call = Some(call);
        let done = LINES.try_with(|lines| {
            let mut lines = lines.try_borrow_mut().ok()?;
            let now = self.copies();
            lines.retain(|(of, line)| !std::ptr::eq(*of, self) || line.process.of == now);
            let at = lines.iter().position(|(of, _)| std::ptr::eq(*of, self));
            let at = match at {
                Some(at) => at,
                None => match self.line() {
                    Ok(line) => {
                        lines.push((self, line));
                        lines.len() - 1
                    }
                    Err(error) => return Some(error),
                },
            };
            let call = call.take()?;
            Some(call(&mut lines[at].1))
        });
        match (done, call) {
            (Ok(Some(result)), _) => result,
            // The thread is ending and its line is gone already: a last call has one of its own.
            (_, Some(call)) => match self.line() {
                Ok(mut line) => call(&mut line),
                Err(error) => error,
            },
            _ => self.errors.lost,
        }
    }

    /// A number that is another one once what is remembered of the device's memory may be wrong.
    pub fn memory(&self) -> u64 {
        self.memory.load(Ordering::SeqCst)
    }

    /// As [`Lines::memory`], of functions.
    pub fn functions(&self) -> u64 {
        self.functions.load(Ordering::SeqCst)
    }

    /// The error for a function that is not carried over, which is said once by its name.
    pub fn unsupported(&self, name: &str) -> i32 {
        self.say_once(name, &format!("{name} is not supported in this subsystem"));
        self.errors.unsupported
    }

    /// Says `line` unless something was said about `what` before.
    pub fn say_once(&self, what: &str, line: &str) {
        if locked(&self.said).insert(what.to_owned()) {
            say(line);
        }
    }

    /// Lends the host whole pages of this process.
    pub fn lend(&self, address: u64, len: u64, read_only: bool) -> Result<(), i32> {
        let process = self.process()?;
        let lent = process
            .connection
            .lend(address, len, process.key, read_only);
        lent.map_err(|_| self.errors.lost)
    }

    /// A file that stands for memory of the GPU the host knows by `name`.
    pub fn hand_over(&self, name: &[u8; HANDLE]) -> Result<i32, i32> {
        let process = self.process()?;
        let hello = self.hello(LineKind::Shared, process.key, HANDLE as u64);
        let made = process.host.hand_over(&hello, name);
        made.map_err(|_| self.errors.lost)
    }

    /// The name in such a file, whoever made it.
    pub fn handed(&self, file: i32) -> io::Result<[u8; HANDLE]> {
        let host = host().ok_or(io::ErrorKind::NotFound)?;
        host.handed(file)
    }

    /// Lends the host what this process has of a file ([`Connection::lend_file`]). `None` when no file can be
    /// lent.
    pub fn lend_file(&self, address: u64, len: u64, least: u64) -> Option<(u64, bool)> {
        let process = self.process().ok()?;
        let lent = process
            .connection
            .lend_file(address, len, least, process.key);
        lent.ok().filter(|&(alike, _)| alike > 0 && alike <= len)
    }

    /// From now on `answer` runs what the host asks for, on a thread of its own.
    pub fn listen(&self, answer: impl FnOnce() -> Answer) -> Result<(), i32> {
        let process = self.process()?;
        if process.listens.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let connection = Arc::clone(&process.connection);
        let answer = answer();
        let listener = std::thread::Builder::new().name("dsl-callbacks".into());
        let started = listener.spawn(move || {
            while let Ok(ask) = connection.asked() {
                if connection.answer(answer(ask)).is_err() {
                    break;
                }
            }
        });
        if started.is_err() {
            process.listens.store(false, Ordering::SeqCst);
            return Err(self.errors.lost);
        }
        Ok(())
    }

    /// How often this process was copied from one that used the library and goes on using it.
    pub fn copies(&self) -> u64 {
        self.anew.load(Ordering::SeqCst)
    }

    /// This process was copied from one that used the library, and is another one to the host.
    pub fn anew(&self) {
        self.anew.fetch_add(1, Ordering::SeqCst);
    }

    /// This process was copied from one that used the library, which does not work in it.
    pub fn gone(&self) {
        self.copied.store(true, Ordering::SeqCst);
    }
}

impl Line {
    fn call(
        &mut self,
        errors: &Errors,
        number: u32,
        waits: bool,
        put: &mut dyn FnMut(&mut Writer),
        take: &mut dyn FnMut(&mut Reader<'_>) -> Result<(), Malformed>,
    ) -> i32 {
        self.writer.bytes.clear();
        put(&mut self.writer);
        let done = self.go(errors, number, waits, take);
        // One long call does not keep its room for the thread's life.
        if self.writer.bytes.capacity() > 1 << 20 {
            self.writer = Writer::default();
        }
        done.unwrap_or(errors.lost)
    }

    fn go(
        &mut self,
        errors: &Errors,
        number: u32,
        waits: bool,
        take: &mut dyn FnMut(&mut Reader<'_>) -> Result<(), Malformed>,
    ) -> io::Result<i32> {
        let bell = &self.connection;
        let tickets = &self.process.tickets;
        let mut arguments = &self.writer.bytes[..];
        while let Some((part, rest)) = arguments
            .split_at_checked(LONGEST)
            .filter(|(_, rest)| !rest.is_empty())
        {
            self.producer.push(bell, tickets, PART, false, part)?;
            arguments = rest;
        }
        self.producer
            .push(bell, tickets, number, waits, arguments)?;
        if !waits {
            return Ok(self.producer.failed());
        }
        let malformed = |Malformed| io::Error::from(io::ErrorKind::InvalidData);
        let began = Instant::now();
        let said = self.answered(self.looks.before(number), &mut |bytes| {
            if bytes.is_empty() {
                return Ok(());
            }
            take(&mut Reader::new(bytes)).map_err(malformed)
        })?;
        self.looks.after(number, began.elapsed());
        for which in [OUTPUT, ERRORS] {
            // What the kernels printed is there before the program goes on, as it would be.
            if said & which != 0 {
                let host = Arc::clone(&self.process.host);
                (self.producer).push(
                    &self.connection,
                    &self.process.tickets,
                    PRINTED,
                    true,
                    &which.to_le_bytes(),
                )?;
                self.answered(SPIN, &mut |text| {
                    host.print(which == ERRORS, text);
                    Ok(())
                })?;
            }
        }
        let result = said as i32;
        // The earlier error is said first, unless this call has one of its own.
        Ok(match self.producer.failed() {
            0 => result,
            _ if result != 0 && result != errors.not_ready() => result,
            failed => failed,
        })
    }
}

impl Line {
    /// Waits for the answer of the call that was just written, has `take` read it, and gives its
    /// first word. It looks for as long as `look` before it sleeps.
    fn answered(
        &mut self,
        look: Duration,
        take: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<u64> {
        let malformed = |Malformed| io::Error::from(io::ErrorKind::InvalidData);
        let bell = &self.connection;
        let reply = self.producer.finish(bell, look)?;
        let mut head = Reader::new(&reply[..16]);
        let said = head.word().map_err(malformed)?;
        let len = head.word().map_err(malformed)? as usize;
        if let Some(bytes) = reply[16..].get(..len) {
            take(bytes)?;
            return Ok(said);
        }
        let mut whole = reply[16..].to_vec();
        while whole.len() < len {
            let from = (whole.len() as u64).to_le_bytes();
            (self.producer).push(bell, &self.process.tickets, MORE, true, &from)?;
            let reply = self.producer.finish(bell, look)?;
            let more = (len - whole.len()).min(REPLY);
            whole.extend_from_slice(&reply[..more]);
        }
        take(&whole)?;
        Ok(said)
    }
}

impl Errors {
    /// `CUDA_ERROR_NOT_READY`, which is an answer and no error. NVML has no such thing.
    fn not_ready(&self) -> i32 {
        600
    }
}

/// What a generated function gives a program that asks for it.
#[derive(Clone, Copy)]
pub struct Export(pub *const ());

// SAFETY: the address of a function.
unsafe impl Send for Export {}
// SAFETY: as above.
unsafe impl Sync for Export {}

/// An argument of some bytes that goes by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Bytes<const N: usize>(pub [u8; N]);

/// The number at `at`, and 0 for null.
///
/// # Safety
///
/// `at` is null or can be read.
pub unsafe fn told<T: Copy + Default>(at: *const T) -> T {
    if at.is_null() {
        T::default()
    } else {
        // SAFETY: the caller's contract.
        unsafe { at.read_unaligned() }
    }
}
