//! Which of the ways of branching an x86-64 processor needs of ring 0's code in a compartment, beside a
//! program that nobody trusts: the choices of the kernel's own `arch/x86/kernel/cpu/bugs.c` for the same
//! processor. What every processor gets, whatever it is, is not here: other page tables and an emptied
//! buffer on the way to the program ([`crate::door`]).
//!
//! The kernel's image has its branches go by a few functions, and has those once for each of [`Branches`]
//! (`dsx/kernel/linux/arch/hosted/lib/branches_x86_64.S`). Whoever places the image picks one for all of
//! the guest's compartments. The way into the kernel is made for each compartment ([`Way`]).
//!
//! `dsx/kernel/linux/tests/defences.sh` fails when the kernel's own choices are other ones than those that
//! this was written for.

/// What of a processor decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Processor {
    pub maker: Maker,
    pub family: u32,
    pub model: u32,
    pub stepping: u32,
    /// Its control that keeps ring 3 from choosing where ring 0 branches to stays on for ring 3 too
    /// (`IBRS_ALL`), and the compartment has it.
    pub keeps_apart: bool,
    /// The compartment has that control, for whoever sets it on each way in (IBRS).
    pub can_keep_apart: bool,
    /// Its history of branches is a long one: those are the processors that have a control for it too
    /// (`BHI_CTRL`), which a compartment has not.
    pub long_history: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maker {
    Intel,
    /// AMD and Hygon.
    Amd,
    Other,
}

/// Which of its sets of functions the kernel's image is to use. The numbers are the image's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Branches {
    /// The processor's own instructions, each in the upper half of a cache line: in the lower half, an indirect
    /// branch of some of Intel's processors may go to the target of another (ITS).
    Plain = 0,
    /// No indirect branch is foreseen.
    Unforeseen = 1,
    /// Nor is a return, but for one that the way in made safe, on Zen 1 and 2.
    SafeReturn17 = 2,
    /// The same, on Zen 3 and 4.
    SafeReturn19 = 3,
}

impl Branches {
    /// The kind that `said` names by its number, for a test of the others' functions on this processor. Only for
    /// one that needs none of its own of returns, and only one with more of them: nothing is left out so.
    pub fn or_asked(self, said: Option<&str>) -> Self {
        let asked = match said {
            Some("1") => Self::Unforeseen,
            Some("2") => Self::SafeReturn17,
            Some("3") => Self::SafeReturn19,
            _ => return self,
        };
        match self {
            Self::Plain | Self::Unforeseen if asked as u32 > self as u32 => asked,
            _ => self,
        }
    }
}

/// What the way into the kernel does before any code that branches indirectly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// Nothing.
    Plain,
    /// Fills the history of branches, in so many rounds of so many.
    FillsHistory { rounds: u32, of: u32 },
    /// Turns the control on, and off again on the way back.
    KeepsApart,
    /// It goes to the kernel by no instruction that the processor foresees, a return either.
    Unforeseen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Defences {
    pub branches: Branches,
    pub way: Way,
}

impl Defences {
    pub fn of(it: &Processor) -> Self {
        let of = |branches, way| Self { branches, way };
        match (it.maker, it.family) {
            (Maker::Amd, 0x17 | 0x18) => of(Branches::SafeReturn17, Way::Unforeseen),
            (Maker::Amd, 0x19) => of(Branches::SafeReturn19, Way::Unforeseen),
            (Maker::Amd | Maker::Other, _) => of(Branches::Unforeseen, Way::Plain),
            (Maker::Intel, _) if it.keeps_apart => {
                let (rounds, each) = if it.long_history { (12, 7) } else { (5, 5) };
                of(Branches::Plain, Way::FillsHistory { rounds, of: each })
            }
            (Maker::Intel, _) if it.can_keep_apart && foresees_returns(it) => {
                of(Branches::Plain, Way::KeepsApart)
            }
            (Maker::Intel, _) => of(Branches::Unforeseen, Way::Plain),
        }
    }

    /// Those of the processor that this runs on. `of_a_compartment` says what a compartment has of
    /// [`Processor::keeps_apart`] and [`Processor::can_keep_apart`].
    #[cfg(target_arch = "x86_64")]
    pub fn here(of_a_compartment: [bool; 2]) -> Self {
        Self::of(&Processor::here(of_a_compartment))
    }
}

/// Intel's processors that foresee a return as any indirect branch once they have no call to it left (Skylake and
/// what was made of it), for which a way that is not foreseen is made of returns in vain.
fn foresees_returns(it: &Processor) -> bool {
    it.family == 6
        && matches!(
            it.model,
            0x4E | 0x5E | 0x55 | 0x8E | 0x9E | 0xA5 | 0xA6 | 0x66
        )
}

#[cfg(target_arch = "x86_64")]
impl Processor {
    fn here([keeps_apart, can_keep_apart]: [bool; 2]) -> Self {
        use core::arch::x86_64::__cpuid_count;
        let first = __cpuid_count(0, 0);
        let maker = [first.ebx, first.edx, first.ecx].map(u32::to_le_bytes);
        let maker = match maker.as_flattened() {
            b"GenuineIntel" => Maker::Intel,
            b"AuthenticAMD" | b"HygonGenuine" => Maker::Amd,
            _ => Maker::Other,
        };
        const BHI_CTRL: u32 = 1 << 4;
        let long_history = first.eax >= 7
            && __cpuid_count(7, 0).eax >= 2
            && __cpuid_count(7, 2).edx & BHI_CTRL != 0;
        let (family, model, stepping) = named(__cpuid_count(1, 0).eax);
        Self {
            maker,
            family,
            model,
            stepping,
            keeps_apart,
            can_keep_apart,
            long_history,
        }
    }
}

/// The family, the model and the stepping in what `cpuid` says of the processor in its leaf 1.
#[cfg(any(test, target_arch = "x86_64"))]
fn named(said: u32) -> (u32, u32, u32) {
    let (family, model) = (said >> 8 & 0xF, said >> 4 & 0xF);
    let more = said >> 16 & 0xF;
    match family {
        0xF => (0xF + (said >> 20 & 0xFF), more << 4 | model, said & 0xF),
        6 => (6, more << 4 | model, said & 0xF),
        _ => (family, model, said & 0xF),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intel(model: u32, stepping: u32, keeps_apart: bool, long_history: bool) -> Processor {
        Processor {
            maker: Maker::Intel,
            family: 6,
            model,
            stepping,
            keeps_apart,
            can_keep_apart: true,
            long_history,
        }
    }

    fn amd(family: u32) -> Processor {
        Processor {
            maker: Maker::Amd,
            family,
            ..intel(0, 0, false, false)
        }
    }

    /// Each kind of processor has what its own Linux picks for it.
    #[test]
    fn x_nfr5_each_processor_has_the_ways_of_branching_that_its_own_linux_picks() {
        const SHORT: Way = Way::FillsHistory { rounds: 5, of: 5 };
        const LONG: Way = Way::FillsHistory { rounds: 12, of: 7 };
        for (what, processor, branches, way) in [
            (
                "Meteor Lake",
                intel(0xAA, 4, true, true),
                Branches::Plain,
                LONG,
            ),
            (
                "Alder Lake",
                intel(0x97, 2, true, true),
                Branches::Plain,
                LONG,
            ),
            (
                "Ice Lake",
                intel(0x7E, 5, true, false),
                Branches::Plain,
                SHORT,
            ),
            (
                "Tiger Lake",
                intel(0x8C, 1, true, false),
                Branches::Plain,
                SHORT,
            ),
            (
                "Coffee Lake, the last",
                intel(0x9E, 0xD, true, false),
                Branches::Plain,
                SHORT,
            ),
            (
                "Coffee Lake, the first",
                intel(0x9E, 0xA, false, false),
                Branches::Plain,
                Way::KeepsApart,
            ),
            (
                "Skylake",
                intel(0x5E, 3, false, false),
                Branches::Plain,
                Way::KeepsApart,
            ),
            (
                "Broadwell",
                intel(0x3D, 4, false, false),
                Branches::Unforeseen,
                Way::Plain,
            ),
            ("Zen 2", amd(0x17), Branches::SafeReturn17, Way::Unforeseen),
            ("Hygon", amd(0x18), Branches::SafeReturn17, Way::Unforeseen),
            ("Zen 3", amd(0x19), Branches::SafeReturn19, Way::Unforeseen),
            ("Zen 5", amd(0x1A), Branches::Unforeseen, Way::Plain),
        ] {
            assert_eq!(
                Defences::of(&processor),
                Defences { branches, way },
                "{what}"
            );
        }
        // Without the control, a processor of the first kind is not left with nothing.
        let without = Processor {
            can_keep_apart: false,
            ..intel(0x5E, 3, false, false)
        };
        assert_eq!(Defences::of(&without).branches, Branches::Unforeseen);
    }

    /// A test may have the kernel branch as on another processor, and never with less than this one needs.
    #[test]
    fn x_nfr5_a_kind_of_branches_that_is_asked_for_takes_nothing_away() {
        use Branches::*;
        for (own, said, used) in [
            (Plain, None, Plain),
            (Plain, Some("1"), Unforeseen),
            (Plain, Some("2"), SafeReturn17),
            (Unforeseen, Some("3"), SafeReturn19),
            (Unforeseen, Some("0"), Unforeseen),
            (Unforeseen, Some("1"), Unforeseen),
            (SafeReturn17, Some("3"), SafeReturn17),
            (SafeReturn19, Some("1"), SafeReturn19),
            (Plain, Some("4"), Plain),
        ] {
            assert_eq!(own.or_asked(said), used, "{own:?}, {said:?}");
        }
    }

    #[test]
    fn x_nfr5_the_processor_is_named_as_its_maker_does() {
        // Meteor Lake, Zen 3, and an old one with no more than four bits of each.
        assert_eq!(named(0x000A_06A4), (6, 0xAA, 4));
        assert_eq!(named(0x00A2_0F12), (0x19, 0x21, 2));
        assert_eq!(named(0x0000_0543), (5, 4, 3));
    }
}
