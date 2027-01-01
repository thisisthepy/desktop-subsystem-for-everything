//! The disk that a file or a device of the host holds, for a guest that is given a disk of somebody
//! else's: a raw image, a VHD or a VHDX.
//!
//! A [`DiskImage`] reads and writes the disk's own bytes, whatever the file keeps beside them and wherever
//! it keeps each. Nothing of the host attaches the file: the formats are read and written here, after what
//! Microsoft published of them (the Virtual Hard Disk Image Format Specification, and MS-VHDX).
//!
//! What the file says of itself is not trusted: a file that is cut short or lies about its sizes is an
//! error, and nothing is read or written outside of the file's own parts.
//!
//! A file that grows as it is written ([`Grows`]) has a table that says where each block of the disk is. A
//! new block counts for the disk's next user only once the table names it, and the table is written only
//! after the blocks are on the host's disk. So a guest or a computer that ends in between leaves a whole
//! file: what the guest had not flushed yet may be lost, as on any disk, and nothing else is.

mod vhd;
mod vhdx;

use std::collections::BTreeMap;
use std::io::{self, Error, ErrorKind};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The smallest piece that a disk is read and written in.
pub const SECTOR: u64 = 512;

/// The file or the device that the disk is in. Whatever is asked for begins and ends at a multiple of
/// [`SECTOR`], or of the device's own when that is larger.
pub trait Place: Send + Sync {
    /// How many bytes it has.
    fn length(&self) -> io::Result<u64>;
    /// Fills `into` with what is at `at`. An error when there is less.
    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()>;
    /// Writes all of `bytes` at `at`.
    fn write(&self, at: u64, bytes: &[u8]) -> io::Result<()>;
    /// Makes a file `len` bytes long. What it grew by is zeros.
    fn set_length(&self, len: u64) -> io::Result<()>;
    /// Returns once all that was written is on the host's disk.
    fn sync(&self) -> io::Result<()>;
}

fn wrong(why: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, why.into())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `len` bytes of the file at `at`.
fn take(place: &dyn Place, at: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    place.read(at, &mut bytes)?;
    Ok(bytes)
}

/// How the bytes of the disk are in the file.
enum Form {
    /// As they are, from the file's first byte on.
    Plain,
    Grows(Grows),
}

/// The disk in a file or a device.
pub struct DiskImage {
    place: Box<dyn Place>,
    form: Form,
    size: u64,
    sector: u64,
    writable: bool,
}

impl DiskImage {
    /// The disk in the file `place`. One that may be written has what its last writer left undone finished
    /// first, and one that is only read is not changed at all.
    pub fn of_file(place: Box<dyn Place>, writable: bool) -> io::Result<DiskImage> {
        let len = place.length()?;
        let found = match vhdx::open(&*place, len, writable)? {
            Some(found) => Some(found),
            None => vhd::open(&*place, len)?,
        };
        let (form, size, sector) = found.unwrap_or((Form::Plain, len - len % SECTOR, SECTOR));
        if size == 0 {
            return Err(wrong("there is no disk in the file: it is empty"));
        }
        Ok(DiskImage {
            place,
            form,
            size,
            sector,
            writable,
        })
    }

    /// The disk that the device `place` is, whose sectors have `sector` bytes.
    pub fn of_device(place: Box<dyn Place>, sector: u64, writable: bool) -> io::Result<DiskImage> {
        if !(SECTOR..=4096).contains(&sector) || !sector.is_power_of_two() {
            return Err(wrong(format!("a disk with sectors of {sector} bytes")));
        }
        let len = place.length()?;
        Ok(DiskImage {
            size: len - len % sector,
            place,
            form: Form::Plain,
            sector,
            writable,
        })
    }

    /// How many bytes the disk has.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The smallest piece that the disk is read and written in.
    pub fn sector(&self) -> u64 {
        self.sector
    }

    fn check(&self, at: u64, len: usize) -> io::Result<()> {
        let end = at.checked_add(len as u64);
        let is_whole = at % self.sector == 0 && len as u64 % self.sector == 0;
        match is_whole && end.is_some_and(|end| end <= self.size) {
            true => Ok(()),
            false => Err(ErrorKind::InvalidInput.into()),
        }
    }

    /// Fills `into`, whole sectors, with what the disk has at `at`.
    pub fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        self.check(at, into.len())?;
        match &self.form {
            Form::Plain => self.place.read(at, into),
            Form::Grows(grows) => grows.read(&*self.place, at, into),
        }
    }

    /// Writes `bytes`, whole sectors, to the disk at `at`.
    pub fn write(&self, at: u64, bytes: &[u8]) -> io::Result<()> {
        self.check(at, bytes.len())?;
        if !self.writable {
            return Err(ErrorKind::ReadOnlyFilesystem.into());
        }
        match &self.form {
            Form::Plain => self.place.write(at, bytes),
            Form::Grows(grows) => grows.write(&*self.place, at, bytes),
        }
    }

    /// Returns once all that was written before is on the host's disk, and found there by who opens the
    /// file next.
    pub fn sync(&self) -> io::Result<()> {
        match &self.form {
            _ if !self.writable => Ok(()),
            Form::Plain => self.place.sync(),
            Form::Grows(grows) => grows.sync(&*self.place),
        }
    }
}

impl Drop for DiskImage {
    /// Who used the disk may have gone without a last flush: its blocks are found all the same.
    fn drop(&mut self) {
        if let Form::Grows(grows) = &self.form {
            if self.writable && !lock(&grows.table).unsaid.is_empty() {
                let _ = grows.sync(&*self.place);
            }
        }
    }
}

/// What tells one format that grows from the other.
trait Table: Send + Sync {
    /// What the table has for a block that is at byte `at` of the file.
    fn entry(&self, at: u64) -> u64;
    /// Puts the entry of block `block` into `sector`, which is the `number`th of the table.
    fn write(&self, sector: &mut [u8], number: u64, block: u64, entry: u64);
    /// Which sector of the table the entry of `block` is in.
    fn sector_of(&self, block: u64) -> u64;
    /// Before the first change of the file.
    fn begins(&self, _place: &dyn Place) -> io::Result<()> {
        Ok(())
    }
    /// The file is to have room for one more block. Gives where, once the file is that long: the block
    /// reads as zeros, and nothing else is there.
    fn room(&self, place: &dyn Place, end: &mut u64) -> io::Result<u64>;
    /// Which sectors of the block at byte `at` of the file are there, when some are not: those are zeros,
    /// whatever the file has in their place.
    fn marks(&self, _place: &dyn Place, _at: u64) -> io::Result<Option<Vec<bool>>> {
        Ok(None)
    }
    /// All sectors of the block at byte `at` are there from now on.
    fn mark(&self, _place: &dyn Place, _at: u64) -> io::Result<()> {
        Ok(())
    }
}

/// Where the blocks are.
struct Blocks {
    /// The byte of the file at which each block of the disk begins, or 0 for one that is zeros.
    at: Vec<u64>,
    /// Those that are known to be there whole.
    whole: Vec<bool>,
    /// The sectors of the table that are not in the file as they are to be, by their number.
    unsaid: BTreeMap<u64, Vec<u8>>,
    /// Where the next block goes.
    end: u64,
    /// Whether the file was changed since it was opened.
    changed: bool,
}

/// A file with a table of blocks, which has only those that were written.
struct Grows {
    kind: Box<dyn Table>,
    /// Where in the file the table begins.
    table_at: u64,
    block_size: u64,
    table: Mutex<Blocks>,
    /// One flush at a time writes the table.
    saying: Mutex<()>,
}

impl Grows {
    fn new(kind: Box<dyn Table>, table_at: u64, block_size: u64, at: Vec<u64>, end: u64) -> Grows {
        Grows {
            kind,
            table_at,
            block_size,
            table: Mutex::new(Blocks {
                whole: vec![false; at.len()],
                at,
                unsaid: BTreeMap::new(),
                end,
                changed: false,
            }),
            saying: Mutex::default(),
        }
    }

    /// Each block that `len` bytes at `at` are in: its number, where they begin in it, and how many.
    fn parts(&self, at: u64, len: usize) -> impl Iterator<Item = (u64, u64, usize)> {
        let (size, end, mut at) = (self.block_size, at + len as u64, at);
        std::iter::from_fn(move || {
            let (block, within) = (at / size, at % size);
            let part = (size - within).min(end - at);
            at += part;
            (part != 0).then_some((block, within, part as usize))
        })
    }

    fn read(&self, place: &dyn Place, at: u64, into: &mut [u8]) -> io::Result<()> {
        let mut rest = into;
        for (block, within, len) in self.parts(at, rest.len()) {
            let (part, after) = rest.split_at_mut(len);
            rest = after;
            // A block stays where it is, so nobody has to be kept from changing the table meanwhile.
            let (at, is_whole) = {
                let table = lock(&self.table);
                (table.at[block as usize], table.whole[block as usize])
            };
            if at == 0 {
                part.fill(0);
                continue;
            }
            let marks = match is_whole {
                true => None,
                false => self.kind.marks(place, at)?,
            };
            place.read(at + within, part)?;
            let Some(marks) = marks else {
                lock(&self.table).whole[block as usize] = true;
                continue;
            };
            let first = (within / SECTOR) as usize;
            let sectors = part.chunks_mut(SECTOR as usize).zip(&marks[first..]);
            for (sector, _) in sectors.filter(|(_, is_there)| !**is_there) {
                sector.fill(0);
            }
        }
        Ok(())
    }

    fn write(&self, place: &dyn Place, at: u64, bytes: &[u8]) -> io::Result<()> {
        let mut rest = bytes;
        for (block, within, len) in self.parts(at, rest.len()) {
            let (part, after) = rest.split_at(len);
            rest = after;
            place.write(self.to_write(place, block)? + within, part)?;
        }
        Ok(())
    }

    /// Where `block` is in the file, which has all of it from now on.
    fn to_write(&self, place: &dyn Place, block: u64) -> io::Result<u64> {
        let mut table = lock(&self.table);
        if !table.changed {
            self.kind.begins(place)?;
            table.changed = true;
        }
        let index = block as usize;
        let known = table.at[index];
        if known != 0 {
            if !table.whole[index] {
                self.complete(place, known)?;
                table.whole[index] = true;
            }
            return Ok(known);
        }
        let number = self.kind.sector_of(block);
        let mut sector = match table.unsaid.get(&number) {
            Some(sector) => sector.clone(),
            None => take(place, self.table_at + number * SECTOR, SECTOR as usize)?,
        };
        let at = self.kind.room(place, &mut table.end)?;
        self.kind
            .write(&mut sector, number, block, self.kind.entry(at));
        table.unsaid.insert(number, sector);
        table.at[index] = at;
        table.whole[index] = true;
        Ok(at)
    }

    /// Writes zeros where the block at byte `at` has no sector yet, and says that it has them all once
    /// those are on the disk.
    fn complete(&self, place: &dyn Place, at: u64) -> io::Result<()> {
        let Some(marks) = self.kind.marks(place, at)? else {
            return Ok(());
        };
        let zeros = [0; SECTOR as usize];
        for (sector, _) in marks.iter().enumerate().filter(|(_, is_there)| !**is_there) {
            place.write(at + sector as u64 * SECTOR, &zeros)?;
        }
        place.sync()?;
        self.kind.mark(place, at)
    }

    fn sync(&self, place: &dyn Place) -> io::Result<()> {
        let _alone = lock(&self.saying);
        // As they are before the flush: a block that comes after this is not on the disk with it.
        let unsaid = lock(&self.table).unsaid.clone();
        place.sync()?;
        if unsaid.is_empty() {
            return Ok(());
        }
        for (number, sector) in &unsaid {
            place.write(self.table_at + number * SECTOR, sector)?;
        }
        place.sync()?;
        let mut table = lock(&self.table);
        table
            .unsaid
            .retain(|number, now| unsaid.get(number) != Some(now));
        Ok(())
    }
}

#[cfg(test)]
#[path = "disk_image/tests.rs"]
mod tests;
