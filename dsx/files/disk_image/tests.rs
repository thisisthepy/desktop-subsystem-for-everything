use std::sync::Arc;

use super::*;

const MIB: usize = 1 << 20;

/// What is done to a file, in its order.
#[derive(Clone)]
enum Done {
    Write(u64, Vec<u8>),
    Length(u64),
    Sync,
}

/// A file in memory, with all that was done to it.
#[derive(Clone, Default)]
struct Memory(Arc<Mutex<(Vec<u8>, Vec<Done>)>>);

fn act(file: &mut Vec<u8>, done: &Done) {
    match done {
        Done::Write(at, bytes) => {
            let end = *at as usize + bytes.len();
            file.resize(file.len().max(end), 0);
            file[*at as usize..end].copy_from_slice(bytes);
        }
        Done::Length(len) => file.resize(*len as usize, 0),
        Done::Sync => {}
    }
}

impl Memory {
    fn of(file: Vec<u8>) -> Memory {
        Memory(Arc::new(Mutex::new((file, Vec::new()))))
    }

    fn act(&self, done: Done) {
        let mut own = lock(&self.0);
        act(&mut own.0, &done);
        own.1.push(done);
    }

    fn file(&self) -> Vec<u8> {
        lock(&self.0).0.clone()
    }
}

impl Place for Memory {
    fn length(&self) -> io::Result<u64> {
        Ok(lock(&self.0).0.len() as u64)
    }

    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        assert_eq!((at % SECTOR, into.len() as u64 % SECTOR), (0, 0));
        let own = lock(&self.0);
        let there = own.0.get(at as usize..at as usize + into.len());
        into.copy_from_slice(there.ok_or(ErrorKind::UnexpectedEof)?);
        Ok(())
    }

    fn write(&self, at: u64, bytes: &[u8]) -> io::Result<()> {
        assert_eq!((at % SECTOR, bytes.len() as u64 % SECTOR), (0, 0));
        self.act(Done::Write(at, bytes.to_vec()));
        Ok(())
    }

    fn set_length(&self, len: u64) -> io::Result<()> {
        self.act(Done::Length(len));
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        self.act(Done::Sync);
        Ok(())
    }
}

fn put(file: &mut [u8], at: usize, bytes: &[u8]) {
    file[at..at + bytes.len()].copy_from_slice(bytes);
}

/// The last sector of a VHD of the kind `kind`.
fn vhd_end(size: u64, kind: u32, head_at: u64) -> Vec<u8> {
    let mut end = vec![0; 512];
    put(&mut end, 0, b"conectix");
    put(&mut end, 12, &0x1_0000u32.to_be_bytes());
    put(&mut end, 16, &head_at.to_be_bytes());
    put(&mut end, 40, &size.to_be_bytes());
    put(&mut end, 48, &size.to_be_bytes());
    put(&mut end, 60, &kind.to_be_bytes());
    vhd_seal(&mut end, 64);
    end
}

fn vhd_seal(bytes: &mut [u8], at: usize) {
    bytes[at..at + 4].fill(0);
    let sum = !bytes.iter().map(|byte| u32::from(*byte)).sum::<u32>();
    put(bytes, at, &sum.to_be_bytes());
}

const VHD_BLOCK: usize = 64 << 10;

/// An empty dynamic VHD.
fn vhd(size: u64) -> Vec<u8> {
    let end = vhd_end(size, 3, 512);
    let mut head = vec![0; 1024];
    put(&mut head, 0, b"cxsparse");
    put(&mut head, 8, &[0xff; 8]);
    put(&mut head, 16, &1536u64.to_be_bytes());
    put(&mut head, 24, &0x1_0000u32.to_be_bytes());
    let blocks = size.div_ceil(VHD_BLOCK as u64);
    put(&mut head, 28, &(blocks as u32).to_be_bytes());
    put(&mut head, 32, &(VHD_BLOCK as u32).to_be_bytes());
    vhd_seal(&mut head, 36);
    let table = vec![0xff; (blocks as usize * 4).next_multiple_of(512)];
    [end.clone(), head, table, end].concat()
}

/// An empty dynamic VHDX with blocks of 1 MiB: its log is at 1 MiB, its table at 2 and its metadata at 3.
fn vhdx(size: u64, sector: u32) -> Vec<u8> {
    let mut file = vec![0; 4 * MIB];
    put(&mut file, 0, b"vhdxfile");
    for (which, at) in [64 << 10, 128 << 10].into_iter().enumerate() {
        let header = &mut file[at..at + 4096];
        put(header, 0, b"head");
        put(header, 8, &(which as u64 + 1).to_le_bytes());
        put(header, 66, &1u16.to_le_bytes());
        put(header, 68, &(MIB as u32).to_le_bytes());
        put(header, 72, &(MIB as u64).to_le_bytes());
        vhdx::tests::seal(header);
    }
    for at in [192 << 10, 256 << 10] {
        let list = &mut file[at..at + (64 << 10)];
        put(list, 0, b"regi");
        put(list, 8, &2u32.to_le_bytes());
        for (which, id) in vhdx::tests::REGIONS.into_iter().enumerate() {
            put(list, 16 + which * 32, &id);
            put(
                list,
                32 + which * 32,
                &((2 + which as u64) * MIB as u64).to_le_bytes(),
            );
            put(list, 40 + which * 32, &(MIB as u32).to_le_bytes());
        }
        vhdx::tests::seal(list);
    }
    let about = &mut file[3 * MIB..];
    put(about, 0, b"metadata");
    put(about, 10, &3u16.to_le_bytes());
    let values: [Vec<u8>; 3] = [
        (MIB as u64).to_le_bytes().to_vec(),
        size.to_le_bytes().to_vec(),
        sector.to_le_bytes().to_vec(),
    ];
    for (which, (id, value)) in vhdx::tests::ITEMS.into_iter().zip(values).enumerate() {
        let at = (64 << 10) + which * 16;
        put(about, 32 + which * 32, &id);
        put(about, 48 + which * 32, &(at as u32).to_le_bytes());
        put(about, 52 + which * 32, &(value.len() as u32).to_le_bytes());
        put(about, 56 + which * 32, &4u32.to_le_bytes());
        put(about, at, &value);
    }
    file
}

fn open(file: Vec<u8>, writable: bool) -> io::Result<(DiskImage, Memory)> {
    let memory = Memory::of(file);
    let disk = DiskImage::of_file(Box::new(memory.clone()), writable)?;
    Ok((disk, memory))
}

fn read(disk: &DiskImage, at: u64, len: usize) -> Vec<u8> {
    let mut bytes = vec![0xaa; len];
    disk.read(at, &mut bytes).unwrap();
    bytes
}

/// Some bytes that are nowhere else.
fn some(number: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|at| (at / 512) as u8 ^ (number << 1) | 1)
        .collect()
}

/// The images that grow, with the size of their disk.
fn growing() -> [(&'static str, Vec<u8>, u64); 3] {
    [
        ("vhd", vhd(1 << 20), 1 << 20),
        ("vhdx", vhdx(8 << 20, 512), 8 << 20),
        ("vhdx of 4096", vhdx(8 << 20, 4096), 8 << 20),
    ]
}

#[test]
fn l_fr16_what_is_written_to_an_image_is_there_when_it_is_opened_again() {
    let raw = ("raw", vec![0; 1 << 20], 1u64 << 20);
    let fixed = [vec![0; 1 << 20], vhd_end(1 << 20, 2, u64::MAX)].concat();
    let fixed = ("fixed vhd", fixed, 1u64 << 20);
    for (what, file, size) in growing().into_iter().chain([raw, fixed]) {
        let (disk, memory) = open(file, true).unwrap();
        assert_eq!(disk.size(), size, "{what}");
        assert_eq!(read(&disk, 0, 8192), vec![0; 8192], "{what}");
        // In one block, over the edge of two, and at the disk's end.
        let block = if size == 1 << 20 { VHD_BLOCK } else { MIB } as u64;
        let writes = [
            (4096, some(1, 4096)),
            (3 * block - 4096, some(2, 12288)),
            (size - 4096, some(3, 4096)),
            (3 * block, some(4, 4096)),
        ];
        for (at, bytes) in &writes {
            disk.write(*at, bytes).unwrap();
            assert_eq!(read(&disk, *at, bytes.len()), *bytes, "{what} at {at}");
        }
        disk.sync().unwrap();
        for writable in [false, true] {
            let (again, _) = open(memory.file(), writable).unwrap();
            assert_eq!(read(&again, 4096, 4096), some(1, 4096), "{what}");
            assert_eq!(read(&again, 3 * block, 4096), some(4, 4096), "{what}");
            assert_eq!(read(&again, size - 4096, 4096), some(3, 4096), "{what}");
            // The rest of a block that came is zeros.
            assert_eq!(read(&again, 8192, 4096), vec![0; 4096], "{what}");
        }
    }
}

#[test]
fn l_fr16_an_image_is_whole_wherever_its_writer_ends() {
    for (what, file, _) in growing() {
        let (disk, memory) = open(file.clone(), true).unwrap();
        let block = if what == "vhd" { VHD_BLOCK } else { MIB } as u64;
        disk.write(0, &some(1, 4096)).unwrap();
        disk.sync().unwrap();
        disk.write(block, &some(2, 4096)).unwrap();
        disk.write(4 * block, &some(3, 4096)).unwrap();
        disk.sync().unwrap();
        let done = lock(&memory.0).1.clone();
        let syncs: Vec<usize> = (done.iter().enumerate())
            .filter(|(_, done)| matches!(done, Done::Sync))
            .map(|(at, _)| at)
            .collect();
        // What comes after a flush may be on the disk without what came before it, but not without the
        // flush. So each write is lost alone, and each end is tried.
        for end in 0..=done.len() {
            let synced = syncs
                .iter()
                .rev()
                .find(|at| **at < end)
                .map_or(0, |at| at + 1);
            for lost in std::iter::once(None).chain((synced..end).map(Some)) {
                let mut left = file.clone();
                for (at, one) in done[..end].iter().enumerate() {
                    if Some(at) != lost {
                        act(&mut left, one);
                    }
                }
                left.resize(left.len().next_multiple_of(512), 0);
                let (again, _) = open(left, true)
                    .unwrap_or_else(|why| panic!("{what} at {end} without {lost:?}: {why}"));
                for (at, number) in [(0, 1), (block, 2), (4 * block, 3)] {
                    let bytes = read(&again, at, 4096);
                    let is_so = bytes == some(number, 4096) || bytes == vec![0; 4096];
                    assert!(is_so, "{what} at {end} without {lost:?}: byte {at}");
                }
                if end == done.len() && lost.is_none() {
                    assert_eq!(read(&again, 4 * block, 4096), some(3, 4096), "{what}");
                }
            }
        }
    }
}

#[test]
fn l_fr16_an_image_whose_user_went_without_a_flush_has_its_blocks_all_the_same() {
    for (what, file, _) in growing() {
        let (disk, memory) = open(file, true).unwrap();
        disk.write(0, &some(5, 4096)).unwrap();
        drop(disk);
        let (again, _) = open(memory.file(), false).unwrap();
        assert_eq!(read(&again, 0, 4096), some(5, 4096), "{what}");
    }
}

#[test]
fn l_fr16_an_image_that_is_only_read_is_not_changed() {
    for (what, file, _) in growing() {
        let (disk, memory) = open(file.clone(), false).unwrap();
        assert_eq!(
            disk.write(0, &[1; 4096]).unwrap_err().kind(),
            ErrorKind::ReadOnlyFilesystem
        );
        disk.sync().unwrap();
        drop(disk);
        assert!(memory.file() == file, "{what}");
    }
}

/// Another program may leave a block of a VHD with some of its sectors marked, and anything in the others.
#[test]
fn l_fr16_the_sectors_that_a_vhd_does_not_mark_are_zeros() {
    let (disk, memory) = open(vhd(1 << 20), true).unwrap();
    disk.write(0, &some(6, VHD_BLOCK)).unwrap();
    drop(disk);
    let mut file = memory.file();
    let marks = vhd(1 << 20).len() - 512;
    assert_eq!(file[marks..marks + 16], [0xff; 16]);
    file[marks] = 0b1010_0000;
    let wanted = |file: &[u8], at: usize| file[marks + 512 + at..][..512].to_vec();
    let (disk, memory) = open(file.clone(), false).unwrap();
    for _ in 0..2 {
        assert_eq!(read(&disk, 0, 512), wanted(&file, 0));
        assert_eq!(read(&disk, 512, 512), vec![0; 512]);
        assert_eq!(read(&disk, 1024, 512), wanted(&file, 1024));
    }
    assert!(memory.file() == file);
    // A write makes the block whole.
    let (disk, memory) = open(file.clone(), true).unwrap();
    disk.write(2048, &some(7, 512)).unwrap();
    drop(disk);
    let (again, _) = open(memory.file(), false).unwrap();
    assert_eq!(read(&again, 512, 512), vec![0; 512]);
    assert_eq!(read(&again, 1024, 512), wanted(&file, 1024));
    assert_eq!(read(&again, 2048, 512), some(7, 512));
}

#[test]
fn l_fr16_what_an_image_makes_up_is_refused() {
    let refused = |file: Vec<u8>| open(file, true).err().map(|why| why.kind());
    let invalid = Some(ErrorKind::InvalidData);
    // A disk with a parent, and one that is cut short.
    assert_eq!(refused(vhd_end(1 << 20, 4, 0).repeat(2)), invalid);
    assert_eq!(refused(vhd_end(1 << 20, 2, 0).repeat(2)), invalid);
    // A block outside of the file, and two at one place.
    for entries in [[1u32 << 20, u32::MAX], [0, 0], [6, 6]] {
        let mut file = vhd(1 << 20);
        file.resize(file.len() + 2 * VHD_BLOCK, 0);
        let end = vhd_end(1 << 20, 3, 512);
        file.extend(end);
        put(&mut file, 1536, &entries.map(u32::to_be_bytes).concat());
        assert_eq!(refused(file), invalid, "{entries:?}");
    }
    for entry in [(1u64 << 40) | 6, 6, (1 << 20) | 6, (3 << 20) | 6, 7] {
        let mut file = vhdx(8 << 20, 512);
        put(&mut file, 2 * MIB, &entry.to_le_bytes());
        assert_eq!(refused(file), invalid, "{entry:#x}");
    }
    let sizes = [u64::MAX, 1 << 60, (4 << 40) + 512];
    for size in sizes {
        assert_eq!(refused(vhdx(size, 512)), invalid, "{size}");
    }
    assert_eq!(refused(vhdx(8 << 20, 1024)), invalid);
    let mut file = vhdx(8 << 20, 512);
    file[(64 << 10) + 9] ^= 1;
    // One of the headers is enough.
    assert!(open(file.clone(), true).is_ok());
    file[(128 << 10) + 9] ^= 1;
    assert_eq!(refused(file), invalid);
    assert_eq!(refused(Vec::new()), invalid);
}

#[test]
fn l_fr16_no_piece_of_a_sector_is_read_or_written() {
    let (disk, _) = open(vhdx(8 << 20, 4096), true).unwrap();
    assert_eq!(disk.sector(), 4096);
    for (at, len) in [
        (512, 4096),
        (0, 512),
        (8 << 20, 4096),
        (u64::MAX - 4095, 4096),
    ] {
        assert!(disk.write(at, &vec![0; len]).is_err(), "{at} {len}");
        assert!(disk.read(at, &mut vec![0; len]).is_err(), "{at} {len}");
    }
}

#[test]
fn l_fr16_what_the_last_writer_of_a_vhdx_left_in_its_log_is_done_first() {
    let mut file = vhdx(8 << 20, 512);
    file.resize(5 * MIB, 0);
    let id = [7; 16];
    put(&mut file, 4 * MIB, &some(8, 4096));
    // The table's first sector names the block at 4 MiB, and the metadata's last unit is made zeros.
    let mut sector = vec![0; 4096];
    put(&mut sector, 0, &((4u64 << 20) | 6).to_le_bytes());
    put(&mut file, 4 * MIB - 4096, &[9; 4096]);
    let old = vhdx::tests::entry(
        4,
        0,
        &id,
        5 * MIB as u64,
        &[(2 * MIB as u64, vec![1; 4096])],
    );
    let new = vhdx::tests::entry(
        5,
        old.len() as u32,
        &id,
        5 * MIB as u64,
        &[
            (2 * MIB as u64, sector),
            (4 * MIB as u64 - 4096, Vec::new()),
        ],
    );
    put(&mut file, MIB, &[old, new].concat());
    let header = &mut file[128 << 10..(128 << 10) + 4096];
    put(header, 48, &id);
    vhdx::tests::seal(header);
    assert!(open(file.clone(), false).is_err());
    let (disk, memory) = open(file.clone(), true).unwrap();
    assert_eq!(read(&disk, 0, 4096), some(8, 4096));
    let after = memory.file();
    assert_eq!(after[4 * MIB - 4096..4 * MIB], [0; 4096]);
    // It is done once, and whoever only reads the file can from here on.
    let (again, _) = open(after, false).unwrap();
    assert_eq!(read(&again, 0, 4096), some(8, 4096));
    // One whose last entry did not come whole has what was before it.
    file[MIB + 8192 + 100] ^= 1;
    let (_, memory) = open(file, true).unwrap();
    assert_eq!(memory.file()[2 * MIB], 1);
}
