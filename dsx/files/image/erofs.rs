//! Writes an EROFS, the file system of a guest's files that nobody changes.
//!
//! It is as plain as EROFS allows, so that the pages of a file in the guest are the host's own
//! pages of the disk: blocks of 4 KiB, nothing compressed, and every file in whole blocks of its
//! own. A file's data is written as it comes, so no file is held in memory; the inodes and the
//! folders, which need every name, follow once the last file is in:
//!
//! ```text
//! block 0      the superblock, at byte 1024
//! blocks 1..   each file's data, in the order the files came
//! block M..    the inodes, each with its extended attributes and where a symbolic link leads,
//!              the root's first; the number of an inode is its place from there, counted in 32
//!              bytes
//! after them   what is in each folder, in the order of the names' bytes
//! ```

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use super::wrong;
use crate::bytes::Bytes;

const BLOCK: usize = 4096;
const MAGIC: u32 = 0xE0F5_E1E2;
const SUPERBLOCK: u64 = 1024;
/// Every inode is of the long form, which has a time of its own and owners of 32 bits.
const INODE: usize = 64;
/// Inodes begin at a multiple of this.
const SLOT: usize = 32;
/// Where the root's inode is. Not at the start: an entry of a folder whose number is 0 is taken
/// for one that was removed.
const ROOT: usize = 2 * SLOT;
/// An entry of a folder without its name.
const ENTRY: usize = 12;
/// The room of an inode's extended attributes before the first of them.
const ATTRIBUTES: usize = 12;
/// What the superblock says that a reader may use if it knows it: inodes have their own times.
const HAS_TIMES: u32 = 2;

/// What every kind of file has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct About {
    /// The permission bits.
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub seconds: u64,
    pub nanoseconds: u32,
    /// Its extended attributes, by their whole names.
    pub attributes: Vec<(Vec<u8>, Vec<u8>)>,
}

/// What a file is.
pub enum Kind<'a> {
    Folder,
    File {
        size: u64,
        data: &'a mut dyn Read,
    },
    /// A file with holes. `data` has only `parts`, in their order: where each begins and how long it is.
    Holes {
        size: u64,
        parts: &'a [(u64, u64)],
        data: &'a mut dyn Read,
    },
    /// A file that has its place on the disk now and its data later ([`Writer::lay`]): so long, and known to the
    /// caller by this number.
    Later {
        size: u64,
        file: u64,
    },
    /// A symbolic link to this.
    Link(&'a [u8]),
    /// Another name of the file at this path, which came before.
    Same(&'a [u8]),
    Character(u32, u32),
    Block(u32, u32),
    Pipe,
    Socket,
}

const FOLDER: u16 = 0o040_000;

struct Inode {
    /// The kind and the permission bits.
    mode: u16,
    about: About,
    size: u64,
    /// The first block of its data, or its device.
    place: u32,
    names: u32,
    /// Where a symbolic link leads, which is kept beside the inode.
    target: Vec<u8>,
    /// What is in it, for a folder: each name's inode.
    entries: BTreeMap<Vec<u8>, usize>,
    parent: usize,
}

/// Writes one disk to `out`, whose beginning is the disk's.
pub struct Writer<W> {
    out: W,
    /// How far `out` is written, in whole blocks.
    blocks: u64,
    inodes: Vec<Inode>,
    /// Those of the files whose data comes later, and which inode each is.
    later: Vec<(Later, usize)>,
}

/// Where the data of a [`Kind::Later`] belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Later {
    /// The byte of the disk that it begins at. What is after it in its last block is zeros.
    pub at: u64,
    pub size: u64,
    pub file: u64,
}

impl<W: Write + Seek> Writer<W> {
    pub fn new(mut out: W) -> io::Result<Self> {
        out.seek(SeekFrom::Start(0))?;
        out.write_all(&[0; BLOCK])?;
        let root = Inode {
            mode: FOLDER | 0o755,
            about: About::default(),
            size: 0,
            place: 0,
            names: 2,
            target: Vec::new(),
            entries: BTreeMap::new(),
            parent: 0,
        };
        Ok(Writer {
            out,
            blocks: 1,
            inodes: vec![root],
            later: Vec::new(),
        })
    }

    /// Adds the file at `path`, in place of one of that path that came before. A folder that
    /// comes twice keeps what is in it.
    pub fn add(&mut self, path: &[u8], about: About, kind: Kind<'_>) -> io::Result<()> {
        let mut names = parts(path)?;
        let Some(name) = names.pop() else {
            // The root itself.
            if !matches!(kind, Kind::Folder) {
                return Err(wrong("the root is no folder"));
            }
            self.describe(0, FOLDER, about);
            return Ok(());
        };
        let folder = self.folder(&names)?;
        let known = self.inodes[folder].entries.get(&name).copied();
        if let Kind::Same(target) = kind {
            let same = self.find(target)?;
            if self.inodes[same].mode & 0o170_000 == FOLDER {
                return Err(wrong(format!(
                    "{} is a second name of a folder",
                    show(path)
                )));
            }
            if known != Some(same) {
                self.leave(known)?;
                self.inodes[same].names += 1;
                self.inodes[folder].entries.insert(name, same);
            }
            return Ok(());
        }
        if let (Kind::Folder, Some(known)) = (&kind, known) {
            if self.inodes[known].mode & 0o170_000 == FOLDER {
                self.describe(known, FOLDER, about);
                return Ok(());
            }
        }
        self.leave(known)?;
        let mut leads = Vec::new();
        let (bits, size, place) = match kind {
            Kind::Folder => (FOLDER, 0, 0),
            Kind::File { size, data } => (0o100_000, size, self.data(size, &[(0, size)], data)?),
            Kind::Holes { size, parts, data } => (0o100_000, size, self.data(size, parts, data)?),
            Kind::Later { size, file } => (0o100_000, size, self.leave_room(size, file)?),
            Kind::Link(target) => {
                if target.is_empty() || target.len() >= BLOCK {
                    return Err(wrong(format!("{} is a link to no path", show(path))));
                }
                leads = target.to_vec();
                (0o120_000, target.len() as u64, 0)
            }
            Kind::Character(major, minor) => (0o020_000, 0, device(major, minor)?),
            Kind::Block(major, minor) => (0o060_000, 0, device(major, minor)?),
            Kind::Pipe => (0o010_000, 0, 0),
            Kind::Socket => (0o140_000, 0, 0),
            Kind::Same(_) => unreachable!("handled above"),
        };
        let new = self.inodes.len();
        self.inodes.push(Inode {
            mode: 0,
            about: About::default(),
            size,
            place,
            names: if bits == FOLDER { 2 } else { 1 },
            target: leads,
            entries: BTreeMap::new(),
            parent: folder,
        });
        self.describe(new, bits, about);
        if bits == FOLDER {
            self.inodes[folder].names += 1;
        }
        self.inodes[folder].entries.insert(name, new);
        Ok(())
    }

    /// What the folder at `path` is like, or `None` when nothing is there. One that was made only for
    /// what is in it, and the root, have permissions that nobody said.
    pub fn folder_at(&self, path: &[u8]) -> io::Result<Option<About>> {
        let mut at = 0;
        for name in parts(path)? {
            match self.inodes[at].entries.get(&name) {
                Some(&next) => at = next,
                None => return Ok(None),
            }
        }
        let inode = &self.inodes[at];
        match inode.mode & 0o170_000 {
            FOLDER => Ok(Some(About {
                mode: inode.mode & 0o7777,
                ..inode.about.clone()
            })),
            _ => Err(wrong(format!("{} is no folder", show(path)))),
        }
    }

    /// Adds the file at `path` to `other` at `name`, as a file of its own. `written` reads what this
    /// disk is written to.
    pub fn copy_to(
        &mut self,
        path: &[u8],
        written: &mut (impl Read + Seek),
        other: &mut Self,
        name: &[u8],
    ) -> io::Result<()> {
        self.out.flush()?;
        let inode = &self.inodes[self.find(path)?];
        let (size, place) = (inode.size, inode.place);
        let (major, minor) = (place >> 8 & 0xfff, place & 0xff | place >> 12 & !0xff);
        written.seek(SeekFrom::Start(u64::from(place) * BLOCK as u64))?;
        // A hole at its end may not be written yet.
        let mut data = written.chain(io::repeat(0));
        let kind = match inode.mode & 0o170_000 {
            0o100_000 => Kind::File {
                size,
                data: &mut data,
            },
            0o120_000 => Kind::Link(&inode.target),
            0o020_000 => Kind::Character(major, minor),
            0o060_000 => Kind::Block(major, minor),
            0o010_000 => Kind::Pipe,
            0o140_000 => Kind::Socket,
            _ => {
                return Err(wrong(format!(
                    "{} is a second name of a folder",
                    show(name)
                )))
            }
        };
        other.add(name, inode.about.clone(), kind)
    }

    fn describe(&mut self, inode: usize, bits: u16, about: About) {
        self.inodes[inode].mode = bits | (about.mode & 0o7777);
        self.inodes[inode].about = about;
    }

    /// A name goes to another file: the one it had has a name less.
    fn leave(&mut self, known: Option<usize>) -> io::Result<()> {
        if let Some(known) = known {
            if self.inodes[known].mode & 0o170_000 == FOLDER {
                return Err(wrong("a file takes the place of a folder"));
            }
            self.inodes[known].names -= 1;
        }
        Ok(())
    }

    /// The folder of these names, made with what an unpacker gives a folder that nobody
    /// described yet.
    fn folder(&mut self, names: &[Vec<u8>]) -> io::Result<usize> {
        let mut folder = 0;
        for name in names {
            folder = match self.inodes[folder].entries.get(name) {
                Some(&next) if self.inodes[next].mode & 0o170_000 == FOLDER => next,
                // A path that goes through a link would end up elsewhere for whoever unpacks it.
                Some(_) => return Err(wrong(format!("{} is no folder", show(name)))),
                None => {
                    let new = self.inodes.len();
                    self.inodes.push(Inode {
                        mode: FOLDER | 0o755,
                        about: About::default(),
                        size: 0,
                        place: 0,
                        names: 2,
                        target: Vec::new(),
                        entries: BTreeMap::new(),
                        parent: folder,
                    });
                    self.inodes[folder].names += 1;
                    self.inodes[folder].entries.insert(name.clone(), new);
                    new
                }
            };
        }
        Ok(folder)
    }

    fn find(&self, path: &[u8]) -> io::Result<usize> {
        parts(path)?.iter().try_fold(0, |folder, name| {
            self.inodes[folder]
                .entries
                .get(name)
                .copied()
                .ok_or_else(|| {
                    wrong(format!(
                        "{} did not come before its second name",
                        show(path)
                    ))
                })
        })
    }

    /// Whether a program with this disk as its root finds a file at `path`, through links too.
    pub fn has(&self, path: &[u8]) -> bool {
        self.at(path).is_some()
    }

    /// The names in the folder that such a program finds at `path`.
    pub fn names(&self, path: &[u8]) -> Vec<String> {
        let folder = self.at(path).map(|at| &self.inodes[at].entries);
        let names = folder.into_iter().flat_map(BTreeMap::keys);
        names.map(|name| show(name)).collect()
    }

    /// What the file that such a program finds at `path` holds. `None` when no plain file is there, or a longer
    /// one than `most`. `written` reads what this disk is written to.
    pub fn read_back(
        &mut self,
        path: &[u8],
        written: &mut (impl Read + Seek),
        most: u64,
    ) -> io::Result<Option<Vec<u8>>> {
        self.out.flush()?;
        let Some(inode) = self.at(path).map(|at| &self.inodes[at]) else {
            return Ok(None);
        };
        if inode.mode & 0o170_000 != 0o100_000 || inode.size > most {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        written.seek(SeekFrom::Start(u64::from(inode.place) * BLOCK as u64))?;
        // A hole at its end may not be written yet.
        let data = written.chain(io::repeat(0));
        data.take(inode.size).read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    /// The names of the path without links at which such a program finds the file at `path`.
    pub fn real(&self, path: &[u8]) -> Option<Vec<Vec<u8>>> {
        self.follow(path).map(|(_, names)| names)
    }

    fn at(&self, path: &[u8]) -> Option<usize> {
        self.follow(path).map(|(at, _)| at)
    }

    /// The inode that is found at `path`, and the names that lead to it without a link.
    fn follow(&self, path: &[u8]) -> Option<(usize, Vec<Vec<u8>>)> {
        let split = |path: &[u8]| -> Vec<Vec<u8>> {
            let names = path.split(|byte| *byte == b'/').rev();
            names.map(<[u8]>::to_vec).collect()
        };
        let (mut left, mut at, mut links) = (split(path), 0, 0);
        let mut names = Vec::new();
        while let Some(name) = left.pop() {
            let next = match name.as_slice() {
                b"" | b"." => continue,
                b".." => Some(self.inodes[at].parent),
                name => self.inodes[at].entries.get(name).copied(),
            };
            let next = next?;
            let target = &self.inodes[next].target;
            if target.is_empty() {
                at = next;
                match name.as_slice() {
                    b".." => drop(names.pop()),
                    _ => names.push(name),
                }
                continue;
            }
            links += 1;
            if links > 40 {
                return None;
            }
            if target[0] == b'/' {
                at = 0;
                names.clear();
            }
            left.extend(split(target));
        }
        Some((at, names))
    }

    /// Writes the parts of a file in blocks of its own, and gives the first. What is between them is not
    /// written.
    fn data(&mut self, size: u64, parts: &[(u64, u64)], data: &mut dyn Read) -> io::Result<u32> {
        if size == 0 {
            return Ok(0);
        }
        let first = self.next()?;
        // Before anything of it is written: a size that no disk has is in a broken image.
        if self.blocks + size.div_ceil(BLOCK as u64) > u64::from(u32::MAX) {
            return Err(too_large());
        }
        let mut written = 0;
        for &(at, length) in parts {
            if at < written || at.checked_add(length).is_none_or(|end| end > size) {
                return Err(wrong("a part of a file is not in it"));
            }
            self.pass(at - written)?;
            if io::copy(&mut data.take(length), &mut self.out)? != length {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "a file ends before its size",
                ));
            }
            written = at + length;
        }
        self.pass(size - written)?;
        self.pad(size)?;
        Ok(first)
    }

    /// Has the room of a file whose data comes later, and gives its first block.
    fn leave_room(&mut self, size: u64, file: u64) -> io::Result<u32> {
        if size == 0 {
            return Ok(0);
        }
        let first = self.next()?;
        let blocks = size.div_ceil(BLOCK as u64);
        if self.blocks + blocks > u64::from(u32::MAX) {
            return Err(too_large());
        }
        self.pass(blocks * BLOCK as u64)?;
        self.blocks += blocks;
        let later = Later {
            at: u64::from(first) * BLOCK as u64,
            size,
            file,
        };
        // The inode is the next that is made.
        self.later.push((later, self.inodes.len()));
        Ok(first)
    }

    /// Leaves out so many bytes, which are zeros.
    fn pass(&mut self, bytes: u64) -> io::Result<()> {
        match bytes {
            0 => Ok(()),
            _ => (self.out).seek(SeekFrom::Current(bytes as i64)).map(drop),
        }
    }

    fn next(&self) -> io::Result<u32> {
        u32::try_from(self.blocks).map_err(|_| too_large())
    }

    /// Fills up the last block after `written` bytes were written from the start of one.
    fn pad(&mut self, written: u64) -> io::Result<()> {
        let blocks = written.div_ceil(BLOCK as u64);
        let rest = (blocks * BLOCK as u64 - written) as usize;
        self.out.write_all(&[0; BLOCK][..rest])?;
        self.blocks += blocks;
        Ok(())
    }

    /// Writes the inodes, the folders and the superblock. Gives the disk's length.
    pub fn finish(self) -> io::Result<u64> {
        self.lay(&mut |_| Ok(None)).map(|(length, _)| length)
    }

    /// As [`Writer::finish`], and gives where the data of each [`Kind::Later`] belongs, in the order of the
    /// disk. One whose file another one replaced has room there that nothing names.
    ///
    /// `place` may put each elsewhere on a disk that has no other data, and gives where all of it ends then.
    pub fn lay(
        mut self,
        place: &mut dyn FnMut(&mut [Later]) -> io::Result<Option<u64>>,
    ) -> io::Result<(u64, Vec<Later>)> {
        let mut later: Vec<Later> = self.later.iter().map(|(later, _)| *later).collect();
        if let Some(end) = place(&mut later)? {
            let block = BLOCK as u64;
            let is_there = |one: &Later| {
                let ends = one.at.checked_add(one.size);
                one.at >= block && one.at % block == 0 && ends.is_some_and(|it| it <= end)
            };
            if end < block || end % block != 0 || !later.iter().all(is_there) {
                return Err(wrong("a file has no place on the disk"));
            }
            for (one, (_, inode)) in later.iter().zip(&self.later) {
                self.inodes[*inode].place =
                    u32::try_from(one.at / block).map_err(|_| too_large())?;
            }
            self.blocks = end / block;
            self.out.seek(SeekFrom::Start(end))?;
            later.sort_by_key(|one| one.at);
        }
        // What replaced files leave behind has no name, and is not written.
        let named: Vec<usize> = (0..self.inodes.len())
            .filter(|&at| at == 0 || self.inodes[at].names > 0)
            .collect();
        let attributes: Vec<Vec<u8>> = named
            .iter()
            .map(|&at| pack(&self.inodes[at].about.attributes))
            .collect::<io::Result<_>>()?;
        let mut numbers = vec![0u64; self.inodes.len()];
        let mut end = ROOT;
        for (&at, attributes) in named.iter().zip(&attributes) {
            let target = self.inodes[at].target.len();
            let length = INODE + attributes.len() + target;
            if target > 0 && length > BLOCK {
                return Err(wrong("a link is too long to be kept beside its inode"));
            }
            // An inode and what is beside it are in one block when they fit in one.
            if end % BLOCK + length > BLOCK {
                end = end.next_multiple_of(BLOCK);
            }
            numbers[at] = (end / SLOT) as u64;
            end = (end + length).next_multiple_of(SLOT);
        }
        let meta = self.next()?;
        let mut next = self.blocks + end.div_ceil(BLOCK) as u64;
        let mut folders = Vec::new();
        for &at in &named {
            if self.inodes[at].mode & 0o170_000 != FOLDER {
                continue;
            }
            let bytes = self.listing(at, &numbers);
            self.inodes[at].size = bytes.len() as u64;
            self.inodes[at].place = u32::try_from(next).map_err(|_| too_large())?;
            next += bytes.len().div_ceil(BLOCK) as u64;
            folders.push(at);
        }
        let mut table = vec![0u8; end];
        for ((ordinal, &at), attributes) in named.iter().enumerate().zip(&attributes) {
            let from = numbers[at] as usize * SLOT;
            let inode = &self.inodes[at];
            let mut fields = Vec::with_capacity(INODE);
            // The long form, with data in whole blocks, or beside the inode for a link.
            let form: u16 = if inode.target.is_empty() {
                1
            } else {
                1 | 2 << 1
            };
            fields.extend(form.to_le_bytes());
            let units = match attributes.len() {
                0 => 0,
                length => 1 + (length - ATTRIBUTES) / 4,
            };
            let units = u16::try_from(units).map_err(|_| wrong("too many attributes"))?;
            fields.extend(units.to_le_bytes());
            fields.extend(inode.mode.to_le_bytes());
            fields.extend([0; 2]);
            fields.extend(inode.size.to_le_bytes());
            fields.extend(inode.place.to_le_bytes());
            fields.extend((ordinal as u32 + 1).to_le_bytes());
            fields.extend(inode.about.uid.to_le_bytes());
            fields.extend(inode.about.gid.to_le_bytes());
            fields.extend(inode.about.seconds.to_le_bytes());
            fields.extend(inode.about.nanoseconds.to_le_bytes());
            fields.extend(inode.names.to_le_bytes());
            fields.resize(INODE, 0);
            table[from..from + INODE].copy_from_slice(&fields);
            let beside = [attributes.as_slice(), &inode.target].concat();
            table[from + INODE..][..beside.len()].copy_from_slice(&beside);
        }
        self.out.write_all(&table)?;
        self.pad(end as u64)?;
        for at in folders {
            let bytes = self.listing(at, &numbers);
            self.out.write_all(&bytes)?;
            self.pad(bytes.len() as u64)?;
        }
        let blocks = self.next()?;

        let mut superblock = Vec::with_capacity(128);
        superblock.extend(MAGIC.to_le_bytes());
        superblock.extend(0u32.to_le_bytes()); // no checksum
        superblock.extend(HAS_TIMES.to_le_bytes());
        superblock.extend([BLOCK.trailing_zeros() as u8, 0]);
        superblock.extend((numbers[0] as u16).to_le_bytes());
        superblock.extend((named.len() as u64).to_le_bytes());
        superblock.extend(self.inodes[0].about.seconds.to_le_bytes());
        superblock.extend(0u32.to_le_bytes());
        superblock.extend(blocks.to_le_bytes());
        superblock.extend(meta.to_le_bytes());
        superblock.resize(128, 0);
        self.out.seek(SeekFrom::Start(SUPERBLOCK))?;
        self.out.write_all(&superblock)?;
        self.out.flush()?;
        Ok((u64::from(blocks) * BLOCK as u64, later))
    }

    /// What is in a folder, as the disk has it: in each block first the entries, then their
    /// names.
    fn listing(&self, folder: usize, numbers: &[u64]) -> Vec<u8> {
        let mut all: Vec<(&[u8], usize)> =
            vec![(b".", folder), (b"..", self.inodes[folder].parent)];
        all.extend(
            self.inodes[folder]
                .entries
                .iter()
                .map(|(name, at)| (name.as_slice(), *at)),
        );
        all.sort();
        let mut bytes = Vec::new();
        let mut left = all.as_slice();
        while !left.is_empty() {
            let mut used = 0;
            let count = left
                .iter()
                .take_while(|(name, _)| {
                    used += ENTRY + name.len();
                    used <= BLOCK
                })
                .count();
            let (block, rest) = left.split_at(count);
            left = rest;
            let mut name_at = count * ENTRY;
            for (name, at) in block {
                bytes.extend(numbers[*at].to_le_bytes());
                bytes.extend((name_at as u16).to_le_bytes());
                bytes.extend([kind_of(self.inodes[*at].mode), 0]);
                name_at += name.len();
            }
            for (name, _) in block {
                bytes.extend(*name);
            }
            if !left.is_empty() {
                bytes.resize(bytes.len().next_multiple_of(BLOCK), 0);
            }
        }
        bytes
    }
}

fn too_large() -> io::Error {
    wrong("the image is too large for a disk")
}

/// How a folder's entry says what a file of this mode is.
fn kind_of(mode: u16) -> u8 {
    match mode & 0o170_000 {
        0o100_000 => 1,
        FOLDER => 2,
        0o020_000 => 3,
        0o060_000 => 4,
        0o010_000 => 5,
        0o140_000 => 6,
        _ => 7,
    }
}

/// A device's numbers as the disk keeps them.
fn device(major: u32, minor: u32) -> io::Result<u32> {
    if major > 0xfff || minor > 0xf_ffff {
        return Err(wrong(format!("there is no device {major}:{minor}")));
    }
    Ok((minor & 0xff) | (major << 8) | ((minor & !0xff) << 12))
}

/// An inode's extended attributes, as they follow it on the disk.
fn pack(attributes: &[(Vec<u8>, Vec<u8>)]) -> io::Result<Vec<u8>> {
    if attributes.is_empty() {
        return Ok(Vec::new());
    }
    let mut bytes = vec![0; ATTRIBUTES];
    for (whole, value) in attributes {
        let (index, name) = [(1, "user."), (4, "trusted."), (6, "security.")]
            .into_iter()
            .find_map(|(index, start)| Some((index, whole.strip_prefix(start.as_bytes())?)))
            .or(match whole.as_slice() {
                b"system.posix_acl_access" => Some((2, &b""[..])),
                b"system.posix_acl_default" => Some((3, &b""[..])),
                _ => None,
            })
            .ok_or_else(|| wrong(format!("the attribute {} is not known", show(whole))))?;
        let long = |_| wrong(format!("the attribute {} is too long", show(whole)));
        bytes.push(u8::try_from(name.len()).map_err(long)?);
        bytes.push(index);
        bytes.extend(u16::try_from(value.len()).map_err(long)?.to_le_bytes());
        bytes.extend(name);
        bytes.extend(value);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
    }
    Ok(bytes)
}

/// The names of a path, which begins at the root whatever it looks like.
pub fn parts(path: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    path.split(|byte| *byte == b'/')
        .filter(|name| !name.is_empty() && *name != b".")
        .map(|name| {
            if name == b".." || name.len() > 255 || name.contains(&0) {
                Err(wrong(format!("{} is no path of a file", show(path))))
            } else {
                Ok(name.to_vec())
            }
        })
        .collect()
}

/// A path or a name for a person to read.
pub fn show(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Where `disk`, which [`Writer`] wrote, has the data of the file at `path`. `None` when no file with data is there. No
/// link on the way is followed. Only the folders on the way are read.
pub fn data_of(disk: &dyn Bytes, path: &[u8]) -> io::Result<Option<Range<u64>>> {
    /// More than any folder has.
    const MOST: u64 = 64 << 20;
    let broken = || wrong("the disk is broken");
    let word = |bytes: &[u8], at: usize| {
        u64::from(u32::from_le_bytes([
            bytes[at],
            bytes[at + 1],
            bytes[at + 2],
            bytes[at + 3],
        ]))
    };
    let short = |bytes: &[u8], at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let superblock = disk.take(SUPERBLOCK, 128)?;
    if word(&superblock, 0) != u64::from(MAGIC) {
        return Err(broken());
    }
    let inodes = word(&superblock, 40) * BLOCK as u64;
    // Its kind, and where its data is.
    let inode = |number: u64| -> io::Result<(u16, Range<u64>)> {
        let at = number.checked_mul(SLOT as u64).map(|at| at + inodes);
        let inode = disk.take(at.ok_or_else(broken)?, INODE)?;
        let size = word(&inode, 8) | word(&inode, 12) << 32;
        let from = word(&inode, 16) * BLOCK as u64;
        let end = from.checked_add(size).ok_or_else(broken)?;
        Ok((short(&inode, 4) & 0o170_000, from..end))
    };
    let mut now = inode(short(&superblock, 14).into())?;
    for name in parts(path)? {
        let (FOLDER, data) = now else {
            return Ok(None);
        };
        if data.end - data.start > MOST {
            return Err(broken());
        }
        let mut found = None;
        let mut at = data.start;
        while at < data.end && found.is_none() {
            let block = disk.take(at, (data.end - at).min(BLOCK as u64) as usize)?;
            at += BLOCK as u64;
            if block.len() < ENTRY {
                return Err(broken());
            }
            let count = usize::from(short(&block, 8)) / ENTRY;
            for entry in 0..count {
                let own = block.get(entry * ENTRY..).filter(|own| own.len() >= ENTRY);
                let own = own.ok_or_else(broken)?;
                let rest = block.get(usize::from(short(own, 8))..).ok_or_else(broken)?;
                // It ends where the next one's name begins, or with the first zero.
                let is_it = rest.strip_prefix(name.as_slice()).is_some_and(|after| {
                    let next = (entry + 1 < count).then(|| usize::from(short(own, ENTRY + 8)));
                    let begins = usize::from(short(own, 8));
                    match next {
                        Some(next) => next == begins + name.len(),
                        None => after.first().is_none_or(|byte| *byte == 0),
                    }
                });
                if is_it {
                    found = Some(word(own, 0) | word(own, 4) << 32);
                    break;
                }
            }
        }
        let Some(number) = found else {
            return Ok(None);
        };
        now = inode(number)?;
    }
    let (kind, data) = now;
    Ok((kind == 0o100_000 && !data.is_empty()).then_some(data))
}

/// Reads a disk back that [`Writer`] wrote, by the numbers in the disk alone, for the tests of whoever
/// writes one: it panics at any other disk.
pub mod read {
    use super::*;

    /// One file. Its attributes are as the disk has them.
    #[derive(Debug, PartialEq, Eq)]
    pub struct Found {
        pub mode: u16,
        pub uid: u32,
        pub gid: u32,
        pub seconds: u64,
        pub names: u32,
        pub number: u64,
        pub device: u32,
        pub data: Vec<u8>,
        pub attributes: Vec<u8>,
    }

    fn number(bytes: &[u8]) -> u64 {
        bytes
            .iter()
            .rev()
            .fold(0, |all, byte| all << 8 | u64::from(*byte))
    }

    fn inode(disk: &[u8], nid: u64) -> Found {
        let at = number(&disk[1024 + 40..][..4]) as usize * BLOCK + nid as usize * SLOT;
        let inode = &disk[at..];
        let mode = number(&inode[4..6]) as u16;
        let (size, place) = (number(&inode[8..16]) as usize, number(&inode[16..20]));
        let holds = matches!(mode & 0o170_000, 0o100_000 | 0o120_000 | FOLDER) && size > 0;
        let units = number(&inode[2..4]) as usize;
        let beside = INODE
            + if units > 0 {
                ATTRIBUTES + (units - 1) * 4
            } else {
                0
            };
        let link = mode & 0o170_000 == 0o120_000;
        assert_eq!(number(&inode[..2]), if link { 5 } else { 1 });
        assert!(!link || at % BLOCK + beside + size <= BLOCK);
        Found {
            mode,
            uid: number(&inode[24..28]) as u32,
            gid: number(&inode[28..32]) as u32,
            seconds: number(&inode[32..40]),
            names: number(&inode[44..48]) as u32,
            number: nid,
            device: if holds { 0 } else { place as u32 },
            data: match holds {
                true if link => inode[beside..][..size].to_vec(),
                true => disk[place as usize * BLOCK..][..size].to_vec(),
                false => Vec::new(),
            },
            attributes: match units {
                0 => Vec::new(),
                units => inode[INODE..][..ATTRIBUTES + (units - 1) * 4].to_vec(),
            },
        }
    }

    /// Every file of the disk by its path, the root's being empty.
    pub fn all(disk: &[u8]) -> BTreeMap<String, Found> {
        assert_eq!(number(&disk[1024..1028]), u64::from(MAGIC));
        assert_eq!(
            number(&disk[1024 + 36..][..4]) as usize * BLOCK,
            disk.len(),
            "the disk is as long as it says"
        );
        let mut files = BTreeMap::new();
        let mut left = vec![(String::new(), number(&disk[1024 + 14..][..2]))];
        while let Some((path, nid)) = left.pop() {
            let found = inode(disk, nid);
            if found.mode & 0o170_000 == FOLDER {
                let mut last = Vec::new();
                for block in found.data.chunks(BLOCK) {
                    let count = number(&block[8..10]) as usize / ENTRY;
                    for entry in 0..count {
                        let from = number(&block[entry * ENTRY + 8..][..2]) as usize;
                        let to = match entry + 1 < count {
                            true => number(&block[(entry + 1) * ENTRY + 8..][..2]) as usize,
                            false => block[from..]
                                .iter()
                                .position(|byte| *byte == 0)
                                .map_or(block.len(), |length| from + length),
                        };
                        let name = block[from..to].to_vec();
                        assert!(name > last, "names are in order");
                        let next = number(&block[entry * ENTRY..][..8]);
                        assert_eq!(block[entry * ENTRY + 10], kind_of(inode(disk, next).mode));
                        if name != b"." && name != b".." {
                            left.push((format!("{path}/{}", show(&name)), next));
                        }
                        last = name;
                    }
                }
            }
            files.insert(path, found);
        }
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn about(mode: u16) -> About {
        About {
            mode,
            uid: 1000,
            gid: 100_000,
            seconds: 1_700_000_000,
            ..About::default()
        }
    }

    fn made(fill: impl FnOnce(&mut Writer<&mut Cursor<Vec<u8>>>)) -> Vec<u8> {
        let mut disk = Cursor::new(Vec::new());
        let mut writer = Writer::new(&mut disk).unwrap();
        fill(&mut writer);
        let length = writer.finish().unwrap();
        let disk = disk.into_inner();
        assert_eq!(disk.len() as u64, length);
        disk
    }

    fn file<'a>(data: &'a mut &[u8]) -> Kind<'a> {
        Kind::File {
            size: data.len() as u64,
            data,
        }
    }

    #[test]
    fn l_fr2_a_file_keeps_its_bytes_owner_mode_time_and_attributes() {
        let long: Vec<u8> = (0..10_000u32).map(|n| n as u8).collect();
        let disk = made(|image| {
            let mut with = about(0o4755);
            with.attributes = vec![(b"security.capability".to_vec(), vec![1, 0, 10, 2])];
            image
                .add(b"./usr/bin/tool", with, file(&mut &long[..]))
                .unwrap();
            image
                .add(b"dev/console", about(0o600), Kind::Character(5, 1))
                .unwrap();
            image
                .add(b"dev/mapper", about(0o600), Kind::Character(10, 0x1ec))
                .unwrap();
            image
                .add(b"bin", about(0o777), Kind::Link(b"usr/bin"))
                .unwrap();
            image
                .add(b"empty", about(0o644), file(&mut &b""[..]))
                .unwrap();
        });
        let files = read::all(&disk);
        let tool = &files["/usr/bin/tool"];
        assert_eq!(tool.data, long);
        assert_eq!(tool.mode, 0o104_755);
        assert_eq!((tool.uid, tool.gid), (1000, 100_000));
        assert_eq!(tool.seconds, 1_700_000_000);
        assert_eq!(&tool.attributes[12..16], &[10, 6, 4, 0]);
        assert_eq!(&tool.attributes[16..30], b"capability\x01\x00\x0a\x02");
        assert_eq!(files["/dev/console"].device, 0x501);
        assert_eq!(files["/dev/mapper"].device, 0x10_0aec);
        assert_eq!(files["/bin"].data, b"usr/bin");
        assert_eq!(files["/usr"].mode, 0o040_755);
        assert_eq!((files["/empty"].data.len(), files[""].names), (0, 4));
        let found = |path: &str| data_of(&disk, path.as_bytes()).unwrap();
        let data = found("/usr/bin/tool").unwrap();
        assert_eq!(disk[data.start as usize..data.end as usize], long);
        for none in [
            "/usr/bin",
            "/usr/bin/too",
            "/usr/bin/tools",
            "/bin/tool",
            "/empty",
            "/dev/console",
            "/",
        ] {
            assert_eq!(found(none), None, "{none}");
        }
    }

    #[test]
    fn l_fr26_a_file_is_read_back_through_links_while_the_disk_is_made() {
        let path = std::env::temp_dir().join(format!("dsx-erofs-back-{}", std::process::id()));
        let out = std::fs::File::create(&path).unwrap();
        let mut written = std::fs::File::open(&path).unwrap();
        let mut image = Writer::new(io::BufWriter::new(out)).unwrap();
        let said = b"[oobe]";
        image
            .add(b"usr/lib/own.conf", about(0o644), file(&mut &said[..]))
            .unwrap();
        for (name, leads) in [
            (&b"etc/own.conf"[..], &b"../usr/lib/own.conf"[..]),
            (b"etc/around", b"around"),
            (b"etc/out", b"../../../usr/lib/own.conf"),
        ] {
            image.add(name, about(0o777), Kind::Link(leads)).unwrap();
        }
        let mut back = |path: &str, most| image.read_back(path.as_bytes(), &mut written, most);
        assert_eq!(
            back("/etc/own.conf", 6).unwrap().as_deref(),
            Some(&said[..])
        );
        assert_eq!(
            image.real(b"/etc/own.conf").unwrap().join(&b'/'),
            b"usr/lib/own.conf"
        );
        assert_eq!(image.real(b"/etc/around"), None);
        let mut back = |path: &str, most| image.read_back(path.as_bytes(), &mut written, most);
        // What leads out of the disk leads nowhere but to its root.
        assert_eq!(back("/etc/out", 6).unwrap().as_deref(), Some(&said[..]));
        for (none, most) in [
            ("/etc/own.conf", 5),
            ("/etc/around", 9),
            ("/etc", 9),
            ("/no", 9),
        ] {
            assert_eq!(back(none, most).unwrap(), None, "{none}");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_second_name_is_the_same_file_and_a_later_file_replaces() {
        let disk = made(|image| {
            image
                .add(b"a", about(0o644), file(&mut &b"one"[..]))
                .unwrap();
            image.add(b"b", about(0), Kind::Same(b"./a")).unwrap();
            image
                .add(b"c", about(0o644), file(&mut &b"old"[..]))
                .unwrap();
            image
                .add(b"c", about(0o600), file(&mut &b"new"[..]))
                .unwrap();
        });
        let files = read::all(&disk);
        assert_eq!(files["/a"].number, files["/b"].number);
        assert_eq!(files["/a"].names, 2);
        assert_eq!(
            (files["/c"].data.as_slice(), files["/c"].mode),
            (&b"new"[..], 0o100_600)
        );
        assert_eq!(files.len(), 4);
    }

    #[test]
    fn a_folder_of_many_names_is_found_whole() {
        let names: Vec<String> = (0..1000).map(|n| format!("a-long-name-{n}")).collect();
        let disk = made(|image| {
            for name in &names {
                let path = format!("folder/{name}");
                image
                    .add(path.as_bytes(), about(0o755), Kind::Folder)
                    .unwrap();
            }
        });
        let files = read::all(&disk);
        assert!(names
            .iter()
            .all(|name| files.contains_key(&format!("/folder/{name}"))));
        assert_eq!(files["/folder"].names, 1002);
    }

    #[test]
    fn a_path_out_of_the_image_or_through_a_link_is_refused() {
        let mut disk = Cursor::new(Vec::new());
        let mut image = Writer::new(&mut disk).unwrap();
        assert!(image.add(b"../x", about(0), Kind::Pipe).is_err());
        image.add(b"l", about(0o777), Kind::Link(b"/etc")).unwrap();
        assert!(image.add(b"l/x", about(0), Kind::Pipe).is_err());
        assert!(image.add(b"x", about(0), Kind::Same(b"none")).is_err());
        assert!(image
            .add(
                b"x",
                about(0),
                Kind::File {
                    size: 5,
                    data: &mut &b"1234"[..]
                }
            )
            .is_err());
    }
}
