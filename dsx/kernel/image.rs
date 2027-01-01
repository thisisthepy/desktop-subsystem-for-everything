//! The kernel's image: an ELF file of position independent code of x86-64 or ARM64.
//!
//! The image says which parts of the file go where, counted from address 0, and lists the
//! places that hold an address and so depend on where the image ends up. [`Image::parse`]
//! checks the file, and [`Image::place`] copies it into memory the caller has for it and
//! fills those places in. Nothing here asks the host for memory or runs the image, so it
//! reads any file without trusting it: a file that is cut short or lies about its sizes is
//! an error, never a panic and never a write outside the caller's memory.

use std::fmt;

const PAGE: u64 = 4096;

const HEADER_SIZE: usize = 64;
const SEGMENT_SIZE: usize = 56;
const DYNAMIC_SIZE: usize = 16;
const RELOCATION_SIZE: usize = 24;

const CLASS_64: u8 = 2;
const LITTLE_ENDIAN: u8 = 1;
const TYPE_POSITION_INDEPENDENT: u16 = 3;
const MACHINE_X86_64: u16 = 62;
const MACHINE_AARCH64: u16 = 183;

const SEGMENT_LOAD: u32 = 1;
const SEGMENT_DYNAMIC: u32 = 2;
const SEGMENT_NOTE: u32 = 4;

/// The note in which the kernel says what the start of its memory is a multiple of.
const NOTE_NAME: &[u8] = b"DSX\0";
const NOTE_BLOCK: u32 = 1;
const NOTE_STACKS: u32 = 2;
const NOTE_BRANCHES: u32 = 3;

const DYNAMIC_END: u64 = 0;
const DYNAMIC_RELOCATIONS: u64 = 7;
const DYNAMIC_RELOCATIONS_SIZE: u64 = 8;
const DYNAMIC_RELOCATION_SIZE: u64 = 9;

/// The one kind of relocation a position independent image needs when all its symbols are
/// its own: the place holds the image's address plus a constant. Each processor numbers it
/// otherwise.
const RELOCATION_RELATIVE_X86_64: u32 = 8;
const RELOCATION_RELATIVE_AARCH64: u32 = 1027;

/// The processor whose code an image is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Machine {
    X86_64,
    Aarch64,
}

impl Machine {
    /// The processor this program runs on, whose code alone it can enter.
    #[cfg(target_arch = "x86_64")]
    pub const HOST: Option<Machine> = Some(Machine::X86_64);
    #[cfg(target_arch = "aarch64")]
    pub const HOST: Option<Machine> = Some(Machine::Aarch64);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    pub const HOST: Option<Machine> = None;

    /// What the processor numbers the relocation of "the image's address plus a constant".
    fn relative(self) -> u32 {
        match self {
            Machine::X86_64 => RELOCATION_RELATIVE_X86_64,
            Machine::Aarch64 => RELOCATION_RELATIVE_AARCH64,
        }
    }
}

impl fmt::Display for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Machine::X86_64 => "x86-64",
            Machine::Aarch64 => "ARM64",
        })
    }
}

/// Why a file is not a kernel image this host can place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    /// The file ends before something it says it has.
    Truncated(&'static str),
    /// The file is not an ELF file of position independent x86-64 or ARM64 code.
    NotAnImage(&'static str),
    /// A part of the image lies outside the image's own span, or two sizes disagree.
    OutOfBounds(&'static str),
    /// The image needs a kind of relocation other than "this address plus a constant".
    Relocation(u32),
    /// The image is code of another processor than the host's.
    Processor(Machine),
    /// The image does not say what its memory must begin at a multiple of ([`Image::block`]).
    NoBlock,
    /// The words of the kernel's stacks are not where the host reads them.
    Stacks(Stacks),
    /// The image has no set of branches of this kind ([`Image::uses_branches`]).
    Branches(u32),
    /// The memory given to [`Image::place`] is smaller than [`Image::span`].
    TooSmall { needed: usize, given: usize },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::Truncated(what) => {
                write!(f, "the kernel image ends before its {what}")
            }
            ImageError::NotAnImage(why) => {
                write!(f, "the file is not a kernel image: {why}")
            }
            ImageError::OutOfBounds(what) => {
                write!(f, "the kernel image's {what} lies outside the image")
            }
            ImageError::Relocation(kind) => write!(
                f,
                "the kernel image has a relocation of kind {kind}, and only the image's address \
                 plus a constant can be applied"
            ),
            ImageError::Processor(machine) => write!(
                f,
                "the kernel image is {machine} code, which this host's processor does not run"
            ),
            ImageError::NoBlock => f.write_str(
                "this kernel image does not say what its memory must begin at a multiple of: it \
                 was built before the kernel said so, and in memory that begins elsewhere it \
                 writes to wrong places of its disks. Build the kernel again",
            ),
            ImageError::Stacks(said) => write!(
                f,
                "this kernel image says that its stacks are {} bytes, {} after a multiple of that, \
                 with the word for interrupts {} and the one for the processor {} below their end, \
                 and this host reads other places",
                said.size, said.after, said.interrupts_on, said.processor
            ),
            ImageError::Branches(kind) => write!(
                f,
                "the kernel image has no way to branch of kind {kind}, which it needs on this \
                 computer's processor. Build the kernel again"
            ),
            ImageError::TooSmall { needed, given } => write!(
                f,
                "the kernel image needs {needed} bytes of memory and was given {given}"
            ),
        }
    }
}

impl std::error::Error for ImageError {}

/// What the code in a part of the image may do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

/// One part of the image: bytes of the file that go at an address, and the room after them
/// that starts as zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    /// Where the part goes, counted from the start of the image.
    pub address: u64,
    /// How much room it takes there.
    pub size: u64,
    /// Where its bytes are in the file, and how many.
    pub file_offset: u64,
    pub file_size: u64,
    pub access: Access,
}

/// A kernel image that has been checked.
#[derive(Debug, Clone)]
pub struct Image<'a> {
    file: &'a [u8],
    machine: Machine,
    segments: Vec<Segment>,
    entry: u64,
    span: u64,
    dynamic: Option<(u64, u64)>,
    block: Option<u64>,
    stacks: Stacks,
    branches: Option<Branches>,
}

/// Where the kernel's stacks are and what their last words say. The host finds the stack that a
/// thread is on from its stack pointer alone, and reads there which of the kernel's processors
/// the thread is and whether that one takes interrupts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stacks {
    /// How long each is.
    pub size: u64,
    /// How far each begins after a multiple of its size, counted from where the memory they are
    /// in begins. A kernel that keeps a page free below each stack has this one be a page.
    pub after: u64,
    /// How far below its end is the word that is not 0 while the processor takes interrupts.
    pub interrupts_on: u64,
    /// How far below its end is the word with the processor's number.
    pub processor: u64,
    /// Whether they are among the kernel's own mappings, and not in its memory as it lies.
    pub mapped: bool,
}

impl Stacks {
    /// Those of an image that says nothing of them: a Linux kernel's (`asm/stack.h`), which says the
    /// same.
    pub const LINUX: Stacks = Stacks {
        size: 16 << 10,
        after: 0,
        interrupts_on: 16,
        processor: 24,
        mapped: false,
    };
}

/// Where an x86-64 image has the functions that its indirect branches and returns go by
/// (`asm/branches.h`): one set for each kind of processor, of which the first in the code is the one that
/// runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Branches {
    /// Where the one that runs is.
    at: u64,
    /// Where all of them are, one after the other, and how long each is.
    sets: u64,
    len: u64,
    count: u64,
}

/// The image as it sits in memory after [`Image::place`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    /// The address of the kernel's entry point.
    pub entry: u64,
    /// How many places were filled in with an address.
    pub relocations: usize,
}

impl<'a> Image<'a> {
    /// Checks that `file` is a kernel image and reads where its parts go.
    pub fn parse(file: &'a [u8]) -> Result<Self, ImageError> {
        let header = file
            .get(..HEADER_SIZE)
            .ok_or(ImageError::Truncated("header"))?;
        if header[..4] != [0x7f, b'E', b'L', b'F'] {
            return Err(ImageError::NotAnImage("it is not an ELF file"));
        }
        if header[4] != CLASS_64 || header[5] != LITTLE_ENDIAN {
            return Err(ImageError::NotAnImage("it is not 64-bit little endian"));
        }
        if u16_at(header, 16) != TYPE_POSITION_INDEPENDENT {
            return Err(ImageError::NotAnImage("it is not position independent"));
        }
        let machine = match u16_at(header, 18) {
            MACHINE_X86_64 => Machine::X86_64,
            MACHINE_AARCH64 => Machine::Aarch64,
            _ => return Err(ImageError::NotAnImage("it is not x86-64 or ARM64 code")),
        };
        let entry = u64_at(header, 24);
        let table = u64_at(header, 32);
        let entry_size = usize::from(u16_at(header, 54));
        let count = usize::from(u16_at(header, 56));
        if count != 0 && entry_size != SEGMENT_SIZE {
            return Err(ImageError::NotAnImage(
                "its segment table has entries of an unknown size",
            ));
        }

        let mut segments = Vec::new();
        let mut dynamic = None;
        let mut block = None;
        let mut stacks = Stacks::LINUX;
        let mut branches = None;
        let mut span = 0u64;
        for index in 0..count {
            let start = usize::try_from(table)
                .ok()
                .and_then(|table| table.checked_add(index * SEGMENT_SIZE))
                .ok_or(ImageError::Truncated("segment table"))?;
            let entry = start
                .checked_add(SEGMENT_SIZE)
                .and_then(|end| file.get(start..end))
                .ok_or(ImageError::Truncated("segment table"))?;
            let kind = u32_at(entry, 0);
            let flags = u32_at(entry, 4);
            let file_offset = u64_at(entry, 8);
            let address = u64_at(entry, 16);
            let file_size = u64_at(entry, 32);
            let size = u64_at(entry, 40);
            match kind {
                SEGMENT_LOAD => {
                    if file_size > size {
                        return Err(ImageError::OutOfBounds(
                            "segment (more bytes in the file than room in memory)",
                        ));
                    }
                    let end = address
                        .checked_add(size)
                        .ok_or(ImageError::OutOfBounds("segment"))?;
                    let file_end = file_offset
                        .checked_add(file_size)
                        .ok_or(ImageError::Truncated("segment"))?;
                    if file_end > file.len() as u64 {
                        return Err(ImageError::Truncated("segment"));
                    }
                    span = span.max(end);
                    segments.push(Segment {
                        address,
                        size,
                        file_offset,
                        file_size,
                        access: Access {
                            execute: flags & 1 != 0,
                            write: flags & 2 != 0,
                            read: flags & 4 != 0,
                        },
                    });
                }
                SEGMENT_DYNAMIC => dynamic = Some((address, size)),
                SEGMENT_NOTE => {
                    let notes = usize::try_from(file_offset)
                        .ok()
                        .zip(usize::try_from(file_size).ok())
                        .and_then(|(from, len)| file.get(from..from.checked_add(len)?))
                        .ok_or(ImageError::Truncated("notes"))?;
                    if let Some([said]) = said_in(notes, NOTE_BLOCK) {
                        if !said.is_power_of_two() {
                            return Err(ImageError::NotAnImage(
                                "its largest block of pages is no power of two",
                            ));
                        }
                        block = Some(said);
                    }
                    branches = said_in(notes, NOTE_BRANCHES).or(branches);
                    if let Some([size, after, interrupts_on, processor, mapped]) =
                        said_in(notes, NOTE_STACKS)
                    {
                        stacks = Stacks {
                            size,
                            after,
                            interrupts_on,
                            processor,
                            mapped: mapped != 0,
                        };
                    }
                }
                _ => {}
            }
        }
        if let Some([at, sets, len, count]) = branches {
            // Each is among the bytes of a part that the kernel never writes.
            let held = |at: u64, len: Option<u64>| {
                let end = len.and_then(|len| at.checked_add(len));
                end.is_some_and(|end| {
                    segments.iter().any(|it: &Segment| {
                        !it.access.write && it.address <= at && end <= it.address + it.file_size
                    })
                })
            };
            if count == 0 || !held(at, Some(len)) || !held(sets, len.checked_mul(count)) {
                return Err(ImageError::OutOfBounds("set of branches"));
            }
        }
        let branches = branches.map(|[at, sets, len, count]| Branches {
            at,
            sets,
            len,
            count,
        });
        if segments.is_empty() {
            return Err(ImageError::NotAnImage("it has nothing to load"));
        }
        let span = span
            .checked_next_multiple_of(PAGE)
            .ok_or(ImageError::OutOfBounds("segment"))?;
        if entry >= span {
            return Err(ImageError::OutOfBounds("entry point"));
        }
        if let Some((address, size)) = dynamic {
            if address.checked_add(size).is_none_or(|end| end > span) {
                return Err(ImageError::OutOfBounds("dynamic table"));
            }
        }
        usize::try_from(span).map_err(|_| ImageError::OutOfBounds("segment"))?;
        Ok(Image {
            file,
            machine,
            segments,
            entry,
            span,
            dynamic,
            block,
            stacks,
            branches,
        })
    }

    /// The processor whose code the image is.
    pub fn machine(&self) -> Machine {
        self.machine
    }

    /// How much memory the image takes, in whole pages.
    pub fn span(&self) -> usize {
        self.span as usize
    }

    /// What the address of the kernel's memory, whose start the image is placed at, has to be a
    /// multiple of: the largest block of pages the kernel hands out, which the image says itself.
    /// `None` for an image that says nothing, which must not be started.
    pub fn block(&self) -> Option<u64> {
        self.block
    }

    /// Where the kernel's stacks are, as the image says.
    pub fn stacks(&self) -> Stacks {
        self.stacks
    }

    /// The parts of the image, in the file's order.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// Where in the file the `piece` bytes at `at` in the image are, when the file's own bytes
    /// can be those pages: they lie in a part the image does not write (code or read-only data),
    /// which begins at a multiple of `piece` both in the image and in the file, nothing else of
    /// the image is in them, and the file has every one of their bytes. `at` is a multiple of
    /// `piece`. `None` for a piece that is copied ([`Image::place_around`]).
    ///
    /// The host then shows those bytes of the file at `at`, as pages of its cache of the file
    /// that become this process's own only where something writes them (its relocations).
    pub fn file_piece(&self, at: u64, piece: u64) -> Option<u64> {
        let end = at.checked_add(piece)?;
        let segment = self.segments.iter().find(|segment| {
            !segment.access.write
                && segment.address % piece == 0
                && segment.file_offset % piece == 0
                && segment.file_size == segment.size
                && segment.address <= at
                && at < segment.address + segment.size
        })?;
        let overlaps = |other: &&Segment| {
            !std::ptr::eq(*other, segment) && other.address < end && at < other.address + other.size
        };
        if self.segments.iter().any(|other| overlaps(&other)) {
            return None;
        }
        let from = segment.file_offset + (at - segment.address);
        (from.checked_add(piece)? <= self.file.len() as u64).then_some(from)
    }

    /// Copies the image into `memory`, which will be at `address` when the kernel runs, and
    /// fills in every place that holds an address.
    ///
    /// `memory` is written from its start for [`Image::span`] bytes: the file's bytes where
    /// the image has them and zeros everywhere else.
    pub fn place(&self, memory: &mut [u8], address: u64) -> Result<Placed, ImageError> {
        self.place_around(memory, address, u64::MAX, |_| false)
    }

    /// As [`Image::place`], but the pieces of `piece` bytes for which `shown` says so hold the
    /// file's bytes already ([`Image::file_piece`]): they are neither cleared nor copied, and
    /// only their places that hold an address are written.
    pub fn place_around(
        &self,
        memory: &mut [u8],
        address: u64,
        piece: u64,
        shown: impl Fn(u64) -> bool,
    ) -> Result<Placed, ImageError> {
        self.place_with(memory, address, piece, shown, true)
    }

    /// As [`Image::place_around`], in `memory` that holds zeros everywhere `shown` does not say
    /// the file's bytes are, as memory the host has just committed does: only the file's bytes
    /// and the places that hold an address are written. A page of the image that starts as
    /// zeros and that the kernel never writes is then never touched, so the host gives it no
    /// memory.
    pub fn place_on_zeros(
        &self,
        memory: &mut [u8],
        address: u64,
        piece: u64,
        shown: impl Fn(u64) -> bool,
    ) -> Result<Placed, ImageError> {
        self.place_with(memory, address, piece, shown, false)
    }

    fn place_with(
        &self,
        memory: &mut [u8],
        address: u64,
        piece: u64,
        shown: impl Fn(u64) -> bool,
        clear: bool,
    ) -> Result<Placed, ImageError> {
        let given = memory.len();
        let memory = memory.get_mut(..self.span()).ok_or(ImageError::TooSmall {
            needed: self.span(),
            given,
        })?;
        let span = self.span;
        let piece = piece.max(1);
        // Each run of bytes from `from` to `to` that is not in a piece shown already.
        let copied = |from: u64, to: u64, each: &mut dyn FnMut(u64, u64)| {
            let mut at = from;
            while at < to {
                let next = (at - at % piece).saturating_add(piece).min(to);
                if !shown(at - at % piece) {
                    each(at, next);
                }
                at = next;
            }
        };
        if clear {
            copied(0, span, &mut |from, to| {
                memory[from as usize..to as usize].fill(0)
            });
        }
        for segment in &self.segments {
            // Checked in parse: the bytes are in the file and the room is inside the span.
            let start = segment.address;
            copied(start, start + segment.file_size, &mut |from, to| {
                let file = (segment.file_offset + (from - start)) as usize;
                memory[from as usize..to as usize]
                    .copy_from_slice(&self.file[file..file + (to - from) as usize]);
            });
        }

        let relocations = self.relocations(|at| u64_at(memory, at))?;
        let mut applied = 0;
        if let Some((table, size)) = relocations {
            for index in 0..size / RELOCATION_SIZE {
                let entry = table + index * RELOCATION_SIZE;
                let place = u64_at(memory, entry);
                let kind = u64_at(memory, entry + 8) as u32;
                let addend = u64_at(memory, entry + 16);
                if kind != self.machine.relative() {
                    return Err(ImageError::Relocation(kind));
                }
                let place = usize::try_from(place)
                    .ok()
                    .filter(|place| place.checked_add(8).is_some_and(|end| end <= memory.len()))
                    .ok_or(ImageError::OutOfBounds("relocated place"))?;
                memory[place..place + 8]
                    .copy_from_slice(&address.wrapping_add(addend).to_le_bytes());
                applied += 1;
            }
        }
        Ok(Placed {
            entry: address.wrapping_add(self.entry),
            relocations: applied,
        })
    }

    /// Has the image that is in `memory` ([`Image::place`]) use its set of branches of the kind `kind`, before
    /// any of its code runs. An error when it has none of that kind: it was built for other processors.
    pub fn uses_branches(&self, memory: &mut [u8], kind: u32) -> Result<(), ImageError> {
        let Some(branches) = self.branches else {
            return match kind {
                0 => Ok(()),
                _ => Err(ImageError::Branches(kind)),
            };
        };
        if u64::from(kind) >= branches.count {
            return Err(ImageError::Branches(kind));
        }
        let from = branches.sets + u64::from(kind) * branches.len;
        let set = from as usize..(from + branches.len) as usize;
        // Checked in parse: both are inside the image.
        if memory.len() < self.span() {
            return Err(ImageError::TooSmall {
                needed: self.span(),
                given: memory.len(),
            });
        }
        if u32_at(memory, set.start) != kind {
            return Err(ImageError::Branches(kind));
        }
        // The first is there as the image was built.
        if u32_at(memory, branches.at as usize) != kind {
            memory.copy_within(set, branches.at as usize);
        }
        Ok(())
    }

    /// The first of the image's bytes that is written before it runs: it depends on where the image is
    /// ([`Image::place`]) or on the processor ([`Image::uses_branches`]). Or where the image ends. What is
    /// before it is in memory as it is in the file.
    pub fn first_moved(&self) -> Result<u64, ImageError> {
        // The image is not placed yet, so each word is read where the file has it.
        let word = |at: usize| {
            let at = at as u64;
            (self.segments.iter())
                .find(|it| it.address <= at && at + 8 <= it.address + it.file_size)
                .map_or(0, |it| {
                    u64_at(self.file, (it.file_offset + (at - it.address)) as usize)
                })
        };
        let (table, size) = self.relocations(word)?.unwrap_or_default();
        let places = (0..size / RELOCATION_SIZE).map(|index| word(table + index * RELOCATION_SIZE));
        let branches = self.branches.map_or(u64::MAX, |it| it.at);
        Ok(places
            .min()
            .unwrap_or(u64::MAX)
            .min(branches)
            .min(self.span))
    }

    /// Where the image's relocation table is and how long, from its dynamic table. `word` gives the eight
    /// bytes that begin at a byte of the image.
    fn relocations(
        &self,
        word: impl Fn(usize) -> u64,
    ) -> Result<Option<(usize, usize)>, ImageError> {
        let Some((dynamic, dynamic_size)) = self.dynamic else {
            return Ok(None);
        };
        let mut table = None;
        let mut size = None;
        let mut entry_size = RELOCATION_SIZE as u64;
        // Checked in parse: the dynamic table is inside the span.
        for index in 0..dynamic_size as usize / DYNAMIC_SIZE {
            let entry = dynamic as usize + index * DYNAMIC_SIZE;
            let value = word(entry + 8);
            match word(entry) {
                DYNAMIC_END => break,
                DYNAMIC_RELOCATIONS => table = Some(value),
                DYNAMIC_RELOCATIONS_SIZE => size = Some(value),
                DYNAMIC_RELOCATION_SIZE => entry_size = value,
                _ => {}
            }
        }
        let (Some(table), Some(size)) = (table, size) else {
            return Ok(None);
        };
        if entry_size != RELOCATION_SIZE as u64 {
            return Err(ImageError::NotAnImage(
                "its relocation table has entries of an unknown size",
            ));
        }
        if table.checked_add(size).is_none_or(|end| end > self.span) {
            return Err(ImageError::OutOfBounds("relocation table"));
        }
        Ok(Some((table as usize, size as usize)))
    }
}

/// The `WORDS` words of the project's note of the kind `kind`, if it is among `notes`. A note is the
/// sizes of its name and of what it says, its kind, the name, and what it says, each in whole
/// words of 4 bytes.
fn said_in<const WORDS: usize>(mut notes: &[u8], kind: u32) -> Option<[u64; WORDS]> {
    while let Some(head) = notes.get(..12) {
        let name_len = u32_at(head, 0) as usize;
        let said_at = 12usize.checked_add(name_len.checked_next_multiple_of(4)?)?;
        let said_len = u32_at(head, 4) as usize;
        let said_end = said_at.checked_add(said_len)?;
        let name = notes.get(12..12usize.checked_add(name_len)?)?;
        let said = notes.get(said_at..said_end)?;
        if name == NOTE_NAME && u32_at(head, 8) == kind && said.len() == 8 * WORDS {
            return Some(std::array::from_fn(|word| u64_at(said, 8 * word)));
        }
        notes = notes.get(said_end.checked_next_multiple_of(4)?..)?;
    }
    None
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("two bytes"))
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}
