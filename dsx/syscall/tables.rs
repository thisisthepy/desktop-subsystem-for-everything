//! The page tables of one guest process, as the processor reads them in its compartment.
//!
//! The guest's kernel keeps the process's page tables, and the host is told of every entry it
//! writes. The host writes the same here, so what the code can reach is decided by the page: by
//! an entry for each page the process has, and by nothing for every other address. The code runs
//! in ring 3 and no address of its leads to a table, so it cannot change them.
//!
//! The host could also leave this to the hypervisor and attach every page for itself. A
//! hypervisor keeps what is attached as a list of ranges, though, and goes through it for each
//! one more: with 50,000 of them one page takes 2 ms (measured on Windows 11 build 26300). An
//! entry here takes the same few instructions however many there are.
//!
//! Every processor this runs on reads four levels of tables of 512 entries over pages of 4 KiB,
//! for the 48 bits of a process's addresses. Only what an entry holds is each processor's own:
//! its [`Format`].

use crate::compartment::Pages;
use crate::folded::Folded;
use crate::inside::Shown;
use dsx_memory::Access;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};

/// The size of a page the tables lead to, and of a table.
const PAGE: u64 = 0x1000;
const ENTRIES: u64 = PAGE / 8;
/// How many tables are made at once: their memory is attached in one piece.
const CHUNK: usize = 16;
/// What one entry covers, in the tables from the top one down to the last one.
const COVERS: [u32; 4] = [39, 30, 21, 12];

/// One table, by its number. The top one is among the fixed pages and has none.
type Table = Option<u32>;

/// What one kind of processor finds in its page tables, and where a compartment keeps them.
pub(crate) trait Format {
    /// Where the top table for the process's addresses is among the fixed pages.
    const TOP_TABLE: u64;
    /// Where the page tables for the process's addresses sit, and where the room for them ends.
    const TABLES_AT: u64;
    const TABLES_END: u64;
    /// The highest address user code can use, exclusive.
    const USER_END: u64;
    /// The length of the fixed pages together, from address 0.
    const FIXED_LEN: u64;

    /// The bytes of the fixed pages, from address 0: `FIXED_LEN` of them.
    fn fixed_pages() -> Vec<u8>;

    /// The entry of a table above the last one that leads to the table at `table`. What the code
    /// may do is in the last one's entries.
    fn table_entry(table: u64) -> u64;

    /// The entry of a last table for the page at `page` of the compartment, which the code may
    /// use as `access` says.
    fn page_entry(page: u64, access: Access) -> u64;

    /// The page or the table `entry` leads to.
    fn leads_to(entry: u64) -> u64;

    /// The bit of a last table's entry, which no processor looks at, that says to the kernel's code that the
    /// process has room for the whole piece the page is in ([`Tables::has_room`]).
    const ROOM: u64;

    /// Whether code that still goes by `before` reaches what it may not by `now`.
    fn takes_away(before: u64, now: u64) -> bool;
}

pub struct Tables<F> {
    /// The fixed pages, with the top table. Kept for as long as they are attached.
    fixed: Pages,
    chunks: Vec<Pages>,
    /// The entries that the chunks had, while they are folded, and where in them each was.
    folded: Option<Folded>,
    /// How many entries each table has.
    live: Vec<u16>,
    /// Tables with no entry that no processor remembers.
    free: Vec<u32>,
    /// Tables with no entry that a processor may still remember the way to.
    left: Vec<u32>,
    /// Where tables are that may have no entry since [`Tables::taken`], by an address of each.
    bare: Vec<u64>,
    /// An address of each table that the kernel's code changed since [`Tables::tidy`].
    #[cfg(debug_assertions)]
    changed: std::collections::BTreeMap<u64, u64>,
    window: Option<Window>,
    format: PhantomData<F>,
}

/// Other tables that lead to the process's memory, further up: those of the kernel's code in the
/// compartment. They have the upper entries again, and the tables below those are the same ones, so
/// what a page's entry says holds for both.
struct Window {
    tables: Pages,
    shown: Shown,
}

impl Window {
    /// The entry that is to say what the process's own says for `guest` at `level`, if there is one.
    fn entry(&self, guest: u64, level: usize) -> Option<&AtomicU64> {
        let part = guest >> COVERS[0];
        let index = (guest >> COVERS[level.min(3)]) % ENTRIES;
        let at = match level {
            0 if part < self.shown.parts => self.shown.first + part as usize * 8,
            1 if part == self.shown.parts && !self.shown.left_out.contains(&index) => {
                self.shown.last + index as usize * 8
            }
            _ => return None,
        };
        let bytes = &self.tables.bytes()[at..at + 8];
        // SAFETY: as in [`Tables::entry`].
        Some(unsafe { AtomicU64::from_ptr(bytes.as_ptr() as *mut u64) })
    }
}

impl<F: Format> Tables<F> {
    /// The fixed pages and no table but the top one.
    pub fn new() -> Self {
        let mut fixed = Pages::new(F::FIXED_LEN as usize);
        fixed.bytes_mut()[..F::FIXED_LEN as usize].copy_from_slice(&F::fixed_pages());
        Self {
            fixed,
            chunks: Vec::new(),
            folded: None,
            live: Vec::new(),
            free: Vec::new(),
            left: Vec::new(),
            bare: Vec::new(),
            #[cfg(debug_assertions)]
            changed: Default::default(),
            window: None,
            format: PhantomData,
        }
    }

    /// Has the kernel's page tables in `tables` lead to the process's memory as well, where `shown` says.
    /// The process has no memory yet. They are kept for as long as these are.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub fn show_in(&mut self, tables: Pages, shown: Shown) {
        self.window = Some(Window { tables, shown });
    }

    /// The bytes of the kernel's page tables ([`Tables::show_in`]), as they are now.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub fn kernels(&self) -> Option<&[u8]> {
        Some(self.window.as_ref()?.tables.bytes())
    }

    /// Writes `entry` for `guest` in `table`, which is of `level` and above the last ones.
    fn lead(&self, table: Table, guest: u64, level: usize, entry: u64) {
        self.entry(table, guest, COVERS[level])
            .store(entry, Ordering::SeqCst);
        if let Some(same) = self.window.as_ref().and_then(|it| it.entry(guest, level)) {
            same.store(entry, Ordering::SeqCst);
        }
    }

    /// Where the fixed page at `at` of the compartment is in the host.
    pub fn fixed(&mut self, at: u64) -> *mut u8 {
        self.fixed.bytes_mut()[at as usize..].as_mut_ptr()
    }

    /// Keeps the entries alone and gives the host back the memory of every table but the top
    /// one. Most tables have few of the 512 entries there is room for. Nothing reads the tables
    /// until they are unfolded.
    pub fn fold(&mut self) {
        if self.folded.is_some() {
            return;
        }
        let tables = (self.chunks.iter())
            .flat_map(|chunk| chunk.bytes().chunks_exact(PAGE as usize))
            .zip((0..).step_by(ENTRIES as usize))
            .zip(&self.live);
        // Those that count none may have some that are yet to be noted.
        let bare: Vec<u32> = (self.bare.iter())
            .filter_map(|&guest| self.way(guest)[3].flatten())
            .map(|table| table * ENTRIES as u32)
            .collect();
        // One that has none may never have been touched, and to look would have it take memory.
        let there = |first: u32, live: u16| live != 0 || bare.contains(&first);
        let there = tables.filter(|&((_, first), &live)| there(first, live));
        let entries = there.flat_map(|((table, first), _)| {
            let words = table.chunks_exact(8);
            (first..)
                .zip(words.map(|word| u64::from_ne_bytes(word.try_into().expect("eight bytes"))))
        });
        self.folded = Some(Folded::of(entries.filter(|&(_, entry)| entry != 0)));
        self.chunks = Vec::new();
    }

    /// How many bytes of the host's memory the tables take below the top one, and those that are
    /// folded.
    pub fn bytes(&self) -> (usize, usize) {
        let folded = self.folded.as_ref().map_or(0, Folded::bytes);
        (self.chunks.iter().map(Pages::len).sum(), folded)
    }

    /// Has the tables be there again, if they are folded. `moved` is given where each piece of
    /// them is attached and the memory it has now.
    pub fn unfold(&mut self, mut moved: impl FnMut(u64, *mut u8)) {
        let Some(folded) = self.folded.take() else {
            return;
        };
        const LEN: usize = CHUNK * PAGE as usize;
        for first in (0..self.live.len()).step_by(CHUNK) {
            let mut chunk = Pages::new(LEN);
            moved(
                F::TABLES_AT + first as u64 * PAGE,
                chunk.bytes_mut().as_mut_ptr(),
            );
            self.chunks.push(chunk);
        }
        for (place, entry) in folded.entries() {
            let at = place as usize * 8;
            self.chunks[at / LEN].bytes_mut()[at % LEN..][..8]
                .copy_from_slice(&entry.to_ne_bytes());
        }
    }

    /// The entry for `guest` in `table`, whose entries cover `1 << covers` bytes each.
    fn entry(&self, table: Table, guest: u64, covers: u32) -> &AtomicU64 {
        let index = ((guest >> covers) % ENTRIES) as usize * 8;
        let page = PAGE as usize;
        let (pages, at) = match table {
            None => (&self.fixed, F::TOP_TABLE as usize),
            Some(number) => {
                let number = number as usize;
                (&self.chunks[number / CHUNK], number % CHUNK * page)
            }
        };
        let bytes = &pages.bytes()[at + index..at + index + 8];
        // SAFETY: the entry is eight aligned bytes of a table, which has no Rust reader or writer
        // but this, and an atomic word is what a processor that walks the table expects.
        unsafe { AtomicU64::from_ptr(bytes.as_ptr() as *mut u64) }
    }

    /// The table an entry of a table above the last one leads to.
    fn below(entry: u64) -> Table {
        (entry != 0).then(|| ((F::leads_to(entry) - F::TABLES_AT) / PAGE) as u32)
    }

    /// The tables on the way to the entry of `guest`, from the top one, as far as they are there.
    fn way(&self, guest: u64) -> [Option<Table>; 4] {
        let mut way = [None; 4];
        let mut table = None;
        for (level, covers) in COVERS.into_iter().enumerate() {
            way[level] = Some(table);
            if level == 3 {
                break;
            }
            let entry = self.entry(table, guest, covers).load(Ordering::Relaxed);
            table = Self::below(entry);
            if table.is_none() {
                break;
            }
        }
        way
    }

    /// The page that the entry for `guest` leads to, where there is one. An address of the kernel's
    /// has none here: the top table leads it to ring 0's own table.
    pub fn leads(&self, guest: u64) -> Option<u64> {
        if guest >= F::USER_END {
            return None;
        }
        let table = self.way(guest)[3]?;
        let entry = self.entry(table, guest, 12).load(Ordering::Relaxed);
        (entry != 0).then(|| F::leads_to(entry))
    }

    /// The last table for `guest`, with every table missing on the way there made. `attach` puts
    /// the memory of new tables at their place in the compartment.
    fn last<E>(
        &mut self,
        guest: u64,
        attach: &mut impl FnMut(u64, *mut u8, usize) -> Result<(), E>,
    ) -> Result<Table, E> {
        let mut table = None;
        for (level, covers) in COVERS[..3].iter().enumerate() {
            let entry = self.entry(table, guest, *covers).load(Ordering::Relaxed);
            table = match Self::below(entry) {
                Some(below) => Some(below),
                None => {
                    let made = self.make(attach)?;
                    let entry = F::table_entry(F::TABLES_AT + u64::from(made) * PAGE);
                    self.lead(table, guest, level, entry);
                    if let Some(above) = table {
                        self.live[above as usize] += 1;
                    }
                    Some(made)
                }
            };
        }
        Ok(table)
    }

    fn make<E>(
        &mut self,
        attach: &mut impl FnMut(u64, *mut u8, usize) -> Result<(), E>,
    ) -> Result<u32, E> {
        if self.free.is_empty() {
            let mut chunk = Pages::new(CHUNK * PAGE as usize);
            let first = self.live.len() as u32;
            let at = F::TABLES_AT + u64::from(first) * PAGE;
            attach(at, chunk.bytes_mut().as_mut_ptr(), CHUNK * PAGE as usize)?;
            self.chunks.push(chunk);
            self.live.extend([0; CHUNK]);
            self.free.extend((first..first + CHUNK as u32).rev());
        }
        Ok(self.free.pop().expect("a chunk was made"))
    }

    /// Has `pages` entries from `guest` be what `entry` says for each, by its number. `replaced`
    /// is given what was there and what is now, where something was.
    pub fn put<E>(
        &mut self,
        guest: u64,
        pages: u64,
        entry: impl Fn(u64) -> u64,
        mut attach: impl FnMut(u64, *mut u8, usize) -> Result<(), E>,
        mut replaced: impl FnMut(u64, u64),
    ) -> Result<(), E> {
        let mut page = 0;
        while page < pages {
            let table = self.last(guest + page * PAGE, &mut attach)?;
            let mut new = 0;
            loop {
                let here = guest + page * PAGE;
                let now = entry(page);
                let before = self.entry(table, here, 12).swap(now, Ordering::SeqCst);
                match before {
                    0 => new += 1,
                    before => replaced(before, now),
                }
                page += 1;
                if page == pages || (here / PAGE + 1) % ENTRIES == 0 {
                    break;
                }
            }
            self.live[table.expect("the last table is not the top one") as usize] += new;
        }
        Ok(())
    }

    /// Counts the entries that the kernel's code wrote for `pages` pages from `guest`, in tables that were
    /// there and had others.
    ///
    /// The entries themselves say nothing about that yet: the kernel's code goes on meanwhile. It may have taken one
    /// away again, or have written another there after that, and says so behind this ([`Tables::taken`]). The count
    /// is what the entries were at that point of what it says, and is what they are in [`Tables::tidy`].
    pub fn noted(&mut self, guest: u64, pages: u64) {
        self.changes(guest, pages);
        for guest in (guest..).step_by(PAGE as usize).take(pages as usize) {
            let last = self.way(guest)[3].flatten().expect("its table is there");
            self.live[last as usize] += 1;
        }
    }

    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    fn changes(&mut self, guest: u64, pages: u64) {
        #[cfg(debug_assertions)]
        for guest in (guest..guest + pages * PAGE).step_by(PAGE as usize) {
            self.changed.insert(guest >> COVERS[2], guest);
        }
    }

    /// The kernel's code has said all that it did, and does nothing: what was counted is what is there.
    #[cfg(debug_assertions)]
    fn counts_right(&mut self) {
        for (_, guest) in std::mem::take(&mut self.changed) {
            let Some(Some(last)) = self.way(guest)[3] else {
                continue;
            };
            let first = guest >> COVERS[2] << COVERS[2];
            let there = (0..ENTRIES).filter(|index| {
                let entry = self.entry(Some(last), first + index * PAGE, 12);
                entry.load(Ordering::Relaxed) != 0
            });
            let there = there.count();
            let counted = usize::from(self.live[last as usize]);
            assert_eq!(counted, there, "the entries counted from {first:#x}");
        }
    }

    /// Counts the entries that the kernel's code took away for `pages` pages from `guest`. It may have written others
    /// there since that it has yet to say, so a table stays though it counts none ([`Tables::tidy`]).
    pub fn taken(&mut self, guest: u64, pages: u64) {
        self.changes(guest, pages);
        for guest in (guest..).step_by(PAGE as usize).take(pages as usize) {
            let last = self.way(guest)[3].flatten().expect("its table is there");
            let live = &mut self.live[last as usize];
            *live -= 1;
            if *live == 0 {
                self.bare.push(guest);
            }
        }
    }

    /// Takes the tables that [`Tables::taken`] left without an entry out of those above them, once every entry
    /// that the kernel's code wrote is noted and it writes none. Whether there was one.
    pub fn tidy(&mut self) -> bool {
        #[cfg(debug_assertions)]
        self.counts_right();
        let left = self.left.len();
        for guest in std::mem::take(&mut self.bare) {
            let way = self.way(guest);
            self.prune(guest, &way);
        }
        self.left.len() != left
    }

    /// Says to the kernel's code, in the entry for `guest`, that the process has room for the whole piece the
    /// page is in. It goes with the entry, and with whatever else comes to be in it.
    pub fn has_room(&mut self, guest: u64) {
        if let Some(Some(last)) = self.way(guest)[3] {
            let entry = self.entry(Some(last), guest, 12);
            if entry.load(Ordering::Relaxed) != 0 {
                entry.fetch_or(F::ROOM, Ordering::SeqCst);
            }
        }
    }

    /// Takes away the entries from `guest` to `end`, all of which count as there. The kernel's code may have taken
    /// some of them out already, where it could not go on with it by itself: those count no more either. Whether
    /// there was one.
    pub fn gone(&mut self, guest: u64, end: u64) -> bool {
        let mut any = false;
        let mut at = guest;
        while at < end {
            let way = self.way(at);
            let there = way.iter().flatten().count();
            let Some(Some(table)) = way[3] else {
                let covers = 1 << COVERS[there - 1];
                at = (at / covers + 1).saturating_mul(covers);
                continue;
            };
            any = true;
            let live = self.live[table as usize];
            let mut gone = 0;
            loop {
                self.entry(Some(table), at, 12).store(0, Ordering::SeqCst);
                gone += 1;
                at += PAGE;
                if at >= end || (at / PAGE) % ENTRIES == 0 {
                    break;
                }
            }
            debug_assert!(gone <= live, "{gone} of {live} entries went at {guest:#x}");
            self.live[table as usize] = live.saturating_sub(gone);
            self.prune(at - PAGE, &way);
        }
        any
    }

    /// Takes away every entry from `guest` to `end`. `taken` is given each.
    pub fn take(&mut self, guest: u64, end: u64, mut taken: impl FnMut(u64)) {
        let mut at = guest;
        while at < end {
            let way = self.way(at);
            let there = way.iter().flatten().count();
            // Nothing is below an entry that is missing: what it covers is passed over.
            let Some(Some(table)) = way[3] else {
                let covers = 1 << COVERS[there - 1];
                at = (at / covers + 1).saturating_mul(covers);
                continue;
            };
            let mut gone = 0;
            loop {
                let before = self.entry(Some(table), at, 12).swap(0, Ordering::SeqCst);
                if before != 0 {
                    gone += 1;
                    taken(before);
                }
                at += PAGE;
                if at >= end || (at / PAGE) % ENTRIES == 0 {
                    break;
                }
            }
            self.live[table as usize] -= gone;
            self.prune(at - PAGE, &way);
        }
    }

    /// Takes the tables on `way` that have no entry any more out of those above them.
    fn prune(&mut self, guest: u64, way: &[Option<Table>; 4]) {
        for level in (1..4).rev() {
            let (Some(Some(table)), Some(above)) = (way[level], way[level - 1]) else {
                return;
            };
            if self.live[table as usize] != 0 {
                return;
            }
            self.lead(above, guest, level - 1, 0);
            self.left.push(table);
            if let Some(above) = above {
                self.live[above as usize] -= 1;
            }
        }
    }

    /// Takes away every entry that leads to the page at `at`, until they are shown again, and
    /// gives the address of each with the entry. They still count as their tables' own. This
    /// goes through all the tables. Only a processor that does not say which address of the
    /// process's led to a page needs it: an ARM64 processor says it.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub fn hide(&mut self, at: u64) -> Vec<(u64, u64)> {
        let mut hidden = Vec::new();
        self.hide_below(None, 0, 0, at - at % PAGE, &mut hidden);
        hidden
    }

    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    fn hide_below(
        &self,
        table: Table,
        level: usize,
        from: u64,
        page: u64,
        hidden: &mut Vec<(u64, u64)>,
    ) {
        for index in 0..ENTRIES {
            let guest = from + (index << COVERS[level]);
            if guest >= F::USER_END {
                return;
            }
            let slot = self.entry(table, guest, COVERS[level]);
            let entry = slot.load(Ordering::Relaxed);
            if entry == 0 {
                continue;
            }
            if level < 3 {
                self.hide_below(Self::below(entry), level + 1, guest, page, hidden);
            } else if F::leads_to(entry) == page {
                slot.store(0, Ordering::SeqCst);
                hidden.push((guest, entry));
            }
        }
    }

    /// Has the entry for `guest` that [`Tables::hide`] took away be there again. Nothing was put
    /// or taken in between.
    pub fn show(&mut self, guest: u64, entry: u64) {
        let last = self.way(guest)[3].expect("a hidden entry's table stays");
        self.entry(last, guest, 12).store(entry, Ordering::SeqCst);
    }

    /// Every table below the top one, each piece of them with where it was attached, once none of them
    /// has an entry and no processor remembers one: they take memory for as long as they are there. The
    /// next entry has new ones made. Nothing comes back while one has an entry.
    pub fn shed(&mut self) -> Vec<(u64, Pages)> {
        if !self.left.is_empty() || self.live.iter().any(|&live| live != 0) {
            return Vec::new();
        }
        self.folded = None;
        self.live = Vec::new();
        self.free = Vec::new();
        let places = (F::TABLES_AT..).step_by(CHUNK * PAGE as usize);
        places.zip(std::mem::take(&mut self.chunks)).collect()
    }

    /// No processor remembers the way to a table that has no entry any more.
    pub fn forgotten(&mut self) {
        self.free.append(&mut self.left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86_64::{leads_to, TABLES_AT, USER_END, X64};

    type Tables = super::Tables<X64>;

    const GUEST: u64 = 0x7123_4567_8000;

    fn put(tables: &mut Tables, guest: u64, pages: u64, at: u64) -> Vec<(u64, u64)> {
        let mut replaced = Vec::new();
        let attach = |_, _, _| Ok::<(), ()>(());
        let entry = |page| at + page * PAGE + 1;
        let told = |before, now| replaced.push((before, now));
        tables.put(guest, pages, entry, attach, told).unwrap();
        replaced
    }

    fn at(tables: &Tables, guest: u64) -> u64 {
        match tables.way(guest)[3] {
            Some(table) => tables.entry(table, guest, 12).load(Ordering::SeqCst),
            None => 0,
        }
    }

    fn used(tables: &Tables) -> usize {
        tables.live.len() - tables.free.len() - tables.left.len()
    }

    #[test]
    fn fr48_each_page_has_an_entry_of_its_own_wherever_it_is() {
        let mut tables = Tables::new();
        // Over the end of one last table, and at both ends of the addresses.
        assert_eq!(put(&mut tables, GUEST, 1000, 0x10_0000_0000), []);
        put(&mut tables, 0, 1, 0x1000);
        put(&mut tables, USER_END - PAGE, 1, 0x2000);
        for page in [0, 1, 375, 376, 999] {
            let entry = 0x10_0000_0000 + page * PAGE + 1;
            assert_eq!(at(&tables, GUEST + page * PAGE), entry);
        }
        assert_eq!(at(&tables, GUEST - PAGE), 0);
        assert_eq!(at(&tables, GUEST + 1000 * PAGE), 0);
        assert_eq!((at(&tables, 0), at(&tables, USER_END - PAGE)), (4097, 8193));
        // What was there is told when another takes its place.
        let replaced = put(&mut tables, GUEST + PAGE, 1, 0x5000);
        assert_eq!(replaced, [(0x10_0000_1001, 0x5001)]);
    }

    #[test]
    fn nfr1_folded_tables_hold_no_memory_and_unfold_as_they_were() {
        let mut tables = Tables::new();
        put(&mut tables, GUEST, 1000, 0x10_0000_0000);
        for far in 1..20 {
            put(&mut tables, far << 39, 1, 0x1000);
        }
        assert!(tables.chunks.len() > 1);
        let (pieces, top) = (tables.chunks.len(), tables.fixed.bytes().to_vec());
        assert_eq!(tables.bytes(), (pieces * CHUNK * PAGE as usize, 0));
        tables.fold();
        assert!(tables.chunks.is_empty());
        tables.fold();
        // A thousand pages that lie together are one step of a few bytes, and so is each of the
        // others with the tables on the way there.
        let (there, folded) = tables.bytes();
        assert!(there == 0 && (1..1000).contains(&folded), "{folded} bytes");
        let mut moved = Vec::new();
        tables.unfold(|at, memory| moved.push((at, memory)));
        assert_eq!(moved.len(), pieces);
        for (index, (at, memory)) in moved.into_iter().enumerate() {
            assert_eq!(at, TABLES_AT + (index * CHUNK) as u64 * PAGE);
            assert_eq!(memory.cast_const(), tables.chunks[index].bytes().as_ptr());
        }
        tables.unfold(|_, _| panic!("they are there"));
        assert_eq!(tables.fixed.bytes(), top);
        for page in 0..1000 {
            let entry = 0x10_0000_0000 + page * PAGE + 1;
            assert_eq!(at(&tables, GUEST + page * PAGE), entry);
        }
        assert_eq!(at(&tables, GUEST + 1000 * PAGE), 0);
        assert_eq!(at(&tables, 19 << 39), 0x1001);
        // They are the same tables for what comes next.
        tables.take(GUEST, GUEST + 1000 * PAGE, |_| {});
        assert_eq!(at(&tables, GUEST), 0);
    }

    #[test]
    fn fr48_hidden_entries_are_all_that_lead_to_a_page_and_come_back() {
        let mut tables = Tables::new();
        let page = 0x10_0000_0000;
        put(&mut tables, GUEST, 3, page - PAGE);
        put(&mut tables, USER_END - PAGE, 1, page);
        let hidden = tables.hide(page + 8);
        let both = [(GUEST + PAGE, page + 1), (USER_END - PAGE, page + 1)];
        assert_eq!(hidden, both);
        assert_eq!(
            (at(&tables, GUEST + PAGE), at(&tables, GUEST)),
            (0, page - PAGE + 1)
        );
        for (guest, entry) in hidden {
            tables.show(guest, entry);
        }
        assert_eq!(at(&tables, GUEST + PAGE), page + 1);
        assert_eq!(at(&tables, USER_END - PAGE), page + 1);
        assert_eq!(tables.hide(page + 5 * PAGE), []);
    }

    #[test]
    fn x_fr33_the_kernels_tables_lead_to_the_process_as_its_own_do() {
        let mut tables = Tables::new();
        // As many bytes as x86-64's take at the least: the top table and three behind it.
        let len = 4 * PAGE as usize;
        tables.show_in(Pages::new(len), crate::inside::x86_64::shown(len));
        // The last page of the addresses, one of the first 2 GiB of the last part, and one far below.
        let (high, gap) = (USER_END - PAGE, 0x7F80_0000_0000);
        for guest in [GUEST, high, gap] {
            put(&mut tables, guest, 1, 0x1000);
        }
        let there = |tables: &Tables| {
            let window = &tables.window.as_ref().unwrap().tables;
            (window.bytes().chunks_exact(8).enumerate())
                .map(|(at, word)| (at as u64, u64::from_ne_bytes(word.try_into().unwrap())))
                .filter(|&(_, entry)| entry != 0)
                .collect::<Vec<_>>()
        };
        let own = |tables: &Tables, table, guest, covers| {
            let entry = tables.entry(table, guest, covers);
            entry.load(Ordering::SeqCst)
        };
        let below = Tables::below(own(&tables, None, high, 39));
        let expected = [
            (256 + (GUEST >> 39), own(&tables, None, GUEST, 39)),
            (512 + 511, own(&tables, below, high, 30)),
        ];
        assert_eq!(there(&tables), expected);
        tables.take(0, USER_END, |_| {});
        assert_eq!(there(&tables), []);
    }

    /// The same where the kernel has a whole half of the addresses for it, as on ARM64. The entries for the
    /// last 2 GiB are for something else, and what is there stays.
    #[test]
    fn x_fr33_the_kernels_upper_half_leads_to_the_process_as_its_own_tables_do() {
        use crate::aarch64::{self, Arm64};

        let mut tables = super::Tables::<Arm64>::new();
        let len = 5 * PAGE as usize;
        let mut pages = Pages::new(len);
        let kept = [len - 2 * PAGE as usize - 16, len - 2 * PAGE as usize - 8];
        for at in kept {
            pages.bytes_mut()[at..at + 8].copy_from_slice(&7u64.to_ne_bytes());
        }
        tables.show_in(pages, crate::inside::aarch64::shown(len));
        // The first page, one of the second half, one of the last part, and the last ones of all.
        let end = aarch64::USER_END;
        let (first, second, last) = (0, end / 2 + PAGE, end - (2 << 30) - PAGE);
        for guest in [first, second, last, end - PAGE] {
            let entry = |_| aarch64::page_entry(0x1000, Access::READ);
            let attach = |_, _: *mut u8, _| Ok::<_, ()>(());
            tables.put(guest, 1, entry, attach, |_, _| {}).unwrap();
        }
        let word = |tables: &super::Tables<Arm64>, at: usize| {
            let bytes = tables.window.as_ref().unwrap().tables.bytes();
            u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap())
        };
        let own = |table, guest, covers| tables.entry(table, guest, covers).load(Ordering::SeqCst);
        let top = PAGE as usize;
        for guest in [first, second] {
            let entry = own(None, guest, 39);
            assert_ne!(entry, 0);
            assert_eq!(word(&tables, top + (guest >> 39) as usize * 8), entry);
        }
        assert_eq!(word(&tables, top + 511 * 8), 0, "it has a table of its own");
        let below = super::Tables::<Arm64>::below(own(None, last, 39));
        let entry = own(below, last, 30);
        assert_ne!(entry, 0);
        assert_eq!(word(&tables, 2 * top + 509 * 8), entry);
        assert_eq!(kept.map(|at| word(&tables, at)), [7, 7]);
    }

    #[test]
    fn x_fr33_an_address_of_the_kernels_leads_to_no_page_of_the_process() {
        let mut tables = Tables::new();
        put(&mut tables, GUEST, 1, 0x4000_0000);
        assert_eq!(tables.leads(GUEST), Some(0x4000_0000));
        for kernels in [USER_END, crate::x86_64::RING0_BASE, u64::MAX] {
            assert_eq!(tables.leads(kernels), None);
        }
    }

    #[test]
    fn nfr4_entries_that_the_kernels_code_wrote_count_once_they_are_noted() {
        let mut tables = Tables::new();
        put(&mut tables, GUEST, 1, 0x4000_0000);
        tables.has_room(GUEST);
        assert_eq!(at(&tables, GUEST), 0x4000_0001 | X64::ROOM);
        // A page that is not there says nothing.
        tables.has_room(GUEST + PAGE);
        assert_eq!(at(&tables, GUEST + PAGE), 0);

        let last = tables.way(GUEST)[3].unwrap();
        let entry = tables.entry(last, GUEST + PAGE, 12);
        entry.store(0x4000_1001, Ordering::SeqCst);
        tables.noted(GUEST + PAGE, 1);
        // The table stays for the one that is left, and goes with it.
        tables.take(GUEST, GUEST + PAGE, |_| ());
        assert_eq!(at(&tables, GUEST + PAGE), 0x4000_1001);
        // It is said anew for whatever comes to be there.
        put(&mut tables, GUEST, 1, 0x4000_0000);
        assert_eq!(at(&tables, GUEST), 0x4000_0001);
        tables.take(GUEST, GUEST + 2 * PAGE, |_| ());
        assert_eq!(used(&tables), 0);
    }

    /// The kernel's code takes an entry away and writes another into the same table before the process hears of
    /// either. The table stays until the process has heard of all, also as it is folded meanwhile.
    #[test]
    fn nfr4_a_table_stays_until_all_that_the_kernels_code_wrote_there_is_noted() {
        let mut tables = Tables::new();
        put(&mut tables, GUEST, 1, 0x4000_0000);
        let last = tables.way(GUEST)[3].unwrap();
        let write = |tables: &Tables, page: u64, entry| {
            let word = tables.entry(last, GUEST + page * PAGE, 12);
            word.store(entry, Ordering::SeqCst);
        };
        write(&tables, 0, 0);
        write(&tables, 1, 0x4000_1001);
        tables.taken(GUEST, 1);
        tables.fold();
        tables.unfold(|_, _| ());
        assert_eq!(at(&tables, GUEST + PAGE), 0x4000_1001);
        tables.noted(GUEST + PAGE, 1);
        assert!(!tables.tidy(), "it has an entry");
        assert_eq!(at(&tables, GUEST + PAGE), 0x4000_1001);
        write(&tables, 1, 0);
        tables.taken(GUEST + PAGE, 1);
        assert_eq!(used(&tables), 3);
        assert!(tables.tidy());
        assert_eq!(used(&tables), 0);
        assert!(!tables.tidy());
    }

    /// The kernel's code writes entries and takes them away again, in any order, and goes on while the process hears
    /// of what it did before: some of that at a time, or all of it with a change of the process's own behind. Each
    /// time that all was said the tables have what was written last, and none is there that has no entry.
    #[test]
    fn nfr4_entries_count_in_the_order_in_which_the_kernels_code_says_what_it_did() {
        const TABLES: u64 = 3;
        const EACH: u64 = 4;
        let guest = |page: u64| GUEST + (page / EACH) * (1 << COVERS[2]) + page % EACH * PAGE;
        let mut tables = Tables::new();
        // What is there, what the process knows to be there, and what it has yet to hear: a page, and whether it
        // was written.
        let mut there = [0u64; (TABLES * EACH) as usize];
        let mut known = [false; (TABLES * EACH) as usize];
        let mut said = std::collections::VecDeque::new();
        let mut seed = 1u64;
        let mut any = |below: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % below
        };
        let hear = |tables: &mut Tables, known: &mut [bool], (page, written): (u64, bool)| {
            let knows = &mut known[page as usize];
            match (written, std::mem::replace(knows, written)) {
                (true, before) => {
                    assert!(!before, "one is written only where none is");
                    tables.noted(guest(page), 1);
                }
                (false, true) => tables.taken(guest(page), 1),
                (false, false) => {}
            }
        };
        let mut again = 0;
        for step in 1..50_000u64 {
            let page = any(TABLES * EACH);
            let index = page as usize;
            match any(10) {
                // Only into a table that is there.
                0..4 => {
                    let Some(Some(last)) = tables.way(guest(page))[3] else {
                        continue;
                    };
                    if there[index] == 0 {
                        there[index] = 0x4000_0000 + step * PAGE + 1;
                        let entry = tables.entry(Some(last), guest(page), 12);
                        entry.store(there[index], Ordering::SeqCst);
                        said.push_back((page, true));
                    }
                }
                4..7 => {
                    if let Some(Some(last)) = tables.way(guest(page))[3] {
                        let entry = tables.entry(Some(last), guest(page), 12);
                        entry.store(0, Ordering::SeqCst);
                    }
                    // It is written, not heard of, and gone.
                    again += u64::from(there[index] != 0 && !known[index]);
                    there[index] = 0;
                    said.push_back((page, false));
                }
                7 => {
                    for _ in 0..any(said.len() as u64 + 1) {
                        hear(&mut tables, &mut known, said.pop_front().unwrap());
                    }
                }
                8 => {
                    tables.fold();
                    tables.unfold(|_, _| ());
                }
                _ => {
                    for one in said.drain(..) {
                        hear(&mut tables, &mut known, one);
                    }
                    if any(2) == 0 {
                        tables.take(guest(page), guest(page) + PAGE, |_| ());
                        there[index] = 0;
                    } else {
                        put(&mut tables, guest(page), 1, 0x8000_0000 + step * PAGE);
                        there[index] = 0x8000_0000 + step * PAGE + 1;
                    }
                    known[index] = there[index] != 0;
                    tables.tidy();
                    tables.forgotten();
                    for page in 0..TABLES * EACH {
                        assert_eq!(
                            at(&tables, guest(page)),
                            there[page as usize],
                            "step {step}"
                        );
                        assert_eq!(known[page as usize], there[page as usize] != 0);
                    }
                    let last = there
                        .chunks(EACH as usize)
                        .filter(|one| one.iter().any(|&it| it != 0));
                    let last = last.count();
                    // The last ones, and the two above them all.
                    assert_eq!(
                        used(&tables),
                        last + if last == 0 { 0 } else { 2 },
                        "step {step}"
                    );
                }
            }
        }
        assert!(again > 100, "hardly anything went before it was heard of");
    }

    /// The kernel's code took some entries and then found that it could not go on by itself: the process takes all.
    #[test]
    fn nfr4_entries_that_the_kernels_code_took_before_it_gave_up_count_no_more() {
        let mut tables = Tables::new();
        put(&mut tables, GUEST, 4, 0x4000_0000);
        let last = tables.way(GUEST)[3].unwrap();
        for page in 0..2 {
            let entry = tables.entry(last, GUEST + page * PAGE, 12);
            entry.store(0, Ordering::SeqCst);
        }
        assert!(tables.gone(GUEST, GUEST + 3 * PAGE));
        assert_eq!(at(&tables, GUEST + 3 * PAGE), 0x4000_3001);
        assert!(tables.gone(GUEST + 3 * PAGE, GUEST + 4 * PAGE));
        assert_eq!(used(&tables), 0);
        assert!(!tables.gone(GUEST, GUEST + PAGE));
    }

    #[test]
    fn x_fr23_tables_with_no_entry_are_let_go_of_and_made_again() {
        let mut tables = Tables::new();
        put(&mut tables, GUEST, 3, 0x4000_0000);
        assert!(tables.shed().is_empty(), "it has entries");
        tables.take(GUEST, GUEST + 3 * PAGE, |_| ());
        assert!(tables.shed().is_empty(), "a processor may remember them");
        tables.forgotten();
        let gone = tables.shed();
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].0, TABLES_AT);
        assert_eq!(tables.bytes(), (0, 0));
        assert_eq!(at(&tables, GUEST), 0, "a way is left");

        put(&mut tables, GUEST, 1, 0x5000_0000);
        assert_eq!(at(&tables, GUEST), 0x5000_0001);
        assert_eq!(at(&tables, GUEST + PAGE), 0);
    }

    #[test]
    fn nfr1_tables_with_no_entry_are_used_again_once_they_are_forgotten() {
        let mut tables = Tables::new();
        put(&mut tables, GUEST, 1000, 0x10_0000_0000);
        put(&mut tables, GUEST + (1 << 39), 3, 0x20_0000_0000);
        let mut taken = Vec::new();
        tables.take(0, GUEST + 999 * PAGE, |entry| taken.push(leads_to(entry)));
        assert_eq!(taken.len(), 999);
        assert_eq!(taken[998], 0x10_0000_0000 + 998 * PAGE);
        assert_eq!(
            at(&tables, GUEST + 999 * PAGE) & !1,
            0x10_0000_0000 + 999 * PAGE
        );
        tables.take(0, USER_END, |_| {});
        assert_eq!(used(&tables), 0);
        assert!(!tables.left.is_empty());
        let free = tables.free.len();
        tables.forgotten();
        assert!(tables.free.len() > free && tables.left.is_empty());
        assert!(tables
            .chunks
            .iter()
            .all(|it| it.bytes().iter().all(|&byte| byte == 0)));
        assert_eq!(at(&tables, GUEST), 0);
    }
}
