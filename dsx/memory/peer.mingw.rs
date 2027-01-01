//! Handing a handle to another process on Windows: a duplicate made straight into the other
//! process's handle table.

use crate::PAGE;
use std::ffi::c_void;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS,
    ERROR_INVALID_PARAMETER, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};
use windows_sys::Win32::System::Memory::{
    UnmapViewOfFile2, VirtualAlloc2, VirtualAllocEx, VirtualQueryEx, VirtualUnlockEx,
    FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
    MEM_COMMIT, MEM_MAPPED, MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOPY,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, EVENT_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows_sys::Win32::System::WindowsProgramming::QueryProcessCycleTime;

// The system calls that read and write another process's memory. ReadProcessMemory and
// WriteProcessMemory end in them too, but the latter first looks at and changes the pages'
// protection, which makes a 4 KiB write take about 200 µs instead of 2 µs.
#[link(name = "ntdll")]
extern "system" {
    fn NtReadVirtualMemory(
        process: HANDLE,
        address: *const c_void,
        buffer: *mut c_void,
        size: usize,
        done: *mut usize,
    ) -> i32;
    fn NtWriteVirtualMemory(
        process: HANDLE,
        address: *mut c_void,
        buffer: *const c_void,
        size: usize,
        done: *mut usize,
    ) -> i32;
}

/// How many pages the host is asked about at once.
const LOOKS: usize = 512;

/// Whether pages of the region may be the process's own. No page of a section or a file that it has mapped
/// is, unless it gets a copy of its own as it writes: a guest process has some thousand such views, of
/// the kernel's pieces, and nobody has to look at the pages of any.
fn may_be_own(region: &MEMORY_BASIC_INFORMATION) -> bool {
    region.State == MEM_COMMIT
        && region.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
        && (region.Type != MEM_MAPPED
            || region.AllocationProtect & (PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY) != 0)
}

/// Whether the page is in memory for the process that was asked about alone, and may leave it.
fn is_own(look: &PSAPI_WORKING_SET_EX_INFORMATION) -> bool {
    const VALID: usize = 1;
    const SHARED: usize = 1 << 15;
    const LOCKED: usize = 1 << 22;
    // SAFETY: every form of the union is the same bits.
    let flags = unsafe { look.VirtualAttributes.Flags };
    flags & (VALID | SHARED | LOCKED) == VALID
}

pub(crate) struct Peer {
    process: HANDLE,
}

pub(crate) fn put_own_away(goes_on: &dyn Fn() -> bool) -> Result<(u64, bool)> {
    // SAFETY: the pseudo handle of this process is always there and needs no closing.
    let own = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess().cast()) };
    Peer::of(own)?.put_all_away(goes_on)
}

// SAFETY: a process handle may be used from any thread.
unsafe impl Send for Peer {}
// SAFETY: as above.
unsafe impl Sync for Peer {}

/// What the other process may do with a handle it is given. This process may do more with its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Right {
    /// Map a section to read it. No view of it can be made one that writes, or that runs code.
    MapRead,
    /// Map a section to read and write it, and not to run code there.
    MapWrite,
    /// Set an event.
    Set,
    /// Wait for an event.
    Wait,
    /// Set an event, and wait for it.
    SetAndWait,
    /// Read and write a pipe.
    Talk,
}

impl Right {
    fn access(self) -> u32 {
        match self {
            Right::MapRead => FILE_MAP_READ,
            Right::MapWrite => FILE_MAP_READ | FILE_MAP_WRITE,
            Right::Set => EVENT_MODIFY_STATE,
            Right::Wait => SYNCHRONIZATION_SYNCHRONIZE,
            Right::SetAndWait => EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
            Right::Talk => FILE_GENERIC_READ | FILE_GENERIC_WRITE,
        }
    }
}

/// A duplicate of this process's `handle` in the handle table of `to`, not inheritable, with every
/// right `handle` has or with `right` alone.
fn duplicate(handle: HANDLE, to: HANDLE, right: Option<Right>) -> Result<HANDLE> {
    let mut made: HANDLE = std::ptr::null_mut();
    // SAFETY: the call takes handles by value and writes the one it makes to `made`. A value
    // that is no handle of this process makes the call fail.
    let done = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            to,
            &mut made,
            right.map_or(0, Right::access),
            0,
            right.map_or(DUPLICATE_SAME_ACCESS, |_| 0),
        )
    };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(made)
}

impl Peer {
    pub(crate) fn of(process: BorrowedHandle<'_>) -> Result<Self> {
        // SAFETY: the pseudo handle of this process needs no closing.
        let own = unsafe { GetCurrentProcess() };
        Ok(Self {
            process: duplicate(process.as_raw_handle().cast(), own, None)?,
        })
    }

    pub(crate) fn give(&self, handle: usize, right: Right) -> Result<usize> {
        Ok(duplicate(handle as HANDLE, self.process, Some(right))? as usize)
    }

    pub(crate) fn fetch(&self, handle: usize) -> Result<usize> {
        self.fetched(handle, DUPLICATE_SAME_ACCESS)
    }

    pub(crate) fn take_over(&self, handle: usize) -> Result<usize> {
        // The host closes the peer's also when it makes none.
        self.fetched(handle, DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE)
    }

    fn fetched(&self, handle: usize, how: u32) -> Result<usize> {
        if !is_in_table(handle) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut made: HANDLE = std::ptr::null_mut();
        // SAFETY: as in `duplicate`, the other way round.
        let done = unsafe {
            DuplicateHandle(
                self.process,
                handle as HANDLE,
                GetCurrentProcess(),
                &mut made,
                0,
                0,
                how,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(made as usize)
    }

    pub(crate) fn take(&self, handle: usize) {
        if !is_in_table(handle) {
            return;
        }
        // SAFETY: the call takes handles by value, and with no process to give a duplicate to
        // it makes none. The caller answers for the peer not using the handle.
        unsafe {
            DuplicateHandle(
                self.process,
                handle as HANDLE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                0,
                DUPLICATE_CLOSE_SOURCE,
            )
        };
    }
}

/// Whether `handle` can be one of a process's table. 0 is none, and what is negative, in the 32 bits that
/// mean anything of a handle or in all of them, stands for something else, as -1 does for a process.
fn is_in_table(handle: usize) -> bool {
    i32::try_from(handle).is_ok_and(|handle| handle > 0)
}

impl Drop for Peer {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own.
        unsafe { CloseHandle(self.process) };
    }
}

/// What a call of the system that returns a status says, as a result.
fn status(status: i32, done: usize, len: usize) -> Result<()> {
    if status < 0 {
        return Err(Error::other(format!(
            "the system refused the other process's memory (status {status:#x})"
        )));
    }
    if done != len {
        return Err(Error::new(
            ErrorKind::UnexpectedEof,
            "part of the memory was not there",
        ));
    }
    Ok(())
}

impl Peer {
    pub(crate) fn reserve(&self, len: usize) -> Result<u64> {
        // SAFETY: the call makes a reservation in the peer and touches nothing of this process.
        let base = unsafe {
            VirtualAllocEx(
                self.process,
                std::ptr::null(),
                len,
                MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if base.is_null() {
            return Err(Error::last_os_error());
        }
        Ok(base as u64)
    }

    pub(crate) fn reserve_for_views(&self, len: usize) -> Result<u64> {
        // SAFETY: as in `reserve`. The call has no parameters beside its own.
        let base = unsafe {
            VirtualAlloc2(
                self.process,
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        };
        if base.is_null() {
            return Err(Error::last_os_error());
        }
        Ok(base as u64)
    }

    /// The only place that takes a view from another process. The addresses stay taken: without
    /// that a compartment of the peer's went on reaching the memory.
    pub(crate) fn take_view(&self, address: u64) -> bool {
        let view = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: address as *mut c_void,
        };
        // SAFETY: the call changes the peer alone, whose code finds a page that is not there. Where
        // no view begins it changes nothing.
        unsafe { UnmapViewOfFile2(self.process, view, MEM_PRESERVE_PLACEHOLDER) != 0 }
    }

    pub(crate) fn rest(&self, address: u64, len: usize) {
        // Unlocking pages that are not locked takes them out of the peer's working set. The call then
        // says that they were not locked, which is no failure here.
        // SAFETY: the call changes only which pages the peer holds: they stay readable to it, and keep
        // their contents.
        unsafe { VirtualUnlockEx(self.process, address as *const c_void, len) };
    }

    pub(crate) fn put_away(&self, from: u64, most: u64) -> Result<(u64, Option<u64>)> {
        let mut looks = vec![PSAPI_WORKING_SET_EX_INFORMATION::default(); LOOKS];
        let (mut at, mut gone) = (from, 0);
        loop {
            let mut region = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: the call writes one structure of the size it is told.
            let said = unsafe {
                VirtualQueryEx(
                    self.process,
                    at as *const c_void,
                    &mut region,
                    size_of_val(&region),
                )
            };
            if said == 0 {
                // Past the last address, or the peer is gone.
                let why = Error::last_os_error();
                return match why.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                    true => Ok((gone, None)),
                    false => Err(why),
                };
            }
            let end = region.BaseAddress as u64 + region.RegionSize as u64;
            let there = may_be_own(&region);
            while there && at < end {
                if gone >= most {
                    return Ok((gone, Some(at)));
                }
                let pages = ((end - at).min(most - gone).div_ceil(PAGE) as usize).min(LOOKS);
                let looks = &mut looks[..pages];
                for (page, look) in looks.iter_mut().enumerate() {
                    look.VirtualAddress = (at + page as u64 * PAGE) as *mut c_void;
                }
                // SAFETY: the call reads and writes these structures alone.
                let said = unsafe {
                    K32QueryWorkingSetEx(
                        self.process,
                        looks.as_mut_ptr().cast(),
                        size_of_val(looks) as u32,
                    )
                };
                if said == 0 {
                    return Err(Error::last_os_error());
                }
                for run in looks.chunk_by(|one, next| is_own(one) == is_own(next)) {
                    if is_own(&run[0]) {
                        let bytes = run.len() as u64 * PAGE;
                        self.rest(run[0].VirtualAddress as u64, bytes as usize);
                        gone += bytes;
                    }
                }
                at += pages as u64 * PAGE;
            }
            at = end;
        }
    }

    pub(crate) fn put_all_away(&self, goes_on: &dyn Fn() -> bool) -> Result<(u64, bool)> {
        let (mut at, mut gone) = (0, 0);
        while goes_on() {
            // As much as the host is asked about at once.
            let (bytes, next) = self.put_away(at, LOOKS as u64 * PAGE)?;
            gone += bytes;
            match next {
                Some(next) => at = next,
                None => return Ok((gone, true)),
            }
        }
        Ok((gone, false))
    }

    pub(crate) fn worked(&self) -> Option<u64> {
        let mut cycles = 0;
        // SAFETY: the call writes one number to `cycles`.
        let said = unsafe { QueryProcessCycleTime(self.process, &mut cycles) };
        (said != 0).then_some(cycles)
    }

    pub(crate) fn commit(&self, address: u64, len: usize) -> Result<()> {
        // SAFETY: as in `reserve`. Pages that are committed already keep what is in them.
        let done = unsafe {
            VirtualAllocEx(
                self.process,
                address as *const c_void,
                len,
                MEM_COMMIT,
                PAGE_READWRITE,
            )
        };
        if done.is_null() {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn read(&self, address: u64, into: &mut [u8]) -> Result<()> {
        let mut done = 0;
        // SAFETY: the call writes at most `into.len()` bytes to `into`, and only reads the peer.
        let called = unsafe {
            NtReadVirtualMemory(
                self.process,
                address as *const c_void,
                into.as_mut_ptr().cast(),
                into.len(),
                &mut done,
            )
        };
        status(called, done, into.len())
    }

    pub(crate) fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        let mut done = 0;
        // SAFETY: the call reads `bytes` and writes only the peer's memory.
        let called = unsafe {
            NtWriteVirtualMemory(
                self.process,
                address as *mut c_void,
                bytes.as_ptr().cast(),
                bytes.len(),
                &mut done,
            )
        };
        status(called, done, bytes.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, VirtualProtect, FILE_MAP_EXECUTE,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    /// This process as its own peer: it has both its own handle and the one that is given.
    fn itself() -> Peer {
        struct This;
        impl AsHandle for This {
            fn as_handle(&self) -> BorrowedHandle<'_> {
                // SAFETY: the pseudo handle of this process is always open.
                unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess().cast()) }
            }
        }
        Peer::of(This.as_handle()).unwrap()
    }

    #[test]
    fn x_fr2_a_section_given_to_read_is_never_written_and_one_to_write_runs_no_code() {
        const LEN: usize = 4096;
        // SAFETY: a section of this test's own, whose views are not read or written, and handles
        // that are closed once.
        unsafe {
            let own = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_EXECUTE_READWRITE,
                0,
                LEN as u32,
                std::ptr::null(),
            );
            assert!(!own.is_null());
            for (right, writes) in [(Right::MapRead, false), (Right::MapWrite, true)] {
                let given = itself().give(own as usize, right).unwrap() as HANDLE;
                let maps = |access| {
                    let view = MapViewOfFile(given, access, 0, 0, LEN);
                    let made = !view.Value.is_null();
                    if made {
                        UnmapViewOfFile(view);
                    }
                    made
                };
                assert_eq!(maps(FILE_MAP_WRITE), writes, "{right:?}");
                assert!(!maps(FILE_MAP_READ | FILE_MAP_EXECUTE), "{right:?}");
                // Nor does a view become more than it was mapped as.
                let view = MapViewOfFile(given, FILE_MAP_READ, 0, 0, LEN);
                assert!(!view.Value.is_null(), "{right:?}");
                for more in [PAGE_READWRITE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE] {
                    let mut before = 0;
                    let changed = VirtualProtect(view.Value, LEN, more, &mut before);
                    assert_eq!(changed, 0, "{right:?} became {more:#x}");
                }
                UnmapViewOfFile(view);
                CloseHandle(given);
            }
            CloseHandle(own);
        }
    }

    #[test]
    fn x_fr2_an_event_is_given_to_set_or_to_wait_for_and_to_both_only_where_that_is_asked() {
        // SAFETY: an event of this test's own, and handles that are closed once.
        unsafe {
            let own = CreateEventW(std::ptr::null(), 1, 1, std::ptr::null());
            assert!(!own.is_null());
            let [sets, waits] = [Right::Set, Right::Wait]
                .map(|right| itself().give(own as usize, right).unwrap() as HANDLE);
            assert_ne!(SetEvent(sets), 0);
            assert_eq!(SetEvent(waits), 0);
            assert_eq!(WaitForSingleObject(waits, 0), WAIT_OBJECT_0);
            assert_ne!(WaitForSingleObject(sets, 0), WAIT_OBJECT_0);
            let both = itself().give(own as usize, Right::SetAndWait).unwrap() as HANDLE;
            assert_ne!(SetEvent(both), 0);
            assert_eq!(WaitForSingleObject(both, 0), WAIT_OBJECT_0);
            for handle in [sets, waits, both, own] {
                CloseHandle(handle);
            }
        }
    }
}
