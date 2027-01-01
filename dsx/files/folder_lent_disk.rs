//! Somebody else's disk, which a program beside the container has open and lends the kernel's process: the
//! file of an image, or a device ([`super::Offered::lend_disk`]).
//!
//! Only the open file goes to that process. It can open neither the file nor the device, and has no other
//! right to it than to read, and to write when the disk is to be written.

use std::fs::File;
use std::io::{self, ErrorKind};

use super::host::{self, Holes};
use super::{errno, number_of, About, Errno, Opened, FILE};
use crate::disk_image::{DiskImage, Place, SECTOR};

/// Where it is in the folder that it is lent by.
const PATH: &str = "/disk";

/// A disk that this program has open.
#[derive(Debug)]
pub struct LentDisk {
    file: File,
    about: About,
    /// The sectors of a device, or 0.
    sector: u64,
    written: bool,
}

impl LentDisk {
    /// The disk in the open file `file`. One that is written has what its last writer left undone finished
    /// here, so that whoever asked for the disk hears it when it cannot be used.
    pub fn file(file: File, written: bool) -> io::Result<LentDisk> {
        let about = host::about(&file)?;
        if about.kind != FILE {
            return Err(ErrorKind::IsADirectory.into());
        }
        let lent = LentDisk {
            file,
            about,
            sector: 0,
            written,
        };
        DiskImage::of_file(Box::new(lent.place()?), written)?;
        Ok(LentDisk {
            about: host::about(&lent.file)?,
            ..lent
        })
    }

    /// The device `file`, a disk of `size` bytes in sectors of `sector`.
    pub fn device(file: File, size: u64, sector: u64, written: bool) -> io::Result<LentDisk> {
        let about = About {
            size,
            kind: FILE,
            links: 1,
            read_only: (!written).into(),
            ..About::default()
        };
        let lent = LentDisk {
            file,
            about,
            sector,
            written,
        };
        DiskImage::of_device(Box::new(lent.place()?), sector, written)?;
        Ok(lent)
    }

    /// Whether the guest may write it.
    pub fn is_written(&self) -> bool {
        self.written
    }

    fn place(&self) -> io::Result<HostPlace> {
        Ok(HostPlace::new(
            self.file.try_clone()?,
            self.sector,
            self.about.size,
        ))
    }

    pub(super) fn open(&self, path: &str) -> Result<Opened, Errno> {
        if path != PATH {
            return Err(errno::ENOENT);
        }
        Ok(Opened {
            file: Some(self.file.try_clone().map_err(number_of)?),
            drive: 0,
            about: self.about,
            sector: self.sector,
        })
    }
}

/// The disk in what was opened, which is the disk's alone from here on.
pub(super) fn disk(opened: &mut Opened, writable: bool) -> Result<DiskImage, Errno> {
    let file = opened.file.take().ok_or(errno::EINVAL)?;
    let sector = opened.sector;
    let place = Box::new(HostPlace::new(file, sector, opened.about.size));
    let disk = match sector {
        0 => DiskImage::of_file(place, writable),
        sector => DiskImage::of_device(place, sector, writable),
    };
    disk.map_err(|why| {
        eprintln!("a disk is not opened: {why}");
        number_of(why)
    })
}

/// The open file, for a disk's bytes. It may be open past the host's cache, which takes whole sectors alone,
/// from memory that begins at one.
struct HostPlace {
    file: File,
    holes: Holes,
    /// The sectors of a device, or 0, and how many bytes it has.
    device: u64,
    size: u64,
}

#[derive(Clone, Copy)]
#[repr(align(4096))]
struct Page(#[expect(dead_code, reason = "read as plain bytes")] [u8; 4096]);

/// The most bytes that go through memory of this program's own at once, in pages.
const AT_ONCE: usize = 16;

impl HostPlace {
    fn new(file: File, device: u64, size: u64) -> HostPlace {
        HostPlace {
            file,
            holes: Holes::of(false, false),
            device,
            size,
        }
    }

    fn takes(&self, memory: *const u8) -> bool {
        memory as u64 % self.device.max(SECTOR) == 0
    }

    /// Has `run` do for each part of `len` bytes what it does with memory that begins at a page.
    fn in_parts(
        len: usize,
        mut run: impl FnMut(std::ops::Range<usize>, &mut [u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut pages = vec![Page([0; 4096]); len.div_ceil(4096).min(AT_ONCE)];
        let room = size_of_val(&pages[..]);
        // SAFETY: the pages are plain bytes, one after the other, and are used by nobody else here.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(pages.as_mut_ptr().cast::<u8>(), room) };
        let mut at = 0;
        while at < len {
            let some = (len - at).min(room);
            run(at..at + some, &mut bytes[..some])?;
            at += some;
        }
        Ok(())
    }

    fn read_all(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < into.len() {
            match host::read_at(&self.file, at + done as u64, &mut into[done..]) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(read) => done += read,
                Err(why) if why.kind() == ErrorKind::Interrupted => {}
                Err(why) => return Err(why),
            }
        }
        Ok(())
    }

    fn write_all(&self, at: u64, bytes: &[u8]) -> io::Result<()> {
        let mut done = 0;
        while done < bytes.len() {
            match host::write_at(&self.file, &self.holes, at + done as u64, &bytes[done..]) {
                Ok(0) => return Err(ErrorKind::StorageFull.into()),
                Ok(written) => done += written,
                Err(why) if why.kind() == ErrorKind::Interrupted => {}
                Err(why) => return Err(why),
            }
        }
        Ok(())
    }
}

impl Place for HostPlace {
    fn length(&self) -> io::Result<u64> {
        match self.device {
            0 => Ok(self.file.metadata()?.len()),
            _ => Ok(self.size),
        }
    }

    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        if self.takes(into.as_ptr()) {
            return self.read_all(at, into);
        }
        Self::in_parts(into.len(), |part, memory| {
            self.read_all(at + part.start as u64, memory)?;
            into[part].copy_from_slice(memory);
            Ok(())
        })
    }

    fn write(&self, at: u64, bytes: &[u8]) -> io::Result<()> {
        if self.takes(bytes.as_ptr()) {
            return self.write_all(at, bytes);
        }
        Self::in_parts(bytes.len(), |part, memory| {
            memory.copy_from_slice(&bytes[part.clone()]);
            self.write_all(at + part.start as u64, memory)
        })
    }

    fn set_length(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }

    fn sync(&self) -> io::Result<()> {
        match self.device {
            0 => host::sync(&self.file),
            _ => host::sync_device(&self.file),
        }
    }
}
