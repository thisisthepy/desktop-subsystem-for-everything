//! The memory a thread of the guest and the host's thread for it both have: a ring the guest
//! writes calls into, and room for what a call gives back.
//!
//! The memory is the guest's own, which it lends the host ([`crate`]'s callers do that), so
//! writing a call is writing memory: nothing leaves the guest's compartment. The guest's thread
//! waits only for a call that gives something back, and the end of that call is the host's
//! place in the ring having passed it.
//!
//! Each side first looks at the memory for a short, bounded time and then sleeps until the
//! other wakes it, as a system call's channel does. A side that sleeps has said so in the
//! memory, and only then is it worth a trip to wake it: while calls follow each other closely
//! nobody sleeps, and when they stop nothing runs. The word "I sleep" and the look at the ring
//! after it are each one total order with the other side's write and its look at the word, so
//! no call is slept over.
//!
//! Calls of different threads keep the order a program can know of. Each takes the next number
//! of its process ([`Tickets`]) when it is made. One that returned before another was made has
//! the smaller number, and the host runs a call only after every such call of other threads that
//! did not wait for its end ([`Producer::push`] with `waits` false).

use crate::generate::EACH;
use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{fence, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Bytes of calls.
pub const RING: usize = 256 << 10;
/// Bytes for what one call gives back.
pub const REPLY: usize = 60 << 10;
const HEAD: usize = 4 << 10;
/// The whole memory.
pub const REGION: usize = HEAD + RING + REPLY;

/// The longest a call's arguments may be in the ring, so that several fit. Longer ones go in
/// parts.
pub const LONGEST: usize = 64 << 10;

/// How long a side looks before it sleeps, as a system call's channel does.
pub const SPIN: Duration = Duration::from_micros(20);

/// The longest the guest's side looks for the end of a call of a library that computes for the program
/// (cuBLAS, cuDNN). Such a call prepares work for the device and never waits for it. Many take a few
/// tens of microseconds: longer than [`SPIN`], and shorter than to sleep and be woken.
pub const WORK: Duration = Duration::from_micros(100);

/// How long a thread's last calls of each function took, which says how long to look for the next one.
///
/// A call is looked for up to [`WORK`] only while most of the last calls of its function ended within
/// that, so that one which took long now and then changes nothing. A function whose calls take longer, as
/// the making of a plan does, is slept for. So is every one while the computer has more to do than
/// processors, for a call that has to wait for one takes longer too.
#[derive(Debug, Default)]
pub struct Looks(BTreeMap<u32, [Duration; LAST]>);

/// How many calls of a function are remembered: an odd number, which has a middle.
const LAST: usize = 5;

impl Looks {
    /// Whether a call is of a library that computes. The driver's and the runtime's may wait for the
    /// device, and are always looked for as shortly.
    fn computes(number: u32) -> bool {
        /// The first such library, by its place.
        const FIRST: u32 = 2;
        number / EACH >= FIRST
    }

    /// How long to look for the end of call `number`.
    pub fn before(&self, number: u32) -> Duration {
        let short =
            |last: &[Duration; LAST]| last.iter().filter(|&&took| took <= WORK).count() > LAST / 2;
        if self.0.get(&number).is_some_and(short) {
            WORK
        } else {
            SPIN
        }
    }

    /// Call `number` was over after `took`.
    pub fn after(&mut self, number: u32, took: Duration) {
        if Self::computes(number) {
            // Those that were not there yet are as long as can be.
            let last = self.0.entry(number).or_insert([Duration::MAX; LAST]);
            last.rotate_left(1);
            last[LAST - 1] = took;
        }
    }
}

/// What wakes the other side, and is slept on.
pub trait Bell {
    /// Wakes the other side.
    fn ring(&self) -> io::Result<()>;
    /// Sleeps until the other side rings. An error when it is gone.
    fn wait(&self) -> io::Result<()>;
}

impl<B: Bell + ?Sized> Bell for Box<B> {
    fn ring(&self) -> io::Result<()> {
        (**self).ring()
    }

    fn wait(&self) -> io::Result<()> {
        (**self).wait()
    }
}

/// The words at the beginning of the memory, each on a line of the processor's cache of its own.
#[repr(C)]
struct Words {
    /// How many bytes of calls the guest wrote, ever.
    head: Line,
    /// The number of the last call that did not wait, and is written.
    last: Line,
    /// Where the guest sleeps for the host's place to be, or 0.
    wanted: Line,
    /// How many bytes of calls the host is done with.
    tail: Line,
    /// Whether the host sleeps.
    asleep: Line,
    /// The first error of a call that did not wait, until a later call returns it.
    failed: Line,
}

#[repr(C, align(64))]
struct Line(AtomicU64);

const _: () = assert!(size_of::<Words>() <= HEAD);

/// What a call in the ring begins with.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The whole of it, with what follows and what fills it up. 0: the ring goes on at its
    /// beginning.
    size: u32,
    /// Which function.
    pub call: u32,
    /// How many bytes of arguments follow.
    pub arguments: u32,
    unused: u32,
    /// Its number in its process.
    pub ticket: u64,
    /// Whether the guest's thread waits for its end.
    pub waits: u64,
}

const ENTRY: usize = size_of::<Entry>();

/// The numbers of a process's calls.
#[derive(Default)]
pub struct Tickets(AtomicU64);

impl Tickets {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// The memory, as this process has it.
#[derive(Clone, Copy)]
pub struct Region(*mut u8);

// SAFETY: the memory is shared by its nature; each part is written by one side.
unsafe impl Send for Region {}
// SAFETY: as above.
unsafe impl Sync for Region {}

impl Region {
    /// # Safety
    ///
    /// `at` begins [`REGION`] bytes that began as zeros, aligned to a page, which stay as long as
    /// anything made from this.
    pub unsafe fn new(at: *mut u8) -> Self {
        Self(at)
    }

    fn words(&self) -> &Words {
        // SAFETY: the memory's beginning, which is atomics and valid for any bytes.
        unsafe { &*self.0.cast::<Words>() }
    }

    fn at(&self, offset: usize) -> *mut u8 {
        debug_assert!(offset < RING);
        // SAFETY: inside the ring's part of the memory.
        unsafe { self.0.add(HEAD + offset) }
    }

    /// Where a call's answer is.
    fn reply(&self) -> *mut u8 {
        // SAFETY: the last part of the memory.
        unsafe { self.0.add(HEAD + RING) }
    }

    /// Whether a call that did not wait, was written, and has a number below `ticket` may not
    /// have run yet: `done` is the last that ran, and `running` the one the thread has begun.
    pub fn owes(&self, ticket: u64, done: &AtomicU64, running: &AtomicU64) -> bool {
        let last = self.words().last.0.load(Ordering::SeqCst);
        done.load(Ordering::SeqCst) < last && running.load(Ordering::SeqCst) <= ticket
    }
}

/// Looks for `ready` for as long as `look`.
fn soon(look: Duration, ready: impl Fn() -> bool) -> bool {
    if ready() {
        return true;
    }
    let until = Instant::now() + look;
    loop {
        for _ in 0..32 {
            std::hint::spin_loop();
            if ready() {
                return true;
            }
        }
        if Instant::now() >= until {
            return false;
        }
    }
}

/// The guest's side.
pub struct Producer {
    region: Region,
    head: u64,
}

impl Producer {
    /// For memory nobody wrote to yet.
    pub fn new(region: Region) -> Self {
        Self { region, head: 0 }
    }

    /// Writes a call. One that `waits` is followed by [`Producer::finish`].
    pub fn push(
        &mut self,
        bell: &impl Bell,
        tickets: &Tickets,
        call: u32,
        waits: bool,
        arguments: &[u8],
    ) -> io::Result<()> {
        let size = (ENTRY + arguments.len()).next_multiple_of(ENTRY);
        if arguments.len() > LONGEST {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let left = RING - (self.head as usize % RING);
        // A call lies in one piece, so the last bytes of the ring may stay unused.
        let skipped = if left < size { left } else { 0 };
        self.make_room(bell, skipped + size)?;
        if skipped > 0 {
            let skip = Entry::default();
            // SAFETY: calls are whole multiples of an entry, so at least one fits before the end,
            // and the host is done with this place.
            unsafe {
                (self.region.at(self.head as usize % RING))
                    .cast::<Entry>()
                    .write(skip)
            };
            self.head += skipped as u64;
        }
        let ticket = tickets.next();
        let entry = Entry {
            size: size as u32,
            call,
            arguments: arguments.len() as u32,
            unused: 0,
            ticket,
            waits: waits.into(),
        };
        let at = self.region.at(self.head as usize % RING);
        // SAFETY: there is room for all of it here, and the host is done with this place.
        unsafe {
            at.cast::<Entry>().write(entry);
            std::ptr::copy_nonoverlapping(arguments.as_ptr(), at.add(ENTRY), arguments.len());
        }
        self.head += size as u64;
        let words = self.region.words();
        if !waits {
            // Before the head: who sees the call sees that it is owed.
            words.last.0.store(ticket, Ordering::SeqCst);
        }
        words.head.0.store(self.head, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        if words.asleep.0.load(Ordering::SeqCst) != 0
            && words.asleep.0.swap(0, Ordering::SeqCst) != 0
        {
            bell.ring()?;
        }
        Ok(())
    }

    /// Where the ring is now: [`Producer::reach`] of it waits for everything written.
    pub fn place(&self) -> u64 {
        self.head
    }

    fn make_room(&self, bell: &impl Bell, size: usize) -> io::Result<()> {
        let end = self.head + size as u64;
        if end > RING as u64 {
            self.reach(bell, SPIN, end - RING as u64)?;
        }
        Ok(())
    }

    /// Waits until the host is done with everything before `place`, looking for `look` first.
    pub fn reach(&self, bell: &impl Bell, look: Duration, place: u64) -> io::Result<()> {
        let words = self.region.words();
        let there = || words.tail.0.load(Ordering::Acquire) >= place;
        if soon(look, there) {
            return Ok(());
        }
        loop {
            words.wanted.0.store(place, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            if there() {
                // The host may have seen the word already, and then its ring is on the way.
                if words.wanted.0.swap(0, Ordering::SeqCst) == 0 {
                    bell.wait()?;
                }
                return Ok(());
            }
            bell.wait()?;
            if there() {
                return Ok(());
            }
        }
    }

    /// Waits for everything written, and gives what the last call answered.
    pub fn finish(&self, bell: &impl Bell, look: Duration) -> io::Result<&[u8]> {
        self.reach(bell, look, self.head)?;
        // SAFETY: the answer's part of the memory, which the host writes only during a call that
        // waits, and there is none now.
        let reply = unsafe { std::slice::from_raw_parts(self.region.reply(), REPLY) };
        Ok(reply)
    }

    /// Takes the error of a call that did not wait, or 0.
    pub fn failed(&self) -> i32 {
        let failed = &self.region.words().failed.0;
        if failed.load(Ordering::Relaxed) == 0 {
            return 0;
        }
        failed.swap(0, Ordering::Relaxed) as i32
    }
}

/// The host's side. What it reads was written by the guest, and is believed only as far as it is
/// checked: whatever is there, nothing outside the memory is touched.
pub struct Consumer {
    region: Region,
    tail: u64,
}

impl Consumer {
    pub fn new(region: Region) -> Self {
        Self { region, tail: 0 }
    }

    /// Waits for the next call and puts its arguments, which the guest cannot change there any
    /// more, after what `room` has. `None` when the guest's thread
    /// is gone and everything it wrote was given, and an error for memory that is no ring.
    pub fn next(&mut self, bell: &impl Bell, room: &mut Vec<u8>) -> io::Result<Option<Entry>> {
        loop {
            let Some(waiting) = self.waiting(bell)? else {
                return Ok(None);
            };
            let place = self.tail as usize % RING;
            // SAFETY: an entry fits before the ring's end, as every place is a multiple of one.
            let entry = unsafe { self.region.at(place).cast::<Entry>().read_volatile() };
            if entry.size == 0 {
                self.done((RING - place) as u64, bell)?;
                continue;
            }
            let size = entry.size as usize;
            let told = ENTRY + entry.arguments as usize;
            if size % ENTRY != 0
                || size as u64 > waiting
                || size > RING - place
                || entry.arguments as usize > LONGEST
                || told > size
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // SAFETY: inside the ring, as was just checked.
            let arguments = unsafe { self.region.at(place).add(ENTRY) };
            let had = room.len();
            room.reserve(entry.arguments as usize);
            // SAFETY: as above, and the room was just made.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    arguments,
                    room.as_mut_ptr().add(had),
                    entry.arguments as usize,
                );
                room.set_len(had + entry.arguments as usize);
            }
            return Ok(Some(entry));
        }
    }

    /// How many bytes wait, once any do.
    fn waiting(&self, bell: &impl Bell) -> io::Result<Option<u64>> {
        let words = self.region.words();
        let waiting = || words.head.0.load(Ordering::Acquire).wrapping_sub(self.tail);
        if !soon(SPIN, || waiting() != 0) {
            loop {
                words.asleep.0.store(1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                if waiting() != 0 {
                    // The guest may have seen the word already, and then its ring is on the way.
                    if words.asleep.0.swap(0, Ordering::SeqCst) == 0 && bell.wait().is_err() {
                        break;
                    }
                    break;
                }
                let woken = bell.wait();
                if waiting() != 0 {
                    break;
                }
                if woken.is_err() {
                    return Ok(None);
                }
            }
        }
        match waiting() {
            bytes if bytes <= RING as u64 && bytes >= ENTRY as u64 => Ok(Some(bytes)),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    fn done(&mut self, size: u64, bell: &impl Bell) -> io::Result<()> {
        self.tail += size;
        let words = self.region.words();
        words.tail.0.store(self.tail, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        let wanted = words.wanted.0.load(Ordering::SeqCst);
        if wanted != 0 && wanted <= self.tail && words.wanted.0.swap(0, Ordering::SeqCst) != 0 {
            bell.ring()?;
        }
        Ok(())
    }

    /// The call `entry` is over.
    pub fn finished(&mut self, entry: &Entry, bell: &impl Bell) -> io::Result<()> {
        self.done(entry.size.into(), bell)
    }

    /// Writes what a call that waits answers, before it is finished: at most [`REPLY`] bytes.
    pub fn answer(&self, bytes: &[u8]) {
        let len = bytes.len().min(REPLY);
        // SAFETY: the answer's part of the memory, which the guest reads once the call is over.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.region.reply(), len) };
    }

    /// A call that nobody waits for ended with `error`: a later one returns it, unless one that
    /// was earlier waits to be.
    pub fn fail(&self, error: i32) {
        let failed = &self.region.words().failed.0;
        let _ = failed.compare_exchange(0, error as u32 as u64, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// One thing at a time wakes it, and it wakes one sleeper: a [`Bell`] inside one process, for
/// tests, and what two of them make is a pair.
pub struct Doorbell {
    mine: std::sync::Arc<Rung>,
    theirs: std::sync::Arc<Rung>,
}

#[derive(Default)]
struct Rung {
    count: std::sync::Mutex<(u32, bool)>,
    changed: std::sync::Condvar,
}

impl Doorbell {
    pub fn pair() -> (Self, Self) {
        let (a, b) = (std::sync::Arc::<Rung>::default(), std::sync::Arc::default());
        (
            Self {
                mine: std::sync::Arc::clone(&a),
                theirs: std::sync::Arc::clone(&b),
            },
            Self { mine: b, theirs: a },
        )
    }
}

impl Bell for Doorbell {
    fn ring(&self) -> io::Result<()> {
        let mut count = self.theirs.count.lock().unwrap_or_else(|e| e.into_inner());
        if count.1 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        count.0 += 1;
        self.theirs.changed.notify_one();
        Ok(())
    }

    fn wait(&self) -> io::Result<()> {
        let mut count = self.mine.count.lock().unwrap_or_else(|e| e.into_inner());
        while count.0 == 0 {
            if count.1 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            count = (self.mine.changed.wait(count)).unwrap_or_else(|e| e.into_inner());
        }
        count.0 -= 1;
        Ok(())
    }
}

impl Drop for Doorbell {
    fn drop(&mut self) {
        for rung in [&self.mine, &self.theirs] {
            rung.count.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
            rung.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C, align(4096))]
    struct Memory([u8; REGION]);

    fn region() -> Region {
        // SAFETY: zeros are what it begins as; it is never freed.
        unsafe { Region::new(Box::into_raw(Box::<Memory>::new_zeroed().assume_init()).cast()) }
    }

    #[test]
    fn lfr8_calls_come_out_in_order_as_the_ring_goes_round() {
        let region = region();
        let (ours, theirs) = Doorbell::pair();
        let host = std::thread::spawn(move || {
            let mut consumer = Consumer::new(region);
            let mut room = Vec::new();
            let mut count = 0u64;
            while let Some(entry) = consumer.next(&theirs, &mut room).unwrap() {
                assert_eq!(room.len(), (count as usize * 977) % LONGEST);
                assert!(room.iter().all(|&byte| byte == count as u8));
                room.clear();
                if entry.waits != 0 {
                    consumer.answer(&(count * 2).to_le_bytes());
                }
                consumer.finished(&entry, &theirs).unwrap();
                count += 1;
            }
            count
        });
        let tickets = Tickets::new();
        let mut producer = Producer::new(region);
        for count in 0..2000u64 {
            let waits = count % 7 == 0;
            let data = vec![count as u8; (count as usize * 977) % LONGEST];
            producer.push(&ours, &tickets, 5, waits, &data).unwrap();
            if waits {
                let reply = producer.finish(&ours, SPIN).unwrap();
                assert_eq!(reply[..8], (count * 2).to_le_bytes());
            }
        }
        producer.reach(&ours, SPIN, producer.place()).unwrap();
        drop(ours);
        assert_eq!(host.join().unwrap(), 2000);
    }

    #[test]
    fn lfr8_a_call_that_does_not_wait_rings_no_bell_while_the_host_is_awake() {
        struct Never;
        impl Bell for Never {
            fn ring(&self) -> io::Result<()> {
                panic!("the compartment was left for a call that does not wait");
            }
            fn wait(&self) -> io::Result<()> {
                panic!("a call that does not wait waited");
            }
        }
        let region = region();
        let tickets = Tickets::new();
        let mut producer = Producer::new(region);
        // The host has not said that it sleeps.
        for _ in 0..100 {
            producer
                .push(&Never, &tickets, 1, false, &[0; 200])
                .unwrap();
        }
        let mut consumer = Consumer::new(region);
        let mut room = Vec::new();
        for ticket in 1..=100 {
            let entry = consumer.next(&Never, &mut room).unwrap().unwrap();
            assert_eq!(entry.ticket, ticket);
            consumer.finished(&entry, &Never).unwrap();
        }
    }

    #[test]
    fn lnfr2_a_function_is_looked_for_while_most_of_its_calls_are_short() {
        let (short, long) = (Duration::from_micros(40), Duration::from_millis(3));
        let mut looks = Looks::default();
        let mut next = |number, took| {
            let look = looks.before(number);
            looks.after(number, took);
            look
        };
        let layer = 3 * EACH + 5;
        // The first makes a plan. How long the next ones take is known after some.
        let first = [long, short, short, short, short].map(|took| next(layer, took));
        assert_eq!(first, [SPIN, SPIN, SPIN, SPIN, WORK]);
        // One that takes long now and then changes nothing.
        for took in [long, short, short, long, short, WORK] {
            assert_eq!(next(layer, took), WORK);
        }
        // Those that are long again and again are not looked for longer.
        let more = [long; 5].map(|took| next(layer, took));
        assert_eq!(more[3..], [SPIN; 2]);
        assert!((0..100).all(|_| next(layer, long) == SPIN));
        // Each function by itself.
        assert_eq!(next(2 * EACH + 5, short), SPIN);
        // The driver's and the runtime's may wait for the device.
        for number in [5, EACH + 5] {
            assert!((0..10).all(|_| next(number, short) == SPIN));
        }
    }

    #[test]
    fn lfr8_the_first_error_of_calls_that_did_not_wait_is_given_once() {
        let region = region();
        let (producer, consumer) = (Producer::new(region), Consumer::new(region));
        assert_eq!(producer.failed(), 0);
        consumer.fail(400);
        consumer.fail(999);
        assert_eq!(producer.failed(), 400);
        assert_eq!(producer.failed(), 0);
    }

    #[test]
    fn lfr8_a_ring_that_says_nonsense_ends_the_connection() {
        let region = region();
        let tickets = Tickets::new();
        let (ours, theirs) = Doorbell::pair();
        let mut producer = Producer::new(region);
        producer.push(&ours, &tickets, 1, false, &[]).unwrap();
        // More arguments than the call has bytes.
        // SAFETY: the first call.
        unsafe { (*region.at(0).cast::<Entry>()).arguments = 1 << 20 };
        let mut consumer = Consumer::new(region);
        assert!(consumer.next(&theirs, &mut Vec::new()).is_err());
    }

    #[test]
    fn lfr8_a_thread_owes_the_calls_made_before() {
        let region = region();
        let tickets = Tickets::new();
        let (ours, _theirs) = Doorbell::pair();
        let (done, running) = (AtomicU64::new(0), AtomicU64::new(0));
        let mut producer = Producer::new(region);
        assert!(!region.owes(1, &done, &running));
        producer.push(&ours, &tickets, 1, false, &[]).unwrap();
        assert!(region.owes(2, &done, &running));
        running.store(1, Ordering::SeqCst);
        assert!(region.owes(2, &done, &running));
        done.store(1, Ordering::SeqCst);
        assert!(!region.owes(2, &done, &running));
        // One made later, that the thread has begun, holds nobody up.
        producer.push(&ours, &tickets, 1, false, &[]).unwrap();
        running.store(2, Ordering::SeqCst);
        assert!(!region.owes(1, &done, &running));
    }
}
