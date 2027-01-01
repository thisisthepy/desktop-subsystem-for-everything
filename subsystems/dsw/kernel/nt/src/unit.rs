//! The unit for the interrupts of devices (I/O APIC), by its public description: a table that says for each line which
//! interrupt of which processor it is. The guest's system fills the table, and whoever has a line for a device here raises it.
//!
//! It is a page of registers that is behind the memory. Two of them are a window: the number of a register goes into the
//! first, and that register is read and written by the second. So it is no memory, where the second would give back what was
//! written last, whichever register that was.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Where the page is, which is where every computer has its first unit.
pub const AT: u64 = 0xFEC0_0000;
/// How many lines it has.
pub const LINES: u32 = 24;

/// The two registers of the window, by their places in the page.
const INDEX: u64 = 0;
const WINDOW: u64 = 0x10;

// The registers behind the window.
const ID: u8 = 0;
const VERSION: u8 = 1;
const ARBITRATION: u8 = 2;
/// The first of the table, which has two for each line.
const TABLE: u8 = 0x10;

/// What it says of its version, and the number of its last line.
const IS: u32 = 0x20 | (LINES - 1) << 16;
/// The bits of its number.
const NUMBER: u32 = 0xF << 24;

/// The bit of a line that keeps it still.
const MASKED: u64 = 1 << 16;
/// Those that the unit itself says: whether an interrupt is on its way, and whether one is not done with.
const ITS_OWN: u64 = 1 << 12 | 1 << 14;

/// How many of the first touches are kept for whoever looks for what the system did here.
const KEPT: usize = 96;

/// What interrupts the guest's processor with the number that it is given.
pub type Raises = Box<dyn Fn(u8) -> std::io::Result<()> + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Line {
    is: u64,
    /// It was raised while it was to be still.
    waits: bool,
}

/// A touch of a register: which one, by the window or else by its place, and what was written or came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Touch {
    register: Result<u8, u64>,
    value: u32,
    is_write: bool,
}

struct Held {
    index: u8,
    number: u32,
    lines: [Line; LINES as usize],
    raises: Option<Raises>,
    touches: Vec<Touch>,
    count: u64,
}

/// The unit, for the thread that runs the guest and those that have something for it.
pub struct Unit(Mutex<Held>);

impl Default for Unit {
    fn default() -> Self {
        let still = Line {
            is: MASKED,
            waits: false,
        };
        Self(Mutex::new(Held {
            index: 0,
            number: 0,
            lines: [still; LINES as usize],
            raises: None,
            touches: Vec::new(),
            count: 0,
        }))
    }
}

impl Held {
    /// The line of a register of the table, and how far its half of the entry is up.
    fn line(&mut self, index: u8) -> Option<(&mut Line, u32)> {
        let place = index.checked_sub(TABLE)?;
        let line = self.lines.get_mut(usize::from(place / 2))?;
        Some((line, u32::from(place % 2) * 32))
    }

    fn read(&mut self, index: u8) -> u32 {
        match index {
            ID | ARBITRATION => self.number,
            VERSION => IS,
            // There is no other one, which reads zeros.
            _ => (self.line(index)).map_or(0, |(line, up)| (line.is >> up) as u32),
        }
    }

    fn write(&mut self, index: u8, value: u32) -> std::io::Result<()> {
        if index == ID {
            self.number = value & NUMBER;
        }
        let Some((line, up)) = self.line(index) else {
            return Ok(());
        };
        let half = u64::from(u32::MAX) << up;
        line.is = (line.is & !half | u64::from(value) << up) & !ITS_OWN;
        match std::mem::take(&mut line.waits) {
            true => self.raise(usize::from((index - TABLE) / 2)),
            false => Ok(()),
        }
    }

    fn raise(&mut self, line: usize) -> std::io::Result<()> {
        let Some(line) = self.lines.get_mut(line) else {
            return Ok(());
        };
        // One that is to be still tells of it once it may.
        line.waits = line.is & MASKED != 0;
        if line.waits {
            return Ok(());
        }
        // There is one processor, so whichever the entry names is that one.
        let vector = line.is as u8;
        self.raises.as_ref().map_or(Ok(()), |raises| raises(vector))
    }
}

impl Unit {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The guest begins, and `raises` interrupts its processor.
    pub fn begins(&self, raises: Raises) {
        self.held().raises = Some(raises);
    }

    /// The device at `line` has something: an edge, which comes to the processor once.
    pub fn raise(&self, line: u32) -> std::io::Result<()> {
        self.held().raise(line as usize)
    }

    /// Answers for the register at `place` of the page, and with `value` for a write to it.
    pub fn register(&self, place: u64, value: Option<u32>) -> u32 {
        let mut held = self.held();
        let index = held.index;
        let answer = match (place, value) {
            (INDEX, None) => index.into(),
            (INDEX, Some(value)) => {
                held.index = value as u8;
                return 0;
            }
            (WINDOW, None) => held.read(index),
            (WINDOW, Some(value)) => {
                // The device is told of a mistake when it raises its line, and this one is the system's.
                let _ = held.write(index, value);
                0
            }
            // The end of one that came at a level. None of them does.
            _ => 0,
        };
        held.count += 1;
        if held.touches.len() < KEPT {
            held.touches.push(Touch {
                register: if place == WINDOW {
                    Ok(index)
                } else {
                    Err(place)
                },
                value: value.unwrap_or(answer),
                is_write: value.is_some(),
            });
        }
        answer
    }

    /// How it stands, in words for whoever looks into a start: the lines that may come, and how the system got there.
    pub fn tells(&self) -> Vec<String> {
        let held = self.held();
        let mut told = vec![format!("its registers were used {} times", held.count)];
        for (number, line) in held.lines.iter().enumerate() {
            if line.is != MASKED || line.waits {
                let state = if line.is & MASKED != 0 { ", still" } else { "" };
                let waits = if line.waits { ", and one waits" } else { "" };
                told.push(format!("line {number}: {:#x}{state}{waits}", line.is));
            }
        }
        for touch in &held.touches {
            let did = if touch.is_write { "wrote" } else { "read" };
            let which = match touch.register {
                Ok(index) => format!("register {index:#x}"),
                Err(place) => format!("the place {place:#x}"),
            };
            told.push(format!("  {did} {which}: {:#x}", touch.value));
        }
        told
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn read(unit: &Unit, index: u32) -> u32 {
        unit.register(INDEX, Some(index));
        unit.register(WINDOW, None)
    }

    fn write(unit: &Unit, index: u32, value: u32) {
        unit.register(INDEX, Some(index));
        unit.register(WINDOW, Some(value));
    }

    #[test]
    fn w_fr1_each_register_of_the_unit_keeps_its_own_value() {
        let unit = Unit::default();
        assert_eq!(read(&unit, 1), 0x0017_0020);
        // What was written elsewhere does not change what it says of itself, and that is not written.
        write(&unit, 0x10 + 2 * 16, 0x0001_0091);
        write(&unit, 0x11 + 2 * 16, 0x0100_0000);
        write(&unit, 1, 0);
        write(&unit, 0, 0xFFFF_FFFF);
        assert_eq!(read(&unit, 1), 0x0017_0020);
        assert_eq!(read(&unit, 0), 0x0F00_0000);
        assert_eq!(read(&unit, 0x10 + 2 * 16), 0x0001_0091);
        assert_eq!(read(&unit, 0x11 + 2 * 16), 0x0100_0000);
        assert_eq!((read(&unit, 0x10), read(&unit, 0x11)), (0x0001_0000, 0));
        // Behind the last line there is nothing.
        write(&unit, 0x40, 7);
        assert_eq!((read(&unit, 0x40), read(&unit, 0xFF)), (0, 0));
        assert_eq!(unit.register(INDEX, None), 0xFF);
        // What it says itself is not taken from anybody.
        write(&unit, 0x12, 0xFFFF_FFFF);
        assert_eq!(read(&unit, 0x12), !(1 << 12 | 1 << 14));
    }

    #[test]
    fn w_fr6_a_line_comes_as_the_interrupt_that_the_system_chose_for_it() {
        let unit = Unit::default();
        let raised = Arc::new(Mutex::new(Vec::new()));
        let raises = Arc::clone(&raised);
        unit.begins(Box::new(move |vector| {
            raises.lock().unwrap().push(vector);
            Ok(())
        }));
        // Nobody lets it come yet. It comes once when somebody does.
        unit.raise(16).unwrap();
        unit.raise(16).unwrap();
        write(&unit, 0x11 + 2 * 16, 0);
        assert!(raised.lock().unwrap().is_empty());
        write(&unit, 0x10 + 2 * 16, 0x91);
        assert_eq!(*raised.lock().unwrap(), [0x91]);
        for line in [16, 17, LINES] {
            unit.raise(line).unwrap();
        }
        assert_eq!(*raised.lock().unwrap(), [0x91, 0x91]);
        assert!(unit.tells().iter().any(|told| told == "line 16: 0x91"));
    }
}
