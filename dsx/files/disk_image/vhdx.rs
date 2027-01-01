//! A VHDX: a file with a table of blocks, whether they are all there from the start (a fixed one) or come
//! as they are written. All its numbers are little-endian.
//!
//! The format has a log for changes of the table. One that its last writer left is applied as the file is
//! opened to be written ([`log`]). None is made here: an entry of the table is in one sector, which a disk
//! writes as a whole, and it is written only once what it names is on the disk.

mod log;

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io;

use super::{take, wrong, Form, Grows, Place, Table, SECTOR};

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;

const FILE: &[u8; 8] = b"vhdxfile";
const HEADERS: [u64; 2] = [64 * KIB, 128 * KIB];
const HEADER_LEN: usize = 4096;
const REGIONS: [u64; 2] = [192 * KIB, 256 * KIB];
const REGIONS_LEN: usize = 64 << 10;
/// The table at the start of the metadata, and the most entries that it or that of the regions has.
const METADATA_TABLE: u64 = 64 * KIB;
const MOST_ENTRIES: usize = 2047;

const TABLE_REGION: [u8; 16] = id(0x2DC27766, 0xF623, 0x4200, 0x9D64_115E_9BFD_4A08);
const METADATA_REGION: [u8; 16] = id(0x8B7CA206, 0x4790, 0x4B9A, 0xB8FE_575F_050F_886E);
const PARAMETERS: [u8; 16] = id(0xCAA16737, 0xFA36, 0x4D43, 0xB3B6_33F0_AA44_E76B);
const DISK_SIZE: [u8; 16] = id(0x2FA54224, 0xCD1B, 0x4876, 0xB211_5DBE_D83B_F4B8);
const SECTOR_SIZE: [u8; 16] = id(0x8141BF1D, 0xA96F, 0x4709, 0xBA47_F233_A8FA_AB5F);
/// Known, and of no use to whoever reads or writes the disk's bytes.
const PHYSICAL_SECTOR_SIZE: [u8; 16] = id(0xCDA348C7, 0x445D, 0x4471, 0x9CC9_E988_5251_C556);
const DISK_ID: [u8; 16] = id(0xBECA12AB, 0xB2E6, 0x4523, 0x93EF_C309_E000_C746);

/// What the table says of a block that is in the file, and of one that is there in part.
const PRESENT: u64 = 6;
const IN_PART: u64 = 7;

/// 64 TiB, the largest disk there is in this format, and the most blocks of one. A damaged file may say any
/// number, and there is a place in memory for each.
const MOST: u64 = 64 << 40;
const MOST_BLOCKS: u64 = 4 << 20;

/// An id as the format has it in a file.
const fn id(first: u32, second: u16, third: u16, rest: u64) -> [u8; 16] {
    let (first, rest) = (first.to_le_bytes(), rest.to_be_bytes());
    let (second, third) = (second.to_le_bytes(), third.to_le_bytes());
    [
        first[0], first[1], first[2], first[3], second[0], second[1], third[0], third[1], rest[0],
        rest[1], rest[2], rest[3], rest[4], rest[5], rest[6], rest[7],
    ]
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap_or_default())
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or_default())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or_default())
}

/// CRC-32C, which every part of the format has at its bytes 4 to 8, which count as zeros for it.
#[derive(Clone, Copy)]
struct Sum(u32);

impl Sum {
    fn of(first: &[u8]) -> Sum {
        Sum(!0).and(&first[..4]).and(&[0; 4]).and(&first[8..])
    }

    fn and(self, bytes: &[u8]) -> Sum {
        Sum(bytes.iter().fold(self.0, |sum, byte| {
            (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
                (sum >> 1) ^ (0x82f6_3b78 & (sum & 1).wrapping_neg())
            })
        }))
    }

    fn value(self) -> u32 {
        !self.0
    }
}

fn holds(bytes: &[u8]) -> bool {
    Sum::of(bytes).value() == u32_at(bytes, 4)
}

fn seal(bytes: &mut [u8]) {
    let sum = Sum::of(bytes).value();
    bytes[4..8].copy_from_slice(&sum.to_le_bytes());
}

/// The header that counts, and which of the two it is.
fn header(place: &dyn Place) -> io::Result<(usize, Vec<u8>)> {
    let mut found: Option<(usize, Vec<u8>)> = None;
    for (which, at) in HEADERS.into_iter().enumerate() {
        let header = take(place, at, HEADER_LEN)?;
        let is_newer = |(_, known): &(usize, Vec<u8>)| u64_at(&header, 8) > u64_at(known, 8);
        let is_one = header.starts_with(b"head") && holds(&header);
        if is_one && found.as_ref().is_none_or(is_newer) {
            found = Some((which, header));
        }
    }
    found.ok_or_else(|| wrong("both headers of the VHDX are damaged"))
}

/// Writes the header with what `change` does to it. Each of the two is written with the other whole on the
/// disk, so there is always one that counts.
fn change_header(place: &dyn Place, change: impl Fn(&mut [u8])) -> io::Result<()> {
    for _ in HEADERS {
        let (which, mut header) = header(place)?;
        change(&mut header);
        let sequence = u64_at(&header, 8).wrapping_add(1);
        header[8..16].copy_from_slice(&sequence.to_le_bytes());
        seal(&mut header);
        place.write(HEADERS[1 - which], &header)?;
        place.sync()?;
    }
    Ok(())
}

/// Which log a header names: zeros when there is none.
const LOG_ID: std::ops::Range<usize> = 48..64;

/// The disk of the VHDX `place` of `len` bytes. `None` when it is none.
pub(super) fn open(
    place: &dyn Place,
    len: u64,
    writable: bool,
) -> io::Result<Option<(Form, u64, u64)>> {
    if len < MIB || !take(place, 0, SECTOR as usize)?.starts_with(FILE) {
        return Ok(None);
    }
    let (_, header) = header(place)?;
    if (u16_at(&header, 64), u16_at(&header, 66)) != (0, 1) {
        return Err(wrong("the VHDX is of a version that is not known"));
    }
    let mut len = len;
    if header[LOG_ID].iter().any(|byte| *byte != 0) {
        if !writable {
            return Err(wrong(
                "whoever wrote the VHDX last did not close it, and it cannot be finished in a file that is \
                 only read",
            ));
        }
        log::apply(place, len, &header)?;
        change_header(place, |header| header[LOG_ID].fill(0))?;
        len = place.length()?;
    }
    layout(place, len).map(Some)
}

/// The item `id` of the metadata, which has `size` bytes at least.
fn item<'a>(metadata: &'a [u8], id: &[u8; 16], size: usize) -> io::Result<&'a [u8]> {
    let entry = entries(metadata).find(|entry| entry.starts_with(id));
    let entry = entry.ok_or_else(|| wrong("the VHDX does not say all of its disk"))?;
    let (at, len) = (u32_at(entry, 16) as usize, u32_at(entry, 20) as usize);
    let end = at
        .checked_add(len)
        .filter(|_| len >= size && at as u64 >= METADATA_TABLE);
    end.and_then(|end| metadata.get(at..end))
        .ok_or_else(|| wrong("what the VHDX says of its disk is damaged"))
}

fn entries(metadata: &[u8]) -> impl Iterator<Item = &[u8]> {
    let count = usize::from(u16_at(metadata, 10)).min(MOST_ENTRIES);
    metadata[32..].chunks_exact(32).take(count)
}

/// Where the table and the metadata are, and how long each is.
fn regions(place: &dyn Place) -> io::Result<[(u64, u64); 2]> {
    let mut table = None;
    for at in REGIONS {
        let found = take(place, at, REGIONS_LEN)?;
        if table.is_none() && found.starts_with(b"regi") && holds(&found) {
            table = Some(found);
        }
    }
    let table = table.ok_or_else(|| wrong("both lists of the VHDX's parts are damaged"))?;
    let count = (u32_at(&table, 8) as usize).min(MOST_ENTRIES);
    let mut found = [None; 2];
    for entry in table[16..].chunks_exact(32).take(count) {
        let known = [TABLE_REGION, METADATA_REGION];
        match known.iter().position(|id| entry.starts_with(id)) {
            Some(which) => found[which] = Some((u64_at(entry, 16), u64::from(u32_at(entry, 24)))),
            // One that nobody may leave out who opens the file.
            None if u32_at(entry, 28) & 1 != 0 => {
                return Err(wrong("the VHDX has a part that is not known here"))
            }
            None => {}
        }
    }
    match found {
        [Some(table), Some(metadata)] => Ok([table, metadata]),
        _ => Err(wrong("the VHDX lacks one of its parts")),
    }
}

fn layout(place: &dyn Place, len: u64) -> io::Result<(Form, u64, u64)> {
    let is_within = |(at, bytes): (u64, u64)| {
        at % MIB == 0 && at >= MIB && at.checked_add(bytes).is_some_and(|end| end <= len)
    };
    let [table, about] = regions(place)?;
    if !is_within(table) || !is_within(about) || !(METADATA_TABLE..=64 * MIB).contains(&about.1) {
        return Err(wrong("a part of the VHDX is not in it"));
    }
    let metadata = take(place, about.0, (about.1 - about.1 % SECTOR) as usize)?;
    if !metadata.starts_with(b"metadata") {
        return Err(wrong("what the VHDX says of its disk is damaged"));
    }
    let known = [
        PARAMETERS,
        DISK_SIZE,
        SECTOR_SIZE,
        PHYSICAL_SECTOR_SIZE,
        DISK_ID,
    ];
    let is_known = |entry: &[u8]| known.iter().any(|id| entry.starts_with(id));
    if entries(&metadata).any(|entry| u32_at(entry, 24) & 4 != 0 && !is_known(entry)) {
        return Err(wrong(
            "the VHDX has something of its disk that is not known here",
        ));
    }
    let parameters = item(&metadata, &PARAMETERS, 8)?;
    if u32_at(parameters, 4) & 2 != 0 {
        return Err(wrong(
            "the VHDX has only what is different from another one, which it needs",
        ));
    }
    let block_size = u64::from(u32_at(parameters, 0));
    let size = u64_at(item(&metadata, &DISK_SIZE, 8)?, 0);
    let sector = u64::from(u32_at(item(&metadata, &SECTOR_SIZE, 4)?, 0));
    let is_plausible = (MIB..=256 * MIB).contains(&block_size)
        && block_size.is_power_of_two()
        && [512, 4096].contains(&sector)
        && size % sector == 0
        && size <= MOST
        && size.div_ceil(block_size) <= MOST_BLOCKS;
    if !is_plausible {
        return Err(wrong(format!(
            "a VHDX of {size} bytes in blocks of {block_size} and sectors of {sector}"
        )));
    }
    // After so many blocks the table has an entry that only a disk with a parent uses.
    let group = (sector << 23) / block_size;
    let count = size.div_ceil(block_size);
    let table_len = (count + count.saturating_sub(1) / group) * 8;
    if table_len > table.1 {
        return Err(wrong("the table of the VHDX is too short for its disk"));
    }
    let bytes = take(place, table.0, table_len.next_multiple_of(SECTOR) as usize)?;
    let mut parts = vec![table, about];
    let header = header(place)?.1;
    parts.push((u64_at(&header, 72), u64::from(u32_at(&header, 68))));
    let mut at = Vec::with_capacity(count as usize);
    for block in 0..count {
        let entry = u64_at(&bytes, (block + block / group) as usize * 8);
        match entry & 7 {
            PRESENT => {}
            IN_PART => return Err(wrong("a block of the VHDX is there only in part")),
            _ => {
                at.push(0);
                continue;
            }
        }
        let start = (entry >> 20) * MIB;
        if !is_within((start, block_size)) {
            return Err(wrong(format!("block {block} of the VHDX is not in it")));
        }
        parts.push((start, block_size));
        at.push(start);
    }
    parts.sort_unstable();
    if parts.windows(2).any(|two| two[0].0 + two[0].1 > two[1].0) {
        return Err(wrong("two parts of the VHDX are at one place"));
    }
    let kind = Vhdx { block_size, group };
    let end = len.next_multiple_of(MIB);
    let grows = Grows::new(Box::new(kind), table.0, block_size, at, end);
    Ok((Form::Grows(grows), size, sector))
}

struct Vhdx {
    block_size: u64,
    /// How many blocks come before each entry that is of none.
    group: u64,
}

impl Vhdx {
    fn byte_of(&self, block: u64) -> u64 {
        (block + block / self.group) * 8
    }
}

impl Table for Vhdx {
    fn entry(&self, at: u64) -> u64 {
        ((at / MIB) << 20) | PRESENT
    }

    fn sector_of(&self, block: u64) -> u64 {
        self.byte_of(block) / SECTOR
    }

    fn write(&self, sector: &mut [u8], number: u64, block: u64, entry: u64) {
        let at = (self.byte_of(block) - number * SECTOR) as usize;
        sector[at..at + 8].copy_from_slice(&entry.to_le_bytes());
    }

    /// The format has whoever changes the file, and the disk in it, give both new names first: another
    /// file that was made of the disk as it was does not fit it any more.
    fn begins(&self, place: &dyn Place) -> io::Result<()> {
        let names = [new_id(), new_id()].concat();
        change_header(place, |header| header[16..48].copy_from_slice(&names))
    }

    fn room(&self, place: &dyn Place, end: &mut u64) -> io::Result<u64> {
        let at = *end;
        place.set_length(at + self.block_size)?;
        *end = at + self.block_size;
        Ok(at)
    }
}

/// An id that no other file has.
fn new_id() -> [u8; 16] {
    let half = || RandomState::new().build_hasher().finish().to_le_bytes();
    let mut id = [0; 16];
    id[..8].copy_from_slice(&half());
    id[8..].copy_from_slice(&half());
    // As a random one says of itself.
    id[7] = id[7] & 0x0f | 0x40;
    id[8] = id[8] & 0x3f | 0x80;
    id
}

#[cfg(test)]
pub(super) mod tests {
    pub(in super::super) fn seal(bytes: &mut [u8]) {
        super::seal(bytes);
    }

    pub(in super::super) const REGIONS: [[u8; 16]; 2] =
        [super::TABLE_REGION, super::METADATA_REGION];
    pub(in super::super) const ITEMS: [[u8; 16]; 3] =
        [super::PARAMETERS, super::DISK_SIZE, super::SECTOR_SIZE];

    /// An entry of the log, which puts these bytes into their places, or zeros where there are none.
    pub(in super::super) fn entry(
        sequence: u64,
        tail: u32,
        id: &[u8; 16],
        end: u64,
        changes: &[(u64, Vec<u8>)],
    ) -> Vec<u8> {
        let mut head = vec![0; 4096];
        head[..4].copy_from_slice(b"loge");
        head[12..16].copy_from_slice(&tail.to_le_bytes());
        head[16..24].copy_from_slice(&sequence.to_le_bytes());
        head[24..28].copy_from_slice(&(changes.len() as u32).to_le_bytes());
        head[32..48].copy_from_slice(id);
        head[48..56].copy_from_slice(&end.to_le_bytes());
        head[56..64].copy_from_slice(&end.to_le_bytes());
        let mut data = Vec::new();
        for (number, (at, bytes)) in changes.iter().enumerate() {
            let descriptor = &mut head[64 + number * 32..][..32];
            descriptor[16..24].copy_from_slice(&at.to_le_bytes());
            descriptor[24..].copy_from_slice(&sequence.to_le_bytes());
            if bytes.is_empty() {
                descriptor[..4].copy_from_slice(b"zero");
                descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
                continue;
            }
            descriptor[..4].copy_from_slice(b"desc");
            descriptor[4..8].copy_from_slice(&bytes[4092..]);
            descriptor[8..16].copy_from_slice(&bytes[..8]);
            let mut sector = bytes.clone();
            sector[..4].copy_from_slice(b"data");
            sector[4..8].copy_from_slice(&((sequence >> 32) as u32).to_le_bytes());
            sector[4092..].copy_from_slice(&(sequence as u32).to_le_bytes());
            data.extend(sector);
        }
        head.extend(data);
        let len = head.len() as u32;
        head[8..12].copy_from_slice(&len.to_le_bytes());
        seal(&mut head);
        head
    }

    #[test]
    fn l_fr16_the_sum_of_the_format_is_crc_32c() {
        let sum = super::Sum(!0).and(b"123456789");
        assert_eq!(sum.value(), 0xe306_9283);
    }
}
