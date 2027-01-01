//! The empty file system in which a distribution's files have their names, as it is written on a new disk.
//!
//! It is the same for every distribution, so DSL brings it: not every one has a program that makes one, and
//! those that do make it by their own rules. `names.ext4` has what e2fsprogs' `mke2fs` writes
//! (`make-names.py`), as the few places that are not zeros. Each disk gets an identity of its own and a seed
//! of its own for the hashes of names, which nobody else is to know.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Each place: its first byte (u32) and its length (u16), little-endian, and then its bytes.
const PLACES: &[u8] = include_bytes!("names.ext4");

/// The disk that it is for. The kernel makes it larger once it is full.
pub const SIZE: u64 = 256 << 20;
const BLOCK: u64 = 4096;
/// So much at the start says what a disk holds, and is written last.
const START: usize = 64 << 10;

/// Where the superblock is, and in it the identity, the seed and its own sum, which is of all before it.
const SUPERBLOCK: usize = 1024;
const IDENTITY: usize = SUPERBLOCK + 0x68;
const SEED: usize = SUPERBLOCK + 0xec;
const SUM: usize = SUPERBLOCK + 0x3fc;

/// Writes it on `disk`. Until all of it is there, the disk is not taken for one that has it: a start that
/// is cut off here is as if it had not begun.
pub fn write(disk: &mut File) -> io::Result<()> {
    let mut own = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut own)?;
    let size = disk.seek(SeekFrom::End(0))?;
    if size < SIZE {
        return Err(io::Error::other(format!(
            "the disk of the names has {size} bytes, and needs {SIZE}"
        )));
    }
    let mut start = vec![0; START];
    // A disk that is used anew has other bytes there.
    disk.seek(SeekFrom::Start(0))?;
    disk.write_all(&start)?;
    disk.sync_all()?;
    for (at, block) in blocks()? {
        let place = at as usize;
        if place < START {
            start[place..][..block.len()].copy_from_slice(&block);
            continue;
        }
        disk.seek(SeekFrom::Start(at))?;
        disk.write_all(&block)?;
    }
    disk.sync_all()?;
    own_identity(&mut start, &own);
    disk.seek(SeekFrom::Start(0))?;
    disk.write_all(&start)?;
    disk.sync_all()
}

/// The blocks that are not all zeros, by their first byte. Each is whole: on a disk that is used anew what
/// was there goes.
fn blocks() -> io::Result<BTreeMap<u64, Vec<u8>>> {
    let broken = || io::Error::other("this program has a broken file system for the names");
    let mut blocks: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let mut left = PLACES;
    while !left.is_empty() {
        let (head, rest) = left.split_at_checked(6).ok_or_else(broken)?;
        let at = u64::from(u32::from_le_bytes([head[0], head[1], head[2], head[3]]));
        let length = usize::from(u16::from_le_bytes([head[4], head[5]]));
        let (own, rest) = rest.split_at_checked(length).ok_or_else(broken)?;
        left = rest;
        let block = blocks
            .entry(at / BLOCK * BLOCK)
            .or_insert_with(|| vec![0; BLOCK as usize]);
        let place = (at % BLOCK) as usize;
        let place = block.get_mut(place..place + length).ok_or_else(broken)?;
        place.copy_from_slice(own);
    }
    Ok(blocks)
}

/// Gives the file system that begins with `start` the identity and the seed in `own`, any 32 bytes.
fn own_identity(start: &mut [u8], own: &[u8; 32]) {
    for (place, own) in [(IDENTITY, &own[..16]), (SEED, &own[16..])] {
        let place = &mut start[place..place + 16];
        place.copy_from_slice(own);
        // A random UUID says that it is one.
        place[6] = place[6] & 0x0f | 0x40;
        place[8] = place[8] & 0x3f | 0x80;
    }
    let sum = crc32c(&start[SUPERBLOCK..SUM]);
    start[SUM..SUM + 4].copy_from_slice(&sum.to_le_bytes());
}

/// CRC-32C as ext4 has it: begun with ones, and not turned around at the end.
fn crc32c(bytes: &[u8]) -> u32 {
    bytes.iter().fold(u32::MAX, |sum, byte| {
        (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
            sum >> 1 ^ if sum & 1 != 0 { 0x82f6_3b78 } else { 0 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn l_fr26_the_names_have_a_whole_ext4_that_no_program_of_a_distribution_makes() {
        assert_eq!(crc32c(b"123456789"), !0xe306_9283);
        let blocks = blocks().unwrap();
        let superblock = &blocks[&0][SUPERBLOCK..];
        assert_eq!(superblock[0x38..0x3a], [0x53, 0xef]);
        // As many inodes as blocks, which are all of the disk.
        assert_eq!(word(superblock, 0), word(superblock, 4));
        assert_eq!(u64::from(word(superblock, 4)) * BLOCK, SIZE);
        // mke2fs's own sum is the one that is made here.
        assert_eq!(word(&blocks[&0], SUM), crc32c(&blocks[&0][SUPERBLOCK..SUM]));
        assert!(blocks.keys().all(|at| *at < SIZE));
    }

    #[test]
    fn l_fr26_each_disk_of_names_has_an_identity_and_a_seed_of_its_own() {
        let first = blocks().unwrap()[&0].clone();
        let made = |own: u8| {
            let mut start = first.clone();
            own_identity(&mut start, &[own; 32]);
            assert_eq!(word(&start, SUM), crc32c(&start[SUPERBLOCK..SUM]));
            start
        };
        let (one, other) = (made(0xaa), made(0x55));
        assert_ne!(one[IDENTITY..][..16], other[IDENTITY..][..16]);
        assert_ne!(one[SEED..][..16], other[SEED..][..16]);
        // The sums of all else are made with this number, which stays.
        let sums = SUPERBLOCK + 0x270;
        assert_eq!(one[sums..][..4], first[sums..][..4]);
        assert_ne!(word(&first, sums), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn l_fr26_a_disk_that_is_used_anew_has_nothing_of_before_where_the_names_are() {
        use std::os::unix::fs::FileExt;

        let path = std::env::temp_dir().join(format!("dsl-names-{}", std::process::id()));
        let mut options = File::options();
        let options = options.read(true).write(true).create(true).truncate(true);
        let mut disk = options.open(&path).unwrap();
        assert!(write(&mut disk).is_err(), "it is too small");
        disk.set_len(SIZE).unwrap();
        disk.write_all_at(&[7; START], 0).unwrap();
        write(&mut disk).unwrap();
        for (at, block) in blocks().unwrap() {
            let mut there = vec![0; block.len()];
            disk.read_exact_at(&mut there, at).unwrap();
            if at == 0 {
                assert_eq!(there[..SUPERBLOCK], block[..SUPERBLOCK]);
                assert_eq!(there[SUPERBLOCK + 0x38..][..2], [0x53, 0xef]);
            } else {
                assert_eq!(there, block, "{at}");
            }
        }
        std::fs::remove_file(path).unwrap();
    }
}
