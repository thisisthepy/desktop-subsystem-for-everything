//! Settings that a system did not write to their end: what is missing is in their two logs.
//!
//! A system writes what changed into a log first, and into the file itself only later or when it ends. So whoever starts it
//! after it ended without a word puts the two together, as every loader does. The form of the file and its logs is the one
//! that `regf` was found to have by those who look into it for evidence, and the logs of the maker's own image have it. So
//! is what is taken of the logs, and in which order.
//!
//! The kernel takes what it is started with for what is in the file, and writes a page there only when it changes it. So
//! what was put together has to be in the file before the start, or it is nowhere once the logs are used again. But a file
//! is only made longer by its file system, which is the guest's, and settings that grew are longer than their file until
//! the kernel wrote all of them. What has no room yet is kept beside the disk therefore ([`Rest`]), and taken from there
//! until the guest wrote it.

use crate::bytes::{part, u32_at, u64_at};
use crate::hive::CELLS;
use crate::settings::{put, seal};
use crate::Result;

/// Where the first part of a log begins, and what the length of each is a multiple of.
const SECTOR: usize = 512;
/// What a part has before the list of its pages.
const HEAD: usize = 40;

/// The sum that each part of a log has of itself (Marvin32, with the number that is the same for all).
fn sum(bytes: &[u8]) -> u64 {
    fn mix([mut low, mut high]: [u32; 2]) -> [u32; 2] {
        high ^= low;
        low = low.rotate_left(20).wrapping_add(high);
        high = high.rotate_left(9) ^ low;
        low = low.rotate_left(27).wrapping_add(high);
        [low, high.rotate_left(19)]
    }
    let mut state = [0x7A4E_55C5u32, 0x82EF_4D88];
    let mut words = bytes.chunks_exact(4);
    for word in words.by_ref() {
        let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        state = mix([state[0].wrapping_add(word), state[1]]);
    }
    let mut last = [0; 4];
    let rest = words.remainder();
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x80;
    let [low, high] = state;
    let [low, high] = mix(mix([low.wrapping_add(u32::from_le_bytes(last)), high]));
    u64::from(high) << 32 | u64::from(low)
}

/// Whether the first page of a file of settings, or of a log, is as it was written.
fn is_whole(file: &[u8]) -> bool {
    let mut head = match part(file, 0, SECTOR) {
        Some(head) if head.starts_with(b"regf") => head.to_vec(),
        _ => return false,
    };
    let said = u32_at(&head, 508);
    seal(&mut head);
    u32_at(&head, 508) == said
}

/// What was changed at one time.
struct Change<'a> {
    number: u32,
    /// How long everything behind the first page was then.
    len: usize,
    /// The stretches behind the first page, each with where it is.
    pages: Vec<(usize, &'a [u8])>,
}

/// The change at `at` in `log`, and where the next one is. `None` behind the last one that was written to its end.
fn change(log: &[u8], at: usize) -> Option<(Change<'_>, usize)> {
    let len = u32_at(log, at.checked_add(4)?)? as usize;
    if len < HEAD || len % SECTOR != 0 {
        return None;
    }
    let bytes = part(log, at, len).filter(|bytes| bytes.starts_with(b"HvLE"))?;
    if u64_at(bytes, 24)? != sum(&bytes[HEAD..]) || u64_at(bytes, 32)? != sum(&bytes[..32]) {
        return None;
    }
    let count = u32_at(bytes, 20)? as usize;
    let mut from = count.checked_mul(8)?.checked_add(HEAD)?;
    let mut pages = Vec::new();
    for index in 0..count.min(len / 8) {
        let [place, len] = [0, 4].map(|more| u32_at(bytes, HEAD + index * 8 + more));
        let (place, len) = (place? as usize, len? as usize);
        pages.push((place, part(bytes, from, len)?));
        from += len;
    }
    let change = Change {
        number: u32_at(bytes, 12)?,
        len: u32_at(bytes, 16)? as usize,
        pages,
    };
    Some((change, at + len))
}

/// The changes that `log` has. The first has the number that its own first page says, and each other one the next. What is
/// behind them is what was there before the log was begun anew.
fn those_of(log: &[u8]) -> Vec<Change<'_>> {
    let mut changes = Vec::new();
    let number = u32_at(log, 4).filter(|number| u32_at(log, 8) == Some(*number));
    let Some(mut number) = number.filter(|_| is_whole(log)) else {
        return changes;
    };
    let mut at = SECTOR;
    while let Some((change, next)) = change(log, at).filter(|(change, _)| change.number == number) {
        changes.push(change);
        number = number.wrapping_add(1);
        at = next;
    }
    changes
}

/// The end of settings, for which their file had no room when they were made whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rest {
    /// The number that the first page of the file has once the rest counts.
    number: u32,
    /// Where it begins, which is where a page does, and what the file had of that page.
    from: usize,
    had: Vec<u8>,
    bytes: Vec<u8>,
}

impl Rest {
    const MARK: &[u8; 8] = b"dswrest1";
    const HEAD: usize = 20;

    /// The rest that was written as `bytes`.
    pub fn read(bytes: &[u8]) -> Option<Rest> {
        let from = usize::try_from(u64_at(bytes, 12)?).ok()?;
        let rest = bytes.get(Self::HEAD + CELLS..)?;
        (bytes.starts_with(Self::MARK) && from % CELLS == 0 && from != 0).then_some(())?;
        Some(Rest {
            number: u32_at(bytes, 8)?,
            from,
            had: bytes[Self::HEAD..][..CELLS].to_vec(),
            bytes: rest.to_vec(),
        })
    }

    fn written(&self) -> Vec<u8> {
        let from = (self.from as u64).to_le_bytes();
        let head = [&Self::MARK[..], &self.number.to_le_bytes(), &from].concat();
        [&head[..], &self.had, &self.bytes].concat()
    }

    /// How many changes ago it was that it began to count, for settings with the number `done`. `None` for one that does
    /// not count yet: whoever kept it did not come to its end, and all is in the logs still.
    fn age(&self, done: u32) -> Option<u32> {
        let age = done.wrapping_sub(self.number);
        (age <= u32::MAX / 2).then_some(age)
    }

    /// Puts into `file` each page that the guest did not write since: it still is as it was, which is all zeros behind
    /// what was ever written. Also a page before one that the guest wrote is, which its file system filled up.
    fn fill(&self, file: &mut Vec<u8>) {
        let len = CELLS + u32_at(file, 40).unwrap_or(0) as usize;
        if file.len() < len.min(self.from + self.bytes.len()) {
            file.resize(len, 0);
        }
        let zeros = vec![0; CELLS];
        for (index, page) in self.bytes.chunks(CELLS).enumerate() {
            let at = self.from + index * CELLS;
            let had = if index == 0 { &self.had } else { &zeros };
            if at >= len {
                break;
            }
            match file.get_mut(at..at + page.len()) {
                Some(now) if *now == had[..page.len()] => now.copy_from_slice(page),
                _ => {}
            }
        }
    }
}

/// What is to be done to keep settings that were made whole, one after the other. It may break off anywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The rest of this number is to be on the host's disk, whole, before anything else is done.
    Rest(u32, Vec<u8>),
    /// These bytes come into the file, from there on.
    Write(usize, Vec<u8>),
    /// All that was written is to be on the host's disk before anything else is done.
    Keep,
    /// No rest is needed any more but the one of this number.
    Only(Option<u32>),
}

/// How `settings` get into the place of `file`, of which the first `room` bytes can be written.
pub fn steps(file: &[u8], settings: &[u8], room: u64) -> Result<Vec<Step>> {
    let len = CELLS + u32_at(settings, 40).unwrap_or(0) as usize;
    let settings = settings.get(..len).ok_or("the settings are cut off")?;
    let number = u32_at(settings, 8).unwrap_or(0);
    let room = usize::try_from(room).unwrap_or(usize::MAX).min(len) / CELLS * CELLS;
    if room == 0 {
        return Err("the file of the settings has no room for them".to_owned());
    }
    let mut steps = Vec::new();
    let mut kept = None;
    if file.get(room..len) != settings.get(room..) {
        let had = file.get(room..).unwrap_or_default();
        let mut had = had[..had.len().min(CELLS)].to_vec();
        had.resize(CELLS, 0);
        let rest = Rest {
            number,
            from: room,
            had,
            bytes: settings[room..].to_vec(),
        };
        steps.push(Step::Rest(number, rest.written()));
        kept = Some(number);
    }
    // The first page says that all is there, so it comes when that is so.
    let pages = settings[..room].chunks(CELLS).enumerate();
    let pages = pages.map(|(index, page)| (index * CELLS, page));
    let mut other = pages.filter(|(at, page)| file.get(*at..at + CELLS) != Some(*page));
    let first = other.next();
    let (first, second) = match first {
        Some((0, page)) => (Some(page), None),
        second => (None, second),
    };
    let before = steps.len();
    steps
        .extend((second.into_iter().chain(other)).map(|(at, page)| Step::Write(at, page.to_vec())));
    if steps.len() > before {
        steps.push(Step::Keep);
    }
    if let Some(page) = first {
        steps.extend([Step::Write(0, page.to_vec()), Step::Keep]);
    }
    steps.push(Step::Only(kept));
    Ok(steps)
}

/// The settings `file` with what only their `logs` have, and with that of the `rests` that the guest did not write yet.
/// `None` when all of it is in the file.
pub fn whole(file: &[u8], logs: [&[u8]; 2], rests: &[Rest]) -> Result<Option<Vec<u8>>> {
    /// The longest that settings can be.
    const LONGEST: usize = 1 << 31;
    if !is_whole(file) {
        // The first page is written alone, so this is no file of settings, or it was not the system that wrote to it.
        return Err("the first page of the settings is not what was written there".to_owned());
    }
    let [began, done] = [4, 8].map(|at| u32_at(file, at).unwrap_or(0));
    let mut file = file.to_vec();
    let newest = rests
        .iter()
        .filter_map(|rest| Some((rest.age(done)?, rest)));
    let newest = newest.min_by_key(|(age, _)| *age);
    if let Some((_, rest)) = newest {
        let before = (began == done).then(|| file.clone());
        rest.fill(&mut file);
        if before.as_ref() == Some(&file) {
            return Ok(None);
        }
    }
    if began == done {
        return Ok(newest.map(|_| file));
    }
    // How far a change is behind the last one that the first page tells of, or before it.
    let from_done = |number: u32| number.wrapping_sub(done) as i32;
    let mut changes: Vec<Vec<Change<'_>>> = logs.into_iter().map(those_of).collect();
    changes.sort_by_key(|of| of.first().map(|first| from_done(first.number)));
    let mut next = done;
    let mut is_first = true;
    for change in changes.into_iter().flatten() {
        // One that the file has already.
        if from_done(change.number) < 0 {
            continue;
        }
        // Those between the first page's number and the first change are in the file: a log is begun anew only when all
        // of the other one is written there, and the first page stays as it was meanwhile. From then on each is behind
        // the one before.
        if !is_first && change.number != next {
            break;
        }
        if change.len > LONGEST || change.len % CELLS != 0 {
            return Err("a log of the settings says of them what cannot be".to_owned());
        }
        file.resize(CELLS + change.len, 0);
        for (at, page) in change.pages {
            let into = file
                .get_mut(CELLS + at..)
                .and_then(|it| it.get_mut(..page.len()));
            into.ok_or("a log of the settings has more than they are long")?
                .copy_from_slice(page);
        }
        put(&mut file, 40, change.len as u32);
        next = change.number.wrapping_add(1);
        is_first = false;
    }
    // Without any change the file is as it was before the one that did not come to be.
    for at in [4, 8] {
        put(&mut file, at, next);
    }
    seal(&mut file[..CELLS]);
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hive::Hive;
    use crate::settings::Settings;

    fn settings(number: u32) -> Vec<u8> {
        let mut all = Settings::default();
        all.key("Select").number("Current", number);
        all.file("SYSTEM")
    }

    /// A part of a log, by which the page at `at` becomes `page`.
    fn part(number: u32, len: usize, at: usize, page: &[u8]) -> Vec<u8> {
        let whole = (HEAD + 8 + page.len()).next_multiple_of(SECTOR);
        let mut bytes = b"HvLE".to_vec();
        for word in [whole as u32, 0, number, len as u32, 1] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend([0; 16]);
        for word in [at, page.len()] {
            bytes.extend((word as u32).to_le_bytes());
        }
        bytes.extend(page);
        bytes.resize(whole, 0);
        let own = sum(&bytes[HEAD..]);
        bytes[24..32].copy_from_slice(&own.to_le_bytes());
        let own = sum(&bytes[..32]);
        bytes[32..40].copy_from_slice(&own.to_le_bytes());
        bytes
    }

    fn numbered(mut file: Vec<u8>, began: u32, done: u32) -> Vec<u8> {
        put(&mut file, 4, began);
        put(&mut file, 8, done);
        seal(&mut file[..CELLS]);
        file
    }

    fn current(file: &[u8]) -> Option<u32> {
        Hive::read(file).unwrap().key("Select")?.number("Current")
    }

    #[test]
    fn w_fr8_settings_that_were_not_written_to_their_end_are_made_whole_by_their_logs() {
        let [old, new, newest] = [1, 2, 3].map(settings);
        assert_eq!(whole(&old, [&[], &[]], &[]), Ok(None));
        let len = old.len() - CELLS;
        let file = numbered(old.clone(), 8, 7);
        assert!(Hive::read(&file).is_err());
        let log = |number, parts: &[Vec<u8>]| {
            let head = numbered(old.clone(), number, number);
            [&head[..SECTOR], &parts.concat()].concat()
        };
        let [new, newest] = [new, newest].map(|file| file[CELLS..].to_vec());
        let first = log(6, &[part(6, len, 0, &newest), part(7, len, 0, &new)]);
        let second = log(8, &[part(8, len, 0, &newest)]);
        let read = |logs| whole(&file, logs, &[]).unwrap().unwrap();
        assert_eq!(current(&read([&first, &[]])), Some(2));
        // The two are one behind the other, whichever is which.
        assert_eq!(current(&read([&second, &first])), Some(3));
        // One that begins later tells by that that what was before is in the file.
        assert_eq!(current(&read([&second, &[]])), Some(3));
        // One that is not the next is of something else, and so is one behind the end of a log.
        let later = log(9, &[part(9, len, 0, &newest)]);
        assert_eq!(current(&read([&later, &first])), Some(2));
        let more = log(7, &[part(7, len, 0, &new), part(5, len, 0, &newest)]);
        assert_eq!(current(&read([&more, &[]])), Some(2));
        let other = log(5, &[part(7, len, 0, &new)]);
        assert_eq!(current(&read([&other, &[]])), Some(1));
        // What is cut off is not taken.
        for cut in (SECTOR..first.len() - 1).step_by(SECTOR) {
            assert_eq!(current(&read([&first[..cut], &[]])), Some(1));
        }
        let mut other = first.clone();
        other[SECTOR + part(6, len, 0, &newest).len() + 100] ^= 1;
        assert_eq!(current(&read([&other, &[]])), Some(1));
        let mut odd = file.clone();
        odd[8] ^= 1;
        assert!(whole(&odd, [&first, &[]], &[]).is_err());
    }

    /// A disk with settings as a guest and its file system have them, and what the host keeps beside it.
    #[derive(Clone)]
    struct Disk {
        /// As long as its file system made it. How much of it was ever written, and behind that it reads as zeros.
        file: Vec<u8>,
        written: usize,
        logs: [Vec<u8>; 2],
        rests: Vec<(u32, Vec<u8>)>,
    }

    impl Disk {
        /// What a start does with it: the settings that the kernel gets. It breaks off after `most` steps, and then there
        /// are none.
        fn start(&mut self, most: usize) -> Option<Vec<u8>> {
            let rests = self.rests.iter();
            let rests: Vec<Rest> = rests.map(|(_, one)| Rest::read(one).unwrap()).collect();
            let logs = [&self.logs[0][..], &self.logs[1]];
            let Some(settings) = whole(&self.file, logs, &rests).unwrap() else {
                return Some(self.file.clone());
            };
            crate::whole::check(&settings).unwrap();
            let steps = steps(&self.file, &settings, self.written as u64).unwrap();
            let is_all = steps.len() <= most;
            for step in steps.into_iter().take(most) {
                match step {
                    Step::Rest(number, bytes) => {
                        self.rests.retain(|(one, _)| *one != number);
                        self.rests.push((number, bytes));
                    }
                    Step::Write(at, bytes) => {
                        assert!(at + bytes.len() <= self.written);
                        self.file[at..at + bytes.len()].copy_from_slice(&bytes);
                    }
                    Step::Keep => {}
                    Step::Only(kept) => self.rests.retain(|(one, _)| Some(*one) == kept),
                }
            }
            is_all.then_some(settings)
        }

        /// The guest's file system writes `bytes` at `at`, and zeros where nothing was written before that.
        fn write(&mut self, at: usize, bytes: &[u8]) {
            let end = at + bytes.len();
            self.file.resize(self.file.len().max(end), 0);
            self.file[at..end].copy_from_slice(bytes);
            self.written = self.written.max(end);
        }
    }

    /// A page of a file with the numbers `began` and `done`.
    fn first_page(settings: &[u8], began: u32, done: u32) -> Vec<u8> {
        numbered(settings[..CELLS].to_vec(), began, done)
    }

    /// A kernel that was started with the settings `had` and changes them to each of `now`, one after the other. It says
    /// of the last page that it wrote into the file, and of each step before, how the disk is then: with how many of the
    /// changes at least.
    ///
    /// With `swaps` it begins the other log for each change, once all that it changed before is in the file. The first page
    /// stays as it is then, so the logs begin with later and later numbers than it has.
    fn runs(
        mut disk: Disk,
        had: &[u8],
        now: &[Vec<u8>],
        mut log: usize,
        swaps: bool,
    ) -> Vec<(Disk, usize)> {
        let number = u32_at(had, 8).unwrap();
        let mut all = vec![(disk.clone(), 0)];
        let mut before = had.to_vec();
        let mut changed = std::collections::BTreeSet::new();
        disk.logs[log] = first_page(had, number, number)[..SECTOR].to_vec();
        for (index, one) in now.iter().enumerate() {
            if swaps && index > 0 {
                for at in std::mem::take(&mut changed) {
                    disk.write(CELLS + at, &before[CELLS + at..][..CELLS]);
                    all.push((disk.clone(), index));
                }
                log = 1 - log;
                let number = number + index as u32;
                disk.logs[log].splice(..SECTOR.min(disk.logs[log].len()), Vec::new());
                let head = first_page(&before, number, number)[..SECTOR].to_vec();
                // What the log had is behind that still, until something is written there.
                disk.logs[log].splice(..0, head);
                all.push((disk.clone(), index));
                disk.logs[log].truncate(SECTOR);
            }
            let len = one.len() - CELLS;
            let pages = (0..len).step_by(CELLS);
            let pages = pages.filter(|at| {
                let at = CELLS + at..CELLS + at + CELLS;
                before.get(at.clone()) != Some(&one[at])
            });
            changed.extend(pages);
            let pages: Vec<usize> = changed.iter().copied().collect();
            let part = entry(number + index as u32, len, &pages, &one[CELLS..]);
            // It is cut off, and then it is whole.
            let end = disk.logs[log].len();
            disk.logs[log].extend(&part[..part.len() - 1]);
            all.push((disk.clone(), index));
            disk.logs[log].truncate(end);
            disk.logs[log].extend(&part);
            disk.write(0, &first_page(one, number + 1, number));
            all.push((disk.clone(), index + 1));
            before = one.clone();
        }
        // It writes only what it changed, and the first page at the end.
        for at in changed {
            disk.write(CELLS + at, &before[CELLS + at..][..CELLS]);
            all.push((disk.clone(), now.len()));
        }
        let next = number + now.len() as u32;
        disk.write(0, &first_page(&before, next, next));
        all.push((disk, now.len()));
        all
    }

    /// A part of a log with several pages.
    fn entry(number: u32, len: usize, pages: &[usize], cells: &[u8]) -> Vec<u8> {
        let head = HEAD + pages.len() * 8;
        let whole = (head + pages.len() * CELLS).next_multiple_of(SECTOR);
        let mut bytes = b"HvLE".to_vec();
        for word in [whole, 0, number as usize, len, pages.len()] {
            bytes.extend((word as u32).to_le_bytes());
        }
        bytes.extend([0; 16]);
        for at in pages {
            bytes.extend((*at as u32).to_le_bytes());
            bytes.extend((CELLS as u32).to_le_bytes());
        }
        for at in pages {
            bytes.extend(&cells[*at..at + CELLS]);
        }
        bytes.resize(whole, 0);
        let own = sum(&bytes[HEAD..]);
        bytes[24..32].copy_from_slice(&own.to_le_bytes());
        let own = sum(&bytes[..32]);
        bytes[32..40].copy_from_slice(&own.to_le_bytes());
        bytes
    }

    /// Settings with so many keys, a stretch of cells for each.
    fn grown(count: u32, value: u32) -> Vec<u8> {
        let mut all = Settings::default();
        all.key("Select").number("Current", value);
        for index in 0..count {
            let key = all.key(&format!("Key{index:04}"));
            key.set("Long", crate::settings::BYTES, vec![index as u8 + 1; 5000]);
        }
        all.file("SYSTEM")
    }

    #[test]
    fn w_fr8_a_guest_that_ends_at_any_time_starts_again_with_what_it_had_changed() {
        // Its file grows each time, by more than one stretch, and is written in no more than what it changed.
        let ways = [
            grown(2, 1),
            grown(5, 2),
            grown(5, 3),
            grown(8, 4),
            grown(8, 5),
        ];
        for way in &ways {
            crate::whole::check(way).unwrap();
        }
        let is_one_of = |settings: &[u8], least: usize, most: usize| {
            let found = ways
                .iter()
                .position(|way| way[CELLS..] == settings[CELLS..]);
            let found = found.expect("the settings are none that there ever were");
            assert!(
                (least..=most).contains(&found),
                "{found} in {least} to {most}"
            );
            found
        };
        let first = Disk {
            written: ways[0].len(),
            file: ways[0].clone(),
            logs: [Vec::new(), Vec::new()],
            rests: Vec::new(),
        };
        let had = first.clone().start(usize::MAX).unwrap();
        for (disk, least) in runs(first, &had, &ways[1..3], 0, false) {
            // The host may end in the middle of any start as well.
            for most in 0.. {
                let mut disk = disk.clone();
                let is_done = disk.start(most).is_some();
                let settings = disk.start(usize::MAX).unwrap();
                let settings = &settings[..CELLS + u32_at(&settings, 40).unwrap() as usize];
                let found = is_one_of(settings, least, 2);
                // The kernel has what was put together, and uses the logs again. It changes only something small, which
                // is where the end of the settings was lost: nobody had written it.
                if is_done || most % 5 == 1 {
                    for more in [&ways[found + 1..found + 2], &ways[found + 1..]] {
                        for (mut disk, count) in runs(disk.clone(), settings, more, 1, false) {
                            let last = disk.start(usize::MAX).unwrap();
                            let last = &last[..CELLS + u32_at(&last, 40).unwrap() as usize];
                            crate::whole::check(last).unwrap();
                            is_one_of(last, found + count, found + more.len());
                            // And once more, without a word and with nothing changed.
                            let again = disk.start(usize::MAX).unwrap();
                            assert_eq!(again[..last.len()], *last);
                        }
                    }
                }
                if is_done {
                    break;
                }
            }
        }
    }

    #[test]
    fn w_fr8_a_guest_that_ends_after_its_logs_were_begun_anew_has_what_it_changed_last() {
        let ways: Vec<Vec<u8>> = (0..6).map(|value| grown(3 + value, value + 1)).collect();
        let mut first = Disk {
            // Its file is as long as it will be.
            written: ways[5].len(),
            file: ways[0].clone(),
            logs: [Vec::new(), Vec::new()],
            rests: Vec::new(),
        };
        first.file.resize(ways[5].len(), 0);
        let had = ways[0].clone();
        let mut gaps = 0;
        for (mut disk, least) in runs(first, &had, &ways[1..], 0, true) {
            let number = |of: &[u8], at| u32_at(of, at).unwrap_or(0);
            let firsts = disk.logs.each_ref().map(|log| number(log, 4));
            gaps += u32::from(firsts.iter().all(|first| *first > number(&disk.file, 8)));
            let settings = disk.start(usize::MAX).unwrap();
            let settings = &settings[..CELLS + u32_at(&settings, 40).unwrap() as usize];
            crate::whole::check(settings).unwrap();
            let found = ways
                .iter()
                .position(|way| way[CELLS..] == settings[CELLS..]);
            let found = found.expect("the settings are none that there ever were");
            assert!(
                (least..=least + 1).contains(&found),
                "{found} and not {least}"
            );
        }
        assert!(gaps > 0);
    }

    #[test]
    fn w_fr8_what_has_no_room_in_the_file_counts_only_once_the_file_says_so() {
        let (old, new) = (grown(2, 1), grown(6, 2));
        let new = numbered(new, 9, 9);
        let file = numbered(old.clone(), 8, 7);
        let all = steps(&file, &new, old.len() as u64).unwrap();
        let Step::Rest(9, bytes) = &all[0] else {
            panic!("{:?}", all[0]);
        };
        assert!(matches!(
            &all[..],
            [
                ..,
                Step::Keep,
                Step::Write(0, _),
                Step::Keep,
                Step::Only(Some(9))
            ]
        ));
        let rest = Rest::read(bytes).unwrap();
        assert_eq!(
            (rest.age(8), rest.age(9), rest.age(11)),
            (None, Some(0), Some(2))
        );
        assert_eq!(whole(&new, [&[], &[]], &[]), Ok(None));
        // One that is cut off, or of something else, is none.
        assert_eq!(Rest::read(&bytes[..100]), None);
        assert_eq!(Rest::read(&old), None);
        // With room for all nothing is kept, and what is there already is not written.
        let all = steps(&new, &new, new.len() as u64).unwrap();
        assert_eq!(all, [Step::Only(None)]);
        assert!(steps(&file, &new, 0).is_err());
    }
}
