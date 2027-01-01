//! Where each file is on the volume: which record a file has, where its bytes begin, and in which order the names of a
//! folder are. Every other byte of the volume is worked out from it when it is read.
//!
//! A table is one file that is made ahead and read where it is. The host shows it as memory and holds only the parts of
//! it that somebody asked for, so a volume with a whole system on it needs next to no memory of its own.

use std::ops::Range;
use std::sync::Arc;

use crate::attribute::{self, Attribute, Head, RECORD, ROOM};
use crate::index::{self, Block, Entries, Root, BLOCK};
use crate::own;
use crate::plan::plan;
use crate::rows::{numbers, Numbers, Reader, Row, Rows, Source};
use crate::tree::{Extended, Node, Times, Tree, Which, TOP};
use crate::CLUSTER;

/// The number of the first of the rights. Those before have a meaning of their own.
pub(crate) const FIRST_RIGHT: u32 = 0x100;

/// What the file begins with. It changes with the form of the file, and one of another form is made again.
pub(crate) const MARK: &[u8; 8] = b"dswdisk2";
pub(crate) const LISTS: usize = 22;

pub(crate) const NONE: u32 = u32::MAX;
/// A record that is nobody's, and the mark of one that is a further record of a file.
pub(crate) const FREE: u32 = u32::MAX;
pub(crate) const FURTHER: u32 = 1 << 31;

/// What the names of a folder say beside its attributes.
const IS_FOLDER: u32 = 0x1000_0000;

/// How long an entry of the list of attributes is.
const ENTRY: usize = 32;

/// How long the list of the attributes of a file with `names` is. `extended` is how long its extended ones are.
pub(crate) fn len_of_list(names: u16, extended: usize) -> usize {
    let others = if extended == 0 { 2 } else { 4 };
    (usize::from(names) + others) * ENTRY
}

/// How much of such a list has room in a record.
pub(crate) fn room_of_list(extended: usize) -> usize {
    ROOM - 96 - 88 - 24 - extended
}

/// How long what a record says of the extended attribute `one` is.
pub(crate) fn len_of_extended(one: &Extended) -> usize {
    attribute::len_here("", 8) + attribute::len_here("", one.bytes().len())
}

/// How a volume is that does not come from its files.
#[derive(Debug, Clone)]
pub struct Form {
    /// How many sectors its partition has, and how many of the disk are before it.
    pub sectors: u64,
    pub before: u64,
    pub serial: u64,
    pub name: String,
    /// The large letter for each unit of a name, 65,536 of them: names are in the order of these.
    pub letters: Vec<u16>,
    /// The time that NTFS's own files say of themselves.
    pub made: u64,
}

/// A file as it is kept here.
pub(crate) struct Place {
    pub attributes: u32,
    pub rights: u32,
    pub len: u64,
    pub times: Times,
    pub id: u64,
    /// The cluster where its bytes begin.
    pub at: u64,
    pub record: u32,
    /// The first of its names, which are one behind the other, and how many it has.
    pub names: u32,
    pub count: u16,
    pub sequence: u16,
    /// The list of what is in it, for a folder, and else [`NONE`].
    pub list: u32,
    /// Its extended attribute, or [`NONE`].
    pub extended: u32,
}

impl Place {
    pub fn is_folder(&self) -> bool {
        self.list != NONE
    }

    /// What names its record from elsewhere.
    fn reference(&self) -> u64 {
        u64::from(self.record) | u64::from(self.sequence) << 48
    }
}

impl Row for Place {
    const LEN: usize = 84;

    fn put(&self, into: &mut Vec<u8>) {
        let times = self.times;
        numbers!(into, self.attributes, self.rights, self.len);
        numbers!(into, times.made, times.written, times.changed, times.read);
        numbers!(
            into,
            self.id,
            self.at,
            self.record,
            self.names,
            self.count,
            self.sequence
        );
        numbers!(into, self.list, self.extended);
    }

    fn get(from: &mut Numbers<'_>) -> Self {
        Place {
            attributes: from.u32(),
            rights: from.u32(),
            len: from.u64(),
            times: Times {
                made: from.u64(),
                written: from.u64(),
                changed: from.u64(),
                read: from.u64(),
            },
            id: from.u64(),
            at: from.u64(),
            record: from.u32(),
            names: from.u32(),
            count: from.u16(),
            sequence: from.u16(),
            list: from.u32(),
            extended: from.u32(),
        }
    }
}

pub(crate) struct Name {
    pub folder: u32,
    pub of: u32,
    pub text: u32,
    pub len: u16,
    /// Which rules it follows: those of Windows and of DOS both, or none.
    pub kind: u16,
}

impl Row for Name {
    const LEN: usize = 16;

    fn put(&self, into: &mut Vec<u8>) {
        numbers!(into, self.folder, self.of, self.text, self.len, self.kind);
    }

    fn get(from: &mut Numbers<'_>) -> Self {
        Name {
            folder: from.u32(),
            of: from.u32(),
            text: from.u32(),
            len: from.u16(),
            kind: from.u16(),
        }
    }
}

/// What a list is of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Listed {
    Names,
    RightsBySum,
    RightsById,
    Quotas,
    Nothing,
}

pub(crate) struct List {
    pub of: Listed,
    /// Of a folder, its names in the list of all in their order.
    pub first: u32,
    pub count: u32,
    pub first_block: u32,
    pub blocks: u32,
    /// Where its blocks are, and which of them are in use.
    pub at: u64,
    pub map_at: u64,
}

impl Row for List {
    const LEN: usize = 36;

    fn put(&self, into: &mut Vec<u8>) {
        let of: u32 = match self.of {
            Listed::Names => 0,
            Listed::RightsBySum => 1,
            Listed::RightsById => 2,
            Listed::Quotas => 3,
            Listed::Nothing => 4,
        };
        numbers!(
            into,
            of,
            self.first,
            self.count,
            self.first_block,
            self.blocks
        );
        numbers!(into, self.at, self.map_at);
    }

    fn get(from: &mut Numbers<'_>) -> Self {
        List {
            of: match from.u32() {
                0 => Listed::Names,
                1 => Listed::RightsBySum,
                2 => Listed::RightsById,
                3 => Listed::Quotas,
                _ => Listed::Nothing,
            },
            first: from.u32(),
            count: from.u32(),
            first_block: from.u32(),
            blocks: from.u32(),
            at: from.u64(),
            map_at: from.u64(),
        }
    }
}

/// A further record of a file whose names have no room in its first.
pub(crate) struct Further {
    pub of: u32,
    pub names: u32,
    pub count: u32,
    pub record: u32,
}

impl Row for Further {
    const LEN: usize = 16;

    fn put(&self, into: &mut Vec<u8>) {
        numbers!(into, self.of, self.names, self.count, self.record);
    }

    fn get(from: &mut Numbers<'_>) -> Self {
        Further {
            of: from.u32(),
            names: from.u32(),
            count: from.u32(),
            record: from.u32(),
        }
    }
}

/// What is in a stretch of clusters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    Boot,
    Records,
    RecordsInUse,
    Mirror,
    Log,
    ClustersInUse,
    Letters,
    Definitions,
    Rights,
    Blocks(u32),
    BlocksInUse(u32),
    /// The list of the attributes of a file with many names.
    Attributes(u32),
    File(u32),
}

pub(crate) struct Stretch {
    pub at: u64,
    pub count: u64,
    pub what: What,
}

impl Row for Stretch {
    const LEN: usize = 24;

    fn put(&self, into: &mut Vec<u8>) {
        let (kind, of): (u32, u32) = match self.what {
            What::Boot => (0, 0),
            What::Records => (1, 0),
            What::RecordsInUse => (2, 0),
            What::Mirror => (3, 0),
            What::Log => (4, 0),
            What::ClustersInUse => (5, 0),
            What::Letters => (6, 0),
            What::Definitions => (7, 0),
            What::Rights => (8, 0),
            What::Blocks(list) => (9, list),
            What::BlocksInUse(list) => (10, list),
            What::Attributes(of) => (11, of),
            What::File(index) => (12, index),
        };
        numbers!(into, self.at, self.count, kind, of);
    }

    fn get(from: &mut Numbers<'_>) -> Self {
        let (at, count) = (from.u64(), from.u64());
        let (kind, of) = (from.u32(), from.u32());
        let what = match kind {
            0 => What::Boot,
            1 => What::Records,
            2 => What::RecordsInUse,
            3 => What::Mirror,
            4 => What::Log,
            5 => What::ClustersInUse,
            6 => What::Letters,
            7 => What::Definitions,
            8 => What::Rights,
            9 => What::Blocks(of),
            10 => What::BlocksInUse(of),
            11 => What::Attributes(of),
            _ => What::File(of),
        };
        Stretch { at, count, what }
    }
}

pub struct Table {
    sectors: u64,
    before: u64,
    serial: u64,
    made: u64,
    clusters: u64,
    records: u32,
    rights_len: u64,
    end: u64,
    len: usize,
    name: Rows<u8>,
    letters: Rows<u16>,
    places: Rows<Place>,
    names: Rows<Name>,
    texts: Rows<u8>,
    /// The names of all folders, each folder's in their order.
    sorted: Rows<u32>,
    lists: Rows<List>,
    blocks: Rows<Block>,
    further: Rows<Further>,
    /// The files whose list of attributes has no room in their record, and where it is.
    attributes: Rows<u32>,
    attributes_at: Rows<u64>,
    /// Where each of the rights ends, behind the first beginning, and all of them.
    ends: Rows<u32>,
    rights: Rows<u8>,
    places_of_rights: Rows<u64>,
    /// The rights in the order of their sums.
    by_sum: Rows<u32>,
    stretches: Rows<Stretch>,
    /// Whose each record is.
    owners: Rows<u32>,
    /// What tells the files from others in its order, and which file each is.
    ids: Rows<u64>,
    of_ids: Rows<u32>,
    /// Of each of the extended attributes, where its name and its value end, behind the first beginning, and all of them.
    ends_of_extended: Rows<u32>,
    extended: Rows<u8>,
}

/// Which clusters are in use, or which records, as the bits of a file, for the bytes from `at` on.
fn bits(at: u64, into: &mut [u8], is_set: impl Fn(u64) -> bool) {
    for (index, byte) in into.iter_mut().enumerate() {
        let first = (at + index as u64) * 8;
        *byte = (0..8).fold(0, |byte, bit| byte | u8::from(is_set(first + bit)) << bit);
    }
}

/// Sets those of the bits in `into`, which are of the bytes from `at` on, that are in `set`.
fn set_bits(at: u64, into: &mut [u8], set: Range<u64>) {
    let all = at * 8..(at + into.len() as u64) * 8;
    let (mut bit, end) = (set.start.max(all.start), set.end.min(all.end));
    while bit < end {
        let byte = &mut into[((bit - all.start) / 8) as usize];
        if bit % 8 == 0 && end - bit >= 8 {
            *byte = 0xFF;
            bit += 8;
        } else {
            *byte |= 1 << (bit % 8);
            bit += 1;
        }
    }
}

/// How long what a name says is.
pub(crate) fn name_len(name: &str) -> usize {
    66 + name.encode_utf16().count() * 2
}

impl Table {
    /// The places for the files of `tree`, with nothing kept. An error names what cannot be on a volume.
    pub fn new(tree: Tree, form: Form) -> Result<Table, String> {
        let file = Self::file(tree, form, None)?;
        Self::open(Arc::new(file)).ok_or_else(|| "the table is not whole".to_owned())
    }

    /// The file of the table with the places for the files of `tree`. What was on the volume by `before` and is still the
    /// same stays where it was.
    pub fn file(tree: Tree, form: Form, before: Option<&Table>) -> Result<Vec<u8>, String> {
        plan(tree, form, before)
    }

    /// The table whose file is `source`. `None` for one that is not whole, or of another form than this program's.
    pub fn open(source: Source) -> Option<Table> {
        let len = (*source).as_ref().len();
        let mut from = Reader::new(source, MARK)?;
        let numbers = from.list::<u64>()?;
        (numbers.count() == 8).then_some(())?;
        let number = |index| numbers.get(index);
        Some(Table {
            sectors: number(0),
            before: number(1),
            serial: number(2),
            made: number(3),
            clusters: number(4),
            records: number(5) as u32,
            rights_len: number(6),
            end: number(7),
            len,
            name: from.list()?,
            letters: from.list()?,
            places: from.list()?,
            names: from.list()?,
            texts: from.list()?,
            sorted: from.list()?,
            lists: from.list()?,
            blocks: from.list()?,
            further: from.list()?,
            attributes: from.list()?,
            attributes_at: from.list()?,
            ends: from.list()?,
            rights: from.list()?,
            places_of_rights: from.list()?,
            by_sum: from.list()?,
            stretches: from.list()?,
            owners: from.list()?,
            ids: from.list()?,
            of_ids: from.list()?,
            ends_of_extended: from.list()?,
            extended: from.list()?,
        })
    }

    /// How long its file is.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn sectors(&self) -> u64 {
        self.sectors
    }

    /// What tells this volume from others.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// How this volume is beside its files, for one that comes after it.
    pub fn form(&self) -> Form {
        Form {
            sectors: self.sectors,
            before: self.before,
            serial: self.serial,
            name: String::from_utf8_lossy(self.name.bytes(0..self.name.count())).into_owned(),
            letters: self.letters.iter().collect(),
            made: self.made,
        }
    }

    /// Up to where bytes of the volume are in use, though they take no room anywhere.
    pub fn used(&self) -> u64 {
        self.end * CLUSTER
    }

    /// How many records there is room for.
    pub fn records(&self) -> u32 {
        self.records
    }

    /// How many files and folders there are, the top one with them.
    pub fn count(&self) -> Which {
        (self.places.count() - own::NAMES.len() + 1) as Which
    }

    pub(crate) fn index_of(which: Which) -> usize {
        match which {
            TOP => own::TOP,
            other => own::NAMES.len() + other as usize - 1,
        }
    }

    fn which(index: u32) -> Which {
        match index as usize {
            own::TOP => TOP,
            _ => index - own::NAMES.len() as u32 + 1,
        }
    }

    /// The file `which`, as it was told of. Its rights are the number that they have in [`Table::all_rights`].
    pub fn node(&self, which: Which) -> Node {
        let place = self.place(Self::index_of(which));
        Node {
            is_folder: place.is_folder(),
            len: place.len,
            attributes: place.attributes,
            times: place.times,
            rights: place.rights,
            extended: (place.extended != NONE).then_some(place.extended),
            id: place.id,
        }
    }

    /// All extended attributes that a file here has.
    pub fn all_extended(&self) -> Vec<Extended> {
        let count = (self.ends_of_extended.count() - 1) / 2;
        (0..count as u32)
            .filter_map(|one| self.extended(one))
            .collect()
    }

    fn extended(&self, number: u32) -> Option<Extended> {
        (number != NONE).then(|| {
            let first = number as usize * 2;
            let [from, between, to] =
                [0, 1, 2].map(|index| self.ends_of_extended.get(first + index) as usize);
            Extended {
                name: String::from_utf8_lossy(self.extended.bytes(from..between)).into_owned(),
                value: self.extended.bytes(between..to).to_vec(),
            }
        })
    }

    /// All rights that a file here has.
    pub fn all_rights(&self) -> Vec<Vec<u8>> {
        let count = self.ends.count() - 1;
        (0..count)
            .map(|one| self.right(one as u32).to_vec())
            .collect()
    }

    /// What is in the folder `which`, in the order of the names.
    pub fn in_folder(&self, which: Which) -> impl Iterator<Item = (String, Which)> + '_ {
        let list = self.list_of(Self::index_of(which));
        let names = list.map_or(0..0, |it| it.first..it.first + it.count);
        names.filter_map(|at| {
            let name = self.sorted.get(at as usize);
            let of = self.names.get(name as usize).of;
            // NTFS has files of its own in the top folder.
            (of as usize >= own::NAMES.len()).then(|| (self.text(name).to_owned(), Self::which(of)))
        })
    }

    /// The names of the file `which`, each with the folder that it is in.
    pub fn names_of(&self, which: Which) -> Vec<(Which, String)> {
        let place = self.place(Self::index_of(which));
        let names = place.names..place.names + u32::from(place.count);
        let name = |name: u32| {
            let folder = self.names.get(name as usize).folder;
            (Self::which(folder), self.text(name).to_owned())
        };
        names.map(name).collect()
    }

    /// The file that `id` tells from all others. Of several that hold the bytes of one, it is the one that was told of
    /// first.
    pub fn by_id(&self, id: u64) -> Option<Which> {
        let found = self.ids.first_not(0..self.ids.count(), |it| it < id);
        let is_it = id != 0 && found < self.ids.count() && self.ids.get(found) == id;
        is_it.then(|| Self::which(self.of_ids.get(found)))
    }

    /// Where the file is, below the top folder, by the first of its names. Folders have a `\` between them.
    pub fn path(&self, which: Which) -> String {
        let (mut names, mut at) = (Vec::new(), Self::index_of(which));
        while at != own::TOP {
            let name = self.place(at).names;
            names.push(self.text(name));
            at = self.names.get(name as usize).folder as usize;
        }
        names.reverse();
        names.join("\\")
    }

    /// Where the record of the file `which` is on the volume, and which of those that had it the file is.
    pub fn record_of(&self, which: Which) -> (u64, u16) {
        let place = self.place(Self::index_of(which));
        let records = self.place(own::RECORDS).at * CLUSTER;
        (
            records + u64::from(place.record) * RECORD as u64,
            place.sequence,
        )
    }

    /// The file at `path` below the top folder, in whichever letters.
    pub fn find(&self, path: &str) -> Option<Which> {
        path.split('\\').try_fold(TOP, |folder, name| {
            let mut all = self.in_folder(folder);
            let found = all.find(|(one, _)| one.to_lowercase() == name.to_lowercase());
            found.map(|(_, which)| which)
        })
    }

    pub(crate) fn place(&self, index: usize) -> Place {
        self.places.get(index)
    }

    /// What is in the clusters is no longer in use from this one on, by this table and those before it.
    pub(crate) fn end(&self) -> u64 {
        self.end
    }

    pub(crate) fn rights_len(&self) -> u64 {
        self.rights_len
    }

    /// How many records were ever a file's.
    pub(crate) fn record_count(&self) -> u32 {
        self.owners.count() as u32
    }

    pub(crate) fn list(&self, list: u32) -> List {
        self.lists.get(list as usize)
    }

    fn list_of(&self, index: usize) -> Option<List> {
        let list = self.place(index).list;
        (list != NONE).then(|| self.list(list))
    }

    /// The list `back` from the end: those that are not of a folder are the last.
    pub(crate) fn of_ntfs(&self, back: usize) -> u32 {
        (self.lists.count() - back) as u32
    }

    /// The file `name` in the folder `folder`, both by their numbers here.
    pub(crate) fn named(&self, folder: u32, name: &str) -> Option<u32> {
        let list = self.list_of(folder as usize)?;
        let large = |text: &str| -> Vec<u16> {
            let units = text.encode_utf16();
            units.map(|unit| self.letters.get(unit.into())).collect()
        };
        let wanted = large(name);
        let all = list.first as usize..(list.first + list.count) as usize;
        let found = self
            .sorted
            .first_not(all.clone(), |it| large(self.text(it)) < wanted);
        let same = (found..all.end)
            .map(|at| self.sorted.get(at))
            .take_while(|it| large(self.text(*it)) == wanted)
            .find(|it| self.text(*it) == name);
        same.map(|it| self.names.get(it as usize).of)
    }

    pub(crate) fn further_record(&self, index: u32, number: usize) -> Option<u32> {
        let further = self.further_of(index);
        let one = further.start + number;
        further.contains(&one).then(|| self.further.get(one).record)
    }

    /// How long the list of the attributes of the file `index` is.
    pub(crate) fn len_of_list(&self, index: u32) -> usize {
        let place = self.place(index as usize);
        let extended = self.extended(place.extended);
        len_of_list(place.count, extended.as_ref().map_or(0, len_of_extended))
    }

    /// Where the list of the attributes of the file `index` is, for one that is not in its record.
    pub(crate) fn attributes_at(&self, index: u32) -> Option<u64> {
        let all = 0..self.attributes.count();
        let found = self.attributes.first_not(all.clone(), |it| it < index);
        let is_it = all.contains(&found) && self.attributes.get(found) == index;
        is_it.then(|| self.attributes_at.get(found))
    }

    fn text(&self, name: u32) -> &str {
        let name = self.names.get(name as usize);
        let at = name.text as usize;
        // It was one when it was put there.
        std::str::from_utf8(self.texts.bytes(at..at + usize::from(name.len))).unwrap_or_default()
    }

    /// The number that the tree has for the file `index`, and how long it is.
    pub(crate) fn file_at(&self, index: u32) -> (Which, u64) {
        (Self::which(index), self.place(index as usize).len)
    }

    pub(crate) fn letters(&self, at: u64, into: &mut [u8]) {
        let all = self.letters.bytes(0..self.letters.count());
        into.copy_from_slice(&all[at as usize..][..into.len()]);
    }

    /// What is in the cluster `cluster`, from which one on, and which one is behind it.
    pub(crate) fn stretch(&self, cluster: u64) -> (Option<What>, u64, u64) {
        let count = self.stretches.count();
        let behind = self.stretches.first_not(0..count, |one| one.at <= cluster);
        let next = match behind < count {
            true => self.stretches.get(behind).at,
            false => u64::MAX,
        };
        let one = behind.checked_sub(1).map(|index| self.stretches.get(index));
        match one {
            Some(one) if cluster < one.at + one.count => {
                (Some(one.what), one.at, one.at + one.count)
            }
            _ => (None, cluster, next),
        }
    }

    pub(crate) fn own_sequence(record: u32) -> u16 {
        match record {
            1..16 => record as u16,
            _ => 1,
        }
    }

    /// The further records of the file `index`.
    fn further_of(&self, index: u32) -> Range<usize> {
        let count = self.further.count();
        let first = self.further.first_not(0..count, |one| one.of < index);
        first..self.further.first_not(first..count, |one| one.of == index)
    }

    fn owner(&self, record: u32) -> u32 {
        let is_any = (record as usize) < self.owners.count();
        match is_any {
            true => self.owners.get(record as usize),
            false => FREE,
        }
    }

    /// The bits of the records that are in use, from the byte `at` on.
    pub(crate) fn records_in_use(&self, at: u64, into: &mut [u8]) {
        bits(at, into, |record| {
            let record = u32::try_from(record).unwrap_or(FREE);
            own::KEPT.contains(&record) || self.owner(record) != FREE
        });
    }

    /// The bits of the clusters that are in use. There are none behind the last, which are as if in use.
    pub(crate) fn clusters_in_use(&self, at: u64, into: &mut [u8]) {
        let last = (at + into.len() as u64) * 8;
        let count = self.stretches.count();
        let first = self
            .stretches
            .first_not(0..count, |one| one.at + one.count <= at * 8);
        for index in first..count {
            let one = self.stretches.get(index);
            if one.at >= last {
                break;
            }
            set_bits(at, into, one.at..one.at + one.count);
        }
        set_bits(at, into, self.clusters..u64::MAX);
    }

    pub(crate) fn blocks_in_use(&self, list: u32, at: u64, into: &mut [u8]) {
        set_bits(at, into, 0..self.list(list).blocks.into());
    }

    pub(crate) fn block(&self, list: u32, number: u64) -> Vec<u8> {
        let list = self.list(list);
        let first = list.first_block as usize;
        index::block(&In(self, &list), number as usize, &|number| {
            self.blocks.get(first + number)
        })
    }

    pub(crate) fn boot(&self) -> Vec<u8> {
        let at = |index: usize| self.place(index).at;
        own::boot(
            self.sectors - 1,
            self.before,
            at(own::RECORDS),
            at(own::MIRROR),
            self.serial,
        )
    }

    fn right(&self, number: u32) -> &[u8] {
        let number = number as usize;
        let all = self.ends.get(number) as usize..self.ends.get(number + 1) as usize;
        self.rights.bytes(all)
    }

    /// Where the right is in the file of the rights, and how long it is there.
    fn place_of_right(&self, number: u32) -> (u64, u32) {
        let len = own::RIGHT_HEAD + self.right(number).len();
        (self.places_of_rights.get(number as usize), len as u32)
    }

    pub(crate) fn read_rights(&self, at: u64, into: &mut [u8]) {
        for number in 0..self.places_of_rights.count() as u32 {
            let id = FIRST_RIGHT + number;
            own::read_right(
                self.right(number),
                id,
                self.place_of_right(number),
                at,
                into,
            );
        }
    }

    /// The record `number`.
    pub(crate) fn record(&self, number: u32) -> [u8; RECORD] {
        const IN_USE: u16 = 1;
        let mut head = Head {
            number,
            sequence: Self::own_sequence(number),
            names: 0,
            flags: IN_USE,
            base: 0,
        };
        if own::KEPT.contains(&number) {
            let times = Self::times(&self.place(own::RECORDS));
            let nothing = Attribute::here(attribute::DATA, "", &[]);
            return attribute::record(&head, &[times, nothing]);
        }
        let index = match self.owner(number) {
            FREE => {
                head.flags = 0;
                return attribute::record(&head, &[]);
            }
            further if further & FURTHER != 0 => {
                let further = self.further.get((further & !FURTHER) as usize);
                head.base = self.place(further.of as usize).reference();
                let names = further.names..further.names + further.count;
                let names: Vec<_> = names.map(|name| self.name_attribute(name)).collect();
                return attribute::record(&head, &names);
            }
            index => index,
        };
        let place = self.place(index as usize);
        head.sequence = place.sequence;
        head.names = place.count;
        head.flags |= match index as usize {
            own::RIGHTS => 8,
            one if own::IN_MORE.contains(&one) => 4 | 8,
            _ => u16::from(place.is_folder()) << 1,
        };
        let extended = self.extended(place.extended);
        let mut attributes = vec![Self::times(&place)];
        if self.further_of(index).is_empty() {
            let names = place.names..place.names + u32::from(place.count);
            attributes.extend(names.map(|name| self.name_attribute(name)));
        } else {
            attributes.push(match self.attributes_at(index) {
                Some(at) => {
                    let len = self.len_of_list(index) as u64;
                    Attribute::elsewhere(attribute::LIST, "", Some(at), len)
                }
                None => Attribute::here(attribute::LIST, "", &self.attributes_of(index)),
            });
        }
        self.add_what_it_holds(index as usize, &place, &mut attributes);
        if let Some(extended) = extended {
            let bytes = extended.bytes();
            let mut about = Vec::with_capacity(8);
            // Nobody has to understand it to use the file.
            numbers!(
                about,
                extended.packed_len() as u16,
                0u16,
                bytes.len() as u32
            );
            attributes.push(Attribute::here(attribute::ABOUT_EXTENDED, "", &about));
            attributes.push(Attribute::here(attribute::EXTENDED, "", &bytes));
        }
        attribute::record(&head, &attributes)
    }

    fn times(place: &Place) -> Attribute {
        let mut value = Vec::with_capacity(72);
        let times = place.times;
        numbers!(value, times.made, times.written, times.changed, times.read);
        numbers!(value, place.attributes);
        // Its versions, its kind and its owner, of which nothing is said.
        value.extend([0; 16]);
        numbers!(value, FIRST_RIGHT + place.rights);
        // What of a quota it takes, and its place in a journal: there is neither.
        value.extend([0; 16]);
        Attribute::here(attribute::TIMES, "", &value)
    }

    fn name_attribute(&self, name: u32) -> Attribute {
        Attribute::here(attribute::NAME, "", &self.name_value(name).1)
    }

    /// What a name says, in the record of its file and in the list of its folder alike, and what names that file.
    fn name_value(&self, name: u32) -> (u64, Vec<u8>) {
        let one = self.names.get(name as usize);
        let place = self.place(one.of as usize);
        let text = self.text(name);
        let mut value = Vec::with_capacity(name_len(text));
        let folder = self.place(one.folder as usize).reference();
        let (times, room) = (place.times, place.len.next_multiple_of(CLUSTER));
        numbers!(
            value,
            folder,
            times.made,
            times.written,
            times.changed,
            times.read
        );
        numbers!(value, room, place.len);
        let beside = if place.is_folder() { IS_FOLDER } else { 0 };
        let extended = self.extended(place.extended);
        let extended = extended.map_or(0, |one| one.packed_len() as u32);
        numbers!(value, place.attributes | beside, extended);
        value.push(text.encode_utf16().count() as u8);
        value.push(one.kind as u8);
        value.extend(crate::units(text));
        (place.reference(), value)
    }

    /// The list of the attributes of a file that has further records.
    pub(crate) fn attributes_of(&self, index: u32) -> Vec<u8> {
        let mut list = Vec::new();
        let mut put = |kind: u32, record: u64, number: u16| {
            let from = list.len();
            numbers!(list, kind, ENTRY as u16);
            // It has no name, whose place would be right behind this.
            list.extend([0, 0x1A]);
            numbers!(list, 0u64, record, number);
            list.resize(from + ENTRY, 0);
        };
        let own = self.place(index as usize).reference();
        put(attribute::TIMES, own, 0);
        for further in self.further_of(index) {
            let further = self.further.get(further);
            let record = u64::from(further.record) | 1 << 48;
            for number in 0..further.count {
                put(attribute::NAME, record, number as u16);
            }
        }
        // Behind the times and this list.
        put(attribute::DATA, own, 2);
        if self.place(index as usize).extended != NONE {
            put(attribute::ABOUT_EXTENDED, own, 3);
            put(attribute::EXTENDED, own, 4);
        }
        list
    }

    fn add_what_it_holds(&self, index: usize, place: &Place, into: &mut Vec<Attribute>) {
        match index {
            own::VOLUME => {
                let name = String::from_utf8_lossy(self.name.bytes(0..self.name.count()));
                let name: Vec<u8> = crate::units(&name).collect();
                into.push(Attribute::here(attribute::VOLUME_NAME, "", &name));
                // Its version is 3.1, and it has nothing to be looked after.
                let told = [0, 0, 0, 0, 0, 0, 0, 0, 3, 1, 0, 0];
                into.push(Attribute::here(attribute::VOLUME, "", &told));
                into.push(Attribute::here(attribute::DATA, "", &[]));
            }
            own::RIGHTS => {
                let at = Some(place.at);
                let len = self.rights_len;
                into.push(Attribute::elsewhere(attribute::DATA, "$SDS", at, len));
                let lists = [("$SDH", 0x12, 4), ("$SII", 0x10, 3)];
                self.add_lists(
                    &lists.map(|(name, order, back)| (name, order, self.of_ntfs(back))),
                    into,
                );
            }
            own::QUOTAS => {
                let lists = [("$O", 0x11, 2), ("$Q", 0x10, 1)];
                self.add_lists(
                    &lists.map(|(name, order, back)| (name, order, self.of_ntfs(back))),
                    into,
                );
            }
            own::IDS => self.add_lists(&[("$O", 0x13, self.of_ntfs(2))], into),
            own::LINKS => self.add_lists(&[("$R", 0x13, self.of_ntfs(2))], into),
            _ if place.is_folder() => self.add_lists(&[("$I30", 1, place.list)], into),
            _ => {
                into.push(match place.len {
                    0 => Attribute::here(attribute::DATA, "", &[]),
                    len => Attribute::elsewhere(attribute::DATA, "", Some(place.at), len),
                });
                if index == own::LETTERS {
                    let about = own::about_letters(self.letters.bytes(0..self.letters.count()));
                    into.push(Attribute::here(attribute::DATA, "$Info", &about));
                }
                if index == own::BROKEN {
                    // A file as long as the volume, with the clusters that cannot be used in it: none.
                    let len = self.clusters * CLUSTER;
                    into.push(Attribute::elsewhere(attribute::DATA, "$Bad", None, len));
                }
                if index == own::RECORDS {
                    let at = Some(self.place(own::VOLUME).at);
                    let len = u64::from(self.records) / 8;
                    into.push(Attribute::elsewhere(attribute::BITMAP, "", at, len));
                }
            }
        }
    }

    /// Adds lists by their names, their orders and their numbers here. Attributes are in the order of their kinds.
    fn add_lists(&self, lists: &[(&str, u32, u32)], into: &mut Vec<Attribute>) {
        let all = || {
            lists
                .iter()
                .map(|(name, order, number)| (*name, *order, self.list(*number)))
        };
        for (name, order, list) in all() {
            let of = match list.of {
                Listed::Names => attribute::NAME,
                _ => 0,
            };
            let value = index::root(&In(self, &list), &Root { of, order }, list.blocks as usize);
            into.push(Attribute::here(attribute::ROOT, name, &value));
        }
        for (name, _, list) in all().filter(|(.., list)| list.blocks > 0) {
            let len = u64::from(list.blocks) * BLOCK as u64;
            into.push(Attribute::elsewhere(
                attribute::BLOCKS,
                name,
                Some(list.at),
                len,
            ));
        }
        for (name, _, list) in all().filter(|(.., list)| list.blocks > 0) {
            let len = u64::from(list.blocks).div_ceil(64) * 8;
            into.push(Attribute::elsewhere(
                attribute::BITMAP,
                name,
                Some(list.map_at),
                len,
            ));
        }
    }
}

/// The entries of a list of `Table`.
struct In<'a>(&'a Table, &'a List);

/// How long what a list says of a quota is.
const OF_QUOTA: usize = 48;

fn entry(into: &mut Vec<u8>, key: &[u8], value: &[u8]) {
    let head = [16 + key.len(), value.len(), 0, 0, 0, key.len(), 0, 0];
    into.extend(
        head.into_iter()
            .flat_map(|half| (half as u16).to_le_bytes()),
    );
    into.extend(key);
    into.extend(value);
}

impl Entries for In<'_> {
    fn count(&self) -> usize {
        self.1.count as usize
    }

    fn put(&self, index: usize, into: &mut Vec<u8>) {
        let table = self.0;
        let of_right = |number: u32| {
            let place = table.place_of_right(number);
            let id = FIRST_RIGHT + number;
            (id, own::head_of_rights(table.right(number), id, place))
        };
        match self.1.of {
            Listed::Names => {
                let name = table.sorted.get(self.1.first as usize + index);
                let (of, value) = table.name_value(name);
                numbers!(into, of, 0u16, value.len() as u16, 0u32);
                into.extend(value);
            }
            Listed::RightsBySum => {
                let (_, value) = of_right(table.by_sum.get(index));
                // The sum and the number, which are the first two words of what is told.
                entry(into, &value[..8], &value);
                into.extend(crate::units("II"));
            }
            Listed::RightsById => {
                let (id, value) = of_right(index as u32);
                entry(into, &id.to_le_bytes(), &value);
            }
            Listed::Quotas => {
                // What holds for everybody that nothing is said of: no limit.
                const DEFAULT: u32 = 1;
                let mut value = Vec::with_capacity(OF_QUOTA);
                numbers!(
                    value,
                    2u32,
                    1u32,
                    0u64,
                    table.made,
                    u64::MAX,
                    u64::MAX,
                    0u64
                );
                entry(into, &DEFAULT.to_le_bytes(), &value);
            }
            Listed::Nothing => {}
        }
    }
}
