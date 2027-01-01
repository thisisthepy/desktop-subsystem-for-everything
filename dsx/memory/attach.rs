//! What a compartment does for an address space, and the memory it attaches pages from. Every
//! host's compartment takes them, whether or not the rest of the address space is built there.

use crate::Access;

/// Memory of this process that pages are attached from: `len` bytes at `base`, which stay there
/// until the compartment is told to release them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub base: *mut u8,
    pub len: u64,
    /// Whether the process may write to it at all.
    pub write: bool,
}

/// What an address space asks the host itself for, beside its compartment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A piece of the pool is mapped in the process, or taken out of it.
    Give,
    Take,
    /// Pages of the pool that are detached leave what the host holds for the process.
    LetGo,
    /// Pages of the process's own are made, or dropped.
    Make,
    Drop,
    /// A view of a file is made, or goes.
    View,
    Unview,
    /// Nothing: a change said what the process has already.
    Same,
}

/// What a compartment does for an address space.
pub trait Attach {
    /// What a call fails with. A view of a file that the host refuses becomes one too.
    type Error: From<std::io::Error>;

    /// Attaches the `len` bytes at `at` of `memory` at `guest`, for the code to use as `access`
    /// says. They take the place of what was attached there in one step.
    ///
    /// # Safety
    ///
    /// `memory` is page aligned and stays valid until it is released. The bytes attached are
    /// there until they are detached.
    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Self::Error>;

    /// Detaches what is attached in the `len` bytes at `guest`.
    fn detach(&self, guest: u64, len: u64) -> Result<(), Self::Error>;

    /// Returns once no thread of the process reaches what was detached or replaced before. Until
    /// then one that runs its code may.
    fn settle(&self) -> Result<(), Self::Error>;

    /// As [`Attach::settle`], and calls `asked` once no thread whose code begins to run from then on
    /// reaches what was detached or replaced before. One whose code runs already may until this returns.
    fn settle_after(&self, asked: &dyn Fn()) -> Result<(), Self::Error> {
        self.settle()?;
        asked();
        Ok(())
    }

    /// The kernel's code attached the `len` bytes at `guest` itself, where nothing was. Everything else here
    /// has to know of them from now on.
    fn noted(&self, _guest: u64, _len: u64) {}

    /// The kernel's code took the `len` bytes at `guest` away itself, all of which were attached. It may have
    /// attached others there since, which it has yet to say ([`Attach::noted`]).
    fn taken(&self, _guest: u64, _len: u64) {}

    /// All that the kernel's code did by itself is known, and it does nothing before this process says that it
    /// applied its changes.
    fn tidy(&self) {}

    /// The host has room for the whole piece that the page at `guest` is attached from: the kernel's code may
    /// attach others of it, for as long as this one is there as it is now.
    /// With `fill` the pages behind it in the piece are to be in memory before the code touches them.
    fn has_room(&self, _guest: u64, _fill: bool) {}

    /// `memory`, which nothing is attached from any more, is about to go.
    fn release(&self, memory: Memory) -> Result<(), Self::Error>;

    /// Nothing is attached from `memory` any more, whose pages are about to go. Its addresses stay and are the
    /// next program's memory, so what the compartment has for them may stay too: as [`Attach::release`]
    /// where that is not so.
    fn empties(&self, memory: Memory) -> Result<(), Self::Error> {
        self.release(memory)
    }

    /// Does `work`, which asks the host for `step` and the compartment for nothing. Here for who
    /// wants to know how long each takes.
    fn host<T>(&self, _step: Step, work: impl FnOnce() -> T) -> T {
        work()
    }
}
