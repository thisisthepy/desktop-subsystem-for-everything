//! The kernels that run now: one process of the host for each distribution that does, with the systems
//! that are on it ([`crate::systems`]).
//!
//! A kernel is here from when something asks for a system of it until its process is gone. Nothing is kept
//! for one that does not run.

use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use dsl_base_protocol::types::{DiskDone, DistributionMemory};

use crate::held::Held;
use crate::orders::Kernel;
use crate::systems::kernel_of;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Now {
    /// The guest's first program takes messages.
    there: bool,
    /// The process is gone, or is not to come any more.
    gone: bool,
    /// The systems to start once the first program is there, and those to write a tarball of.
    wanted: Vec<(String, bool)>,
    /// The number of the last question about memory, and who waits for each answer.
    last: u64,
    asked: BTreeMap<u64, Sender<Vec<DistributionMemory>>>,
    /// Who waits for something to be done with a disk of the user's.
    disks: BTreeMap<u64, Sender<DiskDone>>,
    /// Who waits for the disks of each system to be closed.
    leaving: BTreeMap<String, Sender<String>>,
    /// Why this service ends it itself.
    refused: Option<String>,
}

/// One kernel and what runs on it.
pub struct Guest {
    /// The distribution whose kernel it is.
    pub kernel: String,
    /// Its places at this service have this number. No other kernel of the service ever has it.
    pub number: u64,
    /// The way to its process.
    pub orders: Kernel,
    held: OnceLock<Held>,
    now: Mutex<Now>,
    /// The first program came, or the kernel went.
    changed: Condvar,
}

impl Guest {
    fn new(kernel: &str, number: u64) -> Guest {
        Guest {
            kernel: kernel.to_owned(),
            number,
            orders: Kernel::default(),
            held: OnceLock::new(),
            now: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    /// Whether the system `id` is on this kernel.
    pub fn has(&self, id: &str) -> bool {
        kernel_of(id) == self.kernel
    }

    /// The process has these folders. Once, before it starts.
    pub fn hold(&self, held: Held) {
        let _ = self.held.set(held);
    }

    pub fn held(&self) -> Option<&Held> {
        self.held.get()
    }

    /// The systems that it starts first.
    pub fn first(&self) -> Vec<String> {
        lock(&self.now)
            .wanted
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether the first program is there to be told to start `id` now. If not, it is told once it is.
    pub fn wants(&self, id: &str, export: bool) -> bool {
        let mut now = lock(&self.now);
        if !now.there && !now.wanted.iter().any(|(one, _)| one == id) {
            now.wanted.push((id.to_owned(), export));
        }
        now.there
    }

    /// The first program takes messages. Gives what it is to start.
    pub fn is_there(&self) -> Vec<(String, bool)> {
        let wanted = {
            let mut now = lock(&self.now);
            now.there = !now.gone;
            std::mem::take(&mut now.wanted)
        };
        self.changed.notify_all();
        wanted
    }

    /// It is gone, and answers nothing more.
    pub fn is_gone(&self) {
        {
            let mut now = lock(&self.now);
            (now.there, now.gone) = (false, true);
            now.asked.clear();
            now.disks.clear();
            now.leaving.clear();
        }
        self.changed.notify_all();
    }

    /// Ends it, as what runs in it is not what this service can work with.
    pub fn refuse(&self, why: String) {
        lock(&self.now).refused = Some(why);
        self.orders.press();
    }

    /// Why it was ended with [`Guest::refuse`].
    pub fn refused(&self) -> Option<String> {
        lock(&self.now).refused.clone()
    }

    /// Asks with `ask`, which has the question's number, how much memory its systems use. `None` before
    /// anything of the guest's runs.
    pub fn ask_memory(&self, ask: impl FnOnce(u64)) -> Option<Receiver<Vec<DistributionMemory>>> {
        let mut now = lock(&self.now);
        if !now.there {
            return None;
        }
        now.last += 1;
        let (request, (answers, answer)) = (now.last, channel());
        now.asked.insert(request, answers);
        ask(request);
        Some(answer)
    }

    /// Asks with `ask`, which has the question's number, for something to be done with a disk of the user's.
    /// `None` before the guest is there.
    pub fn ask_disk(&self, ask: impl FnOnce(u64)) -> Option<Receiver<DiskDone>> {
        let mut now = lock(&self.now);
        if !now.there {
            return None;
        }
        now.last += 1;
        let (request, (answers, answer)) = (now.last, channel());
        now.disks.insert(request, answers);
        ask(request);
        Some(answer)
    }

    /// Whether the first program takes messages still.
    pub fn answers(&self) -> bool {
        lock(&self.now).there
    }

    /// The guest did it, or says why not.
    pub fn disk_done(&self, done: DiskDone) {
        if let Some(waits) = lock(&self.now).disks.remove(&done.request) {
            let _ = waits.send(done);
        }
    }

    /// The guest counted the memory.
    pub fn memory_use(&self, request: u64, used: Vec<DistributionMemory>) {
        if let Some(waits) = lock(&self.now).asked.remove(&request) {
            let _ = waits.send(used);
        }
    }

    /// Asks with `ask` for the disks of `id` to be closed, once the first program is there. `None` when the
    /// kernel is gone instead.
    pub fn ask_to_close(&self, id: &str, ask: impl FnOnce()) -> Option<Receiver<String>> {
        let comes = |now: &mut Now| !now.there && !now.gone;
        let mut now = (self.changed.wait_while(lock(&self.now), comes))
            .unwrap_or_else(PoisonError::into_inner);
        if now.gone {
            return None;
        }
        let (answers, answer) = channel();
        now.leaving.insert(id.to_owned(), answers);
        ask();
        Some(answer)
    }

    /// The guest closed the disks of `id`, or says why not.
    pub fn disks_closed(&self, id: &str, failure: String) {
        if let Some(waits) = lock(&self.now).leaving.remove(id) {
            let _ = waits.send(failure);
        }
    }
}

/// The kernels that run, by the distribution of each.
#[derive(Default)]
pub struct Running {
    guests: BTreeMap<String, Arc<Guest>>,
    last: u64,
}

impl Running {
    pub fn get(&self, kernel: &str) -> Option<Arc<Guest>> {
        self.guests.get(kernel).cloned()
    }

    /// One that is about to start.
    pub fn add(&mut self, kernel: &str) -> Arc<Guest> {
        self.last += 1;
        let guest = Arc::new(Guest::new(kernel, self.last));
        self.guests.insert(kernel.to_owned(), Arc::clone(&guest));
        guest
    }

    pub fn remove(&mut self, guest: &Guest) {
        self.guests.remove(&guest.kernel);
    }
}

/// [`Running`] for all of the service's threads.
#[derive(Default)]
pub struct Kernels(Mutex<Running>);

impl Kernels {
    pub fn now(&self) -> MutexGuard<'_, Running> {
        lock(&self.0)
    }

    /// The kernel that the system `id` is on, while it runs.
    pub fn of(&self, id: &str) -> Option<Arc<Guest>> {
        self.now().get(kernel_of(id))
    }

    pub fn all(&self) -> Vec<Arc<Guest>> {
        self.now().guests.values().cloned().collect()
    }

    /// Presses the power button of every one, for those that only start as well.
    pub fn press(&self) {
        self.all().iter().for_each(|guest| guest.orders.press());
    }

    /// Has the kernel `kernel` let go of what nothing uses.
    pub fn let_go(&self, kernel: &str) {
        if let Some(guest) = self.of(kernel) {
            guest.orders.let_go();
        }
    }
}

/// Starts the process of a kernel.
pub trait Starts: Send + Sync {
    /// Starts it, and says at its end that it is gone ([`crate::power::Power::kernel_is_gone`]). An error
    /// says why it did not start.
    fn start(&self, guest: &Arc<Guest>) -> Result<(), String>;
}
