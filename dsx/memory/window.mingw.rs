//! A window on Windows: a placeholder for the whole range, from which a page is split off and
//! replaced by a view of that page of its piece of the pool. A view is one page, so that any
//! page of the pool can follow any other; hiding a page puts its placeholder back.
//!
//! Windows changes what a view may be used for in place, up to what it was mapped for and no
//! further. So a view that is not to be run is mapped for writing, and one that is only to be read
//! is narrowed before anybody hears of it: whatever is asked of it later leaves the page there.
//!
//! The window's own memory is private to this process, which is what costs least. In a window that
//! lies behind its pool it is in pieces like the pool's instead, each a section: only a section can
//! be shown in another process, or in a compartment of one.

use crate::pool::{protect, Behind, Section};
use crate::{Access, PAGE};
use std::collections::BTreeMap;
use std::io::{Error, Result};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_INVALID_ADDRESS, HANDLE};
use windows_sys::Win32::System::Memory::{
    DiscardVirtualMemory, MapViewOfFile3, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2,
    VirtualFree, MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE,
    MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Joins the placeholders of a range into one (`MEM_COALESCE_PLACEHOLDERS`).
const COALESCE: u32 = 0x1;

pub(crate) struct Range {
    base: *mut u8,
    len: usize,
    shown: Mutex<BTreeMap<usize, Box<Block>>>,
    // Where the part that is ordinary memory begins, and how long it is, once there is one.
    own: Mutex<Option<(u64, u64)>>,
    // Where the part is in pieces instead, which the pool before the window knows as well.
    behind: Option<Arc<Behind>>,
}

/// How many pages one [`Block`] tells of: 2 MiB of addresses, which is what one page of the host's
/// own tables covers too.
const PAGES: usize = 512;

/// What is known of the pages of a part of the window. There is one for each part that has a view,
/// so a window costs nothing for addresses that show nothing, however many there are.
struct Block {
    // Which pages are views now, a bit each. A page that is not a view is a placeholder.
    views: [u64; PAGES / 64],
    // What each page that is a view shows (`what`).
    of: [u64; PAGES],
}

impl Block {
    fn is_view(&self, page: usize) -> bool {
        self.views[page / 64] & 1 << (page % 64) != 0
    }

    fn set_view(&mut self, page: usize, view: bool) {
        match view {
            true => self.views[page / 64] |= 1 << (page % 64),
            false => self.views[page / 64] &= !(1 << (page % 64)),
        }
    }
}

/// A page of a piece of a pool and how it may be used, as one number: the piece's number (which
/// no other piece had), the page's place in it, and the access.
fn what(made: u64, from: u64, access: Access) -> u64 {
    made << 6 | (from / PAGE) << 2 | u64::from(access.execute) << 1 | u64::from(access.write)
}

// SAFETY: the range is raw addresses reached through pointers the callers answer for, and
// what is shown is changed under the lock.
unsafe impl Send for Range {}
// SAFETY: as above.
unsafe impl Sync for Range {}

impl Range {
    pub(crate) fn reserve(len: u64) -> Result<Self> {
        // SAFETY: a new range anywhere the system chooses; nothing of this process is touched.
        let base = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                len as usize,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        };
        if base.is_null() {
            return Err(Error::last_os_error());
        }
        Ok(Self::over(base.cast(), len, None))
    }

    /// The window in the placeholder of `len` bytes at `base`, which is the value's from now on.
    pub(crate) fn over(base: *mut u8, len: u64, behind: Option<Arc<Behind>>) -> Self {
        Self {
            base,
            len: len as usize,
            shown: Mutex::new(BTreeMap::new()),
            own: Mutex::new(None),
            behind,
        }
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    pub(crate) fn show(&self, at: u64, pieces: &[(usize, u64, u64)], access: Access) -> Result<()> {
        let protection = match (access.write, access.execute) {
            (false, false) => PAGE_READONLY,
            (true, false) => PAGE_READWRITE,
            (false, true) => PAGE_EXECUTE_READ,
            (true, true) => PAGE_EXECUTE_READWRITE,
        };
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        for (page, &(section, from, made)) in pieces.iter().enumerate() {
            let index = at as usize / PAGE as usize + page;
            // SAFETY: the page is inside this window, as `Window` checked.
            let address = unsafe { self.base.add(index * PAGE as usize) };
            let what = what(made, from, access);
            let block = shown.entry(index / PAGES).or_insert_with(|| {
                Box::new(Block {
                    views: [0; PAGES / 64],
                    of: [0; PAGES],
                })
            });
            let page = index % PAGES;
            if block.is_view(page) {
                // Another thread may be using a page that stays: it must not go for a moment.
                if block.of[page] == what {
                    continue;
                }
                // So must one that shows the same page in another way. Windows refuses what the view
                // was not mapped for, which is only a page that is to be run or was.
                if block.of[page] >> 2 == what >> 2 && protect(address, PAGE, protection).is_ok() {
                    block.of[page] = what;
                    continue;
                }
                self.unmap(address)?;
                block.set_view(page, false);
            } else {
                // The page gets a placeholder of its own. One that is already exactly a page
                // (it was shown before) is refused as an address that cannot be split.
                // SAFETY: the page is a placeholder of this window, or part of one.
                let split = unsafe {
                    VirtualFree(
                        address.cast(),
                        PAGE as usize,
                        MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                    )
                };
                // SAFETY: reads this thread's last error.
                if split == 0 && unsafe { GetLastError() } != ERROR_INVALID_ADDRESS {
                    return Err(Error::last_os_error());
                }
            }
            if access.write || access.execute {
                map(section, from, address, protection)?;
            } else if map(section, from, address, PAGE_READWRITE).is_err() {
                // A piece that nobody may write to.
                map(section, from, address, protection)?;
            } else if protect(address, PAGE, protection).is_err() {
                // A page of a piece that is only reserved, and that nobody touched yet. The view is
                // never left open for more than was asked.
                self.unmap(address)?;
                map(section, from, address, protection)?;
            }
            block.set_view(page, true);
            block.of[page] = what;
        }
        Ok(())
    }

    pub(crate) fn hide(&self, at: u64, len: u64) -> Result<()> {
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        let (first, end) = ((at / PAGE) as usize, ((at + len) / PAGE) as usize);
        let mut emptied = Vec::new();
        for (&number, block) in shown.range_mut(first / PAGES..end.div_ceil(PAGES)) {
            let begins = number * PAGES;
            for word in 0..PAGES / 64 {
                let mut views = block.views[word];
                while views != 0 {
                    let page = word * 64 + views.trailing_zeros() as usize;
                    views &= views - 1;
                    if !(first..end).contains(&(begins + page)) {
                        continue;
                    }
                    // SAFETY: the page is inside this window, as `Window` checked.
                    self.unmap(unsafe { self.base.add((begins + page) * PAGE as usize) })?;
                    block.set_view(page, false);
                }
            }
            if block.views == [0; PAGES / 64] {
                emptied.push(number);
            }
        }
        for number in emptied {
            shown.remove(&number);
        }
        Ok(())
    }

    /// Turns the placeholder of the `len` bytes from `at` into addresses of ordinary memory, or of
    /// pieces, none of it committed.
    pub(crate) fn own(&self, at: u64, len: u64) -> Result<()> {
        let _shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        // SAFETY: the range is inside this window, as `Window` checked.
        let address = unsafe { self.base.add(at as usize) };
        // The whole window is one placeholder already, which has nothing to split.
        if len < self.len as u64 {
            // SAFETY: the range is part of a placeholder of this window.
            let split = unsafe {
                VirtualFree(
                    address.cast(),
                    len as usize,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                )
            };
            if split == 0 {
                return Err(Error::last_os_error());
            }
        }
        if let Some(behind) = &self.behind {
            behind.begins(at, Section::without_code(address, len));
            return Ok(());
        }
        // SAFETY: the range is a placeholder of exactly this length, which the call replaces.
        let made = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                address.cast(),
                len as usize,
                MEM_RESERVE | MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        if made.is_null() {
            return Err(Error::last_os_error());
        }
        *self.own.lock().unwrap_or_else(|held| held.into_inner()) = Some((at, len));
        Ok(())
    }

    /// The pieces of the window's own memory, where it is in pieces, and where they begin.
    fn pieces(&self) -> Option<&(u64, Section)> {
        self.behind.as_ref().and_then(|behind| behind.own())
    }

    pub(crate) fn commit(&self, at: u64, len: u64) -> Result<()> {
        if let Some((start, pieces)) = self.pieces() {
            return pieces.commit(at - start, len);
        }
        // SAFETY: the range is in the window's own memory, as `Window` checked. Pages that are
        // committed already stay as they are.
        let there = unsafe {
            VirtualAlloc(
                self.base.add(at as usize).cast(),
                len as usize,
                MEM_COMMIT,
                PAGE_READWRITE,
            )
        };
        match there.is_null() {
            true => Err(Error::last_os_error()),
            false => Ok(()),
        }
    }

    /// Gives back the memory of the `len` bytes from `at`, and names the pieces that other processes
    /// are to let go of, by their places in the window.
    pub(crate) fn discard(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        self.empty(at, len)?;
        Ok(self.apart(at, len))
    }

    /// Gives the pieces that the `len` bytes from `at` are in other numbers, and names them by their places in the
    /// window and the numbers they had.
    pub(crate) fn apart(&self, at: u64, len: u64) -> Vec<(u64, u64)> {
        let Some((start, pieces)) = self.pieces() else {
            return Vec::new();
        };
        let mut gone = pieces.renumber_all(at - start, len);
        gone.iter_mut().for_each(|(place, _)| *place += start);
        gone
    }

    pub(crate) fn empty(&self, at: u64, len: u64) -> Result<()> {
        if let Some((start, pieces)) = self.pieces() {
            return pieces.empty(at - start, len);
        }
        // SAFETY: the range is in the window's own memory, as `Window` checked, and the caller
        // has no use for what is in it.
        let error =
            unsafe { DiscardVirtualMemory(self.base.add(at as usize).cast(), len as usize) };
        match error {
            0 => Ok(()),
            _ => Err(Error::from_raw_os_error(error as i32)),
        }
    }

    /// Takes the view at `address` away and leaves a placeholder of a page there.
    fn unmap(&self, address: *mut u8) -> Result<()> {
        // SAFETY: `address` is where a view of this window begins.
        let done = unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: address.cast(),
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

/// Puts a view of the page from byte `from` of the piece `section` at `address`, which is a
/// placeholder of exactly one page.
fn map(section: usize, from: u64, address: *mut u8, protection: u32) -> Result<()> {
    // SAFETY: the callers answer for the placeholder being theirs, and for `section` being a piece of
    // a pool that holds the page.
    let view = unsafe {
        MapViewOfFile3(
            section as HANDLE,
            GetCurrentProcess(),
            address.cast(),
            from,
            PAGE as usize,
            MEM_REPLACE_PLACEHOLDER,
            protection,
            std::ptr::null_mut(),
            0,
        )
    };
    match view.Value.is_null() {
        true => Err(Error::last_os_error()),
        false => Ok(()),
    }
}

impl Drop for Range {
    fn drop(&mut self) {
        let _ = self.hide(0, self.len as u64);
        let own = *self.own.get_mut().unwrap_or_else(|held| held.into_inner());
        if let Some((at, len)) = own {
            // SAFETY: the range is this value's own ordinary memory, which is a placeholder again.
            unsafe {
                VirtualFree(
                    self.base.add(at as usize).cast(),
                    len as usize,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
            }
        }
        // The addresses of pieces go with them, which the pool may have for longer.
        let around = match self.pieces() {
            Some((at, pieces)) => [(0, *at as usize), ((at + pieces.len()) as usize, self.len)],
            None => [(0, self.len), (0, 0)],
        };
        for (from, to) in around {
            if from == to {
                continue;
            }
            // SAFETY: the range is this value's own: placeholders only, joined and then released.
            unsafe {
                let base = self.base.add(from).cast();
                VirtualFree(base, to - from, MEM_RELEASE | COALESCE);
                VirtualFree(base, 0, MEM_RELEASE);
            }
        }
    }
}
