//! The container on macOS: the host's sandbox, with a profile made for each program started in
//! it. The profile denies everything the container was not let into: the user's files but the
//! folders admitted, every Mach service but those a guest's processes need, and the processes of
//! the host but the container's own. The sandbox is taken on in the started program before it
//! runs anything of its own, and every program it starts inherits it, as the host does for any
//! sandboxed program.
//!
//! The guest is kept from the host's own services ([`dsx_kernel::guard`]). Every connection and
//! datagram of the guest's is made by the kernel's process, or by who asks for the way to a
//! proxy for a guest process ([`crate::answers`]), and they ask the guard before each. The sandbox stands behind that for a process that
//! no longer does as it was written, as far as its language goes. It names an address as
//! `localhost` or as any, never one of the host's others, and it cannot tell an answer to a
//! datagram from a question. So it refuses connections (TCP) to the host's loopback, and every
//! Unix socket of the host's but the resolver's and those the container was let connect to. A
//! guest process has the same sandbox as the kernel's: it inherits it, and the host lets no
//! process in a sandbox take on another.
//!
//! A sandbox's profile stays as it was when the program started. A folder the container is let
//! into after that is given as the host's own extension of a sandbox: this process has the host
//! make one, and hands its words to the program over a socket that only the two have
//! ([`Admission`]). A folder below the one whose folders come and go ([`Container::comes_and_goes`])
//! is given so from the start, as what the profile says could not be taken back. The program takes the extension on, and lets go of it when told to, so the
//! folders a user shares and stops sharing are open to it only meanwhile. Only the program
//! itself can let go of one, and what it holds open of the folder stays open. The programs it
//! starts do not get the extension: the kernel's process opens every file of the host's itself.
//!
//! The host keeps no container by name: a sandbox is a program's own and goes with it. So a
//! container is the folders it was let into, and nothing is left to forget when it goes.

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::fs::File;
use std::io::{Error, ErrorKind, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Right {
    None,
    Read,
    Write,
}

/// The environment's word to a program started in a container that it is: it then ends with
/// the program that started it ([`follow_starter`]).
const INSIDE: &str = "DSX_CONTAINED";

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> i32;
    fn sandbox_free_error(error: *mut c_char);
    /// Words that let who takes them on do what `class` names with `path`, to be freed; null when
    /// the host refuses.
    fn sandbox_extension_issue_file(
        class: *const c_char,
        path: *const c_char,
        flags: u32,
    ) -> *mut c_char;
    /// Takes such words on: a number to let go of them by, or -1.
    fn sandbox_extension_consume(words: *const c_char) -> i64;
    fn sandbox_extension_release(taken: i64) -> i32;
}

/// The host's extensions that let a program read, and also write, the folder they are of.
const READS: &CStr = c"com.apple.app-sandbox.read";
const WRITES: &CStr = c"com.apple.app-sandbox.read-write";

/// The environment's word to a program started in a container of the descriptor it is told on
/// what it is let into and out of from then on, and of how many words there it waits for before
/// anything else: `<descriptor>:<words>`.
const TOLD: &str = "DSX_CONTAINED_TOLD";

/// What the program answers to a word once it has done what it says, or the host did not let it.
const DONE: u8 = b'.';
const REFUSED: u8 = b'!';

/// This process's side of telling a running program what it is let into: a socket whose other end
/// the program alone has.
struct Admission {
    socket: Mutex<Telling>,
    /// What its profile lets it into, which it stays in until it ends.
    profile: Vec<PathBuf>,
}

struct Telling {
    socket: File,
    /// How many words are not answered yet, as far as was looked.
    unanswered: usize,
}

impl Telling {
    /// Takes the answers that came, or with `wait` all that are to come: what the last one says.
    fn answers(&mut self, wait: bool) -> Result<Option<u8>> {
        let mut last = None;
        let mut bytes = [0u8; 64];
        while self.unanswered > 0 {
            // SAFETY: this frame's own bytes, and a socket that is kept.
            let read = unsafe {
                libc::recv(
                    self.socket.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                    if wait { 0 } else { libc::MSG_DONTWAIT },
                )
            };
            match read {
                1.. => {
                    last = Some(bytes[read as usize - 1]);
                    self.unanswered = self.unanswered.saturating_sub(read as usize);
                }
                0 => return Err(ErrorKind::BrokenPipe.into()),
                _ => match Error::last_os_error() {
                    why if why.kind() == ErrorKind::Interrupted => {}
                    why if why.kind() == ErrorKind::WouldBlock => break,
                    why => return Err(why),
                },
            }
        }
        Ok(last)
    }
}

impl Admission {
    /// Writes one word: what to do, a folder, and the host's words for it. With `wait` it is done
    /// when this returns.
    fn say(&self, what: u8, folder: &Path, words: &[u8], wait: bool) -> Result<()> {
        let word = word(what, folder.as_os_str().as_bytes(), words);
        let mut telling = held(&self.socket);
        // Nobody waited for these, and they are not to fill the socket.
        telling.answers(false)?;
        telling.socket.write_all(&word)?;
        telling.unanswered += 1;
        if wait && telling.answers(true)? == Some(REFUSED) {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "the host did not let the program into the folder",
            ));
        }
        Ok(())
    }

    fn let_in(&self, folder: &Path, right: Right, wait: bool) -> Result<()> {
        let class = match right {
            Right::None if self.profile.iter().any(|known| known == folder) => {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "the program was started with the folder, which stays open to it until it ends",
                ));
            }
            Right::None => return self.say(OUT, folder, &[], wait),
            Right::Read => READS,
            Right::Write => WRITES,
        };
        let path = CString::new(folder.as_os_str().as_bytes())?;
        // SAFETY: two strings that end in zero.
        let issued = unsafe { sandbox_extension_issue_file(class.as_ptr(), path.as_ptr(), 0) };
        if issued.is_null() {
            return Err(Error::last_os_error());
        }
        // SAFETY: a string the host made, copied and then freed once.
        let words = unsafe {
            let words = CStr::from_ptr(issued).to_bytes().to_vec();
            libc::free(issued.cast());
            words
        };
        self.say(IN, folder, &words, wait)
    }
}

const IN: u8 = b'+';
const OUT: u8 = b'-';

/// One word of [`Admission`]: what to do, and the lengths of the two parts that follow.
fn word(what: u8, folder: &[u8], words: &[u8]) -> Vec<u8> {
    let mut word = vec![what];
    for part in [folder, words] {
        word.extend((part.len() as u32).to_le_bytes());
    }
    word.extend(folder);
    word.extend(words);
    word
}

/// The first whole word of `came` as what to do, the folder and the host's words for it, and how
/// long it is. `None` until the rest comes.
fn first_word(came: &[u8]) -> Option<(u8, &[u8], &[u8], usize)> {
    let length = |at: usize| {
        let bytes = came.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
    };
    let (folder, words) = (length(1)?, length(5)?);
    let middle = 9usize.checked_add(folder)?;
    let end = middle.checked_add(words)?;
    Some((
        *came.first()?,
        came.get(9..middle)?,
        came.get(middle..end)?,
        end,
    ))
}

/// The program's side: what it was let into since it started, by folder.
#[derive(Default)]
struct Admitted {
    came: Vec<u8>,
    taken: HashMap<Vec<u8>, i64>,
}

impl Admitted {
    /// Does what the whole words of what came say, and gives the answer to each.
    fn hear(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut answers = Vec::new();
        self.came.extend(bytes);
        while let Some((what, folder, words, length)) = first_word(&self.came) {
            // The new one first, so a folder that is let in again is never out meanwhile.
            let new = (what == IN).then(|| {
                let words = CString::new(words).unwrap_or_default();
                // SAFETY: a string that ends in zero.
                unsafe { sandbox_extension_consume(words.as_ptr()) }
            });
            let folder = folder.to_vec();
            self.came.drain(..length);
            if new.is_some_and(|new| new < 0) {
                eprintln!(
                    "the host did not let this program into {}: {}",
                    String::from_utf8_lossy(&folder),
                    Error::last_os_error()
                );
            }
            let old = match new.filter(|new| *new >= 0) {
                Some(new) => self.taken.insert(folder, new),
                None => self.taken.remove(&folder),
            };
            if let Some(old) = old {
                // SAFETY: a number the host gave, let go of once.
                unsafe { sandbox_extension_release(old) };
            }
            let refused = new.is_some_and(|new| new < 0);
            answers.push(if refused { REFUSED } else { DONE });
        }
        answers
    }

    /// Reads what came on `fd` once and answers it: how many words that were, or `None` at the end.
    fn hear_from(&mut self, fd: RawFd) -> Result<Option<usize>> {
        let mut bytes = [0u8; 1024];
        // SAFETY: this frame's own bytes, and a descriptor that is kept while it is heard.
        let read = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
        match read {
            1.. => {
                let answers = self.hear(&bytes[..read as usize]);
                // One nobody takes is no more than that: whoever waits for it is there.
                // SAFETY: bytes of this frame's, and the same descriptor.
                unsafe { libc::write(fd, answers.as_ptr().cast(), answers.len()) };
                Ok(Some(answers.len()))
            }
            0 => Ok(None),
            _ => Err(Error::last_os_error()),
        }
    }
}

/// Follows what this program is let into from now on, on the loop that hears its other
/// descriptors: no thread waits for it alone.
fn follow_admission() -> Result<()> {
    let Some(told) = std::env::var_os(TOLD) else {
        return Ok(());
    };
    // No program this one starts is told: the descriptor is this process's alone.
    std::env::remove_var(TOLD);
    let (fd, first): (RawFd, usize) = (told.to_str())
        .and_then(|told| told.split_once(':'))
        .and_then(|(fd, first)| Some((fd.parse().ok()?, first.parse().ok()?)))
        .ok_or(ErrorKind::InvalidInput)?;
    // SAFETY: a plain call on a descriptor the program was started with for this, and that nothing
    // else of it knows.
    let told = unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let mut admitted = Admitted::default();
    // The folders of the start are this program's before it goes on.
    let mut heard = 0;
    while heard < first {
        match admitted.hear_from(fd) {
            Ok(Some(words)) => heard += words,
            Ok(None) => return Err(ErrorKind::UnexpectedEof.into()),
            Err(why) if why.kind() == ErrorKind::Interrupted => {}
            Err(why) => return Err(why),
        }
    }
    // SAFETY: a plain call on this program's own descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(Error::last_os_error());
    }
    let hearing = dsx_kernel::links::hear(told, move |fd| loop {
        match admitted.hear_from(fd) {
            Ok(Some(_)) => {}
            // Whoever started this program went, and this program goes too.
            Ok(None) => return false,
            Err(why) => match why.kind() {
                ErrorKind::Interrupted => {}
                ErrorKind::WouldBlock => return true,
                _ => return false,
            },
        }
    })?;
    // It is heard for as long as the process lasts.
    std::mem::forget(hearing);
    Ok(())
}

pub(crate) struct Container {
    folders: Mutex<Vec<(PathBuf, Right)>>,
    /// The Unix sockets, or the folders of them, that programs inside may connect to.
    sockets: Mutex<Vec<PathBuf>>,
    /// The programs started in it that run, which are told of each folder from then on.
    running: Mutex<Vec<Weak<Admission>>>,
    /// The folder below which they come and go.
    above: Mutex<Option<PathBuf>>,
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|held| held.into_inner())
}

/// A path as the profile's language writes a string.
fn quoted(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for letter in text.chars() {
        if matches!(letter, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(letter);
    }
    quoted.push('"');
    quoted
}

/// The profile of a container let into `folders`, whose programs may connect to `sockets`. Of two
/// rules for one thing the later holds.
fn profile(folders: &[(PathBuf, Right)], sockets: &[PathBuf]) -> String {
    let mut text = String::from(
        "(version 1)\n\
         (deny default)\n\
         (import \"system.sb\")\n\
         (allow process-fork)\n\
         (allow signal (target children))\n\
         (allow process-info* (target children))\n\
         (allow process-info-pidinfo)\n\
         (allow system-sched)\n\
         (allow sysctl-read)\n\
         (allow ipc-posix-shm*)\n\
         (allow network*)\n\
         ; Nothing inside connects to the host's own services, but to its resolver.\n\
         (deny network-outbound (remote tcp \"localhost:*\"))\n\
         (allow network-outbound (remote tcp \"localhost:53\"))\n\
         (deny network-outbound (remote unix-socket))\n\
         (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n\
         (allow system-socket)\n\
         ; The kernel's process checks in its own port, which each guest process looks up to\n\
         ; be given the kernel's memory.\n\
         (allow mach-register (global-name-prefix \"org.thisisthepy.dsx.kernel.\"))\n\
         (allow mach-lookup\n\
           (global-name-prefix \"org.thisisthepy.dsx.kernel.\")\n\
           ; getaddrinfo answers the guest's names through mDNSResponder, under either name\n\
           ; the system gives it.\n\
           (global-name \"com.apple.mDNSResponder\")\n\
           (global-name \"com.apple.dnssd.service\")\n\
           ; res_query reads the host's resolver settings from configd's DNS service.\n\
           (global-name \"com.apple.SystemConfiguration.DNSConfiguration\")\n\
           ; A program's way to a destination comes from the host's proxy settings, which\n\
           ; configd keeps.\n\
           (global-name \"com.apple.SystemConfiguration.configd\"))\n\
         (allow file-read-metadata)\n\
         (allow file-read* file-write-data (literal \"/dev/null\") (literal \"/dev/random\") \
          (literal \"/dev/urandom\"))\n\
         ; What the program is let into while it runs.\n\
         (allow file-read* (extension \"com.apple.app-sandbox.read\"))\n\
         (allow file-read* file-write* (extension \"com.apple.app-sandbox.read-write\"))\n",
    );
    for place in sockets {
        let at = quoted(place);
        text.push_str(&format!("(allow network-outbound (subpath {at}))\n"));
    }
    for (folder, right) in folders {
        let at = quoted(folder);
        match right {
            Right::None => {}
            Right::Read => {
                text.push_str(&format!("(allow file-read* process-exec (subpath {at}))\n"));
            }
            Right::Write => {
                text.push_str(&format!("(allow file-read* (subpath {at}))\n"));
                // Below the folder, not the folder itself, which stays.
                text.push_str(&format!(
                    "(allow file-write* (require-all (subpath {at}) \
                     (require-not (literal {at}))))\n"
                ));
            }
        }
    }
    text
}

impl Container {
    pub(crate) fn open(_name: &str) -> Result<Self> {
        Ok(Container {
            folders: Mutex::new(Vec::new()),
            sockets: Mutex::new(Vec::new()),
            running: Mutex::new(Vec::new()),
            above: Mutex::new(None),
        })
    }

    pub(crate) fn open_for(name: &str, user: &str) -> Result<Self> {
        let named = CString::new(user).map_err(|_| ErrorKind::InvalidInput)?;
        // SAFETY: a name that ends in zero; the record is the host's and read at once.
        let entry = unsafe { libc::getpwnam(named.as_ptr()) };
        if entry.is_null() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "the host knows no such user",
            ));
        }
        // SAFETY: a record the call returned, read before any other such call.
        let uid = unsafe { (*entry).pw_uid };
        // SAFETY: plain queries.
        if uid != unsafe { libc::getuid() } {
            // Programs start as this process's user only: another's would need the host's
            // administrator, which the kernel's process never is.
            return Err(ErrorKind::PermissionDenied.into());
        }
        Self::open(name)
    }

    /// A sandbox goes with its programs: there is nothing to forget.
    pub(crate) fn remove(_name: &str) -> Result<()> {
        Ok(())
    }

    pub(crate) fn leave(&self, name: &str) -> Result<()> {
        Self::remove(name)
    }

    /// Who is let in is of this container alone, whatever others of its name were let into.
    pub(crate) fn dismiss(&self, folder: &Path) -> Result<()> {
        self.expel(folder)
    }

    pub(crate) fn expel(&self, folder: &Path) -> Result<()> {
        self.admit(folder, Right::None)
    }

    /// What the host sees a program inside as: the user it runs as.
    pub(crate) fn identity(_name: &str) -> Result<String> {
        // SAFETY: a plain query.
        Ok(unsafe { libc::getuid() }.to_string())
    }

    pub(crate) fn comes_and_goes(&self, above: &Path) -> Result<()> {
        *held(&self.above) = Some(std::fs::canonicalize(above)?);
        Ok(())
    }

    pub(crate) fn admit(&self, folder: &Path, right: Right) -> Result<()> {
        self.tell(folder, right, false)
    }

    pub(crate) fn let_in_now(&self, folder: &Path) -> Result<()> {
        self.tell(folder, Right::Write, true)
    }

    pub(crate) fn let_out_now(&self, folder: &Path) -> Result<()> {
        match self.tell(folder, Right::None, true) {
            // One of the start, which its programs keep until they end.
            Err(why) if why.kind() == ErrorKind::Unsupported => Ok(()),
            told => told,
        }
    }

    fn tell(&self, folder: &Path, right: Right, wait: bool) -> Result<()> {
        let folder = std::fs::canonicalize(folder)?;
        // Held while the running programs are told, so one that starts meanwhile has it either way.
        let mut folders = held(&self.folders);
        folders.retain(|(known, _)| *known != folder);
        if right != Right::None {
            folders.push((folder.clone(), right));
        }
        let mut running = held(&self.running);
        running.retain(|program| program.strong_count() > 0);
        // Every one is told, also after one that could not be.
        let mut done = Ok(());
        for program in running.iter().filter_map(Weak::upgrade) {
            match program.let_in(&folder, right, wait) {
                // It ended, and its sandbox with it.
                Err(why) if why.kind() == ErrorKind::BrokenPipe => {}
                told => done = done.and(told),
            }
        }
        done
    }

    pub(crate) fn admit_connecting(&self, place: &Path) -> Result<()> {
        // The host knows a socket by its folder's real path; the socket itself may come later.
        let place = match (
            std::fs::canonicalize(place),
            place.parent(),
            place.file_name(),
        ) {
            (Ok(place), _, _) => place,
            (Err(_), Some(folder), Some(name)) => std::fs::canonicalize(folder)?.join(name),
            (Err(why), _, _) => return Err(why),
        };
        let mut sockets = self.sockets.lock().unwrap_or_else(|held| held.into_inner());
        if !sockets.contains(&place) {
            sockets.push(place);
        }
        Ok(())
    }

    /// The kernel's process gives a guest's threads their breakpoints itself here.
    pub(crate) fn guests_run(&self, _program: &Path) -> Result<()> {
        Ok(())
    }

    pub(crate) fn start(
        &self,
        program: &Path,
        arguments: &[&str],
        io: Option<(&File, &File)>,
    ) -> Result<Contained> {
        // Held until the program is among those that are told, so no folder passes it by.
        let folders = held(&self.folders);
        let sockets = (self.sockets.lock())
            .unwrap_or_else(|held| held.into_inner())
            .clone();
        let above = held(&self.above).clone();
        let (goes, stays): (Vec<_>, Vec<_>) = (folders.iter().cloned()).partition(|(folder, _)| {
            above
                .as_ref()
                .is_some_and(|above| folder.starts_with(above))
        });
        let profile =
            CString::new(profile(&stays, &sockets)).map_err(|_| ErrorKind::InvalidInput)?;
        let mut command = Command::new(program);
        let (told, tells) = pair()?;
        let fd = told.as_raw_fd();
        command
            .args(arguments)
            .env(INSIDE, "1")
            .env(TOLD, format!("{fd}:{}", goes.len()));
        if let Some((input, output)) = io {
            command
                .stdin(Stdio::from(input.try_clone()?))
                .stdout(Stdio::from(output.try_clone()?))
                .stderr(Stdio::from(output.try_clone()?));
        }
        // SAFETY: between fork and exec the child takes on the sandbox, from a profile made
        // before the fork, keeps the pipe it is told on, and runs nothing else.
        unsafe {
            command.pre_exec(move || {
                let mut error = std::ptr::null_mut();
                if sandbox_init(profile.as_ptr(), 0, &mut error) != 0 {
                    if !error.is_null() {
                        sandbox_free_error(error);
                    }
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        "the host refused the container's sandbox",
                    ));
                }
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(Error::last_os_error());
                }
                Ok(())
            })
        };
        let child = command.spawn()?;
        let admission = Arc::new(Admission {
            socket: Mutex::new(Telling {
                socket: File::from(tells),
                unanswered: 0,
            }),
            profile: stays.into_iter().map(|(folder, _)| folder).collect(),
        });
        let contained = Contained {
            _admission: Arc::clone(&admission),
            id: child.id(),
            ended: Mutex::new(None),
        };
        for (folder, right) in &goes {
            match admission.let_in(folder, *right, false) {
                // It ended already, and says why itself.
                Err(why) if why.kind() == ErrorKind::BrokenPipe => break,
                told => told?,
            }
        }
        held(&self.running).push(Arc::downgrade(&admission));
        Ok(contained)
    }
}

/// The two ends of a socket, which no program started later has.
fn pair() -> Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: room for the two descriptors.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, ends.as_mut_ptr()) } != 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: both were just made and nothing else holds them.
    let ends = unsafe { ends.map(|end| OwnedFd::from_raw_fd(end)) };
    for end in &ends {
        // SAFETY: a descriptor of this process's.
        if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(Error::last_os_error());
        }
    }
    let [theirs, ours] = ends;
    Ok((theirs, ours))
}

/// Whether this process was started in a container, or by a program that was.
pub(crate) fn contained() -> bool {
    std::env::var_os(INSIDE).is_some()
}

/// Ends this process when the program that started it in a container ends, from a thread that
/// waits for the host's word alone, and follows what the container is let into meanwhile. A program
/// not started in one is left as it is.
pub(crate) fn follow_starter() -> Result<()> {
    if !contained() {
        return Ok(());
    }
    follow_admission()?;
    crate::tie::follow_parent()
}

/// A program running inside a container, by its process id. It is this process's child, and not
/// waited for until [`Contained::wait`], so the id is no other process's meanwhile.
pub(crate) struct Contained {
    /// Kept as long as the program, so the container can tell it more.
    _admission: Arc<Admission>,
    id: u32,
    ended: Mutex<Option<u32>>,
}

impl Contained {
    pub(crate) fn wait(&self) -> Result<u32> {
        let mut ended = self.ended.lock().unwrap_or_else(|held| held.into_inner());
        if let Some(code) = *ended {
            return Ok(code);
        }
        let mut status = 0;
        loop {
            // SAFETY: plain values and this frame's own word.
            if unsafe { libc::waitpid(self.id as libc::pid_t, &mut status, 0) } >= 0 {
                break;
            }
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
        // A program ended by a signal ends with 128 and the signal, as a shell says it.
        let code = if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status) as u32
        } else {
            128 + libc::WTERMSIG(status) as u32
        };
        *ended = Some(code);
        Ok(code)
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn end(&self) -> Result<()> {
        if self.ended.try_lock().is_ok_and(|ended| ended.is_some()) {
            return Ok(());
        }
        // SAFETY: plain values; the id names the child alone until it is waited for.
        if unsafe { libc::kill(self.id as libc::pid_t, libc::SIGKILL) } != 0 {
            let error = Error::last_os_error();
            // One that has ended already is ended.
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        Ok(())
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        let _ = self.end();
        let _ = self.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr48_a_container_on_macos_is_let_into_its_folders_alone() {
        let text = profile(
            &[
                (PathBuf::from("/Applications/DSA.app"), Right::Read),
                (PathBuf::from("/Users/a/Library/DSA \"data\""), Right::Write),
            ],
            &[],
        );
        assert!(text.starts_with("(version 1)\n(deny default)\n"));
        assert!(
            text.contains("(allow file-read* process-exec (subpath \"/Applications/DSA.app\"))")
        );
        assert!(text.contains("(subpath \"/Users/a/Library/DSA \\\"data\\\"\")"));
        assert!(!text.contains("(allow file-write* (subpath \"/Applications"));
    }

    #[test]
    fn fr28_the_macos_sandbox_stands_behind_the_guard() {
        let folder = (PathBuf::from("/Users/a/Documents"), Right::Write);
        let text = profile(&[folder], &[PathBuf::from("/Users/a/DSA/vsock")]);
        let at = |rule: &str| text.find(rule).unwrap_or_else(|| panic!("no {rule}"));
        // The later rule holds.
        let open = at("(allow network*)");
        let loopback = at("(deny network-outbound (remote tcp \"localhost:*\"))");
        let resolver = at("(allow network-outbound (remote tcp \"localhost:53\"))");
        assert!(open < loopback && loopback < resolver);
        let sockets = at("(deny network-outbound (remote unix-socket))");
        assert!(open < sockets);
        assert!(sockets < at("(allow network-outbound (subpath \"/Users/a/DSA/vsock\"))"));
        assert!(sockets < at("(literal \"/private/var/run/mDNSResponder\")"));
        // A folder the guest shares is not one whose sockets it may connect to.
        assert!(!text.contains("(allow network-outbound (subpath \"/Users/a/Documents\"))"));
    }

    #[test]
    fn fr52_the_macos_container_looks_up_only_the_services_the_kernel_uses() {
        let text = profile(&[], &[]);
        let names: Vec<&str> = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("(global-name \""))
            .map(|rest| rest.split('"').next().unwrap_or(rest))
            .collect();
        assert_eq!(
            names,
            [
                "com.apple.mDNSResponder",
                "com.apple.dnssd.service",
                "com.apple.SystemConfiguration.DNSConfiguration",
                "com.apple.SystemConfiguration.configd"
            ]
        );
        assert!(!text.contains("(allow mach-lookup)"));
    }
}
