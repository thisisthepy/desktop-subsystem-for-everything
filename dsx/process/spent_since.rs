//! Where the time of the guest's threads went between two questions, for a kernel made to be
//! tested (the feature `settle-dump`).
//!
//! Every thread counts in its channel ([`dsx_syscall::channel::counts`]), and here is what each
//! had counted when it was asked before. So whoever wants to know what one tap costs asks once,
//! taps, and asks again: what is said then is the tap's, and what ran beside it.
//!
//! The guest asks as well, with a line in its kernel's messages ([`Marks`]): how far its start is
//! only the guest knows.

use dsx_syscall::channel::counts::{Counts, Sum, Why, Work, KINDS, LENGTHS};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A thread of which less is to be said than this is only counted.
const LITTLE: u64 = 1_000_000;

/// So is one, or a process, that has less than this part of what the whole guest spent. No more
/// than this many of each are said then, however many there are: whoever runs the kernel keeps the
/// beginning of what it says up to a length, and one answer about hundreds of threads had filled
/// that, and what the kernel said after it was lost.
const PART: u64 = 200;

/// The pages of the kernel's memory that the host was given back since this was last said, as their
/// bytes are in a process's from then on, and how many of them the host held memory for.
static EMPTIED: AtomicU64 = AtomicU64::new(0);
static THERE: AtomicU64 = AtomicU64::new(0);

/// Counts the pages that are about to be let go of: a page in `held` that is not 0 is there.
pub fn emptied(held: &[u8]) {
    let there = held.iter().filter(|&&held| held != 0).count();
    EMPTIED.fetch_add(held.len() as u64, Relaxed);
    THERE.fetch_add(there as u64, Relaxed);
}

/// What was done lately to pages of the kernel's memory, for a report of one that has not what a program
/// wrote.
#[derive(Default)]
pub struct PagesDone(Mutex<PagesNoted>);

#[derive(Default)]
struct PagesNoted {
    count: u64,
    /// What was done, to the pages from where and how many, and for which space.
    done: std::collections::VecDeque<(&'static str, u64, u64, u64)>,
}

impl PagesDone {
    const MOST: usize = 4096;

    pub fn note(&self, what: &'static str, at: u64, pages: u64, space: u64) {
        let mut noted = self.0.lock().unwrap_or_else(|held| held.into_inner());
        if noted.done.len() == Self::MOST {
            noted.done.pop_front();
        }
        noted.done.push_back((what, at, pages, space));
        noted.count += 1;
    }

    /// All that is known to have been done to the page at `at`, the last at the end, each by how many things
    /// were done to any page after it.
    pub fn of(&self, at: u64) -> String {
        let noted = self.0.lock().unwrap_or_else(|held| held.into_inner());
        let count = noted.done.len();
        let mut said = String::new();
        for (index, (what, from, pages, space)) in noted.done.iter().enumerate() {
            if at.wrapping_sub(*from) < pages * dsx_memory::PAGE {
                let _ = write!(
                    said,
                    " [{} before the last: {what}, {space}]",
                    count - 1 - index
                );
            }
        }
        said
    }
}

/// The page at `at` and those that `said` names as places in the kernel's memory, once each.
pub fn pages_named(said: &str, at: u64) -> Vec<u64> {
    let after = |name: &'static str| {
        (said.split(name).skip(1)).filter_map(|rest| {
            let digits = rest.split(|letter: char| !letter.is_ascii_digit()).next()?;
            digits.parse::<u64>().ok()
        })
    };
    let mut pages: Vec<u64> = after(" at: ").chain(after(" from: ")).collect();
    pages.push(at);
    pages.sort_unstable();
    pages.dedup();
    pages
}

/// A thread: its process and itself as the host numbers them, and when it began, since the host
/// gives a number again.
type Key = (u32, u64, u64);

fn key(host: u32, counts: &Counts) -> Key {
    (host, counts.host_thread, counts.began)
}

/// One process of the host's, since it was asked before.
#[derive(Default)]
struct Process {
    space: Option<u64>,
    threads: Vec<Counts>,
    /// The threads that ended meanwhile, and what they spent.
    ended: (u64, Counts),
}

/// What was spent since it was asked before, before anybody has a name.
struct Gathered {
    /// How long ago that was.
    asked: Option<Duration>,
    processes: BTreeMap<u32, Process>,
}

#[derive(Default)]
pub struct SpentSince {
    asked: Option<Instant>,
    before: BTreeMap<Key, Counts>,
    ended: BTreeMap<u32, (u64, Counts)>,
    /// The cycles of all threads on a processor since the first, and of those of processes that ended.
    whole: [u64; 2],
}

/// What a thread was on a processor for, in cycles.
fn cycles(counts: &Counts) -> u64 {
    [
        Work::CyclesFirst,
        Work::CyclesWaiting,
        Work::CyclesApplying,
        Work::CyclesAttaching,
        Work::CyclesRunning,
    ]
    .map(|which| counts.work(which))
    .iter()
    .sum()
}

impl SpentSince {
    /// A thread of the host's process `host` ends, which had counted `counts` in all.
    pub fn ended(&mut self, host: u32, counts: &Counts) {
        let since = match self.before.remove(&key(host, counts)) {
            Some(before) => counts.since(&before),
            None => counts.clone(),
        };
        let (threads, all) = self.ended.entry(host).or_default();
        *threads += 1;
        *all = all.and(&since);
    }

    /// What was spent since this was asked before, or since each thread began. `threads` are the
    /// ones that are there, each with its space and its process; `names` is asked after them for
    /// the guest's number and the name of the process of each space.
    ///
    /// The kernel is asked for the names with nothing held. A processor that lets go of a thread adds what it
    /// spent ([`SpentSince::ended`]). One that waited for that would take no interrupts until the kernel
    /// answered, and the kernel may need that very processor to.
    pub fn say(
        spent: &Mutex<Self>,
        threads: Vec<(u64, u32, Counts)>,
        names: impl FnOnce() -> BTreeMap<u64, (u32, String)>,
    ) -> String {
        let locked = || spent.lock().unwrap_or_else(|held| held.into_inner());
        let gathered = locked().gather(threads);
        let names = names();
        locked().told(gathered, &names)
    }

    fn gather(&mut self, threads: Vec<(u64, u32, Counts)>) -> Gathered {
        let now = Instant::now();
        let asked = self.asked.replace(now);
        let before = std::mem::take(&mut self.before);
        let mut processes: BTreeMap<u32, Process> = BTreeMap::new();
        for (space, host, counts) in threads {
            let process = processes.entry(host).or_default();
            process.space = Some(space);
            let key = key(host, &counts);
            process.threads.push(match before.get(&key) {
                Some(before) => counts.since(before),
                None => counts.clone(),
            });
            self.before.insert(key, counts);
        }
        for (host, ended) in std::mem::take(&mut self.ended) {
            processes.entry(host).or_default().ended = ended;
        }
        Gathered {
            asked: asked.map(|asked| now - asked),
            processes,
        }
    }

    fn told(&mut self, gathered: Gathered, names: &BTreeMap<u64, (u32, String)>) -> String {
        let Gathered { asked, processes } = gathered;
        let mut processes: Vec<_> = (processes.into_iter())
            .map(|(host, process)| {
                let all = (process.threads.iter())
                    .fold(process.ended.1.clone(), |all, thread| all.and(thread));
                (host, process, all)
            })
            .collect();
        processes.sort_by_key(|(.., all)| std::cmp::Reverse(all.busy()));
        let mut said = match asked {
            Some(asked) => format!(
                "spent: {} ms since it was asked before\n",
                asked.as_millis()
            ),
            None => "spent: since each thread began\n".to_string(),
        };
        let whole = (processes.iter()).fold(Counts::default(), |all, one| all.and(&one.2));
        let _ = writeln!(
            said,
            "spent: all of the guest: {}",
            Told(&whole, usize::MAX)
        );
        for (lengths, name) in whole.lengths.iter().zip(["calls", "touches", "other"]) {
            let _ = write!(said, "spent: the kernel worked for {name}");
            for (two, times) in lengths.iter().enumerate().filter(|one| *one.1 != 0) {
                let _ = match two + 1 {
                    LENGTHS => write!(said, " longer x{times}"),
                    _ => write!(said, " <{}us x{times}", 1 << two),
                };
            }
            said.push('\n');
        }
        let [pages, there] = [&EMPTIED, &THERE].map(|sum| sum.swap(0, Relaxed));
        let _ = writeln!(
            said,
            "spent: {pages} pages of the kernel's memory let go of as their bytes went to a \
             process, {there} of them there"
        );
        said += &crate::spent_running::said();
        // Each of those said its own numbers as it ended.
        let (there, gone): (Vec<_>, Vec<_>) =
            (processes.into_iter()).partition(|(_, process, _)| process.space.is_some());
        self.whole[0] += cycles(&whole);
        self.whole[1] += gone.iter().map(|(.., all)| cycles(all)).sum::<u64>();
        let _ = writeln!(
            said,
            "spent: since the start {} million cycles on a processor in all, {} of them by what had ended as \
             this was asked",
            self.whole[0] / 1_000_000,
            self.whole[1] / 1_000_000
        );
        if !gone.is_empty() {
            let threads: u64 = gone.iter().map(|(_, process, _)| process.ended.0).sum();
            let all = (gone.iter()).fold(Counts::default(), |all, one| all.and(&one.2));
            let _ = writeln!(
                said,
                "spent: {} processes that ended, {threads} threads: {}",
                gone.len(),
                Told(&all, NUMBERS)
            );
        }
        let little = LITTLE.max(whole.busy() / PART);
        let small = (there.iter())
            .filter(|(.., all)| all.busy() < little)
            .fold((0, 0), |(count, busy), (.., all)| {
                (count + 1, busy + all.busy())
            });
        for (host, mut process, all) in there {
            if all.busy() < little {
                continue;
            }
            let name = match process.space.and_then(|space| names.get(&space)) {
                Some((pid, name)) => format!("{pid} {name}"),
                None => "of no name".to_string(),
            };
            let _ = writeln!(
                said,
                "spent: process {name} (host {host}), {} threads and {} that ended: {}",
                process.threads.len(),
                process.ended.0,
                Told(&all, NUMBERS)
            );
            process
                .threads
                .sort_by_key(|thread| std::cmp::Reverse(thread.busy()));
            for thread in process
                .threads
                .iter()
                .take_while(|one| one.busy() >= little)
            {
                let number = match thread.guest_thread {
                    0 => "that never asked its number".to_string(),
                    number => number.to_string(),
                };
                let _ = writeln!(
                    said,
                    "spent:   thread {number} (host {}): {}",
                    thread.host_thread,
                    Told(thread, NUMBERS)
                );
            }
        }
        if small.0 != 0 {
            let _ = writeln!(
                said,
                "spent: {} more processes, each busy less than {} us, {} us together",
                small.0,
                little / 1000,
                small.1 / 1000
            );
        }
        said
    }
}

/// How the processes use the pieces of the kernel's memory that they were given.
#[derive(Default)]
pub struct Uses {
    processes: u64,
    given: u64,
    /// For each piece, how many processes hold some of its pages, and how many pages of it in all.
    held: BTreeMap<u64, (u64, u64)>,
}

impl Uses {
    /// One more process, which was `given` so many pieces and holds pages of those in `held`, a bit for each.
    pub fn process(&mut self, given: usize, held: impl Iterator<Item = (u64, u16)>) {
        self.processes += 1;
        self.given += given as u64;
        for (at, pages) in held.filter(|one| one.1 != 0) {
            let (holders, all) = self.held.entry(at).or_default();
            *holders += 1;
            *all += u64::from(pages.count_ones());
        }
    }

    pub fn said(&self) -> String {
        let sum = |some: &dyn Fn(u64) -> bool| {
            let few = (self.held.values()).filter(|one| some(one.0));
            few.fold((0, 0, 0), |(pieces, uses, pages), one| {
                (pieces + 1, uses + one.0, pages + one.1)
            })
        };
        let whole = sum(&|_| true);
        let mut said = format!(
            "spent: pieces: {} processes were given {} of the kernel's, and hold pages of {}: {} different ones, \
             {} pages in all",
            self.processes, self.given, whole.1, whole.0, whole.2
        );
        for (name, part) in [("three in four", 3), ("half", 2), ("a quarter", 1)] {
            let (pieces, uses, pages) = sum(&|holders| holders * 4 >= self.processes * part);
            let _ = write!(
                said,
                "; {pieces} are held by {name} of the processes or more, {uses} times with {pages} pages"
            );
        }
        said
    }
}

/// What the kernel did with bytes that are in a process's own memory, which the host copies for
/// it: each time is a call of the host's or more, whoever asked for it.
#[derive(Default)]
pub struct Reached([(AtomicU64, AtomicU64); REACHES.len()]);

/// The kinds of [`Reached`]. A page that is copied onto itself is the kernel's own, which goes
/// into the process's memory.
const REACHES: [&str; 9] = [
    "read less than a page",
    "wrote less than a page",
    "read a page",
    "wrote a page",
    "copied a page",
    "moved a page in",
    "had pages brought out",
    "emptied the kernel's copy of new pages",
    "had memory given for a copy",
];

/// Counts the time until it is dropped.
pub struct Reaching<'a>(&'a (AtomicU64, AtomicU64), Instant);

impl Reached {
    /// `len` bytes of one page are read, or written, from now on.
    pub fn bytes(&self, len: u64, write: bool) -> Reaching<'_> {
        let whole = len == dsx_memory::PAGE;
        self.kind(2 * usize::from(whole) + usize::from(write))
    }

    /// A page is copied into a process from now on, or `moved` there out of the kernel's memory.
    pub fn copy(&self, moved: bool) -> Reaching<'_> {
        self.kind(4 + usize::from(moved))
    }

    /// A process is asked for pages of its own from now on: the kernel is to have them.
    pub fn brought(&self) -> Reaching<'_> {
        self.kind(6)
    }

    /// The kernel's memory is emptied from now on where new pages of a process would be in it.
    pub fn emptied(&self) -> Reaching<'_> {
        self.kind(7)
    }

    /// The host is asked for memory in a process that a page is copied in, from now on.
    pub fn given(&self) -> Reaching<'_> {
        self.kind(8)
    }

    fn kind(&self, kind: usize) -> Reaching<'_> {
        Reaching(&self.0[kind], Instant::now())
    }

    /// A line with what there was since this was asked before, and nothing when there was nothing.
    pub fn say(&self) -> String {
        let mut said = String::new();
        for (what, (times, took)) in REACHES.iter().zip(&self.0) {
            let (times, took) = (times.swap(0, Relaxed), took.swap(0, Relaxed));
            if times != 0 {
                let before = match said.is_empty() {
                    true => "spent: the kernel, in processes' own memory:",
                    false => ",",
                };
                let _ = write!(said, "{before} {what} {times} times in {} us", took / 1000);
            }
        }
        if !said.is_empty() {
            said.push('\n');
        }
        said
    }
}

impl Drop for Reaching<'_> {
    fn drop(&mut self) {
        let (times, took) = self.0;
        times.fetch_add(1, Relaxed);
        took.fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// How a page came to be a copy of another in a process's own memory, for [`Bursts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    /// Of a page of the same process: what a collector of garbage does.
    Own,
    /// Of a page of the kernel's or of another process.
    Other,
    /// The kernel had filled the page itself, and it moved there.
    MovedIn,
    /// The host did not, and the kernel copied.
    Not,
}

/// Copies of a process that come with less than this between them are one burst.
const QUIET: Duration = Duration::from_millis(200);
/// A burst with fewer pages than this is no collection, and is not said.
const FEW: u64 = 64;

/// What the time of the thread that copies is made of, beside the kernel's: its own code with the kernel's in
/// the compartment, and the parts of applying the kernel's changes. "taken up" is part of the settling.
const PARTS: [(&str, Work); 7] = [
    ("its code ran", Work::Ran),
    ("for the lock", Work::Locked),
    ("settling", Work::Settling),
    ("pages taken up", Work::Filling),
    ("own pages made", Work::Making),
    ("dropped", Work::Dropping),
    ("attaching", Work::Attaching),
];

/// Who copies a page: a thread of the guest's, by its channel.
#[derive(Clone, Copy)]
pub struct Copier {
    /// Tells it from the other threads of its process.
    pub number: usize,
    /// What its process went through of its changes, or this thread alone where only that is counted: how
    /// often, how many, and in how many nanoseconds.
    pub passes: [u64; 3],
    /// Its time by [`PARTS`], in nanoseconds.
    parts: [u64; PARTS.len()],
}

impl Copier {
    /// The thread of `channel`. `process` is what its process counts, zeros where that counts nothing.
    pub fn of(channel: &dsx_syscall::Channel, process: [u64; 3]) -> Self {
        let its = || [Work::Passes, Work::Changes, Work::Applied].map(|one| channel.work(one));
        Self {
            number: std::ptr::from_ref(channel) as usize,
            passes: match process {
                [0, 0, 0] => its(),
                process => process,
            },
            parts: PARTS.map(|(_, one)| channel.work(one)),
        }
    }
}

/// The pages copied for one process, one after another.
struct Burst {
    host: u32,
    /// The guest's thread that began, 0 where it never asked for its number.
    thread: u64,
    began: Instant,
    last: Instant,
    /// By [`Copied`].
    pages: [u64; 4],
    took: Duration,
    /// Pages that came out of the process's memory into the kernel's meanwhile.
    brought: u64,
    /// The thread that began, as it was at its first copy and at its last, and how many pages were copied
    /// for it.
    copier: [Copier; 2],
    its: u64,
}

/// What each process copies at the moment, by its space. A collection of garbage moves what it keeps
/// page after page, so a burst is one, and a line says what it cost once it is over: when a copy
/// comes after a pause, when the process ends, or when somebody asks.
#[derive(Default)]
pub struct Bursts(Mutex<BTreeMap<u64, Burst>>);

impl Bursts {
    fn held(&self) -> MutexGuard<'_, BTreeMap<u64, Burst>> {
        self.0.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// A page was copied for `space`, `how` and in `took` of the kernel's time, for `copier` as it is by
    /// now. `who` is the host's number of its process and the guest's of the thread. Returns the lines
    /// about the bursts that are over.
    pub fn copied(
        &self,
        space: u64,
        how: Copied,
        took: Duration,
        copier: Copier,
        who: impl FnOnce() -> (u32, u64),
    ) -> String {
        let now = Instant::now();
        let mut held = self.held();
        let mut said = String::new();
        let goes_on = |burst: &Burst| now.saturating_duration_since(burst.last) < QUIET;
        if !held.get(&space).is_some_and(goes_on) {
            held.retain(|_, burst| {
                let stays = goes_on(burst);
                if !stays {
                    said += &burst.say(now);
                }
                stays
            });
        }
        let burst = held.entry(space).or_insert_with(|| {
            let (host, thread) = who();
            Burst {
                host,
                thread,
                began: now,
                last: now,
                pages: [0; 4],
                took: Duration::ZERO,
                brought: 0,
                copier: [copier; 2],
                its: 0,
            }
        });
        burst.last = now;
        burst.pages[how as usize] += 1;
        burst.took += took;
        if burst.copier[0].number == copier.number {
            burst.copier[1] = copier;
            burst.its += 1;
        }
        said
    }

    /// A page comes out of the memory of the process of `space`.
    pub fn brought(&self, space: u64) {
        if let Some(burst) = self.held().get_mut(&space) {
            burst.brought += 1;
        }
    }

    /// The process of `space` ends.
    pub fn over(&self, space: u64) -> String {
        let gone = self.held().remove(&space);
        gone.map_or_else(String::new, |burst| burst.say(Instant::now()))
    }

    /// Every burst until now.
    pub fn say(&self) -> String {
        let now = Instant::now();
        let all = std::mem::take(&mut *self.held());
        all.values().map(|burst| burst.say(now)).collect()
    }
}

impl Burst {
    fn say(&self, now: Instant) -> String {
        if self.pages.iter().sum::<u64>() < FEW {
            return String::new();
        }
        let [own, other, moved, not] = self.pages;
        let [first, last] = &self.copier;
        let [passes, changes, applied] =
            [0, 1, 2].map(|at| last.passes[at].wrapping_sub(first.passes[at]));
        let mut parts = format!("; {} of them for its first thread:", self.its);
        for (at, (name, _)) in PARTS.iter().enumerate() {
            let took = last.parts[at].wrapping_sub(first.parts[at]) / 1000;
            let _ = write!(parts, " {name} {took} us,");
        }
        parts.pop();
        format!(
            "spent: pages copied for thread {} (host {}): {own} of its own, {other} of others, \
             {moved} moved in, {not} by the kernel, in {} us, and {} brought out, over {} ms until \
             {} ms ago; the process applied {changes} changes in {passes} passes in {} us{parts}\n",
            self.thread,
            self.host,
            self.took.as_micros(),
            self.brought,
            (self.last - self.began).as_millis(),
            now.saturating_duration_since(self.last).as_millis(),
            applied / 1000,
        )
    }
}

/// How many call numbers are said of a process or a thread, those that took longest.
const NUMBERS: usize = 8;

/// What a line of the kernel's messages holds before the name of a mark.
const MARK: &str = "spent at ";

/// Finds the marks in what the kernel writes: the lines with [`MARK`] in them, whose rest is the
/// mark's name.
#[derive(Default)]
pub struct Marks {
    /// The line the kernel has not ended yet.
    line: Vec<u8>,
}

impl Marks {
    /// The marks of the lines that `text`, the kernel's next bytes, ends.
    pub fn of(&mut self, text: &[u8]) -> Vec<String> {
        let mut marks = Vec::new();
        for piece in text.split_inclusive(|&byte| byte == b'\n') {
            self.line.extend_from_slice(piece);
            if piece.ends_with(b"\n") {
                let line = String::from_utf8_lossy(&self.line);
                if let Some((_, name)) = line.split_once(MARK) {
                    marks.push(name.trim_end().to_string());
                }
                self.line.clear();
            }
        }
        marks
    }
}

/// How long it took that one guest process let go of what the kernel gave back, told when it goes and it was
/// long: whoever gives memory back waited for it.
pub(crate) struct Letting {
    began: std::time::Instant,
    process: u32,
    /// Until its space was this one's, and until the pieces were out of it.
    has: std::time::Duration,
    taken: std::time::Duration,
}

impl Letting {
    /// What is worth a line.
    const LONG: std::time::Duration = std::time::Duration::from_millis(50);

    pub(crate) fn go() -> Self {
        Self {
            began: std::time::Instant::now(),
            process: 0,
            has: std::time::Duration::ZERO,
            taken: std::time::Duration::ZERO,
        }
    }

    pub(crate) fn has(&mut self, process: u32) {
        self.process = process;
        self.has = self.began.elapsed();
    }

    pub(crate) fn taken(&mut self) {
        self.taken = self.began.elapsed();
    }
}

impl Drop for Letting {
    fn drop(&mut self) {
        let all = self.began.elapsed();
        if all >= Self::LONG {
            eprintln!(
                "spent: host process {} let go of the kernel's pieces in {} ms: {} until it was \
                 looked at, {} until they were out of it, and the rest until it applied that",
                self.process,
                all.as_millis(),
                self.has.as_millis(),
                self.taken.saturating_sub(self.has).as_millis(),
            );
        }
    }
}

/// Sums as a line of text, with so many of the call numbers. Times are in microseconds.
struct Told<'a>(&'a Counts, usize);

impl std::fmt::Display for Told<'_> {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let counts = self.0;
        write!(to, "busy {} us;", counts.busy() / 1000)?;
        for (kind, name) in (0..KINDS).zip(["calls", "touches", "other"]) {
            let count = |which| counts.sum(kind, which);
            if count(Sum::Asked) == 0 {
                continue;
            }
            let us = |which| count(which) / 1000;
            write!(
                to,
                " {name} {} (heard {} us, {} heard by a sleeper {} us, {} of them soon, \
                 worked {} us, {} waited {} us, back {} us, {} woken {} us, {} of them soon);",
                count(Sum::Asked),
                us(Sum::Taken),
                count(Sum::TakerWoken),
                us(Sum::TakenWoken),
                count(Sum::TakerSoon),
                us(Sum::Worked),
                count(Sum::Waits),
                us(Sum::Waited),
                us(Sum::Back),
                count(Sum::ThreadWoken),
                us(Sum::BackWoken),
                count(Sum::ThreadSoon),
            )?;
        }
        let count = |which| counts.work(which);
        let us = |which| count(which) / 1000;
        write!(
            to,
            " its code {} runs {} us, {} exits answered here; {} changes in {} passes {} us and \
             {} us for the lock ({} changes said nothing new)",
            count(Work::Runs),
            us(Work::Ran),
            count(Work::LeftForHost),
            count(Work::Changes),
            count(Work::Passes),
            us(Work::Applied),
            us(Work::Locked),
            count(Work::Same),
        )?;
        for (why, name) in Why::ALL {
            let passes = counts.passes(why);
            if passes.times != 0 {
                write!(
                    to,
                    ", for {name} {} passes with {} changes in {} us ({} with one, {} that others \
                     were told of)",
                    passes.times,
                    passes.changes,
                    passes.took / 1000,
                    passes.single,
                    passes.told
                )?;
            }
        }
        // Only what there was: most threads did few of these.
        for (name, times, took) in [
            ("attached", Work::Attached, Work::Attaching),
            ("detached", Work::Detached, Work::Detaching),
            ("settled", Work::Settled, Work::Settling),
            ("released", Work::Released, Work::Releasing),
            ("pieces mapped", Work::Given, Work::Giving),
            ("pieces unmapped", Work::Took, Work::Taking),
            ("rested", Work::Rested, Work::Resting),
            ("own made", Work::Made, Work::Making),
            ("dropped", Work::Dropped, Work::Dropping),
            ("views made", Work::Viewed, Work::Viewing),
            ("views gone", Work::Unviewed, Work::Unviewing),
            ("slow among these", Work::Slow, Work::Slowly),
            ("pages taken up", Work::Filled, Work::Filling),
            ("processors told to forget", Work::Forgot, Work::Forgetting),
        ] {
            if count(times) != 0 {
                write!(to, ", {name} {} in {} us", count(times), us(took))?;
            }
            if name == "pages taken up" && count(Work::Unfilled) != 0 {
                write!(to, " but for {} that failed", count(Work::Unfilled))?;
            }
        }
        if count(Work::Canceled) != 0 {
            write!(to, ", {} stopped to forget", count(Work::Canceled))?;
        }
        if count(Work::SlowViews) != 0 {
            write!(
                to,
                ", slow views {} in {} us with {} thousand cycles on a processor, {} us of it \
                 before the partition stood and {} us in a low process",
                count(Work::SlowViews),
                us(Work::SlowViewing),
                count(Work::SlowViewCycles) / 1000,
                us(Work::SlowViewingUnmade),
                us(Work::SlowViewingLow)
            )?;
        }
        if count(Work::LockedLong) != 0 {
            let (times, took) = (count(Work::LockedLong), us(Work::LockedLongly));
            write!(to, ", long for the lock {times} in {took} us")?;
        }
        if count(Work::Owned) != 0 {
            write!(
                to,
                ", own pages given {} times, {} beside ones given lately and {} near them",
                count(Work::Owned),
                count(Work::OwnedNext),
                count(Work::OwnedNear)
            )?;
        }
        if count(Work::Touched) + count(Work::TouchedGiven) != 0 {
            write!(
                to,
                ", touches heard in the compartment {}, {} of them done there, and {} of what was \
                 given already",
                count(Work::Touched),
                count(Work::TouchedThere),
                count(Work::TouchedGiven)
            )?;
        }
        if count(Work::StoppedThere) != 0 {
            write!(
                to,
                ", stops heard in the compartment {}",
                count(Work::StoppedThere)
            )?;
        }
        if count(Work::Filler) + count(Work::Copier) != 0 {
            write!(
                to,
                ", touches by rep stos {} with {} KiB left, by rep movs {} with {} KiB left",
                count(Work::Filler),
                count(Work::FillerLeft) >> 10,
                count(Work::Copier),
                count(Work::CopierLeft) >> 10
            )?;
        }
        let cycles = [
            Work::CyclesFirst,
            Work::CyclesWaiting,
            Work::CyclesApplying,
            Work::CyclesAttaching,
            Work::CyclesRunning,
        ]
        .map(|which| count(which) / 1_000_000);
        if cycles.iter().any(|&one| one != 0) {
            let [first, waiting, applying, attaching, running] = cycles;
            write!(
                to,
                ", million cycles on a processor {first} until its first answer, {waiting} waiting, \
                 {applying} applying changes, {attaching} attaching pieces, {running} in its code"
            )?;
        }
        if count(Work::ProcessorsRan) != 0 {
            write!(
                to,
                ", its processors ran {} us by the hypervisor's count, {} us of them in the hypervisor \
                 itself, {} pages taken up at a touch in {} us",
                us(Work::ProcessorsRan),
                us(Work::HypervisorRan),
                count(Work::PagesMissed),
                us(Work::PagesMissing)
            )?;
            write!(to, ", as counted for {} runs", count(Work::RunsLooked))?;
        }
        if count(Work::CalledRun) != 0 {
            to.write_str(", thousand cycles in the platform's calls")?;
            for (called, calling, what) in [
                (Work::CalledRun, Work::CallingRun, "runs"),
                (Work::CalledRead, Work::CallingRead, "registers read"),
                (Work::CalledWrite, Work::CallingWrite, "registers written"),
                (Work::CalledState, Work::CallingState, "extended states"),
                (Work::CalledMake, Work::CallingMake, "processors made"),
                (Work::CalledMap, Work::CallingMap, "memory attached"),
                (Work::CalledTakeUp, Work::CallingTakeUp, "memory taken up"),
                (Work::CalledLook, Work::CallingLook, "looks for this count"),
            ] {
                write!(to, " {what} {}x{}", count(called), count(calling) / 1000)?;
            }
            write!(
                to,
                ", by the clock the runs lasted {} us and the calls for registers, states, processors and \
                 looks {} us, waited for the memory {} times for {} us and to count {} times for {} us",
                us(Work::LastedRun),
                us(Work::LastedOthers),
                count(Work::Stood),
                us(Work::Standing),
                count(Work::StoodToLook),
                us(Work::StandingToLook)
            )?;
        }
        if count(Work::BesideAnother) != 0 {
            write!(
                to,
                ", answered {} times while another thread had the other half of its core",
                count(Work::BesideAnother)
            )?;
        }
        if count(Work::LongRuns) != 0 {
            write!(
                to,
                ", runs of 100 ms and more {} in {} us with {} million cycles on a processor",
                count(Work::LongRuns),
                us(Work::LongRan),
                count(Work::LongRanCycles) / 1_000_000
            )?;
        }
        if count(Work::PieceFound) + count(Work::PieceAsked) != 0 {
            write!(
                to,
                ", pieces of the kernel's reached for: {} there, {} asked for ({} of its code and \
                 constants, {} of the rest asked for before, {} behind the pool, {} the first in 2 \
                 MiB), {} attached in {} us",
                count(Work::PieceFound),
                count(Work::PieceAsked),
                count(Work::PieceConstant),
                count(Work::PieceAgain),
                count(Work::PieceBehind),
                count(Work::PieceFirstNear),
                count(Work::PieceAttached),
                us(Work::PieceAttaching)
            )?;
        }
        let left = [
            Work::LeftByItself,
            Work::LeftAtFault,
            Work::LeftStopped,
            Work::LeftWithoutPiece,
        ]
        .map(count);
        if left.iter().any(|&one| one != 0) {
            let [itself, fault, stopped, without] = left;
            write!(
                to,
                ", left the kernel's code {itself} times by itself, {fault} at a fault, {stopped} \
                 stopped and {without} \
                 without a piece, {} of them in no call",
                count(Work::LeftNoCall)
            )?;
        }
        if count(Work::ClockAsked) + count(Work::ClockTold) + count(Work::ClockUnsure) != 0 {
            write!(
                to,
                ", asked the kernel for the time {} times, as the counter was not told yet or could \
                 not be: told {}, not told {}",
                count(Work::ClockAsked),
                count(Work::ClockTold),
                count(Work::ClockUnsure)
            )?;
        }
        if count(Work::NamedIdle) + count(Work::LetGo) != 0 {
            let (named, let_go) = (count(Work::NamedIdle), count(Work::LetGo));
            write!(to, ", named {named} pieces idle and let go of {let_go}")?;
        }
        write!(to, ";")?;
        let mut numbers: Vec<_> = counts.numbers.iter().filter(|one| one.1 .0 != 0).collect();
        numbers.sort_by_key(|(_, (_, took))| std::cmp::Reverse(*took));
        write!(to, " by number")?;
        for (number, (times, took)) in numbers.iter().take(self.1) {
            write!(to, " {number}x{times}={}us", took / 1000)?;
        }
        for (what, on) in [("asked", &counts.asked_on), ("heard", &counts.taken_on)] {
            write!(to, "; {what} on")?;
            for (processor, times) in on.iter().enumerate().filter(|one| *one.1 != 0) {
                write!(to, " {processor}x{times}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr4_the_pieces_that_most_processes_use_are_told_from_those_of_one() {
        let mut uses = Uses::default();
        for process in 0..4u64 {
            // One that all have, one that three have, one of its own, and one it was given and never used.
            let held = [
                (0, 0b11),
                (1 << 16, u16::from(process != 3)),
                ((9 + process) << 16, 1),
            ];
            uses.process(4, held.into_iter());
        }
        let said = uses.said();
        for part in [
            "4 processes were given 16 of the kernel's, and hold pages of 11: 6 different ones, 15 pages",
            "; 2 are held by three in four of the processes or more, 7 times with 11 pages",
            "; 6 are held by a quarter of the processes or more, 11 times with 15 pages",
        ] {
            assert!(said.contains(part), "{said}");
        }
    }
    use dsx_syscall::channel::counts::Passes;
    use dsx_syscall::{Call, Channel, Request};
    use std::sync::Arc;

    fn call(number: u64) -> Call {
        Call {
            number,
            arguments: [0; 6],
            next: 0,
        }
    }

    /// A channel whose kernel's side answers each call with 7, and one it is asked for slowly.
    fn channel() -> Arc<Channel> {
        let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
        let kernel = channel.clone();
        std::thread::spawn(move || {
            while let Some(Request::Syscall(call)) = kernel.next() {
                if call.number == 200 {
                    std::thread::sleep(Duration::from_millis(20));
                }
                kernel.answer(7);
            }
        });
        channel
    }

    #[test]
    fn nfr4_what_the_kernel_reached_in_processes_is_said_once_and_by_its_kind() {
        let reached = Reached::default();
        assert_eq!(reached.say(), "");
        drop(reached.bytes(8, false));
        drop(reached.bytes(8, false));
        drop(reached.bytes(dsx_memory::PAGE, true));
        drop(reached.copy(true));
        drop(reached.brought());
        drop(reached.emptied());
        let said = reached.say();
        assert!(
            said.contains(": read less than a page 2 times in "),
            "{said}"
        );
        assert!(said.contains(", wrote a page 1 times in "), "{said}");
        assert!(said.contains(", moved a page in 1 times in "), "{said}");
        assert!(
            said.contains(", had pages brought out 1 times in "),
            "{said}"
        );
        assert!(said.contains(" copy of new pages 1 times in "), "{said}");
        assert!(!said.contains("copied"), "{said}");
        assert_eq!(reached.say(), "");
    }

    #[test]
    fn nfr4_what_one_collection_copied_is_said_once_it_is_over() {
        let bursts = Bursts::default();
        let channel = channel();
        let copied = |space, how, passes| {
            let took = Duration::from_micros(3);
            let copier = Copier {
                number: 1,
                passes,
                ..Copier::of(&channel, [1; 3])
            };
            bursts.copied(space, how, took, copier, || (1234, 650))
        };
        for page in 0..FEW {
            assert_eq!(copied(5, Copied::Own, [page, 2 * page, page * 1000]), "");
        }
        copied(5, Copied::Not, [FEW, 2 * FEW, FEW * 1000]);
        copied(6, Copied::Other, [0; 3]);
        bursts.brought(5);
        bursts.brought(7);
        std::thread::sleep(QUIET);
        let said = copied(7, Copied::Own, [0; 3]);
        assert!(
            said.contains("for thread 650 (host 1234): 64 of its own, 0 of others,"),
            "{said}"
        );
        assert!(said.contains(" 1 by the kernel, in 195 us, and 1 brought out"));
        assert!(
            said.contains("applied 128 changes in 64 passes in 64 us"),
            "{said}"
        );
        assert!(said
            .contains("; 65 of them for its first thread: its code ran 0 us, for the lock 0 us,"));
        assert_eq!(said.lines().count(), 1, "a few pages are no collection");
        assert_eq!(bursts.say(), "");
        assert_eq!(bursts.over(5), "");
    }

    fn names() -> BTreeMap<u64, (u32, String)> {
        BTreeMap::from([(5, (42, "settings".to_string()))])
    }

    #[test]
    fn nfr4_what_a_thread_spent_is_said_since_it_was_asked_before() {
        let channel = channel();
        let since = Mutex::new(SpentSince::default());
        for _ in 0..100 {
            channel.call(call(39)).unwrap();
        }
        channel.did(Work::Ran, 2 * LITTLE);
        let first = SpentSince::say(&since, vec![(5, 1234, channel.counts())], names);
        assert!(first.contains("process 42 settings (host 1234)"), "{first}");
        assert!(first.contains("calls 100 "), "{first}");

        for _ in 0..3 {
            channel.call(call(39)).unwrap();
        }
        channel.call(call(200)).unwrap();
        channel.did(Work::Ran, 3 * LITTLE);
        channel.did(Work::Dropped, 2);
        channel.did(Work::Dropping, 7_000);
        channel.did(Work::SlowViews, 1);
        channel.did(Work::SlowViewingLow, 3_000);
        channel.did(Work::Owned, 5);
        channel.did(Work::OwnedNext, 3);
        channel.did(Work::CyclesRunning, 3_000_000);
        channel.did(Work::PieceAsked, 4);
        channel.did(Work::PieceAgain, 2);
        channel.did(Work::PieceBehind, 3);
        channel.did(Work::PieceFirstNear, 1);
        channel.did(Work::LeftStopped, 1);
        channel.did(Work::ClockAsked, 7);
        channel.did(Work::ClockUnsure, 1);
        channel.did(Work::ProcessorsRan, 9_000);
        channel.did(Work::HypervisorRan, 4_000);
        channel.did(Work::PagesMissed, 2);
        channel.did(Work::RunsLooked, 16);
        channel.did(Work::CalledRun, 3);
        channel.did(Work::CallingRun, 7_000);
        let passes = Passes {
            times: 1,
            changes: 6,
            took: 9_000,
            single: 0,
            told: 1,
        };
        channel.passed(Why::Touched, passes);
        channel.passed(Why::Touched, passes);
        let second = SpentSince::say(&since, vec![(5, 1234, channel.counts())], names);
        assert!(second.contains("calls 4 "), "{second}");
        assert!(second.contains("its code 0 runs 3000 us"), "{second}");
        assert!(second.contains(" 39x3="), "{second}");
        assert!(second.contains(", dropped 2 in 7 us,"), "{second}");
        assert!(second.contains(" and 3 us in a low process,"), "{second}");
        assert!(
            second.contains(", own pages given 5 times, 3 beside ones given lately and 0 near"),
            "{second}"
        );
        assert!(second.contains(", 3 in its code,"), "{second}");
        assert!(
            second.contains(
                "ran 9 us by the hypervisor's count, 4 us of them in the hypervisor itself, 2 pages"
            ),
            "{second}"
        );
        assert!(second.contains(", as counted for 16 runs"), "{second}");
        assert!(
            second.contains(" in the platform's calls runs 3x7 registers read 0x0"),
            "{second}"
        );
        assert!(
            second.contains(": 0 there, 4 asked for (0 of its code and constants, 2 of the rest"),
            "{second}"
        );
        assert!(
            second.contains(" asked for before, 3 behind the pool, 1 the first in 2 MiB)"),
            "{second}"
        );
        assert!(
            second.contains(" 0 times by itself, 0 at a fault, 1 stopped and 0 without a piece,"),
            "{second}"
        );
        assert!(
            second.contains(
                ", for a touch 2 passes with 12 changes in 18 us (0 with one, 2 that others were told of)"
            ),
            "{second}"
        );
        assert!(!second.contains("for a call"), "{second}");
        assert!(
            second.contains(", asked the kernel for the time 7 times, as")
                && second.contains(" not be: told 0, not told 1;"),
            "{second}"
        );
        assert!(!second.contains("runs of 100 ms"), "{second}");
        assert!(!second.contains("views made"), "{second}");
        assert!(second.contains(", 1 waited "), "{second}");
        // The one that took 20 ms, by the length of the kernel's work.
        assert!(second.contains("worked for calls"), "{second}");
        assert!(second.contains(" longer x1\n"), "{second}");
        channel.close();
    }

    #[test]
    fn nfr4_the_guest_marks_how_far_its_start_is_in_the_kernels_messages() {
        let mut marks = Marks::default();
        assert_eq!(marks.of(b"[ 1.5] init: started\n[ 2.0] spent"), [""; 0]);
        assert_eq!(marks.of(b" at zygote: 13160"), [""; 0]);
        assert_eq!(
            marks.of(b"\r\n[ 3.0] other\n[ 4.0] spent at ready\n[ 5"),
            ["zygote: 13160", "ready"]
        );
    }

    #[test]
    fn nfr4_a_thread_ends_while_the_kernel_is_asked_for_names() {
        let channel = channel();
        let since = Mutex::new(SpentSince::default());
        channel.call(call(39)).unwrap();
        let ended = || {
            let mut since = since.try_lock().expect("a processor would wait here");
            since.ended(1234, &channel.counts());
            names()
        };
        let threads = vec![(5, 1234, channel.counts())];
        let said = SpentSince::say(&since, threads, ended);
        assert!(said.contains("calls 1 "), "{said}");
        // It is said once, though it ended after it was looked at.
        let said = SpentSince::say(&since, Vec::new(), names);
        assert!(!said.contains("calls 1 "), "{said}");
        channel.close();
    }

    #[test]
    fn nfr4_a_thread_that_ended_between_two_questions_is_said_with_its_process() {
        let channel = channel();
        let since = Mutex::new(SpentSince::default());
        channel.call(call(39)).unwrap();
        SpentSince::say(&since, vec![(5, 1234, channel.counts())], names);
        channel.call(call(39)).unwrap();
        channel.did(Work::Ran, 2 * LITTLE);
        since.lock().unwrap().ended(1234, &channel.counts());
        let said = SpentSince::say(&since, Vec::new(), names);
        assert!(
            said.contains("spent: 1 processes that ended, 1 threads: "),
            "{said}"
        );
        assert!(said.contains("calls 1 "), "{said}");
        channel.close();
    }

    /// Its answer goes where the kernel's own words go, which are kept up to a length.
    #[test]
    fn nfr4_what_is_said_of_very_many_threads_stays_short() {
        let busy = |ns| {
            let channel = Channel::create(Channel::SPIN).unwrap();
            channel.did(Work::Ran, ns);
            channel.counts()
        };
        let small = busy(2 * LITTLE);
        let large = (5000, 5000, busy(3000 * LITTLE));
        let alone = SpentSince::say(&Mutex::default(), vec![large.clone()], names);
        let mut threads: Vec<_> = (0..3000).map(|n| (n, n as u32, small.clone())).collect();
        threads.push(large);
        let since = Mutex::new(SpentSince::default());
        for host in 6000..6500 {
            since.lock().unwrap().ended(host, &small);
        }
        let said = SpentSince::say(&since, threads, names);
        assert!(said.contains("spent: 500 processes that ended, 500 threads: "));
        assert!(said.contains("(host 5000)"), "{said}");
        assert!(said.contains("spent: 3000 more processes, each busy less than "));
        // One line for all that ended, and one for all that did little.
        assert_eq!(said.lines().count(), alone.lines().count() + 2, "{said}");
    }

    /// What a process says of a page names those that were there before it, and each has what was done to it.
    #[test]
    fn nfr5_what_was_done_to_a_page_is_told_in_its_order() {
        const PAGE: u64 = dsx_memory::PAGE;
        let done = PagesDone::default();
        done.note("free", 4 * PAGE, 1, 0);
        done.note("is to be a copy", 6 * PAGE, 1, 2);
        done.note("the host has the kernel's copy", 5 * PAGE, 3, 0);
        assert_eq!(
            done.of(6 * PAGE),
            " [1 before the last: is to be a copy, 2] [0 before the last: the host has the kernel's copy, 0]"
        );
        assert_eq!(done.of(4 * PAGE), " [2 before the last: free, 0]");
        let said = "[2: Copy { at: 24576, from: 16384 }] [3: Unmap { guest: 8192, pages: 1 }]";
        assert_eq!(pages_named(said, 0), [0, 16384, 24576]);
    }
}
