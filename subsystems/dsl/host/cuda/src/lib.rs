//! The host's side of DSL's CUDA.
//!
//! The guest's `libcuda.so.1` and `libnvidia-ml.so.1` (`subsystems/dsl/guest/cuda/`) write what a
//! program calls into rings. Here is who reads them and calls the driver of the host's GPU:
//!
//! - [`serve`]: the calls of one thread, one after another, in the order the program made them;
//! - [`cuda`] and [`nvml`]: each call, made from the same definition as the guest's side, and
//!   what the guest may give the library: handles it was given, the device's memory, and memory
//!   it lent;
//! - [`handles`]: which handles there are;
//! - [`manager`]: what a container is told by the driver's own program;
//! - on Windows, `service` (`service.mingw.rs`): what the guest's kernel connects programs to, a
//!   part of `dsl-hostd`; and `worker` (`worker.mingw.rs`): the process that has the driver's
//!   library for one program of the guest. A driver that brings its process down, or a GPU that is
//!   lost, ends that process alone, and its program is told.
//!
//! On a Linux host the guest has NVIDIA's own library, of the version of the host's driver, and
//! its requests go to that driver ([`driver`]). Other hosts have no CUDA, and the guest has no
//! library then.

pub mod cuda;
pub mod driver;
pub mod handles;
pub mod manager;
pub mod nvml;
pub mod serve;

/// The room a pipe between these processes keeps for bytes on their way. What a call carries goes
/// through memory that both sides have, so little is ever on its way here.
#[cfg(windows)]
const ROOM: u32 = 4096;

#[cfg(windows)]
#[path = "published.mingw.rs"]
pub mod published;
#[cfg(windows)]
#[path = "service.mingw.rs"]
pub mod service;
#[cfg(windows)]
#[path = "shares.mingw.rs"]
mod shares;
#[cfg(windows)]
#[path = "worker.mingw.rs"]
pub mod worker;

use dsl_cuda_calls::{Package, Shared, HANDLE};
use std::io;
use std::sync::Arc;

/// An argument of some bytes that goes by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Bytes<const N: usize>(pub [u8; N]);

impl<const N: usize> Bytes<N> {
    /// `bytes` are as many.
    pub(crate) fn new(bytes: &[u8]) -> Self {
        let mut this = Self([0; N]);
        let len = N.min(bytes.len());
        this.0[..len].copy_from_slice(&bytes[..len]);
        this
    }
}

/// The word at `at`, and 0 where there is none.
pub(crate) fn word_at(bytes: &[u8], at: usize) -> u64 {
    let word = bytes.get(at..at + 8).and_then(|word| word.try_into().ok());
    u64::from_le_bytes(word.unwrap_or_default())
}

/// The half word at `at`, and 0 where there is none.
pub(crate) fn half_at(bytes: &[u8], at: usize) -> u32 {
    let half = bytes.get(at..at + 4).and_then(|half| half.try_into().ok());
    u32::from_le_bytes(half.unwrap_or_default())
}

pub(crate) fn put_word(bytes: &mut [u8], at: usize, word: u64) {
    bytes[at..at + 8].copy_from_slice(&word.to_le_bytes());
}

/// Memory that a program of the guest lent, for as long as this is there.
pub trait Memory: Send + Sync {
    /// Where this process has it.
    fn at(&self) -> u64;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A part of a file that a program of the guest lent, read several pieces at a time.
///
/// A piece is read from where a page of the file begins, which may be before what was asked for, into memory
/// that begins at a multiple of [`WHOLE`].
pub trait Contents {
    /// How many bytes come before byte `at` of the part in the piece that has it.
    fn before(&self, at: u64) -> usize;
    /// Begins to read piece number `piece`, `room` bytes, from byte `at`.
    ///
    /// # Safety
    ///
    /// `into` has the room, which nothing else uses until the piece has ended or this is gone.
    unsafe fn begin(&mut self, piece: usize, at: u64, into: *mut u8, room: usize)
        -> io::Result<()>;
    /// Waits for it, and says how many bytes of the part are there from byte `at` on.
    fn end(&mut self, piece: usize, at: u64) -> io::Result<usize>;
}

/// What gives a library's function of a name, or null.
pub type Find = Box<dyn FnMut(&'static str) -> *const ()>;

/// What became of asking for one of NVIDIA's libraries. Lines are for the person at the program.
pub enum Opened {
    Here(Find),
    /// It has to be fetched first, which the line says with what there is to know.
    Later(String),
    /// So many percent of it are there.
    Coming(u64),
    None(String),
}

/// What the memory for [`Contents`] is multiples of.
pub const WHOLE: usize = 4096;

/// What the host's side needs of the program it works for.
pub trait Program: Send + Sync {
    /// Waits for the part of a file the program lent from `address` on, to be read `pieces` at a time. `None`
    /// when it will not come.
    fn lent_file(&self, address: u64, len: u64, pieces: usize) -> Option<Box<dyn Contents>>;
    /// Waits for the memory the program lent from `address` on. `None` when it will not come.
    fn lent(&self, address: u64, len: u64) -> Option<Arc<dyn Memory>>;
    /// Has the program run its function `id`, and gives what it returned, or 0 when the program is
    /// gone.
    fn ask(&self, id: u64, given: [u64; 2]) -> u64;
    /// Has other programs find what the driver knows by `known`, by the bytes given back, until
    /// [`Program::unshare`]. What an [`Shared::Allocation`] is known by, a handle of this process,
    /// is not this process's any more. `None` when nobody could find it.
    fn share(&self, what: Shared, known: &[u8; HANDLE]) -> Option<[u8; HANDLE]>;
    /// What a program shared by that name, as the driver takes it here. The handle of an
    /// [`Shared::Allocation`] is this process's, for [`Program::close`].
    fn shared(&self, what: Shared, name: &[u8; HANDLE]) -> Option<[u8; HANDLE]>;
    /// Nobody finds it from now on.
    fn unshare(&self, name: &[u8; HANDLE]);
    /// Closes a handle that [`Program::shared`] gave.
    fn close(&self, handle: u64);
    /// Where a line for the log goes.
    fn say(&self, line: &str);
    /// Waits for the part of a file the program lent from `address` on, to have it in memory as the
    /// file is. `None` when it will not come, or cannot be had so.
    fn lent_view(&self, address: u64, len: u64) -> Option<Arc<dyn Memory>>;
    /// Opens a package of NVIDIA's of a version on the host. With `fetch` one that is not there is
    /// fetched: the first call begins that, and each waits until it is further by a percent, or done.
    fn open_package(&self, package: &'static Package, version: &str, fetch: bool) -> Opened;
    /// Whether the driver printed something for the program (what its kernels print), as
    /// `OUTPUT` and `ERRORS` of the calls.
    fn printed(&self) -> u64;
    /// What it printed for one of them, which is then the program's to write.
    fn take_printed(&self, which: u64) -> Vec<u8>;
}
