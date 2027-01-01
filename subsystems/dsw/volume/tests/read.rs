//! Reads a volume as a file system does, by a reader that shares nothing with what made it.

use std::collections::{BTreeMap, HashMap};
use std::io;

use dsw_volume::disk::{sectors_of_volume, BEFORE};
use dsw_volume::table::{Form, Table};
use dsw_volume::tree::{Contents, Extended, Name, Node, Times, Tree, Which, TOP};
use dsw_volume::volume::Volume;
use dsx_files::bytes::Bytes;

/// Files whose bytes tell which file it is and where.
struct Made;

fn byte(id: u64, at: u64) -> u8 {
    (id * 31 + at * 7 + at / 4096) as u8
}

impl Contents for Made {
    fn read(&self, table: &Table, file: Which, at: u64, into: &mut [u8]) -> io::Result<()> {
        let id = table.node(file).id;
        for (index, into) in into.iter_mut().enumerate() {
            *into = byte(id, at + index as u64);
        }
        Ok(())
    }
}

fn form(sectors: u64) -> Form {
    let large = |unit: u16| {
        let letter = char::from_u32(unit.into()).map(char::to_uppercase);
        let mut large = letter.into_iter().flatten().map(|it| it as u32);
        match (large.next(), large.next()) {
            (Some(one), None) => u16::try_from(one).unwrap_or(unit),
            _ => unit,
        }
    };
    Form {
        sectors,
        before: BEFORE,
        serial: 0x1234_5678_9ABC_DEF0,
        name: "Windows".into(),
        letters: (0..=u16::MAX).map(large).collect(),
        made: 133_500_000_000_000_000,
    }
}

/// A folder with many names, one with few, one file with so many names that its record cannot say where they are, and one
/// with a few too many.
fn tree() -> Tree {
    let time = 133_000_000_000_000_000;
    let times = Times {
        made: time,
        written: time + 10,
        changed: time + 20,
        read: time + 30,
    };
    let node = |is_folder, len, rights| Node {
        is_folder,
        len,
        attributes: 0x20,
        times,
        rights,
        extended: None,
        id: 0,
    };
    // `O:BAG:BAD:(A;OICI;FA;;;WD)`, and the same without what is below it.
    let rights = |flags: u8| {
        let administrators = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0];
        let mut one = vec![
            1, 0, 4, 0x80, 48, 0, 0, 0, 64, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0,
        ];
        one.extend([2, 0, 28, 0, 1, 0, 0, 0, 0, flags, 20, 0, 0xFF, 1, 0x1F, 0]);
        one.extend([1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        one.extend(administrators.repeat(2));
        one
    };
    let mut tree = Tree {
        nodes: vec![node(true, 0, 0)],
        names: Vec::new(),
        rights: vec![rights(3), rights(0), rights(3)],
        extended: vec![
            Extended {
                name: "$ONE".to_owned(),
                value: vec![7; 5],
            },
            Extended {
                name: "$LONGER".to_owned(),
                value: (0..=255).collect(),
            },
        ],
    };
    let mut add = |folder: Which, node: Node, names: &[String]| {
        let of = tree.nodes.len() as Which;
        tree.nodes.push(node);
        tree.names.extend(names.iter().map(|name| Name {
            folder,
            of,
            name: name.clone(),
        }));
        of
    };
    let many = add(TOP, node(true, 0, 2), &["Many".into()]);
    let few = add(TOP, node(true, 0, 0), &["few".into()]);
    for index in 0..5000u64 {
        // In no order, and of every length.
        let number = index * 7919 % 5000;
        let name = format!("{}{number}", "aBcD-é".repeat(index as usize % 30));
        add(many, node(false, index % 9000, 1), &[name]);
    }
    let below = add(few, node(true, 0, 1), &["x".repeat(255)]);
    add(below, node(false, 3 << 20, 1), &["Large.bin".into()]);
    add(few, node(false, 0, 1), &["empty".into()]);
    for (prefix, count) in [("few", 12), ("many", 900)] {
        let names: Vec<_> = (0..count)
            .map(|index| format!("{prefix}{} {index}", " of it".repeat(index % 9)))
            .collect();
        add(few, node(false, 10_000, 1), &names);
    }
    for (id, node) in (1..).zip(&mut tree.nodes) {
        node.id = id;
    }
    // Of the last four files, one with names that would have room without it, and one with a list of attributes that is
    // elsewhere.
    for (of, node) in tree.nodes.iter_mut().rev().take(4).enumerate() {
        node.extended = Some(of as u32 % 2);
    }
    tree
}

fn volume(len: u64) -> Volume<Made> {
    volume_with(form(sectors_of_volume(len).unwrap()))
}

fn volume_with(form: Form) -> Volume<Made> {
    let table = Table::new(tree(), form).unwrap();
    Volume {
        table,
        contents: Made,
    }
}

fn half(bytes: &[u8], at: usize) -> usize {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()).into()
}

fn number(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Puts back what the ends of the sectors had, once each has the number that says that it was written.
fn opened(mut bytes: Vec<u8>, mark: &[u8]) -> Vec<u8> {
    assert_eq!(&bytes[..4], mark);
    let (at, count) = (half(&bytes, 4), half(&bytes, 6));
    assert_eq!(count, bytes.len() / 512 + 1);
    for sector in 1..count {
        let end = sector * 512 - 2;
        assert_eq!(half(&bytes, end), half(&bytes, at));
        let had = [bytes[at + sector * 2], bytes[at + sector * 2 + 1]];
        bytes[end..end + 2].copy_from_slice(&had);
    }
    bytes
}

/// An attribute: its kind, its name, and its bytes.
type Held = BTreeMap<(usize, String), Vec<u8>>;

struct Reader<'a> {
    volume: &'a dyn Bytes,
    /// All records, with what was at the ends of their sectors.
    records: Vec<Vec<u8>>,
    /// Which clusters something is in, to see that nothing is in one twice.
    used: Vec<bool>,
}

fn text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks(2)
        .map(|two| u16::from_le_bytes([two[0], two[1]]))
        .collect();
    String::from_utf16(&units).unwrap()
}

/// The attributes of a record as they are there: the kind, the number, and all of each.
fn attributes(record: &[u8]) -> Vec<(usize, usize, &[u8])> {
    let (mut all, mut at) = (Vec::new(), half(record, 0x14));
    while number(record, at) != 0xFFFF_FFFF {
        let len = number(record, at + 4);
        assert!(len >= 0x18 && len % 8 == 0 && at + len < record.len());
        all.push((
            number(record, at),
            half(record, at + 14),
            &record[at..at + len],
        ));
        at += len;
    }
    assert_eq!(number(record, 0x18), at + 8);
    assert!(all.is_sorted_by_key(|(kind, ..)| *kind));
    all
}

impl<'a> Reader<'a> {
    fn new(volume: &'a dyn Bytes) -> Reader<'a> {
        let boot = volume.take(0, 512).unwrap();
        assert_eq!(&boot[3..11], b"NTFS    ");
        assert_eq!(
            (half(&boot, 11), boot[13], half(&boot, 510)),
            (512, 8, 0xAA55)
        );
        let clusters = word(&boot, 0x28) / 8;
        let mut reader = Reader {
            volume,
            records: Vec::new(),
            used: vec![false; clusters as usize],
        };
        let records = word(&boot, 0x30) * 4096;
        let first = opened(volume.take(records, 1024).unwrap(), b"FILE");
        let all = attributes(&first);
        let (.., data) = all.iter().find(|(kind, ..)| *kind == 0x80).unwrap();
        let data = reader.value(data);
        reader.used.fill(false);
        let each = data.chunks(1024).map(|one| opened(one.to_vec(), b"FILE"));
        reader.records = each.collect();
        for (index, record) in reader.records.iter().enumerate() {
            assert_eq!(number(record, 0x2C), index);
        }
        let copy = volume.take(word(&boot, 0x38) * 4096, 4096).unwrap();
        assert!(copy == data[..4096]);
        reader
    }

    fn value(&mut self, attribute: &[u8]) -> Vec<u8> {
        if attribute[8] == 0 {
            let at = half(attribute, 0x14);
            return attribute[at..at + number(attribute, 0x10)].to_vec();
        }
        let len = word(attribute, 0x30) as usize;
        assert_eq!(word(attribute, 0x28), len.next_multiple_of(4096) as u64);
        let (mut at, mut cluster, mut count) = (half(attribute, 0x20), 0i64, 0);
        let mut bytes = Vec::new();
        while attribute[at] != 0 {
            let lens = [attribute[at] & 15, attribute[at] >> 4].map(usize::from);
            let signed = |len: usize, from: usize| {
                let mut word = [if attribute[from + len - 1] >> 7 == 1 {
                    0xFF
                } else {
                    0
                }; 8];
                word[..len].copy_from_slice(&attribute[from..from + len]);
                i64::from_le_bytes(word)
            };
            let clusters = signed(lens[0], at + 1) as u64;
            count += clusters;
            if lens[1] == 0 {
                // Nowhere. Only the file of broken clusters is so, and it is as long as the volume.
                assert_eq!(
                    (clusters as usize, word(attribute, 0x38)),
                    (self.used.len(), 0)
                );
                return Vec::new();
            }
            cluster += signed(lens[1], at + 1 + lens[0]);
            for used in &mut self.used[cluster as usize..][..clusters as usize] {
                assert!(!std::mem::replace(used, true), "two are in one cluster");
            }
            let read = self
                .volume
                .take(cluster as u64 * 4096, clusters as usize * 4096);
            bytes.extend(read.unwrap());
            at += 1 + lens[0] + lens[1];
        }
        assert_eq!(word(attribute, 0x18), count - 1);
        assert_eq!(word(attribute, 0x38) as usize, len);
        assert!(bytes[len..].iter().all(|byte| *byte == 0xFF || *byte == 0));
        bytes.truncate(len);
        bytes
    }

    /// All that the record `index` and its further ones hold, and its names.
    fn held(&mut self, index: usize) -> (Held, Vec<Vec<u8>>) {
        let (mut held, mut names) = (Held::new(), Vec::new());
        let mut take = |reader: &mut Self, attribute: &[u8]| {
            let name_at = half(attribute, 10);
            let name = text(&attribute[name_at..name_at + usize::from(attribute[9]) * 2]);
            let value = reader.value(attribute);
            match number(attribute, 0) {
                0x30 => names.push(value),
                kind => assert!(held.insert((kind, name), value).is_none()),
            }
        };
        let record = self.records[index].clone();
        let all = attributes(&record);
        let list = all.iter().find(|(kind, ..)| *kind == 0x20);
        let Some((.., list)) = list else {
            all.iter().for_each(|(.., one)| take(self, one));
            return (held, names);
        };
        let list = self.value(list);
        for entry in list.chunks(32) {
            let (from, sequence) = (word(entry, 16) & 0xFFFF_FFFF_FFFF, half(entry, 22));
            let further = self.records[from as usize].clone();
            assert_eq!(
                (half(&further, 0x10), half(&further, 0x16) & 1),
                (sequence, 1)
            );
            if from as usize != index {
                assert_eq!(word(&further, 0x20) & 0xFFFF_FFFF_FFFF, index as u64);
            }
            let all = attributes(&further);
            let mut found = all
                .iter()
                .filter(|(kind, it, _)| (*kind, *it) == (number(entry, 0), half(entry, 24)));
            take(self, found.next().unwrap().2);
            assert!(found.next().is_none());
        }
        (held, names)
    }

    /// The entries of a list in their order, each without what leads to another block.
    fn entries(held: &Held, name: &str) -> Vec<Vec<u8>> {
        let part = |kind: usize| held.get(&(kind, name.to_owned()));
        let root = part(0x90).unwrap();
        let blocks = part(0xA0).map(Vec::as_slice).unwrap_or_default();
        let (mut all, mut seen) = (Vec::new(), 0);
        Self::level(&root[16..], blocks, &mut all, &mut seen);
        assert_eq!(seen, blocks.len() / 4096);
        let bits = part(0xB0).map(Vec::as_slice).unwrap_or_default();
        let bits: u32 = bits.iter().map(|byte| byte.count_ones()).sum();
        assert_eq!(bits as usize, seen);
        all
    }

    fn level(list: &[u8], blocks: &[u8], all: &mut Vec<Vec<u8>>, seen: &mut usize) {
        let mut at = number(list, 0);
        loop {
            let (len, flags) = (half(list, at + 8), half(list, at + 12));
            let mut end = at + len;
            if flags & 1 != 0 {
                end -= 8;
                let block = word(list, end) as usize;
                let bytes = blocks[block * 4096..][..4096].to_vec();
                let bytes = opened(bytes, b"INDX");
                assert_eq!(word(&bytes, 16) as usize, block);
                *seen += 1;
                Self::level(&bytes[24..], blocks, all, seen);
            }
            if flags & 2 != 0 {
                assert_eq!(at + len, number(list, 4));
                return;
            }
            all.push(list[at..end].to_vec());
            at += len;
        }
    }
}

/// What names a file from elsewhere, by the folder and the name.
type Names = HashMap<(u64, String), u64>;

/// Looks at all of the volume, which has what is in `given`. The names, and the records.
fn check(given: &Tree, volume: &Volume<Made>) -> (Names, Vec<Vec<u8>>) {
    let mut reader = Reader::new(volume);
    let large = form(1).letters;
    let mut names = Names::new();
    let mut held = HashMap::new();
    let mut in_use = Vec::new();
    for index in 0..reader.records.len() {
        let flags = half(&reader.records[index], 0x16);
        in_use.push(flags & 1 == 1);
        if flags & 1 == 0 || word(&reader.records[index], 0x20) != 0 {
            continue;
        }
        let (all, its_names) = reader.held(index);
        assert_eq!(half(&reader.records[index], 0x12), its_names.len());
        let own = index as u64 | (half(&reader.records[index], 0x10) as u64) << 48;
        for name in its_names {
            let known = names.insert((word(&name, 0), text(&name[66..])), own);
            assert!(known.is_none());
        }
        held.insert(index as u64, all);
    }
    // The lists of the folders say the same as the files do, in their order.
    let mut listed = 0;
    for (folder, all) in &held {
        if half(&reader.records[*folder as usize], 0x16) & 2 == 0 {
            continue;
        }
        let entries = Reader::entries(all, "$I30");
        let own = folder | (half(&reader.records[*folder as usize], 0x10) as u64) << 48;
        let order = |entry: &Vec<u8>| -> Vec<u16> {
            let name = text(&entry[16 + 66..16 + half(entry, 10)]);
            name.encode_utf16().map(|it| large[it as usize]).collect()
        };
        assert!(entries.is_sorted_by_key(order));
        for entry in &entries {
            let name = text(&entry[16 + 66..16 + half(entry, 10)]);
            assert_eq!(names[&(own, name)], word(entry, 0));
        }
        listed += entries.len();
    }
    assert_eq!(listed, names.len());

    // What the tree has is there, by the way from the top.
    let top = 5 | 5u64 << 48;
    let mut places = vec![top; given.nodes.len()];
    let mut found = 0;
    for name in &given.names {
        let place = names[&(places[name.folder as usize], name.name.clone())];
        assert!(places[name.of as usize] == top || places[name.of as usize] == place);
        places[name.of as usize] = place;
        found += 1;
    }
    assert_eq!(found + 15, names.len());
    for (of, node) in given.nodes.iter().enumerate() {
        let all = &held[&(places[of] & 0xFFFF_FFFF)];
        let times = &all[&(0x10, String::new())];
        assert_eq!(word(times, 0), node.times.made);
        // The top folder is hidden and of the system, whatever it is made of.
        let is_top = of == TOP as usize;
        assert_eq!(number(times, 32), if is_top { 6 } else { 0x20 });
        // Two of the three rights are the same.
        let right = number(times, 0x34);
        assert_eq!(right, [0x101, 0x102, 0x101][node.rights as usize]);
        if !node.is_folder {
            let bytes = &all[&(0x80, String::new())];
            assert_eq!(bytes.len() as u64, node.len);
            assert!((0..).zip(bytes).all(|(at, it)| *it == byte(node.id, at)));
        }
        let of_kind = |kind: usize| all.get(&(kind, String::new()));
        let Some(extended) = node.extended else {
            assert!(of_kind(0xD0).is_none() && of_kind(0xE0).is_none());
            continue;
        };
        // One entry: how long it is, how long its name and its value are, and these, with a zero between them.
        let (one, bytes) = (&given.extended[extended as usize], of_kind(0xE0).unwrap());
        let (len, end) = (one.name.len(), 9 + one.name.len() + one.value.len());
        assert_eq!((number(bytes, 0), bytes.len() % 4), (bytes.len(), 0));
        assert_eq!((bytes[4], bytes[5] as usize), (0, len));
        assert_eq!(half(bytes, 6), one.value.len());
        assert_eq!(&bytes[8..8 + len], one.name.as_bytes());
        assert_eq!((bytes[8 + len], &bytes[9 + len..end]), (0, &one.value[..]));
        assert!(bytes.len() - end < 4);
        let about = of_kind(0xD0).unwrap();
        assert_eq!((half(about, 0), half(about, 2)), (end - 4, 0));
        assert_eq!((number(about, 4), about.len()), (bytes.len(), 8));
    }
    // The rights are found by their number, and are what was told.
    let all = &held[&9];
    let stream = &all[&(0x80, "$SDS".to_owned())];
    for (index, entry) in Reader::entries(all, "$SII").iter().enumerate() {
        assert_eq!(number(entry, 16), 0x100 + index);
        let (at, len) = (word(entry, 28) as usize, number(entry, 36));
        assert!(stream[at..at + 20] == entry[20..40]);
        assert!(stream[at..at + len] == stream[at + (256 << 10)..][..len]);
        if index > 0 {
            assert!(stream[at + 20..at + len] == given.rights[index - 1]);
        }
    }
    assert_eq!(Reader::entries(all, "$SDH").len(), 3);

    // The bits say what is in use, of the clusters and of the records.
    let is_set = |bits: &[u8], index: usize| bits[index / 8] >> (index % 8) & 1 == 1;
    let bits = &held[&6][&(0x80, String::new())];
    for (index, used) in reader.used.iter().enumerate() {
        assert_eq!(is_set(bits, index), *used, "cluster {index}");
    }
    assert!((reader.used.len()..bits.len() * 8).all(|index| is_set(bits, index)));
    let bits = &held[&0][&(0xB0, String::new())];
    for (index, used) in in_use.iter().enumerate() {
        assert_eq!(is_set(bits, index), *used, "record {index}");
    }
    (names, reader.records)
}

#[test]
fn w_fr8_every_file_of_a_volume_is_found_and_no_cluster_is_of_two() {
    check(&tree(), &volume(1 << 30));
}

#[test]
fn w_fr8_what_is_still_the_same_is_where_it_was() {
    let old_tree = tree();
    let old = volume(1 << 30);
    let (old_names, old_records) = check(&old_tree, &old);
    let mut new_tree = old_tree.clone();
    let id = |tree: &Tree, name: &str| {
        let found = tree.names.iter().find(|one| one.name == name);
        found.unwrap().of as usize
    };
    // The first that holds much is another one of the same name, one more holds something else, one is new, and the last
    // is gone.
    let [replaced, written] = [id(&new_tree, "Large.bin"), id(&new_tree, "few 0")];
    new_tree.nodes[replaced].id = 1 << 40;
    new_tree.nodes[written].times.written += 1;
    let new = new_tree.nodes.len();
    new_tree.nodes.push(Node {
        id: 1 << 41,
        ..new_tree.nodes[written].clone()
    });
    new_tree.names.push(Name {
        folder: 1,
        of: new as Which,
        name: "a new one".into(),
    });
    let gone = id(&new_tree, "empty");
    new_tree.names.retain(|one| one.of as usize != gone);
    new_tree.nodes.swap_remove(gone);
    // The new one has the number of the one that is gone.
    let moved = new_tree
        .names
        .iter_mut()
        .filter(|one| one.of as usize == new);
    moved.for_each(|one| one.of = gone as Which);

    let file = Table::file(new_tree.clone(), old.table.form(), Some(&old.table)).unwrap();
    let new = Volume {
        table: Table::open(std::sync::Arc::new(file)).unwrap(),
        contents: Made,
    };
    let (names, records) = check(&new_tree, &new);
    let mut same = 0;
    let mut other = Vec::new();
    for (key, known) in &old_names {
        let Some(now) = names.get(key) else {
            assert_eq!(key.1, "empty");
            continue;
        };
        assert_eq!(now, known, "{}", key.1);
        let record = (known & 0xFFFF_FFFF) as usize;
        match old_records[record] == records[record] {
            true => same += 1,
            false => other.push(key.1.clone()),
        }
    }
    // One is new, and one is gone.
    assert_eq!(old_names.len(), names.len());
    // Beside these two, the folder with the new one has one name more, and NTFS's own files tell of all.
    assert!(other.contains(&"Large.bin".to_owned()) && other.contains(&"few 0".to_owned()));
    assert!(same + 20 > old_names.len() - 12, "{same} and {other:?}");
    // The new one has a record that was nobody's.
    let new = names.iter().find(|((_, name), _)| name == "a new one");
    let record = (new.unwrap().1 & 0xFFFF_FFFF) as usize;
    assert_eq!(half(&old_records[record], 0x16) & 1, 0);
}

#[test]
fn w_fr8_a_part_of_a_volume_is_as_it_is_in_the_whole() {
    let volume = volume(200 << 20);
    let len = 90 << 20;
    let whole = volume.take(0, len).unwrap();
    let mut at = 1;
    for step in 0..2000 {
        let count = 1 + step * 37 % 9000;
        let part = volume.take(at as u64, count).unwrap();
        assert!(part == whole[at..at + count], "{at}");
        at = (at + 48_611 * (step + 1)) % (len - 10_000);
    }
    let last = volume.len();
    assert!(volume.take(last - 512, 512).unwrap() == whole[..512]);
    assert!(volume.take(last - 511, 512).is_err());
}

#[test]
fn w_fr8_a_tree_that_no_volume_can_have_is_refused() {
    let refused = |change: &dyn Fn(&mut Tree)| {
        let mut one = tree();
        change(&mut one);
        Table::new(one, form(1 << 21)).err().unwrap()
    };
    let same = refused(&|tree| tree.names[5].name = tree.names[6].name.clone());
    assert!(same.contains("twice"), "{same}");
    assert!(refused(&|tree| tree.names[0].name = "a/b".into()).contains("a/b"));
    assert!(refused(&|tree| tree.nodes.push(Node::default())).contains("no name"));
    // Two folders that are in each other.
    let round = refused(&|tree| {
        (tree.names[0].folder, tree.names[1].folder) = (2, 1);
    });
    assert!(round.contains("in itself"), "{round}");
    let small = Table::new(tree(), form(1000)).err().unwrap();
    assert!(small.contains("the volume has"), "{small}");
}

/// The volume of the tests with the large letters of the Windows that it runs on.
#[cfg(windows)]
fn as_windows_has(sectors: u64) -> Volume<Made> {
    use dsw_volume::letters;
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let letters = std::fs::read(system.join("System32").join(letters::FILE)).unwrap();
    volume_with(Form {
        letters: letters::large(&letters).unwrap(),
        ..form(sectors)
    })
}

/// What a record of one of NTFS's own files says, by names. What is different on every volume is left out: places, times
/// and lengths of what depends on how large the volume is.
#[cfg(windows)]
fn told(record: &[u8]) -> BTreeMap<String, String> {
    let mut told = BTreeMap::new();
    let mut say = |what: String, number: usize| told.insert(what, format!("{number:#x}"));
    say("sequence".into(), half(record, 0x10));
    say("names".into(), half(record, 0x12));
    say("flags".into(), half(record, 0x16));
    for (kind, _, one) in attributes(record) {
        let name_at = half(one, 10);
        let name = text(&one[name_at..name_at + usize::from(one[9]) * 2]);
        let of = format!("attribute {kind:#x} {name}");
        say(format!("{of}: elsewhere"), one[8].into());
        say(format!("{of}: flags"), half(one, 12));
        if one[8] != 0 {
            let [room, len, there] = [0x28, 0x30, 0x38].map(|at| word(one, at));
            say(format!("{of}: is filled"), usize::from(len == there));
            say(format!("{of}: has room"), usize::from(room >= len));
            continue;
        }
        let value = &one[half(one, 0x14)..][..number(one, 0x10)];
        say(format!("{of}: length"), value.len());
        say(format!("{of}: is listed"), one[0x16].into());
        match kind {
            0x10 => {
                say(format!("{of}: attributes"), number(value, 0x20));
                if value.len() > 0x34 {
                    say(format!("{of}: rights"), number(value, 0x34));
                }
            }
            0x30 => {
                say(format!("{of}: attributes"), number(value, 0x38));
                say(format!("{of}: beside"), number(value, 0x3C));
                say(format!("{of}: rules"), value[0x41].into());
                say(
                    format!("{of}: has bytes"),
                    usize::from(word(value, 0x30) > 0),
                );
            }
            0x70 => {
                say(format!("{of}: version"), half(value, 8));
                say(format!("{of}: flags of the volume"), half(value, 10));
            }
            0x80 if name == "$Info" => {
                for at in (0..value.len() - 3).step_by(4) {
                    say(format!("{of}: word at {at:#x}"), number(value, at));
                }
            }
            0x90 => {
                for (at, what) in [(0, "of"), (4, "order"), (8, "block"), (12, "clusters")] {
                    say(format!("{of}: {what}"), number(value, at));
                }
                // Behind the head of the list, the first entry.
                say(format!("{of}: leads"), number(value, 28));
                say(format!("{of}: first length"), half(value, 32 + 8));
                say(format!("{of}: first flags"), half(value, 32 + 12));
            }
            _ => {}
        }
    }
    told
}

/// Says how NTFS's own files are on a volume that Windows formats, where they are not so on ours. It is for whoever looks
/// for what `chkdsk` means. Nothing of that volume is kept, and only numbers of these fields are said.
#[cfg(windows)]
#[test]
#[ignore = "needs an administrator of Windows, and attaches a disk"]
fn w_fr8_the_files_of_ntfs_are_compared_with_those_that_windows_makes() {
    use std::process::Command;
    use std::sync::Mutex;

    let path = std::env::temp_dir().join(format!("dsw-formatted-{}.vhd", std::process::id()));
    let script = r#"
        $ErrorActionPreference = 'Stop'
        $image = $env:DSW_VOLUME
        $steps = "create vdisk file=`"$image`" maximum=256 type=fixed", "select vdisk file=`"$image`"",
            'attach vdisk', 'convert gpt', 'create partition primary', 'format fs=ntfs quick label=Windows'
        $said = $steps | diskpart
        if ($LASTEXITCODE -ne 0) { throw ($said -join "`n") }
        $parts = Get-DiskImage -ImagePath $image | Get-Disk | Get-Partition
        $path = ($parts | Where-Object Type -eq 'Basic').AccessPaths | Where-Object { $_ -like '\\?\Volume*' }
        "path:$path"
    "#;
    let ask = |script: &str| {
        let mut ran = Command::new("powershell");
        let ran = ran.args(["-NoProfile", "-NonInteractive", "-Command", script]);
        ran.env("DSW_VOLUME", &path).output().unwrap()
    };
    let ran = ask(script);
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    let found = said
        .lines()
        .find_map(|line| line.trim().strip_prefix("path:"));
    let look = |found: &str| -> io::Result<()> {
        let theirs = Mutex::new(std::fs::File::open(found.trim_end_matches('\\'))?);
        let boot = theirs.take(0, 512)?;
        let ours = as_windows_has(word(&boot, 0x28) + 1);
        for (at, what) in [(13, "sectors"), (0x40, "record"), (0x44, "block")] {
            println!("boot: {what}: ours and Windows' {:#x}", boot[at]);
        }
        // None for one that was never written.
        let records = |volume: &dyn Bytes| -> io::Result<Vec<Option<Vec<u8>>>> {
            let first = word(&volume.take(0, 512)?, 0x30) * 4096;
            let all = volume.take(first, 32 * 1024)?;
            let all = all.chunks(1024).map(|one| {
                let is_there = one.starts_with(b"FILE");
                is_there.then(|| opened(one.to_vec(), b"FILE"))
            });
            Ok(all.collect())
        };
        let (own, other) = (records(&ours)?, records(&theirs)?);
        let mut different = 0;
        for (index, (own, other)) in own.iter().zip(&other).enumerate() {
            let (Some(own), Some(other)) = (own, other) else {
                let is = |one: &Option<_>| if one.is_some() { "a record" } else { "nothing" };
                println!(
                    "record {index:#x}: ours {}, Windows' {}",
                    is(own),
                    is(other)
                );
                continue;
            };
            let (own, other) = (told(own), told(other));
            let all: std::collections::BTreeSet<_> = own.keys().chain(other.keys()).collect();
            for what in all {
                let none = "nothing".to_owned();
                let (own, other) = (own.get(what), other.get(what));
                if own != other {
                    different += 1;
                    let (own, other) = (own.unwrap_or(&none), other.unwrap_or(&none));
                    println!("record {index:#x}: {what}: ours {own}, Windows' {other}");
                }
            }
        }
        println!("{different} are different");
        let letters = |volume: &dyn Bytes, record: &[u8]| {
            let boot = volume.take(0, 512).unwrap();
            let mut reader = Reader {
                volume,
                records: Vec::new(),
                used: vec![false; word(&boot, 0x28) as usize / 8],
            };
            let all = attributes(record);
            let data = all
                .iter()
                .find(|(kind, _, one)| *kind == 0x80 && one[9] == 0);
            reader.value(data.unwrap().2)
        };
        let (own, other) = (
            letters(&ours, own[10].as_ref().unwrap()),
            letters(&theirs, other[10].as_ref().unwrap()),
        );
        println!(
            "letters: ours {} bytes, Windows' {}",
            own.len(),
            other.len()
        );
        let pairs = own.chunks(2).zip(other.chunks(2)).enumerate();
        let pairs: Vec<_> = pairs.filter(|(_, (own, other))| own != other).collect();
        println!("letters: {} are different", pairs.len());
        for (unit, (own, other)) in pairs.iter().take(40) {
            println!(
                "letter {unit:#x}: ours {:#x}, Windows' {:#x}",
                half(own, 0),
                half(other, 0)
            );
        }
        Ok(())
    };
    let looked = found.map(look);
    ask("Dismount-DiskImage -ImagePath $env:DSW_VOLUME");
    let _ = std::fs::remove_file(&path);
    let why = String::from_utf8_lossy(&ran.stderr);
    looked.unwrap_or_else(|| panic!("{said}{why}")).unwrap();
}

#[test]
fn w_fr8_all_files_are_found_by_going_through_their_records() {
    let volume = volume(1 << 30);
    let table = &volume.table;
    let found = dsw_volume::file::all(&volume).unwrap();
    let mut of_the_tree = 0;
    for which in 1..table.count() {
        let (at, sequence) = table.record_of(which);
        let one = found.iter().find(|one| one.at == at).unwrap();
        assert_eq!((&*one.path, one.sequence), (&*table.path(which), sequence));
        assert_eq!(one.is_folder, table.node(which).is_folder);
        of_the_tree += 1;
    }
    // The others are NTFS's own.
    let own = found.iter().filter(|one| one.path.starts_with('$'));
    assert_eq!(own.count() + of_the_tree, found.len());
}

#[test]
fn w_fr8_a_file_is_read_by_its_record_alone() {
    use dsw_volume::file::Place;

    let volume = volume(1 << 30);
    let table = &volume.table;
    let mut lens = Vec::new();
    for which in (0..table.count()).filter(|which| !table.node(*which).is_folder) {
        let node = table.node(which);
        let (at, sequence) = table.record_of(which);
        // One with so many names that its record only says where the others are is not read so.
        let Ok(place) = Place::read(&volume, at, sequence) else {
            assert!(table.names_of(which).len() > 10);
            continue;
        };
        let place = place.unwrap();
        let bytes = place.bytes(&volume).unwrap();
        assert_eq!(bytes.len() as u64, node.len);
        assert!((0..).zip(&bytes).all(|(at, it)| *it == byte(node.id, at)));
        assert_eq!(place.room(), node.len);
        // It was another file's before, or will be.
        assert_eq!(Place::read(&volume, at, sequence + 1).unwrap(), None);
        lens.push(node.len);
    }
    assert!(lens.len() > 5000 && lens.contains(&0) && lens.contains(&(3 << 20)));
    let name = &table.names_of(table.count() - 1)[0].1;
    let found = table.find(&format!(r"FEW\{name}"));
    assert_eq!(found, Some(table.count() - 1));
    assert_eq!(table.find(r"few\none"), None);
}

/// Windows itself looks after such a volume, and reads its files. A disk is attached to this computer for it.
#[cfg(windows)]
#[test]
#[ignore = "needs an administrator of Windows, and attaches a disk"]
fn w_fr8_windows_finds_nothing_wrong_with_a_volume() {
    use dsw_volume::disk::Disk;
    use std::io::Write;
    use std::process::Command;

    let len = 256u64 << 20;
    // It compares the letters with its own.
    let sectors = sectors_of_volume(len).unwrap();
    let disk = Disk::new(as_windows_has(sectors), sectors, [7; 16], [9; 16]);
    let path = std::env::temp_dir().join(format!("dsw-volume-{}.vhd", std::process::id()));
    let mut file = std::fs::File::create(&path).unwrap();
    for at in (0..len).step_by(1 << 20) {
        file.write_all(&disk.take(at, 1 << 20).unwrap()).unwrap();
    }
    file.write_all(&dsw_volume::disk::end_of_vhd(len, [7; 16]))
        .unwrap();
    drop(file);
    // Windows may write to it, as to every disk: it has no journal of NTFS's yet, and is not looked into without one.
    let script = r#"
        $ErrorActionPreference = 'Stop'
        $image = $env:DSW_VOLUME
        $disk = Mount-DiskImage -ImagePath $image -StorageType VHD -PassThru | Get-Disk
        try {
            $letter = ($disk | Get-Partition | Where-Object DriveLetter | Select-Object -First 1).DriveLetter
            if (-not $letter) { throw 'Windows gave the volume no letter' }
            chkdsk "${letter}:"
            if ($LASTEXITCODE -ne 0) { throw "chkdsk ended with $LASTEXITCODE" }
            # PowerShell itself does not always know a drive that came after it began, and Windows does.
            "names: $([IO.Directory]::GetFileSystemEntries("${letter}:\Many").Count)"
            $large = [IO.Directory]::GetFiles("${letter}:\few", 'Large.bin', 'AllDirectories')[0]
            $file = [IO.File]::OpenRead($large)
            "sum: $([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($file)))"
            $file.Dispose()
            "links: $([IO.Directory]::GetFileSystemEntries("${letter}:\few", 'many*').Count)"
        } finally {
            Dismount-DiskImage -ImagePath $image | Out-Null
        }
    "#;
    let ran = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("DSW_VOLUME", &path)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    let all = format!("{said}{}", String::from_utf8_lossy(&ran.stderr));
    println!("{all}");
    std::fs::remove_file(&path).unwrap();
    assert!(ran.status.success(), "Windows says:\n{all}");
    assert!(said.contains("names: 5000"));
    assert!(said.contains("links: 900"));
    assert!(said.contains("sum: "));
}
