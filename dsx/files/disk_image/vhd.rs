//! A VHD: a fixed one, which is the disk with 512 bytes behind it, or a dynamic one, which has a table of
//! blocks. All its numbers are big-endian.

use std::io;

use super::{take, wrong, Form, Grows, Place, Table, SECTOR};

/// What the last sector of the file begins with, which a dynamic one has as its first too.
const END: &[u8; 8] = b"conectix";
/// What the header of a dynamic one begins with.
const HEAD: &[u8; 8] = b"cxsparse";
const HEAD_LEN: usize = 1024;

const FIXED: u32 = 2;
const DYNAMIC: u32 = 3;
const DIFFERENCING: u32 = 4;

/// What the table has for a block that is not in the file.
const NONE: u32 = u32::MAX;

/// The largest disk there is in this format (2040 GiB), and the largest block that is read.
const MOST: u64 = 2040 << 30;
const MOST_BLOCK: u64 = 256 << 20;

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap_or_default())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap_or_default())
}

/// Whether the sum at `at` of `bytes` is right: that of all other bytes, turned around.
fn holds(bytes: &[u8], at: usize) -> bool {
    let sum = bytes.iter().map(|byte| u32::from(*byte)).sum::<u32>();
    let own = bytes[at..at + 4].iter().map(|byte| u32::from(*byte));
    !(sum - own.sum::<u32>()) == u32_at(bytes, at)
}

fn is_end(sector: &[u8]) -> bool {
    sector.starts_with(END) && holds(sector, 64)
}

/// The disk of the VHD `place` of `len` bytes. `None` when it is none.
pub(super) fn open(place: &dyn Place, len: u64) -> io::Result<Option<(Form, u64, u64)>> {
    if len < 2 * SECTOR || len % SECTOR != 0 {
        return Ok(None);
    }
    let mut last = take(place, len - SECTOR, SECTOR as usize)?;
    if !is_end(&last) {
        // One that ended while it grew has its first sector alone, which a fixed one does not have.
        last = take(place, 0, SECTOR as usize)?;
        if !is_end(&last) {
            return Ok(None);
        }
    }
    let size = u64_at(&last, 48);
    if size == 0 || size % SECTOR != 0 || size > MOST {
        return Err(wrong(format!(
            "the VHD says that its disk has {size} bytes"
        )));
    }
    match u32_at(&last, 60) {
        FIXED if size <= len - SECTOR => Ok(Some((Form::Plain, size, SECTOR))),
        FIXED => Err(wrong("the VHD is cut short")),
        DYNAMIC => {
            grows(place, len, last, size).map(|grows| Some((Form::Grows(grows), size, SECTOR)))
        }
        DIFFERENCING => Err(wrong(
            "the VHD has only what is different from another one, which it needs",
        )),
        kind => Err(wrong(format!("a VHD of the unknown kind {kind}"))),
    }
}

/// What is beside the bytes of a dynamic one.
struct Vhd {
    /// The last sector of the file.
    end: Vec<u8>,
    block_size: u64,
    /// Before the bytes of each block, a bit for each of its sectors.
    marks: u64,
}

fn grows(place: &dyn Place, len: u64, end: Vec<u8>, size: u64) -> io::Result<Grows> {
    let head_at = u64_at(&end, 16);
    let is_within = |at: u64, bytes: u64| {
        at % SECTOR == 0 && at.checked_add(bytes).is_some_and(|end| end <= len)
    };
    if !is_within(head_at, HEAD_LEN as u64) {
        return Err(wrong("the header of the VHD is not in it"));
    }
    let head = take(place, head_at, HEAD_LEN)?;
    if !head.starts_with(HEAD) || !holds(&head, 36) {
        return Err(wrong("the header of the VHD is damaged"));
    }
    let table_at = u64_at(&head, 16);
    let block_size = u64::from(u32_at(&head, 32));
    if !block_size.is_power_of_two() || !(SECTOR * 8..=MOST_BLOCK).contains(&block_size) {
        return Err(wrong(format!("a VHD with blocks of {block_size} bytes")));
    }
    let count = size.div_ceil(block_size);
    let table_len = (count * 4).next_multiple_of(SECTOR);
    if count > u64::from(u32_at(&head, 28)) || !is_within(table_at, table_len) {
        return Err(wrong("the table of the VHD is too short for its disk"));
    }
    let table = take(place, table_at, table_len as usize)?;
    let marks = (block_size / SECTOR).div_ceil(8).next_multiple_of(SECTOR);
    let mut last = (table_at + table_len).max(head_at + HEAD_LEN as u64);
    let mut starts = Vec::new();
    let mut at = Vec::with_capacity(count as usize);
    for block in 0..count as usize {
        let entry = u32_at(&table, block * 4);
        if entry == NONE {
            at.push(0);
            continue;
        }
        let start = u64::from(entry) * SECTOR;
        if start < SECTOR || !is_within(start, marks + block_size) {
            return Err(wrong(format!("block {block} of the VHD is not in it")));
        }
        starts.push(start);
        last = last.max(start + marks + block_size);
        at.push(start + marks);
    }
    starts.sort_unstable();
    let overlap = |pair: &[u64]| pair[0] + marks + block_size > pair[1];
    if starts.windows(2).any(overlap) {
        return Err(wrong("two blocks of the VHD are at one place"));
    }
    // A block that a program wrote before it ended, and no table names, may be behind the last one.
    let behind = match is_end(&take(place, len - SECTOR, SECTOR as usize)?) {
        true => len - SECTOR,
        false => len,
    };
    let kind = Vhd {
        end,
        block_size,
        marks,
    };
    let last = last.max(behind);
    Ok(Grows::new(Box::new(kind), table_at, block_size, at, last))
}

impl Table for Vhd {
    fn entry(&self, at: u64) -> u64 {
        (at - self.marks) / SECTOR
    }

    fn sector_of(&self, block: u64) -> u64 {
        block * 4 / SECTOR
    }

    fn write(&self, sector: &mut [u8], number: u64, block: u64, entry: u64) {
        let at = (block * 4 - number * SECTOR) as usize;
        sector[at..at + 4].copy_from_slice(&(entry as u32).to_be_bytes());
    }

    /// The end of the file goes behind the new block first, and then the block is made where it was.
    fn room(&self, place: &dyn Place, end: &mut u64) -> io::Result<u64> {
        let (start, next) = (*end, *end + self.marks + self.block_size);
        if start / SECTOR >= u64::from(NONE) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        place.set_length(next + SECTOR)?;
        place.write(next, &self.end)?;
        // All of its sectors are there: those that nobody writes are zeros, as what a file grew by is.
        place.write(start, &vec![0xff; self.marks as usize])?;
        *end = next;
        Ok(start + self.marks)
    }

    fn marks(&self, place: &dyn Place, at: u64) -> io::Result<Option<Vec<bool>>> {
        let marks = take(place, at - self.marks, self.marks as usize)?;
        let is_there = |sector: usize| marks[sector / 8] & (0x80 >> (sector % 8)) != 0;
        let all: Vec<bool> = (0..(self.block_size / SECTOR) as usize)
            .map(is_there)
            .collect();
        Ok(all.iter().any(|there| !there).then_some(all))
    }

    fn mark(&self, place: &dyn Place, at: u64) -> io::Result<()> {
        place.write(at - self.marks, &vec![0xff; self.marks as usize])
    }
}
