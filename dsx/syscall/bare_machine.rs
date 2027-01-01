//! The compartment itself, on a host that can make one ([`crate::bare`]).

use super::{Controller, Counts, Left, Standing, Start, LOCAL_APIC};
use dsx_memory::Pool;
use std::io::{Error, Result};

#[cfg(target_os = "linux")]
#[path = "bare.linuxX64.rs"]
mod host;
#[cfg(windows)]
#[path = "bare.mingwX64.rs"]
mod host;

/// How many ticks the processor's own counter has in a second. `None` when the host does not say.
pub fn ticks() -> Option<u64> {
    host::ticks().ok().filter(|ticks| *ticks != 0)
}

/// A page of a device's registers ([`Bare::answers`]): what is read at a place in it, or what is written there, which is
/// answered by nothing. Each is a word of 32 bits, as the devices have them that are read and written so.
pub type Registers<'a> = Box<dyn FnMut(u64, Option<u32>) -> u32 + 'a>;

/// Stops a compartment's run from another thread ([`Bare::stopper`]). It may outlive the compartment.
#[derive(Clone)]
pub struct Stopper(host::Stopper);

impl Stopper {
    /// Has the run end with [`Left::Interrupted`], or the next one when none is going on. The one after it
    /// goes on where the code stood.
    pub fn stop(&self) -> Result<()> {
        self.0.stop()
    }
}

/// Interrupts a compartment's processor from another thread ([`Bare::raiser`]), as a device does. It may outlive the
/// compartment.
#[derive(Clone)]
pub struct Raiser(host::Raiser);

impl Raiser {
    /// The interrupt `vector` comes to the processor, once and as soon as the code lets it in. A processor that waits
    /// goes on with it. Nothing happens to one that has not turned its interrupt controller on, and when the
    /// compartment is gone.
    pub fn raise(&self, vector: u8) -> Result<()> {
        self.0.raise(vector)
    }
}

/// A compartment with one processor and the whole of a pool as its memory.
pub struct Bare<'a> {
    host: host::Bare<'a>,
}

impl<'a> Bare<'a> {
    /// One whose memory is `pool`, from address 0. Nothing of the pool is taken for it: what is not there yet comes as the code reaches for it.
    pub fn new(pool: &'a Pool) -> Result<Self> {
        Self::made(pool, None)
    }

    /// As [`Bare::new`], with a run ending at every fault of the code ([`Left::Fault`]), for whoever looks
    /// into it, and with `steps` after every instruction ([`Left::Step`]), but not in the code's own handler
    /// of a fault. An error of the kind
    /// [`std::io::ErrorKind::Unsupported`] where the host has no way for it.
    pub fn watching(pool: &'a Pool, steps: bool) -> Result<Self> {
        Self::made(pool, Some(steps))
    }

    fn made(pool: &'a Pool, watch: Option<bool>) -> Result<Self> {
        if pool.len() > LOCAL_APIC {
            return Err(Error::other(
                "the guest's memory reaches the address of the processor's own interrupt controller",
            ));
        }
        Ok(Self {
            host: host::Bare::new(pool, watch)?,
        })
    }

    /// Has `registers` answer from here on for the page at `page`, which is behind the end of the memory. The code reads and
    /// writes there as on any computer, and a run goes on by itself. There is one such page at most.
    pub fn answers(&mut self, page: u64, registers: Registers<'a>) -> Result<()> {
        if page % dsx_memory::PAGE != 0 || page < self.host.memory() {
            return Err(Error::other(format!(
                "a device's registers at {page:#x} are not a page behind the memory"
            )));
        }
        self.host.answers(page, registers)
    }

    /// What stops its run from another thread. An error of the kind [`std::io::ErrorKind::Unsupported`] on a
    /// host that has no way for it here.
    pub fn stopper(&self) -> Result<Stopper> {
        self.host.stopper().map(Stopper)
    }

    /// What interrupts its processor from another thread.
    pub fn raiser(&self) -> Raiser {
        Raiser(self.host.raiser())
    }

    pub fn counts(&self) -> Counts {
        self.host.counts()
    }

    /// The processor's own interrupt controller. `None` on a host that does not tell.
    pub fn controller(&self) -> Option<Controller> {
        self.host.controller()
    }

    /// Has a run end whenever the code touches a page of these `stretches` of memory, each its first byte and
    /// its length ([`Left::Touch`]). Only for a compartment that is watched ([`Bare::watching`]).
    pub fn look_at(&mut self, stretches: &[(u64, u64)]) -> Result<()> {
        self.host.look_at(stretches)
    }

    /// As [`Bare::look_at`] for all of memory, the code itself among it, or with `false` for none from here on. It
    /// is for a few instructions: each ends the run several times, and once more when it is done ([`Left::Step`]).
    /// The code's time stands still between those.
    pub fn look_at_all(&mut self, all: bool) -> Result<()> {
        self.host.look_at_all(all)
    }

    /// Has a run end after every instruction from here on, and no more where the code touches memory. Only for
    /// a compartment that is watched ([`Bare::watching`]).
    pub fn tell_steps(&mut self) -> Result<()> {
        self.host.tell_steps()
    }

    pub fn start(&mut self, start: &Start) -> Result<()> {
        self.host.start(start)
    }

    /// Runs the code until it leaves. A read that was not answered reads zeros.
    pub fn run(&mut self) -> Result<Left> {
        self.host.run()
    }

    /// Answers the read that the last run ended with.
    pub fn give(&mut self, value: u64) -> Result<()> {
        self.host.give(value)
    }

    /// Has the instruction that the last run ended with fail, as one does for a register that a
    /// processor has not.
    pub fn refuse(&mut self) -> Result<()> {
        self.host.refuse()
    }

    pub fn standing(&self) -> Result<Standing> {
        self.host.standing()
    }
}
