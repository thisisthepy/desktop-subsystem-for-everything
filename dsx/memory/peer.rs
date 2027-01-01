//! Another process of the same guest, as far as handing it what both share goes.
//!
//! The kernel's process starts every guest process and gives it its part of the guest: the
//! pool, and a channel for each of its threads. Nothing is inherited. A guest process holds
//! what it was given here and nothing else of the kernel's process.

#[cfg_attr(windows, path = "peer.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "peer.linux.rs")]
#[cfg_attr(target_os = "macos", path = "peer.macos.rs")]
mod host;

#[cfg(target_os = "linux")]
pub use host::Gives;
#[cfg(windows)]
pub use host::Right;
#[cfg(target_os = "macos")]
pub use host::{meet, Pieces};
use std::io::Result;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
#[cfg(target_os = "linux")]
use std::process::Child;

/// A process this one started.
pub struct Peer(host::Peer);

/// Has the host put away what this process alone has in the computer's memory, for as long as `goes_on`
/// says so: for a program of the host's that has nothing to do for a while. Each page is there again, with
/// what is in it, as it is touched. What it has mapped with others stays.
///
/// Returns how many bytes went, and whether it came to the end. [`std::io::ErrorKind::Unsupported`] on a host
/// that has no such call.
pub fn put_own_away(goes_on: &dyn Fn() -> bool) -> Result<(u64, bool)> {
    host::put_own_away(goes_on)
}

impl Peer {
    /// The process `child` is. The peer stays usable after `child` is waited for or dropped.
    #[cfg(target_os = "linux")]
    pub fn of(child: &Child) -> Result<Self> {
        host::Peer::of(child).map(Self)
    }

    /// As [`Peer::of`], for a process that is only being started, and hands over its own memory once it has
    /// one: the file of its `/proc/self/mem`, opened for reading, which `gives` returns once and from then on
    /// not again. Until then nothing of the process is read or written, and every such call fails.
    #[cfg(target_os = "linux")]
    pub fn that_gives(child: &Child, gives: Gives) -> Result<Self> {
        host::Peer::that_gives(child, gives).map(Self)
    }

    /// The process with the host's number `id`: a child of this one that nobody waited for yet, or this
    /// one itself.
    #[cfg(target_os = "linux")]
    pub fn numbered(id: u32) -> Result<Self> {
        host::Peer::numbered(id).map(Self)
    }

    /// The process that `process` is a handle of, with every right. The peer stays usable after
    /// the handle is closed.
    #[cfg(windows)]
    pub fn of(process: &impl AsHandle) -> Result<Self> {
        host::Peer::of(process.as_handle()).map(Self)
    }

    /// Gives the peer a handle of its own to what this process's `handle` names, with `right` to it
    /// and no other, and returns its value in the peer. This process keeps its own.
    ///
    /// A host that hands a process descriptors only over a socket it reads (Linux) has no
    /// such call: its guest process takes them over its socket to the kernel's process.
    #[cfg(windows)]
    pub fn give(&self, handle: usize, right: Right) -> Result<usize> {
        self.0.give(handle, right)
    }

    /// The process `id`, a child of this one, which meets it over Mach once and is answered then
    /// with the piece of `pool` at `at`: no port reaches a process another way. The peer's own
    /// pages are reached from then on. Returns the piece's number too ([`crate::Pool::piece`]).
    #[cfg(target_os = "macos")]
    pub fn meet(id: u32, pool: &crate::Pool, at: u64) -> Result<(Self, u64)> {
        host::Peer::meet(id, pool, at).map(|(peer, made)| (Self(peer), made))
    }

    /// Sends the peer the piece of `pool` at `at`, which the change queued after this tells of
    /// ([`crate::Change::Give`]). Returns the number it is sent as, for that change, and the
    /// piece's own number. It never waits: it fails with [`std::io::ErrorKind::WouldBlock`] while
    /// the peer has not met this process, or has as many pieces to take as the host keeps for
    /// it, which it takes when it applies its changes.
    #[cfg(target_os = "macos")]
    pub fn send_piece(&self, pool: &crate::Pool, at: u64) -> Result<(u64, u64)> {
        self.0.send_piece(pool, at)
    }

    /// Makes a handle of this process's own to what the peer's `handle` names, with the same
    /// rights, and returns it. The peer keeps its own. The value is the peer's word: it may name
    /// anything the peer has, or nothing.
    pub fn fetch(&self, handle: usize) -> Result<usize> {
        self.0.fetch(handle)
    }

    /// As [`Peer::fetch`], and the peer's own is closed, also when this fails: nothing in the peer uses or
    /// closes it any more.
    #[cfg(windows)]
    pub fn take_over(&self, handle: usize) -> Result<usize> {
        self.0.take_over(handle)
    }

    /// Closes the peer's own `handle`, which [`Peer::give`] returned and which nothing in the
    /// peer uses any more. A peer that has ended has none.
    #[cfg(windows)]
    pub fn take(&self, handle: usize) {
        self.0.take(handle)
    }
}

/// The peer's own memory, which the kernel's process reads and writes for the kernel when a page
/// that the peer alone uses is to be read or written, instead of moving the page into the pool.
impl Peer {
    /// Reserves `len` bytes of addresses in the peer and returns where they begin. They take no
    /// memory until they are committed, by the peer or by [`Peer::commit`].
    ///
    /// On Linux the peer's own pages are at the guest's addresses, and at their places on its
    /// shelf inside the host's own pages (`Room`): the peer keeps the addresses
    /// itself.
    #[cfg(windows)]
    pub fn reserve(&self, len: u64) -> Result<u64> {
        let len = usize::try_from(len).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        self.0.reserve(len)
    }

    /// Reserves `len` bytes of addresses in the peer for a pool ([`crate::Pool::open_at`]) and returns
    /// where they begin.
    #[cfg(windows)]
    pub fn reserve_pool(&self, len: u64) -> Result<u64> {
        let len = usize::try_from(len).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        self.0.reserve_for_views(len)
    }

    /// Takes the piece away that the peer has mapped at `address`, and says whether there was one.
    /// Once this returns, nothing in the peer reaches its memory there, a compartment neither, and
    /// none of the peer's threads had to run for it. The addresses stay the pool's.
    #[cfg(windows)]
    pub fn take_piece(&self, address: u64) -> bool {
        self.0.take_view(address)
    }

    /// Has the peer hold no page of what it has mapped in the `len` bytes from `address`, one view of a
    /// section, until it touches it again. The view stays, and what is in the pages.
    ///
    /// None of the peer's threads runs for it, so one that sleeps goes on sleeping. The host has the memory
    /// of a page that this process discards back at once then, and otherwise only when the peer lets go
    /// of it too: a page that several processes touched is each one's.
    #[cfg(windows)]
    pub fn rest(&self, address: u64, len: u64) {
        self.0.rest(address, len as usize)
    }

    /// Has the host put away up to `most` bytes of what the peer alone has in the computer's memory: its own
    /// pages, from `from` on. The peer keeps them with what is in them, and has one back as it touches it.
    /// Pages that others may have too stay, and those that are locked.
    ///
    /// Returns how many bytes went, and where to go on when there may be more. None of the peer's threads
    /// runs for it.
    #[cfg(windows)]
    pub fn put_away(&self, from: u64, most: u64) -> Result<(u64, Option<u64>)> {
        self.0.put_away(from, most)
    }

    /// [`Peer::put_away`] for all that the peer has, for as long as `goes_on` says so: it is asked every
    /// 2 MiB at the latest. Returns how many bytes went, and whether it came to the end.
    #[cfg(windows)]
    pub fn put_all_away(&self, goes_on: &dyn Fn() -> bool) -> Result<(u64, bool)> {
        self.0.put_all_away(goes_on)
    }

    /// How much the peer has worked, as the host counts it. The same number twice says that none of its
    /// threads ran between, so it holds no page that it did not hold before. `None` when the host does not
    /// say.
    #[cfg(windows)]
    pub fn worked(&self) -> Option<u64> {
        self.0.worked()
    }

    /// Has the peer's pages from `address` for `len` bytes, inside a reservation, be there. Those
    /// that were read as zeros; those that were keep what is in them.
    #[cfg(windows)]
    pub fn commit(&self, address: u64, len: u64) -> Result<()> {
        let len = usize::try_from(len).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        self.0.commit(address, len)
    }

    /// Reads the peer's bytes at `address` into `into`. Fails when any of them is not there.
    ///
    /// On Linux the peer's code may not be allowed to read them meanwhile (a page the kernel took
    /// away to learn whether it is used): they are read all the same.
    pub fn read(&self, address: u64, into: &mut [u8]) -> Result<()> {
        self.0.read(address, into)
    }

    /// As [`Peer::read`], but it fails where the peer's code may not read, and leaves nothing there.
    /// Read the other way, private memory with no access has a page of zeros from then on.
    #[cfg(target_os = "linux")]
    pub fn read_allowed(&self, address: u64, into: &mut [u8]) -> Result<()> {
        self.0.read_allowed(address, into)
    }

    /// Has the host put a page of zeros at each of the `len` bytes from `at` where none is, as at a read by the
    /// peer's code, which may read there.
    #[cfg(target_os = "linux")]
    pub fn fill(&self, at: u64, len: u64) -> Result<()> {
        self.0.fill(at, len)
    }

    /// The first of the `len` bytes from `at` where the peer has a page, among the first 512 pages. Nothing comes
    /// there by the question. `None` also where the host does not say.
    #[cfg(target_os = "linux")]
    pub fn first_there(&self, at: u64, len: u64) -> Option<u64> {
        self.0.first_there(at, len)
    }

    /// What each way to read the peer's memory finds in each page of the `len` bytes from `at`, for a message
    /// about a read that failed.
    #[cfg(target_os = "linux")]
    pub fn said_of(&self, at: u64, len: u64) -> String {
        self.0.said_of(at, len)
    }

    /// The peer's memory is written as that of the process `pid` from now on, a child of this one that has
    /// the same memory and stays when the peer itself is killed. It is read as before.
    #[cfg(target_os = "linux")]
    pub fn goes_on_as(&self, pid: i32) {
        self.0.goes_on_as(pid);
    }

    /// Writes `bytes` to the peer's memory at `address`. Fails when any of it is not there.
    ///
    /// On Linux it also fails where the peer's code may not write: the peer has to have applied
    /// the change that lets it ([`crate::Changes::applied`]) first.
    pub fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        self.0.write(address, bytes)
    }
}
