//! The guest's processes on Windows: each is a run of the program that holds a compartment
//! ([`crate::kernel::Guest`]), and maps the pieces of the kernel's memory it is given one at a
//! time.

use super::{Begins, Guests, Host, Ready};
use crate::above::Above;
use crate::kernel::{Asked, Ends, Guest, Waiting};
use crate::kernel_place::Place;
use crate::named::{Program, Running};
use crate::start::KERNEL;
use dsx_base::heap;
use dsx_kernel::spaces::{KernelMaps, KernelPlace, Ring};
use dsx_memory::file::Held;
use dsx_memory::Pool;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// The Windows host: guest processes that are each a run of `program`.
pub struct ThisHost {
    /// The program that is the host process of a guest process.
    program: PathBuf,
    /// How many of them the kernel let go of are still there.
    ends: Arc<Ends>,
    asked: Asked,
    /// Where the kernel's memory is, when its code runs in the processes' compartments too.
    kernel: Place,
    /// What the kernel's processors sleep on ([`dsx_kernel::spaces::Spaces::kernel_rings`]).
    rings: OnceLock<Vec<Ring>>,
    /// Whether the processes may be another child's once their program ended.
    empties: AtomicBool,
}

impl ThisHost {
    /// What a process is told as it starts of where the kernel's memory is. An error where the kernel's
    /// code is to run in it and cannot: a compartment has to follow what comes and goes in its process.
    fn place(&self) -> std::io::Result<[u64; KERNEL]> {
        let told = self.kernel.told()?;
        if self.kernel.is_inside() {
            crate::follows::compartments_follow()
                .map_err(|why| std::io::Error::other(crate::hypervisor::explain(&why)))?;
        }
        Ok(told)
    }

    fn rings(&self) -> &[Ring] {
        self.rings.get().map_or(&[], Vec::as_slice)
    }
}

/// The variable of the kernel's process that has the kernel branch as on another processor, by the numbers of
/// `dsx_syscall::defences::Branches`: a test has the code of all of them run on one computer.
#[cfg(target_arch = "x86_64")]
const BRANCHES: &str = "DSX_BRANCHES";

impl Host for ThisHost {
    type Process = Guest;

    fn start(
        &self,
        pool: &Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        // A compartment's process has no pages of the host's among the guest's, and the guest's
        // kernel makes its barriers.
        _begins: Begins,
        program: Option<&Program>,
    ) -> std::io::Result<Guest> {
        let start = |file: &Path, above: Option<&Above>, app: Option<&Program>| {
            let waiting = Waiting::start(
                above,
                file,
                pool,
                &self.asked,
                self.place()?,
                self.rings(),
                false,
            )?
            .empties(self.empties.load(Ordering::Relaxed));
            match app {
                Some(app) => waiting.of_app(app),
                None => waiting,
            }
            .begin(queue_at, queue_pages)
        };
        // Without the process it is to be a child of it would be shown apart from the others. It
        // is for the caller to say whether there may be another.
        if let Some((program, above)) = program.and_then(|it| Some((it, it.above.as_ref()?))) {
            return Ok(start(&program.file, Some(above), Some(program))?.counted(&self.ends));
        }
        let own = program.and_then(|program| {
            // It may have been taken away since it was named, or be kept from starting by the
            // host's own rules. The process is as good without it.
            start(&program.file, None, Some(program))
                .inspect_err(|why| {
                    eprintln!(
                        "a guest process runs from the program of every other, as {} did not \
                         start: {why}",
                        program.file.display()
                    )
                })
                .ok()
        });
        let guest = match own {
            Some(guest) => guest,
            None => start(&self.program, None, None)?,
        };
        Ok(guest.counted(&self.ends))
    }

    /// On x86-64 and on ARM64 (`HOSTED_INSIDE` in the kernel's Kconfig).
    const RUNS_KERNEL: bool = true;

    /// An ARM64 processor's branches are the same in every image: what it needs is on the way into the kernel.
    fn branches(&self) -> u32 {
        #[cfg(target_arch = "x86_64")]
        {
            let own = dsx_syscall::compartment::defences().branches;
            let used = own.or_asked(std::env::var(BRANCHES).ok().as_deref());
            if used != own {
                eprintln!("the kernel branches as on another processor: {used:?}");
            }
            used as u32
        }
        #[cfg(not(target_arch = "x86_64"))]
        0
    }

    fn piece_there(pool: &Pool, piece: u64) -> u16 {
        // What is given as a whole to be read alone is none of what the kernel's code writes.
        match pool.block().is_some_and(|block| block.all.contains(&piece)) {
            true => 0,
            false => pool.piece_held(piece),
        }
    }

    fn kernel_inside(&self, place: &KernelPlace) -> bool {
        let inside = self.kernel.memory(place);
        if inside {
            // The first process waits for the answer. Without this thread it would ask by itself.
            let _ = std::thread::Builder::new()
                .name("follows".into())
                .spawn(crate::follows::compartments_follow);
        }
        inside
    }

    fn kernel_rings(&self, rings: &[Ring]) -> bool {
        self.kernel.is_inside() && self.rings.set(rings.to_vec()).is_ok()
    }

    fn kernel_maps(&self, maps: &KernelMaps) -> Option<u64> {
        self.kernel.maps(maps)
    }

    /// A process takes this host 17 ms from its creation to its first processor, measured on a desktop
    /// PC with Windows 11, and a thread less than 0.1 ms.
    const MAKES_AHEAD: bool = true;

    fn ahead(
        &self,
        pool: &Arc<Pool>,
        running: Option<Arc<Running>>,
    ) -> std::io::Result<Ready<Guest>> {
        // It gets its compartment ready at once, which leads to all that the kernel has.
        if !self.kernel.is_whole() {
            return Err(std::io::Error::other(
                "the kernel did not say yet where its own mappings are",
            ));
        }
        let program = running.as_ref().map(|running| &running.program);
        let file = program.map_or(self.program.as_path(), |it| &it.file);
        let above = program.and_then(|it| it.above.as_deref());
        let mut waiting = Waiting::start(
            above,
            file,
            pool,
            &self.asked,
            self.place()?,
            self.rings(),
            true,
        )?
        .empties(self.empties.load(Ordering::Relaxed));
        if let Some(program) = program {
            waiting = waiting.of_app(program);
        }
        // Also one that nobody takes runs from the program until it ended.
        waiting.keep(Box::new(running));
        let ends = self.ends.clone();
        Ok(Box::new(move |queue_at, queue_pages, _begins| {
            Ok(waiting.begin(queue_at, queue_pages)?.counted(&ends))
        }))
    }

    fn processes_empty(&self, ready: bool) {
        self.empties.store(ready, Ordering::Relaxed);
    }

    fn leaving(&self) -> bool {
        self.ends.leaving()
    }

    fn on_ended(&self, ended: Box<dyn Fn() + Send + Sync>) {
        self.ends.tell(ended);
    }

    fn on_asked(&self, asked: Box<dyn Fn() + Send + Sync>) {
        let _ = self.asked.set(asked);
    }

    fn file_at(pool: &Pool, at: u64) -> Option<(u32, u64)> {
        pool.file_at(at)
    }

    const TELLS_HELD: bool = true;

    const HOLDS_FILES_TO_ITS_END: bool = true;

    fn held(pool: &Pool) -> Vec<Held> {
        let mut held = pool.held_files();
        held.extend(pool.held_pieces());
        held
    }

    fn rest(pool: &Pool) {
        if let Err(why) = pool.rest_code() {
            eprintln!("the kernel's process keeps the pages of its image: {why}");
        }
        let before = heap::committed();
        heap::give_back();
        eprintln!(
            "the kernel's process gave back what it did not use: its heap has {} KiB, and had {} KiB",
            heap::committed() >> 10,
            before >> 10
        );
        #[cfg(feature = "settle-dump")]
        eprintln!("{}", crate::heap_sites::say());
    }

    fn pieces(pool: &Pool) -> Vec<u64> {
        pool.pieces()
    }

    fn shut(pool: &Pool, at: u64, len: u64, shut: bool) -> std::io::Result<()> {
        pool.shut(at, len, shut)
    }
}

impl Guests<ThisHost> {
    /// Guest processes that are each a run of `program`.
    pub fn new(program: PathBuf) -> Self {
        // What the process has for its guest is asked for from here on.
        #[cfg(feature = "settle-dump")]
        crate::heap_sites::start();
        Self::with_host(ThisHost {
            program,
            ends: Arc::default(),
            asked: Asked::default(),
            kernel: Place::default(),
            rings: OnceLock::new(),
            empties: AtomicBool::new(false),
        })
    }
}
