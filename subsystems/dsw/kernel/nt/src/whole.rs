//! Whether a file of settings is whole: looked at as the kernel looks at it when it loads one, before a guest has it. The
//! kernel stops with no more than a number when one cell is wrong, long after the file was made.

use crate::bytes::{part, u16_at, u32_at};
use crate::hive::CELLS;
use crate::settings::{number_of, Name, EXPANDING_TEXT, TEXT, TEXTS};
use crate::Result;

/// How long the head of a stretch of cells is.
const HEAD: usize = 32;
/// The longest value that is in one cell.
const PART: usize = 16344;
const NOWHERE: u32 = u32::MAX;

/// A text in the file: where it begins, how many bytes it has, and whether its letters have 16 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Text {
    pub at: usize,
    pub len: usize,
    pub is_wide: bool,
}

/// A file as it is gone through.
struct Looked<'a> {
    bytes: &'a [u8],
    /// Where each cell is, how long it is and whether it is in use, in the order of their places. And whether anybody
    /// named it so far.
    cells: Vec<(u32, u32, bool)>,
    is_named: Vec<bool>,
    /// The rights by their cells, with how many keys have each.
    rights: Vec<(u32, u32)>,
    /// Where the texts are in the file: the values that are some, and the names of values that have letters of 8 bits.
    texts: Vec<Text>,
}

fn cells(bytes: &[u8]) -> Result<Vec<(u32, u32, bool)>> {
    let mut all = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let head = part(bytes, at, HEAD).filter(|head| head.starts_with(b"hbin"));
        let head = head.ok_or_else(|| format!("no stretch of cells begins at {at:#x}"))?;
        let len = u32_at(head, 8).unwrap_or(0) as usize;
        let is_whole = u32_at(head, 4) == Some(at as u32) && len > 0 && len % CELLS == 0;
        let end = at
            .checked_add(len)
            .filter(|end| is_whole && *end <= bytes.len());
        let end = end.ok_or_else(|| format!("the stretch at {at:#x} is not as long as it says"))?;
        let mut cell = at + HEAD;
        while cell < end {
            let len = u32_at(bytes, cell).unwrap_or(0) as i32;
            let long = len.unsigned_abs() as usize;
            if long == 0 || long % 8 != 0 || long > end - cell {
                return Err(format!("the cell at {cell:#x} says that it is {len} long"));
            }
            all.push((cell as u32, long as u32, len < 0));
            cell += long;
        }
        at = end;
    }
    Ok(all)
}

impl<'a> Looked<'a> {
    /// What is in the cell at `at`, which nothing else may name but for rights.
    fn cell(&mut self, at: u32, is_shared: bool) -> Result<&'a [u8]> {
        let found = self.cells.binary_search_by_key(&at, |(place, ..)| *place);
        let index = found.map_err(|_| format!("there is no cell at {at:#x}"))?;
        let (_, len, is_used) = self.cells[index];
        if !is_used {
            return Err(format!("the cell at {at:#x} is not in use"));
        }
        if std::mem::replace(&mut self.is_named[index], true) && !is_shared {
            return Err(format!("the cell at {at:#x} is of two"));
        }
        let bytes = part(self.bytes, at as usize + 4, len as usize - 4);
        bytes.ok_or_else(|| "it is cut off".to_owned())
    }

    /// The keys that the list at `at` has, each with the number of its name where the list says one.
    fn listed(&mut self, at: u32, deep: u32, into: &mut Vec<(u32, Option<u32>)>) -> Result<()> {
        let list = self.cell(at, false)?;
        let cut = || "a list of keys is cut off".to_owned();
        let count = usize::from(u16_at(list, 2).ok_or_else(cut)?);
        let word = |at: usize| u32_at(list, at).ok_or_else(cut);
        for index in 0..count {
            match &list[..2] {
                b"lh" => into.push((word(4 + index * 8)?, Some(word(8 + index * 8)?))),
                b"lf" => into.push((word(4 + index * 8)?, None)),
                b"li" => into.push((word(4 + index * 4)?, None)),
                b"ri" if deep > 0 => self.listed(word(4 + index * 4)?, deep - 1, into)?,
                _ => return Err("a list of keys is of no kind that there is".to_owned()),
            }
        }
        Ok(())
    }

    /// Looks at the key at `at`, which is below the one at `above`, and gives those below it.
    fn key(&mut self, at: u32, above: u32) -> Result<Vec<u32>> {
        let key = self.cell(at, false)?;
        let word = |at: usize| u32_at(key, at).ok_or("a key is cut off");
        name(key)?;
        if above != NOWHERE && word(0x10)? != above {
            return Err("it says that it is below another key".to_owned());
        }
        let rights = word(0x2C)?;
        match self.rights.binary_search_by_key(&rights, |(at, _)| *at) {
            Ok(index) => self.rights[index].1 += 1,
            Err(index) => {
                let bytes = self.cell(rights, true)?;
                are_rights(bytes).ok_or("it has rights that are none")?;
                self.rights.insert(index, (rights, 1));
            }
        }

        let (count, mut below) = (word(0x14)?, Vec::new());
        if count > 0 {
            self.listed(word(0x1C)?, 4, &mut below)?;
        }
        if below.len() != count as usize {
            return Err(format!("it has {} keys and says {count}", below.len()));
        }
        let mut last: Option<Name> = None;
        for (at, number) in &below {
            let start = *at as usize + 4;
            let name = name(self.bytes.get(start..).unwrap_or_default())?;
            if number.is_some_and(|number| number != number_of(&name)) {
                return Err(format!("the list has another number for {}", name.as_str()));
            }
            if last.is_some_and(|last| last >= name) {
                return Err(format!("{} is not in its order", name.as_str()));
            }
            last = Some(name);
        }

        let count = word(0x24)? as usize;
        if count > 0 {
            let list = self.cell(word(0x28)?, false)?;
            for index in 0..count {
                let at = u32_at(list, index * 4).ok_or("the list of its values is cut off")?;
                self.value(at)?;
            }
        }
        Ok(below.into_iter().map(|(at, _)| at).collect())
    }

    fn text(&mut self, at: usize, len: usize, is_wide: bool) {
        let at = CELLS + at;
        self.texts.push(Text { at, len, is_wide });
    }

    fn value(&mut self, at: u32) -> Result<()> {
        let value = self.cell(at, false)?;
        let cut = || "a value is cut off".to_owned();
        let word = |at: usize| u32_at(value, at).ok_or_else(cut);
        let long = usize::from(u16_at(value, 2).ok_or_else(cut)?);
        if !value.starts_with(b"vk") || part(value, 20, long).is_none() {
            return Err(cut());
        }
        if u16_at(value, 16).is_some_and(|how| how & 1 != 0) {
            self.text(at as usize + 4 + 20, long, false);
        }
        let (len, place, kind) = (word(4)?, word(8)?, word(12)?);
        // A short one is in the place of where it would be.
        if len >> 31 != 0 {
            return Ok(());
        }
        let len = len as usize;
        let is_text = matches!(kind, TEXT | EXPANDING_TEXT | TEXTS);
        let bytes = self.cell(place, false)?;
        if len <= PART || !bytes.starts_with(b"db") {
            if bytes.len() < len {
                return Err(cut());
            }
            if is_text {
                self.text(place as usize + 4, len, true);
            }
            return Ok(());
        }
        let list = self.cell(u32_at(bytes, 4).ok_or_else(cut)?, false)?;
        let mut left = len;
        for index in 0..usize::from(u16_at(bytes, 2).ok_or_else(cut)?) {
            let place = u32_at(list, index * 4).ok_or_else(cut)?;
            let long = left.min(PART);
            // The last one as well, whatever is left for it: the kernel removes the value otherwise.
            if self.cell(place, false)?.len() < PART {
                return Err("a part of a long value is in a cell that is too short".to_owned());
            }
            if is_text {
                self.text(place as usize + 4, long, true);
            }
            left -= long;
        }
        if left > 0 {
            return Err(cut());
        }
        Ok(())
    }

    /// Each kind of rights says how many keys have it, and all of them are in one ring.
    fn ring(&self) -> Result<()> {
        let word = |cell: u32, at: usize| u32_at(self.bytes, cell as usize + 4 + at);
        let Some((first, _)) = self.rights.first() else {
            return Err("no key has any rights".to_owned());
        };
        let mut at = *first;
        for index in 1..=self.rights.len() {
            let found = self.rights.binary_search_by_key(&at, |(place, _)| *place);
            let found = found.map_err(|_| format!("the rights at {at:#x} are no key's"))?;
            let keys = self.rights[found].1;
            if word(at, 12) != Some(keys) {
                return Err(format!(
                    "the rights at {at:#x} are those of {keys} keys and say otherwise"
                ));
            }
            let next = word(at, 4).unwrap_or(NOWHERE);
            if self.rights.iter().all(|(place, _)| *place != next) || word(next, 8) != Some(at) {
                return Err(format!("the rights at {at:#x} are not in a ring"));
            }
            at = next;
            if (at == *first) != (index == self.rights.len()) {
                return Err("the rights are in more than one ring".to_owned());
            }
        }
        Ok(())
    }
}

/// The name of the key whose cell begins `key`.
fn name(key: &[u8]) -> Result<Name> {
    let how = u16_at(key, 2).filter(|_| key.starts_with(b"nk"));
    let how = how.ok_or("a key is none")?;
    let long = usize::from(u16_at(key, 0x48).unwrap_or(0));
    let letters = part(key, 0x4C, long).filter(|letters| !letters.is_empty());
    let letters = letters.ok_or("a key has no name")?;
    let name = Name::read(letters, how & 0x20 != 0);
    match name.as_str().contains('\\') || name.as_str().encode_utf16().count() > 255 {
        true => Err(format!("no key can be called {}", name.as_str())),
        false => Ok(name),
    }
}

/// Whether `cell` has rights in one piece: whose the key is, and a list with whole rules.
fn are_rights(cell: &[u8]) -> Option<()> {
    const HAS_LIST: u16 = 4;
    const IN_ONE: u16 = 0x8000;
    cell.starts_with(b"sk").then_some(())?;
    let own = part(cell, 20, u32_at(cell, 16)? as usize)?;
    let how = u16_at(own, 2)?;
    (own[0] == 1 && how & IN_ONE != 0).then_some(())?;
    for place in [4, 8] {
        let at = u32_at(own, place)? as usize;
        let who = part(own, at, 8).filter(|who| at != 0 && at % 4 == 0 && who[0] == 1)?;
        part(own, at + 8, usize::from(who[1]) * 4).filter(|_| who[1] <= 15)?;
    }
    if how & HAS_LIST != 0 {
        let at = u32_at(own, 16)? as usize;
        let list = part(own, at, usize::from(u16_at(own, at + 2)?)).filter(|_| at % 4 == 0)?;
        let mut rule = 8;
        for _ in 0..u16_at(list, 4)? {
            let len = usize::from(u16_at(list, rule + 2)?);
            part(list, rule, len).filter(|_| len >= 16 && len % 4 == 0)?;
            rule += len;
        }
    }
    Some(())
}

fn look(file: &[u8]) -> Result<Looked<'_>> {
    let sum = file.get(..508).ok_or("it is cut off")?;
    let sum = sum.chunks_exact(4).fold(0, |sum, word| {
        sum ^ u32::from_le_bytes([word[0], word[1], word[2], word[3]])
    });
    if !file.starts_with(b"regf") || u32_at(file, 508) != Some(crate::settings::as_sum(sum)) {
        return Err("its head is not one of settings, or has another sum".to_owned());
    }
    let len = u32_at(file, 40).unwrap_or(0) as usize;
    let bytes = part(file, CELLS, len).ok_or("it is shorter than it says")?;
    let cells = cells(bytes)?;
    let mut looked = Looked {
        bytes,
        is_named: vec![false; cells.len()],
        cells,
        rights: Vec::new(),
        texts: Vec::new(),
    };
    let first = u32_at(file, 36).unwrap_or(NOWHERE);
    let mut waiting = vec![(first, NOWHERE)];
    while let Some((at, above)) = waiting.pop() {
        let below = looked.key(at, above).map_err(|why| {
            let start = CELLS + at as usize + 4;
            let named = file.get(start..).and_then(|key| name(key).ok());
            let named = named.map_or(String::new(), |name| format!(" ({})", name.as_str()));
            format!("the key at {at:#x}{named}: {why}")
        })?;
        waiting.extend(below.into_iter().map(|one| (one, at)));
    }
    looked.ring()?;
    Ok(looked)
}

/// Whether the hive `file` is one that a kernel loads. An error names what is wrong first.
pub fn check(file: &[u8]) -> Result<()> {
    look(file).map(|_| ())
}

/// Where the texts are in the hive `file`.
pub fn texts(file: &[u8]) -> Result<Vec<Text>> {
    look(file).map(|looked| looked.texts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{put, seal, Settings, BYTES};

    fn some() -> Vec<u8> {
        let mut all = Settings::default();
        for index in 0..1200 {
            all.key(&format!(r"Many\k{index}")).number("At", index);
        }
        let key = all.key("Own");
        key.text("Text", "some");
        key.set("Long", BYTES, vec![7; 3 * PART]);
        let mut rights = crate::settings::rights();
        rights[2] ^= 1;
        all.key(r"Own\Below").rights = Some(rights.into());
        all.file("TEST")
    }

    #[test]
    fn w_fr1_settings_that_are_made_here_are_whole() {
        let file = some();
        check(&file).unwrap();
        let mut more = Settings::default();
        more.key(r"Own\Below\Other").text("More", "and more");
        more.key(r"Many\k3x").number("New", 1);
        check(&crate::settings::with(&file, &more).unwrap()).unwrap();
        // The first key's own rights are those of all, and nobody has the usual ones.
        let mut own = Settings::default();
        let mut rights = crate::settings::rights();
        rights[2] ^= 1;
        own.rights = Some(rights.into());
        own.key("A");
        check(&own.file("TEST")).unwrap();
    }

    #[test]
    fn w_fr1_every_part_of_a_long_value_has_a_whole_cell() {
        for len in [PART + 1, 2 * PART - 1, 2 * PART, 2 * PART + 5000] {
            let mut all = Settings::default();
            all.key("Own").set("Long", BYTES, vec![7; len]);
            let mut file = all.file("TEST");
            assert_eq!(check(&file), Ok(()), "{len}");
            // The list of the parts, by the cell that names it.
            let head = file.windows(4).position(|one| one == [b'd', b'b', 2, 0]);
            let head = head.or_else(|| file.windows(4).position(|one| one == [b'd', b'b', 3, 0]));
            let head = head.unwrap();
            let count = usize::from(u16_at(&file, head + 2).unwrap());
            let list = CELLS + u32_at(&file, head + 4).unwrap() as usize + 4;
            let last = u32_at(&file, list + (count - 1) * 4).unwrap() as usize + CELLS;
            let size = (PART + 8) as i32;
            assert_eq!(u32_at(&file, last), Some(-size as u32), "{len}");
            // As short as what is in it, with the rest a cell that nothing uses. The kernel removed those.
            let used = (len - (count - 1) * PART + 4).next_multiple_of(8) as i32;
            if used == size {
                continue;
            }
            put(&mut file, last, -used as u32);
            put(&mut file, last + used as usize, (size - used) as u32);
            assert!(check(&file).unwrap_err().contains("too short"), "{len}");
        }
    }

    #[test]
    fn w_fr1_what_is_wrong_with_settings_is_told_before_a_kernel_has_them() {
        let file = some();
        let word = |at: usize| u32_at(&file, at).unwrap() as usize;
        let cell = |at: usize| CELLS + at + 4;
        let first = cell(word(36));
        let list = cell(word(first + 0x1C));
        let rights = cell(word(first + 0x2C));
        let many = cell(word(list + 4));
        let wrong = |at: usize, now: u32, why: &str| {
            let mut file = file.clone();
            put(&mut file, at, now);
            seal(&mut file);
            let said = check(&file).unwrap_err();
            assert!(said.contains(why), "{said}, and not {why}");
        };
        wrong(first - 4, 12, "says that it is 12 long");
        wrong(first + 0x14, 3, "it has 2 keys and says 3");
        wrong(first + 0x1C, 8, "no cell at 0x8");
        wrong(list + 8, 1, "another number for Many");
        wrong(many + 0x10, 0, "below another key");
        wrong(rights + 12, 1, "say otherwise");
        wrong(rights + 4, word(first + 0x2C) as u32, "not in a ring");
        // What a part says of its rights, before anybody made rights of it.
        let text = u32::from_le_bytes(*b"O:BA");
        wrong(rights + 20, text, "rights that are none");
        // Two in the wrong order, each with its own number.
        let two = [
            word(list + 4),
            word(list + 8),
            word(list + 12),
            word(list + 16),
        ];
        let mut other = file.clone();
        for (at, from) in [2, 3, 0, 1].into_iter().enumerate() {
            put(&mut other, list + 4 + at * 4, two[from] as u32);
        }
        assert!(check(&other).unwrap_err().contains("not in its order"));
        let mut other = file.clone();
        other[100] ^= 1;
        assert!(check(&other).is_err());
        for len in [0, 600, CELLS, file.len() - CELLS] {
            assert!(check(&file[..len]).is_err());
        }
    }
}
