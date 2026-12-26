//! The pool: the memory a guest's kernel hands out as pages.
//!
//! The kernel's process makes it. A page has one place in host memory however many processes
//! use it: a guest process is given the pieces of the pool that hold the pages it shares with
//! others, and maps those alone. The pool takes address space for its whole length at once, and
//! host memory only for the pieces that hold pages in use, so a guest that uses little costs the
//! host little.

use crate::PAGE;
#[cfg(any(windows, target_os = "macos"))]
use crate::VIEW;
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};
use std::sync::{Mutex, MutexGuard};

#[cfg_attr(windows, path = "pool.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "pool.linux.rs")]
#[cfg_attr(target_os = "macos", path = "pool.macos.rs")]
mod host;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use host::Behind;
#[cfg(target_os = "linux")]
pub use host::PoolFile;
#[cfg(windows)]
pub(crate) use host::{protect, Section, Tables};

/// The whole pieces of a kernel's memory that hold its `code` and its `constants`, which are one block
/// ([`Pool::commit_block`]). `None` where they do not lie side by side, each from a piece's first byte.
pub fn constant_block(
    code: &std::ops::Range<u64>,
    constants: &std::ops::Range<u64>,
) -> Option<std::ops::Range<u64>> {
    let follows = code.end.next_multiple_of(crate::VIEW) == constants.start;
    (code.start % crate::VIEW == 0 && !code.is_empty() && !constants.is_empty() && follows)
        .then(|| code.start..constants.end.next_multiple_of(crate::VIEW))
}

/// Pieces of a pool side by side that another process is given as one, or as two where the first of them
/// are of the kernel's image file ([`Pool::commit_block`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Block {
    /// The bytes of the pool.
    pub all: std::ops::Range<u64>,
    /// Up to which of them they are the image file's, whole pieces: the start where none is.
    pub file_end: u64,
    /// Which byte of the file is the first one.
    pub from: u64,
}

impl Block {
    /// One with nothing of a file.
    pub fn of_memory(all: std::ops::Range<u64>) -> Self {
        Self {
            file_end: all.start,
            all,
            from: 0,
        }
    }

    /// What of it is given at once and holds the byte at `at`, and whether that is the file's.
    pub fn part_at(&self, at: u64) -> Option<(std::ops::Range<u64>, bool)> {
        let file = at < self.file_end;
        let part = match file {
            true => self.all.start..self.file_end,
            false => self.file_end..self.all.end,
        };
        part.contains(&at).then_some((part, file))
    }
}

/// One process's view of a pool.
pub struct Pool {
    host: host::Section,
    len: u64,
    // How many bytes of addresses follow the pages, for pages of files.
    room: u64,
    // The addresses of the window that follows the pages and the room, for the process that made
    // both of them so ([`Pool::for_kernel_with_window`]).
    #[cfg(any(windows, target_os = "macos"))]
    behind: Option<std::sync::Arc<Behind>>,
    // How many bytes of addresses the pieces go in that this process can be given: more than `len`
    // where it is given those of the window too ([`Pool::open_with_window`]).
    #[cfg(any(windows, target_os = "macos"))]
    reach: u64,
    // By its place in the room, what each piece shows: the file's handle, and where in it the
    // piece begins.
    files: Mutex<BTreeMap<u64, (u32, u64)>>,
    // By its place in the pool, what each piece of the kernel's image file shows: the file's
    // handle, and where in it the piece begins ([`Pool::show_code`]).
    code: Mutex<BTreeMap<u64, (u32, u64)>>,
    // Where the last of those pieces ends: a page past it is none of them, without the lock.
    code_end: std::sync::atomic::AtomicU64,
    // By its place in the pool, each piece that is lent ([`Pool::lend`]): the file it is now, and
    // where in it the piece is.
    #[cfg(unix)]
    lent: Mutex<BTreeMap<u64, (std::sync::Arc<std::os::fd::OwnedFd>, u64)>>,
    // Whether any piece is lent: a page is none of them without the lock while none is.
    #[cfg(unix)]
    lending: std::sync::atomic::AtomicUsize,
}

impl Pool {
    /// A pool of up to `len` bytes, a whole number of pages. No page of it is committed yet.
    pub fn create(len: u64) -> Result<Self> {
        Self::make(len, 0, crate::VIEW)
    }

    /// A pool as [`Pool::create`] makes it, with `room` bytes of addresses right after its
    /// pages, in this process only. Pages of host files are shown there ([`Pool::show_file`]),
    /// so a kernel reaches them at addresses that follow its memory's. The room takes no
    /// memory. It is a whole number of pieces of [`crate::VIEW`] bytes, and so is `len`.
    pub fn with_room(len: u64, room: u64) -> Result<Self> {
        if len % crate::VIEW != 0 || room % crate::VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a pool with room for files is whole pieces, and so is the room",
            ));
        }
        Self::make(len, room, crate::VIEW)
    }

    /// A pool as [`Pool::with_room`] makes it, whose first page is at a multiple of `block`
    /// bytes in this process: the largest block of pages a kernel hands out at once. A kernel
    /// takes a page's place in its block from the page's address alone, so in memory that began
    /// anywhere else it would take one page's bytes for another's. `block` is a power of two. It
    /// costs addresses while the pool is made, and no memory.
    pub fn for_kernel(len: u64, room: u64, block: u64) -> Result<Self> {
        let block = Self::kernels(len, room, block)?;
        Self::make(len, room, block)
    }

    /// As [`Pool::for_kernel`], with a window of `window` bytes of addresses right behind the pool's
    /// own and its room's, so that one range of addresses holds all that the kernel has at its
    /// addresses. The window's own memory ([`crate::Window::own`]) is in pieces as the pool's is, each
    /// of which another process can be given: [`Pool::piece`] answers for them, by their place
    /// counted from the pool's first page ([`Pool::inside_len`]).
    ///
    /// Behind the window are `tables` bytes of addresses for a table of the kernel's process
    /// ([`crate::table::Table::beside`]), whose pieces another process can be given as well, and behind
    /// those which parts of the pool are there ([`Pool::parts`]). All four are whole pieces, and
    /// `tables` may be 0: nothing follows the window then.
    #[cfg(windows)]
    pub fn for_kernel_with_window(
        len: u64,
        room: u64,
        window: u64,
        tables: u64,
        block: u64,
    ) -> Result<(Self, crate::Window)> {
        let block = Self::kernels(len, room, block)?;
        if window == 0 || window % VIEW != 0 || tables % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a window behind a pool is whole pieces",
            ));
        }
        // Which memory is there is told behind the table, to whoever has the table.
        let whole = match tables {
            0 => 0,
            tables => tables + Tables::ready_len(len),
        };
        let (mut host, base) = host::Section::create_with_behind(len, room, window + whole, block)?;
        let tables = match tables {
            0 => None,
            // SAFETY: the placeholder that was made for all of them, which nothing else uses.
            tables => Some(unsafe { Tables::behind(base, window, tables, whole) }?),
        };
        let behind = std::sync::Arc::new(Behind::new(window, tables));
        // SAFETY: the placeholder that was made for the window, which nothing else uses.
        let window = unsafe { crate::Window::behind(base, behind.clone()) };
        if behind.tables().is_some() {
            host.ready_behind(&behind)?;
        }
        let pool = Self {
            behind: Some(behind),
            ..Self::over(host, len, room)
        };
        Ok((pool, window))
    }

    /// As the other: the pool, its room, the window and the table are one range of addresses.
    #[cfg(target_os = "macos")]
    pub fn for_kernel_with_window(
        len: u64,
        room: u64,
        window: u64,
        tables: u64,
        block: u64,
    ) -> Result<(Self, crate::Window)> {
        let block = Self::kernels(len, room, block)?;
        if window == 0 || window % VIEW != 0 || tables % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a window behind a pool is whole pieces",
            ));
        }
        let (host, behind) = host::Section::create_with_behind(len, room, window, tables, block)?;
        let window = crate::Window::behind(behind.clone());
        let pool = Self {
            behind: Some(behind),
            ..Self::over(host, len, room)
        };
        Ok((pool, window))
    }

    /// As [`Pool::for_kernel`], in a file of its own in `folder`: a file system in memory that is
    /// this program's alone and that gives a file its memory page by page (tmpfs mounted with
    /// `huge=never`). [`Pool::pages_alone`] says so then.
    #[cfg(target_os = "linux")]
    pub fn for_kernel_in(
        len: u64,
        room: u64,
        block: u64,
        folder: &std::path::Path,
    ) -> Result<Self> {
        let block = Self::kernels(len, room, block)?;
        let host = host::Section::create_in(len, room, block, folder)?;
        Ok(Self::over(host, len, room))
    }

    /// Whether the host has each page of the pool in a page of its own, whatever its settings
    /// for shared memory say. What a driver of the host's still holds of a page that was given
    /// back ([`Pool::discard`]) is then no page of the pool's any more. Memory the host has in
    /// larger parts is not taken out of the pool while somebody holds any page of the part.
    pub fn pages_alone(&self) -> bool {
        #[cfg(target_os = "linux")]
        let alone = self.host.pages_alone();
        #[cfg(not(target_os = "linux"))]
        let alone = false;
        alone
    }

    /// What a kernel's memory of `len` bytes with `room` more begins at a multiple of.
    fn kernels(len: u64, room: u64, block: u64) -> Result<u64> {
        if len == 0 || len % crate::VIEW != 0 || room % crate::VIEW != 0 || !block.is_power_of_two()
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a kernel's memory and its room are whole pieces, and its block a power of two",
            ));
        }
        Ok(block.max(crate::VIEW))
    }

    fn make(len: u64, room: u64, block: u64) -> Result<Self> {
        if len == 0 || len % PAGE != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a pool is a whole number of pages",
            ));
        }
        Ok(Self::over(
            host::Section::create(len, room, block)?,
            len,
            room,
        ))
    }

    fn over(host: host::Section, len: u64, room: u64) -> Self {
        Self {
            host,
            len,
            room,
            #[cfg(any(windows, target_os = "macos"))]
            behind: None,
            #[cfg(any(windows, target_os = "macos"))]
            reach: len,
            files: Mutex::default(),
            code: Mutex::default(),
            code_end: Default::default(),
            #[cfg(unix)]
            lent: Mutex::default(),
            #[cfg(unix)]
            lending: Default::default(),
        }
    }

    /// This process's handle of the pool. Another process opens the pool from a handle of its
    /// own to the same thing, which whoever started it gives it.
    #[cfg(target_os = "linux")]
    pub fn handle(&self) -> usize {
        self.host.handle()
    }

    /// Addresses for a pool of `len` bytes that another process made, with the one of its pieces
    /// that came first through `pieces`: the process is given each other piece it is to reach the
    /// same way ([`Pool::give`]).
    #[cfg(target_os = "macos")]
    pub fn open(pieces: crate::peer::Pieces, len: u64) -> Result<Self> {
        Self::open_with_window(pieces, len, len)
    }

    /// As [`Pool::open`], with addresses for all that its maker has there, `reach` bytes of them
    /// ([`Pool::inside_len`]): the process can be given the pieces of the window's own memory too.
    #[cfg(target_os = "macos")]
    pub fn open_with_window(pieces: crate::peer::Pieces, len: u64, reach: u64) -> Result<Self> {
        Self::check_reach(len, reach)?;
        Ok(Self {
            reach,
            ..Self::over(host::Section::open(pieces, reach)?, len, 0)
        })
    }

    /// Opens a pool of `len` bytes from the handle its maker gave.
    ///
    /// # Safety
    ///
    /// `handle` is this process's own handle of a pool of `len` bytes, from [`Pool::handle`]
    /// of the process that made it, and nothing else uses or closes it.
    #[cfg(target_os = "linux")]
    pub unsafe fn open(handle: usize, len: u64) -> Result<Self> {
        Ok(Self {
            // SAFETY: the caller's contract.
            host: unsafe { host::Section::open(handle, len)? },
            len,
            room: 0,
            files: Mutex::default(),
            code: Mutex::default(),
            code_end: Default::default(),
            #[cfg(unix)]
            lent: Mutex::default(),
            #[cfg(unix)]
            lending: Default::default(),
        })
    }

    /// Addresses for a pool of `len` bytes that another process made, with none of its pieces
    /// yet: the process is given each piece it is to reach ([`Pool::give`]).
    #[cfg(windows)]
    pub fn open(len: u64) -> Result<Self> {
        Self::open_with_window(len, len)
    }

    /// As [`Pool::open_with_window`], at the addresses from `at` that the maker reserved in this
    /// process ([`crate::Peer::reserve_pool`]). The maker may take a piece away there by itself
    /// ([`crate::Peer::take_piece`]) before this process does.
    ///
    /// # Safety
    ///
    /// `at` is where such `reach` bytes begin, which nothing else in this process uses.
    #[cfg(windows)]
    pub unsafe fn open_at(at: u64, len: u64, reach: u64) -> Result<Self> {
        Self::check_reach(len, reach)?;
        Ok(Self {
            reach,
            ..Self::over(host::Section::open_at(at as *mut u8, reach), len, 0)
        })
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn check_reach(len: u64, reach: u64) -> Result<()> {
        if reach < len || (reach > len && (len % VIEW != 0 || reach % VIEW != 0)) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "what follows a pool begins and ends with a piece",
            ));
        }
        Ok(())
    }

    /// As [`Pool::open`], with addresses for all that its maker has there, `reach` bytes of them
    /// ([`Pool::inside_len`]): the process can be given the pieces of the window's own memory too.
    #[cfg(windows)]
    pub fn open_with_window(len: u64, reach: u64) -> Result<Self> {
        Self::check_reach(len, reach)?;
        Ok(Self {
            reach,
            ..Self::over(host::Section::open(reach)?, len, 0)
        })
    }

    /// How many bytes of addresses there are from the pool's first page to the end of all that the
    /// kernel has there: the pool, its room for files, and the window and the table where those lie
    /// behind them.
    pub fn inside_len(&self) -> u64 {
        let len = self.len + self.room;
        #[cfg(any(windows, target_os = "macos"))]
        let len = match &self.behind {
            Some(behind) => len + behind.whole(),
            None => len.max(self.reach),
        };
        len
    }

    /// Where the window that lies behind the pool begins, counted from the pool's first page.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn window_at(&self) -> u64 {
        self.len + self.room
    }

    /// What lies behind the pool in this process, which made it so.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn behind(&self) -> Option<&std::sync::Arc<Behind>> {
        self.behind.as_ref()
    }

    /// Gives `there`, another view of this pool in this process, the piece at `at`, as another process is
    /// given it.
    #[cfg(windows)]
    pub fn give_beside(&self, there: &Pool, at: u64) -> Result<()> {
        let (handle, _) = self.piece(at).ok_or(ErrorKind::NotFound)?;
        let handle = host::again(handle as _)? as usize;
        // SAFETY: the handle was made for this alone.
        unsafe { there.give(at, handle) }
    }

    /// Has the `len` bytes from `at`, whole pieces of which there is none yet, be there as one block:
    /// another process is given all of them at once ([`Pool::piece`] says the same of each), and only to
    /// read. For what the kernel never frees and no page of a process is in. The pool has one at the most,
    /// and whoever opens the pool is to know of it ([`Pool::with_block`]).
    ///
    /// Its first pieces may be those of `code`, an image file, which take no memory: they are the host's
    /// cache of the file in every process, and a write to one is a fault in each. `code` stays open as
    /// long as the pool.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn commit_block(&self, block: &Block, code: Option<&crate::CodeFile>) -> Result<()> {
        let all = &block.all;
        self.check(all.start, all.end.saturating_sub(all.start))?;
        let of_file = block.file_end - all.start;
        let there = code.map_or(0, |code| code.bytes().len() as u64);
        if block
            .from
            .checked_add(of_file)
            .is_none_or(|end| end > there.max(block.from))
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the block has more of the image file than there is",
            ));
        }
        self.host.commit_block(block, code.map(|code| &code.host))
    }

    /// This pool, which another process made, whose maker has `block` in one ([`Pool::commit_block`]).
    #[cfg(any(windows, target_os = "macos"))]
    pub fn with_block(self, block: Block) -> Result<Self> {
        let all = &block.all;
        self.check(all.start, all.end.saturating_sub(all.start))?;
        self.host.has_block(block)?;
        Ok(self)
    }

    /// What is one block of the pool, if anything is.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn block(&self) -> Option<&Block> {
        self.host.block()
    }

    /// Where what a process is given for the byte at `at` begins: its piece, or the block it is in.
    pub fn start_of(&self, at: u64) -> u64 {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some((part, _)) = self.host.block().and_then(|block| block.part_at(at)) {
            return part.start;
        }
        at - at % crate::VIEW
    }

    /// How many bytes the piece that begins at `at` has: fewer than others only at the end of a
    /// pool that is no whole number of pieces.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn piece_len(&self, at: u64) -> u64 {
        // A process that opened the pool has a block as one piece.
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(len) = self.host.given_block_at(at) {
            return len;
        }
        match self.len.checked_sub(at) {
            Some(left) if left > 0 => left.min(crate::VIEW),
            _ => crate::VIEW,
        }
    }

    /// Whether a piece that this process can be given holds `at`.
    #[cfg(any(windows, target_os = "macos"))]
    fn check_piece(&self, at: u64) -> Result<()> {
        match at < self.reach {
            true => Ok(()),
            false => Err(Error::new(
                ErrorKind::InvalidInput,
                "the piece is not inside the pool or its window",
            )),
        }
    }

    /// The piece of [`crate::VIEW`] bytes that holds the page at `at`, as this process has it:
    /// its handle here, and a number no other piece of this process had. `None` when it has none.
    /// The handle stays this pool's: another process is given a duplicate.
    ///
    /// A place behind the pool and its room is one in the window that was made there
    /// ([`Pool::for_kernel_with_window`]), and the piece is one of the window's own memory.
    ///
    /// A host whose processes map pages of the pool straight from its file (Linux) has no
    /// pieces, and says `None`.
    pub fn piece(&self, at: u64) -> Option<(usize, u64)> {
        #[cfg(any(windows, target_os = "macos"))]
        if let (Some(behind), Some(at)) = (&self.behind, at.checked_sub(self.len + self.room)) {
            return behind.piece(at);
        }
        self.check(at, 1).ok()?;
        self.host.piece(at)
    }

    /// What `act` makes of the piece that holds the page of the pool's at `at`, as [`Pool::piece`] says it,
    /// or `None` where there is none. Nobody lets go of the piece meanwhile, so that also who does not
    /// know that somebody uses it can give it to another process. `act` calls nothing of the pool's.
    #[cfg(windows)]
    pub fn with_piece<T>(&self, at: u64, act: impl FnOnce(usize, u64) -> T) -> Option<T> {
        self.check(at, 1).ok()?;
        self.host.with_piece(at, act)
    }

    /// Maps the piece whose handle is `handle` where the piece that holds `at` goes, in place of
    /// what this process had there, and closes the handle: the view alone keeps the piece.
    ///
    /// # Safety
    ///
    /// `handle` is this process's own handle of that piece of a pool of this length, from
    /// [`Pool::piece`] of the process that made it, and nothing else uses or closes it.
    #[cfg(windows)]
    pub unsafe fn give(&self, at: u64, handle: usize) -> Result<()> {
        self.check_piece(at)?;
        // SAFETY: the caller's contract.
        unsafe { self.host.give(at, handle) }
    }

    /// Maps the piece that came as number `number`, the next one, where the piece that holds `at`
    /// goes, in place of what this process had there. The kernel's process sent it before it told
    /// of it ([`crate::Peer::send_piece`]). Fails for any other piece than the one that came.
    #[cfg(target_os = "macos")]
    pub fn give(&self, at: u64, number: u64) -> Result<()> {
        self.check_piece(at)?;
        self.host.give(at, number)
    }

    /// A port that names the piece that holds `at`, by which another process maps it, and the
    /// piece's number. One that is not there is made.
    #[cfg(target_os = "macos")]
    pub(crate) fn share(&self, at: u64) -> Result<(crate::mach::Right, u64)> {
        if let (Some(behind), Some(at)) = (&self.behind, at.checked_sub(self.len + self.room)) {
            return behind.share(at);
        }
        self.check(at, 1)?;
        self.host.share(at)
    }

    /// Whether this process was given the piece that holds `at`, and has it. Never in the maker.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn has_given(&self, at: u64) -> bool {
        self.host.has_given(at)
    }

    /// Where each piece is that this process was given and has. None in the maker.
    #[cfg(windows)]
    pub(crate) fn given(&self) -> Vec<u64> {
        self.host.given()
    }

    /// Whether a queue of changes is read in the piece that holds `at` ([`Pool::pin`]).
    #[cfg(windows)]
    pub(crate) fn is_pinned(&self, at: u64) -> bool {
        self.host.is_pinned(at)
    }

    /// Says that the pieces in the `len` bytes from `at` are used, attached or not, until
    /// [`Pool::unpin`] says so as often.
    #[cfg(windows)]
    pub fn pin(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        self.host.pin(at, len);
        Ok(())
    }

    /// Undoes one [`Pool::pin`] of the same bytes.
    #[cfg(windows)]
    pub fn unpin(&self, at: u64, len: u64) {
        self.host.unpin(at, len)
    }

    /// Lets go of the piece that holds `at`, if this process has it. Nothing in this process
    /// reaches its pages any more, through the pool or a compartment.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn take(&self, at: u64) -> Result<()> {
        self.check_piece(at)?;
        self.host.take(at).map(drop)
    }

    /// As [`Pool::discard`], for the process that made the pool, and returns where each piece
    /// is that went whole, with its number ([`Pool::piece`]). Another process that has such a
    /// piece keeps its memory until it lets go of it ([`Pool::take`]). None goes on a host whose
    /// processes map pages of the pool straight from its file (Linux).
    pub fn give_back(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        self.check(at, len)?;
        if at % PAGE != 0 || len % PAGE != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "pages are given back whole",
            ));
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        #[cfg(not(target_os = "linux"))]
        return self.host.discard(at, len);
        #[cfg(target_os = "linux")]
        (self.host.discard(at, len, at + len < self.len)).map(|()| Vec::new())
    }

    /// For the process that made the pool: has each piece in the `len` bytes from `at`, whole
    /// pieces, be there to lend, and commits none of them. A piece that has none of its pages
    /// committed gets a section of its own that the host sets nothing aside for; its pages are
    /// committed when they are first touched, a whole piece at a time: by the kernel
    /// ([`Pool::commit`], [`Pool::touched`]), or by a program of the host that has a view of it
    /// ([`crate::gather::CommittedOnTouch`]). Every view has them then.
    #[cfg(windows)]
    pub fn reserve(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        if at % VIEW != 0 || len % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "only whole pieces are lent",
            ));
        }
        for piece in (at..at + len).step_by(VIEW as usize) {
            self.host.reserve(piece)?;
        }
        Ok(())
    }

    /// For the process that made the pool: the pieces in the `len` bytes from `at`, whole
    /// pieces, are not the pool's any more, and their contents stay as they are for whoever
    /// still holds them (another process given a duplicate, a view of them elsewhere). The pool
    /// makes new pieces there, of zeros, when they are committed again. Returns where each piece
    /// is that went, with its number ([`Pool::piece`]), for the processes that have one too.
    #[cfg(windows)]
    pub fn retire(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        self.check(at, len)?;
        if at % VIEW != 0 || len % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "only whole pieces are retired",
            ));
        }
        let mut gone = Vec::new();
        for piece in (at..at + len).step_by(VIEW as usize) {
            if let Some(made) = self.host.take(piece)? {
                gone.push((piece, made));
            }
        }
        Ok(gone)
    }

    /// For the process that made the pool: moves the pieces that begin at `pieces` (each a whole
    /// piece of [`crate::VIEW`] bytes) into a new file of the host's own, one after another from
    /// its start, and maps that file where they were, in this view. The pool's pages there go back
    /// to the host, so the pages are in memory once: the file's. Each piece reads as zeros then.
    /// Returns a descriptor of the file, which may be given to another process, and which only
    /// reads unless `write` says so: what it and this view write is the same memory.
    ///
    /// A guest process that maps one of those pages maps it from the file ([`Pool::file_at`]).
    /// The pieces stay lent until [`Pool::retire`] takes them back.
    ///
    /// On macOS, where another process may have been given one of the pieces, the caller gives them
    /// back first and has it let go of those that went ([`Pool::give_back`]).
    #[cfg(unix)]
    pub fn lend(&self, pieces: &[u64], write: bool) -> Result<std::os::fd::OwnedFd> {
        use std::os::fd::AsRawFd;
        if pieces.is_empty() {
            return Err(Error::new(ErrorKind::InvalidInput, "no pieces to lend"));
        }
        for &piece in pieces {
            self.check(piece, crate::VIEW)?;
            if piece % crate::VIEW != 0 {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "only whole pieces are lent",
                ));
            }
        }
        let (file, given) = host::lent_file(pieces.len() as u64 * crate::VIEW, write)?;
        let file = std::sync::Arc::new(file);
        let mut lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
        for (index, &piece) in pieces.iter().enumerate() {
            let from = index as u64 * crate::VIEW;
            if let Err(error) = self.host.lend_piece(piece, file.as_raw_fd(), from) {
                // What was moved already is the pool's again.
                for &back in &pieces[..index] {
                    let _ = self.host.take_back_piece(back);
                    lent.remove(&back);
                }
                self.lending
                    .store(lent.len(), std::sync::atomic::Ordering::Release);
                return Err(error);
            }
            lent.insert(piece, (std::sync::Arc::clone(&file), from));
        }
        self.lending
            .store(lent.len(), std::sync::atomic::Ordering::Release);
        Ok(given)
    }

    /// For the process that made the pool: the pieces in the `len` bytes from `at`, whole
    /// pieces, are not the kernel's any more. A piece that was lent ([`Pool::lend`]) is the
    /// pool's again, and its file keeps what was in it for whoever still holds the file; any other
    /// piece's pages go back to the host. Each reads as zeros then. Returns the files no piece of
    /// the pool is in any more: the caller has every process let go of them before they close.
    ///
    /// On macOS, where another process may have been given one of those that were not lent, the caller
    /// gives the pages back first, which leaves what is lent as it is ([`Pool::give_back`]).
    #[cfg(unix)]
    pub fn retire(&self, at: u64, len: u64) -> Result<Vec<std::os::fd::OwnedFd>> {
        self.check(at, len)?;
        if at % crate::VIEW != 0 || len % crate::VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "only whole pieces are retired",
            ));
        }
        let mut gone = Vec::new();
        let mut lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
        for piece in (at..at + len).step_by(crate::VIEW as usize) {
            match lent.remove(&piece) {
                Some((file, _)) => {
                    self.host.take_back_piece(piece)?;
                    if let Ok(file) = std::sync::Arc::try_unwrap(file) {
                        gone.push(file);
                    }
                }
                #[cfg(target_os = "linux")]
                None => self.host.discard(piece, crate::VIEW, false)?,
                #[cfg(target_os = "macos")]
                None => drop(self.host.discard(piece, crate::VIEW)?),
            }
        }
        self.lending
            .store(lent.len(), std::sync::atomic::Ordering::Release);
        Ok(gone)
    }

    /// Where the `len` bytes of the pool from `at` are, run by run: how many bytes, the
    /// descriptor of the file that holds them, and where in it they begin. The descriptor is
    /// `None` for the pool's own memory, where the run begins at its place in the pool: that is
    /// all of it but for the pieces that are lent ([`Pool::lend`]).
    #[cfg(target_os = "linux")]
    pub(crate) fn sources(&self, at: u64, len: u64) -> Vec<(u64, Option<u32>, u64)> {
        use std::os::fd::AsRawFd;
        if self.lending.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return vec![(len, None, at)];
        }
        let lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
        let mut runs: Vec<(u64, Option<u32>, u64)> = Vec::new();
        let mut from = at;
        while from < at + len {
            let inside = from % crate::VIEW;
            let to = (from - inside + crate::VIEW).min(at + len);
            let (file, place) = match lent.get(&(from - inside)) {
                Some((file, start)) => (Some(file.as_raw_fd() as u32), start + inside),
                None => (None, from),
            };
            match runs.last_mut() {
                Some((count, last, start)) if *last == file && *start + *count == place => {
                    *count += to - from;
                }
                _ => runs.push((to - from, file, place)),
            }
            from = to;
        }
        runs
    }

    /// The pool's length in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the pool has no pages. It never has none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many bytes of addresses follow the pages, for pages of files.
    pub fn room(&self) -> u64 {
        self.room
    }

    /// Shows a piece of `file`, the [`crate::VIEW`] bytes from byte `from`, at `at`, which is
    /// in the room and counts from the pool's first page as every place does. Both are
    /// multiples of [`crate::VIEW`]. What was shown there is not any more. Returns how many
    /// bytes are shown: whole pages, fewer than a piece where the file ends. The addresses
    /// after them cannot be read.
    ///
    /// The bytes are the host's own cache of the file, as [`crate::FileMemory`] says.
    pub fn show_file(
        &self,
        at: u64,
        file: &crate::FileMemory,
        from: u64,
        write: bool,
    ) -> Result<u64> {
        let piece = self.room_piece(at)?;
        if from % crate::VIEW != 0 || from >= file.len() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the bytes are not a piece of the file",
            ));
        }
        if write && !file.is_writable() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "the file's memory is for reading alone",
            ));
        }
        let len = (file.len() - from).min(crate::VIEW);
        let mut files = self.files();
        files.remove(&piece);
        self.host
            .show_file(piece, file.handle(), from, len, write)?;
        files.insert(piece, (file.handle(), from));
        Ok(len.div_ceil(PAGE) * PAGE)
    }

    /// Shows nothing any more in the piece of the room at `at`. A piece that showed nothing
    /// stays so.
    pub fn hide_file(&self, at: u64) -> Result<()> {
        let piece = self.room_piece(at)?;
        let mut files = self.files();
        files.remove(&piece);
        self.host.hide_file(piece)
    }

    /// What is shown at `at`: in the room, the file's handle in this process
    /// ([`crate::FileMemory::handle`]) and which of its bytes; among the pool's pages, the same
    /// of the kernel's image file where [`Pool::show_code`] showed it. `None` where nothing is.
    pub fn file_at(&self, at: u64) -> Option<(u32, u64)> {
        let inside = at % crate::VIEW;
        if at < self.len {
            #[cfg(unix)]
            if self.lending.load(std::sync::atomic::Ordering::Acquire) != 0 {
                use std::os::fd::AsRawFd;
                let lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
                if let Some((file, from)) = lent.get(&(at - inside)) {
                    return Some((file.as_raw_fd() as u32, from + inside));
                }
            }
            if at >= self.code_end.load(std::sync::atomic::Ordering::Acquire) {
                return None;
            }
            let code = self.code.lock().unwrap_or_else(|held| held.into_inner());
            return (code.get(&(at - inside))).map(|(file, from)| (*file, from + inside));
        }
        (self.files().get(&self.room_piece(at - inside).ok()?))
            .map(|(file, from)| (*file, from + inside))
    }

    /// The pages of the files shown in the room that this process holds.
    #[cfg(windows)]
    pub fn held_files(&self) -> Vec<crate::file::Held> {
        let shown: Vec<(u64, (u32, u64))> = (self.files().iter())
            .map(|(&piece, &file)| (piece, file))
            .collect();
        let mut held = Vec::new();
        for few in shown.chunks(crate::held::FEW) {
            let bases: Vec<*const u8> = (few.iter())
                .map(|(piece, _)| self.address(self.len + piece).cast_const())
                .collect();
            for (&(_, (file, at)), pages) in few.iter().zip(crate::held::held(&bases)) {
                if pages != 0 {
                    held.push(crate::file::Held { file, at, pages });
                }
            }
        }
        held
    }

    /// The pages of the pool that this process holds in the host's memory. One that no process
    /// touched is not among them, nor one whose memory the host has back, though the piece it is in
    /// is there.
    #[cfg(windows)]
    pub fn held_pieces(&self) -> Vec<crate::file::Held> {
        let mut shown = self.host.shown();
        // The window's own memory is the kernel's too, and held by whoever was given it.
        if let Some((start, own)) = self.behind.as_ref().and_then(|behind| behind.own()) {
            let from = self.len + self.room + start;
            shown.extend((own.shown().iter()).map(|&(at, lent)| (from + at, lent)));
        }
        // So is the table behind the window, which is lent to nobody.
        if let Some(behind) = &self.behind {
            let from = self.window_at() + behind.len();
            let tables = behind.tables().map(Tables::shown).unwrap_or_default();
            shown.extend(tables.into_iter().map(|at| (from + at, false)));
        }
        let mut held = Vec::new();
        for few in shown.chunks(crate::held::FEW) {
            let bases: Vec<*const u8> = (few.iter())
                .map(|&(at, _)| self.address(at).cast_const())
                .collect();
            for (&(at, lent), pages) in few.iter().zip(crate::held::held(&bases)) {
                let pages = match lent {
                    // What the program that it is lent to touched, no process of the guest holds.
                    true => pages | self.host.committed_pages(at),
                    false => pages,
                };
                if pages != 0 {
                    let file = crate::file::POOL;
                    held.push(crate::file::Held { file, at, pages });
                }
            }
        }
        held
    }

    /// Says for each page of the pool from `at` on whether this process holds it in the host's
    /// memory: 1 in `held` when it does. It touches none of them.
    pub fn pages_held(&self, at: u64, held: &mut [u8]) {
        held.fill(0);
        let pages = held
            .len()
            .min((self.len.saturating_sub(at) / PAGE) as usize);
        crate::held::pages(self.address(at).cast_const(), &mut held[..pages]);
    }

    /// Puts a page of zeros in place of the page of the room that holds the byte at `address`,
    /// after the host refused a read or a write of it: a program of the host cut short the file
    /// shown there, which this host allows while the file is mapped. The kernel then reads zeros
    /// there, and what it writes stays in that page alone, as with a page of its own cache of a
    /// file that was cut short, instead of ending on a fault that is not its own. `false`, and
    /// nothing changes, when the address is not in the room, nothing is shown there, or the
    /// page is still inside the file: the host could not read it, which is no zeros but a fault.
    ///
    /// It takes no lock and allocates nothing: a fault's handler calls it.
    #[cfg(unix)]
    pub fn zero_cut_page(&self, address: u64) -> bool {
        let Some(at) = address.checked_sub(self.host.base() as u64) else {
            return false;
        };
        at >= self.len
            && at < self.len + self.room
            && self.host.zero_cut_page(at - at % PAGE).is_ok()
    }

    fn files(&self) -> MutexGuard<'_, BTreeMap<u64, (u32, u64)>> {
        self.files.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Where in the room the piece at `at` is.
    fn room_piece(&self, at: u64) -> Result<u64> {
        match at.checked_sub(self.len) {
            Some(piece) if piece < self.room && piece % crate::VIEW == 0 => Ok(piece),
            _ => Err(Error::new(
                ErrorKind::InvalidInput,
                "the place is not a piece of the pool's room for files",
            )),
        }
    }

    /// Shows the `len` bytes of `code` from byte `from` at `at`, in place of the pool's own
    /// pages there, in this process only: the kernel's code and read-only data, as the host's
    /// cache of its image file has them ([`crate::CodeFile`]). They may be run, and a write makes
    /// the page it writes this process's own copy. `at` and `from` are multiples of
    /// [`crate::VIEW`], and the bytes are one whole piece. The process that made the pool does
    /// this before anything else uses those pages, and `code` stays open as long as the pool.
    ///
    /// A guest process that is to have one of those pages maps it from the file
    /// ([`Pool::file_at`]).
    pub fn show_code(&self, at: u64, code: &crate::CodeFile, from: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        if at % crate::VIEW != 0
            || from % crate::VIEW != 0
            || len != crate::VIEW
            || from
                .checked_add(len)
                .is_none_or(|end| end > code.bytes().len() as u64)
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the bytes are not a piece of the pool and of the file",
            ));
        }
        self.host.show_code(at, &code.host, from, len)?;
        (self.code.lock().unwrap_or_else(|held| held.into_inner()))
            .insert(at, (code.host.handle(), from));
        self.code_end
            .fetch_max(at + len, std::sync::atomic::Ordering::AcqRel);
        Ok(())
    }

    /// How the pages of the `len` bytes from `at` that [`Pool::show_code`] showed are held now:
    /// those that are the host's cache of the file, and those that became this process's own.
    pub fn code_pages(&self, at: u64, len: u64) -> Result<crate::CodePages> {
        self.check(at, len)?;
        self.host.code_pages(at, len)
    }

    /// Has this process hold none of the pages that [`Pool::show_code`] showed and nobody wrote,
    /// until it touches one again: the host's cache of the file has them either way. The kernel
    /// starts by reading much that it does not need again, the description of its types above all.
    #[cfg(windows)]
    pub fn rest_code(&self) -> Result<()> {
        self.host.rest_code()
    }

    fn check(&self, at: u64, len: u64) -> Result<()> {
        match at.checked_add(len) {
            Some(end) if end <= self.len => Ok(()),
            _ => Err(Error::new(
                ErrorKind::InvalidInput,
                "the range is not inside the pool",
            )),
        }
    }

    /// Has the pages that hold `len` bytes from `at` be there, in every process's view. The
    /// process that made the pool does this before another process or the host itself uses
    /// them. It costs next to nothing for pages that are there already. What is around them may
    /// be there afterwards too.
    pub fn commit(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        let first = at - at % PAGE;
        let end = (at + len).div_ceil(PAGE) * PAGE;
        self.host.commit(first, end - first)
    }

    /// How many bytes of the pool the host keeps ready, touched or not. The process that made
    /// the pool knows.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn committed(&self) -> u64 {
        self.host.committed()
    }

    /// How many bytes of the host's memory the pool takes, each once however many processes show
    /// them: what the pool's file has on Linux. Only the process that made the pool knows. `None`
    /// where the host says of each process which memory it holds, and nothing of the pool: on macOS,
    /// where whoever counts asks the host, and on Windows, where each process says it
    /// ([`Pool::held_pieces`]).
    pub fn taken(&self) -> Option<u64> {
        self.host.taken()
    }

    /// How many pieces of the pool this process shows.
    #[cfg(windows)]
    pub fn shown_pieces(&self) -> usize {
        self.host.shown_pieces()
    }

    /// Where each piece of [`crate::VIEW`] bytes is that is committed now, in order. The process
    /// that made the pool knows.
    ///
    /// A host whose processes map pages of the pool straight from its file (Linux) hands out no
    /// pieces, and has none.
    pub fn pieces(&self) -> Vec<u64> {
        self.host.committed_pieces()
    }

    /// Where this process keeps which parts of the pool are committed, a bit for each 64 KiB
    /// in words of 64, for a kernel that asks before it touches them. Null on a host that has
    /// every page there. The process that made the pool knows.
    pub fn parts(&self) -> *const u64 {
        self.host.parts()
    }

    /// Whether the byte at `address` is one of the pool's, in this process.
    pub fn holds(&self, address: u64) -> bool {
        address
            .checked_sub(self.host.base() as u64)
            .is_some_and(|at| at < self.len)
    }

    /// Has the page that holds the byte at `address` be there after the host refused a read or
    /// a write of it. `true` when it is there now and the same read or write is to be done
    /// again; `false` when it was refused for another reason, or the address is not the pool's. An
    /// error when the host has no memory to give for it.
    #[cfg(windows)]
    pub fn touched(&self, address: u64) -> Result<bool> {
        match address.checked_sub(self.host.base() as u64) {
            Some(at) if at < self.len => self.host.touched(at),
            _ => Ok(false),
        }
    }

    /// As on Windows, where a piece of the kernel's memory with no page in use is not there either.
    #[cfg(target_os = "macos")]
    pub fn touched(&self, address: u64) -> bool {
        address
            .checked_sub(self.host.base() as u64)
            .is_some_and(|at| at < self.len && self.host.touched(at))
    }

    /// Lets code in the committed pages that hold `len` bytes from `at` run in this process.
    /// A guest's kernel is code in its own memory, so the process that made the pool, which
    /// runs that kernel, may do this; a process that opened the pool may not, and is refused.
    pub fn allow_code(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        let first = at - at % PAGE;
        let end = (at + len).div_ceil(PAGE) * PAGE;
        self.host.allow_code(first, end - first)
    }

    /// The size of the pages in which [`Pool::seal_code`] works, on a host that never lets
    /// memory be written and run at once (macOS). `None` on a host whose kernel's code may be
    /// run where it is written ([`Pool::show_code`], [`Pool::allow_code`]), which seals nothing.
    pub fn code_grain(&self) -> Option<u64> {
        #[cfg(target_os = "macos")]
        return Some(self.host.host_page());
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Has the kernel's code in the `len` bytes from `at` be run, and written no more, once its
    /// addresses are filled in: on a host that never lets memory be written and run at once,
    /// whole pages of [`Pool::code_grain`] bytes. Nothing changes on a host that has no grain.
    pub fn seal_code(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        #[cfg(target_os = "macos")]
        return self.host.seal_code(at, len);
        #[cfg(not(target_os = "macos"))]
        Ok(())
    }

    /// Has the kernel's code in the `len` bytes from `at`, which it frees once it has started, be
    /// the pool's memory again, to be written: on a host that seals code
    /// ([`Pool::code_grain`]), whole pages of that grain, which run no more. Nothing changes on
    /// another host, where that code was written in the pool's memory.
    pub fn free_code(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        #[cfg(target_os = "macos")]
        {
            self.host.free_code(at, len)?;
            // Those pieces show the file no more: a process that is to have a page there has the
            // pool's.
            let mut code = self.code.lock().unwrap_or_else(|held| held.into_inner());
            code.retain(|&shown, _| shown + crate::VIEW <= at || shown >= at + len);
        }
        Ok(())
    }

    /// Gives the host back the memory of the whole pages from `at` for `len` bytes. What was
    /// in them is lost: they read as zeros, and take host memory again when they are next
    /// touched. A piece of [`crate::VIEW`] bytes that they cover whole is not committed any
    /// more: the host has back what it set aside for it too, and the next commit makes it
    /// anew. On macOS, whose host has memory back at once only a piece at a time, that is also so
    /// for a piece whose last pages in use they are. The kernel's process does this when it frees
    /// pages.
    ///
    /// The host keeps a page's memory for as long as any process still holds the page, through
    /// its own view of the pool or attached to a compartment. So the pages are detached from
    /// every address space first, which is the order a kernel frees memory in anyway, and an
    /// address space lets go of what it detaches ([`Pool::let_go`]).
    ///
    /// Where another process may have been given one of those pieces, [`Pool::give_back`] says
    /// which went.
    pub fn discard(&self, at: u64, len: u64) -> Result<()> {
        self.give_back(at, len).map(drop)
    }

    /// As [`Pool::discard`], and a piece of [`crate::VIEW`] bytes that the pages cover whole stays
    /// committed: for pages whose place in the pool is in use while their bytes are elsewhere. A
    /// piece that went would have to be told to the processes that show it.
    ///
    /// On Windows it asks the host once for each piece there is, and not at all where there is none.
    /// On macOS the piece's memory is the host's to take as it needs some, and not at once: that is
    /// only so of a piece that goes.
    pub fn empty(&self, at: u64, len: u64) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            self.check(at, len)?;
            if at % PAGE != 0 || len % PAGE != 0 {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "pages are emptied whole",
                ));
            }
            self.host.empty(at, len)
        }
        #[cfg(target_os = "linux")]
        self.discard(at, len)
    }

    /// Has this process no longer hold the whole pages of a file shown in the `len` bytes from
    /// `at`, in the pool's room ([`Pool::show_file`]). They stay shown and stay in the host's
    /// cache, which is where this process finds them when it next touches them. A page this
    /// process holds is in use to the host for as long, however long ago it was read.
    ///
    /// Only Windows counts a page as in use because a process touched it once. Linux and macOS
    /// take a file's page that nobody touches back from every process by themselves, and count
    /// it as memory there is.
    pub fn rest_file(&self, at: u64, len: u64) -> Result<()> {
        self.check_room(at, len)?;
        #[cfg(windows)]
        self.host.rest_file(at, len);
        Ok(())
    }

    /// Has the host read the whole pages of files shown in the `len` bytes from `at`, in the pool's room
    /// ([`Pool::show_file`]), into its cache now, those that are not there: they are touched next, one
    /// after the other. Every byte of the range is shown.
    pub fn file_soon(&self, at: u64, len: u64) -> Result<()> {
        self.check_room(at, len)?;
        crate::soon::reads(self.address(at), len as usize)
    }

    /// An error where the `len` bytes from `at` are not whole pages of the room.
    fn check_room(&self, at: u64, len: u64) -> Result<()> {
        let inside = at >= self.len
            && at
                .checked_add(len)
                .is_some_and(|end| end <= self.len + self.room);
        if !inside || at % PAGE != 0 || len % PAGE != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the range is not whole pages inside the room",
            ));
        }
        Ok(())
    }

    /// Has the process that made the pool no longer hold the whole pages from `at` for `len`
    /// bytes, which other processes have: what the kernel put there for them is in their memory
    /// alone then. The pages keep what is in them, and the kernel's process has them again when
    /// it next touches them.
    ///
    /// macOS counts the pool's pages in the footprint of the kernel's process whichever process
    /// touches them, so nothing changes there.
    pub fn rest(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        if at % PAGE != 0 || len % PAGE != 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "pages rest whole"));
        }
        #[cfg(any(windows, target_os = "linux"))]
        self.host.let_go(at, len);
        Ok(())
    }

    /// Has this process no longer hold the whole pages from `at` for `len` bytes. They keep
    /// what is in them, and this process has them again when it next touches them. A process
    /// that attached a page holds it from then on, and so would keep its memory from the host
    /// after the kernel freed it.
    ///
    /// macOS counts the pages once, in the footprint of the kernel's process, which made their
    /// piece, however many processes touch them: a process holds a piece as a whole, until it lets
    /// go of it ([`Pool::take`]), and no page of it by itself.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn let_go(&self, at: u64, len: u64) {
        debug_assert!(self.check(at, len).is_ok() && at % PAGE == 0 && len % PAGE == 0);
        #[cfg(windows)]
        self.host.let_go(at, len);
    }

    /// Has this process not reach the whole committed pages from `at` for `len` bytes, or reach
    /// them again to read and write. What is in them stays, and other processes' views are as
    /// they were. A touch meanwhile is a fault, which is how a debug build finds code that
    /// reads a page whose bytes are elsewhere.
    ///
    /// It is meant for pages that a guest process holds, never for the kernel's code: a host
    /// whose processes map from the pool's file (Linux) gives the pages back only read and write.
    pub fn shut(&self, at: u64, len: u64, shut: bool) -> Result<()> {
        self.check(at, len)?;
        if at % PAGE != 0 || len % PAGE != 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "pages are shut whole"));
        }
        self.host.shut(at, len, shut)
    }

    /// Where the page at `at` is in this process.
    ///
    /// The address stays valid for as long as the pool lives. Reading or writing through it
    /// is sound only for committed pages and for what is shown of a file, and races with
    /// whatever guest code runs on them.
    pub fn address(&self, at: u64) -> *mut u8 {
        assert!(
            at < self.inside_len(),
            "the page is not inside the pool or what follows it"
        );
        // SAFETY: `at` is inside the view, or the room or the window that follows it.
        unsafe { self.host.base().add(at as usize) }
    }

    /// Copies the committed bytes at `at` out of the pool.
    pub fn read(&self, at: u64, into: &mut [u8]) -> Result<()> {
        self.check(at, into.len() as u64)?;
        // SAFETY: the range is inside the view; the caller names committed pages. Guest code
        // may change them meanwhile, and a copy of raw bytes takes whatever is there.
        unsafe { std::ptr::copy(self.address(at), into.as_mut_ptr(), into.len()) };
        Ok(())
    }

    /// Copies `from` into the committed bytes at `at`.
    pub fn write(&self, at: u64, from: &[u8]) -> Result<()> {
        self.check(at, from.len() as u64)?;
        // SAFETY: as in `read`.
        unsafe { std::ptr::copy(from.as_ptr(), self.address(at), from.len()) };
        Ok(())
    }

    /// Copies `len` bytes inside the pool, from `from` to `to`: what the kernel does when a
    /// write to a shared page gives the writer its own copy.
    pub fn copy(&self, from: u64, to: u64, len: u64) -> Result<()> {
        self.check(from, len)?;
        self.check(to, len)?;
        // SAFETY: both ranges are inside the view; `copy` allows them to overlap.
        unsafe { std::ptr::copy(self.address(from), self.address(to), len as usize) };
        Ok(())
    }
}
