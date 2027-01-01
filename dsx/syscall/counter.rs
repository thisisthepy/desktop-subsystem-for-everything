//! The processor's own counter, as the code in a compartment reads it: x86-64's time stamp
//! counter, or ARM64's virtual counter.
//!
//! A guest's program reads the time from a page the kernel keeps and from this counter, without
//! leaving its compartment. That is right only while the counter it reads is the one the
//! kernel's process reads, so each host says whether that holds, by how much a compartment's may
//! be behind, and when the counter is another one than before: after the computer slept.
//!
//! - Windows on x86-64 (`counter.mingwX64.rs`): a partition's counter has an offset from the
//!   host's that the hypervisor chooses and does not tell. The host finds out by how much each
//!   processor of a compartment is behind, to no more than [`Counter::slack`], and the processor
//!   says it beside its counter, in TSC_AUX. It does so once the code asked its kernel for the time
//!   ([`crate::Thread::wants_clock`]), which it does while the processor says nothing. Where
//!   the kernel's own code runs in the compartment, that code leaves it for the time meanwhile, and the
//!   processor says it once that came often ([`crate::Thread::misses_clock`]).
//! - macOS (`counter.macosArm64.rs`): the hypervisor gives a compartment the very counter
//!   `mach_absolute_time` reads.
//! - Windows on ARM64: the platform gives a program neither the offset nor a way to say beside
//!   the counter whether it is still right, so there is none.
//! - Linux needs none: the guest's code reads the host's clock with the host's own function.

/// How a processor whose counter is behind the host's says by how much, in the low bits of the
/// word beside its counter (TSC_AUX): in pieces of `1 << LAG_GRAIN` counts. The bits above are its
/// [`Counter::epoch`]. The kernel's vDSO has the same two numbers, `HOSTED_COUNTER_LAG` and
/// `HOSTED_COUNTER_LAG_GRAIN`.
pub const LAG_BITS: u32 = 18;
pub const LAG_GRAIN: u32 = 5;

/// The counter of this host.
#[derive(Debug, Clone, Copy)]
pub struct Counter {
    /// How often it counts in a second.
    pub frequency: u64,
    /// How many counts a compartment's may be behind the host's once what the processor says of
    /// it is added, with room for how far the counters of the computer's own processors are apart.
    pub slack: u64,
    /// What a processor whose counter was looked at says above its [`LAG_BITS`] until the computer
    /// sleeps: never 0, and its low [`LAG_BITS`] are. After a sleep it is nearly always another
    /// one, but it can be one that was there before: whoever goes by it looks for that.
    pub epoch: fn() -> u32,
    /// How long the computer slept since it started, in the host's own units: another number
    /// after each sleep.
    pub slept: fn() -> u64,
    /// What the host's says now.
    pub now: fn() -> u64,
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "counter.mingwX64.rs"]
pub(crate) mod host;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "counter.macosArm64.rs"]
mod host;

/// Why programs ask the kernel for the time on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsure {
    /// The computer or its hypervisor says that its counter is not one to go by.
    NoCounter,
    /// What a compartment's counter is behind the host's cannot be told on one processor.
    OneProcessor,
    /// It could be told to no better than this many nanoseconds.
    Apart(u64),
    /// The counters of the computer's own processors are further from each other than the wait after a
    /// reading has room for: those of this one, by its number, from those of the first that was
    /// looked at.
    Uneven(u32),
    /// The platform did not do what finding it out takes.
    Failed(String),
}

impl std::fmt::Display for Unsure {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsure::NoCounter => to.write_str("this computer vouches for no counter"),
            Unsure::OneProcessor => to.write_str("this computer has one processor"),
            Unsure::Apart(by) => write!(
                to,
                "a compartment's counter is known only to within {by} ns"
            ),
            Unsure::Uneven(processor) => write!(
                to,
                "processor {processor} of this computer counts too far from the others"
            ),
            Unsure::Failed(why) => write!(to, "a compartment's counter was not found out: {why}"),
        }
    }
}

/// Why nothing could be told last of the counter of a compartment of this process, for whoever says that its
/// code asks its kernel for the time. `None` where that never was so.
pub fn untold() -> Option<Unsure> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    return host::last();
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    None
}

/// The counter that the code in a compartment and the kernel's process both read, or why there is
/// none: programs then ask the kernel for the time. On a host where it takes a compartment to say,
/// one is made for it, once in a process.
pub fn of_this_host() -> Result<Counter, Unsure> {
    #[cfg(any(
        all(windows, target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    return host::vouched();
    #[cfg(not(any(
        all(windows, target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    Err(Unsure::NoCounter)
}
