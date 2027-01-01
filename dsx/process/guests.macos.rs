//! The guest's processes on macOS: each is a run of the program that holds a compartment
//! ([`crate::kernel::Guest`]), maps the pieces of the pool it was given, and keeps its own pages
//! side by side in a memory entry of its own. A host page there is 16 KiB and holds four of the guest's: a page of
//! the guest's own among the pool's would take a whole page of the host's, so the kernel's
//! process chooses where each goes among the process's own.

use super::{Begins, Guests, Host};
use crate::kernel::{Asked, Guest};
use crate::kernel_place::Place;
use crate::named::Program;
use dsx_kernel::spaces::{KernelMaps, KernelPlace, Ring};
use dsx_memory::Pool;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// The macOS host: guest processes that are each a run of `program`.
pub struct ThisHost {
    program: PathBuf,
    asked: Asked,
    /// Where the kernel's memory is, once its code is to run in the compartments of the processes too.
    kernel: Place,
    /// Where each processor's word of interrupts is, which it sleeps on.
    rings: OnceLock<Vec<usize>>,
}

impl Host for ThisHost {
    type Process = Guest;

    /// The process puts a page into its own places itself: the kernel's process reaches them
    /// only once the process met it.
    const OWN_UNPLACED: bool = false;
    const OWN_SLOTS: bool = true;

    /// How long a process takes this host was not measured yet. Until it is, none is made ahead.
    const MAKES_AHEAD: bool = false;

    fn start(
        &self,
        pool: &Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        // A compartment's process has no pages of the host's among the guest's, and the guest's
        // kernel makes its barriers.
        _begins: Begins,
        // Every process of this host is a run of the one program.
        _program: Option<&Program>,
    ) -> std::io::Result<Guest> {
        let rings = self.rings.get().map_or(&[][..], Vec::as_slice);
        let queue = (queue_at, queue_pages);
        Guest::start_with(
            &self.program,
            pool,
            queue,
            self.kernel.told()?,
            rings,
            &self.asked,
        )
    }

    /// `HOSTED_INSIDE` in the kernel's Kconfig says the same of its kernel.
    const RUNS_KERNEL: bool = true;

    /// What an ARM64 processor needs is on the way into the kernel, and not in its image.
    fn branches(&self) -> u32 {
        0
    }

    /// A compartment is given each piece of the kernel's memory by itself, so nothing has to follow.
    fn kernel_inside(&self, place: &KernelPlace) -> bool {
        self.kernel.memory(place)
    }

    fn kernel_rings(&self, rings: &[Ring]) -> bool {
        let numbers = rings.iter().map(|ring| ring.number).collect();
        self.kernel.is_inside() && self.rings.set(numbers).is_ok()
    }

    fn kernel_maps(&self, maps: &KernelMaps) -> Option<u64> {
        self.kernel.maps(maps)
    }

    fn on_asked(&self, asked: Box<dyn Fn() + Send + Sync>) {
        let _ = self.asked.set(asked);
    }

    fn file_at(pool: &Pool, at: u64) -> Option<(u32, u64)> {
        pool.file_at(at)
    }

    /// As on Windows. A host page holds four of the guest's, so only the whole host pages inside
    /// the range are shut ([`Pool::shut`]): shutting one would shut its neighbours too.
    fn shut(pool: &Pool, at: u64, len: u64, shut: bool) -> std::io::Result<()> {
        pool.shut(at, len, shut)
    }
}

impl Guests<ThisHost> {
    /// Guest processes that are each a run of `program`.
    pub fn new(program: PathBuf) -> Self {
        Self::with_host(ThisHost {
            program,
            asked: Asked::default(),
            kernel: Place::default(),
            rings: OnceLock::new(),
        })
    }
}
