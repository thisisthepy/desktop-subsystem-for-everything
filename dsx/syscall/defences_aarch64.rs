//! What an ARM64 processor needs of the way into the kernel's code in a compartment, beside a program that
//! nobody trusts: the choices of the kernel's own `arch/arm64/kernel/proton-pack.c` for the same processor.
//!
//! `dsx/kernel/linux/tests/defences.sh` fails when the kernel's own choices are other ones than those that
//! this was written for.

/// What the way in does about the program's branches that the processor remembers, before the kernel's code
/// branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum History {
    /// Nothing: the processor keeps the two apart by itself.
    Apart,
    /// An instruction for it (`clearbhb`).
    Clears,
    /// So many branches of its own.
    Fills(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Defences {
    pub history: History,
    /// The processor keeps EL1 off the program's memory but for the instructions that mean it (PAN).
    pub keeps_off: bool,
}

/// The words of a processor that decide it, as their ID registers have them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Processor {
    pub midr: u64,
    pub pfr0: u64,
    pub isar2: u64,
    pub mmfr1: u64,
}

const ARM: u32 = 0x41;
const BROADCOM: u32 = 0x42;
const HISILICON: u32 = 0x48;
const QUALCOMM: u32 = 0x51;
const AMPERE: u32 = 0xC0;

/// The processors that remember no branches of other code, by who made them and which part they are.
const APART: [(u32, u32); 9] = [
    (ARM, 0xD04),
    (ARM, 0xD03),
    (ARM, 0xD05),
    (ARM, 0xD46),
    (ARM, 0xD80),
    (BROADCOM, 0x100),
    (QUALCOMM, 0x801),
    (QUALCOMM, 0x803),
    (QUALCOMM, 0x805),
];

/// How many branches the others remember. One that is in neither list is taken for one with the longest.
const FILLS: [(u32, u32, u16); 24] = [
    (ARM, 0xD4E, 132),
    (ARM, 0xD4F, 132),
    (ARM, 0xD4D, 38),
    (ARM, 0xD81, 38),
    (ARM, 0xD89, 38),
    (ARM, 0xD41, 32),
    (ARM, 0xD42, 32),
    (ARM, 0xD4B, 32),
    (ARM, 0xD44, 32),
    (ARM, 0xD4C, 32),
    (ARM, 0xD47, 32),
    (ARM, 0xD48, 32),
    (ARM, 0xD49, 32),
    (ARM, 0xD40, 32),
    (HISILICON, 0xD01, 32),
    (ARM, 0xD0B, 24),
    (ARM, 0xD0E, 24),
    (ARM, 0xD0D, 24),
    (ARM, 0xD0C, 24),
    (QUALCOMM, 0x804, 24),
    (HISILICON, 0xD02, 24),
    (AMPERE, 0xAC3, 11),
    (ARM, 0xD08, 8),
    (ARM, 0xD07, 8),
];
const LONGEST: u16 = 132;

impl Processor {
    fn history(&self) -> History {
        let field = |word: u64, at: u32| word >> at & 0xF;
        let part = (
            (self.midr >> 24 & 0xFF) as u32,
            (self.midr >> 4 & 0xFFF) as u32,
        );
        // CSV2_3, and ECBHB: an exception hides them.
        if field(self.pfr0, 56) >= 3 || field(self.mmfr1, 60) != 0 || APART.contains(&part) {
            return History::Apart;
        }
        if field(self.isar2, 28) != 0 {
            return History::Clears;
        }
        let known = (FILLS.iter()).find(|(maker, number, _)| (*maker, *number) == part);
        History::Fills(known.map_or(LONGEST, |known| known.2))
    }
}

impl Defences {
    /// What does for each of `processors`: a thread may be on any of them, and the way in is one.
    pub fn of(processors: &[Processor]) -> Self {
        let clears = |it: &Processor| it.isar2 >> 28 & 0xF != 0;
        let mut history = History::Apart;
        for processor in processors {
            history = match (history, processor.history()) {
                (History::Fills(one), History::Fills(other)) => History::Fills(one.max(other)),
                (History::Fills(count), _) | (_, History::Fills(count)) => History::Fills(count),
                (History::Clears, _) | (_, History::Clears) => History::Clears,
                (History::Apart, History::Apart) => History::Apart,
            };
        }
        // One without the instruction takes it for nothing.
        if history == History::Clears && !processors.iter().all(|it| clears(it) || it.is_apart()) {
            history = History::Fills(LONGEST);
        }
        const PAN: u32 = 20;
        let keeps_off =
            !processors.is_empty() && processors.iter().all(|it| it.mmfr1 >> PAN & 0xF != 0);
        Self { history, keeps_off }
    }
}

impl Processor {
    fn is_apart(&self) -> bool {
        self.history() == History::Apart
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(maker: u32, number: u32) -> Processor {
        Processor {
            midr: u64::from(maker) << 24 | 0xF << 16 | u64::from(number) << 4 | 1,
            pfr0: 1 << 56,
            mmfr1: 1 << 20,
            isar2: 0,
        }
    }

    /// Each kind of processor has what its own Linux picks for it, and a computer of several kinds what does
    /// for all of them.
    #[test]
    fn x_nfr5_each_arm64_processor_has_what_its_own_linux_picks() {
        let clears = Processor {
            isar2: 1 << 28,
            ..part(ARM, 0xD84)
        };
        let apart = Processor {
            pfr0: 3 << 56,
            ..part(ARM, 0xD8E)
        };
        let hides = Processor {
            mmfr1: 1 << 60 | 1 << 20,
            ..part(ARM, 0xD4E)
        };
        for (what, processors, history) in [
            (
                "Cortex-X1 and A78 and A55",
                vec![part(ARM, 0xD44), part(ARM, 0xD41), part(ARM, 0xD05)],
                History::Fills(32),
            ),
            (
                "Cortex-X3 and A715 and A510",
                vec![part(ARM, 0xD46), part(ARM, 0xD4D), part(ARM, 0xD4E)],
                History::Fills(132),
            ),
            ("Neoverse N1", vec![part(ARM, 0xD0C)], History::Fills(24)),
            ("Cortex-A55 alone", vec![part(ARM, 0xD05)], History::Apart),
            ("one with the instruction", vec![clears], History::Clears),
            ("one that needs nothing", vec![apart], History::Apart),
            (
                "one whose exceptions hide them",
                vec![hides],
                History::Apart,
            ),
            ("both of these", vec![clears, apart], History::Clears),
            (
                "one with the instruction and one without",
                vec![clears, part(ARM, 0xD0B)],
                History::Fills(24),
            ),
            (
                "one that nobody knows",
                vec![part(QUALCOMM, 0xFFF)],
                History::Fills(LONGEST),
            ),
        ] {
            let found = Defences::of(&processors);
            assert_eq!(
                found,
                Defences {
                    history,
                    keeps_off: true
                },
                "{what}"
            );
        }
        // The state is there for all of them or for none.
        let without = Processor {
            mmfr1: 0,
            ..part(ARM, 0xD08)
        };
        assert!(!Defences::of(&[without, part(ARM, 0xD0B)]).keeps_off);
        assert!(!Defences::of(&[]).keeps_off);
    }
}
