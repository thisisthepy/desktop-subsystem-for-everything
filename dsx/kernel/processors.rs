//! The host's processors, and which of them each of the kernel's processors runs on.
//!
//! The kernel has as many processors as the host has, each a thread of the kernel's process.
//! [`count`] is the one place that says how many: the host's service gives the kernel that many
//! on its command line, and the kernel's process starts that many threads.
//!
//! A host may put its processors in groups, and a thread runs in one group at a time: Windows
//! does, 64 processors to a group at most. A count of one group only would leave the rest of a
//! large computer idle, so the count takes every group, and the kernel's processor `n` runs in
//! the group of the host's processor `n` ([`place_of`]), with that processor as the one it
//! prefers. The kernel's processors past the host's wrap around. A host whose threads may run
//! on any of its processors ([`groups`] is empty) places nothing.
//!
//! What differs between hosts is in `processors.<host>.rs`: how many processors there are,
//! what groups they are in, and placing a thread in one.

#[cfg(windows)]
#[path = "processors.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "processors.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "processors.macos.rs"]
mod host;

/// The processors of one of the host's groups that may run threads: bit `n` is the group's
/// processor `n`.
pub type Mask = u64;

/// Where one of the kernel's processors runs: a group of the host's, and in it, the processor
/// the thread prefers and every processor of the group it may run on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub group: u16,
    pub number: u8,
    pub mask: Mask,
}

/// How a build that counts places the kernel's threads and the guest's on the host's processors, for whoever
/// measures it: as the word in the file [`Trial::FILE`] beside the kernel's program says. The product has
/// none of it.
#[cfg(all(windows, feature = "counts"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trial {
    /// As the product does.
    Now,
    /// `free`: none of the kernel's threads prefers a processor.
    Free,
    /// `fast`: as that, and the host is told that what the user waits for is to run on its fastest
    /// processors.
    Fast,
}

#[cfg(all(windows, feature = "counts"))]
impl Trial {
    pub const FILE: &str = "processors-trial.txt";

    fn of(said: Option<&str>) -> Self {
        match said.map(str::trim) {
            Some("free") => Trial::Free,
            Some("fast") => Trial::Fast,
            _ => Trial::Now,
        }
    }

    /// What the file says, as it was when this was asked first.
    pub fn asked() -> Self {
        static ASKED: std::sync::OnceLock<Trial> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| {
            let beside = std::env::current_exe().map(|own| own.with_file_name(Self::FILE));
            let said = beside.and_then(std::fs::read_to_string);
            let trial = Self::of(said.ok().as_deref());
            eprintln!("processors: placed as {trial:?} has it");
            trial
        })
    }
}

/// How many processors the host has, in every group, at least 1.
pub fn count() -> usize {
    host::count().max(1)
}

/// The host's groups of processors, by number, each as the processors it may run threads on.
/// Empty where a thread may run on any of the host's processors.
pub fn groups() -> Vec<Mask> {
    host::groups()
}

/// Where the kernel's processor `processor` runs, among the host's `groups`: in the group of
/// the host's processor of that number, counted across the groups in order, and preferring
/// that processor. The kernel's processors past the host's count wrap around. `None` when no
/// group has a processor.
pub fn place_of(groups: &[Mask], processor: usize) -> Option<Place> {
    let total: usize = groups.iter().map(|mask| mask.count_ones() as usize).sum();
    if total == 0 {
        return None;
    }
    let mut left = processor % total;
    for (group, &mask) in groups.iter().enumerate() {
        let here = mask.count_ones() as usize;
        if left < here {
            // The group's processor that is `left`-th among those that run threads.
            let mut bits = mask;
            for _ in 0..left {
                bits &= bits - 1;
            }
            return Some(Place {
                group: u16::try_from(group).ok()?,
                number: bits.trailing_zeros() as u8,
                mask,
            });
        }
        left -= here;
    }
    None
}

/// The number of the host's group that the kernel's processor `processor` runs in, 0 on a host with
/// no groups.
pub fn group_of(groups: &[Mask], processor: usize) -> u32 {
    place_of(groups, processor).map_or(0, |place| u32::from(place.group))
}

/// Where the calling thread ran before [`place`] moved it. It goes back there when this goes.
pub struct Placed(#[allow(dead_code)] Option<host::Before>);

/// Runs the calling thread where the kernel's processor `processor` runs ([`place_of`]), until
/// the returned value goes.
// A macOS host runs no kernel in this process yet.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn place(processor: usize) -> Placed {
    let groups = host::groups();
    Placed(place_of(&groups, processor).and_then(host::place))
}
