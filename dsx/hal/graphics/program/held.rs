//! What a process of the host holds in memory, by owner, and the lines that say it in a log.

/// KiB to whole MiB, rounded to nearest.
pub fn mib(kb: u64) -> u64 {
    (kb + 512) / 1024
}

/// What a host process holds, in KiB, as far as the platform can tell; `None` where it
/// cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeldMemory {
    /// Resident in RAM.
    pub working_set_kb: Option<u64>,
    /// Committed to the process alone, resident or not.
    pub private_kb: Option<u64>,
    /// The GPU's own memory the process uses.
    pub gpu_local_kb: Option<u64>,
    /// System memory the GPU maps for the process.
    pub gpu_non_local_kb: Option<u64>,
}

/// The log line a give-back writes: what the process held before it and holds after, in
/// MiB, with `?` for what could not be read.
pub fn held_line(before: &HeldMemory, after: &HeldMemory) -> String {
    let show = |kb: Option<u64>| kb.map_or("?".to_string(), |kb| mib(kb).to_string());
    let part = |b: Option<u64>, a: Option<u64>| format!("{} -> {} MiB", show(b), show(a));
    format!(
        "working set {}, private {}, GPU memory {}, GPU-mapped system memory {}",
        part(before.working_set_kb, after.working_set_kb),
        part(before.private_kb, after.private_kb),
        part(before.gpu_local_kb, after.gpu_local_kb),
        part(before.gpu_non_local_kb, after.gpu_non_local_kb),
    )
}

/// Where a host process's committed (private) memory goes, by owner, in KiB, as far as the
/// platform can tell; `None` where it cannot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommittedMemory {
    /// All committed private memory, from the platform's counters.
    pub private_kb: Option<u64>,
    /// Committed private pages found by walking the address space.
    pub walked_private_kb: u64,
    /// Of those: the process's default heap, which the process's own allocations use.
    pub process_heap_kb: u64,
    /// Of those: every other heap (drivers' and libraries' own), and how many there are.
    pub other_heaps_kb: u64,
    pub other_heaps: u32,
    /// Of those: write-combined or uncached pages, which only GPU drivers map.
    pub gpu_mapped_kb: u64,
    /// Of those: the rest, allocated straight from the system (drivers, thread stacks).
    pub direct_kb: u64,
    /// The largest private allocations of any owner (heap segments included), largest first:
    /// a driver's pool shows up here by its size.
    pub largest_private_kb: Vec<u64>,
    /// What the process's own allocator has handed out and not freed.
    pub own_live_kb: Option<u64>,
    pub gpu_local_kb: Option<u64>,
    pub gpu_non_local_kb: Option<u64>,
    /// What the default heap has handed out and what it keeps free but committed, where the
    /// platform says.
    pub process_heap_use: Option<HeapUse>,
}

/// What one heap holds, in KiB: what it has handed out (to the process's own allocator and to
/// every library that allocates from the same heap) and the free memory it keeps committed for
/// the next allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapUse {
    pub busy_kb: u64,
    pub free_kb: u64,
}

/// The part of a log line that says whose a default heap's memory is: the process's own
/// allocations (`own_kb`, when its allocator counts them), the rest of what is handed out
/// (the system libraries and drivers loaded in the process, which allocate from the same
/// heap), and the free memory kept committed. `None` when the heap's use is not known.
pub fn heap_use_part(own_kb: Option<u64>, heap: Option<&HeapUse>) -> Option<String> {
    let heap = heap?;
    let others = own_kb.map_or("?".to_string(), |own| {
        mib(heap.busy_kb.saturating_sub(own)).to_string()
    });
    Some(format!(
        "handed out {}, of which {} to the libraries and drivers in the process; free but kept \
         committed {}",
        mib(heap.busy_kb),
        others,
        mib(heap.free_kb)
    ))
}

/// A host process's committed memory split finer than [`CommittedMemory`], for a process whose
/// memory at rest nobody has broken down yet (the graphics renderer's), in KiB: what its thread
/// stacks hold, and what the modules it loaded (the graphics driver above all) keep in the
/// writable parts of their images, which the commit counts as the process's own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FloorMemory {
    /// All committed private memory, from the platform's counters.
    pub private_kb: Option<u64>,
    /// Committed private pages found by walking the address space.
    pub walked_private_kb: u64,
    /// Of those: the default heap, where the process's own allocations and most libraries' go.
    pub process_heap_kb: u64,
    /// How many other heaps there are (their pages are among what was allocated directly).
    pub other_heaps: u32,
    /// Of those: write-combined or uncached pages, which only GPU drivers map.
    pub gpu_mapped_kb: u64,
    /// Of those: thread stacks, and how many threads have one.
    pub stacks_kb: u64,
    pub stacks: u32,
    /// Of those: the rest, allocated straight from the system.
    pub direct_kb: u64,
    /// The largest private allocations that are not stacks, largest first.
    pub largest_private_kb: Vec<u64>,
    /// Committed writable pages of loaded modules' images (their data, and the copy-on-write
    /// pages the system charges as the process's), and the modules that hold the most, by file
    /// name, largest first.
    pub module_data_kb: u64,
    pub largest_modules: Vec<(String, u64)>,
    /// What the default heap has handed out and keeps free but committed, where the platform
    /// says.
    pub process_heap_use: Option<HeapUse>,
}

/// The part of a log line that breaks `f` down by owner, in MiB.
pub fn floor_line(f: &FloorMemory) -> String {
    let walked = f.process_heap_use.as_ref().map_or(String::new(), |heap| {
        format!(
            " (handed out {}, free but kept committed {})",
            mib(heap.busy_kb),
            mib(heap.free_kb)
        )
    });
    let tenths = |kb: u64| format!("{:.1}", kb as f64 / 1024.0);
    let largest: Vec<String> = f.largest_private_kb.iter().map(|kb| tenths(*kb)).collect();
    let modules: Vec<String> = f
        .largest_modules
        .iter()
        .map(|(name, kb)| format!("{name} {}", tenths(*kb)))
        .collect();
    format!(
        "private {} MiB ({} found in private pages); default heap {}{walked}; {} other heaps \
         among what was allocated directly; GPU-mapped {}; thread stacks {} in {}; allocated \
         directly {} (largest allocations {} MiB); module data {} ({} MiB)",
        f.private_kb
            .map_or("?".to_string(), |kb| mib(kb).to_string()),
        mib(f.walked_private_kb),
        mib(f.process_heap_kb),
        f.other_heaps,
        mib(f.gpu_mapped_kb),
        mib(f.stacks_kb),
        f.stacks,
        mib(f.direct_kb),
        if largest.is_empty() {
            "none".to_string()
        } else {
            largest.join(", ")
        },
        mib(f.module_data_kb),
        if modules.is_empty() {
            "none".to_string()
        } else {
            modules.join(", ")
        },
    )
}

/// The log line that breaks a host process's committed memory down by owner, in MiB.
pub fn committed_line(c: &CommittedMemory) -> String {
    let show = |kb: Option<u64>| kb.map_or("?".to_string(), |kb| mib(kb).to_string());
    let largest: Vec<String> = c
        .largest_private_kb
        .iter()
        .map(|kb| format!("{:.1}", *kb as f64 / 1024.0))
        .collect();
    let walked = heap_use_part(c.own_live_kb, c.process_heap_use.as_ref())
        .map_or(String::new(), |part| format!("; {part}"));
    let mut line = format!(
        "committed memory by owner: private {} MiB ({} found); default heap {} (the window \
         manager's own allocations {}{walked}); {} other heaps {}; GPU-mapped {}; allocated \
         directly {} (largest allocations {} MiB)",
        show(c.private_kb),
        mib(c.walked_private_kb),
        mib(c.process_heap_kb),
        show(c.own_live_kb),
        c.other_heaps,
        mib(c.other_heaps_kb),
        mib(c.gpu_mapped_kb),
        mib(c.direct_kb),
        if largest.is_empty() {
            "none".to_string()
        } else {
            largest.join(", ")
        },
    );
    line.push_str(&format!(
        "; GPU memory {} MiB, GPU-mapped system memory {} MiB",
        show(c.gpu_local_kb),
        show(c.gpu_non_local_kb)
    ));
    line
}
