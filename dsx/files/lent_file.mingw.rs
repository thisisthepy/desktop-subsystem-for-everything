//! A part of a file that a guest's program has in its memory, for a program of the host that reads the file
//! itself in place of that memory.
//!
//! A driver of the host's that is to have what a program mapped would have the program touch every page of it
//! first. It reads the file from the host's disk instead. The guest's kernel says which part of which file that
//! is, once it saw that the program may read it there and changed nothing of it ([`LentFile`]). The borrower gets
//! no name of the file, and a handle that only reads: it reads the part and nothing beside it
//! ([`BorrowedFile`]).
//!
//! The handle is one of the lender's process. The borrower takes it out of that, which only a process that may do
//! so to the lender can: a guest's process cannot.

use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result};
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    DuplicateHandle, DUPLICATE_SAME_ACCESS, ERROR_HANDLE_EOF, ERROR_IO_PENDING, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    ReOpenFile, ReadFile, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READONLY,
};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// Which part of which file is lent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LentFile {
    /// Where the guest's program has it.
    pub address: u64,
    /// How many bytes it is.
    pub len: u64,
    /// Where in the file it begins.
    from: u64,
    /// The host's disk has all of the file, so it may be read past the host's cache.
    past_cache: bool,
    /// The file, as a handle of the lender's process.
    file: u64,
}

impl LentFile {
    /// What a loan of a file begins with. A loan of memory begins with an address, which is never this.
    pub const MARK: u64 = u64::MAX;

    /// The `len` bytes from `from` of `file`, which the guest's program has at `address`. They are lent for as
    /// long as the handle is kept that comes with them.
    pub fn new(
        file: &File,
        address: u64,
        from: u64,
        len: u64,
        past_cache: bool,
    ) -> Result<(Self, OwnedHandle)> {
        // SAFETY: gives a constant.
        let this = unsafe { GetCurrentProcess() };
        let own = duplicated(this, file.as_raw_handle().cast(), FILE_GENERIC_READ, 0)?;
        let lent = Self {
            address,
            len,
            from,
            past_cache,
            file: own.as_raw_handle() as u64,
        };
        Ok((lent, own))
    }

    /// As it goes to the borrower.
    pub fn to_bytes(&self) -> Vec<u8> {
        [
            Self::MARK,
            self.address,
            self.len,
            self.from,
            self.past_cache.into(),
            self.file,
        ]
        .into_iter()
        .flat_map(u64::to_le_bytes)
        .collect()
    }

    /// As [`LentFile::to_bytes`] wrote it.
    pub fn read(from: &mut impl Read) -> Result<Self> {
        let mut bytes = [0; 48];
        from.read_exact(&mut bytes)?;
        let mut words = [0; 6];
        for (word, bytes) in words.iter_mut().zip(bytes.chunks_exact(8)) {
            *word = u64::from_le_bytes(bytes.try_into().unwrap_or_default());
        }
        let [mark, address, len, from, past_cache, file] = words;
        let ends = |at: u64| {
            at.checked_add(len)
                .is_some_and(|end| end <= i64::MAX as u64)
        };
        if mark != Self::MARK || len == 0 || past_cache > 1 || !ends(address) || !ends(from) {
            return Err(Error::new(ErrorKind::InvalidData, "no loan of a file"));
        }
        Ok(Self {
            address,
            len,
            from,
            past_cache: past_cache == 1,
            file,
        })
    }
}

fn duplicated(from: HANDLE, handle: HANDLE, access: u32, options: u32) -> Result<OwnedHandle> {
    let mut made: HANDLE = null_mut();
    // SAFETY: handles by value and an out pointer. A value that is no handle makes the call fail.
    let done = unsafe {
        DuplicateHandle(
            from,
            handle,
            GetCurrentProcess(),
            &mut made,
            access,
            0,
            options,
        )
    };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and nobody else has it.
    Ok(unsafe { OwnedHandle::from_raw_handle(made.cast()) })
}

/// A lent part of a file as memory of this process, which nobody writes: the host's file cache has its
/// pages once, for everybody who has the file open. A program that writes the file meanwhile changes what is
/// here as well, as it does for the lender.
pub struct MappedFile {
    /// Where the view begins, and where in it the part does.
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    before: usize,
    len: u64,
}

// SAFETY: memory that is only read, for as long as this value is there.
unsafe impl Send for MappedFile {}
// SAFETY: as above.
unsafe impl Sync for MappedFile {}

impl MappedFile {
    /// A view of a file begins at a multiple of this.
    const WHOLE: u64 = 64 << 10;

    /// Maps what `lender`'s process lent. `lender` allows its handles to be duplicated.
    pub fn new(lent: &LentFile, lender: BorrowedHandle<'_>) -> Result<Self> {
        let lender = lender.as_raw_handle().cast();
        let theirs = duplicated(lender, lent.file as HANDLE, 0, DUPLICATE_SAME_ACCESS)?;
        let from = lent.from / Self::WHOLE * Self::WHOLE;
        let before = (lent.from - from) as usize;
        let len = usize::try_from(lent.len).map_err(|_| Error::from(ErrorKind::OutOfMemory))?;
        // SAFETY: an open file, and a view of a part that the host refuses when the file has less. The view
        // keeps the mapping, and that the file.
        unsafe {
            let mapping = CreateFileMappingW(
                theirs.as_raw_handle().cast(),
                null(),
                PAGE_READONLY,
                0,
                0,
                null(),
            );
            if mapping.is_null() {
                return Err(Error::last_os_error());
            }
            let mapping = OwnedHandle::from_raw_handle(mapping.cast());
            let view = MapViewOfFile(
                mapping.as_raw_handle().cast(),
                FILE_MAP_READ,
                (from >> 32) as u32,
                from as u32,
                before + len,
            );
            if view.Value.is_null() {
                return Err(Error::last_os_error());
            }
            Ok(Self {
                view,
                before,
                len: lent.len,
            })
        }
    }

    /// Where the part begins.
    pub fn as_ptr(&self) -> *const u8 {
        // SAFETY: inside the view.
        unsafe { self.view.Value.cast::<u8>().add(self.before) }
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing is lent. Something always is.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for MappedFile {
    fn drop(&mut self) {
        // SAFETY: this value's own view, which nobody has any more.
        unsafe { UnmapViewOfFile(self.view) };
    }
}

/// A read that may be under way.
struct Under {
    /// The host writes it until the read is over, so it stays where it is.
    state: Box<OVERLAPPED>,
    event: OwnedHandle,
    /// How it ended, if it was over at once.
    ended: Option<Result<usize>>,
    begun: bool,
}

/// A lent part of a file as this process reads it, several pieces at a time.
pub struct BorrowedFile {
    file: OwnedHandle,
    len: u64,
    from: u64,
    under: Vec<Under>,
}

// SAFETY: the states are written by the host for reads that this value began, and looked at by who has it.
unsafe impl Send for BorrowedFile {}

impl BorrowedFile {
    /// Pieces are read from places in the file that are multiples of this, into memory that begins at one.
    pub const WHOLE: u64 = 4096;

    /// Opens what `lender`'s process lent, for `pieces` reads at a time. `lender` allows its handles to be
    /// duplicated.
    pub fn new(lent: &LentFile, lender: BorrowedHandle<'_>, pieces: usize) -> Result<Self> {
        let lender = lender.as_raw_handle().cast();
        let theirs = duplicated(lender, lent.file as HANDLE, 0, DUPLICATE_SAME_ACCESS)?;
        let reopened = |flags: u32| {
            // SAFETY: an open file. The new handle is one of its own.
            let file = unsafe {
                ReOpenFile(
                    theirs.as_raw_handle().cast(),
                    FILE_GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    FILE_FLAG_OVERLAPPED | flags,
                )
            };
            if file == INVALID_HANDLE_VALUE {
                return Err(Error::last_os_error());
            }
            // SAFETY: made just now, and nobody else has it.
            Ok(unsafe { OwnedHandle::from_raw_handle(file.cast()) })
        };
        // Where the host cannot read a file past its cache, it can through it.
        let file = match lent.past_cache {
            true => reopened(FILE_FLAG_NO_BUFFERING).or_else(|_| reopened(0))?,
            false => reopened(0)?,
        };
        let under = (0..pieces).map(|_| {
            // SAFETY: makes an event of this value's own.
            let event = unsafe { CreateEventW(null(), 1, 0, null()) };
            if event.is_null() {
                return Err(Error::last_os_error());
            }
            Ok(Under {
                state: Box::default(),
                // SAFETY: made just now, and nobody else has it.
                event: unsafe { OwnedHandle::from_raw_handle(event.cast()) },
                ended: None,
                begun: false,
            })
        });
        Ok(Self {
            under: under.collect::<Result<_>>()?,
            file,
            len: lent.len,
            from: lent.from,
        })
    }

    /// How many bytes are lent.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing is lent. Something always is.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many bytes of the file a read of byte `at` gives before that byte.
    pub fn before(&self, at: u64) -> usize {
        ((self.from + at) % Self::WHOLE) as usize
    }

    /// Begins read `piece` of byte `at` of what is lent and what follows it. It ends with [`BorrowedFile::end`],
    /// which gives where in `into` that byte is. `room` is a multiple of [`BorrowedFile::WHOLE`].
    ///
    /// # Safety
    ///
    /// `into` has `room` bytes that nothing else uses until this read has ended or this value is gone.
    pub unsafe fn begin(
        &mut self,
        piece: usize,
        at: u64,
        into: *mut u8,
        room: usize,
    ) -> Result<()> {
        let wrong = || Error::from(ErrorKind::InvalidInput);
        let under = self.under.get_mut(piece).ok_or_else(wrong)?;
        let length = u32::try_from(room).map_err(|_| wrong())?;
        if under.begun
            || at >= self.len
            || into as u64 % Self::WHOLE != 0
            || room as u64 % Self::WHOLE != 0
        {
            return Err(wrong());
        }
        let place = (self.from + at) / Self::WHOLE * Self::WHOLE;
        *under.state = OVERLAPPED {
            hEvent: under.event.as_raw_handle().cast(),
            ..OVERLAPPED::default()
        };
        under.state.Anonymous.Anonymous.Offset = place as u32;
        under.state.Anonymous.Anonymous.OffsetHigh = (place >> 32) as u32;
        // SAFETY: an open file, the caller's word for the room, and a state that stays until the read is over.
        let begun = unsafe {
            ReadFile(
                self.file.as_raw_handle().cast(),
                into,
                length,
                null_mut(),
                &mut *under.state,
            )
        };
        under.ended = None;
        if begun == 0 {
            let why = Error::last_os_error();
            if why.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                under.ended = Some(at_the_end(why));
            }
        }
        under.begun = true;
        Ok(())
    }

    /// Waits for read `piece`, which was to give byte `at`: where that is in its room, and how many bytes of what
    /// is lent are there from it on. None where the file has become shorter.
    pub fn end(&mut self, piece: usize, at: u64) -> Result<(usize, usize)> {
        let wrong = || Error::from(ErrorKind::InvalidInput);
        let under = self.under.get_mut(piece).filter(|under| under.begun);
        let under = under.ok_or_else(wrong)?;
        under.begun = false;
        let read = match under.ended.take() {
            Some(ended) => ended?,
            None => {
                let mut read = 0;
                let file = self.file.as_raw_handle().cast();
                // SAFETY: the read that was begun with this state, which this waits for.
                if unsafe { GetOverlappedResult(file, &*under.state, &mut read, 1) } != 0 {
                    read as usize
                } else {
                    at_the_end(Error::last_os_error())?
                }
            }
        };
        let before = self.before(at);
        let left = self.len.saturating_sub(at);
        Ok((
            before,
            (read.saturating_sub(before) as u64).min(left) as usize,
        ))
    }
}

/// A read behind the end of a file is one of nothing.
fn at_the_end(why: Error) -> Result<usize> {
    if why.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
        return Ok(0);
    }
    Err(why)
}

impl Drop for BorrowedFile {
    fn drop(&mut self) {
        let file = self.file.as_raw_handle().cast();
        for under in self
            .under
            .iter()
            .filter(|it| it.begun && it.ended.is_none())
        {
            let mut read = 0;
            // SAFETY: a read of this value's, which the host is done with when this returns.
            unsafe {
                CancelIoEx(file, &*under.state);
                GetOverlappedResult(file, &*under.state, &mut read, 1);
            }
        }
    }
}
