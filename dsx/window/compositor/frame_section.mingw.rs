//! Memory a read-back frame crosses from the renderer to the window manager in.
//!
//! When the renderer's Vulkan driver refuses the task windows' Direct3D textures, the renderer
//! reads each frame back to memory. The window manager makes a page-file-backed section for
//! the display ([`FrameSection`]), hands its handle to the renderer, which maps it once
//! ([`FrameView`]) and writes the frame's rows into it, and then writes the rows into the
//! window's texture. Both sides map the same pages, so a frame is copied once on each side and
//! never through the pipe between them.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ,
    FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    SEC_COMMIT,
};

/// A view of a section mapped into this process, unmapped when dropped.
struct Mapped {
    base: *mut u8,
    len: usize,
}

// SAFETY: plain memory; the frame protocol orders who writes and who reads it.
unsafe impl Send for Mapped {}
// SAFETY: as above.
unsafe impl Sync for Mapped {}

impl Mapped {
    /// Maps the whole of `section` for reading and writing.
    fn map(section: HANDLE) -> Result<Mapped, String> {
        // SAFETY: a live section handle; 0 bytes maps all of it.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0) };
        if view.Value.is_null() {
            return Err(format!(
                "a frame's memory could not be mapped: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: plain data filled by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of the view just mapped in this process.
        let got = unsafe {
            VirtualQuery(
                view.Value,
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        let mapped = Mapped {
            base: view.Value.cast(),
            len: if got == 0 { 0 } else { info.RegionSize },
        };
        if mapped.len == 0 {
            return Err("a frame's memory has no size".into());
        }
        Ok(mapped)
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: the view `map` made, unmapped once.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.base.cast(),
            })
        };
    }
}

/// The window manager's section for one display's read-back frames, mapped while it lives.
pub struct FrameSection {
    handle: HANDLE,
    view: Mapped,
    bytes: usize,
}

// SAFETY: a kernel handle and plain memory.
unsafe impl Send for FrameSection {}
// SAFETY: as above.
unsafe impl Sync for FrameSection {}

impl FrameSection {
    /// A section of `bytes` bytes, backed by the page file.
    pub fn new(bytes: usize) -> Result<FrameSection, String> {
        let length = bytes.max(1) as u64;
        // SAFETY: an unnamed page-file-backed section with default security.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_COMMIT,
                (length >> 32) as u32,
                length as u32,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(format!(
                "memory for a task window's read-back frames could not be made: {}",
                std::io::Error::last_os_error()
            ));
        }
        match Mapped::map(handle) {
            Ok(view) => Ok(FrameSection {
                handle,
                view,
                bytes,
            }),
            Err(why) => {
                // SAFETY: the section made above, closed once.
                unsafe { CloseHandle(handle) };
                Err(why)
            }
        }
    }

    /// The handle the renderer is given (duplicated into its process).
    pub fn handle(&self) -> isize {
        self.handle as isize
    }

    /// How many bytes a frame may fill.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The first `len` bytes, as the renderer last wrote them; `None` past the section's end.
    pub fn read(&self, len: usize) -> Option<&[u8]> {
        // SAFETY: within the mapped view, which lives as long as `self`.
        (len <= self.bytes && len <= self.view.len)
            .then(|| unsafe { std::slice::from_raw_parts(self.view.base, len) })
    }
}

impl Drop for FrameSection {
    fn drop(&mut self) {
        // SAFETY: the section this value made, closed once; the view goes after it, which the
        // section's pages outlive.
        unsafe { CloseHandle(self.handle) };
    }
}

/// The renderer's view of a section the window manager handed over. The handle stays the
/// renderer's to close; the view is unmapped when this goes.
pub struct FrameView {
    view: Mapped,
}

impl FrameView {
    /// Maps the section `handle` names.
    pub fn map(handle: isize) -> Result<FrameView, String> {
        Ok(FrameView {
            view: Mapped::map(handle as HANDLE)?,
        })
    }

    /// Writes `bytes` at the start of the section. False, and nothing written, when they do
    /// not fit.
    pub fn write(&self, bytes: &[u8]) -> bool {
        self.write_below(0, bytes)
    }

    /// Writes `bytes` after `above` bytes of zeros at the start of the section. False, and nothing
    /// written, when they do not fit.
    pub fn write_below(&self, above: usize, bytes: &[u8]) -> bool {
        let fits = above.checked_add(bytes.len());
        if fits.is_none_or(|all| all > self.view.len) {
            return false;
        }
        // SAFETY: within the mapped view; the window manager reads it only after the frame is
        // said to be there.
        unsafe {
            std::ptr::write_bytes(self.view.base, 0, above);
            let below = self.view.base.add(above);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), below, bytes.len());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr9_a_frame_read_back_leaves_the_rows_of_the_hosts_title_bar_clear() {
        let section = FrameSection::new(16).unwrap();
        let view = FrameView::map(section.handle()).unwrap();
        assert!(view.write(&[7; 16]));
        assert!(view.write_below(4, &[1, 2, 3, 4]));
        assert_eq!(section.read(9).unwrap(), [0, 0, 0, 0, 1, 2, 3, 4, 7]);
        assert!(!view.write_below(section.bytes() * 1024, &[1]));
        assert!(!view.write_below(usize::MAX, &[1]));
    }
}
