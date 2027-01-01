//! A distribution whose system comes to the user's computer a piece at a time, as its programs read it.
//!
//! An install gets what a first start reads, and the disk is there with its whole length. Every other piece
//! comes from the publisher's server when a program reads it the first time ([`dsx_files::pieces`]). Beside
//! the disk in the distribution's folder are:
//!
//! - `system.erofs.from`: where its image is, and what its tables and the list of its pieces are known by;
//! - `system.erofs.features`: which package of the distribution's each piece is of ([`dsx_files::features`]);
//! - `system.erofs.starts`: the files that a start may run, as the distribution's units say. They and what the starts so
//!   far read are the pieces it starts with, which never go;
//! - `system.erofs.uses`: when each of those was used last, and whether on several days;
//! - `system.erofs.layout`: where the disk has each file's data, and what of the image that is made of
//!   ([`crate::image::layout`]);
//! - `system.erofs.tables`: the image's tables, of which the layout and the names on the disk are made. They can be had
//!   again.
//!
//! What nobody reads does not come: with a piece comes some more of its file, and what the programs read that a
//! release knows ([`Use`]). They came by themselves. What the user installs in the distribution is told by its dpkg,
//! and what of the system that is for is kept whole ([`user_installed`]).
//!
//! What vouches for a piece: the publisher signs the sum of its image; the list of the pieces is made of
//! that image as a DSL release is built, once that signature is checked, and is part of the release; and
//! each piece is compared with the list before anything of it is used. So whoever has the server in their
//! hands can keep a piece from coming, and cannot change one.
//!
//! A distribution that was installed whole has none of these files and stays as it is. One of those could
//! come in pieces as well: what its user changed is on another disk, so only the folder of its system would
//! be made anew, of an image with the same files. Nothing does that.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use dsl_integration_protocol::{Installed, Starts};
use dsx_base::own_folder;
use dsx_files::bytes::{length_of, Bytes, Taker};
use dsx_files::feature_book::{Book, NAMED, NEEDED};
use dsx_files::features::{self, Features, Places};
use dsx_files::file_write::{replace, replace_on_disk};
use dsx_files::folder::{Bringing, Reconnects};
use dsx_files::pieces::{self, Here, Pieces, Sum, Sums, PIECE};
use dsx_memory::shown_file::ShownFile;
use sha2::{Digest, Sha256};

use crate::distros::Pin;
use crate::fetch;
use crate::image::comes::{self, Ahead, Disk};
use crate::image::layout::Layout;
use crate::image::{erofs, packages};
use crate::kernel::SYSTEM_FILE;

/// The publishers' images that a system can come from, one per line: `<id> <processor> <sha256> <bytes>
/// <url>`.
const IMAGES: &str = include_str!("../../../distros/squashfs");

/// Whether a new distribution comes in pieces, where it can. Off until a first install and start were
/// measured to take no longer than with the whole image.
const IS_ON: bool = false;

/// What says so for one run of `dsl`, for a test: `1` as [`IS_ON`] would, and `record` also with a list that
/// does not say yet what a first start reads, which such a run is there to find out.
const FOR_A_TEST: &str = "DSL_SYSTEM_IN_PIECES";

/// A file beside the disk that has the service say in its log how each question to the server went, for a test that
/// looks for what a user waits for. A setting of the test's own would not reach the service, which the host starts.
pub const SAYS: &str = ".says";

/// The file beside the disk that says where the disk has the files.
const LAYOUT: &str = ".layout";

const MARK: &str = "dsl-pieces 1\n";
/// The most of the host's disk that an install needs beside the pieces: the list, the tables and the notes, and the
/// rest of the files that a start reads a part of ([`Made::whole_files`]).
const BESIDE: u64 = 48 << 20;
/// The largest file of which a start has all, as it reads a part of it. A start runs none that is larger without its
/// unit saying so ([`may_start`]), and a library with all languages of the world is not read far.
const LARGEST_READ: u64 = 4 << 20;

/// An image in a squashfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub sha256: String,
    pub size: u64,
    pub url: String,
}

/// The image of the distribution of `pin` as a squashfs, when its publisher has one.
pub fn image(pin: &Pin) -> Option<Image> {
    let lines = IMAGES.lines().filter(|line| !line.starts_with('#'));
    lines
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find_map(|words| match words[..] {
            [id, processor, sha256, size, url] if id == pin.id && processor == pin.processor => {
                Some(Image {
                    sha256: sha256.to_owned(),
                    size: size.parse().ok()?,
                    url: url.to_owned(),
                })
            }
            _ => None,
        })
}

/// What a release has of a distribution's pieces, in the file [`list_name`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    /// The SHA-256 of the image it was made of.
    pub image: String,
    pub tables: Tables,
    /// The pieces that a first start reads. Empty while nobody recorded one.
    pub first: Vec<u64>,
    /// What some programs read as they begin that need much of the image then.
    pub uses: Vec<Use>,
    /// Which package each piece is of, and where the disk has the files.
    pub features: Vec<u8>,
    pub sums: Sums,
}

/// What a program read as it ran for the first time in a distribution that had started. One like Python opens many
/// small files one after the other, each of which would be a wait of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// The pieces of the package that has the program. One of them leads to all the others. Another program may read
    /// one of the others as well, so of those it takes two.
    pub by: Range<u64>,
    pub pieces: Vec<u64>,
}

impl Use {
    /// What came as a program ran, by the features of the list. `None` when that is nothing.
    pub fn of(pieces: Vec<u64>, features: &Features<Vec<u8>>) -> io::Result<Option<Self>> {
        let mut most = BTreeMap::<u32, usize>::new();
        for &piece in &pieces {
            if let Some(feature) = features.find(piece)? {
                *most.entry(feature).or_default() += 1;
            }
        }
        let Some((&feature, _)) = most.iter().max_by_key(|(_, count)| **count) else {
            return Ok(None);
        };
        let by = features.get(feature)?.pieces;
        Ok(Some(Self { by, pieces }))
    }

    fn line(&self) -> String {
        format!(
            "use {}-{} {}\n",
            self.by.start,
            self.by.end,
            runs(&self.pieces)
        )
    }

    /// All that `text` has, of a file with `count` pieces.
    fn read_all(text: &str, count: u64) -> Option<Vec<Self>> {
        let lines = text.lines().filter_map(|line| line.strip_prefix("use "));
        let one = |line: &str| {
            let (by, pieces) = line.split_once(' ')?;
            let (start, end) = by.split_once('-')?;
            let by = start.parse().ok()?..end.parse().ok()?;
            let pieces = read_runs(pieces, count)?;
            Some(Self { by, pieces })
        };
        lines.map(one).collect()
    }
}

/// Where the tables of an image begin, and the SHA-256 of its beginning and them together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tables {
    pub at: u64,
    pub sum: Sum,
}

/// The name of the list for the distribution `id` among DSL's programs.
pub fn list_name(id: &str) -> String {
    format!("{id}.pieces")
}

fn broken(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what} is broken"))
}

fn hex(sum: &[u8]) -> String {
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sum_of_hex(text: &str) -> Option<Sum> {
    let mut sum = [0; 32];
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    for (at, byte) in sum.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()?;
    }
    Some(sum)
}

/// The package that has the rules of all time zones, some 1.4 MB. The host may be in another one the next time, and have
/// no connection there.
const TIME_ZONES: &str = "tzdata";

/// What the line that begins with `word` says after it.
fn said<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let mut lines = text.lines();
    lines.find_map(|line| line.strip_prefix(word)?.strip_prefix(' '))
}

/// The numbers of pieces, in their order, as text: `0-3 9-9`.
fn runs(pieces: &[u64]) -> String {
    let runs = pieces.chunk_by(|one, next| one + 1 == *next);
    let runs: Vec<_> = runs
        .map(|run| format!("{}-{}", run[0], run[run.len() - 1]))
        .collect();
    runs.join(" ")
}

/// What [`runs`] wrote, of a file with `count` pieces.
fn read_runs(text: &str, count: u64) -> Option<Vec<u64>> {
    let runs = text.split_whitespace().map(|run| {
        let (from, to) = run.split_once('-').unwrap_or((run, run));
        let (from, to) = (from.parse::<u64>().ok()?, to.parse::<u64>().ok()?);
        (to < count).then_some(from..=to)
    });
    let runs: Option<Vec<_>> = runs.collect();
    Some(runs?.into_iter().flatten().collect())
}

impl Tables {
    fn of(ahead: &Ahead) -> Self {
        let mut sum = Sha256::new();
        let mut at = 0;
        for (begin, part) in ahead.parts() {
            at = begin;
            sum.update(part);
        }
        let sum = sum.finalize().into();
        Self { at, sum }
    }

    fn line(&self) -> String {
        format!("tables {} {}\n", self.at, hex(&self.sum))
    }

    fn read(text: &str) -> Option<Self> {
        let (at, sum) = said(text, "tables")?.split_once(' ')?;
        Some(Self {
            at: at.parse().ok()?,
            sum: sum_of_hex(sum)?,
        })
    }
}

impl List {
    /// The list for the image `from`, whose SHA-256 the caller took.
    pub fn of(image: String, from: Arc<dyn Bytes>) -> io::Result<Self> {
        let ahead = Ahead::of(Arc::clone(&from))?;
        let tables = Tables::of(&ahead);
        let (all, places) = packages::features(ahead)?;
        let disk = Disk::of(Ahead::of(from)?, Some(&places))?;
        let sums = Sums::of(&mut disk.whole())?;
        Ok(Self {
            image,
            tables,
            first: Vec::new(),
            uses: Vec::new(),
            features: features::bytes(&all, &places)?,
            sums,
        })
    }

    pub fn read(bytes: &[u8]) -> io::Result<Self> {
        let broken = || broken("the list of a distribution's pieces");
        let end = bytes.windows(2).position(|two| two == b"\n\n");
        let (head, rest) = bytes.split_at(end.ok_or_else(broken)? + 2);
        let head = std::str::from_utf8(head).map_err(|_| broken())?;
        let (length, sum) = said(head, "features")
            .and_then(|said| said.split_once(' '))
            .ok_or_else(broken)?;
        let rest = rest.split_at_checked(length.parse().map_err(|_| broken())?);
        let (features, sums) = rest.ok_or_else(broken)?;
        if hex(&Sha256::digest(features)) != sum {
            return Err(broken());
        }
        // The release vouches for the file. Its own sum only says that the list is whole.
        let known = said(head, "list").and_then(sum_of_hex);
        let sums = Sums::read(sums.to_vec(), &known.ok_or_else(broken)?)?;
        let first = said(head, "first").and_then(|runs| read_runs(runs, sums.count()));
        let first = first.ok_or_else(broken)?;
        if !head.starts_with(MARK) {
            return Err(broken());
        }
        Ok(Self {
            image: said(head, "image").ok_or_else(broken)?.to_owned(),
            tables: Tables::read(head).ok_or_else(broken)?,
            first,
            uses: Use::read_all(head, sums.count()).ok_or_else(broken)?,
            features: features.to_vec(),
            sums,
        })
    }

    pub fn bytes(&self) -> Vec<u8> {
        let head = format!(
            "{MARK}image {}\n{}features {} {}\nlist {}\nfirst {}\n{}\n",
            self.image,
            self.tables.line(),
            self.features.len(),
            hex(&Sha256::digest(&self.features)),
            hex(&self.sums.sum()),
            runs(&self.first),
            self.uses.iter().map(Use::line).collect::<String>()
        );
        [head.as_bytes(), &self.features, self.sums.bytes()].concat()
    }
}

/// How a distribution is installed in pieces.
pub struct Way {
    pub image: Image,
    pub list: List,
    pub from: Arc<dyn Bytes>,
    /// Each piece comes by itself, so that those that are there are those that were read.
    pub alone: bool,
}

impl Way {
    /// What an install gets: what a first start reads, and the rules of all time zones.
    fn first(&self) -> io::Result<Vec<u64>> {
        let mut first: BTreeSet<u64> = self.list.first.iter().copied().collect();
        // Those are not among what a start reads, which `alone` is there to find out.
        if !self.alone {
            let features = Features::open(self.list.features.to_vec())?;
            for feature in 0..features.count() {
                let feature = features.get(feature)?;
                if feature.name == TIME_ZONES {
                    first.extend(feature.pieces);
                }
            }
        }
        Ok(first.into_iter().collect())
    }
}

/// How the distribution of `pin` comes in pieces to this computer, or `None` when it comes whole. This is
/// the one place that decides it: it is on, the publisher has the image in a squashfs, and the release has
/// the list of that very image with what a first start reads, without which that start would wait for each
/// piece by itself.
pub fn way(pin: &Pin, programs: &Path) -> Option<Way> {
    let asked = std::env::var(FOR_A_TEST).unwrap_or_default();
    let records = asked == "record";
    if !IS_ON && !records && asked != "1" {
        return None;
    }
    let image = image(pin)?;
    let path = programs.join(list_name(&pin.id));
    let list = std::fs::read(&path).and_then(|bytes| List::read(&bytes));
    let list = list
        .inspect_err(|why| {
            if why.kind() != io::ErrorKind::NotFound {
                eprintln!("dsl: {}: {why}", path.display());
            }
        })
        .ok()?;
    if list.image != image.sha256 || (list.first.is_empty() && !records) {
        return None;
    }
    let from = fetch::remote(&image.url, image.size);
    Some(Way {
        image,
        list,
        from,
        alone: records,
    })
}

fn beside(system: &Path, end: &str) -> PathBuf {
    system.join(format!("{SYSTEM_FILE}{end}"))
}

fn from_path(system: &Path) -> PathBuf {
    beside(system, ".from")
}

fn features_path(system: &Path) -> PathBuf {
    beside(system, ".features")
}

fn features_of(system: &Path) -> io::Result<Features<Mutex<File>>> {
    Features::open(Mutex::new(File::open(features_path(system))?))
}

/// The disk of the image `from`, made of it as it is read. Where the files are is shown of a file, so nothing of it is
/// held in memory.
struct Made {
    from: Arc<dyn Bytes>,
    tables: Tables,
    /// The SHA-256 of the list of the features.
    features: Sum,
    uses: Vec<Use>,
    /// The pieces that were waited for lately and are of some of these, by its number.
    waited: Mutex<BTreeMap<usize, u64>>,
    alone: bool,
    /// The folder of the disk and what is beside it.
    system: PathBuf,
    shown: RwLock<Shown>,
}

enum Shown {
    /// Nobody asked for it yet.
    Not,
    Is(Layout<ShownFile>),
    /// Nobody may have the file open any more ([`Bytes::close`]).
    Never,
}

/// The part of the disk with the names of its files, in a file that goes with this.
struct Names {
    file: Option<File>,
    path: PathBuf,
    /// Which bytes of the disk it has.
    on_disk: Range<u64>,
}

impl Drop for Names {
    fn drop(&mut self) {
        // A file that is open has no name to remove on every host.
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Names {
    fn take(&mut self, wanted: &Range<u64>) -> io::Result<Vec<u8>> {
        let is_there = self.on_disk.start <= wanted.start && wanted.end <= self.on_disk.end;
        let file = self.file.as_mut().filter(|_| is_there);
        let file = file.ok_or(io::ErrorKind::UnexpectedEof)?;
        file.seek(SeekFrom::Start(wanted.start - self.on_disk.start))?;
        let mut bytes = vec![0; length_of(wanted)?];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

impl Made {
    fn new(
        system: &Path,
        from: Arc<dyn Bytes>,
        tables: Tables,
        features: Sum,
        uses: Vec<Use>,
        alone: bool,
    ) -> Self {
        Self {
            from,
            tables,
            features,
            uses,
            waited: Mutex::default(),
            alone,
            system: system.to_owned(),
            shown: RwLock::new(Shown::Not),
        }
    }

    /// What the layout is made of: another image or another order of the files has another one.
    fn source(&self) -> Sum {
        let both = [self.tables.sum, self.features].concat();
        Sha256::digest(&both).into()
    }

    fn open_layout(&self) -> io::Result<Layout<ShownFile>> {
        let file = File::open(beside(&self.system, LAYOUT))?;
        // SAFETY: the file is only ever replaced by another one under its name, and a new one has all its bytes by then.
        let shown = unsafe { ShownFile::of(&file) }?;
        Layout::open(shown, &self.source())
    }

    /// Writes the layout, and gives the names of the files for the disk. All of the image's names are in memory
    /// meanwhile, and what is written of them goes to a file as it is made.
    fn lay_out(&self) -> io::Result<Names> {
        let path = beside(&self.system, ".names");
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        let mut names = Names {
            file: None,
            path,
            on_disk: 0..0,
        };
        let mut out = BufWriter::new(file);
        let layout = comes::lay_out(&self.ahead()?, &self.places()?, &self.source(), &mut out)?;
        names.file = Some(out.into_inner().map_err(io::IntoInnerError::into_error)?);
        names.on_disk = layout.names();
        if self.open_layout().is_err() {
            let bytes = layout.into_bytes();
            replace_on_disk(&beside(&self.system, LAYOUT), &bytes, "layout-new")?;
        }
        Ok(names)
    }

    /// Asks the layout, which is made first where none is or it is broken. Nobody closes it meanwhile, so `asks` waits
    /// for no server.
    fn layout<T>(&self, asks: impl Fn(&Layout<ShownFile>) -> io::Result<T>) -> io::Result<T> {
        loop {
            match &*self.shown.read().unwrap_or_else(PoisonError::into_inner) {
                Shown::Is(layout) => return asks(layout),
                Shown::Never => {
                    return Err(io::Error::other("the distribution's files are closed"))
                }
                Shown::Not => {}
            }
            // Whoever comes meanwhile needs the same one, and who closes it does so after that.
            let mut now = self.shown.write().unwrap_or_else(PoisonError::into_inner);
            if matches!(*now, Shown::Not) {
                *now = Shown::Is(match self.open_layout() {
                    Ok(layout) => layout,
                    Err(_) => {
                        self.lay_out()?;
                        self.open_layout()?
                    }
                });
            }
        }
    }

    /// Gives `got` the parts `wanted`, counted from `before` on, none of which has names in it.
    fn files(&self, wanted: &[Range<u64>], before: usize, got: Taker<'_>) -> io::Result<()> {
        let mut done = 0;
        while done < wanted.len() {
            let rest = &wanted[done..];
            let rest = &rest[..comes::at_once(rest)];
            let plan = self.layout(|layout| layout.plan(rest))?;
            plan.get(&*self.from, before + done, got)?;
            done += rest.len();
        }
        Ok(())
    }

    /// Adds to `pieces`, which a start read, the rest of the files they are of. Which parts of a file a start reads is
    /// not the same each time: a program that has the letters of its language shown to it reads the pages of those that
    /// it prints. Where a piece has several files, the ones are meant that have most of it.
    fn whole_files(&self, pieces: &mut BTreeSet<u64>) -> io::Result<()> {
        for piece in std::mem::take(pieces) {
            pieces.insert(piece);
            let place = pieces::place(piece, u64::MAX);
            let files = self.layout(|layout| Ok(layout.along(place.clone())))?;
            let of_it = |file: &Range<u64>| {
                (file.end.min(place.end)).saturating_sub(file.start.max(place.start))
            };
            let most = files.iter().map(of_it).max().unwrap_or(0).min(PIECE / 2);
            let read = files.iter().filter(|file| of_it(file) >= most);
            for file in read.filter(|file| file.end - file.start <= LARGEST_READ) {
                pieces.extend(file.start / PIECE..file.end.div_ceil(PIECE));
            }
        }
        Ok(())
    }

    fn places(&self) -> io::Result<Places> {
        let list = std::fs::read(features_path(&self.system))?;
        if Sha256::digest(&list)[..] != self.features[..] {
            return Err(broken("the list of the distribution's features"));
        }
        Features::open(list)?.places()
    }

    fn ahead(&self) -> io::Result<Ahead> {
        let path = beside(&self.system, ".tables");
        let kept = std::fs::read(&path).ok();
        let kept = kept.filter(|kept| Sha256::digest(kept)[..] == self.tables.sum[..]);
        if let Some(mut beginning) = kept.filter(|kept| kept.len() > Ahead::BEGINNING) {
            let tables = beginning.split_off(Ahead::BEGINNING);
            let from = Arc::clone(&self.from);
            return Ok(Ahead::with(from, beginning, self.tables.at, tables));
        }
        let ahead = Ahead::of(Arc::clone(&self.from))?;
        if Tables::of(&ahead) != self.tables {
            return Err(broken("what the server gave of the distribution's image"));
        }
        let parts: Vec<_> = ahead.parts().map(|(_, part)| part).collect();
        if let Err(why) = replace_on_disk(&path, &parts.concat(), "new") {
            // They are asked for again the next time.
            eprintln!("dsl: {}: {why}", path.display());
        }
        Ok(ahead)
    }
}

impl Bytes for Made {
    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        let end = at.checked_add(into.len() as u64);
        let wanted = at..end.ok_or(io::ErrorKind::UnexpectedEof)?;
        self.read_each(&[wanted], &mut |_, bytes| {
            into.copy_from_slice(&bytes);
            Ok(())
        })
    }

    fn read_each(&self, wanted: &[Range<u64>], got: Taker<'_>) -> io::Result<()> {
        let from = self.layout(|layout| Ok(layout.names().start))?;
        // The disk has its names since it was made. One of them is asked for when the host's disk lost it.
        let mut names = None;
        let mut done = 0;
        for some in wanted.chunk_by(|one, next| (one.end > from) == (next.end > from)) {
            if some[0].end <= from {
                self.files(some, done, got)?;
            } else {
                let names = match &mut names {
                    Some(names) => names,
                    None => names.insert(self.lay_out()?),
                };
                for (number, one) in (done..).zip(some) {
                    got(number, names.take(one)?)?;
                }
            }
            done += some.len();
        }
        Ok(())
    }

    fn along(&self, part: Range<u64>) -> io::Result<Vec<Range<u64>>> {
        match self.alone {
            true => Ok(vec![part]),
            false => self.layout(|layout| Ok(layout.along(part.clone()))),
        }
    }

    fn more(&self, part: Range<u64>) -> io::Result<Vec<Range<u64>>> {
        let piece = part.start / PIECE;
        let mut waited = self.waited.lock().unwrap_or_else(PoisonError::into_inner);
        // The package of the program may be there whole, so that nobody waits for any of it.
        let begins = |(number, one): &(usize, &Use)| {
            one.pieces.binary_search(&piece).is_ok()
                && (*waited.entry(*number).or_insert(piece) != piece || one.by.contains(&piece))
        };
        let uses = self.uses.iter().enumerate().filter(begins);
        let pieces = uses.flat_map(|(_, one)| &one.pieces);
        Ok(pieces
            .map(|piece| piece * PIECE..(piece + 1) * PIECE)
            .collect())
    }

    fn rest(&self) {
        self.waited
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.from.rest();
    }

    fn close(&self) {
        *self.shown.write().unwrap_or_else(PoisonError::into_inner) = Shown::Never;
    }
}

/// How many bytes an install gets that comes this way.
pub fn download(way: &Way) -> u64 {
    let first = way
        .first()
        .map_or(way.list.first.len(), |first| first.len());
    first as u64 * PIECE
}

/// How much of the host's disk it needs.
pub fn room(way: &Way) -> u64 {
    download(way) + BESIDE
}

/// Makes the folder `system`, or goes on with one that an install which was cut off left, and gets what a
/// first start reads. `told` hears how many of how many pieces are there.
pub fn make(way: &Way, system: &Path, told: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    let path = system.join(SYSTEM_FILE);
    let known = way.list.sums.sum();
    let pieces = match Pieces::open(&path, &known) {
        Ok(pieces) => pieces,
        Err(_) => {
            match std::fs::remove_dir_all(system) {
                Err(why) if why.kind() != io::ErrorKind::NotFound => return Err(why),
                _ => own_folder::make(system)?,
            }
            Pieces::make(&path, way.list.sums.clone())?
        }
    };
    replace_on_disk(&features_path(system), &way.list.features, "new")?;
    let sum = Sha256::digest(&way.list.features).into();
    let from = Arc::clone(&way.from);
    let made = Made::new(
        system,
        from,
        way.list.tables,
        sum,
        way.list.uses.clone(),
        way.alone,
    );
    // The names of the files are made here and asked of nobody, and no start goes without them.
    let mut names = made.lay_out()?;
    let on_disk = names.on_disk.start / PIECE..pieces.count();
    for piece in on_disk.clone().filter(|&piece| !pieces.has(piece)) {
        pieces.put(piece, &names.take(&pieces::place(piece, pieces.length()))?)?;
    }
    drop(names);
    let mut first = way.first()?.into_iter().collect();
    if !way.alone {
        made.whole_files(&mut first)?;
    }
    let first: Vec<u64> = first.into_iter().collect();
    let (mut came, mut failed) = (0, None);
    pieces.bring(&first, &made, &mut |_, is_there| match is_there {
        Ok(()) => {
            came += 1;
            told(came, first.len() as u64);
        }
        Err(why) if failed.is_none() => {
            failed = Some(io::Error::new(why.kind(), why.to_string()));
        }
        Err(_) => {}
    });
    if let Some(why) = failed {
        return Err(why);
    }
    // The guest cannot start without them, so they do not go because nobody read them for long.
    let first: BTreeSet<u64> = first.iter().copied().chain(on_disk).collect();
    let first: Vec<u64> = first.into_iter().collect();
    pieces.keep(&first, true)?;
    pieces.sync()?;
    let from = format!(
        "url {}\nsize {}\n{}features {}\nlist {}\nfirst {}\n{}{}",
        way.image.url,
        way.image.size,
        way.list.tables.line(),
        hex(&sum),
        hex(&known),
        runs(&first),
        (way.list.uses.iter()).map(Use::line).collect::<String>(),
        if way.alone { "alone yes\n" } else { "" }
    );
    replace_on_disk(&from_path(system), from.as_bytes(), "new")
}

/// What the file `system.erofs.from` says.
struct Record {
    url: String,
    size: u64,
    tables: Tables,
    features: Sum,
    list: Sum,
    /// What a first start reads.
    first: String,
    uses: Vec<Use>,
    alone: bool,
}

impl Record {
    /// `None` for a distribution that is there whole.
    fn read(system: &Path) -> io::Result<Option<Self>> {
        let text = match std::fs::read_to_string(from_path(system)) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(None),
            text => text?,
        };
        let read = || {
            Some(Self {
                url: said(&text, "url")?.to_owned(),
                size: said(&text, "size")?.parse().ok()?,
                tables: Tables::read(&text)?,
                features: said(&text, "features").and_then(sum_of_hex)?,
                list: said(&text, "list").and_then(sum_of_hex)?,
                first: said(&text, "first")?.to_owned(),
                // The list, which vouches for each piece, says how many there are.
                uses: Use::read_all(&text, u64::MAX)?,
                alone: said(&text, "alone").is_some(),
            })
        };
        let broken = || broken("what says where the distribution comes from");
        read().map(Some).ok_or_else(broken)
    }

    fn made(&self, system: &Path, remote: Remotes<'_>) -> Made {
        let from = remote(&self.url, self.size);
        Made::new(
            system,
            from,
            self.tables,
            self.features,
            self.uses.clone(),
            self.alone,
        )
    }
}

/// Has what an address holds, of so many bytes.
type Remotes<'a> = &'a dyn Fn(&str, u64) -> Arc<dyn Bytes>;

/// What brings the pieces of the distribution whose folder of the system is `system`, or `None` for one
/// that is there whole.
pub fn bringing(system: &Path) -> io::Result<Option<Arc<Bringing>>> {
    bringing_from(system, &fetch::remote, reconnects)
}

fn bringing_from(
    system: &Path,
    remote: Remotes<'_>,
    reconnects: impl FnOnce() -> io::Result<Reconnects>,
) -> io::Result<Option<Arc<Bringing>>> {
    let Some(record) = Record::read(system)? else {
        return Ok(None);
    };
    let pieces = Pieces::open(&system.join(SYSTEM_FILE), &record.list)?;
    let from = record.made(system, remote);
    let by = Bringing::with_connection(Arc::new(pieces), Arc::new(from), reconnects()?);
    if beside(system, SAYS).exists() {
        let features = features_of(system)?;
        by.on_stream(move |went| {
            let ms = |time: std::time::Duration| time.as_millis();
            eprintln!(
                "dsl: pieces: {} waited for, the first {} of {}, {} joined, {} of {} came, {} streams beside; first \
                 after {} ms, answered {} ms, all {} ms, of it compared and written {} ms; unpacked so far {} ms, \
                 laid out so far {} ms",
                went.waited,
                went.first_waited.map(|piece| piece.to_string()).unwrap_or_default(),
                feature_of(&features, went.first_waited).unwrap_or_default(),
                went.joined,
                went.came,
                went.pieces,
                went.beside,
                ms(went.first),
                ms(went.answered),
                ms(went.whole),
                ms(went.put),
                ms(comes::unpack_took()),
                ms(comes::lay_took())
            );
        });
    }
    by.on_came({
        let system = system.to_owned();
        move || tell_changed(&system)
    });
    Ok(Some(by))
}

fn feature_of(features: &Features<Mutex<File>>, piece: Option<u64>) -> Option<String> {
    let feature = features.find(piece?).ok()??;
    Some(features.get(feature).ok()?.name)
}

/// The pieces, and where they come from, for who has the files while nobody else does.
pub(crate) fn own(
    system: &Path,
    remote: Remotes<'_>,
) -> io::Result<Option<(Pieces, Arc<dyn Bytes>)>> {
    let Some(record) = Record::read(system)? else {
        return Ok(None);
    };
    let pieces = Pieces::open(&system.join(SYSTEM_FILE), &record.list)?;
    Ok(Some((pieces, Arc::new(record.made(system, remote)))))
}

/// The features of the distribution as its files say now, also while somebody else has them.
pub fn book(system: &Path) -> io::Result<Option<Book>> {
    let Some(record) = Record::read(system)? else {
        return Ok(None);
    };
    let path = system.join(SYSTEM_FILE);
    let length = std::fs::metadata(&path)?.len();
    let count = pieces::count(length);
    let mut first = Here::none(count);
    let runs = read_runs(&record.first, count);
    let broken = || broken("what says where the distribution comes from");
    for piece in runs.ok_or_else(broken)? {
        first.set(piece, true);
    }
    let list = Features::open(std::fs::read(features_path(system))?)?;
    let uses = match std::fs::read(uses_path(system)) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => Vec::new(),
        uses => uses?,
    };
    let both = Pieces::look(&path, length)?;
    Book::open(&list, both, first, &uses, length).map(Some)
}

/// Whether all of the distribution's system is to be there and stay, for use without a connection.
pub fn keeps_all(system: &Path) -> bool {
    let path = system.join(SYSTEM_FILE);
    let length = std::fs::metadata(&path).map(|about| about.len());
    length.is_ok_and(|length| Pieces::looks_all_kept(&path, length).unwrap_or(false))
}

/// When each feature was used.
pub(crate) fn uses_path(system: &Path) -> PathBuf {
    beside(system, ".uses")
}

/// Replaces a file beside the disk that says nothing, for whoever follows the folder to look anew: what is
/// there is written into files that stay, which a folder's watch does not hear.
pub(crate) fn tell_changed(system: &Path) {
    let changed = beside(system, ".changed");
    if let Err(why) = replace(&changed, b"", "changed-new") {
        eprintln!("dsl: {}: {why}", changed.display());
    }
}

/// The features that `pieces` are of.
pub(crate) fn features_with(system: &Path, pieces: &[u64]) -> io::Result<BTreeSet<u32>> {
    let list = Features::open(std::fs::read(features_path(system))?)?;
    let mut found = BTreeSet::new();
    for &piece in pieces {
        found.extend(list.find(piece)?);
    }
    Ok(found)
}

/// Whether the distribution whose folder of the system is `system` comes in pieces.
pub fn is_in_pieces(system: &Path) -> bool {
    from_path(system).exists()
}

/// Whether a distribution may come in pieces to this computer, or one of `ids` does: then the service hears
/// what their users install.
pub fn may_come(state: &Path, ids: &[String]) -> bool {
    IS_ON || (ids.iter()).any(|id| is_in_pieces(&crate::layout::system(state, id)))
}

/// Keeps the features of the system that are for what the user installed, and has those come of which nothing
/// is there. The user's are the packages named, and each that the publisher's image does not have: who
/// installed it wants what it needs. One that the user removed there goes from here too. `by` brings the pieces
/// of the folder `system`, and this waits for what it says.
pub fn user_installed(system: &Path, by: &Arc<Bringing>, installed: &Installed) -> io::Result<()> {
    let list = features_of(system)?;
    let mut features = BTreeMap::new();
    for number in 0..list.count() {
        let feature = list.get(number)?;
        features.insert(feature.name, feature.pieces);
    }
    let packages: BTreeMap<&str, _> = (installed.packages.iter())
        .map(|one| (one.name.as_str(), &one.needs))
        .collect();
    let named = installed.named.iter().map(String::as_str);
    let own = (packages.keys().copied()).filter(|name| !features.contains_key(*name));
    // Why each is the user's: they named it, or something of their own needs it.
    let by_name: BTreeSet<&str> = named.clone().collect();
    let by_need: BTreeSet<&str> = (own.clone())
        .filter_map(|name| packages.get(name))
        .flat_map(|needs| needs.iter().map(String::as_str))
        .collect();
    let mut left: Vec<&str> = named.chain(own).collect();
    let (mut chosen, mut kept) = (BTreeSet::new(), Vec::new());
    let here = by.pieces().here();
    let mut absent = Vec::new();
    while let Some(name) = left.pop() {
        let Some(needs) = packages.get(name).filter(|_| chosen.insert(name)) else {
            continue;
        };
        left.extend(needs.iter().map(String::as_str));
        if let Some(pieces) = features.get(name) {
            kept.extend(pieces.clone());
            if !pieces.clone().any(|piece| here.has(piece)) {
                absent.extend(pieces.clone());
            }
        }
    }
    by.pieces().keep(&kept, true)?;
    tell_changed(system);
    by.have(absent.into_iter());
    if packages.is_empty() {
        // dpkg's list could not be read, which is no removal of everything.
        return Ok(());
    }
    let read =
        || book(system)?.ok_or_else(|| broken("what says where the distribution comes from"));
    let book = read()?;
    let all: BTreeSet<u32> = (0..book.count()).collect();
    let numbers: BTreeMap<&str, u32> = (all.iter())
        .map(|&one| (&*book.feature(one).name, one))
        .collect();
    let number = |name: &&str| numbers.get(*name).copied();
    let of =
        |names: &BTreeSet<&str>| -> BTreeSet<u32> { names.iter().filter_map(number).collect() };
    let (by_name, by_need) = (of(&by_name), of(&by_need));
    let is_gone = |one: &u32| !packages.contains_key(&*book.feature(*one).name);
    let mut free: BTreeSet<u32> = all.iter().copied().filter(is_gone).collect();
    let tell = || tell_changed(system);
    dsx_files::feature_store::write_uses_of(&uses_path(system), &tell, &all, |one, its| {
        let mut roots = if free.contains(&one) {
            0
        } else {
            its.roots & NAMED
        };
        if by_name.contains(&one) {
            roots |= NAMED;
        }
        if by_need.contains(&one) {
            roots |= NEEDED;
        }
        std::mem::replace(&mut its.roots, roots) != roots
    })?;
    let gone = book.pieces(&free);
    // What was only for one that went goes by itself from now on.
    free.extend(read()?.kept_for_nothing());
    by.pieces().keep(&book.all_pieces(&free), false)?;
    if gone.is_empty() {
        return Ok(());
    }
    by.leave(&gone, true).map(drop)
}

/// What a line begins with of a file of which only the ends are kept.
const HEAD: &str = "ends of ";

/// Who changes what a start may run holds it.
static STARTS: Mutex<()> = Mutex::new(());

/// The pieces that a start may read and that are not there.
pub(crate) fn not_here_to_start(system: &Path, by: &Bringing) -> io::Result<Vec<u64>> {
    let Some(record) = Record::read(system)? else {
        return Ok(Vec::new());
    };
    let mut first = read_runs(&record.first, by.pieces().count())
        .ok_or_else(|| broken("what says where the distribution comes from"))?;
    first.retain(|&piece| !by.pieces().has(piece));
    Ok(first)
}

/// Keeps what of the system is in the files of `starts`, which a start may run, and `used`, which one read. They are of
/// what the distribution starts with from now on, and never go. Returns once all of it is there, however long the
/// computer has no connection.
pub(crate) fn may_start(
    system: &Path,
    by: &Arc<Bringing>,
    starts: &Starts,
    used: BTreeSet<u64>,
) -> io::Result<()> {
    let absent = {
        let _one = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
        let path = beside(system, ".starts");
        let known = match std::fs::read_to_string(&path) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => String::new(),
            known => known?,
        };
        let mut known: BTreeSet<&str> = known.lines().collect();
        // A file of which only the ends are kept is another line than one that is whole.
        let heads = starts.heads.iter().map(|file| format!("{HEAD}{file}"));
        let all: Vec<String> = heads.chain(starts.files.iter().cloned()).collect();
        let new: BTreeSet<&str> = (all.iter().map(String::as_str))
            .filter(|file| !file.contains('\n') && !known.contains(file))
            .collect();
        let record = Record::read(system)?;
        let record = record.ok_or_else(|| broken("what says where the distribution comes from"))?;
        if record.alone {
            // It is there to find out what a first start itself reads.
            return Ok(());
        }
        let mut pieces = used;
        let made = record.made(system, &fetch::remote);
        made.whole_files(&mut pieces)?;
        if !new.is_empty() {
            // The disk itself says where they are, once all of its names are there.
            let names = made.layout(|layout| Ok(layout.names().start))? / PIECE;
            let names = (names..by.pieces().count()).chain([0]);
            let lost: Vec<u64> = names.filter(|&piece| !by.pieces().has(piece)).collect();
            by.get_now(&lost)?;
            let disk = Mutex::new(File::open(system.join(SYSTEM_FILE))?);
            let says = beside(system, SAYS).exists();
            for line in &new {
                let head = line.strip_prefix(HEAD);
                let file = head.unwrap_or(line);
                let Some(data) = erofs::data_of(&disk, file.as_bytes())? else {
                    continue;
                };
                let its = data.start / PIECE..data.end.div_ceil(PIECE);
                if head.is_some() {
                    pieces.extend([its.start, its.end - 1]);
                    continue;
                }
                if says {
                    eprintln!(
                        "dsl: a start may run {file}: {} pieces",
                        its.end - its.start
                    );
                }
                pieces.extend(its);
            }
        }
        let absent = add_first(system, by, &pieces)?;
        if !new.is_empty() {
            // Last: whoever asks again after a crash has them looked for again.
            known.extend(new);
            let text: Vec<&str> = known.into_iter().collect();
            replace(&path, text.join("\n").as_bytes(), "starts-new")?;
        }
        absent
    };
    if !absent.is_empty() {
        by.have_all(&absent)?;
        tell_changed(system);
    }
    Ok(())
}

/// Adds pieces to those that a start reads, and gives all of these that are not there.
fn add_first(system: &Path, by: &Bringing, pieces: &BTreeSet<u64>) -> io::Result<Vec<u64>> {
    let text = std::fs::read_to_string(from_path(system))?;
    let count = by.pieces().count();
    let first = said(&text, "first").and_then(|first| read_runs(first, count));
    let first = first.ok_or_else(|| broken("what says where the distribution comes from"))?;
    let mut all: BTreeSet<u64> = first.iter().copied().collect();
    let before = all.len();
    all.extend(pieces.iter().filter(|&&piece| piece < count));
    let all: Vec<u64> = all.into_iter().collect();
    if all.len() > before {
        by.pieces().keep(&all, true)?;
        let lines = text.lines().map(|line| match line.starts_with("first ") {
            true => format!("first {}\n", runs(&all)),
            false => format!("{line}\n"),
        });
        replace_on_disk(
            &from_path(system),
            lines.collect::<String>().as_bytes(),
            "from-new",
        )?;
    }
    Ok(all
        .into_iter()
        .filter(|&piece| !by.pieces().has(piece))
        .collect())
}

/// How the host says whether this computer has a connection.
pub(crate) fn reconnects() -> io::Result<Reconnects> {
    Ok(dsx_api::web::reconnects(&host_user()?))
}

/// The user's identifier on the host, by whose settings the host is asked. Unix's hosts ask by the session.
pub fn host_user() -> io::Result<String> {
    #[cfg(windows)]
    let user = dsx_base::user::current_user_sid()?;
    #[cfg(not(windows))]
    let user = String::new();
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distros::{pins, OFFERED};
    use crate::image::squashfs::tests::{of_files, sample_of};
    use dsl_integration_protocol::Package;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A server that counts what it is asked, and fails from a number on.
    struct Server(Vec<u8>, AtomicUsize, usize);

    impl Bytes for Server {
        fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
            if self.1.fetch_add(1, Ordering::SeqCst) >= self.2 {
                return Err(io::ErrorKind::NetworkUnreachable.into());
            }
            self.0.read(at, into)
        }
    }

    fn server(fails: usize) -> Arc<Server> {
        Arc::new(Server(sample_of(true).0, AtomicUsize::new(0), fails))
    }

    fn way_of(server: &Arc<Server>) -> Way {
        let image = Image {
            sha256: "ab".repeat(32),
            size: server.0.len() as u64,
            url: "https://dsl.invalid/image".into(),
        };
        let whole = Arc::new(server.0.clone());
        let mut list = List::of(image.sha256.clone(), whole).unwrap();
        list.first = vec![0];
        Way {
            image,
            list,
            from: Arc::clone(server) as _,
            alone: false,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dsl-pieces-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn x_fr36_the_images_are_of_distributions_that_dsl_offers() {
        let lines: Vec<_> = IMAGES.lines().filter(|it| !it.starts_with('#')).collect();
        let found: Vec<_> = pins().iter().filter_map(image).collect();
        assert_eq!(lines.len(), found.len(), "each line is read, and of a pin");
        for image in found {
            assert!(sum_of_hex(&image.sha256).is_some() && image.size > 100_000_000);
            assert!(image.url.starts_with("https://") && image.url.ends_with(".squashfs"));
        }
        assert!(OFFERED.iter().any(|one| one.default));
    }

    #[test]
    fn x_fr36_nothing_comes_in_pieces_until_it_is_turned_on() {
        let pin = &pins()[0];
        assert!(way(pin, Path::new("nowhere")).is_none());
    }

    #[test]
    fn x_fr36_a_list_is_read_as_it_was_written_and_a_broken_one_is_none() {
        let mut list = way_of(&server(0)).list;
        assert_eq!(List::read(&list.bytes()).unwrap(), list);
        list.first.clear();
        list.uses = vec![Use {
            by: 0..1,
            pieces: vec![0],
        }];
        let bytes = list.bytes();
        assert_eq!(List::read(&bytes).unwrap(), list);
        let last = bytes.len() - 1;
        for at in [0, last] {
            let mut broken = bytes.clone();
            broken[at] ^= 1;
            assert!(List::read(&broken).is_err(), "{at}");
        }
        // A piece that the disk does not have.
        list.first = vec![list.sums.count()];
        assert!(List::read(&list.bytes()).is_err());
    }

    #[test]
    fn x_fr36_the_disk_is_the_same_by_its_layout_and_has_its_names_without_the_server() {
        let system = scratch("layout").join("system");
        let whole = server(usize::MAX);
        let way = way_of(&whole);
        make(&way, &system, &mut |_, _| ()).unwrap();
        let places = Features::open(way.list.features.clone()).unwrap();
        let places = places.places().unwrap();
        let ahead = Ahead::of(Arc::clone(&way.from)).unwrap();
        let disk = Disk::of(ahead, Some(&places)).unwrap();
        let length = disk.length();
        let parts: Vec<_> = (0..pieces::count(length))
            .map(|piece| pieces::place(piece, length))
            .collect();
        let read = |from: &Arc<Server>| {
            let record = Record::read(&system).unwrap().unwrap();
            let remote = |_: &str, _| -> Arc<dyn Bytes> { Arc::clone(from) as _ };
            let made = record.made(&system, &remote);
            for part in &parts {
                assert_eq!(made.along(part.clone())?, disk.along(part.clone()).unwrap());
            }
            let mut got = Vec::new();
            made.read_each(&parts, &mut |index, bytes| {
                assert_eq!(index, got.len());
                got.push(bytes);
                Ok(())
            })?;
            made.close();
            assert!(made.along(parts[0].clone()).is_err());
            io::Result::Ok(got)
        };
        let want: Vec<_> = (parts.iter())
            .map(|part| {
                disk.take(part.start, (part.end - part.start) as usize)
                    .unwrap()
            })
            .collect();
        assert!(read(&whole).unwrap() == want);
        // One that was written in part, one of another image, and none: each is made again.
        let layout = beside(&system, LAYOUT);
        let good = std::fs::read(&layout).unwrap();
        let mut other = good.clone();
        other[20] ^= 1;
        for bad in [&good[..good.len() / 2], &other, &[]] {
            std::fs::write(&layout, bad).unwrap();
            assert!(read(&whole).unwrap() == want);
            assert!(std::fs::read(&layout).unwrap() == good);
        }
        assert!(!beside(&system, ".names").exists());
        // The names are on the disk, and are had again without anybody.
        let away = server(0);
        let record = Record::read(&system).unwrap().unwrap();
        let pieces = Pieces::open(&system.join(SYSTEM_FILE), &record.list).unwrap();
        let names = places.end / PIECE..pieces.count();
        assert!(!names.is_empty());
        let remote = |_: &str, _| -> Arc<dyn Bytes> { Arc::clone(&away) as _ };
        let made = record.made(&system, &remote);
        for piece in names {
            assert!(pieces.has(piece) && pieces.kept().has(piece) && pieces.check(piece).unwrap());
            let part = &parts[piece as usize];
            let again = made.take(part.start, (part.end - part.start) as usize);
            assert!(again.unwrap() == want[piece as usize]);
        }
        assert_eq!(away.1.load(Ordering::SeqCst), 0);
        drop((made, pieces));
        std::fs::remove_dir_all(system.parent().unwrap()).unwrap();
    }

    #[test]
    fn x_fr36_what_a_known_program_reads_comes_with_its_first_piece_and_with_nothing_else() {
        let system = scratch("uses").join("system");
        let mut way = way_of(&server(usize::MAX));
        let features = Features::open(way.list.features.clone()).unwrap();
        assert_eq!(Use::of(Vec::new(), &features).unwrap(), None);
        way.list.uses = vec![Use {
            by: 3..9,
            pieces: vec![1, 4, 5, 12],
        }];
        make(&way, &system, &mut |_, _| ()).unwrap();
        let made = |piece: u64| {
            let record = Record::read(&system).unwrap().unwrap();
            let remote = |_: &str, _| -> Arc<dyn Bytes> { server(0) as _ };
            let more = record
                .made(&system, &remote)
                .more(pieces::place(piece, u64::MAX));
            let more = more.unwrap().into_iter();
            more.map(|part| part.start / PIECE).collect::<Vec<_>>()
        };
        assert_eq!(made(4), [1, 4, 5, 12]);
        // One that others read too, one of the same package that it does not read, and one of neither.
        for other in [1, 12, 3, 20] {
            assert_eq!(made(other), Vec::<u64>::new(), "{other}");
        }
        // Two that others read too are of this program, until one ended.
        let record = Record::read(&system).unwrap().unwrap();
        let remote = |_: &str, _| -> Arc<dyn Bytes> { server(0) as _ };
        let all = record.made(&system, &remote);
        let more = |piece: u64| all.more(pieces::place(piece, u64::MAX)).unwrap().len();
        assert_eq!([more(1), more(1), more(12)], [0, 0, 4]);
        all.rest();
        assert_eq!(more(12), 0);
        std::fs::remove_dir_all(system.parent().unwrap()).unwrap();
    }

    #[test]
    fn x_fr36_an_install_that_was_cut_off_goes_on_and_a_start_needs_no_connection() {
        let system = scratch("made").join("system");
        // The tables come, and the first block does not.
        let cut = server(2);
        let why = make(&way_of(&cut), &system, &mut |_, _| ()).unwrap_err();
        assert_eq!(why.kind(), io::ErrorKind::NetworkUnreachable);
        assert!(!from_path(&system).exists());

        let whole = server(usize::MAX);
        let mut told = Vec::new();
        make(&way_of(&whole), &system, &mut |came, all| {
            told.push((came, all))
        })
        .unwrap();
        assert_eq!(told, [(1, 1)]);
        let asked = whole.1.load(Ordering::SeqCst);
        // Once more has all of it.
        make(&way_of(&whole), &system, &mut |_, _| ()).unwrap();
        assert_eq!(whole.1.load(Ordering::SeqCst), asked);

        let away = server(0);
        let remote = |url: &str, size: u64| -> Arc<dyn Bytes> {
            assert_eq!(
                (url, size),
                ("https://dsl.invalid/image", away.0.len() as u64)
            );
            Arc::clone(&away) as _
        };
        let nobody: Reconnects = Box::new(|_| Ok(Box::new(())));
        let by = bringing_from(&system, &remote, || Ok(nobody)).unwrap();
        assert!(by.is_some());
        assert_eq!(away.1.load(Ordering::SeqCst), 0);
        drop(by);
        std::fs::remove_dir_all(system.parent().unwrap()).unwrap();
    }

    #[test]
    fn x_fr37_a_start_has_all_of_a_file_that_it_read_a_part_of() {
        let some = |pieces: u64| vec![7; (pieces * PIECE) as usize];
        // Its last piece has a little of it, and the beginning of the next one.
        let locale = vec![7; 2 * PIECE as usize + 9000];
        let huge = some(LARGEST_READ / PIECE + 1);
        let image = of_files(&[
            ("a", &locale),
            ("b", &some(3)),
            ("c", &some(2)),
            ("d", &huge),
        ]);
        let mut way = way_of(&Arc::new(Server(image, AtomicUsize::new(0), usize::MAX)));
        // The first block of the disk is before all files, so each begins a little after a piece does.
        let mut read = |first: Vec<u64>| {
            way.list.first = first;
            let system = scratch("part").join("system");
            make(&way, &system, &mut |_, _| ()).unwrap();
            let record = Record::read(&system).unwrap().unwrap();
            let pieces = Pieces::open(&system.join(SYSTEM_FILE), &record.list).unwrap();
            let files = Features::open(way.list.features.clone()).unwrap();
            let end = files.places().unwrap().end / PIECE;
            let kept: Vec<u64> = (0..end).filter(|&piece| pieces.kept().has(piece)).collect();
            assert!(kept.iter().all(|&piece| pieces.has(piece)));
            drop(pieces);
            std::fs::remove_dir_all(system.parent().unwrap()).unwrap();
            kept
        };
        assert_eq!(read(vec![0]), [0, 1, 2]);
        assert_eq!(read(vec![1]), [0, 1, 2]);
        // Most of the piece where the first ends is the second's.
        assert_eq!(read(vec![2]), [2, 3, 4, 5]);
        // Of one that is too large only what was read.
        assert_eq!(read(vec![20]), [20]);
    }

    #[test]
    fn x_fr37_the_rules_of_all_time_zones_are_there_from_the_install_on() {
        let status = b"Package: tzdata\nStatus: install ok installed\n\n\
                       Package: other\nStatus: install ok installed\n";
        let image = of_files(&[
            ("other", b"o"),
            ("zone", b"z"),
            ("var/lib/dpkg/info/other.list", b"/other\n"),
            ("var/lib/dpkg/info/tzdata.list", b"/zone\n"),
            ("var/lib/dpkg/status", status),
        ]);
        let mut way = way_of(&Arc::new(Server(image, AtomicUsize::new(0), usize::MAX)));
        way.list.first.clear();
        let features = Features::open(way.list.features.clone()).unwrap();
        let all = (0..features.count()).map(|one| features.get(one).unwrap());
        let zones: Vec<_> = all.filter(|one| one.name == TIME_ZONES).collect();
        assert_eq!(zones.len(), 1);
        let wanted: Vec<u64> = zones[0].pieces.clone().collect();
        assert!(!wanted.is_empty());
        assert_eq!(way.first().unwrap(), wanted);
        assert_eq!(room(&way), wanted.len() as u64 * PIECE + BESIDE);
        let system = scratch("zones").join("system");
        make(&way, &system, &mut |_, _| ()).unwrap();
        let record = Record::read(&system).unwrap().unwrap();
        let pieces = Pieces::open(&system.join(SYSTEM_FILE), &record.list).unwrap();
        for piece in wanted {
            assert!(pieces.has(piece) && pieces.kept().has(piece));
        }
        drop(pieces);
        // A run that finds out what a start reads has nothing else.
        way.alone = true;
        assert_eq!(way.first().unwrap(), Vec::<u64>::new());
        std::fs::remove_dir_all(system.parent().unwrap()).unwrap();
    }

    #[test]
    fn x_fr38_what_the_user_installed_keeps_what_it_is_for_and_nothing_else_is_kept() {
        let status = b"Package: base\nStatus: install ok installed\n\n\
                       Package: other\nStatus: install ok installed\n\n\
                       Package: tool\nStatus: install ok installed\nDepends: base\n";
        let list = |name: &str| format!("var/lib/dpkg/info/{name}.list");
        let image = of_files(&[
            ("base", b"b"),
            ("other", b"o"),
            ("tool", b"t"),
            (&list("base"), b"/base\n"),
            (&list("other"), b"/other\n"),
            (&list("tool"), b"/tool\n"),
            ("var/lib/dpkg/status", status),
        ]);
        let server = Arc::new(Server(image, AtomicUsize::new(0), usize::MAX));
        let mut way = way_of(&server);
        way.list.first.clear();
        let system = scratch("kept").join("system");
        make(&way, &system, &mut |_, _| ()).unwrap();
        let remote = |_: &str, _| -> Arc<dyn Bytes> { Arc::clone(&server) as _ };
        let nobody: Reconnects = Box::new(|_| Ok(Box::new(())));
        let by = bringing_from(&system, &remote, || Ok(nobody));
        let by = by.unwrap().unwrap();
        let kept = || {
            (1..4)
                .filter(|&it| by.pieces().kept().has(it))
                .collect::<Vec<_>>()
        };
        let package = |name: &str, needs: &[&str]| Package {
            name: name.into(),
            needs: needs.iter().map(|&it| it.to_owned()).collect(),
        };
        let mut installed = Installed {
            distribution: "ubuntu".into(),
            named: Vec::new(),
            packages: vec![
                package("base", &[]),
                package("other", &[]),
                package("tool", &["base"]),
            ],
        };
        // As after an upgrade of what is there: nobody chose anything.
        user_installed(&system, &by, &installed).unwrap();
        assert_eq!(kept(), Vec::<u64>::new());
        // One of the user's own needs a feature.
        installed.packages.push(package("own", &["base"]));
        user_installed(&system, &by, &installed).unwrap();
        assert_eq!(kept(), [1]);
        // One is named that was there already, with what it needs.
        installed.packages.pop();
        installed.named = vec!["tool".into(), "nothing".into()];
        user_installed(&system, &by, &installed).unwrap();
        assert_eq!(kept(), [1, 3]);
        drop(by);
        // A piece may still be on its way.
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    #[test]
    fn x_fr38_the_settings_app_is_told_of_the_features_and_of_each_change() {
        use crate::layout;
        let server = server(usize::MAX);
        let state = scratch("app");
        let id = "ubuntu-24.04";
        let system = layout::system(&state, id);
        std::fs::create_dir_all(layout::distribution(&state, id)).unwrap();
        std::fs::write(layout::installed(&state), format!("{id}\n")).unwrap();
        make(&way_of(&server), &system, &mut |_, _| ()).unwrap();
        let shown = || {
            let all = crate::settings::once(&state);
            let all: serde_json::Value = serde_json::from_str(&all).unwrap();
            all["instances"][0]["features"].clone()
        };
        let features = shown();
        assert!(features["always"].as_u64().unwrap() > 0);
        let of_option = |at: usize| {
            let one = &features["options"][at];
            (one["name"].clone(), one["value"].clone())
        };
        assert_eq!(of_option(0), ("unused-features".into(), "on".into()));
        assert_eq!(of_option(1), ("days-once".into(), "7".into()));
        assert_eq!(of_option(2), ("days-often".into(), "30".into()));
        assert_eq!(features["offline"]["on"], false);
        assert!(features["offline"]["here"].as_u64() <= features["offline"]["whole"].as_u64());

        let (tells, told) = std::sync::mpsc::channel();
        let watch = dsx_files::folder_watch::FolderWatch::new(vec![system.clone()], move || {
            let _ = tells.send(());
        });
        let watch = watch.unwrap();
        // Once as it begins, and once more for the change.
        told.recv().unwrap();
        tell_changed(&system);
        told.recv().unwrap();
        drop(watch);

        // One that is there whole has none.
        std::fs::remove_file(from_path(&system)).unwrap();
        assert!(shown().is_null());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr36_a_distribution_that_is_there_whole_has_nobody_bring_it() {
        let system = scratch("whole");
        std::fs::write(system.join(SYSTEM_FILE), b"all of it").unwrap();
        assert!(bringing(&system).unwrap().is_none());
        std::fs::remove_dir_all(system).unwrap();
    }
}
