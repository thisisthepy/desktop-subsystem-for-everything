//! What the computer has, in the tables an NT kernel looks for (ACPI): one processor with its own
//! interrupt controller, the device of our input driver, and none of the devices of old. The tables are only data. What
//! the guest uses of the host's, its drivers ask the host for. The input is a device here because it is the one that has
//! something to say by itself, and Windows gives interrupts only to devices that say they need one.
//!
//! Their form is the public specification's.

use crate::space::{Holds, Space, KERNEL};
use crate::Result;
use dsx_memory::PAGE;

/// Who made them, as the tables say it: six bytes and eight.
const MAKER: &[u8; 6] = b"DSX   ";
const TABLE: &[u8; 8] = b"DSW     ";

/// The length of what every table begins with.
const HEADER: usize = 36;
/// The length of the table of fixed facts in the form of version 6.
const FACTS: usize = 276;

/// Of the flags of the table of fixed facts: `wbinvd` works, there are no buttons, and there is none of
/// the hardware that the specification once asked for.
const FLAGS: u32 = 1 | 1 << 4 | 1 << 5 | 1 << 20;
/// Of its flags for the start of old computers: there is no screen and no clock of theirs, and nobody may
/// look for either.
const NONE_OF_OLD: u16 = 1 << 2 | 1 << 5;

/// The bytes add up to 0 with this one.
pub(crate) fn sum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |sum, byte| sum.wrapping_sub(*byte))
}

fn table(name: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
    let mut table = name.to_vec();
    table.extend(((HEADER + body.len()) as u32).to_le_bytes());
    table.extend([version, 0]);
    table.extend(MAKER);
    table.extend(TABLE);
    table.extend(1u32.to_le_bytes());
    table.extend(b"DSX ");
    table.extend(1u32.to_le_bytes());
    table.extend(body);
    table[9] = sum(&table);
    table
}

/// The table of fixed facts, for the description of devices at `devices`.
fn facts(devices: u64) -> Vec<u8> {
    let mut body = vec![0; FACTS - HEADER];
    let mut put =
        |at: usize, bytes: &[u8]| body[at - HEADER..][..bytes.len()].copy_from_slice(bytes);
    // Neither in the old form's 32 bits: this one is the newer form's.
    put(109, &NONE_OF_OLD.to_le_bytes());
    put(112, &FLAGS.to_le_bytes());
    // Version 6.3, of which the second number is here.
    put(131, &[3]);
    put(140, &devices.to_le_bytes());
    table(b"FACP", 6, &body)
}

/// The table of interrupt controllers: that of each of `processors`, and the unit for the interrupts of
/// devices ([`crate::unit`]), without which the kernel's HAL does not take the others either.
fn controllers(processors: u8) -> Vec<u8> {
    let mut body = (dsx_syscall::bare::LOCAL_APIC as u32)
        .to_le_bytes()
        .to_vec();
    // None of the controllers of old.
    body.extend(0u32.to_le_bytes());
    for number in 0..processors {
        body.extend([0, 8, number, number]);
        body.extend(1u32.to_le_bytes());
    }
    // Its number and its first line are 0.
    body.extend([1, 12, 0, 0]);
    body.extend((crate::unit::AT as u32).to_le_bytes());
    body.extend(0u32.to_le_bytes());
    table(b"APIC", 5, &body)
}

/// `parts` behind `begin` and the length of all of it, as the language of the tables has it for what holds other things.
fn holds(begin: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let parts = parts.concat();
    // The length counts itself: one byte up to 63, and else four bits and a byte.
    let len = parts.len() + 1;
    let mut all = begin.to_vec();
    match len < 64 {
        true => all.push(len as u8),
        false => all.extend([1 << 6 | ((len + 1) & 0xF) as u8, ((len + 1) >> 4) as u8]),
    }
    all.extend(parts);
    all
}

/// The description of the devices there are: the one of the input driver, with the line that it has for itself, and the one
/// that says that there is a message for a program ([`crate::link`]).
fn devices() -> Vec<u8> {
    use crate::input::{DEVICE, LINE};
    const SCOPE: &[u8] = &[0x10];
    const DEVICE_BEGINS: &[u8] = &[0x5B, 0x82];
    const BUFFER: &[u8] = &[0x11];
    const NAME: u8 = 0x08;
    const TEXT: u8 = 0x0D;
    const BYTE: u8 = 0x0A;
    const ZERO: u8 = 0;
    let named = |name: &[u8; 4], what: &[u8]| [&[NAME], &name[..], what].concat();
    // Of an interrupt: how long it is, that the device takes it, at an edge that goes up, alone, and that there is one.
    let mut has = Vec::new();
    for line in [LINE, crate::link::LINE] {
        has.extend([0x89, 6, 0, 1 | 1 << 1, 1]);
        has.extend(line.to_le_bytes());
    }
    // The end, with a sum that nobody looks at.
    has.extend([0x79, 0]);
    let has = holds(BUFFER, &[&[BYTE, has.len() as u8], &has]);
    let id = [&[TEXT], DEVICE.as_bytes(), &[0]].concat();
    let device = holds(
        DEVICE_BEGINS,
        &[
            b"DSWI",
            &named(b"_HID", &id),
            &named(b"_UID", &[ZERO]),
            &named(b"_CRS", &has),
        ],
    );
    holds(SCOPE, &[b"\\_SB_", &device])
}

/// Where the tables are, for whoever is to look for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tables {
    /// The page with all of them, by its place in memory.
    pub at: u64,
    /// The one that lists the others, by its place in memory too.
    pub list: u64,
    /// What the computer says of itself, in the same page, by the kernel's address.
    pub computer: u64,
}

/// Puts the tables for `processors` into `space`. `id` is what no other guest has, if anything is.
pub fn put(space: &mut Space<'_>, processors: u8, id: Option<[u8; 16]>) -> Result<Tables> {
    // They name each other by their places in memory.
    let at = space.take(PAGE, PAGE, Holds::Firmware)?;
    let mut bytes = Vec::new();
    let mut add = |table: Vec<u8>| {
        let place = at + bytes.len() as u64;
        bytes.extend(table);
        bytes.resize(bytes.len().next_multiple_of(16), 0);
        place
    };
    let devices = add(table(b"DSDT", 2, &devices()));
    let listed = [add(facts(devices)), add(controllers(processors))];
    let list = add(table(b"XSDT", 1, &listed.map(u64::to_le_bytes).concat()));
    let computer = at + bytes.len() as u64;
    let memory = space.memory().len();
    bytes.extend(crate::computer::told(computer, processors, memory, id));
    if bytes.len() as u64 > PAGE {
        return Err("what the computer has does not fit into one page".to_owned());
    }
    space.put(at, &bytes)?;
    space.map(KERNEL + at, at, PAGE, dsx_memory::Access::READ_WRITE)?;
    Ok(Tables {
        at,
        list,
        computer: KERNEL + computer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytes::{place, u64_at};
    use dsx_memory::Pool;

    #[test]
    fn w_fr6_the_input_is_a_device_with_interrupts_of_its_own() {
        // By the public specification, byte for byte.
        let mut expected = vec![0x10, 0x3F];
        expected.extend(b"\\_SB_");
        expected.extend([0x5B, 0x82, 0x37]);
        expected.extend(b"DSWI");
        expected.extend([&[8][..], b"_HID", &[0x0D], b"DSWI0001", &[0]].concat());
        expected.extend([&[8][..], b"_UID", &[0]].concat());
        expected.extend([&[8][..], b"_CRS", &[0x11, 0x17, 0x0A, 0x14]].concat());
        expected.extend([0x89, 6, 0, 3, 1, 16, 0, 0, 0]);
        expected.extend([0x89, 6, 0, 3, 1, 17, 0, 0, 0, 0x79, 0]);
        assert_eq!(devices(), expected);
        // One that is longer says so in two bytes.
        let long = holds(&[0x10], &[&[7; 100]]);
        assert_eq!((long[..3].to_vec(), long.len()), (vec![0x10, 0x46, 6], 103));
    }

    #[test]
    fn w_fr1_the_tables_say_what_the_computer_has_and_that_it_has_nothing_of_old() {
        let memory = Pool::create(16 << 20).unwrap();
        let mut space = Space::new(&memory).unwrap();
        let tables = put(&mut space, 2, None).unwrap();
        let read = |at: u64, len: usize| {
            let mut bytes = vec![0; len];
            memory.read(at, &mut bytes).unwrap();
            bytes
        };
        let table = |at: u64| {
            let len = place(&read(at, 8), 4).unwrap();
            let bytes = read(at, len);
            assert_eq!(sum(&bytes), 0, "{:?}", &bytes[..4]);
            bytes
        };
        let all = table(tables.list);
        assert!((tables.at..tables.at + PAGE).contains(&tables.list));
        assert_eq!((&all[..4], all.len()), (&b"XSDT"[..], HEADER + 16));
        // What it says of itself is there as well, and in the same page.
        let computer = tables.computer - KERNEL;
        assert_eq!(read(computer, 5), b"_SM3_");
        let told = u64_at(&read(computer, 24), 16).unwrap();
        assert!((computer..tables.at + PAGE).contains(&told));
        assert_eq!(read(told, 2), [0, 26]);
        let facts = table(u64_at(&all, HEADER).unwrap());
        assert_eq!((&facts[..4], facts.len()), (&b"FACP"[..], FACTS));
        assert_eq!(place(&facts, 112).unwrap() as u32, FLAGS);
        let devices = table(u64_at(&facts, 140).unwrap());
        assert_eq!(&devices[..4], b"DSDT");
        assert_eq!(devices[HEADER..], super::devices());
        let controllers = table(u64_at(&all, HEADER + 8).unwrap());
        assert_eq!(&controllers[..4], b"APIC");
        assert_eq!(controllers.len(), HEADER + 8 + 2 * 8 + 12);
        // The unit is where no memory is.
        let unit = &controllers[HEADER + 8 + 2 * 8..];
        assert_eq!(unit[..4], [1, 12, 0, 0]);
        assert_eq!(place(unit, 4).unwrap() as u64, crate::unit::AT);
        const { assert!(crate::unit::AT < dsx_syscall::bare::LOCAL_APIC) };
        const { assert!(crate::input::LINE < crate::unit::LINES) };
    }
}
