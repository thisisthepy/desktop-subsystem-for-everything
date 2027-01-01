//! The time stamp counter in a compartment on Windows.
//!
//! A partition's counter is the host's with an offset that stays while the computer does not
//! sleep, the same for each of its processors. The hypervisor sets it when the partition is made
//! and when the counter is written, both times to what its own reading then was. No call tells
//! it: `WHvX64RegisterTscVirtualOffset` reads as 0 whatever it is and refuses to be written, and
//! so does the offset an exit for `rdtsc` gives (Windows 11 build 26300).
//!
//! So the offset is held between two bounds, from what must come before what ([`ask`]): a thread
//! of the host reads its counter and asks, the compartment's code reads its own and answers, and
//! the thread reads again. With both on the two threads of one core the bounds are 40 to 70 ns apart
//! after a few dozen questions, nine times in ten, and on two cores 150 to 250. The processor then says beside its counter,
//! in TSC_AUX, by how much it is behind the host's at the least ([`Bounds::lag`]). Whoever adds
//! that is never before the host's, and behind it by no more than the bounds are apart, which is
//! what [`Counter::slack`] covers. The counter itself stays as it is: TSC_ADJUST, which would move
//! it by exactly as much, is only on processors of Intel's, and a virtual machine may lack it.
//!
//! The kernel's process settles once how far apart they may be ([`BOUNDS`]), and tells the guest's
//! processes, so that whoever reads waits for as long as any other may be behind. One whose bounds are
//! further apart says nothing of its counter, and its programs ask the kernel for the time until it was
//! found out better.
//!
//! The counters of the computer's own processors are not equal either: what is found on two cores
//! differs by up to 42 ns, and now and then a processor is seen to read an earlier time than another
//! did before it, by some 10 to 20 ns (Core Ultra 7 155H and Core Ultra 9 185H). The slack has
//! [`APART`] for that, and a computer whose processors differ by more is found as the kernel starts
//! ([`even`]): its programs ask the kernel for the time.

use super::{Counter, Unsure, LAG_BITS, LAG_GRAIN};
use crate::partition::Hypervisor;
use crate::SyscallTrap;
use core::arch::x86_64::{__cpuid, __rdtscp, _mm_lfence, _rdtsc};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::System::Hypervisor::{
    WHvCapabilityCodeProcessorClockFrequency, WHvCapabilityCodeProcessorFeatures, WHvGetCapability,
    WHV_CAPABILITY_CODE,
};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationProcessorCore, GROUP_AFFINITY,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessorNumberEx, GetCurrentThread, SetThreadGroupAffinity,
};

/// How far the bounds of a compartment's offset may be apart, in nanoseconds: the first of these that
/// this computer can keep to. Two threads of a core come within the first nine times in ten, and still
/// more than half of the times while the computer is busy, so that few processes miss it at all of
/// their [`PLACES`]. Two cores need the second, as on a computer whose cores have one thread each.
const BOUNDS: [u64; 2] = [80, 256];
/// What the slack has beside that for the computer's own processors, in nanoseconds. A program that
/// hears from another at once was seen to read a time up to 11 ns before that one's, and what was found
/// for the two of them on different cores to differ by up to 42: 53 together.
const APART: u64 = 64;

/// The page of the system's own data that every program sees, and where two of its values are, as
/// `KUSER_SHARED_DATA` in the driver kit's headers has them.
const SHARED: usize = 0x7FFE_0000;
/// How long the computer slept since it started, in units of 100 ns (`InterruptTimeBias`).
const SLEPT: usize = SHARED + 0x3B0;
/// Whether Windows reads its own performance counter from the time stamp counter, in bit 0
/// (`QpcBypassEnabled`).
const TRUSTED: usize = SHARED + 0x3C6;

/// Bit 38 of the features the hypervisor gives a partition: `rdtscp`.
const RDTSCP: u64 = 1 << 38;

fn capability(code: WHV_CAPABILITY_CODE) -> Option<u64> {
    let mut value = 0u64;
    let mut written = 0u32;
    // SAFETY: the buffer is as long as the call is told.
    let result = unsafe {
        WHvGetCapability(
            code,
            (&mut value as *mut u64).cast(),
            size_of::<u64>() as u32,
            &mut written,
        )
    };
    (result >= 0 && written as usize == size_of::<u64>()).then_some(value)
}

/// The counter, when the processor says it counts evenly whatever the processor does (in a
/// virtual machine, the hypervisor below says so), Windows itself keeps the time with it, and a
/// compartment can read it with what the processor says beside it. That does not change while
/// the computer runs, so it is asked once. Its slack is for bounds that are none apart.
fn counter() -> Option<Counter> {
    static COUNTER: OnceLock<Option<Counter>> = OnceLock::new();
    *COUNTER.get_or_init(|| {
        let last = __cpuid(0x8000_0000).eax;
        let even = last >= 0x8000_0007 && __cpuid(0x8000_0007).edx & (1 << 8) != 0;
        let beside = __cpuid(0x8000_0001).edx & (1 << 27) != 0;
        // SAFETY: every program can read the page, and a byte is read whole.
        let trusted = unsafe { (TRUSTED as *const u8).read_volatile() } & 1 != 0;
        if !(even && beside && trusted) {
            return None;
        }
        if capability(WHvCapabilityCodeProcessorFeatures)? & RDTSCP == 0 {
            return None;
        }
        let frequency = capability(WHvCapabilityCodeProcessorClockFrequency)?;
        (frequency != 0).then_some(Counter {
            frequency,
            // What is said is rounded down to whole pieces.
            slack: counts(frequency, APART) + (1 << LAG_GRAIN),
            epoch,
            slept,
            // SAFETY: the instruction reads a counter and nothing else.
            now: || unsafe { _rdtsc() },
        })
    })
}

/// The counter with how far the bounds of a compartment's offset may be apart, in counts, which its slack
/// has room for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Within {
    pub counter: Counter,
    pub bounds: u64,
}

impl Within {
    fn new(counter: Counter, bounds: u64) -> Self {
        let slack = counter.slack + bounds;
        Within {
            counter: Counter { slack, ..counter },
            bounds,
        }
    }
}

/// How far the bounds may be apart as the kernel's process told this one: 0 when no program is to use
/// the counter, and [`UNTOLD`] in a process that nobody told.
static TOLD: AtomicU64 = AtomicU64::new(UNTOLD);
const UNTOLD: u64 = u64::MAX;

/// Keeps what the kernel's process says ([`told`]) for this one, before it has a compartment.
pub(crate) fn know(bounds: u64) {
    TOLD.store(bounds, Ordering::Relaxed);
}

/// What the kernel's process tells the others: how far the bounds may be apart, in counts, and 0 where
/// no program is to use the counter.
pub(crate) fn told() -> u64 {
    within().map_or(0, |within| within.bounds)
}

/// The counter for the compartments of this process, which is the kernel's or was told by it.
pub(crate) fn within() -> Option<Within> {
    match TOLD.load(Ordering::Relaxed) {
        0 => None,
        UNTOLD => settled().ok(),
        bounds => counter().map(|counter| Within::new(counter, bounds)),
    }
}

/// The counter, if a compartment's can be told on this computer: some virtual machines answer too
/// slowly for it, and the processors of some computers count too far from each other. The kernel's
/// process asks before the kernel starts, so the kernel has one clock for all its programs from the
/// first moment on, and says why when it is not the counter.
pub(super) fn vouched() -> Result<Counter, Unsure> {
    settled().map(|within| within.counter)
}

/// As [`vouched`], with how far the bounds may be apart: from now on for as long as the kernel runs,
/// so that nobody waits for less than another may be behind.
fn settled() -> Result<Within, Unsure> {
    static SETTLED: OnceLock<Result<Within, Unsure>> = OnceLock::new();
    let settled = SETTLED.get_or_init(|| {
        let counter = counter().ok_or(Unsure::NoCounter)?;
        let failed = |error: crate::Error| Unsure::Failed(error.to_string());
        let partition = crate::compartment::Partition::new(SyscallTrap::Target).map_err(failed)?;
        partition.make(0).map_err(failed)?;
        let mut last = Unsure::NoCounter;
        for bounds in BOUNDS {
            let within = Within::new(counter, counts(counter.frequency, bounds));
            let told = partition.tells(0, epoch(), &within).map_err(failed)?;
            let kept = match told {
                Ok(_) => partition.even(0, &within).map_err(failed)?,
                Err(why) => Err(why),
            };
            match kept {
                Ok(()) => return Ok(within),
                Err(why @ Unsure::Apart(_)) => last = why,
                Err(why) => return Err(why),
            }
        }
        Err(last)
    });
    settled.clone()
}

/// How many counts `nanoseconds` are.
fn counts(frequency: u64, nanoseconds: u64) -> u64 {
    (u128::from(frequency) * u128::from(nanoseconds) / 1_000_000_000) as u64
}

fn slept() -> u64 {
    // SAFETY: every program can read the page, and the aligned value is read whole.
    unsafe { (SLEPT as *const u64).read_volatile() }
}

/// What [`Counter::epoch`] says. Every process of the host works it out from the same value.
pub(crate) fn epoch() -> u32 {
    epoch_after(slept())
}

fn epoch_after(slept: u64) -> u32 {
    const MOST: u32 = (1 << (u32::BITS - LAG_BITS)) - 1;
    // The high bits of the product depend on every bit of the time.
    let mixed = (slept.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as u32;
    (mixed % MOST + 1) << LAG_BITS
}

/// What the two sides of [`ask`] write, each in a cache line of its own.
#[repr(C, align(4096))]
pub(crate) struct Line {
    /// The code the compartment runs ([`ANSWERS`]).
    code: [u8; ASKED],
    /// The number of the question. [`OVER`] ends it.
    asked: AtomicU32,
    _asked: [u8; 60],
    /// The number of the question that is answered, and the compartment's counter for it.
    answered: AtomicU32,
    _answered: u32,
    counter: AtomicU64,
    _rest: [u8; 4096 - ASKED - 80],
}

const ASKED: usize = 0x400;
const OVER: u32 = u32::MAX;

/// What the compartment runs, in real mode with the line at address 0, so that it needs nothing
/// else in the compartment. It reaches the line through SS, which the host sets: the thread whose
/// processor it is may have left DS with nothing.
///
/// ```text
///         xor  ebx, ebx
/// again:  cmp  ebx, ss:[0x400]
///         je   again
///         mov  ebx, ss:[0x400]
///         rdtscp                  ; after the question was seen
///         mov  ss:[0x448], eax
///         mov  ss:[0x44c], edx
///         mov  ss:[0x440], ebx
///         cmp  ebx, -1
///         jne  again
///         hlt
/// ```
const ANSWERS: [u8; 44] = [
    0x66, 0x31, 0xDB, 0x66, 0x36, 0x3B, 0x1E, 0x00, 0x04, 0x74, 0xF8, 0x66, 0x36, 0x8B, 0x1E, 0x00,
    0x04, 0x0F, 0x01, 0xF9, 0x66, 0x36, 0xA3, 0x48, 0x04, 0x66, 0x36, 0x89, 0x16, 0x4C, 0x04, 0x66,
    0x36, 0x89, 0x1E, 0x40, 0x04, 0x66, 0x83, 0xFB, 0xFF, 0x75, 0xD8, 0xF4,
];

impl Line {
    pub(crate) fn new() -> Box<Line> {
        let mut code = [0; ASKED];
        code[..ANSWERS.len()].copy_from_slice(&ANSWERS);
        Box::new(Line {
            code,
            asked: AtomicU32::new(0),
            _asked: [0; 60],
            answered: AtomicU32::new(0),
            _answered: 0,
            counter: AtomicU64::new(0),
            _rest: [0; 4096 - ASKED - 80],
        })
    }
}

/// What a compartment's counter has more than the host's, at the least and at the most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub low: i64,
    pub high: i64,
}

impl Bounds {
    const NONE: Bounds = Bounds {
        low: i64::MIN,
        high: i64::MAX,
    };

    /// One question: the host's counter `before` it was asked and `after` it was answered, and
    /// the compartment's in between.
    fn hold(&mut self, before: u64, between: u64, after: u64) {
        self.low = self.low.max(between.wrapping_sub(after) as i64);
        self.high = self.high.min(between.wrapping_sub(before) as i64);
    }

    /// How many counts they are apart. Bounds that cross are none apart: the computer's own
    /// processors differ by that much, which the slack has room for.
    fn apart(&self) -> u64 {
        u64::try_from(self.high.saturating_sub(self.low)).unwrap_or(0)
    }

    /// Whether `other`, the bounds of the same offset as another core sees it, says one that is no further
    /// than half of `room` from one that these say. Two cores that differ from the first by that much, each
    /// the other way, have all of the room between them.
    fn agrees(&self, other: &Bounds, room: u64) -> bool {
        let half = (room / 2) as i64;
        other.high >= self.low.saturating_sub(half) && other.low <= self.high.saturating_add(half)
    }

    /// By how much the compartment's counter is behind the host's at the least, as the processor
    /// says it. `None` when it is ahead, or further behind than can be said.
    pub fn lag(&self) -> Option<u32> {
        let behind = u64::try_from(self.high.checked_neg()?).ok()? >> LAG_GRAIN;
        (behind < 1 << LAG_BITS).then_some(behind as u32)
    }
}

/// How many questions are asked of one place to find out the offset, and how many of each core to find
/// out whether it counts with the others.
const QUESTIONS: u32 = 64;
const FEW_QUESTIONS: u32 = 16;

/// Asks what `line`'s other side runs. `None` when that is `gone` with a question open. A
/// processor's first run in a new partition takes a millisecond and more before its code begins,
/// and any side may lose its processor for a while, so only that ends the wait.
fn ask(line: &Line, questions: u32, gone: &AtomicBool) -> Option<Bounds> {
    let mut bounds = Bounds::NONE;
    for question in 1..=questions {
        // SAFETY: the instructions read a counter and order loads, which every x86-64 processor
        // that `counter` trusts has.
        let before = unsafe {
            _mm_lfence();
            let now = _rdtsc();
            _mm_lfence();
            now
        };
        line.asked.store(question, Ordering::Release);
        while line.answered.load(Ordering::Acquire) != question {
            if gone.load(Ordering::Relaxed) {
                return None;
            }
        }
        // SAFETY: as above. It is read after the answer was seen.
        let after = unsafe { __rdtscp(&mut 0) };
        bounds.hold(before, line.counter.load(Ordering::Relaxed), after);
    }
    Some(bounds)
}

/// One of the computer's processors: its group, and its number there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Processor {
    group: u16,
    number: u8,
}

impl Processor {
    /// The one the calling thread is on.
    fn current() -> Self {
        // SAFETY: the call fills the structure, for which zeros are a value.
        let at = unsafe {
            let mut at = std::mem::zeroed();
            GetCurrentProcessorNumberEx(&mut at);
            at
        };
        Processor {
            group: at.Group,
            number: at.Number,
        }
    }
}

/// The computer's cores, each with its processors: one, or the two threads that share it.
fn cores() -> Vec<Vec<Processor>> {
    let mut len = 0;
    // SAFETY: with no room the call says how much it needs.
    unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, null_mut(), &mut len) };
    // In words, as the entries want.
    let mut room = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
    let start = room.as_mut_ptr().cast::<u8>();
    // SAFETY: there are `len` bytes.
    if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, start.cast(), &mut len) }
        == 0
    {
        return Vec::new();
    }
    let (mut at, mut cores) = (0, Vec::new());
    while at < len as usize {
        // SAFETY: the call wrote an entry here, which says how long it is. One of a core has this part of
        // the union, and a core is in one group.
        let (size, mask) = unsafe {
            let entry = start
                .add(at)
                .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
            (
                (*entry).Size as usize,
                (*entry).Anonymous.Processor.GroupMask[0],
            )
        };
        let processors = (0..usize::BITS as u8).filter(|&number| mask.Mask >> number & 1 != 0);
        cores.push(
            processors
                .map(|number| Processor {
                    group: mask.Group,
                    number,
                })
                .collect(),
        );
        at += size.max(1);
    }
    cores
}

/// Has the calling thread run on `processor` alone, until this goes. A thread that may not run there
/// stays where it was.
struct Placed(Option<GROUP_AFFINITY>);

impl Placed {
    fn on(processor: Processor) -> Self {
        let there = GROUP_AFFINITY {
            Mask: 1 << processor.number,
            Group: processor.group,
            Reserved: [0; 3],
        };
        let mut before = GROUP_AFFINITY::default();
        // SAFETY: the call takes the calling thread, a set of processors and where to leave the one before.
        let placed = unsafe { SetThreadGroupAffinity(GetCurrentThread(), &there, &mut before) };
        Placed((placed != 0).then_some(before))
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        if let Some(before) = &self.0 {
            // SAFETY: the set the call before gave back.
            unsafe { SetThreadGroupAffinity(GetCurrentThread(), before, null_mut()) };
        }
    }
}

/// How often the two sides are placed on other processors before they are given up.
const PLACES: usize = 8;
/// At how many of these the bounds have to be near enough for the computer to be one that keeps to it. With
/// one, a computer that comes so near only now and then was taken for such a one by chance: most processes
/// could say nothing of their counter then for as long as the kernel ran, and their programs asked the kernel
/// for the time, while each of them would have kept to the next of [`BOUNDS`].
const KEPT: usize = 3;

/// Why nothing could be told of a compartment's counter last, in this process.
static LAST: Mutex<Option<Unsure>> = Mutex::new(None);

/// Keeps `why` for [`last`].
pub(crate) fn untold(why: Unsure) {
    *LAST.lock().unwrap_or_else(|held| held.into_inner()) = Some(why);
}

pub(super) fn last() -> Option<Unsure> {
    LAST.lock().unwrap_or_else(|held| held.into_inner()).clone()
}

/// Where the two sides are placed in turn: on both threads of a core, which are nearest to each other, from
/// the core on that is `here`. Where no core has two, on two cores that follow each other.
fn places(cores: &[Vec<Processor>], here: Processor) -> Vec<[Processor; 2]> {
    let mut pairs: Vec<_> = (cores.iter())
        .filter_map(|core| Some([*core.first()?, *core.get(1)?]))
        .collect();
    if pairs.is_empty() {
        let ones: Vec<_> = cores.iter().filter_map(|core| core.first()).collect();
        pairs = ones.windows(2).map(|two| [*two[0], *two[1]]).collect();
    }
    let first = pairs.iter().position(|pair| pair.contains(&here));
    let first = first.unwrap_or(here.number as usize % pairs.len().max(1));
    pairs.rotate_left(first);
    pairs
}

/// The bounds that `questions` questions give with the code on `code` and who asks on `asks`.
///
/// `answers` runs the code of `line` in the compartment until it halts, on the calling thread.
fn meet(
    line: &Line,
    [code, asks]: [Processor; 2],
    questions: u32,
    answers: &mut dyn FnMut() -> Result<(), crate::Error>,
) -> Result<Bounds, Unsure> {
    let _placed = Placed::on(code);
    line.asked.store(0, Ordering::Relaxed);
    line.answered.store(0, Ordering::Relaxed);
    let gone = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Without the other side the code would wait for its questions for ever.
        let asking = std::thread::Builder::new()
            .spawn_scoped(scope, || {
                let _placed = Placed::on(asks);
                let bounds = ask(line, questions, &gone);
                line.asked.store(OVER, Ordering::Release);
                bounds
            })
            .map_err(|error| Unsure::Failed(error.to_string()))?;
        let halted = answers();
        gone.store(true, Ordering::Relaxed);
        let bounds = asking.join().ok().flatten();
        halted.map_err(|error| Unsure::Failed(error.to_string()))?;
        bounds.ok_or_else(|| Unsure::Failed("its code ended with a question open".into()))
    })
}

/// The bounds of what a compartment's counter has more than the host's, no further apart than `within`
/// says. `answers` is as for [`meet`].
pub(crate) fn difference(
    within: &Within,
    line: &Line,
    answers: &mut dyn FnMut() -> Result<(), crate::Error>,
) -> Result<Bounds, Unsure> {
    found(within, 1, line, answers)
}

/// As [`difference`], where the bounds are near enough at [`KEPT`] of the places: every process of a kernel that
/// goes by `within` can tell its own then.
pub(crate) fn kept(
    within: &Within,
    line: &Line,
    answers: &mut dyn FnMut() -> Result<(), crate::Error>,
) -> Result<Bounds, Unsure> {
    found(within, KEPT, line, answers)
}

fn found(
    within: &Within,
    times: usize,
    line: &Line,
    answers: &mut dyn FnMut() -> Result<(), crate::Error>,
) -> Result<Bounds, Unsure> {
    let places = places(&cores(), Processor::current());
    if places.is_empty() {
        return Err(Unsure::OneProcessor);
    }
    nearest(within, times, |turn| {
        meet(line, places[turn % places.len()], QUESTIONS, answers)
    })
}

/// The bounds of [`PLACES`] that `meet` gives which are no further apart than `within` says, once there were so
/// many `times`: the last of them.
fn nearest(
    within: &Within,
    times: usize,
    mut meet: impl FnMut(usize) -> Result<Bounds, Unsure>,
) -> Result<Bounds, Unsure> {
    let mut all = Vec::with_capacity(PLACES);
    for turn in 0..PLACES {
        let bounds = meet(turn)?;
        all.push(bounds.apart());
        if bounds.apart() <= within.bounds
            && all.iter().filter(|&&it| it <= within.bounds).count() == times
        {
            return Ok(bounds);
        }
    }
    // What there would have been room for as often.
    all.sort_unstable();
    let apart = all[times - 1];
    let nanoseconds = u128::from(apart) * 1_000_000_000 / u128::from(within.counter.frequency);
    Err(Unsure::Apart(nanoseconds as u64))
}

/// Whether the computer's cores count so near each other that the slack has room for it: `found` is the
/// bounds of the compartment's offset, and the code is asked on every core from one. `answers` is as for
/// [`meet`].
pub(crate) fn even(
    within: &Within,
    found: Bounds,
    line: &Line,
    answers: &mut dyn FnMut() -> Result<(), crate::Error>,
) -> Result<(), Unsure> {
    let room = counts(within.counter.frequency, APART);
    let cores = cores();
    let Some(&from) = cores.first().and_then(|core| core.first()) else {
        return Err(Unsure::OneProcessor);
    };
    for core in &cores[1..] {
        let there = core[0];
        if !found.agrees(&meet(line, [there, from], FEW_QUESTIONS, answers)?, room) {
            return Err(Unsure::Uneven(there.number.into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr49_what_came_between_two_readings_bounds_the_offset() {
        // A counter that is 1000 behind, read 30 and 50 counts after the question, which take
        // 100 and 90 counts.
        let mut bounds = Bounds::NONE;
        bounds.hold(5_000, 4_030, 5_100);
        assert_eq!(
            bounds,
            Bounds {
                low: -1_070,
                high: -970
            }
        );
        bounds.hold(9_000, 8_050, 9_090);
        assert_eq!(
            bounds,
            Bounds {
                low: -1_040,
                high: -970
            }
        );
        assert_eq!(bounds.apart(), 70);
        assert_eq!(Bounds::NONE.apart(), i64::MAX as u64);
        // Two processors of the host that differ: the bounds cross.
        bounds.hold(9_000, 8_020, 9_000);
        assert_eq!(bounds.apart(), 0);
    }

    /// A counter of 3 GHz whose bounds may be 240 counts apart.
    fn within() -> Within {
        let counter = Counter {
            frequency: 3_000_000_000,
            slack: 192 + (1 << LAG_GRAIN),
            epoch,
            slept,
            now: || 0,
        };
        Within::new(counter, 240)
    }

    #[test]
    fn fr49_bounds_further_apart_than_all_wait_for_are_not_taken() {
        let within = within();
        // Whoever read first waited for all of what the later one may be behind: its bounds, what the
        // cores differ by, and what is rounded off.
        assert_eq!(within.counter.slack, 240 + 192 + 32);
        let apart = |apart| Bounds {
            low: -9_000 - apart,
            high: -9_000,
        };
        assert_eq!(nearest(&within, 1, |_| Ok(apart(240))), Ok(apart(240)));
        // It is tried in other places, and the first that is near enough is taken.
        let mut tried = 0;
        let found = nearest(&within, 1, |turn| {
            tried += 1;
            Ok(apart(if turn == 3 { 150 } else { 700 }))
        });
        assert_eq!((found, tried), (Ok(apart(150)), 4));
        // One that is never near enough says nothing of its counter, however near it came.
        assert_eq!(
            nearest(&within, 1, |turn| Ok(apart(241 + 30 * turn as i64))),
            Err(Unsure::Apart(80))
        );
        let failed = || Unsure::Failed("gone".into());
        assert_eq!(nearest(&within, 1, |_| Err(failed())), Err(failed()));
    }

    #[test]
    fn fr49_a_computer_that_comes_near_enough_only_by_chance_is_not_held_to_it() {
        let within = within();
        let apart = |apart| Bounds {
            low: -9_000 - apart,
            high: -9_000,
        };
        let of = |all: [i64; PLACES]| nearest(&within, KEPT, |turn| Ok(apart(all[turn])));
        // One or two that are near are chance, and what it says is what it would have kept to.
        assert_eq!(
            of([100, 600, 600, 600, 600, 600, 600, 600]),
            Err(Unsure::Apart(200))
        );
        assert_eq!(
            of([600, 100, 600, 900, 600, 100, 450, 600]),
            Err(Unsure::Apart(150))
        );
        // It goes on to no more of them than it needs.
        assert_eq!(of([200, 900, 210, 220, 0, 0, 0, 0]), Ok(apart(220)));
    }

    #[test]
    fn fr49_a_computer_whose_cores_differ_by_more_than_all_wait_for_is_found() {
        let found = Bounds {
            low: -9_100,
            high: -9_000,
        };
        let seen = |low, high| found.agrees(&Bounds { low, high }, 192);
        // Another core's are further apart, and hold the same offset.
        assert!(seen(-9_300, -8_700));
        // It counts more, or less, than the first by as much as there is room for, and by more.
        assert!(seen(-8_904, -8_400));
        assert!(!seen(-8_903, -8_400));
        assert!(seen(-9_800, -9_196));
        assert!(!seen(-9_800, -9_197));
    }

    #[test]
    fn fr49_the_two_sides_are_on_one_core_where_a_core_has_two_threads() {
        let on = |number| Processor { group: 0, number };
        let core = |numbers: &[u8]| numbers.iter().map(|&number| on(number)).collect::<Vec<_>>();
        let mixed = [core(&[0, 1]), core(&[2]), core(&[3]), core(&[4, 5])];
        let two = [[on(0), on(1)], [on(4), on(5)]];
        assert_eq!(places(&mixed, on(0)), two);
        assert_eq!(places(&mixed, on(5)), [two[1], two[0]]);
        assert_eq!(places(&mixed, on(3)), [two[1], two[0]]);
        let single = [core(&[0]), core(&[1]), core(&[2])];
        let neighbours = [[on(1), on(2)], [on(0), on(1)]];
        assert_eq!(places(&single, on(2)), neighbours);
        assert!(places(&single[..1], on(0)).is_empty());
        // Of this computer: every processor once.
        let cores = cores();
        let all: Vec<_> = cores.iter().flatten().collect();
        assert!(all.contains(&&Processor::current()));
        assert!((1..all.len()).all(|at| !all[..at].contains(&all[at])));
    }

    #[test]
    fn fr49_a_processor_says_no_more_than_its_counter_is_behind() {
        let lag = |high| Bounds { low: high, high }.lag();
        assert_eq!(lag(0), Some(0));
        assert_eq!(lag(-31), Some(0));
        assert_eq!(lag(-32), Some(1));
        assert_eq!(lag(-6_500), Some(203));
        assert_eq!(lag(1), None, "it is ahead");
        let most = 1 << (LAG_BITS + LAG_GRAIN);
        assert_eq!(lag(-(most - 1)), Some((1 << LAG_BITS) - 1));
        assert_eq!(lag(-most), None, "it is too far behind");
        assert_eq!(Bounds::NONE.lag(), None);
    }

    #[test]
    fn fr49_the_line_is_where_the_code_looks_for_it() {
        assert_eq!(size_of::<Line>(), 4096);
        assert_eq!(std::mem::offset_of!(Line, asked), 0x400);
        assert_eq!(std::mem::offset_of!(Line, answered), 0x440);
        assert_eq!(std::mem::offset_of!(Line, counter), 0x448);
        // The jump back is to the comparison, behind the first instruction.
        let jump = ANSWERS.len() - 1;
        assert_eq!(jump as i32 + i32::from(ANSWERS[jump - 1] as i8), 3);
        assert_eq!(11 + i32::from(ANSWERS[10] as i8), 3);
    }

    #[test]
    fn fr49_the_epoch_is_the_same_until_the_computer_sleeps() {
        assert_eq!(epoch(), epoch());
        for slept in [0, 1, 2, 10_000_000, 36_000_000_000, u64::MAX] {
            let epoch = epoch_after(slept);
            assert_ne!(epoch, 0);
            assert_eq!(epoch & ((1 << LAG_BITS) - 1), 0, "the lag's bits are free");
        }
        assert_ne!(epoch_after(10_000_000), epoch_after(20_000_000));
    }
}
