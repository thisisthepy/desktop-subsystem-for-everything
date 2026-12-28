//! A pool on Windows: addresses for its whole length, and behind them pieces of 64 KiB, each a
//! section of the paging file of its own.
//!
//! The process that made the pool makes a piece when it first commits a page of it, and closes
//! it when the kernel frees every page of it: the host then has back both the memory and what it
//! had set aside for it. A process that opens the pool maps only the pieces it is given
//! ([`Section::give`]), and lets go of each when it is taken back. So nothing maps all of a
//! guest's memory at once, and what nobody uses is no part of anything.
//!
//! Some pieces side by side may be one section ([`Section::commit_block`]): what never goes and nobody
//! else writes. The maker has a view of each piece all the same, and a process that opens the pool is
//! given all of them at once, to read.
//!
//! A piece lent to a program of the host is made before anything is written there, so its
//! section has its pages reserved and committed as they are first touched ([`Section::reserve`]):
//! lending it sets nothing aside either.
//!
//! A pool with room for files has its room behind the pieces: the pages of files are cut into
//! pieces as files are shown there.
//!
//! A pool whose window lies right behind it ([`Section::create_with_behind`]) has pieces there too:
//! the window's own memory, made and given back in the same way. Behind the window again may be
//! room for a table of the kernel's process ([`Tables`]), in pieces whose pages come one by one.
//!
//! Only the maker's views allow code: a process that opens the pool maps its pieces for
//! reading and writing alone, and so are those of a window's own memory.

use super::Block;
use crate::{PAGE, VIEW};
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, ERROR_INVALID_ADDRESS, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, DiscardVirtualMemory, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2,
    VirtualFree, VirtualProtect, VirtualQuery, VirtualUnlock, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, SEC_RESERVE,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Joins the placeholders of a range into one (`MEM_COALESCE_PLACEHOLDERS`).
const COALESCE: u32 = 0x1;

/// How long a piece is. A call of the host takes about as long for this much as for one page.
const PART: u64 = VIEW;

/// Each piece that is made gets a number no other one had, so a view of a piece that went is
/// never taken for a view of the one made in its place.
static MADE: AtomicU64 = AtomicU64::new(0);

/// A piece in this process, whose view is there: its section and its number.
#[derive(Clone, Copy)]
struct Piece {
    // Null where the piece was given to this process ([`Section::give`]): its view keeps the
    // section, and nothing maps the piece a second time.
    section: HANDLE,
    made: u64,
    // A view of the kernel's image file. Alone ([`Section::show_code`]) it is no piece of the pool, and
    // has no section. In a block ([`Section::commit_block`]) it has a handle of the file's, to be given.
    file: bool,
    // Its section's pages are only reserved, to be lent ([`Section::reserve`]).
    lent: bool,
}

impl Piece {
    /// Closes the piece's handle, if this process has one. A view of the piece keeps its memory.
    fn close(self) {
        if !self.section.is_null() {
            // SAFETY: the handle is the pool's own, which has taken the piece out of its list.
            unsafe { CloseHandle(self.section) };
        }
    }
}

pub(crate) struct Section {
    base: *mut u8,
    // Whether this process made the pool: its views may hold code, and it makes the pieces.
    code: bool,
    len: u64,
    // Which parts are committed, a bit each: those that have a piece. Only the maker knows.
    ready: Option<Ready>,
    // The pieces this process has, by part. Held while one is made, mapped or taken away, and
    // while pages have another access for a moment.
    pieces: Mutex<BTreeMap<u64, Piece>>,
    // How many times each part is held mapped whatever is attached from it ([`Section::pin`]).
    pinned: Mutex<BTreeMap<u64, u64>>,
    // The pieces that others are given at once ([`Section::commit_block`]).
    block: OnceLock<Block>,
    room: Option<Room>,
}

/// The bits that say which parts are committed: this process's alone, or behind the window with the
/// tables ([`Section::ready_behind`]), where whoever is given the pool's pieces can be given them too.
enum Ready {
    Alone(Vec<AtomicU64>),
    Behind(Arc<Behind>, u64),
}

impl std::ops::Deref for Ready {
    type Target = [AtomicU64];

    fn deref(&self) -> &[AtomicU64] {
        match self {
            Ready::Alone(words) => words,
            Ready::Behind(behind, len) => {
                let tables = behind.tables().expect("the words are behind them");
                // SAFETY: the words' pages are there as long as `behind` is, and everybody reads and
                // writes them as atomic words.
                unsafe {
                    let at = tables.base().add(tables.room() as usize);
                    std::slice::from_raw_parts(at.cast(), words_for(*len))
                }
            }
        }
    }
}

/// The addresses of the window that lies right behind a pool's own ([`crate::Window`]), which both of
/// them have, and of the table behind the window.
pub(crate) struct Behind {
    len: u64,
    // The window's own memory, once there is any: where it begins in the window, and its pieces.
    own: OnceLock<(u64, Section)>,
    tables: Option<Tables>,
}

/// Which pages of a piece of a table are there, and which the host set memory aside for, the first in
/// the lowest bit.
#[derive(Clone, Copy, Default)]
struct Pages {
    there: u16,
    promised: u16,
    /// The number the piece had when the last of its pages went, while none is there.
    left: Option<u64>,
}

/// The pieces of a table of the kernel's process ([`crate::table::Table`]) that lies behind the
/// window. A piece's section has its pages reserved, and one is committed as it is first there. The
/// host takes no page's promise back from a section, so a page keeps that until the last one of its
/// piece goes, and the piece with it.
pub(crate) struct Tables {
    pieces: Section,
    // How much of it is the table's. What follows are the bits of the pool ([`Ready`]).
    room: u64,
    pages: Mutex<BTreeMap<u64, Pages>>,
}

impl Tables {
    /// How many bytes, whole pieces, follow a table for the bits of a pool of `len` bytes.
    pub(crate) fn ready_len(len: u64) -> u64 {
        (words_for(len) as u64 * 8).next_multiple_of(PART)
    }

    /// The table of `room` bytes and what follows it up to `tables` bytes, at the end of the
    /// placeholder at `base`, behind a window of `window` bytes, which keeps a placeholder of its own.
    /// All lengths are whole pieces. When this fails, the placeholder at `base` is released.
    ///
    /// # Safety
    ///
    /// `base` is a placeholder of `window` and `tables` bytes that nothing else uses.
    pub(crate) unsafe fn behind(
        base: *mut u8,
        window: u64,
        room: u64,
        tables: u64,
    ) -> Result<Self> {
        if let Err(error) = split(base, window as usize) {
            // SAFETY: the caller's contract, and it is still one placeholder.
            unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
            return Err(error);
        }
        // SAFETY: inside the placeholder.
        let base = unsafe { base.add(window as usize) };
        Ok(Self {
            pieces: Section::without_code(base, tables),
            room,
            pages: Mutex::default(),
        })
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.pieces.base
    }

    pub(crate) fn len(&self) -> u64 {
        self.pieces.len
    }

    /// How long the table can be.
    pub(crate) fn room(&self) -> u64 {
        self.room
    }

    /// Where each piece is that is there.
    pub(crate) fn shown(&self) -> Vec<u64> {
        self.pieces().keys().map(|part| part * PART).collect()
    }

    /// How many bytes the host set aside for the table.
    pub(crate) fn promised(&self) -> u64 {
        let pages = (self.pieces().range(..self.room / PART))
            .map(|(_, it)| it.promised.count_ones())
            .sum::<u32>();
        u64::from(pages) * PAGE
    }

    fn pieces(&self) -> MutexGuard<'_, BTreeMap<u64, Pages>> {
        self.pages.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The bits of the `len` bytes from `at`, which are in one piece.
    fn bits(at: u64, len: u64) -> u16 {
        (((1u32 << (len / PAGE)) - 1) << (at % PART / PAGE)) as u16
    }

    /// Has the `len` bytes from `at`, whole pages, be there. A page that was not reads as zeros.
    pub(crate) fn have(&self, at: u64, len: u64) -> Result<()> {
        let mut pages = self.pieces();
        self.pieces.each_part(at, len, |part, at, len| {
            self.pieces.reserve(at)?;
            // Before the page is committed, so that a piece without any goes with the next that does.
            let piece = pages.entry(part).or_default();
            // SAFETY: the range is in the piece's view, whose pages are reserved or committed. Pages
            // that are committed already keep their contents.
            let done = unsafe {
                VirtualAlloc(
                    self.pieces.base.add(at as usize).cast(),
                    len as usize,
                    MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            if done.is_null() {
                return Err(Error::last_os_error());
            }
            let bits = Self::bits(at, len);
            // The pages read as zeros when they are there again. What the host has in one whose memory it
            // took is undefined: any contents that the page ever had.
            for page in (at..at + len).step_by(PAGE as usize) {
                if piece.promised & !piece.there & Self::bits(page, PAGE) != 0 {
                    // SAFETY: the page is committed, and nobody looks at it before this returns.
                    unsafe {
                        (self.pieces.base.add(page as usize)).write_bytes(0, PAGE as usize);
                    }
                }
            }
            piece.there |= bits;
            piece.promised |= bits;
            piece.left = None;
            Ok(())
        })
    }

    /// Gives the host back the memory of the `len` bytes from `at`, whole pages, which nobody
    /// touches. Names the pieces that other processes are to let go of, by their places in the table
    /// and with the numbers they had: they have others from now on, as
    /// [`Section::renumber_all`] says. Also a piece with no page left stays until
    /// [`Tables::release`]. If it went now and another came in its place, a process that has yet to
    /// let go of it would read there what the table said before.
    pub(crate) fn let_go(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        let mut pages = self.pieces();
        let mut gone = Vec::new();
        self.pieces.each_part(at, len, |part, at, len| {
            let Some(piece) = pages.get_mut(&part) else {
                return Ok(());
            };
            for page in (at..at + len).step_by(PAGE as usize) {
                if piece.there & Self::bits(page, PAGE) != 0 {
                    self.pieces.empty_part(page, PAGE)?;
                }
            }
            piece.there &= !Self::bits(at, len);
            let had = self.pieces.renumber(part);
            piece.left = had.map(|(_, made)| made).filter(|_| piece.there == 0);
            gone.extend(had);
            Ok(())
        })?;
        Ok(gone)
    }

    /// Every other process let go of `gone`, which [`Tables::let_go`] named. Those that have had no
    /// page since go, with all that the host set aside for them.
    pub(crate) fn release(&self, gone: impl Iterator<Item = (u64, u64)>) -> Result<()> {
        let mut pages = self.pieces();
        for (at, made) in gone {
            let part = at / PART;
            if pages.get(&part).is_some_and(|it| it.left == Some(made)) {
                pages.remove(&part);
                self.pieces.take(at)?;
            }
        }
        Ok(())
    }
}

impl Behind {
    pub(crate) fn new(len: u64, tables: Option<Tables>) -> Self {
        Self {
            len,
            own: OnceLock::new(),
            tables,
        }
    }

    /// How long the window is.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// How long the window is with the table behind it.
    pub(crate) fn whole(&self) -> u64 {
        self.len + self.tables.as_ref().map_or(0, Tables::len)
    }

    pub(crate) fn tables(&self) -> Option<&Tables> {
        self.tables.as_ref()
    }

    /// The window's own memory begins at `at` in the window, and is `pieces`. Once.
    pub(crate) fn begins(&self, at: u64, pieces: Section) {
        let _ = self.own.set((at, pieces));
    }

    pub(crate) fn own(&self) -> Option<&(u64, Section)> {
        self.own.get()
    }

    /// The piece that holds the byte at `at` in the window or in the table behind it, as
    /// [`Section::piece`] says it.
    pub(crate) fn piece(&self, at: u64) -> Option<(usize, u64)> {
        if let Some(at) = at.checked_sub(self.len) {
            let tables = self.tables.as_ref().filter(|it| at < it.len())?;
            return tables.pieces.piece(at);
        }
        let (start, own) = self.own()?;
        let at = at.checked_sub(*start).filter(|&at| at < own.len())?;
        own.piece(at)
    }
}

/// The addresses after a pool's pieces, for pages of files.
struct Room {
    base: *mut u8,
    len: usize,
    // How many bytes of pages each piece shows, by where the piece is in the room. What is
    // between two of them is one placeholder, however often pieces of it were shown: the host
    // keeps a record of each, in memory it cannot page out.
    shown: Mutex<BTreeMap<u64, usize>>,
}

// SAFETY: the views are raw memory reached through pointers the callers answer for, and the
// handles are of kernel objects any thread may use.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

/// Whether the addresses at `at` are taken with nothing mapped there.
fn is_reserved(at: *const u8) -> bool {
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut there: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&there);
    // SAFETY: the call only looks, and writes `there`, whose size it is told.
    let done = unsafe { VirtualQuery(at.cast(), &mut there, size) };
    done != 0 && there.State == MEM_RESERVE
}

/// A placeholder of `len` bytes at a multiple of `block` that the system chooses. `block` is a
/// power of two and at least [`VIEW`], which is what the system aligns to by itself.
fn reserve(len: usize, block: u64) -> Result<*mut u8> {
    let mut place = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: std::ptr::null_mut(),
        HighestEndingAddress: std::ptr::null_mut(),
        Alignment: block as usize,
    };
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut asked: MEM_EXTENDED_PARAMETER = unsafe { std::mem::zeroed() };
    asked.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    asked.Anonymous2.Pointer = (&raw mut place).cast();
    // SAFETY: a new range that the system chooses; nothing of this process is touched. The
    // parameter and what it points to are there until the call is back.
    let base: *mut u8 = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            len,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            &raw mut asked,
            1,
        )
    }
    .cast();
    if base.is_null() {
        return Err(Error::last_os_error());
    }
    Ok(base)
}

impl Section {
    /// A process that has a page in its working set keeps what was in it.
    pub(crate) const EMPTIES_FOR_ALL: bool = false;

    pub(crate) fn create(len: u64, room: u64, block: u64) -> Result<Self> {
        Self::over(reserve((len + room) as usize, block)?, len, room)
    }

    /// As [`Section::create`], and where a placeholder of `behind` more bytes is that follows its
    /// addresses, which is the caller's.
    pub(crate) fn create_with_behind(
        len: u64,
        room: u64,
        behind: u64,
        block: u64,
    ) -> Result<(Self, *mut u8)> {
        let whole = (len + room) as usize;
        let base = reserve(whole + behind as usize, block)?;
        if let Err(error) = split(base, whole) {
            // SAFETY: the range was made above, and is still one placeholder.
            unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
            return Err(error);
        }
        // SAFETY: inside the range made above.
        let rest = unsafe { base.add(whole) };
        match Self::over(base, len, room) {
            Ok(section) => Ok((section, rest)),
            Err(error) => {
                // SAFETY: the second placeholder, which nothing uses yet.
                unsafe { VirtualFree(rest.cast(), 0, MEM_RELEASE) };
                Err(error)
            }
        }
    }

    /// Pieces for the `len` bytes at `base`, a placeholder of exactly that long which is the
    /// value's from now on. They hold no code, and none is there yet.
    pub(crate) fn without_code(base: *mut u8, len: u64) -> Self {
        Self {
            base,
            code: false,
            len,
            ready: Some(Ready::Alone(no_parts(len))),
            pieces: Mutex::default(),
            pinned: Mutex::default(),
            block: OnceLock::new(),
            room: None,
        }
    }

    /// A pool of `len` bytes with `room` more in the placeholder at `base`, which is exactly that
    /// long and the value's from now on, whatever comes of it.
    fn over(base: *mut u8, len: u64, room: u64) -> Result<Self> {
        let room = match room {
            0 => None,
            room => {
                if let Err(error) = split(base, len as usize) {
                    // SAFETY: the range was made above, and is still one placeholder.
                    unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
                    return Err(error);
                }
                Some(Room {
                    // SAFETY: inside the range made above.
                    base: unsafe { base.add(len as usize) },
                    len: room as usize,
                    shown: Mutex::new(BTreeMap::new()),
                })
            }
        };
        Ok(Self {
            base,
            code: true,
            len,
            ready: Some(Ready::Alone(no_parts(len))),
            pieces: Mutex::default(),
            pinned: Mutex::default(),
            block: OnceLock::new(),
            room,
        })
    }

    /// The bits of which parts are committed are behind the window from here on, with the tables that
    /// are there. None is committed yet.
    pub(crate) fn ready_behind(&mut self, behind: &Arc<Behind>) -> Result<()> {
        let tables = behind.tables().expect("the maker has some");
        let bytes = (words_for(self.len) as u64 * 8).next_multiple_of(PAGE);
        tables.have(tables.room(), bytes)?;
        self.ready = Some(Ready::Behind(behind.clone(), self.len));
        Ok(())
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Addresses for a pool of `len` bytes that another process made, with no piece yet.
    pub(crate) fn open(len: u64) -> Result<Self> {
        Ok(Self::open_at(reserve(len as usize, VIEW)?, len))
    }

    /// As [`Section::open`], in the placeholder of `len` bytes at `base`.
    pub(crate) fn open_at(base: *mut u8, len: u64) -> Self {
        Self {
            base,
            code: false,
            len,
            ready: None,
            pieces: Mutex::default(),
            pinned: Mutex::default(),
            block: OnceLock::new(),
            room: None,
        }
    }

    pub(crate) fn show_file(
        &self,
        piece: u64,
        file: u32,
        from: u64,
        len: u64,
        write: bool,
    ) -> Result<()> {
        self.room()?.show(piece, file, from, len as usize, write)
    }

    pub(crate) fn hide_file(&self, piece: u64) -> Result<()> {
        self.room()?.hide(piece)
    }

    fn room(&self) -> Result<&Room> {
        self.room
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "the pool has no room for files"))
    }

    fn pieces(&self) -> MutexGuard<'_, BTreeMap<u64, Piece>> {
        self.pieces.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// How many bytes the view that begins at part `part` has: a whole piece but at the end, or a
    /// block in a process that opened the pool.
    fn part_len(&self, part: u64) -> u64 {
        (self.len - part * PART).min(self.parts_from(part) * PART)
    }

    /// What this process has of the block with one view, where part `part` is in it, and whether that is
    /// the image file's: by its parts, in a process that opened the pool. The maker has a view of each piece.
    fn given_block(&self, part: u64) -> Option<(Range<u64>, bool)> {
        let block = self.block.get().filter(|_| self.ready.is_none())?;
        let (bytes, file) = block.part_at(part * PART)?;
        Some((bytes.start / PART..bytes.end / PART, file))
    }

    /// How many parts the view that begins at `part` is of.
    fn parts_from(&self, part: u64) -> u64 {
        (self.given_block(part))
            .filter(|(parts, _)| parts.start == part)
            .map_or(1, |(parts, _)| parts.end - parts.start)
    }

    /// The part where the view that holds `at` begins.
    fn part_of(&self, at: u64) -> u64 {
        let part = at / PART;
        (self.given_block(part)).map_or(part, |(parts, _)| parts.start)
    }

    /// The block, if there is one.
    pub(crate) fn block(&self) -> Option<&Block> {
        self.block.get()
    }

    /// How long the view that begins at `at` is, where that is of a block that this process was given or
    /// can be.
    pub(crate) fn given_block_at(&self, at: u64) -> Option<u64> {
        (self.given_block(at / PART))
            .filter(|(parts, _)| parts.start * PART == at)
            .map(|(parts, _)| (parts.end - parts.start) * PART)
    }

    /// An error where the maker is to let go of any of the block, which other processes have as a whole:
    /// a piece made there again would not be the one they have.
    fn is_no_block(&self, at: u64, len: u64) -> Result<()> {
        let block = self.block().filter(|_| self.ready.is_some());
        let block = block.map(|block| &block.all);
        match block.is_some_and(|block| at < block.end && block.start < at.saturating_add(len)) {
            true => Err(Error::new(
                ErrorKind::PermissionDenied,
                "the block of a pool stays for as long as the pool",
            )),
            false => Ok(()),
        }
    }

    /// The maker has `block`, whole pieces, as one ([`Section::commit_block`]). Before any piece is given.
    pub(crate) fn has_block(&self, block: Block) -> Result<()> {
        let all = &block.all;
        let ends = [all.start, block.file_end, all.end];
        if ends.iter().any(|end| end % PART != 0)
            || !ends.is_sorted()
            || all.is_empty()
            || all.end > self.len
            || block.from % PART != 0
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a block is whole pieces of the pool",
            ));
        }
        (self.block.set(block))
            .map_err(|_| Error::new(ErrorKind::AlreadyExists, "the pool has a block already"))
    }

    /// Makes the pieces of `block`, of which there is none yet: other processes are given all of them with
    /// one view, to read, and those that are of the image file `code` with one more. They stay for as long
    /// as the pool, and there is one such block. For the maker, to which those of the file are no memory
    /// that it committed.
    pub(crate) fn commit_block(
        &self,
        block: &Block,
        code: Option<&crate::code::host::Code>,
    ) -> Result<()> {
        let Some(ready) = &self.ready else {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool makes its pieces",
            ));
        };
        let of = |bytes: Range<u64>| bytes.start / PART..bytes.end / PART;
        let parts = of(block.all.clone());
        let mut pieces = self.pieces();
        if parts.is_empty() || pieces.range(parts).next().is_some() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a block is made where the pool has no piece",
            ));
        }
        self.has_block(block.clone())?;
        if let Some(code) = code {
            let made = MADE.fetch_add(1, Ordering::Relaxed) + 1;
            for part in of(block.all.start..block.file_end) {
                let piece = Piece {
                    section: again(code.section())?,
                    made,
                    file: true,
                    lent: false,
                };
                let from = block.from + (part * PART - block.all.start);
                // Nobody may write there: others would not have what this process then has.
                if let Err(error) = self.map(part, piece, from, PAGE_EXECUTE_READ) {
                    piece.close();
                    return Err(error);
                }
                pieces.insert(part, piece);
            }
        }
        let parts = of(block.file_end..block.all.end);
        if parts.is_empty() {
            return Ok(());
        }
        let whole = make((parts.end - parts.start) * PART)?;
        let mut done = Ok(());
        for part in parts.clone() {
            // Each has a handle of its own, as any other piece.
            done = again(whole.section).and_then(|section| {
                let piece = Piece { section, ..whole };
                let made = self.show(part, piece, (part - parts.start) * PART);
                if made.is_err() {
                    piece.close();
                }
                made.map(|()| pieces.insert(part, piece)).map(drop)
            });
            if done.is_err() {
                break;
            }
            ready[(part / 64) as usize].fetch_or(1 << (part % 64), Ordering::Release);
        }
        whole.close();
        done
    }

    /// Maps `piece`, whose section has the part's bytes from byte `from`, at part `part`: for reading and
    /// writing, and in the kernel's memory so that it may be given code later
    /// ([`Section::allow_code`]). It holds none before.
    fn show(&self, part: u64, piece: Piece, from: u64) -> Result<()> {
        if !self.code {
            return self.map(part, piece, from, PAGE_READWRITE);
        }
        self.map(part, piece, from, PAGE_EXECUTE_READWRITE)?;
        protect(self.at(part), self.part_len(part), PAGE_READWRITE).map(drop)
    }

    fn at(&self, part: u64) -> *mut u8 {
        // SAFETY: the part is inside the pool's addresses, as the callers checked.
        unsafe { self.base.add((part * PART) as usize) }
    }

    /// Maps `piece` at part `part`, which has none, from byte `from` of its section.
    fn map(&self, part: u64, piece: Piece, from: u64, access: u32) -> Result<()> {
        let at = self.at(part);
        let len = self.part_len(part) as usize;
        // The view needs a placeholder of exactly its size. One that is that already (the part
        // had a piece before, between two that are there) is refused as one that cannot be split.
        match split(at, len) {
            Err(error) if error.raw_os_error() == Some(ERROR_INVALID_ADDRESS as i32) => {}
            done => done?,
        }
        // SAFETY: the placeholder is the part's, and the section is a piece of the part's length.
        unsafe { replace(piece.section, at, from, len, access) }
    }

    /// Takes the view of part `part` away, and makes its addresses one placeholder with the
    /// free ones around them. The caller has taken the part out of `pieces`.
    fn unmap(&self, pieces: &BTreeMap<u64, Piece>, part: u64) -> Result<()> {
        let view = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: self.at(part).cast(),
        };
        // SAFETY: a view of this section begins there, and nobody reaches it by the callers'
        // contracts.
        if unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) } == 0 {
            let why = Error::last_os_error();
            // The maker may have taken the view away already ([`crate::Peer::take_piece`]).
            if self.ready.is_some() || !is_reserved(self.at(part)) {
                return Err(why);
            }
        }
        let before = pieces.range(..part).next_back();
        let from = before.map_or(0, |(&other, _)| other + self.parts_from(other));
        let after = pieces.range(part..).next();
        let to = after.map_or(self.len.div_ceil(PART), |(&other, _)| other);
        if to - from == self.parts_from(part) {
            return Ok(());
        }
        let end = (to * PART).min(self.len);
        // SAFETY: only placeholders are in the range, which begins and ends where a piece does.
        let done = unsafe {
            VirtualFree(
                self.at(from).cast(),
                (end - from * PART) as usize,
                MEM_RELEASE | COALESCE,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// The piece of the part that holds `at`, as this process has it: its handle here and its
    /// number. `None` when the part has none.
    pub(crate) fn piece(&self, at: u64) -> Option<(usize, u64)> {
        (self.pieces().get(&(at / PART)))
            .filter(|piece| !piece.section.is_null())
            .map(|piece| (piece.section as usize, piece.made))
    }

    /// What `act` makes of what [`Section::piece`] says, while the piece stays as it is.
    pub(crate) fn with_piece<T>(&self, at: u64, act: impl FnOnce(usize, u64) -> T) -> Option<T> {
        let pieces = self.pieces();
        let piece = pieces.get(&(at / PART))?;
        (!piece.section.is_null()).then(|| act(piece.section as usize, piece.made))
    }

    /// Maps the piece whose handle in this process is `handle` at the part that holds `at`, and
    /// closes the handle, whatever came of it. It takes the place of what this process had there.
    ///
    /// # Safety
    ///
    /// `handle` is this process's own handle of a piece of the pool, of the part's length,
    /// which nothing else uses or closes.
    pub(crate) unsafe fn give(&self, at: u64, handle: usize) -> Result<()> {
        let part = self.part_of(at);
        let (access, from) = match (self.given_block(part), self.block()) {
            (Some((_, true)), Some(block)) => (PAGE_READONLY, block.from),
            (Some(_), _) => (PAGE_READONLY, 0),
            _ => (PAGE_READWRITE, 0),
        };
        let mut pieces = self.pieces();
        let given = Piece {
            section: handle as HANDLE,
            made: 0,
            file: false,
            lent: false,
        };
        let old = match pieces.remove(&part) {
            Some(old) => {
                old.close();
                self.unmap(&pieces, part)
            }
            None => Ok(()),
        };
        let mapped = old.and_then(|()| self.map(part, given, from, access));
        // The view keeps the section: a handle beside it is one more thing the host holds for
        // each piece of each process.
        given.close();
        mapped?;
        pieces.insert(
            part,
            Piece {
                section: std::ptr::null_mut(),
                ..given
            },
        );
        Ok(())
    }

    /// Takes the piece at the part that holds `at` away from this process, if it has one, and
    /// closes it. Returns its number.
    pub(crate) fn take(&self, at: u64) -> Result<Option<u64>> {
        self.is_no_block(at, 1)?;
        let part = self.part_of(at);
        let mut pieces = self.pieces();
        // The image file's views stay as long as the pool.
        if pieces.get(&part).is_none_or(|piece| piece.file) {
            return Ok(None);
        }
        let Some(piece) = pieces.remove(&part) else {
            return Ok(None);
        };
        if let Some(ready) = &self.ready {
            ready[(part / 64) as usize].fetch_and(!(1 << (part % 64)), Ordering::Release);
        }
        // First, so that a view that cannot be taken away leaves no handle behind.
        piece.close();
        self.unmap(&pieces, part)?;
        Ok(Some(piece.made))
    }

    /// Whether this process was given the piece at the part that holds `at`, and has it.
    pub(crate) fn has_given(&self, at: u64) -> bool {
        self.ready.is_none() && self.pieces().contains_key(&self.part_of(at))
    }

    /// Where each piece is that this process was given and has. None in the maker.
    pub(crate) fn given(&self) -> Vec<u64> {
        if self.ready.is_some() {
            return Vec::new();
        }
        self.pieces().keys().map(|part| part * PART).collect()
    }

    /// Says that the pieces in the `len` bytes from `at` are used until as many
    /// [`Section::unpin`], whatever is attached: a queue of changes is read there.
    pub(crate) fn pin(&self, at: u64, len: u64) {
        let mut pinned = self.pinned();
        for part in at / PART..(at + len.max(1)).div_ceil(PART) {
            *pinned.entry(part).or_default() += 1;
        }
    }

    pub(crate) fn is_pinned(&self, at: u64) -> bool {
        self.pinned().contains_key(&(at / PART))
    }

    pub(crate) fn unpin(&self, at: u64, len: u64) {
        let mut pinned = self.pinned();
        for part in at / PART..(at + len.max(1)).div_ceil(PART) {
            if let Some(count) = pinned.get_mut(&part) {
                *count -= 1;
                if *count == 0 {
                    pinned.remove(&part);
                }
            }
        }
    }

    fn pinned(&self) -> MutexGuard<'_, BTreeMap<u64, u64>> {
        self.pinned.lock().unwrap_or_else(|held| held.into_inner())
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    pub(crate) fn commit(&self, at: u64, len: u64) -> Result<()> {
        let Some(ready) = &self.ready else {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool makes its pieces",
            ));
        };
        let parts = at / PART..(at + len).div_ceil(PART);
        if parts.clone().all(|part| is_ready(ready, part)) {
            return Ok(());
        }
        let mut pieces = self.pieces();
        for part in parts.filter(|&part| !is_ready(ready, part)) {
            match pieces.get(&part) {
                // The pages of the image file's views are there already.
                Some(piece) if piece.file => continue,
                // A piece made for lending ([`Section::reserve`]): its pages are committed in
                // its own section, so every process that has a view of it has them too.
                Some(_) => {
                    // SAFETY: the part's view of a section made with its pages reserved.
                    let done = unsafe {
                        VirtualAlloc(
                            self.at(part).cast(),
                            self.part_len(part) as usize,
                            MEM_COMMIT,
                            PAGE_READWRITE,
                        )
                    };
                    if done.is_null() {
                        return Err(Error::last_os_error());
                    }
                    ready[(part / 64) as usize].fetch_or(1 << (part % 64), Ordering::Release);
                    continue;
                }
                None => {}
            }
            let piece = make(self.part_len(part))?;
            if let Err(error) = self.show(part, piece, 0) {
                // SAFETY: the handle was made above, and nothing else has it.
                unsafe { CloseHandle(piece.section) };
                return Err(error);
            }
            pieces.insert(part, piece);
            ready[(part / 64) as usize].fetch_or(1 << (part % 64), Ordering::Release);
        }
        Ok(())
    }

    /// Makes a piece for the part that holds `at`, if it has none, and commits none of it: a
    /// section whose pages are only reserved, to be lent before anything is written there. Its
    /// pages are committed a whole part at a time when they are first touched, here
    /// ([`Section::commit`]) or in another view of it ([`crate::gather::CommittedOnTouch`]), and
    /// every view has them then. For the maker.
    pub(crate) fn reserve(&self, at: u64) -> Result<()> {
        if self.ready.is_none() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool makes its pieces",
            ));
        }
        let part = at / PART;
        let mut pieces = self.pieces();
        if pieces.contains_key(&part) {
            return Ok(());
        }
        let piece = make_reserved(self.part_len(part))?;
        let access = match self.code {
            true => PAGE_EXECUTE_READWRITE,
            false => PAGE_READWRITE,
        };
        if let Err(error) = self.map(part, piece, 0, access) {
            // SAFETY: the handle was made above, and nothing else has it.
            unsafe { CloseHandle(piece.section) };
            return Err(error);
        }
        pieces.insert(part, piece);
        Ok(())
    }

    /// Shows the `len` bytes of `code` from byte `from` at `at`, a whole part that has no piece
    /// yet, for running and for writing as a copy.
    pub(crate) fn show_code(
        &self,
        at: u64,
        code: &crate::code::host::Code,
        from: u64,
        len: u64,
    ) -> Result<()> {
        let part = at / PART;
        if !self.code {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool runs code in it",
            ));
        }
        let mut pieces = self.pieces();
        if at % PART != 0 || len != self.part_len(part) || pieces.contains_key(&part) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the image file is shown in a whole part that has no piece",
            ));
        }
        let at = self.at(part);
        match split(at, len as usize) {
            Err(error) if error.raw_os_error() == Some(ERROR_INVALID_ADDRESS as i32) => {}
            done => done?,
        }
        // SAFETY: the placeholder is the part's, and the bytes are inside the file's section.
        unsafe {
            replace(
                code.section(),
                at,
                from,
                len as usize,
                PAGE_EXECUTE_WRITECOPY,
            )?
        };
        pieces.insert(
            part,
            Piece {
                section: std::ptr::null_mut(),
                made: 0,
                file: true,
                lent: false,
            },
        );
        Ok(())
    }

    /// Of the pages of the image file's views in the `len` bytes from `at`, those in this
    /// process's working set: shared ones are the host's cache of the file, private ones were
    /// written and are this process's own.
    pub(crate) fn code_pages(&self, at: u64, len: u64) -> Result<crate::CodePages> {
        let mut pages = crate::CodePages::default();
        self.each_code_page(at, len, |_, cached| match cached {
            true => pages.cached += PAGE,
            false => pages.own += PAGE,
        })?;
        Ok(pages)
    }

    /// Has this process hold none of the image file's pages, until it touches one again. Those it
    /// wrote stay: the host would have to write them to its disk to have their memory.
    pub(crate) fn rest_code(&self) -> Result<()> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        self.each_code_page(0, u64::MAX, |page, cached| match runs.last_mut() {
            _ if !cached => {}
            Some((_, end)) if *end == page => *end += PAGE,
            _ => runs.push((page, page + PAGE)),
        })?;
        for (from, end) in runs {
            // As for a view of a file at rest, the call says that they were not locked.
            // SAFETY: pages of the file's views inside the pool, whose contents stay.
            unsafe { VirtualUnlock(self.base.add(from as usize).cast(), (end - from) as usize) };
        }
        Ok(())
    }

    /// Calls `each` with the place of each page that [`Section::code_pages`] tells of, in order,
    /// and whether it is the host's cache of the file.
    fn each_code_page(&self, at: u64, len: u64, mut each: impl FnMut(u64, bool)) -> Result<()> {
        let end = at.saturating_add(len);
        let shown: Vec<u64> = (self.pieces().iter())
            .filter(|(&part, piece)| piece.file && part * PART < end && at < (part + 1) * PART)
            .map(|(&part, _)| part)
            .collect();
        for part in shown {
            let from = (part * PART).max(at);
            let to = ((part + 1) * PART).min(end);
            let mut asked: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = (from..to)
                .step_by(PAGE as usize)
                .map(|page| PSAPI_WORKING_SET_EX_INFORMATION {
                    // SAFETY: inside the pool's addresses; only asked about.
                    VirtualAddress: unsafe { self.base.add(page as usize) }.cast(),
                    // SAFETY: zeros are a value of the type, and the call fills it.
                    VirtualAttributes: unsafe { std::mem::zeroed() },
                })
                .collect();
            // SAFETY: the records are this function's, of the size given.
            let told = unsafe {
                K32QueryWorkingSetEx(
                    GetCurrentProcess(),
                    asked.as_mut_ptr().cast(),
                    (asked.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
                )
            };
            if told == 0 {
                return Err(Error::last_os_error());
            }
            for (page, at) in asked.iter().zip((from..to).step_by(PAGE as usize)) {
                // SAFETY: the call wrote the record; every bit pattern is a value of it.
                let flags = unsafe { page.VirtualAttributes.Flags };
                // Bit 0: the page is in the working set. Bit 15: it can be shared.
                if flags & 1 != 0 {
                    each(at, flags & 1 << 15 != 0);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn parts(&self) -> *const u64 {
        self.ready
            .as_ref()
            .map_or(std::ptr::null(), |ready| ready.as_ptr().cast())
    }

    /// Where each committed piece begins, for the maker.
    pub(crate) fn committed_pieces(&self) -> Vec<u64> {
        let Some(ready) = &self.ready else {
            return Vec::new();
        };
        (0..self.len.div_ceil(PART))
            .filter(|&part| is_ready(ready, part))
            .map(|part| part * PART)
            .collect()
    }

    pub(crate) fn shown_pieces(&self) -> usize {
        (self.pieces().values()).filter(|piece| !piece.file).count()
    }

    /// Each piece of the pool this process shows, by where it begins, and whether it was made to be
    /// lent. The kernel's image file is not among them: its pages are the host's cache of the file,
    /// or this process's private copies.
    pub(crate) fn shown(&self) -> Vec<(u64, bool)> {
        (self.pieces().iter())
            .filter(|(_, piece)| !piece.file)
            .flat_map(|(&part, piece)| {
                (part..part + self.parts_from(part)).map(|part| (part * PART, piece.lent))
            })
            .collect()
    }

    /// Which pages of the piece at `at` are committed, the first in the lowest bit. One that is lent
    /// has those that a program touched, whichever.
    pub(crate) fn committed_pages(&self, at: u64) -> u16 {
        let mut pages = 0;
        let mut page = 0;
        while page < PART / PAGE {
            // SAFETY: zeros are a value of the type, and the call fills it.
            let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the call only asks about an address, whatever is there.
            let told = unsafe {
                VirtualQuery(
                    self.base.wrapping_add((at + page * PAGE) as usize).cast(),
                    &mut about,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            let many = about.RegionSize as u64 / PAGE;
            if told == 0 || many == 0 {
                break;
            }
            let end = (page + many).min(PART / PAGE);
            if about.State == MEM_COMMIT {
                (page..end).for_each(|page| pages |= 1 << page);
            }
            page = end;
        }
        pages
    }

    /// The host counts nothing for a section by itself.
    pub(crate) fn taken(&self) -> Option<u64> {
        None
    }

    /// How many bytes are committed, for the maker.
    pub(crate) fn committed(&self) -> u64 {
        let parts = self.ready.as_deref().unwrap_or_default();
        let parts: u32 = (parts.iter())
            .map(|it| it.load(Ordering::Acquire).count_ones())
            .sum();
        (u64::from(parts) * PART).min(self.len)
    }

    /// Whether a read or a write of the byte at `at`, which the host refused, can be done now. An
    /// error when the host has no memory to give for it.
    pub(crate) fn touched(&self, at: u64) -> Result<bool> {
        self.commit(at - at % PAGE, PAGE)?;
        // Another thread may have committed it since, or the page is shut.
        let _pieces = self.pieces();
        // SAFETY: zeros are a value of the type, and the call fills it.
        let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the address is inside the pool, as `Pool` checked, and is only asked about.
        let told = unsafe {
            VirtualQuery(
                self.base.add(at as usize).cast(),
                &mut about,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        Ok(told != 0 && about.State == MEM_COMMIT && about.Protect != PAGE_NOACCESS)
    }

    /// Calls `each` for every part of the `len` bytes from `at`, with the bytes in it.
    fn each_part(
        &self,
        at: u64,
        len: u64,
        mut each: impl FnMut(u64, u64, u64) -> Result<()>,
    ) -> Result<()> {
        let mut done = at;
        while done < at + len {
            let part = done / PART;
            let to = ((part + 1) * PART).min(at + len);
            each(part, done, to - done)?;
            done = to;
        }
        Ok(())
    }
}

impl Section {
    pub(crate) fn allow_code(&self, at: u64, len: u64) -> Result<()> {
        if !self.code {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool runs code in it",
            ));
        }
        self.each_part(at, len, |_, at, len| {
            // SAFETY: the range is inside one view, committed, as `Pool` and its caller answer
            // for; the pages keep their contents.
            protect(
                unsafe { self.base.add(at as usize) },
                len,
                PAGE_EXECUTE_READWRITE,
            )
            .map(drop)
        })
    }

    pub(crate) fn shut(&self, at: u64, len: u64, shut: bool) -> Result<()> {
        self.commit(at, len)?;
        let _pieces = self.pieces();
        let access = if shut { PAGE_NOACCESS } else { PAGE_READWRITE };
        self.each_part(at, len, |_, at, len| {
            // SAFETY: as in `allow_code`. A touch that the new access does not allow is a fault,
            // which is the caller's to answer for.
            protect(unsafe { self.base.add(at as usize) }, len, access).map(drop)
        })
    }

    /// Gives the host back the memory of the whole pages from `at` for `len` bytes. A piece
    /// they cover whole goes, with what the host set aside for it; of the others, the host
    /// takes the memory and keeps the place. Returns the parts whose pieces went, each with the
    /// number of its piece.
    pub(crate) fn discard(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        let mut gone = Vec::new();
        let Some(ready) = &self.ready else {
            return Ok(gone);
        };
        self.is_no_block(at, len)?;
        self.each_part(at, len, |part, at, len| {
            if !is_ready(ready, part) {
                // What was never committed has no memory to give back.
                return Ok(());
            }
            // The pages go first: they are nobody's, also where another view still holds the
            // piece. A view that touched a page keeps its memory for as long as it has the page,
            // so the kernel hides what it shows a second time ([`crate::Window`]) before it frees it.
            self.empty_part(at, len)?;
            // A piece that is free as a whole goes, and the host has back what it set aside.
            if len == self.part_len(part) {
                if let Some(made) = self.take(at)? {
                    gone.push((part * PART, made));
                }
            }
            Ok(())
        })?;
        Ok(gone)
    }

    /// As [`Section::empty`], and names each piece that lost some of its pages, or all, by the number it
    /// had: it has another from now on. Who has the piece under the old number lets go of it as if it
    /// went, and with it of the pages that this process gave back, which the host keeps for as long as
    /// anyone has them. Who needs the rest of it is given the piece again.
    ///
    /// The piece stays also when all of it is given back. This process may still read there, and finds
    /// nothing that it can go by ([`Section::empty_part`]). Nothing says to have it be there first.
    ///
    /// [`Section::empty`] does the first part.
    pub(crate) fn renumber_all(&self, at: u64, len: u64) -> Vec<(u64, u64)> {
        let parts = at / PART..(at + len).div_ceil(PART);
        parts.filter_map(|part| self.renumber(part)).collect()
    }

    /// Gives the piece of part `part`, if it has one, another number, and names it by the one it had.
    fn renumber(&self, part: u64) -> Option<(u64, u64)> {
        let mut pieces = self.pieces();
        let piece = pieces.get_mut(&part)?;
        let made = std::mem::replace(&mut piece.made, MADE.fetch_add(1, Ordering::Relaxed) + 1);
        Some((part * PART, made))
    }

    /// Drops what is in the `len` bytes from `at`, and keeps every piece.
    pub(crate) fn empty(&self, at: u64, len: u64) -> Result<()> {
        let Some(ready) = &self.ready else {
            return Ok(());
        };
        self.each_part(at, len, |part, at, len| match is_ready(ready, part) {
            true => self.empty_part(at, len),
            // What was never committed holds nothing.
            false => Ok(()),
        })
    }

    /// Drops what is in `len` bytes from `at`, inside one committed piece. What is read there before it is
    /// written again is undefined, as Windows says: zeros, or any contents that the page ever had.
    fn empty_part(&self, at: u64, len: u64) -> Result<()> {
        // A view of a piece is a range of its own, so this costs the same wherever it is.
        // SAFETY: the range is inside one committed view, as the callers checked; the call drops
        // the pages' contents and nothing else.
        let error =
            unsafe { DiscardVirtualMemory(self.base.add(at as usize).cast(), len as usize) };
        if error != 0 {
            return Err(Error::from_raw_os_error(error as i32));
        }
        Ok(())
    }

    /// Has this process hold no pages of what is shown in the `len` bytes from `at` in the room:
    /// they are the host's cache of the file, which has them without this process.
    pub(crate) fn rest_file(&self, at: u64, len: u64) {
        let _ = self.each_part(at, len, |_, at, len| {
            // As in `let_go`. The room follows the pool's own addresses.
            // SAFETY: the range is inside the room, as `Pool` checked; the call changes only
            // which pages are in the process's working set, and fails where nothing is shown.
            unsafe { VirtualUnlock(self.base.add(at as usize).cast(), len as usize) };
            Ok(())
        });
    }

    pub(crate) fn let_go(&self, at: u64, len: u64) {
        let _ = self.each_part(at, len, |_, at, len| {
            // Unlocking pages that are not locked takes them out of the process's working set.
            // The call then says they were not locked, which is no failure here.
            // SAFETY: the range is inside one view, as `Pool` checked; the pages stay readable
            // and keep their contents.
            unsafe { VirtualUnlock(self.base.add(at as usize).cast(), len as usize) };
            Ok(())
        });
    }
}

/// A new piece of `len` bytes, committed: the host sets aside memory for all of it now, and has
/// it back when the piece goes.
///
/// A piece is a section, not memory private to the kernel's process, also where it holds only
/// the kernel's own data (slab, page tables, stacks) that no guest process is ever given. The
/// kernel shows such pages at a second address of its own: a large allocation made of pages
/// that are not in order (vmalloc), and the records of the pages (vmemmap). Windows shows
/// memory at a second address only as a view of a section; memory private to a process has one
/// address and no other. A piece that no guest process was given is mapped by the kernel's
/// process alone, so the host counts it as that process's and trims it with that process's
/// working set. The guests report it as the kernel's own, apart from the pieces they share.
fn make(len: u64) -> Result<Piece> {
    make_section(len, PAGE_EXECUTE_READWRITE)
}

/// A piece whose pages are only reserved: the host sets nothing aside for one of them before it
/// is committed in the section.
fn make_reserved(len: u64) -> Result<Piece> {
    let piece = make_section(len, PAGE_EXECUTE_READWRITE | SEC_RESERVE)?;
    Ok(Piece {
        lent: true,
        ..piece
    })
}

/// Another handle of this process to `section`.
pub(crate) fn again(section: HANDLE) -> Result<HANDLE> {
    let mut made: HANDLE = std::ptr::null_mut();
    // SAFETY: the call takes this process's own handle and writes the one it makes to `made`.
    let done = unsafe {
        let here = GetCurrentProcess();
        DuplicateHandle(here, section, here, &mut made, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    match done {
        0 => Err(Error::last_os_error()),
        _ => Ok(made),
    }
}

fn make_section(len: u64, protect: u32) -> Result<Piece> {
    // No name that another program could open, and not inherited: a guest process is given a
    // handle of its own.
    // SAFETY: the call takes plain values; no attributes and no name are passed.
    let section = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            protect,
            (len >> 32) as u32,
            len as u32,
            std::ptr::null(),
        )
    };
    if section.is_null() {
        return Err(Error::last_os_error());
    }
    Ok(Piece {
        section,
        made: MADE.fetch_add(1, Ordering::Relaxed) + 1,
        file: false,
        lent: false,
    })
}

/// Gives the `len` bytes of committed pages at `at`, inside one view, another access, and returns
/// the first one's access before. They keep their contents.
pub(crate) fn protect(at: *mut u8, len: u64, access: u32) -> Result<u32> {
    let mut before = 0;
    // SAFETY: the callers answer for the range being theirs.
    let done = unsafe { VirtualProtect(at.cast(), len as usize, access, &mut before) };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(before)
}

/// How many words the bits for the parts of `len` bytes are.
fn words_for(len: u64) -> usize {
    len.div_ceil(PART).div_ceil(64) as usize
}

fn no_parts(len: u64) -> Vec<AtomicU64> {
    (0..words_for(len)).map(|_| AtomicU64::new(0)).collect()
}

fn is_ready(ready: &[AtomicU64], part: u64) -> bool {
    ready[(part / 64) as usize].load(Ordering::Acquire) & 1 << (part % 64) != 0
}

/// Makes the first `len` bytes of the placeholder at `at` a placeholder of their own.
fn split(at: *mut u8, len: usize) -> Result<()> {
    // SAFETY: the call changes placeholders only, and fails for anything else.
    let done = unsafe { VirtualFree(at.cast(), len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Puts a view of `section` in place of the placeholder at `at`, which is exactly the whole
/// pages that `len` bytes take. The host refuses a length past the end of the section, also
/// within the last page, so the last bytes of a file are asked for as they are.
///
/// # Safety
///
/// `section` is a handle of a section. Nobody uses the addresses for anything else.
unsafe fn replace(section: HANDLE, at: *mut u8, from: u64, len: usize, access: u32) -> Result<()> {
    // SAFETY: the caller's contract; the call fails where there is no such placeholder.
    let view = unsafe {
        MapViewOfFile3(
            section,
            GetCurrentProcess(),
            at.cast(),
            from,
            len,
            MEM_REPLACE_PLACEHOLDER,
            access,
            std::ptr::null_mut(),
            0,
        )
    };
    if view.Value.is_null() {
        return Err(Error::last_os_error());
    }
    Ok(())
}

// SAFETY: the room is raw addresses reached through pointers the callers answer for, and what
// is shown there is changed under the lock.
unsafe impl Send for Room {}
// SAFETY: as above.
unsafe impl Sync for Room {}

impl Room {
    fn show(&self, piece: u64, file: u32, from: u64, len: usize, write: bool) -> Result<()> {
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        self.clear(&mut shown, piece)?;
        // SAFETY: the piece is inside the room, as `Pool` checked.
        let at = unsafe { self.base.add(piece as usize) };
        let pages = len.next_multiple_of(PAGE as usize);
        // The view needs a placeholder of exactly its own size: the piece's, or the part of it
        // that the file has.
        match split(at, VIEW as usize) {
            // It is exactly a piece already: it was shown before, or is all that is left.
            Err(error) if error.raw_os_error() == Some(ERROR_INVALID_ADDRESS as i32) => {}
            done => done?,
        }
        if pages != VIEW as usize {
            split(at, pages)?;
        }
        let access = if write { PAGE_READWRITE } else { PAGE_READONLY };
        // SAFETY: `file` is the handle of a file's memory, which `Pool` was given.
        if let Err(error) = unsafe { replace(file as usize as HANDLE, at, from, len, access) } {
            self.join(&shown, piece, pages)?;
            return Err(error);
        }
        shown.insert(piece, pages);
        Ok(())
    }

    fn hide(&self, piece: u64) -> Result<()> {
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        self.clear(&mut shown, piece)
    }

    /// Takes away the view at `piece`, if there is one.
    fn clear(&self, shown: &mut BTreeMap<u64, usize>, piece: u64) -> Result<()> {
        let Some(&len) = shown.get(&piece) else {
            return Ok(());
        };
        // SAFETY: the piece is inside the room, and a view of this room begins there.
        let at = unsafe { self.base.add(piece as usize) };
        // SAFETY: as above.
        let done = unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS { Value: at.cast() },
                MEM_PRESERVE_PLACEHOLDER,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        shown.remove(&piece);
        self.join(shown, piece, len)
    }

    /// Makes `piece`, which has no view any more, one placeholder with what is free around it.
    /// A view that was shorter than the piece, with its `len` bytes of pages, left two of it.
    fn join(&self, shown: &BTreeMap<u64, usize>, piece: u64, len: usize) -> Result<()> {
        let before = shown.range(..piece).next_back();
        let from = before.map_or(0, |(&other, _)| other + VIEW);
        let after = shown.range(piece..).next();
        let to = after.map_or(self.len as u64, |(&other, _)| other);
        if to - from == VIEW && len == VIEW as usize {
            return Ok(());
        }
        // SAFETY: the range is this room's, and begins and ends where a piece does, or the room.
        let at = unsafe { self.base.add(from as usize) };
        // SAFETY: only placeholders are in the range.
        let done = unsafe { VirtualFree(at.cast(), (to - from) as usize, MEM_RELEASE | COALESCE) };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let shown = self
            .shown
            .get_mut()
            .unwrap_or_else(|held| held.into_inner());
        let pieces: Vec<u64> = shown.keys().copied().collect();
        let mut shown = std::mem::take(shown);
        for piece in pieces {
            let _ = self.clear(&mut shown, piece);
        }
        // SAFETY: the range is this value's own: placeholders only, joined and then released.
        unsafe {
            VirtualFree(self.base.cast(), self.len, MEM_RELEASE | COALESCE);
            VirtualFree(self.base.cast(), 0, MEM_RELEASE);
        }
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        let mut left = std::mem::take(
            self.pieces
                .get_mut()
                .unwrap_or_else(|held| held.into_inner()),
        );
        let parts: Vec<u64> = left.keys().copied().collect();
        for part in parts {
            if let Some(piece) = left.remove(&part) {
                piece.close();
                let _ = self.unmap(&left, part);
            }
        }
        // SAFETY: the pool's addresses are one placeholder again, this value's own.
        unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
    }
}
