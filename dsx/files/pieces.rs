//! A file that comes in pieces: it has its whole length from the start, and what it holds is put on the
//! host's disk a piece at a time, once somebody asks for that piece.
//!
//! A guest's system is such a file. Its publisher has all of it, most of it is never read, and a piece
//! that nobody uses any more can go again, since it can be had again.
//!
//! Beside the file `<name>` there are two more:
//!
//! - `<name>.sums`: the SHA-256 of every piece ([`Sums`]). Whoever made the file knows the SHA-256 of
//!   this list, and no other list is taken.
//! - `<name>.here`: a bit for each piece that was put into the file, and after those a bit for each that
//!   is kept: what the user chose to have, and what the guest cannot start without. It goes only when
//!   the user says so ([`Pieces::leave`]), and never because nobody used it or the host's disk is full
//!   ([`Pieces::leave_unused`]). A piece may be kept before it is there. One byte more says whether all
//!   are kept ([`Pieces::keep_all`]).
//!
//! The first bits are a note and no promise: a computer that loses its power may have kept the bit and lost
//! the piece. So no piece waits for the disk when it is written, and whoever reads the file compares a
//! piece with its sum before the first use ([`Sums::is`]), and says which one is wrong
//! ([`Pieces::doubt`]).
//!
//! The one who has a [`Pieces`] is the only one who writes the file.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::bytes::Bytes;
use crate::folder::Sparse;

/// How long a piece is: the host shows the kernel this much of a file at a time, and NTFS gives the room
/// of a file back in pieces of it. The last piece of a file may be shorter.
pub const PIECE: u64 = 64 << 10;

const MAGIC: &[u8; 8] = b"dsxsums1";
/// The mark, and the length of the file: what a list begins with.
pub(crate) const HEAD: usize = 16;
/// What the names of the two files beside it end with.
pub(crate) const SUMS: &str = ".sums";
pub(crate) const HERE: &str = ".here";

pub type Sum = [u8; 32];

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the file was let go of")
}

fn wrong(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// How many pieces a file of `length` bytes has.
pub fn count(length: u64) -> u64 {
    length.div_ceil(PIECE)
}

/// How long the file is, as a list that begins with `head` says.
pub(crate) fn length_said(head: &[u8]) -> Option<u64> {
    let length = head.strip_prefix(MAGIC)?.first_chunk()?;
    Some(u64::from_le_bytes(*length))
}

/// Where a piece is in a file of `length` bytes.
pub fn place(piece: u64, length: u64) -> Range<u64> {
    let start = (piece.saturating_mul(PIECE)).min(length);
    start..start.saturating_add(PIECE).min(length)
}

/// The list of what every piece of a file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sums(Vec<u8>);

impl Sums {
    /// The list for the bytes of `file`, from here to its end.
    pub fn of(file: &mut dyn Read) -> io::Result<Self> {
        let mut list = vec![0; HEAD];
        let (mut length, mut piece) = (0u64, Vec::with_capacity(PIECE as usize));
        loop {
            piece.clear();
            let read = (&mut *file).take(PIECE).read_to_end(&mut piece)? as u64;
            if read == 0 {
                break;
            }
            length += read;
            list.extend_from_slice(&Sha256::digest(&piece));
        }
        list[..8].copy_from_slice(MAGIC);
        list[8..HEAD].copy_from_slice(&length.to_le_bytes());
        Ok(Self(list))
    }

    /// The list in `bytes`, which is the one that `known` is the SHA-256 of, or none.
    pub fn read(bytes: Vec<u8>, known: &Sum) -> io::Result<Self> {
        if Sha256::digest(&bytes)[..] != known[..] {
            return Err(wrong(
                "the list of its pieces is not the one that was made for it",
            ));
        }
        let list = Self(bytes);
        let whole = list.0.starts_with(MAGIC)
            && list.0.len() >= HEAD
            && (list.0.len() - HEAD) as u64 == count(list.length()).saturating_mul(32);
        whole
            .then_some(list)
            .ok_or_else(|| wrong("the list of its pieces is of a form that is not known here"))
    }

    /// What this list is known by.
    pub fn sum(&self) -> Sum {
        Sha256::digest(&self.0).into()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// How long the file is.
    pub fn length(&self) -> u64 {
        length_said(&self.0).unwrap_or(0)
    }

    pub fn count(&self) -> u64 {
        count(self.length())
    }

    /// The sum of each piece, in their order.
    pub fn each(&self) -> impl Iterator<Item = &[u8]> {
        self.0[HEAD..].chunks_exact(32)
    }

    /// Whether `bytes` are the piece `piece`.
    pub fn is(&self, piece: u64, bytes: &[u8]) -> bool {
        let at = usize::try_from(piece)
            .ok()
            .and_then(|piece| piece.checked_mul(32));
        let sum = at.and_then(|at| self.0.get(HEAD + at..HEAD + at + 32));
        sum.is_some_and(|sum| is(piece, self.length(), bytes, sum))
    }
}

/// Whether `bytes` are the piece `piece` of a file of `length` bytes, whose list says `sum` of it.
fn is(piece: u64, length: u64, bytes: &[u8], sum: &[u8]) -> bool {
    let place = place(piece, length);
    bytes.len() as u64 == place.end - place.start && Sha256::digest(bytes)[..] == *sum
}

/// A bit for each piece of a file, such as which of them are there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Here(Vec<u8>);

impl From<Vec<u8>> for Here {
    /// As [`Here::bytes`] gave them.
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl Here {
    pub fn none(count: u64) -> Self {
        Self(vec![0; count.div_ceil(8) as usize])
    }

    /// What `said` has for `count` pieces, and `otherwise` for those it says nothing of.
    fn read(said: &[u8], count: u64, otherwise: bool) -> Self {
        let mut read = Self::none(count);
        for piece in 0..count {
            let byte = said.get((piece / 8) as usize);
            read.set(
                piece,
                byte.map_or(otherwise, |byte| byte >> (piece % 8) & 1 != 0),
            );
        }
        read
    }

    pub fn has(&self, piece: u64) -> bool {
        let byte = self.0.get((piece / 8) as usize);
        byte.is_some_and(|byte| byte >> (piece % 8) & 1 != 0)
    }

    /// Sets what is said of a piece. False when that was said already, or there is no such piece.
    pub fn set(&mut self, piece: u64, is_there: bool) -> bool {
        if self.has(piece) == is_there {
            return false;
        }
        let byte = self.0.get_mut((piece / 8) as usize);
        byte.map(|byte| *byte ^= 1 << (piece % 8)).is_some()
    }

    /// How many are there.
    pub fn count(&self) -> u64 {
        self.0.iter().map(|byte| u64::from(byte.count_ones())).sum()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The path of the file, and of the two beside it.
fn beside(path: &Path, what: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(what);
    name.into()
}

/// Where the list of the pieces of the file at `path` is.
pub fn sums_path(path: &Path) -> PathBuf {
    beside(path, SUMS)
}

fn here_path(path: &Path) -> PathBuf {
    beside(path, HERE)
}

/// What a file's owner has open of it.
pub struct Pieces {
    /// `None` once it was closed ([`Pieces::close`]).
    files: RwLock<Option<Files>>,
    /// The file's length, and what the list of its pieces is known by.
    length: u64,
    sum: Sum,
    note: Mutex<Note>,
    /// The pieces that somebody puts in or lets go of now, one at a time each.
    busy: Mutex<BTreeSet<u64>>,
    rests: Condvar,
    /// In nanoseconds ([`Pieces::put_took`]).
    put_took: AtomicU64,
}

struct Files {
    file: Sparse,
    /// The list of the pieces, which stays on the disk: it is long, and each part of it is read once.
    list: Mutex<File>,
}

/// A piece is this one's alone until it is dropped, for a change of the file and of the note that belong
/// together. The other pieces go on.
struct Turn<'a> {
    of: &'a Pieces,
    piece: u64,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut busy = self.of.busy.lock().unwrap_or_else(PoisonError::into_inner);
        busy.remove(&self.piece);
        self.of.rests.notify_all();
    }
}

/// The byte after the bits of a note, which says that every piece is kept, whatever the bits say.
const ALL: u8 = 1;

struct Note {
    /// How many have the file lent now ([`Pieces::lend`]).
    lent: usize,
    here: Here,
    kept: Here,
    /// Every piece is kept.
    all: bool,
    file: Option<File>,
}

impl Pieces {
    /// Makes the file at `path`, of which nothing is there yet. Nothing may be at the three paths.
    pub fn make(path: &Path, sums: Sums) -> io::Result<Self> {
        let new = |path: &Path| {
            let mut how = OpenOptions::new();
            how.read(true).write(true).create_new(true).open(path)
        };
        let file = Sparse::of(new(path)?, sums.length())?;
        let mut list = new(&sums_path(path))?;
        list.write_all(sums.bytes())?;
        let here = Here::none(sums.count());
        let mut note = new(&here_path(path))?;
        note.write_all(&[here.bytes(), here.bytes(), &[0]].concat())?;
        Ok(Self {
            files: RwLock::new(Some(Files {
                file,
                list: Mutex::new(list),
            })),
            length: sums.length(),
            sum: sums.sum(),
            note: Mutex::new(Note {
                lent: 0,
                kept: here.clone(),
                here,
                all: false,
                file: Some(note),
            }),
            busy: Mutex::default(),
            rests: Condvar::new(),
            put_took: AtomicU64::new(0),
        })
    }

    /// The file at `path`, whose list `known` is the SHA-256 of.
    pub fn open(path: &Path, known: &Sum) -> io::Result<Self> {
        let mut list = File::open(sums_path(path))?;
        let mut bytes = Vec::new();
        list.read_to_end(&mut bytes)?;
        let sums = Sums::read(bytes, known)?;
        let how = |path: &Path| OpenOptions::new().read(true).write(true).open(path);
        let file = how(path)?;
        if file.metadata()?.len() != sums.length() {
            return Err(wrong("it is not as long as the list of its pieces says"));
        }
        let mut note = how(&here_path(path))?;
        // A note that is too short says nothing of the rest: those pieces come once more, and what the
        // user may have chosen stays.
        let mut said = Vec::new();
        note.read_to_end(&mut said)?;
        let half = said.len().min(sums.count().div_ceil(8) as usize);
        let here = Here::read(&said[..half], sums.count(), false);
        let kept = Here::read(&said[half..], sums.count(), true);
        Ok(Self {
            files: RwLock::new(Some(Files {
                file: Sparse::of(file, sums.length())?,
                list: Mutex::new(list),
            })),
            length: sums.length(),
            sum: *known,
            note: Mutex::new(Note {
                lent: 0,
                here,
                kept,
                all: keeps_all(&said, sums.count()),
                file: Some(note),
            }),
            busy: Mutex::default(),
            rests: Condvar::new(),
            put_took: AtomicU64::new(0),
        })
    }

    /// Which pieces of the file at `path` are there and which are kept, as its note says, for who only looks:
    /// somebody else may have the file. It has `length` bytes.
    pub fn look(path: &Path, length: u64) -> io::Result<(Here, Here)> {
        let said = std::fs::read(here_path(path))?;
        let count = count(length);
        let half = said.len().min(count.div_ceil(8) as usize);
        let here = Here::read(&said[..half], count, false);
        Ok((here, Here::read(&said[half..], count, true)))
    }

    /// How long the file is.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// How many pieces the file has.
    pub fn count(&self) -> u64 {
        count(self.length)
    }

    /// What the list of its pieces is known by.
    pub fn sum(&self) -> Sum {
        self.sum
    }

    /// Lets go of the host's files, for who moves or removes them: this returns when nothing here has one
    /// open. Whoever still brings a piece hears that it cannot be put in.
    pub fn close(&self) {
        *self.files.write().unwrap_or_else(PoisonError::into_inner) = None;
        self.note().file = None;
    }

    /// Has all that was put in on the host's disk.
    pub fn sync(&self) -> io::Result<()> {
        self.with(|files| files.file.sync())?;
        self.note().open()?.sync_all()
    }

    fn with<T>(&self, done: impl FnOnce(&Files) -> io::Result<T>) -> io::Result<T> {
        let files = self.files.read().unwrap_or_else(PoisonError::into_inner);
        done(files.as_ref().ok_or_else(closed)?)
    }

    /// Whether `bytes` are the piece `piece`.
    fn is(&self, piece: u64, bytes: &[u8]) -> io::Result<bool> {
        if piece >= self.count() {
            return Ok(false);
        }
        let sum = self.with(|files| files.list.take(HEAD as u64 + piece * 32, 32))?;
        Ok(is(piece, self.length, bytes, &sum))
    }

    fn note(&self) -> MutexGuard<'_, Note> {
        self.note.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn(&self, piece: u64) -> Turn<'_> {
        let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        while !busy.insert(piece) {
            busy = self
                .rests
                .wait(busy)
                .unwrap_or_else(PoisonError::into_inner);
        }
        Turn { of: self, piece }
    }

    /// The file is lent to a guest's kernel from now on until this is dropped. No piece goes meanwhile: the
    /// kernel's programs may have it as their memory, and would find zeros there.
    pub fn lend(self: &Arc<Self>) -> Lent {
        self.note().lent += 1;
        Lent(Arc::clone(self))
    }

    /// Which pieces are there now.
    pub fn here(&self) -> Here {
        self.note().here.clone()
    }

    pub fn has(&self, piece: u64) -> bool {
        self.note().here.has(piece)
    }

    /// Puts a piece into the file, if it is the right one.
    pub fn put(&self, piece: u64, bytes: &[u8]) -> io::Result<()> {
        if !self.is(piece, bytes)? {
            return Err(wrong(format!(
                "piece {piece} is not what the list of pieces says it is"
            )));
        }
        let _turn = self.turn(piece);
        if self.has(piece) {
            // It came another way meanwhile, and programs may read it already.
            return Ok(());
        }
        self.with(|files| files.file.write(piece * PIECE, bytes))?;
        self.note().say(piece, true)
    }

    /// Reads a piece as it is in the file, and says whether it is the right one.
    pub fn check(&self, piece: u64) -> io::Result<bool> {
        let place = place(piece, self.length);
        let mut bytes = vec![0; (place.end - place.start) as usize];
        self.with(|files| files.file.read(place.start, &mut bytes))?;
        self.is(piece, &bytes)
    }

    /// Somebody found a piece wrong: it is there no more, and may be put in again.
    pub fn doubt(&self, piece: u64) -> io::Result<()> {
        let _turn = self.turn(piece);
        self.note().say(piece, false)
    }

    /// Which pieces are kept.
    pub fn kept(&self) -> Here {
        let note = self.note();
        match note.all {
            true => Here::read(&[], self.count(), true),
            false => note.kept.clone(),
        }
    }

    /// Whether every piece is kept, as [`Pieces::keep_all`] says.
    pub fn keeps_all(&self) -> bool {
        self.note().all
    }

    /// Has every piece be kept from now on, also those that come later, or no more. Which ones the user chose stays
    /// as it was. It is on the disk when this returns.
    pub fn keep_all(&self, is_so: bool) -> io::Result<()> {
        let mut note = self.note();
        if note.all != is_so {
            let at = 2 * note.here.0.len() as u64;
            let file = note.open()?;
            file.seek(SeekFrom::Start(at))?;
            file.write_all(&[if is_so { ALL } else { 0 }])?;
            file.sync_all()?;
            note.all = is_so;
        }
        Ok(())
    }

    /// Whether [`Pieces::keep_all`] holds for the file at `path` of `length` bytes, for who only looks.
    pub fn looks_all_kept(path: &Path, length: u64) -> io::Result<bool> {
        let said = std::fs::read(here_path(path))?;
        Ok(keeps_all(&said, count(length)))
    }

    /// Has the pieces of `these` be kept from now on, or no more. It is on the disk when this returns: a
    /// computer that loses its power forgets nothing the user chose.
    pub fn keep(&self, these: &[u64], is_kept: bool) -> io::Result<()> {
        let mut note = self.note();
        let mut kept = note.kept.clone();
        let known = these.iter().filter(|&&piece| piece < self.count());
        if known.fold(false, |changed, &piece| kept.set(piece, is_kept) | changed) {
            let from = note.here.0.len() as u64;
            let file = note.open()?;
            file.seek(SeekFrom::Start(from))?;
            file.write_all(kept.bytes())?;
            file.sync_all()?;
            note.kept = kept;
        }
        Ok(())
    }

    /// [`Pieces::leave`] for each of `these` that is there and not kept: nobody uses it, or the host's disk
    /// is full. How many went. [`io::ErrorKind::ResourceBusy`] while the file is lent.
    pub fn leave_unused(&self, these: &[u64]) -> io::Result<u64> {
        let mut gone = 0;
        for &piece in these {
            let _turn = self.turn(piece);
            {
                // Asked and said in one: what the user chooses meanwhile stays.
                let mut note = self.note();
                note.is_not_lent()?;
                if !note.here.has(piece) || note.keeps(piece) {
                    continue;
                }
                note.say(piece, false)?;
            }
            self.empty(piece)?;
            gone += 1;
        }
        Ok(gone)
    }

    /// Lets go of a piece, also of a kept one: the user said so. The host's disk has its room back.
    /// [`io::ErrorKind::ResourceBusy`] while the file is lent.
    pub fn leave(&self, piece: u64) -> io::Result<()> {
        let _turn = self.turn(piece);
        {
            let mut note = self.note();
            note.is_not_lent()?;
            note.say(piece, false)?;
        }
        self.empty(piece)
    }

    /// Lets go of a piece of a file that is lent, which the kernel has let go of. Of a kept one only when
    /// `also_kept`. Whether it went.
    pub(crate) fn let_go(&self, piece: u64, also_kept: bool) -> io::Result<bool> {
        let _turn = self.turn(piece);
        {
            let mut note = self.note();
            if !note.here.has(piece) || (note.keeps(piece) && !also_kept) {
                return Ok(false);
            }
            note.say(piece, false)?;
        }
        self.empty(piece).map(|()| true)
    }

    fn empty(&self, piece: u64) -> io::Result<()> {
        let place = place(piece, self.length);
        self.with(|files| files.file.clear(place.start, place.end - place.start))
    }

    /// Gets the pieces of `wanted` that are not there from where the file comes from, all asked for at
    /// once. `told` hears of each piece of `wanted` when it is there, or why it did not come. One that came
    /// wrong is asked for once more.
    pub fn bring(
        &self,
        wanted: &[u64],
        from: &dyn Bytes,
        told: &mut dyn FnMut(u64, Result<(), &io::Error>),
    ) {
        self.bring_while(wanted, from, &|| true, told);
    }

    /// The same, for as long as `goes_on` says so, which is asked after each piece. Those that did not come by then
    /// did not with [`io::ErrorKind::Interrupted`].
    pub fn bring_while(
        &self,
        wanted: &[u64],
        from: &dyn Bytes,
        goes_on: &dyn Fn() -> bool,
        told: &mut dyn FnMut(u64, Result<(), &io::Error>),
    ) {
        let mut missing = Vec::new();
        for &piece in wanted {
            match piece < self.count() {
                true if self.has(piece) => told(piece, Ok(())),
                true => missing.push(piece),
                false => told(piece, Err(&io::ErrorKind::InvalidInput.into())),
            }
        }
        for is_last in [false, true] {
            let mut again = Vec::new();
            let mut came = 0;
            let places: Vec<_> = (missing.iter())
                .map(|&piece| place(piece, self.length))
                .collect();
            let read = from.read_each(&places, &mut |index, bytes| {
                let piece = missing[index];
                came = index + 1;
                let began = Instant::now();
                let put = self.put(piece, &bytes);
                let took = began.elapsed().as_nanos() as u64;
                self.put_took.fetch_add(took, Ordering::Relaxed);
                match put {
                    Ok(()) => told(piece, Ok(())),
                    Err(why) if why.kind() == io::ErrorKind::InvalidData && !is_last => {
                        again.push(piece);
                    }
                    Err(why) => told(piece, Err(&why)),
                }
                match goes_on() {
                    true => Ok(()),
                    false => Err(io::ErrorKind::Interrupted.into()),
                }
            });
            let cut = io::Error::from(io::ErrorKind::UnexpectedEof);
            let why = read.err().unwrap_or(cut);
            missing[came..]
                .iter()
                .for_each(|&piece| told(piece, Err(&why)));
            if why.kind() == io::ErrorKind::Interrupted {
                return (again.iter()).for_each(|&piece| told(piece, Err(&why)));
            }
            missing = again;
            if missing.is_empty() {
                return;
            }
        }
    }

    /// How long all pieces took so far to be compared with their sums and written.
    pub fn put_took(&self) -> Duration {
        Duration::from_nanos(self.put_took.load(Ordering::Relaxed))
    }

    /// How much room the file has on the host's disk, as far as its pieces say.
    pub fn room(&self) -> u64 {
        let here = self.here();
        let there = (0..self.count()).filter(|&piece| here.has(piece));
        let places = there.map(|piece| place(piece, self.length));
        places.map(|place| place.end - place.start).sum()
    }
}

/// A file that is lent ([`Pieces::lend`]).
pub struct Lent(Arc<Pieces>);

impl Drop for Lent {
    fn drop(&mut self) {
        self.0.note().lent -= 1;
    }
}

fn keeps_all(note: &[u8], count: u64) -> bool {
    note.get(2 * count.div_ceil(8) as usize) == Some(&ALL)
}

impl Note {
    fn keeps(&self, piece: u64) -> bool {
        self.all || self.kept.has(piece)
    }

    fn open(&mut self) -> io::Result<&mut File> {
        self.file.as_mut().ok_or_else(closed)
    }

    fn is_not_lent(&self) -> io::Result<()> {
        match self.lent {
            0 => Ok(()),
            _ => Err(io::ErrorKind::ResourceBusy.into()),
        }
    }

    fn say(&mut self, piece: u64, is_there: bool) -> io::Result<()> {
        if !self.here.set(piece, is_there) {
            return Ok(());
        }
        let byte = piece / 8;
        let now = self.here.0[byte as usize];
        let written = self.open().and_then(|file| {
            file.seek(SeekFrom::Start(byte))?;
            file.write_all(&[now])
        });
        if written.is_err() {
            // What is not noted is not said either.
            self.here.set(piece, !is_there);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of three pieces that are all there, in a folder of its own.
    fn whole(name: &str) -> (PathBuf, Pieces, Vec<u8>) {
        let folder = std::env::temp_dir().join(format!("dsx-turns-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let bytes: Vec<u8> = (0..3 * PIECE).map(|at| (at / 9 % 251) as u8 + 1).collect();
        let sums = Sums::of(&mut &bytes[..]).unwrap();
        let file = Pieces::make(&folder.join("file"), sums).unwrap();
        for (piece, part) in (0..).zip(bytes.chunks(PIECE as usize)) {
            file.put(piece, part).unwrap();
        }
        (folder, file, bytes)
    }

    #[test]
    fn x_nfr11_a_piece_that_the_user_chooses_as_it_is_about_to_go_stays() {
        let (folder, file, _) = whole("chosen");
        std::thread::scope(|scope| {
            let turn = file.turn(1);
            let going = scope.spawn(|| file.leave_unused(&[0, 1]).unwrap());
            // It has begun, and is at the piece that this one holds, or comes to it.
            file.keep(&[1], true).unwrap();
            drop(turn);
            assert_eq!(going.join().unwrap(), 1);
        });
        assert!(!file.has(0) && file.has(1));
        assert!(file.check(1).unwrap());
        drop(file);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn x_nfr11_a_piece_that_comes_as_it_goes_is_there_or_not_and_never_said_to_be() {
        let (folder, file, bytes) = whole("both");
        let part = |piece: usize| &bytes[piece * PIECE as usize..(piece + 1) * PIECE as usize];
        std::thread::scope(|scope| {
            let turn = file.turn(1);
            let puts = scope.spawn(|| file.put(1, part(1)));
            let leaves = scope.spawn(|| file.leave(1));
            // The others do not wait for that piece.
            file.leave(2).unwrap();
            file.put(2, part(2)).unwrap();
            assert!(file.has(2));
            assert!(!puts.is_finished() && !leaves.is_finished());
            drop(turn);
            puts.join().unwrap().unwrap();
            leaves.join().unwrap().unwrap();
        });
        assert_eq!(file.has(1), file.check(1).unwrap());
        for _ in 0..200 {
            std::thread::scope(|scope| {
                scope.spawn(|| file.put(1, part(1)).unwrap());
                scope.spawn(|| file.leave(1).unwrap());
            });
            assert_eq!(file.has(1), file.check(1).unwrap());
        }
        drop(file);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
