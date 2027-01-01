//! What the kernel's page tables hold on an x86-64 processor.

use super::{Entries, Rights, Shown, Table, PAGE, SLOTS, TOP};
use crate::x86_64::{TABLES_AT, TABLES_END, X64};

const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const LARGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;

impl Entries for X64 {
    const TABLES_END: u64 = TABLES_END;

    fn table(table: u64) -> u64 {
        table | PRESENT | WRITABLE | ACCESSED
    }

    fn memory(place: u64, level: usize, rights: Rights) -> u64 {
        let rights = match rights {
            Rights::Code => 0,
            Rights::Constants => NO_EXECUTE,
            Rights::Data => WRITABLE | NO_EXECUTE,
        };
        let large = if level == 3 { 0 } else { LARGE };
        place | rights | large | PRESENT | ACCESSED | DIRTY
    }

    /// The fixed pages are where the process's tables have them too: the way between the two is there
    /// in both.
    ///
    /// The entry behind the kernel's half has a table of its own ([`shown`]): it leads to
    /// the fixed pages, to the threads' slots ([`crate::door`]) and to the process's tables, and further up to the end of the
    /// process's memory ([`crate::tables::Tables::show_in`]). The last two tables lead to the slots, and
    /// are for the process's table of the fixed pages too.
    fn beside(tables: &mut Vec<Table>) {
        // What is the process's there is told apart below: this entry allows ring 3 its use, so that
        // the processor still knows such a page as the process's.
        let own = TOP + tables.len() as u64 * PAGE;
        tables[0][511] = own | PRESENT | WRITABLE | USER | ACCESSED;
        let last = own + 2 * PAGE;
        let mut fixed = [0u64; 512];
        fixed[0] = PRESENT | ACCESSED | DIRTY | LARGE;
        fixed[1] = Self::table(own + PAGE);
        // The process's own tables below its top one, which are all in this 1 GiB: ring 0 puts new pages into
        // them. Ring 3 has no way there.
        const { assert!(TABLES_AT == 1 << 30 && TABLES_END == 2 << 30) };
        fixed[2] = TABLES_AT | PRESENT | WRITABLE | NO_EXECUTE | ACCESSED | DIRTY | LARGE;
        tables.push(fixed);
        let mut slots = [[0u64; 512]; 2];
        slots[0][0] = Self::table(last);
        for (slot, place) in slots[1].iter_mut().zip((SLOTS..TOP).step_by(PAGE as usize)) {
            *slot = place | PRESENT | WRITABLE | NO_EXECUTE | ACCESSED | DIRTY;
        }
        // The last entry leads to this very table: ring 0 has a page of the program's memory be behind one of the
        // entries between, to write what is in it before the program has it. Ring 3 has no way to this one either.
        slots[1][511] = last | PRESENT | WRITABLE | NO_EXECUTE | ACCESSED | DIRTY;
        const { assert!(TOP - SLOTS < 256 * PAGE) };
        tables.extend(slots);
    }
}

/// Where kernel's tables of `len` bytes lead to the process's memory: from the middle of the top one on.
pub(crate) fn shown(len: usize) -> Shown {
    Shown {
        first: 256 * 8,
        parts: 255,
        last: len - 3 * PAGE as usize,
        left_out: 0..3,
    }
}

/// The entry for the table of the fixed pages that leads to the slots, in kernel's tables of `len`
/// bytes.
pub(crate) fn slots_entry(len: usize) -> u64 {
    X64::table(TOP + len as u64 - 2 * PAGE)
}

#[cfg(test)]
impl super::tests::Reads for X64 {
    fn read(entry: u64, level: usize) -> Option<(u64, Option<Rights>)> {
        let leads_to = entry & 0x000F_FFFF_FFFF_F000;
        if entry & PRESENT == 0 {
            return None;
        }
        if level < 3 && entry & LARGE == 0 {
            return Some((leads_to, None));
        }
        assert_eq!(entry & USER, 0, "the program may use it");
        let rights = match entry & (WRITABLE | NO_EXECUTE) {
            0 => Rights::Code,
            NO_EXECUTE => Rights::Constants,
            both => {
                assert_eq!(both, WRITABLE | NO_EXECUTE, "it is written and run");
                Rights::Data
            }
        };
        Some((leads_to, Some(rights)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel's code knows by itself where the table is that it puts a page into, and which entries are free.
    #[test]
    fn nfr4_the_table_of_the_slots_leads_to_itself_and_has_entries_free_for_the_kernels_code() {
        let mut tables = vec![[0u64; 512]; 3];
        X64::beside(&mut tables);
        let place = |table: usize| TOP + table as u64 * PAGE;
        let last = tables.len() - 1;
        let rights = PRESENT | WRITABLE | NO_EXECUTE | ACCESSED | DIRTY;
        assert_eq!(tables[last][511], place(last) | rights);
        assert!(tables[last][256..511].iter().all(|&entry| entry == 0));
        // By the entry of 1 GiB behind the one for the fixed pages, whose first table it is.
        let fixed = tables.len() - 3;
        assert_eq!(tables[fixed][1], X64::table(place(last - 1)));
        assert_eq!(tables[last - 1][0], X64::table(place(last)));
        assert_eq!(rights & USER, 0);
    }
}
