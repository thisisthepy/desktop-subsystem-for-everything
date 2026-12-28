//! What is kept of a program of the guest's that ends wrongly: the kernel's process, or the host
//! process of a guest process.
//!
//! The host's program that started the kernel's process ([`Watch`]) can write down what a
//! program was doing (its threads and their stacks) only while the program is still there, and
//! holds what that takes: the program inside its container may write to no folder of the user's.
//! So a program that is about to end wrongly prints one line on its console, which the
//! starter reads anyway, and waits. The starter writes the dump and ends it, with the code the
//! line says. No thread, memory or timer waits for this while nothing goes wrong. The wait ends
//! when the starter is gone too.
//!
//! What the guest prints comes over the same console, so the line begins with a word that only
//! the starter and the program know: the starter makes one for each start and writes it on the
//! program's input, which no guest reads. The starter takes the line out of what it shows. A
//! host process whose memory its guest's code can read (on Linux) has no word: it rings its
//! kernel's process, which says the line for it.
//!
//! A program that cannot say the line (the host ended it, or its stack is broken) leaves the
//! code the host gives it.

#[cfg_attr(windows, path = "crash.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "crash.linux.rs")]
#[cfg_attr(target_os = "macos", path = "crash.macos.rs")]
pub(crate) mod host;

use std::fs::File;
use std::io::{Result, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::contain::Contained;

/// The option of the kernel's program that says the word comes first on its input.
pub const OPTION: &str = "--crash-watch";

/// The word's length on the input.
pub const WORD: usize = 16;

/// The file name's ending of the dumps this host's programs leave through [`Fallen::dump`]. None
/// where the host's own crash reports are what is kept ([`REPORTS`]).
pub const DUMP: Option<&str> = host::DUMP;

/// The folder below the user's home that the host keeps its own reports of ended programs in,
/// where it is what makes them.
pub const REPORTS: Option<&str> = host::REPORTS;

/// What each guest process is started with in its environment, when a starter watches.
const GUESTS: &str = "DSX_CRASH_WATCH";

/// What a line begins with, before the word.
const MARK: &[u8] = b"dsx-crash ";
/// The word as the line has it: two digits for each byte.
const SPELLED: usize = 2 * WORD;
/// More than any line has.
const LINE: usize = 192;

/// The code a program says when it ended itself after a panic it cannot unwind from.
pub const ABORTED: u32 = 134;

/// The word of this program's starter.
static STARTER: OnceLock<[u8; SPELLED]> = OnceLock::new();
/// Whether this is the kernel's process.
static KERNEL: AtomicBool = AtomicBool::new(false);
/// Whether this program said that it ends.
static SAID: AtomicBool = AtomicBool::new(false);

/// A program that said that it cannot go on, and waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fallen {
    /// Whether it is the kernel's process, and not that of a guest process.
    pub kernel: bool,
    /// The process and the thread that said it, by the numbers they know themselves by.
    pub process: u32,
    pub thread: u32,
    /// The code the program ends with.
    pub code: u32,
    /// Where the host's record of the exception is in the program's memory. 0 without one.
    pub exception: u64,
    /// The stack pointer of what went wrong, where that is not the thread's own: a task of the
    /// guest's kernel has its stack in the kernel's memory. 0 without one.
    pub stack: u64,
}

impl Fallen {
    /// The line that says it, in `line`: nothing is taken from the heap, which may be broken.
    fn say<'a>(&self, word: &[u8; SPELLED], line: &'a mut [u8; LINE]) -> &'a [u8] {
        let room = line.len();
        let mut rest = &mut line[..];
        // The line has room for each number's most digits.
        let _ = rest.write_all(b"\n");
        let _ = rest.write_all(MARK);
        let _ = rest.write_all(word);
        let _ = writeln!(
            rest,
            " {} {:x} {:x} {:x} {:x} {:x}",
            if self.kernel { "kernel" } else { "guest" },
            self.process,
            self.thread,
            self.code,
            self.exception,
            self.stack,
        );
        let left = rest.len();
        &line[..room - left]
    }

    /// Reads what follows the word in a line.
    fn read(said: &[u8]) -> Option<Fallen> {
        let mut words = std::str::from_utf8(said).ok()?.split_ascii_whitespace();
        let kernel = match words.next()? {
            "kernel" => true,
            "guest" => false,
            _ => return None,
        };
        let mut number = || u64::from_str_radix(words.next()?, 16).ok();
        let fallen = Fallen {
            kernel,
            process: number()?.try_into().ok()?,
            thread: number()?.try_into().ok()?,
            code: number()?.try_into().ok()?,
            exception: number()?,
            stack: number()?,
        };
        words.next().is_none().then_some(fallen)
    }

    /// Writes what the program was doing into `into`, which is new: its threads, their registers
    /// and their stacks, and no other memory of it. It is one that `kernel` runs, or that program
    /// itself. Only where there is a [`DUMP`].
    pub fn dump(&self, kernel: &Contained, into: &File) -> Result<()> {
        host::dump(self, kernel, into)
    }

    /// Ends the program, which waits.
    pub fn end(&self, kernel: &Contained) -> Result<()> {
        match self.kernel {
            true => kernel.end(),
            false => host::end(self, kernel),
        }
    }
}

fn spell(word: &[u8; WORD]) -> [u8; SPELLED] {
    let digit = |half: u8| b"0123456789abcdef"[usize::from(half)];
    std::array::from_fn(|at| match at % 2 {
        0 => digit(word[at / 2] >> 4),
        _ => digit(word[at / 2] & 15),
    })
}

/// The starter's side: finds the lines among what the programs print.
pub struct Watch {
    word: [u8; WORD],
    /// What each line begins with.
    mark: Vec<u8>,
    /// The end of what was read, when it may be the start of a line.
    held: Vec<u8>,
}

impl Watch {
    /// Watches the program that is given `word`, which must be random and no other start's.
    pub fn new(word: [u8; WORD]) -> Watch {
        let mut mark = MARK.to_vec();
        mark.extend(spell(&word));
        Watch {
            word,
            mark,
            held: Vec::new(),
        }
    }

    /// Writes the word on the program's `input`, before anything else is written there. The
    /// program is started with [`OPTION`].
    pub fn begin(&self, input: &mut File) -> Result<()> {
        input.write_all(&self.word)
    }

    /// Takes the lines out of what the programs `printed`: `show` has the rest, and `fell` each
    /// program that waits.
    pub fn read(
        &mut self,
        printed: &[u8],
        mut show: impl FnMut(&[u8]),
        mut fell: impl FnMut(Fallen),
    ) {
        let mut joined = std::mem::take(&mut self.held);
        let mut text = if joined.is_empty() {
            printed
        } else {
            joined.extend_from_slice(printed);
            &joined[..]
        };
        let mark = &self.mark[..];
        let mut show = |piece: &[u8]| {
            if !piece.is_empty() {
                show(piece);
            }
        };
        loop {
            let Some(at) = text.windows(mark.len()).position(|piece| piece == mark) else {
                // What may be the first part of a line waits for the rest.
                let held = (1..mark.len().min(text.len() + 1))
                    .rev()
                    .find(|&len| text.ends_with(&mark[..len]))
                    .unwrap_or(0);
                let (whole, part) = text.split_at(text.len() - held);
                show(whole);
                self.held = part.to_vec();
                return;
            };
            show(&text[..at]);
            let line = &text[at..];
            match line.iter().position(|&byte| byte == b'\n') {
                Some(end) => {
                    if let Some(fallen) = Fallen::read(&line[mark.len()..end]) {
                        fell(fallen);
                    }
                    text = &line[end + 1..];
                }
                None if line.len() < LINE => {
                    self.held = line.to_vec();
                    return;
                }
                // No line is as long: the word is still not shown.
                None => text = &line[mark.len()..],
            }
        }
    }

    /// What was held back for a line that did not come, once the programs print no more.
    pub fn rest(&mut self) -> Vec<u8> {
        let held = std::mem::take(&mut self.held);
        match held.starts_with(&self.mark) {
            // The word is nobody's to see.
            true => Vec::new(),
            false => held,
        }
    }
}

/// Reads the starter's word from `input`, and has this process, the kernel's, say when it ends
/// wrongly from now on.
pub(crate) fn follow(mut input: impl std::io::Read) -> Result<()> {
    let mut word = [0; WORD];
    input.read_exact(&mut word)?;
    let _ = STARTER.set(spell(&word));
    word.fill(0);
    KERNEL.store(true, Ordering::Relaxed);
    host::follow();
    hear_panics();
    Ok(())
}

/// What the kernel's process gives each guest process in its environment, when a starter
/// watches.
pub(crate) fn for_guests() -> Option<(&'static str, &'static str)> {
    let word = STARTER.get()?;
    // The word is of digits.
    let word = std::str::from_utf8(word).ok()?;
    Some((GUESTS, host::for_guests(word)))
}

/// Has this process, that of a guest process, say when it ends wrongly from now on, if its
/// kernel's process gave it [`for_guests`]. Nothing else has read the environment yet, and no
/// thread but this one runs.
pub(crate) fn follow_kernel() {
    if let Some(given) = std::env::var_os(GUESTS) {
        std::env::remove_var(GUESTS);
        host::follow_kernel(given.as_encoded_bytes());
        hear_panics();
    }
}

/// Has a panic of any thread end this process, that of a guest process, and be said as every wrong
/// end of it. The kernel's side waits for the threads of the host's program in it: one that is gone
/// answers nobody, and only the process's end tells whoever waits that no answer comes. What the
/// threads share may be half done besides. After [`follow_kernel`].
pub(crate) fn end_with_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        before(panic);
        leave(ABORTED as i32)
    }));
}

/// Has a panic that ends the process be said. One that ends only its thread is not the end of the
/// kernel's process; it is that of a guest's ([`end_with_panics`]).
fn hear_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        before(panic);
        let said = panic.payload().downcast_ref::<&str>();
        // What Rust says as it gives up unwinding, right before it aborts.
        let aborts = said.is_some_and(|said| said.starts_with("panic in a "));
        // A panic of the first thread ends the program.
        if aborts || std::thread::current().name() == Some("main") {
            fall(ABORTED, 0, 0);
        }
    }));
}

/// Says that this process ends with `code`, and why, and waits to be ended: it does not come
/// back. Without a starter that watches it does nothing. It takes nothing from the heap and no
/// lock, so a handler of a fault may call it.
pub(crate) fn fall(code: u32, exception: u64, stack: u64) {
    let Some(word) = STARTER.get() else {
        return host::fall_unsaid();
    };
    // Another thread that falls meanwhile waits with the first.
    if !SAID.swap(true, Ordering::AcqRel) {
        say(
            word,
            &Fallen {
                kernel: KERNEL.load(Ordering::Relaxed),
                process: std::process::id(),
                thread: host::thread(),
                code,
                exception,
                stack,
            },
        );
    }
    host::wait(code)
}

/// Has the starter write down what the threads of the guest process `process` are at and end it, which does not
/// do as it was asked and says nothing itself. `false` without a starter that watches: nothing is done then.
#[cfg(all(windows, feature = "settle-dump"))]
pub(crate) fn fell_silent(process: u32) -> bool {
    let Some(word) = STARTER.get() else {
        return false;
    };
    say(
        word,
        &Fallen {
            kernel: false,
            process,
            thread: 0,
            code: ABORTED,
            exception: 0,
            stack: 0,
        },
    );
    true
}

/// Prints the line of `fallen`, at once and whole.
fn say(word: &[u8; SPELLED], fallen: &Fallen) {
    let mut line = [0; LINE];
    host::print(fallen.say(word, &mut line));
    // The dump has this stack: the word does not go into it.
    line.fill(0);
    std::hint::black_box(&line);
}

/// Ends this process with `code`, after [`fall`].
pub(crate) fn leave(code: i32) -> ! {
    fall(code as u32, 0, 0);
    crate::ended::now(code)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Held while a test starts a program with the standard library's `Command`, which on Windows
    /// hands on every handle that can be inherited then: another test's too, unless that test
    /// holds this while it has some.
    pub(crate) static STARTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const FALLEN: Fallen = Fallen {
        kernel: true,
        process: 0x1a2b,
        thread: u32::MAX,
        code: 0xC000_0005,
        exception: u64::MAX,
        stack: 0x7fff_0000_1000,
    };

    fn line(word: u8, fallen: &Fallen) -> Vec<u8> {
        let mut line = [0; LINE];
        fallen.say(&spell(&[word; WORD]), &mut line).to_vec()
    }

    /// What a watch with the word `7` shows and hears of `pieces`.
    fn read(pieces: &[&[u8]]) -> (Vec<u8>, Vec<Fallen>) {
        let mut watch = Watch::new([7; WORD]);
        let (mut shown, mut fallen) = (Vec::new(), Vec::new());
        for piece in pieces {
            watch.read(
                piece,
                |text| shown.extend_from_slice(text),
                |one| fallen.push(one),
            );
        }
        shown.extend(watch.rest());
        (shown, fallen)
    }

    #[test]
    fn fr21_a_program_that_ends_wrongly_is_heard_and_its_line_is_not_shown() {
        let mut printed = b"before".to_vec();
        printed.extend(line(7, &FALLEN));
        printed.extend(b"after\n");
        let whole = read(&[&printed]);
        assert_eq!(whole, (b"before\nafter\n".to_vec(), vec![FALLEN]));
        // Wherever the pieces are cut.
        for at in 0..printed.len() {
            assert_eq!(read(&[&printed[..at], &printed[at..]]), whole, "{at}");
        }
        let bytes: Vec<&[u8]> = printed.chunks(1).collect();
        assert_eq!(read(&bytes), whole);
    }

    #[test]
    fn fr21_a_guest_that_does_not_know_the_word_asks_for_nothing() {
        let mut printed = line(8, &FALLEN);
        printed.extend(b"dsx-crash kernel 1 1 1 1 1\ndsx-cr");
        assert_eq!(read(&[&printed]), (printed.clone(), Vec::new()));
        // Nor is the word shown when what follows it says nothing.
        let mut cut = line(7, &FALLEN);
        cut.truncate(cut.len() - 1);
        assert_eq!(read(&[&cut]).0, b"\n");
        let mut long = cut.clone();
        long.extend([b'x'; LINE]);
        let (shown, fallen) = read(&[&long]);
        assert!(fallen.is_empty());
        let word = spell(&[7; WORD]);
        assert!(!shown.windows(word.len()).any(|piece| piece == word));
    }

    /// What the test below starts this program again for: a thread that is not the first panics,
    /// and nothing else ends the program before its input's end.
    #[test]
    #[ignore = "nfr5_a_panic_of_any_thread_ends_a_guest_process starts it"]
    fn panics_on_a_thread() {
        end_with_panics();
        let fell = std::thread::spawn(|| panic!("a thread that the kernel's side waits for"));
        assert!(fell.join().is_err());
        let _ = std::io::read_to_string(std::io::stdin());
    }

    #[test]
    fn nfr5_a_panic_of_any_thread_ends_a_guest_process() {
        let starts = STARTS.lock().unwrap_or_else(|held| held.into_inner());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::panics_on_a_thread", "--ignored"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        drop(starts);
        let input = child.stdin.take();
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || tell.send(child.wait().unwrap().code()));
        let ended = told.recv_timeout(std::time::Duration::from_secs(20));
        // It ends with this at the latest.
        drop(input);
        assert_eq!(
            ended,
            Ok(Some(ABORTED as i32)),
            "the process lived on without one of its threads"
        );
    }

    #[test]
    fn fr21_a_line_has_room_for_every_number() {
        let most = Fallen {
            kernel: true,
            process: u32::MAX,
            thread: u32::MAX,
            code: u32::MAX,
            exception: u64::MAX,
            stack: u64::MAX,
        };
        assert_eq!(read(&[&line(7, &most)]).1, [most]);
    }
}
