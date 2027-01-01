//! The renderer's side of the graphics memory a guest kernel lends it (see
//! [`dsx_hal::lent_graphics`]): address space for the grants table, the release slots and the data
//! window, into which the kernel's own pieces of memory are mapped as it lends them.
//!
//! Each unit of the table and each piece of the window comes as the kernel's pieces, one section
//! each, which this process duplicated from the kernel's process. They are mapped side by side at
//! their offset in a reservation made of placeholders, so an offset in the table, the slots or the
//! window is the same offset from its reservation's start, as gfxstream's allocator reads it.
//! Unmapping a piece closes its sections: once the kernel lets go of them too, Windows takes their
//! pages and their commit back. Nothing here is reserved beyond address space, and nothing is
//! committed that the guest did not ask for.

use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::{IntoRawHandle, OwnedHandle};
use std::sync::Mutex;

use dsx_hal::graphics_memory::{
    table_units_max, write_grants_header, DataWindow, UNIT_SLOT_BYTES, UNIT_TABLE_BYTES,
};
use dsx_hal::video_slots::new_region_id;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::{
    MapViewOfFile3, UnmapViewOfFile2, VirtualAlloc2, VirtualFree, MEMORY_MAPPED_VIEW_ADDRESS,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `VirtualFree`'s flag that joins adjacent placeholders into one (`winnt.h`), which
/// windows-sys does not name.
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x0000_0001;

/// A section handle the kernel lent, closed when dropped.
struct Section(HANDLE);

// SAFETY: a section handle may be used and closed from any thread.
unsafe impl Send for Section {}
// SAFETY: as above; nothing changes it after it is made.
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The sections a kernel lent, as this module keeps them.
fn sections(handles: Vec<OwnedHandle>) -> Vec<Section> {
    (handles.into_iter())
        .map(|handle| Section(handle.into_raw_handle() as HANDLE))
        .collect()
}

/// The renderer's reservations of the grants table, of the release slots and of the whole data
/// window, with the kernel's pieces mapped in them; and the pieces of the window mapped now, by
/// offset: their lengths.
pub(crate) struct RendererGraphicsMemory {
    table: Mutex<Window>,
    slots: Mutex<Window>,
    window: Mutex<Window>,
    pieces: Mutex<BTreeMap<u64, u64>>,
}

/// A reservation: placeholders where no piece is mapped, and the pieces.
struct Window {
    base: *mut u8,
    len: u64,
    /// Free placeholders, by offset: their lengths.
    free: BTreeMap<u64, u64>,
    /// Mapped pieces, by offset: their lengths and sections.
    mapped: BTreeMap<u64, (u64, Section)>,
}

// SAFETY: the reservation is plain address space; the mutex orders every change to it.
unsafe impl Send for Window {}

impl Drop for Window {
    fn drop(&mut self) {
        let pieces: Vec<u64> = self.mapped.keys().copied().collect();
        for offset in pieces {
            self.unmap(offset);
        }
        // Every placeholder is released; the reservation goes with the last of them.
        for &offset in self.free.keys() {
            // SAFETY: a placeholder of this reservation.
            unsafe {
                VirtualFree(self.base.add(offset as usize).cast(), 0, MEM_RELEASE);
            }
        }
    }
}

impl Window {
    fn reserve(len: u64) -> io::Result<Window> {
        // SAFETY: a new reservation of `len` bytes as one placeholder.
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
            return Err(io::Error::last_os_error());
        }
        let mut free = BTreeMap::new();
        free.insert(0, len);
        Ok(Window {
            base: base.cast(),
            len,
            free,
            mapped: BTreeMap::new(),
        })
    }

    /// Splits the free placeholder that holds `[offset, offset + length)` so that range is one
    /// placeholder of its own.
    fn carve(&mut self, offset: u64, length: u64) -> io::Result<()> {
        let (&start, &size) = self
            .free
            .range(..=offset)
            .next_back()
            .filter(|&(&start, &size)| start + size >= offset + length)
            .ok_or_else(|| io::Error::other("the window has no free room there"))?;
        let end = start + size;
        if start == offset && size == length {
            self.free.remove(&start);
            return Ok(());
        }
        // SAFETY: a range inside one placeholder of this reservation; splitting it keeps the
        // address space reserved.
        let split = unsafe {
            VirtualFree(
                self.base.add(offset as usize).cast(),
                length as usize,
                MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
            )
        };
        if split == 0 {
            return Err(io::Error::last_os_error());
        }
        self.free.remove(&start);
        if offset > start {
            self.free.insert(start, offset - start);
        }
        if offset + length < end {
            self.free.insert(offset + length, end - offset - length);
        }
        Ok(())
    }

    /// Gives the placeholder at `offset` back to the free ones, joined with its free neighbours.
    fn release(&mut self, offset: u64, length: u64) {
        let mut start = offset;
        let mut end = offset + length;
        if let Some((&before, &size)) = self.free.range(..offset).next_back() {
            if before + size == offset {
                start = before;
            }
        }
        if let Some(&size) = self.free.get(&end) {
            end += size;
        }
        if start != offset || end != offset + length {
            // SAFETY: adjacent placeholders of this reservation, joined into one.
            let joined = unsafe {
                VirtualFree(
                    self.base.add(start as usize).cast(),
                    (end - start) as usize,
                    MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS,
                )
            };
            if joined == 0 {
                // Left as separate placeholders; a later piece is carved within one.
                self.free.insert(offset, length);
                return;
            }
            self.free.remove(&start);
            self.free.remove(&(offset + length));
        }
        self.free.insert(start, end - start);
    }

    /// Maps the whole of `section`, `length` bytes, at `offset` of the reservation, which keeps
    /// the section until it is unmapped.
    fn map_section(&mut self, section: Section, offset: u64, length: u64) -> io::Result<()> {
        if offset.checked_add(length).is_none_or(|end| end > self.len) {
            return Err(io::Error::other("the piece lies outside the window"));
        }
        self.carve(offset, length)?;
        // SAFETY: a placeholder carved to exactly the piece; the view replaces it.
        let view = unsafe {
            MapViewOfFile3(
                section.0,
                GetCurrentProcess(),
                self.base.add(offset as usize).cast(),
                0,
                length as usize,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        if view.Value.is_null() {
            let error = io::Error::last_os_error();
            self.release(offset, length);
            return Err(error);
        }
        self.mapped.insert(offset, (length, section));
        Ok(())
    }

    /// Maps `sections`, of `each` bytes each, one after the other from `offset`. Nothing of them
    /// stays mapped when one cannot be.
    fn map_sections(&mut self, offset: u64, sections: Vec<Section>, each: u64) -> io::Result<()> {
        let mut at = offset;
        for section in sections {
            if let Err(error) = self.map_section(section, at, each) {
                self.unmap_range(offset, at - offset);
                return Err(error);
            }
            at += each;
        }
        Ok(())
    }

    /// Unmaps every view in `length` bytes from `offset`.
    fn unmap_range(&mut self, offset: u64, length: u64) {
        let views: Vec<u64> = (self.mapped.range(offset..offset.saturating_add(length)))
            .map(|(&at, _)| at)
            .collect();
        for at in views {
            self.unmap(at);
        }
    }

    fn unmap(&mut self, offset: u64) {
        let Some((length, section)) = self.mapped.remove(&offset) else {
            return;
        };
        // SAFETY: a view this window mapped; the placeholder is kept for later pieces.
        unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.base.add(offset as usize).cast(),
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        };
        // The handle goes too: with the kernel's let go of as well, Windows takes back the
        // section's pages and its commit.
        drop(section);
        self.release(offset, length);
    }
}

/// Whether `each`-byte sections, `count` of them, make one unit of the table: the grants
/// table's part, then the release slots'.
fn is_unit(count: usize, each: u64) -> bool {
    each != 0
        && UNIT_TABLE_BYTES % each == 0
        && count as u64 * each == UNIT_TABLE_BYTES + UNIT_SLOT_BYTES
}

impl RendererGraphicsMemory {
    /// The reservations for `window`: `first` is the kernel's pieces of the table's first unit,
    /// sections of `each` bytes, the grants table's part first and then the release slots'. The
    /// header is written there with a new id, for a window of `window`'s size whose release
    /// slots are in the table's units. Nothing of the window is mapped until it is lent.
    pub(crate) fn lent(
        window: &DataWindow,
        first: Vec<OwnedHandle>,
        each: u64,
    ) -> io::Result<RendererGraphicsMemory> {
        let mut first = sections(first);
        if !is_unit(first.len(), each) {
            return Err(io::Error::other(
                "the kernel lent the table's first unit in pieces of another size",
            ));
        }
        let units = table_units_max(window);
        let mut table = Window::reserve(units * UNIT_TABLE_BYTES)?;
        let mut slots = Window::reserve(units * UNIT_SLOT_BYTES)?;
        let slot_sections = first.split_off((UNIT_TABLE_BYTES / each) as usize);
        table.map_sections(0, first, each)?;
        slots.map_sections(0, slot_sections, each)?;
        // The kernel lends only memory nobody has touched, which reads as zeros, and commits a
        // piece of it only when it is first touched: nothing is cleared here, which would commit
        // the whole unit. The header's piece is committed for the write below.
        // SAFETY: the first unit's views, mapped above and written by nobody else yet: the
        // kernel waits for the renderer to say the header is there.
        let header =
            unsafe { std::slice::from_raw_parts_mut(table.base, UNIT_TABLE_BYTES as usize) };
        if !write_grants_header(header, new_region_id(), window.window_bytes) {
            return Err(io::Error::other(
                "the grants table has no room for its header",
            ));
        }
        let window = Window::reserve(window.window_bytes)?;
        Ok(RendererGraphicsMemory {
            table: Mutex::new(table),
            slots: Mutex::new(slots),
            window: Mutex::new(window),
            pieces: Mutex::new(BTreeMap::new()),
        })
    }

    /// Maps the piece of `length` bytes at `offset` of the window that the kernel lent in
    /// `parts`: each part's offset and its sections of `each` bytes. Nothing of it stays mapped
    /// when a part cannot be.
    pub(crate) fn map_lent_piece(
        &self,
        offset: u64,
        length: u64,
        parts: Vec<(u64, Vec<OwnedHandle>)>,
        each: u64,
    ) -> io::Result<()> {
        let mut window = self.window.lock().unwrap_or_else(|e| e.into_inner());
        for (at, handles) in parts {
            let handles = sections(handles);
            let fits = at >= offset
                && (handles.len() as u64)
                    .checked_mul(each)
                    .and_then(|bytes| bytes.checked_add(at))
                    .is_some_and(|end| end <= offset + length);
            let mapped = if fits {
                window.map_sections(at, handles, each)
            } else {
                Err(io::Error::other("a part of the piece lies outside it"))
            };
            if let Err(error) = mapped {
                window.unmap_range(offset, length);
                return Err(error);
            }
        }
        drop(window);
        self.pieces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(offset, length);
        Ok(())
    }

    /// Maps the table's unit `unit` that the kernel lent in `handles` of `each` bytes: the grants
    /// table's part, then the release slots'.
    pub(crate) fn map_lent_unit(
        &self,
        unit: u64,
        handles: Vec<OwnedHandle>,
        each: u64,
    ) -> io::Result<()> {
        let mut handles = sections(handles);
        if !is_unit(handles.len(), each) {
            return Err(io::Error::other(
                "the kernel lent a unit of the table in pieces of another size",
            ));
        }
        let slot_sections = handles.split_off((UNIT_TABLE_BYTES / each) as usize);
        let mut table = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        table.map_sections(unit * UNIT_TABLE_BYTES, handles, each)?;
        if let Err(error) = slots.map_sections(unit * UNIT_SLOT_BYTES, slot_sections, each) {
            table.unmap_range(unit * UNIT_TABLE_BYTES, UNIT_TABLE_BYTES);
            return Err(error);
        }
        Ok(())
    }

    /// The table's reservation in this process and its length.
    pub(crate) fn table(&self) -> (*mut u8, u64) {
        let table = self.table.lock().unwrap_or_else(|e| e.into_inner());
        (table.base, table.len)
    }

    /// The release slots' reservation in this process and its length.
    pub(crate) fn slots(&self) -> (*mut u8, u64) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        (slots.base, slots.len)
    }

    /// The window's start in this process and its length.
    pub(crate) fn window(&self) -> (*mut u8, u64) {
        let window = self.window.lock().unwrap_or_else(|e| e.into_inner());
        (window.base, window.len)
    }

    /// Unmaps the piece at `offset` and closes its sections, which gives the kernel's pieces back
    /// to the host once the kernel lets go of them too.
    pub(crate) fn unmap_piece(&self, offset: u64) {
        let length = self
            .pieces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&offset);
        if let Some(length) = length {
            self.window
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unmap_range(offset, length);
        }
    }

    /// Unmaps the unit `unit` of the table and closes its sections.
    pub(crate) fn unmap_table_unit(&self, unit: u64) {
        self.table
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unmap_range(unit * UNIT_TABLE_BYTES, UNIT_TABLE_BYTES);
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unmap_range(unit * UNIT_SLOT_BYTES, UNIT_SLOT_BYTES);
    }
}
