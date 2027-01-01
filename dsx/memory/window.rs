//! A window: a range of addresses in which pages of a pool are shown a second time.
//!
//! A guest's kernel that runs as code of the host process reads its memory at the pool's own
//! addresses, where the pages are in order. It also wants runs of addresses whose pages are
//! not in order (a large allocation made of whatever pages were free). The window is that
//! range: the kernel picks an address in it, and the host shows the page there as well. Both
//! addresses are the same memory.

use crate::{Access, Pool, PAGE};
use std::io::{Error, ErrorKind, Result};

#[cfg_attr(windows, path = "window.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "window.linux.rs")]
#[cfg_attr(target_os = "macos", path = "window.macos.rs")]
mod host;

/// A range of this process's addresses that shows pages of pools.
pub struct Window {
    host: host::Range,
    len: u64,
    /// The part that is memory of this process's own, once there is one.
    own: std::sync::OnceLock<std::ops::Range<u64>>,
}

impl Window {
    /// `len` bytes of addresses, a whole number of pages, that show nothing yet. An address
    /// that shows nothing cannot be read or written.
    pub fn reserve(len: u64) -> Result<Self> {
        if len == 0 || len % PAGE != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a window is a whole number of pages",
            ));
        }
        Ok(Self {
            host: host::Range::reserve(len)?,
            len,
            own: std::sync::OnceLock::new(),
        })
    }

    /// The window in the placeholder at `base`, which lies right behind a pool that knows the
    /// window's own memory by `behind`.
    ///
    /// # Safety
    ///
    /// `base` is a placeholder of `behind`'s length that nothing else uses or frees.
    #[cfg(windows)]
    pub(crate) unsafe fn behind(
        base: *mut u8,
        behind: std::sync::Arc<crate::pool::Behind>,
    ) -> Self {
        let len = behind.len();
        Self {
            host: host::Range::over(base, len, Some(behind)),
            len,
            own: std::sync::OnceLock::new(),
        }
    }

    /// The window whose addresses `behind` has, right behind the pool that knows the window's own memory by
    /// it.
    #[cfg(target_os = "macos")]
    pub(crate) fn behind(behind: std::sync::Arc<crate::pool::Behind>) -> Self {
        let len = behind.len();
        Self {
            host: host::Range::over(behind),
            len,
            own: std::sync::OnceLock::new(),
        }
    }

    /// Where the window begins in this process.
    pub fn address(&self) -> *mut u8 {
        self.host.base()
    }

    /// How many bytes of addresses the window has.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the window has no addresses. It never has none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn check(&self, at: u64, len: u64) -> Result<()> {
        match at.checked_add(len) {
            Some(end) if end <= self.len && at % PAGE == 0 && len % PAGE == 0 => Ok(()),
            _ => Err(Error::new(
                ErrorKind::InvalidInput,
                "the range is not whole pages inside the window",
            )),
        }
    }

    /// Whether some of the `len` bytes from `at` are the window's own memory, which shows nothing
    /// of a pool.
    fn check_shown(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        match self.own.get() {
            Some(own) if at < own.end && own.start < at + len => Err(Error::new(
                ErrorKind::InvalidInput,
                "the range is in the window's own memory",
            )),
            _ => Ok(()),
        }
    }

    /// Shows the `len` bytes of `pool` from `from` at `at` in the window, for what
    /// `access` says. All three are whole pages. Whatever those addresses
    /// showed before, they show these pages now. One that already showed its page that way is
    /// left as it is, so a thread may go on using it meanwhile. One that showed the same page for less
    /// or more changes in place: a thread may go on with what both let it do. Only a page that is to be
    /// run, or no longer, may go for a moment. The pool's pages are committed ones, and the pool
    /// outlives what is shown of it.
    pub fn show(&self, at: u64, pool: &Pool, from: u64, len: u64, access: Access) -> Result<()> {
        self.check_shown(at, len)?;
        match from.checked_add(len) {
            Some(end) if end <= pool.len() && from % PAGE == 0 => {}
            _ => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "the pages are not inside the pool",
                ))
            }
        }
        #[cfg(windows)]
        {
            // Each page is shown from the piece of the pool it is in, which the pool may make
            // anew after it went: the window tells the two apart by the piece's number.
            let pieces = (0..len / PAGE)
                .map(|page| {
                    let at = from + page * PAGE;
                    let (section, made) = pool.piece(at).ok_or_else(|| {
                        Error::new(ErrorKind::InvalidInput, "the page is not committed")
                    })?;
                    Ok((section, at % crate::VIEW, made))
                })
                .collect::<Result<Vec<_>>>()?;
            self.host.show(at, &pieces, access)
        }
        // Each run is shown from the file that holds it: the pool's, or the file of a piece
        // the pool lent.
        #[cfg(target_os = "linux")]
        {
            let mut place = at;
            for (count, file, start) in pool.sources(from, len) {
                let file = file.map_or(pool.handle(), |file| file as usize);
                self.host.show(place, file, start, count, access)?;
                place += count;
            }
            Ok(())
        }
        // The pages are mapped a second time from where the pool has them, whichever pieces they
        // are in, or the file of one the pool lent. A piece that goes later stays for as long as
        // the window shows a page of it.
        #[cfg(target_os = "macos")]
        self.host.show(at, pool.address(from), len, access)
    }

    /// Makes the `len` bytes of addresses from `at`, which show nothing, memory of this process's
    /// own that is in no pool: for what the kernel uses at these addresses alone. It takes no
    /// memory, and nothing the host counts as promised, until a page is committed. Once in a
    /// window, for whole blocks of 64 KiB.
    ///
    /// In a window that lies behind its pool ([`Pool::for_kernel_with_window`]) each block is a
    /// section of its own, which another process can be given ([`Pool::piece`]).
    pub fn own(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        if len == 0 || at % crate::VIEW != 0 || len % crate::VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a window's own memory is whole blocks of it",
            ));
        }
        let mut made = Ok(());
        let own = self.own.get_or_init(|| {
            made = self.host.own(at, len);
            match made {
                Ok(()) => at..at + len,
                Err(_) => 0..0,
            }
        });
        made?;
        match *own == (at..at + len) {
            true => Ok(()),
            false => Err(Error::new(
                ErrorKind::AlreadyExists,
                "the window has other memory of its own",
            )),
        }
    }

    fn check_own(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        match self.own.get() {
            Some(own) if own.start <= at && at + len <= own.end => Ok(()),
            _ => Err(Error::new(
                ErrorKind::InvalidInput,
                "the range is not in the window's own memory",
            )),
        }
    }

    /// Has the `len` bytes from `at` of the window's own memory ([`Window::own`]) be there to be
    /// used: zeros, or what is in them already. Linux has them there at once. What is around them in
    /// their blocks of 64 KiB may be there afterwards too.
    pub fn commit(&self, at: u64, len: u64) -> Result<()> {
        self.check_own(at, len)?;
        #[cfg(any(windows, target_os = "macos"))]
        self.host.commit(at, len)?;
        Ok(())
    }

    /// Has the page that holds the byte at `address` be there after the host refused a read or a
    /// write of it. `true` when the same read or write is to be done again, `false` when the
    /// address is not in the window's own memory. An error when the host has no memory to give
    /// for it.
    #[cfg(windows)]
    pub fn touched(&self, address: u64) -> Result<bool> {
        let at = address.checked_sub(self.host.base() as u64);
        match at.map(|at| at - at % PAGE) {
            Some(page) if self.check_own(page, PAGE).is_ok() => {
                self.commit(page, PAGE).map(|()| true)
            }
            _ => Ok(false),
        }
    }

    /// As the other, for the pieces of a window that lies behind its pool. `true` when the touch is to be
    /// done again. It allocates nothing: a fault's handler calls it.
    #[cfg(target_os = "macos")]
    pub fn touched(&self, address: u64) -> bool {
        let at = address.checked_sub(self.host.base() as u64);
        at.is_some_and(|at| self.check_own(at - at % PAGE, PAGE).is_ok() && self.host.touched(at))
    }

    /// Gives the host back the memory of the `len` bytes from `at` of the window's own memory, which
    /// are committed. What was in them is lost: what is read there then is undefined, zeros or anything
    /// that was ever in them, and they take memory again once they are written. Where the host counts what it promised, it still does:
    /// taking that back would have a thread that reads them at that moment fail.
    pub fn discard(&self, at: u64, len: u64) -> Result<()> {
        self.check_own(at, len)?;
        self.host.discard(at, len)?;
        Ok(())
    }

    /// As [`Window::discard`], and says which pieces that other processes may have been given are to
    /// be let go of ([`Pool::take`]), by their places in the pool and with their numbers, as
    /// [`Pool::give_back`] does. Each has another number after it, also one that is given back whole:
    /// unlike a piece of the pool it stays, and this process goes on reading it.
    /// None in a window whose own memory is this process's alone.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn give_back(&self, pool: &Pool, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        self.check_own(at, len)?;
        let mut gone = self.host.discard(at, len)?;
        let from = pool.window_at();
        gone.iter_mut().for_each(|(place, _)| *place += from);
        Ok(gone)
    }

    /// Names the pieces that the `len` bytes from `at` are in, as [`Window::give_back`] does, and gives them other
    /// numbers. Nothing of what is in them changes, and this process goes on with them.
    #[cfg(windows)]
    pub fn apart(&self, pool: &Pool, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        self.check_own(at, len)?;
        let mut gone = self.host.apart(at, len);
        let from = pool.window_at();
        gone.iter_mut().for_each(|(place, _)| *place += from);
        Ok(gone)
    }

    /// Gives the host back the memory of the `len` bytes from `at`, as [`Window::give_back`] does, and tells nobody.
    /// It takes no lock and allocates nothing: the kernel calls it under a lock of its own.
    #[cfg(windows)]
    pub fn empty(&self, at: u64, len: u64) -> Result<()> {
        self.check_own(at, len)?;
        self.host.empty(at, len)
    }

    /// Makes the `len` bytes of addresses from `at` show nothing again. Addresses that showed
    /// nothing stay so.
    pub fn hide(&self, at: u64, len: u64) -> Result<()> {
        self.check_shown(at, len)?;
        self.host.hide(at, len)
    }
}
