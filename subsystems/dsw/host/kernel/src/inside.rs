//! Where the threads of a guest's program are in its own code, for whoever looks for what it waits for: the kernel only sees
//! that it waits. A stack has the places that calls come back to, and those of calls that are over as well.
//!
//! What went wrong in a thread is told as well: an exception lies on the stack of the thread that has it, with what it was
//! given, which is where a library says why it ended its program.
//!
//! A library's places have names when its public file of symbols is in the folder that was named, as `<library>.pdb`.

use std::collections::HashMap;
use std::path::Path;

use dsw_nt::bytes::{u16_at, u32_at};
use dsw_nt::space;
use dsw_nt::start::Ready;
use dsw_nt::symbols::{names, Symbols};
use dsx_memory::Pool;

use crate::programs::Program;

/// How many words of a stack are looked at, and how many callers are said of each thread. An exception lies beneath all that
/// was called since.
const WORDS: u64 = 1 << 15;
const SAID: usize = 40;
const PAGE: usize = 4096;

/// The names of a library's places, in the order of these.
type Names = Vec<(u32, String)>;

/// Where the sections of a program's file begin in it, by its head.
fn sections(head: &[u8]) -> Option<Vec<u32>> {
    let at = u32_at(head, 0x3C)? as usize;
    let count = usize::from(u16_at(head, at + 6)?);
    let first = at + 24 + usize::from(u16_at(head, at + 20)?);
    (0..count)
        .map(|index| u32_at(head, first + index * 40 + 12))
        .collect()
}

/// The place `at` in a library whose places have `names`.
fn named(names: &Names, at: u32) -> Option<String> {
    let behind = names.partition_point(|(place, _)| *place <= at);
    let (place, name) = names.get(behind.checked_sub(1)?)?;
    Some(format!("{name}+{:#x}", at - place))
}

/// An exception as the system writes one down (`EXCEPTION_RECORD`): what it is, where it was, and what it was given.
#[derive(Debug, PartialEq, Eq)]
struct Exception {
    code: u32,
    at: u64,
    given: Vec<u64>,
}

/// The exception that lies at `at`, if one does. `is_code` says whether an address is in a program's file.
fn exception(
    read: &dyn Fn(u64) -> Option<u64>,
    is_code: &dyn Fn(u64) -> bool,
    at: u64,
) -> Option<Exception> {
    /// The most that one is given.
    const MOST: u64 = 15;
    // It goes no further, it came while another was looked at, and a program raised it itself.
    const FLAGS: u32 = 0xFF;
    let word = |index: u64| read(at + index * 8);
    let first = word(0)?;
    let (code, flags) = (first as u32, (first >> 32) as u32);
    // The two highest bits say that it is an error.
    let is_one = code >> 30 == 3 && flags & !FLAGS == 0 && word(1)? == 0;
    let (place, count) = (word(2)?, word(3)? & 0xFFFF_FFFF);
    if !is_one || count > MOST || !is_code(place) {
        return None;
    }
    let given: Option<Vec<u64>> = (0..count).map(|index| word(4 + index)).collect();
    Some(Exception {
        code,
        at: place,
        given: given?,
    })
}

/// Whether a call is right before `at`: near ones, and those by an address in memory or in a register.
fn is_behind_call(read: &dyn Fn(u64) -> Option<u64>, at: u64) -> bool {
    let byte = |back: u64| {
        let at = at.checked_sub(back)?;
        read(at & !7).map(|word| (word >> (at % 8 * 8)) as u8)
    };
    // One of `first` bytes, as its second and third say how long it is.
    let is_other = |first: u64| {
        let Some(more) =
            byte(first - 1).filter(|more| byte(first) == Some(0xFF) && more >> 3 & 7 == 2)
        else {
            return false;
        };
        let has_index = more >> 6 != 3 && more & 7 == 4;
        let base = match has_index && first > 2 {
            true => byte(first - 2).map(|index| index & 7),
            false => Some(more & 7),
        };
        let away = match more >> 6 {
            0 if base == Some(5) => 4,
            1 => 1,
            2 => 4,
            _ => 0,
        };
        first == 2 + u64::from(has_index) + away
    };
    byte(5) == Some(0xE8) || [2, 3, 4, 6, 7].into_iter().any(is_other)
}

/// Says it of all programs in `all` that are called `wanted`.
pub fn tell(
    symbols: &[u8],
    memory: &Pool,
    (all, tables): (&[Program], u64),
    wanted: &str,
    folder: Option<&Path>,
) -> dsw_nt::Result<()> {
    let known = Symbols::read(symbols)?;
    let (thread, frame) = (known.layout("_KTHREAD")?, known.layout("_KTRAP_FRAME")?);
    let (frame_at, block_at) = (thread.field("TrapFrame")?, thread.field("Teb")?);
    let (stack_at, code_at) = (frame.field("Rsp")?, frame.field("Rip")?);
    /// Where the block of a thread says where its stack begins, and down to where it is in use.
    const BASE: u64 = 8;
    const LIMIT: u64 = 16;
    let read = |at: u64| space::read(memory, tables, at);
    let mut libraries: HashMap<u64, Names> = HashMap::new();
    for one in all
        .iter()
        .filter(|one| one.name.eq_ignore_ascii_case(wanted))
    {
        println!("inside {} at {:#x}:", one.name, one.at);
        let own = one.own_tables();
        let its = |at: u64| space::read(memory, own, at);
        let mut place = |at: u64| {
            let (base, _, name) =
                (one.files.iter()).find(|(base, len, _)| (*base..base + len).contains(&at))?;
            let names = libraries.entry(*base).or_insert_with(|| {
                let mut head = vec![0; PAGE];
                let read = space::read_all(memory, own, *base, &mut head);
                let sections = read.and_then(|()| sections(&head)).unwrap_or_default();
                let stem = name.rsplit_once('.').map_or(&**name, |(stem, _)| stem);
                let file = folder.map(|folder| folder.join(format!("{stem}.pdb")));
                let file = file.and_then(|file| std::fs::read(file).ok());
                let mut all = file.map_or(Names::new(), |file| names(&file, &sections));
                all.sort_unstable();
                all
            });
            let inside = (at - base) as u32;
            let known = named(names, inside);
            let known = known.map_or(String::new(), |known| format!(" ({known})"));
            Some(format!("{name}+{inside:#x}{known}"))
        };
        for (at, ..) in &one.threads {
            let word = |of: usize| read(at + of as u64).filter(|word| *word != 0);
            let (Some(frame), Some(block)) = (word(frame_at), word(block_at)) else {
                continue;
            };
            let (stack, code) = (
                read(frame + stack_at as u64).unwrap_or(0),
                read(frame + code_at as u64).unwrap_or(0),
            );
            let base = its(block + BASE).unwrap_or(0);
            let limit = its(block + LIMIT).unwrap_or(0);
            if base == 0 {
                println!("  its thread {at:#x} has a stack that is not in memory");
                continue;
            }
            // One that was interrupted in the kernel says where it stood there. All of its own stack is looked at then.
            let stack = match (limit..base).contains(&stack) {
                true => stack,
                false => limit,
            };
            let now = place(code).unwrap_or_else(|| format!("{code:#x}"));
            println!("  its thread {at:#x} is at {now}, called from:");
            let words = base.saturating_sub(stack) / 8;
            let is_code = |at: u64| {
                let mut files = one.files.iter();
                files.any(|(base, len, _)| (*base..base + len).contains(&at))
            };
            let mut met = Vec::new();
            for index in 0..words.min(WORDS) {
                let found = exception(&its, &is_code, stack + index * 8);
                // It is copied from one place to the next on its way.
                if let Some(found) = found.filter(|found| !met.contains(found)) {
                    met.push(found);
                }
            }
            for Exception { code, at, given } in met {
                let at = place(at).unwrap_or_else(|| format!("{at:#x}"));
                println!("    exception {code:#x} at {at}, given {given:#x?}");
            }
            let mut said = 0;
            for index in 0..words.min(WORDS) {
                // A page that was not used for long may be away, and those before it not.
                let Some(word) = its(stack + index * 8) else {
                    continue;
                };
                let caller = place(word).filter(|_| is_behind_call(&its, word));
                if let Some(caller) = caller {
                    println!("    {caller}");
                    said += 1;
                }
                if said == SAID {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// The programs of a run, as [`crate::programs::all`] gives them, or none.
pub fn all(ready: &Ready, symbols: &[u8], memory: &Pool, tables: u64) -> Vec<Program> {
    crate::programs::all(ready, symbols, memory, tables).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr1_a_place_in_a_library_is_told_by_the_name_before_it() {
        let names = vec![(0x1000, "First".to_owned()), (0x1100, "Second".to_owned())];
        assert_eq!(named(&names, 0x10FF).as_deref(), Some("First+0xff"));
        assert_eq!(named(&names, 0x1100).as_deref(), Some("Second+0x0"));
        assert_eq!(named(&names, 0xFFF), None);
        let mut head = vec![0; 0x200];
        head[0x3C] = 0x80;
        // Two sections, behind an optional head of 0x10 bytes.
        head[0x86] = 2;
        head[0x94] = 0x10;
        for (index, at) in [0x1000u32, 0x5000].into_iter().enumerate() {
            let place = 0x80 + 24 + 0x10 + index * 40 + 12;
            head[place..place + 4].copy_from_slice(&at.to_le_bytes());
        }
        assert_eq!(sections(&head), Some(vec![0x1000, 0x5000]));
        assert_eq!(sections(&head[..0x90]), None);
    }

    #[test]
    fn w_fr1_an_exception_is_told_with_what_it_was_given() {
        const CODE: u64 = 0x7FFF_0000_1000;
        let words = [1, 0x81_E046_4645, 0, CODE, 2, 0x8000_4005, 7, 9];
        let read = |words: [u64; 8]| move |at: u64| words.get((at / 8) as usize).copied();
        let is_code = |at: u64| at == CODE;
        let found = exception(&read(words), &is_code, 8);
        let expected = Exception {
            code: 0xE046_4645,
            at: CODE,
            given: vec![0x8000_4005, 7],
        };
        assert_eq!(found, Some(expected));
        assert_eq!(exception(&read(words), &is_code, 0), None);
        // It is none when it was nowhere, when it has too much, and when it is no error.
        for (index, word) in [(3, 5), (4, 16), (1, 0x81_0046_4645)] {
            let mut words = words;
            words[index] = word;
            assert_eq!(exception(&read(words), &is_code, 8), None);
        }
    }

    #[test]
    fn w_fr1_only_what_a_call_comes_back_to_is_a_caller() {
        let code = [
            0x90, 0x90, 0x90, 0xE8, 0, 0, 0, 0, 0xFF, 0xD0, 0x90, 0x90, 0, 0, 0, 0,
        ];
        let read = |at: u64| {
            let some = code.get(at as usize..at as usize + 8)?;
            Some(u64::from_le_bytes(some.try_into().ok()?))
        };
        let found: Vec<u64> = (0..12).filter(|at| is_behind_call(&read, *at)).collect();
        assert_eq!(found, [8, 10]);
        // By rax, [rax], [rsp], [rax + 1], [rsp + 1], [rip + 1], [rax + 1] and [rsp + 1] of four bytes.
        let calls: [&[u8]; 8] = [
            &[0xFF, 0xD0],
            &[0xFF, 0x10],
            &[0xFF, 0x14, 0x24],
            &[0xFF, 0x50, 1],
            &[0xFF, 0x54, 0x24, 1],
            &[0xFF, 0x15, 1, 0, 0, 0],
            &[0xFF, 0x90, 1, 0, 0, 0],
            &[0xFF, 0x94, 0x24, 1, 0, 0, 0],
        ];
        for call in calls {
            let mut code = [0x90; 24];
            code[8..8 + call.len()].copy_from_slice(call);
            let read = |at: u64| {
                let some = code.get(at as usize..at as usize + 8)?;
                Some(u64::from_le_bytes(some.try_into().ok()?))
            };
            let found: Vec<u64> = (8..17).filter(|at| is_behind_call(&read, *at)).collect();
            assert_eq!(found, [8 + call.len() as u64], "{call:x?}");
        }
    }
}
