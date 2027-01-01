//! Settings (a hive of the registry) as a tree that is filled in, and the file of them that the kernel reads.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::bytes::{part, u16_at, u32_at};
use crate::hive::CELLS;
use crate::Result;

pub const TEXT: u32 = 1;
pub const EXPANDING_TEXT: u32 = 2;
pub const BYTES: u32 = 3;
pub const NUMBER: u32 = 4;
pub const TEXTS: u32 = 7;
pub const LONG_NUMBER: u32 = 11;

/// The name of a key or a value. Two that differ only in small and large letters are the same, and they are in
/// the order in which the kernel looks for them.
#[derive(Debug, Clone)]
pub struct Name(String);

fn large(letter: char) -> char {
    if letter.is_ascii() {
        return letter.to_ascii_uppercase();
    }
    let mut all = letter.to_uppercase();
    match (all.next(), all.next()) {
        (Some(one), None) => one,
        _ => letter,
    }
}

/// The number that a list of keys has for `name`.
pub(crate) fn number_of(name: &Name) -> u32 {
    name.units().fold(0, |sum, unit| {
        sum.wrapping_mul(37).wrapping_add(unit.into())
    })
}

impl Name {
    /// One in a file, of letters of 8 bits when it is short.
    pub(crate) fn read(bytes: &[u8], is_short: bool) -> Name {
        Name(match is_short {
            true => bytes.iter().copied().map(char::from).collect(),
            false => crate::bytes::wide(bytes),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn units(&self) -> impl Iterator<Item = u16> + '_ {
        self.0.chars().flat_map(|letter| {
            let mut room = [0; 2];
            let len = large(letter).encode_utf16(&mut room).len();
            room.into_iter().take(len)
        })
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Name) -> Ordering {
        self.units().cmp(other.units())
    }
}

impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Name) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Name) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Name {}

/// A key, with its values, each with its kind, and the keys below it. The first key of a file has no name.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub values: BTreeMap<Name, (u32, Vec<u8>)>,
    pub keys: BTreeMap<Name, Settings>,
    /// Values that are to go from a file that these are put into. It is nothing of a file of its own.
    pub gone: Vec<Name>,
    /// Who may do what with it, in one piece, where that is not what holds for the key above it.
    pub rights: Option<Arc<[u8]>>,
}

/// `text` as it is kept, with the zero at its end.
pub fn wide(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

/// The names of `path`, which has a `\` between them.
fn names(path: &str) -> impl Iterator<Item = Name> + '_ {
    let names = path.split('\\').filter(|name| !name.is_empty());
    names.map(|name| Name(name.to_owned()))
}

impl Settings {
    /// The key at `path`. What is not there is made.
    pub fn key(&mut self, path: &str) -> &mut Settings {
        names(path).fold(self, |key, name| key.keys.entry(name).or_default())
    }

    /// The key at `path`, if it is there.
    pub fn at(&self, path: &str) -> Option<&Settings> {
        names(path).try_fold(self, |key, name| key.keys.get(&name))
    }

    /// Takes the key `name` out of these, with all that is in it. Whether it was there.
    pub fn take_key(&mut self, name: &str) -> bool {
        self.keys.remove(&Name(name.to_owned())).is_some()
    }

    pub fn value(&self, name: &str) -> Option<&(u32, Vec<u8>)> {
        self.values.get(&Name(name.to_owned()))
    }

    pub fn set(&mut self, name: &str, kind: u32, bytes: Vec<u8>) {
        self.values.insert(Name(name.to_owned()), (kind, bytes));
    }

    /// Takes the value `name` out of these. Whether it was there.
    pub fn take(&mut self, name: &str) -> bool {
        self.values.remove(&Name(name.to_owned())).is_some()
    }

    /// Has the value `name` go from the file that these are put into.
    pub fn without(&mut self, name: &str) {
        self.gone.push(Name(name.to_owned()));
    }

    pub fn text(&mut self, name: &str, text: &str) {
        self.set(name, TEXT, wide(text));
    }

    pub fn number(&mut self, name: &str, number: u32) {
        self.set(name, NUMBER, number.to_le_bytes().to_vec());
    }

    /// The file of these settings, which calls itself `name`.
    pub fn file(&self, name: &str) -> Vec<u8> {
        file(name, self)
    }
}

/// No place in the file.
const NOWHERE: u32 = u32::MAX;
/// The length of what each stretch of cells begins with.
const HEAD: usize = 32;
/// The most keys that one list has, so that it fits into a page. More of them are a list of lists.
const LISTED: usize = 500;
/// The longest value that is in one cell. A longer one is in parts of that length. The cell of its last part is as long as
/// the others, however little is in it: the kernel takes a value with a shorter one for damaged, and removes it.
const PART: usize = 16344;

/// The file as it is written: the stretches of cells, each of whole pages.
#[derive(Default)]
struct Cells {
    bytes: Vec<u8>,
    /// Where the next cell goes, up to the end of the bytes.
    next: usize,
}

impl Cells {
    /// Makes what is left of the last stretch a cell that nothing uses.
    fn close(&mut self) {
        let left = self.bytes.len() - self.next;
        if left > 0 {
            put(&mut self.bytes, self.next, left as u32);
            self.next = self.bytes.len();
        }
    }

    /// Puts a cell behind the others, and gives its place. None goes over the end of a stretch.
    fn add(&mut self, bytes: &[u8]) -> u32 {
        let len = (bytes.len() + 4).next_multiple_of(8);
        if self.bytes.len() - self.next < len {
            self.close();
            let at = self.bytes.len();
            let whole = (HEAD + len).next_multiple_of(CELLS);
            self.bytes.resize(at + whole, 0);
            self.bytes[at..at + 4].copy_from_slice(b"hbin");
            put(&mut self.bytes, at + 4, at as u32);
            put(&mut self.bytes, at + 8, whole as u32);
            self.next = at + HEAD;
        }
        let at = self.next;
        // One in use has its length below zero.
        put(&mut self.bytes, at, (len as u32).wrapping_neg());
        self.bytes[at + 4..][..bytes.len()].copy_from_slice(bytes);
        self.next += len;
        at as u32
    }

    /// Changes a word of the cell at `cell`.
    fn put(&mut self, cell: u32, at: usize, word: u32) {
        put(&mut self.bytes, cell as usize + 4 + at, word);
    }
}

pub(crate) fn put(bytes: &mut [u8], at: usize, word: u32) {
    bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
}

/// The rights that the keys of a file have, each kind once, with its place and how many keys have it.
struct Shared {
    all: Vec<(u32, u32)>,
    known: HashMap<Arc<[u8]>, usize>,
}

impl Shared {
    /// The number of `rights`, which are put into the file when no key had them.
    fn of(&mut self, cells: &mut Cells, rights: &Arc<[u8]>) -> usize {
        if let Some(known) = self.known.get(rights) {
            return *known;
        }
        let mut bytes = b"sk\0\0".to_vec();
        bytes.extend(words(&[0, 0, 0, rights.len() as u32]));
        bytes.extend(&**rights);
        self.all.push((cells.add(&bytes), 0));
        self.known.insert(rights.clone(), self.all.len() - 1);
        self.all.len() - 1
    }

    /// Says of each how many keys have it, and which ones are before and behind it: they are in a ring.
    fn close(&self, cells: &mut Cells) {
        let count = self.all.len();
        for (index, (place, keys)) in self.all.iter().enumerate() {
            let next = self.all[(index + 1) % count].0;
            let last = self.all[(index + count - 1) % count].0;
            for (at, word) in [(4, next), (8, last), (12, *keys)] {
                cells.put(*place, at, word);
            }
        }
    }
}

/// Who may use the first key of a file, and with it each key that nothing else is said of: the system, its administrators
/// and whoever made a key everything. Users, and apps that are kept to themselves, read.
pub fn rights() -> Vec<u8> {
    const ALL: u32 = 0xF003F;
    const READ: u32 = 0x20019;
    /// By who gave the numbers, and these.
    const SYSTEM: (u8, &[u32]) = (5, &[18]);
    const ADMINISTRATORS: (u8, &[u32]) = (5, &[32, 544]);
    const USERS: (u8, &[u32]) = (5, &[32, 545]);
    const MAKER: (u8, &[u32]) = (3, &[0]);
    const APPS: (u8, &[u32]) = (15, &[2, 1]);
    /// Apps with fewer rights yet, where they may read settings. The numbers are the sum of that right's name.
    const LESS: (u8, &[u32]) = (
        15,
        &[
            3, 1024, 1065365936, 1281604716, 3511738428, 1654721687, 432734479, 3232135806,
            4053264122, 3456934681,
        ],
    );
    let who = |(by, numbers): (u8, &[u32])| {
        let mut who = vec![1, numbers.len() as u8, 0, 0, 0, 0, 0, by];
        who.extend(words(numbers));
        who
    };
    let rules = [
        (USERS, READ),
        (ADMINISTRATORS, ALL),
        (SYSTEM, ALL),
        (MAKER, ALL),
        (APPS, READ),
        (LESS, READ),
    ];
    let count = rules.len() as u32;
    let mut list = Vec::new();
    for (whom, may) in rules {
        let whom = who(whom);
        // A rule that allows, for the keys below as well.
        list.extend([0, 2]);
        list.extend((8 + whom.len() as u16).to_le_bytes());
        list.extend(may.to_le_bytes());
        list.extend(whom);
    }
    let (owner, group) = (who(ADMINISTRATORS), who(SYSTEM));
    let list_at = 20 + owner.len() + group.len();
    let mut bytes = vec![1, 0];
    // It has a list, which nothing above changes, and its parts are found by their places in it.
    bytes.extend(0x9004u16.to_le_bytes());
    bytes.extend(words(&[20, 20 + owner.len() as u32, 0, list_at as u32]));
    bytes.extend(owner);
    bytes.extend(group);
    bytes.extend([2, 0]);
    bytes.extend((8 + list.len() as u16).to_le_bytes());
    bytes.extend(count.to_le_bytes());
    bytes.extend(list);
    bytes
}

fn words(all: &[u32]) -> Vec<u8> {
    all.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// A name as it is in a cell, and whether it is of units of 8 bits.
fn spelled(name: &Name) -> (Vec<u8>, bool) {
    let letters = name.0.chars();
    match letters.map(|letter| u8::try_from(letter).ok()).collect() {
        Some(bytes) => (bytes, true),
        None => {
            let units = name.0.encode_utf16().flat_map(u16::to_le_bytes);
            (units.collect(), false)
        }
    }
}

fn add_value(cells: &mut Cells, name: &Name, (kind, bytes): &(u32, Vec<u8>)) -> u32 {
    const HERE: u32 = 1 << 31;
    let len = bytes.len() as u32;
    let (len, at) = match bytes.len() {
        // A short one is in the place of where it would be.
        0..=4 => {
            let mut word = [0; 4];
            word[..bytes.len()].copy_from_slice(bytes);
            (len | HERE, u32::from_le_bytes(word))
        }
        5..=PART => (len, cells.add(bytes)),
        _ => {
            let parts = bytes.chunks(PART).map(|part| {
                let mut whole = part.to_vec();
                whole.resize(PART, 0);
                cells.add(&whole)
            });
            let parts: Vec<u32> = parts.collect();
            let list = cells.add(&words(&parts));
            let mut head = b"db".to_vec();
            head.extend((parts.len() as u16).to_le_bytes());
            head.extend(words(&[list, 0]));
            (len, cells.add(&head))
        }
    };
    let (name, is_short) = spelled(name);
    let mut value = b"vk".to_vec();
    value.extend((name.len() as u16).to_le_bytes());
    value.extend(words(&[len, at, *kind, is_short.into()]));
    value.extend(name);
    cells.add(&value)
}

/// Adds the list of the keys `below` another one, which are in their order. `None` for none.
fn add_list(cells: &mut Cells, below: &[(&Name, u32)]) -> Option<u32> {
    let listed: Vec<[u32; 2]> = (below.iter())
        .map(|(name, place)| [*place, number_of(name)])
        .collect();
    let lists = listed.chunks(LISTED).map(|some| {
        let mut list = b"lh".to_vec();
        list.extend((some.len() as u16).to_le_bytes());
        list.extend(words(&some.concat()));
        cells.add(&list)
    });
    let lists: Vec<u32> = lists.collect();
    match lists[..] {
        [] => None,
        [one] => Some(one),
        _ => {
            let mut list = b"ri".to_vec();
            list.extend((lists.len() as u16).to_le_bytes());
            list.extend(words(&lists));
            Some(cells.add(&list))
        }
    }
}

/// Adds the key `it`, called `name`, and all below it. `rights` is the number of what holds for the key above.
fn add_key(
    cells: &mut Cells,
    (name, it): (&Name, &Settings),
    above: u32,
    rights: usize,
    shared: &mut Shared,
) -> u32 {
    let is_first = above == NOWHERE;
    let rights = match &it.rights {
        Some(own) => shared.of(cells, own),
        None => rights,
    };
    shared.all[rights].1 += 1;
    let (spelling, is_short) = spelled(name);
    let mut bytes = vec![0; 0x4C];
    bytes[..2].copy_from_slice(b"nk");
    // The first key of a file cannot be removed.
    bytes[2] = if is_short { 0x20 } else { 0 } | if is_first { 0xC } else { 0 };
    put(&mut bytes, 0x10, if is_first { 0 } else { above });
    put(&mut bytes, 0x14, it.keys.len() as u32);
    put(&mut bytes, 0x24, it.values.len() as u32);
    for list in [0x1C, 0x20, 0x28, 0x30] {
        put(&mut bytes, list, NOWHERE);
    }
    put(&mut bytes, 0x2C, shared.all[rights].0);
    // How long the longest names are, in units of 16 bits, and the longest value.
    let longest = |names: &mut dyn Iterator<Item = &Name>| {
        let lens = names.map(|name| 2 * name.0.encode_utf16().count());
        lens.max().unwrap_or(0) as u32
    };
    put(&mut bytes, 0x34, longest(&mut it.keys.keys()));
    put(&mut bytes, 0x3C, longest(&mut it.values.keys()));
    let lens = it.values.values().map(|(_, bytes)| bytes.len());
    put(&mut bytes, 0x40, lens.max().unwrap_or(0) as u32);
    bytes[0x48..0x4A].copy_from_slice(&(spelling.len() as u16).to_le_bytes());
    bytes.extend(spelling);
    let at = cells.add(&bytes);

    let below = it.keys.iter().map(|(name, below)| {
        let place = add_key(cells, (name, below), at, rights, shared);
        (name, place)
    });
    let below: Vec<(&Name, u32)> = below.collect();
    if let Some(list) = add_list(cells, &below) {
        cells.put(at, 0x1C, list);
    }
    if !it.values.is_empty() {
        let values: Vec<u32> = (it.values.iter())
            .map(|(name, value)| add_value(cells, name, value))
            .collect();
        let list = cells.add(&words(&values));
        cells.put(at, 0x28, list);
    }
    at
}

/// Puts the sum of the first page there.
pub fn seal(file: &mut [u8]) {
    let sum = file[..508].chunks_exact(4).fold(0, |sum, word| {
        sum ^ u32::from_le_bytes([word[0], word[1], word[2], word[3]])
    });
    put(file, 508, as_sum(sum));
}

/// `sum` as it is written down. Two numbers stand for others.
pub(crate) fn as_sum(sum: u32) -> u32 {
    match sum {
        0 => 1,
        u32::MAX => u32::MAX - 1,
        sum => sum,
    }
}

/// What cannot be read of settings that are to have more.
fn cut() -> String {
    "the settings are cut off or say of themselves what is not so".to_owned()
}

/// A word of the cell at `cell`, which is of the kind `kind`.
fn word(cells: &Cells, cell: u32, kind: &[u8; 2], at: usize) -> Result<u32> {
    let own = cell as usize + 4;
    let found = part(&cells.bytes, own, 2).filter(|found| found == kind);
    let word = found.and_then(|_| u32_at(&cells.bytes, own.checked_add(at)?));
    word.ok_or_else(cut)
}

/// The keys of the list at `list`, which may be one of lists.
fn listed(cells: &Cells, list: u32, depth: u32, into: &mut Vec<u32>) -> Result<()> {
    if list == NOWHERE {
        return Ok(());
    }
    let own = list as usize + 4;
    let bytes = &cells.bytes;
    let kind = part(bytes, own, 2).ok_or_else(cut)?;
    let len = match kind {
        b"lf" | b"lh" => 8,
        b"li" | b"ri" => 4,
        _ => return Err(cut()),
    };
    let count = u16_at(bytes, own + 2).ok_or_else(cut)?;
    for index in 0..usize::from(count) {
        let one = u32_at(bytes, own + 4 + index * len).ok_or_else(cut)?;
        match kind {
            b"ri" if depth == 0 => return Err(cut()),
            b"ri" => listed(cells, one, depth - 1, into)?,
            _ => into.push(one),
        }
    }
    Ok(())
}

/// The name of the key or the value at `cell`, whose length is at `len_at`, and whose letters are at `at`.
fn name_at(cells: &Cells, cell: u32, len_at: usize, at: usize, is_short: bool) -> Result<Name> {
    let own = cell as usize + 4;
    let len = u16_at(&cells.bytes, own + len_at).ok_or_else(cut)?;
    let bytes = part(&cells.bytes, own + at, len.into()).ok_or_else(cut)?;
    Ok(Name::read(bytes, is_short))
}

/// Gives the key at `cell` what `it` has beside its own, and those below it.
fn merge(cells: &mut Cells, cell: u32, it: &Settings) -> Result<()> {
    const KEY: &[u8; 2] = b"nk";
    let at_least = |cells: &mut Cells, at: usize, len: u32| -> Result<()> {
        let had = word(cells, cell, KEY, at)?;
        cells.put(cell, at, had.max(len));
        Ok(())
    };
    let len_of = |name: &Name| 2 * name.0.encode_utf16().count() as u32;
    if !it.values.is_empty() || !it.gone.is_empty() {
        let count = word(cells, cell, KEY, 0x24)?;
        let list = word(cells, cell, KEY, 0x28)? as usize;
        let mut values = Vec::new();
        for index in 0..count as usize {
            let one = u32_at(&cells.bytes, list + 4 + index * 4).ok_or_else(cut)?;
            let is_short = word(cells, one, b"vk", 16)? & 1 != 0;
            values.push((name_at(cells, one, 2, 20, is_short)?, one));
        }
        values.retain(|(name, _)| !it.gone.contains(name));
        for (name, value) in &it.values {
            let place = add_value(cells, name, value);
            match values.iter_mut().find(|(known, _)| known == name) {
                Some(known) => known.1 = place,
                None => values.push((name.clone(), place)),
            }
            at_least(cells, 0x3C, len_of(name))?;
            at_least(cells, 0x40, value.1.len() as u32)?;
        }
        let places: Vec<u32> = values.iter().map(|(_, place)| *place).collect();
        let list = cells.add(&words(&places));
        cells.put(cell, 0x24, places.len() as u32);
        cells.put(cell, 0x28, list);
    }
    if it.keys.is_empty() {
        return Ok(());
    }
    let mut places = Vec::new();
    listed(cells, word(cells, cell, KEY, 0x1C)?, 2, &mut places)?;
    let mut below = BTreeMap::new();
    for place in places {
        let is_short = word(cells, place, KEY, 0)? >> 16 & 0x20 != 0;
        below.insert(name_at(cells, place, 0x48, 0x4C, is_short)?, place);
    }
    let rights = word(cells, cell, KEY, 0x2C)?;
    let had = below.len();
    // The new ones have what holds here.
    let mut shared = Shared {
        all: vec![(rights, 0)],
        known: HashMap::new(),
    };
    for (name, more) in &it.keys {
        if let Some(place) = below.get(name) {
            merge(cells, *place, more)?;
            continue;
        }
        let place = add_key(cells, (name, more), cell, 0, &mut shared);
        below.insert(name.clone(), place);
        at_least(cells, 0x34, len_of(name))?;
    }
    if below.len() > had {
        let below: Vec<(&Name, u32)> = below.iter().map(|(name, at)| (name, *at)).collect();
        let list = add_list(cells, &below).unwrap_or(NOWHERE);
        cells.put(cell, 0x14, below.len() as u32);
        cells.put(cell, 0x1C, list);
        // Who may use the new ones is what holds for this one, which says how many keys it is said for.
        let used = word(cells, rights, b"sk", 12)?;
        cells.put(rights, 12, used + shared.all[0].1);
        // Those that some of them have of their own are put into the ring behind it.
        for (place, keys) in &shared.all[1..] {
            let next = word(cells, rights, b"sk", 4)?;
            for (at, word) in [(4, next), (8, rights), (12, *keys)] {
                cells.put(*place, at, word);
            }
            cells.put(next, 8, *place);
            cells.put(rights, 4, *place);
        }
    }
    Ok(())
}

/// The hive `file` with what `more` has beside it. What it had is where it was, but for lists that are longer now and
/// values that are others, which are behind all others.
pub fn with(file: &[u8], more: &Settings) -> Result<Vec<u8>> {
    let len = u32_at(file, 40).ok_or_else(cut)? as usize;
    let first = u32_at(file, 36).ok_or_else(cut)?;
    let bytes = part(file, CELLS, len).filter(|_| file.starts_with(b"regf"));
    let bytes = bytes.ok_or_else(cut)?.to_vec();
    let mut cells = Cells {
        next: bytes.len(),
        bytes,
    };
    merge(&mut cells, first, more)?;
    cells.close();
    let mut head = file[..CELLS].to_vec();
    put(&mut head, 40, cells.bytes.len() as u32);
    seal(&mut head);
    head.extend(cells.bytes);
    Ok(head)
}

/// The hive called `name` whose first key is `first`.
fn file(name: &str, first: &Settings) -> Vec<u8> {
    let mut cells = Cells::default();
    let mut shared = Shared {
        all: Vec::new(),
        known: HashMap::new(),
    };
    // Rights that no key has are not to be there.
    let own = first.rights.clone();
    let rights = shared.of(&mut cells, &own.unwrap_or_else(|| rights().into()));
    let root = Name("ROOT".to_owned());
    let first = add_key(&mut cells, (&root, first), NOWHERE, rights, &mut shared);
    shared.close(&mut cells);
    cells.close();
    let len = cells.bytes.len();

    let mut file = vec![0; CELLS];
    file[..4].copy_from_slice(b"regf");
    // Written to its end once, in the form 1.5, with what is in use from `first` on.
    for (at, word) in [
        (4, 1),
        (8, 1),
        (20, 1),
        (24, 5),
        (32, 1),
        (36, first),
        (40, len as u32),
        (44, 1),
    ] {
        put(&mut file, at, word);
    }
    for (index, unit) in name.encode_utf16().enumerate() {
        file[48 + index * 2..][..2].copy_from_slice(&unit.to_le_bytes());
    }
    seal(&mut file);
    file.extend(cells.bytes);
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hive::{Hive, Value};

    /// Settings with what a real system has: many keys, long values, and names of other letters.
    fn many() -> Settings {
        let mut all = Settings::default();
        for index in 0..1201 {
            all.key(&format!(r"Many\k{index}")).number("At", index);
        }
        let key = all.key("More\\\u{AC00}");
        key.set("Long", BYTES, (0..40_000u32).map(|it| it as u8).collect());
        key.set("Page", BYTES, vec![7; PART]);
        key.set("Short", BYTES, vec![1, 2, 3]);
        key.text("", "x");
        key.set("None", 0, Vec::new());
        key.text("\u{AC01}", "\u{AC02}");
        all
    }

    #[test]
    fn w_fr4_settings_that_were_written_are_read_as_they_were() {
        let mut all = many();
        // The same key and value by other letters.
        all.key(r"MANY\K7").number("AT", 9);
        let file = all.file("TEST");
        let hive = Hive::read(&file).unwrap();
        let keys = hive.key("many").unwrap().keys().unwrap();
        assert_eq!(keys.len(), 1201);
        // In the order in which the kernel looks for them.
        let names: Vec<_> = keys.iter().map(|key| key.name().to_uppercase()).collect();
        assert!(names.windows(2).all(|two| two[0] < two[1]));
        for index in (0..1201).step_by(7) {
            let key = hive.key(&format!(r"Many\k{index}")).unwrap();
            let expected = if index == 7 { 9 } else { index };
            assert_eq!(key.number("At"), Some(expected));
        }
        let key = hive.key("more\\\u{AC00}").unwrap();
        assert_eq!(key.text("\u{AC01}").as_deref(), Some("\u{AC02}"));
        assert_eq!(key.text("").as_deref(), Some("x"));
        assert_eq!(key.value("Short"), Some(Value::Other));
        let values = key.values().unwrap();
        let expected = all.at("More\\\u{AC00}").unwrap();
        for (name, kind, bytes) in &values {
            let expected = expected.value(name);
            assert_eq!(expected, Some(&(*kind, bytes.clone())), "{name}");
        }
        assert_eq!(values.len(), expected.values.len());
        let found = all.at(r"many\k3").and_then(|key| key.value("at"));
        assert_eq!(found, Some(&(NUMBER, vec![3, 0, 0, 0])));
        assert!(all.at("None").is_none());
    }

    /// How many keys have each of the rights in `file`, by the ring that these are in, both ways round.
    fn ring(file: &[u8]) -> Vec<(Vec<u8>, u32)> {
        let cells = &file[CELLS..];
        let at = |cell: u32, at: usize| u32_at(cells, cell as usize + 4 + at).unwrap();
        let first = at(u32_at(file, 36).unwrap(), 0x2C);
        let (mut all, mut place) = (Vec::new(), first);
        loop {
            let bytes = part(cells, place as usize + 4 + 20, at(place, 16) as usize);
            all.push((bytes.unwrap().to_vec(), at(place, 12)));
            let next = at(place, 4);
            assert_eq!(at(next, 8), place);
            place = next;
            if place == first {
                return all;
            }
        }
    }

    #[test]
    fn w_fr1_a_key_has_the_rights_that_are_said_for_it_and_those_below_have_them_too() {
        let mut all = Settings::default();
        let own: Arc<[u8]> = vec![1; 20].into();
        for name in ["a", "b"] {
            all.key(name).rights = Some(own.clone());
        }
        all.key(r"a\below");
        all.key("c");
        all.key(r"c\d").rights = Some(vec![2; 24].into());
        let file = all.file("TEST");
        let expected = [(rights(), 2), (own.to_vec(), 3), (vec![2; 24], 1)];
        assert_eq!(ring(&file), expected);
        // New ones in a file that has some.
        let mut more = Settings::default();
        more.key(r"c\e").rights = Some(vec![3; 28].into());
        more.key(r"c\f");
        let both = ring(&with(&file, &more).unwrap());
        assert_eq!(both.len(), 4);
        for one in [(rights(), 3), (own.to_vec(), 3), (vec![3; 28], 1)] {
            assert!(both.contains(&one), "{both:?}");
        }
    }

    #[test]
    fn w_fr8_settings_get_more_and_keep_what_they_had() {
        let mut more = Settings::default();
        // One among many, one below a key that has none, a value of a key that has some, and another one in the place of
        // one that is there.
        more.key(r"many\K500x").number("New", 5);
        more.key(r"Many\k3\Below").text("Text", "below");
        more.key(r"Many\k4").text("More", "than a number");
        more.key(r"Many\k5").number("at", 55);
        more.key("New")
            .key("Newer")
            .set("Long", BYTES, vec![9; 20_000]);
        let mut all = many();
        for (path, name) in [
            (r"many\K500x", "New"),
            (r"Many\k4", "More"),
            (r"Many\k5", "at"),
            (r"New\Newer", "Long"),
            (r"Many\k3\Below", "Text"),
        ] {
            let (kind, bytes) = more.at(path).unwrap().value(name).unwrap().clone();
            all.key(path).set(name, kind, bytes);
        }
        let file = with(&many().file("TEST"), &more).unwrap();
        fn same(key: crate::hive::Key<'_>, it: &Settings) {
            let keys = key.keys().unwrap();
            assert_eq!(keys.len(), it.keys.len());
            for (key, (name, below)) in keys.into_iter().zip(&it.keys) {
                assert_eq!(key.name().to_lowercase(), name.as_str().to_lowercase());
                same(key, below);
            }
            let values = key.values().unwrap();
            assert_eq!(values.len(), it.values.len());
            for (name, kind, bytes) in values {
                assert_eq!(it.value(&name), Some(&(kind, bytes)), "{name}");
            }
        }
        same(Hive::read(&file).unwrap().key("").unwrap(), &all);
        assert!(with(&file[..file.len() - CELLS], &more).is_err());
    }

    #[test]
    fn w_fr4_every_cell_of_the_settings_follows_the_one_before() {
        let mut more = Settings::default();
        more.key(
            r"Many
ewelow",
        )
        .number("At", 1);
        let longer = with(&many().file("MANY"), &more).unwrap();
        for file in [
            many().file("MANY"),
            Settings::default().file("NONE"),
            longer,
        ] {
            assert_eq!(file.len() % CELLS, 0);
            assert_eq!(u32_at(&file, 40), Some((file.len() - CELLS) as u32));
            let sum = (0..127).fold(0, |sum, at| sum ^ u32_at(&file, at * 4).unwrap());
            assert_eq!(u32_at(&file, 508), Some(sum));
            let cells = &file[CELLS..];
            let (mut stretch, mut keys, mut said) = (0, 0, 0);
            while stretch < cells.len() {
                assert_eq!(part(cells, stretch, 4), Some(&b"hbin"[..]));
                assert_eq!(u32_at(cells, stretch + 4), Some(stretch as u32));
                let end = stretch + u32_at(cells, stretch + 8).unwrap() as usize;
                assert_eq!(end % CELLS, 0);
                let mut at = stretch + HEAD;
                while at < end {
                    let len = u32_at(cells, at).unwrap() as i32;
                    assert!(len != 0 && len % 8 == 0);
                    match part(cells, at + 4, 2).unwrap() {
                        b"nk" if len < 0 => keys += 1,
                        b"sk" if len < 0 => said = u32_at(cells, at + 16).unwrap(),
                        _ => {}
                    }
                    at += len.unsigned_abs() as usize;
                }
                assert_eq!(at, end);
                stretch = end;
            }
            assert_eq!(keys, said);
        }
    }
}
