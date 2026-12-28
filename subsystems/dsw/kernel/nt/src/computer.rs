//! What the computer says of itself (SMBIOS): who made it, which one it is, and how much it has. Every computer that a
//! system of this kind runs on has these tables, and programs take it for granted that they are there.
//!
//! It says what is true of the guest's computer: that DSX made it, and a number that this guest alone has. Nothing of
//! the host's own tables is in it, whose numbers are of the computer that somebody bought.
//!
//! The form is the public specification's (DMTF DSP0134), version 3.3.

use dsx_memory::PAGE;

/// The version of the form.
const VERSION: [u8; 2] = [3, 3];
/// What begins the header that leads to the tables, and its length.
const BEGINS: &[u8; 5] = b"_SM3_";
const HEADER: usize = 24;

const MAKER: &str = "DSX";
const PRODUCT: &str = "Desktop Subsystem for Windows";
const RELEASE: &str = env!("CARGO_PKG_VERSION");
/// When the firmware was made, as the form wants it.
const MADE: &str = "12/28/2026";

/// The number of each table, by which others name it.
const COMPUTER: u16 = 1;
const PROCESSOR: u16 = 4;
const MEMORY: u16 = 16;
/// Nothing is told by another table.
const NONE: u16 = 0xFFFE;
const NO_CACHE: u16 = 0xFFFF;

/// One table: what it is, and the texts that it names by their order from 1 on.
fn table(kind: u8, number: u16, body: &[&[u8]], texts: &[&str]) -> Vec<u8> {
    let body = body.concat();
    let mut table = vec![kind, 4 + body.len() as u8];
    table.extend(number.to_le_bytes());
    table.extend(body);
    for text in texts {
        table.extend(text.as_bytes());
        table.push(0);
    }
    // One without a text has the end of one all the same.
    if texts.is_empty() {
        table.push(0);
    }
    table.push(0);
    table
}

/// A number for the computer out of `id`, as such numbers are written: one that is made by a way of its own.
fn number(id: [u8; 16]) -> [u8; 16] {
    let mut number = id;
    number[7] = number[7] & 0x0F | 0x80;
    number[8] = number[8] & 0x3F | 0x80;
    number
}

/// The tables of a computer with `processors` and `memory` bytes. `id` is what no other guest has.
fn tables(processors: u8, memory: u64, id: Option<[u8; 16]>) -> Vec<u8> {
    const UNKNOWN: u8 = 2;
    // What is not known of the firmware is said to be so. It is one of the new kind.
    let (not_told, is_new) = (1u64 << 3, 1u8 << 3);
    let firmware = table(
        0,
        0,
        &[
            &[1, 2, 0, 0, 3, 0],
            &not_told.to_le_bytes(),
            &[0, is_new],
            &[0, 0, 0xFF, 0xFF, 0, 0],
        ],
        &[MAKER, RELEASE, MADE],
    );
    // Ones all over stand for a computer that has no number yet.
    let id = id.map_or([0xFF; 16], number);
    let by_switch = 6;
    let computer = table(
        1,
        COMPUTER,
        &[&[1, 2, 3, 0], &id, &[by_switch, 0, 0]],
        &[MAKER, PRODUCT, RELEASE],
    );
    // A desktop computer, with nothing wrong.
    let case = table(3, 3, &[&[1, 3, 0, 0, 0, 3, 3, 3, 3], &[0; 9]], &[MAKER]);
    let central = 3;
    let there_and_on = 0x41;
    let of_64_bits = 1u16 << 2;
    let count = u16::from(processors).to_le_bytes();
    let processor = table(
        4,
        PROCESSOR,
        &[
            &[1, central, UNKNOWN, 0],
            &[0; 8],
            &[0; 8],
            &[there_and_on, UNKNOWN],
            &[NO_CACHE.to_le_bytes(); 3].concat(),
            &[0; 3],
            &[processors; 3],
            &of_64_bits.to_le_bytes(),
            &u16::from(UNKNOWN).to_le_bytes(),
            &[count; 3].concat(),
        ],
        &["CPU"],
    );
    // All of it is one piece on the board, which is told in KiB, in MiB, or in bytes where that is too short.
    const ELSEWHERE: u32 = 1 << 31;
    const LONG: u16 = 0x7FFF;
    let small = u32::try_from(memory >> 10)
        .ok()
        .filter(|len| *len < ELSEWHERE);
    let (on_board, system, no_check) = (3, 3, 3);
    let whole = table(
        16,
        MEMORY,
        &[
            &[on_board, system, no_check],
            &small.unwrap_or(ELSEWHERE).to_le_bytes(),
            &NONE.to_le_bytes(),
            &1u16.to_le_bytes(),
            &(if small.is_some() { 0 } else { memory }).to_le_bytes(),
        ],
        &[],
    );
    let megabytes = (memory >> 20) as u32;
    let short = u16::try_from(megabytes).ok().filter(|len| *len < LONG);
    let bits = 64u16.to_le_bytes();
    let piece = table(
        17,
        17,
        &[
            &MEMORY.to_le_bytes(),
            &NONE.to_le_bytes(),
            &bits,
            &bits,
            &short.unwrap_or(LONG).to_le_bytes(),
            &[UNKNOWN, 0, 1, 0, UNKNOWN],
            &(1u16 << 2).to_le_bytes(),
            &[0; 7],
            &(if short.is_some() { 0 } else { megabytes }).to_le_bytes(),
            &[0; 8],
        ],
        &["Memory"],
    );
    let last = small.map_or(u32::MAX, |len| len.saturating_sub(1));
    let far = if small.is_some() { 0 } else { memory - 1 };
    let begins = if small.is_some() { 0 } else { u32::MAX };
    let place = table(
        19,
        19,
        &[
            &begins.to_le_bytes(),
            &last.to_le_bytes(),
            &MEMORY.to_le_bytes(),
            &[1],
            &0u64.to_le_bytes(),
            &far.to_le_bytes(),
        ],
        &[],
    );
    let started_well = table(32, 32, &[&[0; 7]], &[]);
    let end = table(127, 127, &[], &[]);
    [
        firmware,
        computer,
        case,
        processor,
        whole,
        piece,
        place,
        started_well,
        end,
    ]
    .concat()
}

/// The header and, behind it, the tables of a computer with `processors` and `memory` bytes, for the place `at` of memory.
/// `id` is what no other guest has, if anything is.
pub fn told(at: u64, processors: u8, memory: u64, id: Option<[u8; 16]>) -> Vec<u8> {
    let tables = tables(processors, memory, id);
    debug_assert!(tables.len() < PAGE as usize);
    let mut told = BEGINS.to_vec();
    told.extend([0, HEADER as u8, VERSION[0], VERSION[1], 0, 1, 0]);
    told.extend((tables.len() as u32).to_le_bytes());
    // Behind the header, where the next number of 16 bytes begins.
    let begins = HEADER.next_multiple_of(16);
    told.extend((at + begins as u64).to_le_bytes());
    told[5] = crate::acpi::sum(&told);
    told.resize(begins, 0);
    told.extend(tables);
    told
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytes::{u16_at, u32_at, u64_at};

    /// Each table with its texts, as whoever reads them goes from one to the next.
    fn read(mut told: &[u8]) -> Vec<(u8, Vec<u8>, Vec<String>)> {
        let mut all = Vec::new();
        while let [kind, len, ..] = told {
            let (own, rest) = told.split_at(usize::from(*len));
            let end = rest.windows(2).position(|two| two == [0, 0]).unwrap();
            let texts = rest[..end].split(|byte| *byte == 0);
            let texts = texts.map(|text| String::from_utf8(text.to_vec()).unwrap());
            let texts = texts.filter(|text| !text.is_empty()).collect();
            all.push((*kind, own.to_vec(), texts));
            told = &rest[end + 2..];
        }
        all
    }

    #[test]
    fn w_fr1_the_computer_says_who_made_it_and_which_one_it_is() {
        let id = *b"DSW disk\x01\x02\x03\x04\x05\x06\x07\x08";
        let told = told(0x5000, 2, 4 << 30, Some(id));
        assert_eq!(&told[..5], BEGINS);
        assert_eq!(crate::acpi::sum(&told[..HEADER]), 0);
        assert_eq!((told[6], told[7], told[8]), (24, 3, 3));
        let begins = (u64_at(&told, 16).unwrap() - 0x5000) as usize;
        let tables = &told[begins..];
        assert_eq!(u32_at(&told, 12).unwrap() as usize, tables.len());
        let all = read(tables);
        let kinds: Vec<u8> = all.iter().map(|(kind, ..)| *kind).collect();
        assert_eq!(kinds, [0, 1, 3, 4, 16, 17, 19, 32, 127]);
        // The least length that the form gives each in this version.
        let lens: Vec<usize> = all.iter().map(|(_, own, _)| own.len()).collect();
        assert_eq!(lens, [26, 27, 22, 48, 23, 40, 31, 11, 4]);
        let (_, computer, texts) = &all[1];
        assert_eq!(texts, &["DSX", PRODUCT, RELEASE]);
        // Another guest is another computer, and it has no number from anywhere else.
        assert_eq!(computer[8..24], number(id));
        assert_eq!(computer[7], 0);
        assert_ne!(
            number(id),
            number(*b"DSW disk\x01\x02\x03\x04\x05\x06\x07\x09")
        );
        let (_, processor, _) = &all[3];
        assert_eq!((processor[35], u16_at(processor, 42)), (2, Some(2)));
        let (_, whole, _) = &all[4];
        assert_eq!(u32_at(whole, 7), Some(4 << 20));
        assert_eq!(u16_at(&all[5].1, 12), Some(4096));
        assert_eq!(u32_at(&all[6].1, 8), Some((4 << 20) - 1));
    }

    #[test]
    fn w_fr1_more_memory_than_the_short_fields_hold_is_told_in_the_long_ones() {
        let told = told(0, 1, 4 << 40, None);
        let all = read(&told[HEADER.next_multiple_of(16)..]);
        assert_eq!(all[1].1[8..24], [0xFF; 16]);
        let (whole, piece, place) = (&all[4].1, &all[5].1, &all[6].1);
        assert_eq!(u32_at(whole, 7), Some(1 << 31));
        assert_eq!(u64_at(whole, 15), Some(4 << 40));
        assert_eq!(
            (u16_at(piece, 12), u32_at(piece, 28)),
            (Some(0x7FFF), Some(4 << 20))
        );
        assert_eq!(u64_at(place, 23), Some((4 << 40) - 1));
    }
}
