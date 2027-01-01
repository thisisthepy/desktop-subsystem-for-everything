//! A thread's extended state: the floating point and vector registers, and whatever else the
//! processor keeps in its XSAVE area.
//!
//! The area has two forms. The standard form puts each part at a fixed place that the
//! processor's CPUID names, and it is the form a guest's kernel shows its processes (in a
//! signal's frame, and to a debugger). The compacted form packs the parts a processor was told
//! to keep one after the other, and it is the only form that can hold the parts user code
//! cannot name (the shadow stack's, for one). A hypervisor hands a thread's area over in the
//! compacted form; the kernel gets and gives the standard one, with the parts of user code only.

/// The first 512 bytes: the x87 and SSE state, as `fxsave` lays it out.
pub const LEGACY: usize = 512;
/// The area's header follows the legacy part. Its first word says which parts hold values
/// (the others are as a processor starts with them), the second how the area is laid out.
pub const HEADER: usize = 64;
const FIXED: usize = LEGACY + HEADER;
/// Where MXCSR is in the legacy part. The processor's word for the bits it knows follows it.
const MXCSR: usize = 24;
/// The x87 and XMM registers in the legacy part, up to the bytes no processor reads.
const REGISTERS: core::ops::Range<usize> = 32..416;
/// Where the XMM registers begin among them.
const XMM: usize = 160;
/// The x87 control word a processor starts with, which is the area's first two bytes.
const X87_CONTROL: u16 = 0x37F;
/// MXCSR as a processor starts with it.
const SSE_CONTROL: u32 = 0x1F80;
/// Bit 63 of the header's second word marks the compacted form.
const COMPACTED: u64 = 1 << 63;

/// The x87 state.
pub const X87: u64 = 1;
/// The SSE state: the XMM registers and MXCSR.
pub const SSE: u64 = 1 << 1;
/// The AVX state: the upper halves of the YMM registers.
const AVX: u64 = 1 << 2;
/// The parts of the area user code may be given: x87, SSE, AVX, the three of AVX-512 and the
/// protection keys register. The tile registers of AMX are left out: a kernel gives them to a
/// process only when it asks.
pub const USER: u64 = 0x2E7;

/// One part of the area beyond the legacy part and the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    /// Its bit in the header's words and in XCR0.
    pub bit: u32,
    /// Its length in bytes.
    pub size: usize,
    /// Where it starts in the standard form. A part user code cannot name has no such place.
    pub offset: usize,
    /// Whether it starts at a multiple of 64 bytes in the compacted form.
    pub aligned: bool,
}

/// Where a processor puts the parts of its XSAVE area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    // By bit, ascending.
    parts: Vec<Part>,
}

impl Layout {
    /// A layout with these parts beyond the legacy part and the header.
    pub fn new(mut parts: Vec<Part>) -> Self {
        parts.sort_by_key(|part| part.bit);
        Layout { parts }
    }

    /// The layout of the processor this runs on.
    #[cfg(target_arch = "x86_64")]
    pub fn of_this_processor() -> Self {
        let mut parts = Vec::new();
        if core::arch::x86_64::__cpuid(0).eax >= 0xD {
            for bit in 2..63 {
                let leaf = core::arch::x86_64::__cpuid_count(0xD, bit);
                if leaf.eax != 0 {
                    parts.push(Part {
                        bit,
                        size: leaf.eax as usize,
                        offset: leaf.ebx as usize,
                        aligned: leaf.ecx & 2 != 0,
                    });
                }
            }
        }
        Layout { parts }
    }

    /// The layout of the processor this runs on: none, where it is not an x86-64 processor.
    #[cfg(not(target_arch = "x86_64"))]
    pub fn of_this_processor() -> Self {
        Layout { parts: Vec::new() }
    }

    /// The parts among `held`, each with its place in a compacted area that holds `held`.
    fn compacted(&self, held: u64) -> impl Iterator<Item = (Part, usize)> + '_ {
        let mut next = FIXED;
        self.parts
            .iter()
            .filter(move |part| held & (1 << part.bit) != 0)
            .map(move |&part| {
                if part.aligned {
                    next = next.next_multiple_of(64);
                }
                let at = next;
                next += part.size;
                (part, at)
            })
    }

    /// How long the standard form is with the parts `features` names.
    pub fn standard_len(&self, features: u64) -> usize {
        self.parts
            .iter()
            .filter(|part| features & (1 << part.bit) != 0)
            .map(|part| part.offset + part.size)
            .max()
            .unwrap_or(FIXED)
            .max(FIXED)
    }

    /// The standard form of a compacted area, with the parts `features` names and no others.
    /// A part that holds no values has those a processor starts with written out, as a processor
    /// writes the standard form itself: a signal's handler reads its frame without the header. In
    /// a compacted area those bytes are whatever was there.
    /// `None` when `compacted` is not a compacted area or is shorter than its header says.
    pub fn to_standard(&self, compacted: &[u8], features: u64) -> Option<Vec<u8>> {
        let (valued, held) = header(compacted)?;
        if held & COMPACTED == 0 {
            return None;
        }
        let mut standard = vec![0; self.standard_len(features)];
        standard[..LEGACY].copy_from_slice(&compacted[..LEGACY]);
        let valued = valued & features;
        // The parts after the first two start as zeros, which is what is there.
        if valued & X87 == 0 {
            standard[..MXCSR].fill(0);
            standard[..2].copy_from_slice(&X87_CONTROL.to_le_bytes());
            standard[REGISTERS.start..XMM].fill(0);
        }
        if valued & SSE == 0 {
            standard[MXCSR..MXCSR + 4].copy_from_slice(&SSE_CONTROL.to_le_bytes());
            standard[XMM..REGISTERS.end].fill(0);
        }
        standard[LEGACY..LEGACY + 8].copy_from_slice(&valued.to_le_bytes());
        for (part, at) in self.compacted(held) {
            if valued & (1 << part.bit) != 0 {
                standard[part.offset..part.offset + part.size]
                    .copy_from_slice(compacted.get(at..at + part.size)?);
            }
        }
        Some(standard)
    }

    /// Whether a processor loads the standard area `standard` for a thread that has the parts
    /// `features` names. `mxcsr_mask` has the bits of MXCSR the processor knows.
    ///
    /// `xrstor` refuses an area that says a part holds values that is not among `features`, that
    /// has anything in the 16 bytes of the header behind that word, or that sets a bit of MXCSR
    /// the processor does not know, which it reads whether or not the parts it belongs to hold
    /// values. An area too short for the parts it says hold values is refused here as well.
    pub fn takes(&self, standard: &[u8], features: u64, mxcsr_mask: u32) -> bool {
        if standard.len() < FIXED {
            return false;
        }
        let valued = header(standard).map_or(u64::MAX, |(valued, _)| valued);
        let form = &standard[LEGACY + 8..LEGACY + 24];
        valued & !features == 0
            && standard.len() >= self.standard_len(valued)
            && form.iter().all(|&byte| byte == 0)
            && mxcsr(standard) & !mxcsr_mask == 0
    }

    /// Puts the standard area `standard` in the place of the one in `frame`, which a host's kernel
    /// wrote for a thread with the parts `features` names and gives the processor as it is. The
    /// host's own words stay: the processor's for MXCSR's bits, and the notes about the frame.
    ///
    /// `false`, with `frame` as it was, when the thread cannot take the area ([`Layout::takes`])
    /// or `frame` is shorter.
    pub fn into_frame(&self, standard: &[u8], features: u64, frame: &mut [u8]) -> bool {
        if standard.len() < FIXED || frame.len() < standard.len() {
            return false;
        }
        let known = u32::from_le_bytes(frame[MXCSR + 4..MXCSR + 8].try_into().expect("four bytes"));
        // A processor from before the word has the bits every one has.
        let known = if known == 0 { 0xFFBF } else { known };
        if !self.takes(standard, features, known) {
            return false;
        }
        frame[..MXCSR + 4].copy_from_slice(&standard[..MXCSR + 4]);
        frame[REGISTERS].copy_from_slice(&standard[REGISTERS]);
        frame[LEGACY..LEGACY + 8].copy_from_slice(&standard[LEGACY..LEGACY + 8]);
        frame[FIXED..standard.len()].copy_from_slice(&standard[FIXED..]);
        // The processor loads MXCSR from here also where no part it belongs to holds values.
        if header(standard).is_some_and(|(valued, _)| valued & (SSE | AVX) == 0) {
            frame[MXCSR..MXCSR + 4].copy_from_slice(&SSE_CONTROL.to_le_bytes());
        }
        true
    }

    /// Puts the parts `features` names from a standard area into a compacted one, which keeps
    /// its other parts. `mxcsr_mask` has the bits of MXCSR the processor knows.
    ///
    /// `false`, with `compacted` as it was, when the standard area is not one the thread can
    /// take ([`Layout::takes`]).
    pub fn into_compacted(
        &self,
        standard: &[u8],
        features: u64,
        mxcsr_mask: u32,
        compacted: &mut [u8],
    ) -> bool {
        let (Some((mut valued, _)), Some((kept, held))) = (header(standard), header(compacted))
        else {
            return false;
        };
        if held & COMPACTED == 0 || !self.takes(standard, features, mxcsr_mask) {
            return false;
        }
        let places: Vec<(Part, usize)> = self.compacted(held).collect();
        if places
            .iter()
            .any(|(part, at)| at + part.size > compacted.len())
        {
            return false;
        }
        // The standard form's MXCSR counts when either the SSE or the AVX part holds values;
        // the compacted form's only with the SSE part.
        let vectors = valued & (SSE | AVX) != 0;
        // Only what a processor reads from the legacy part is taken: the x87 state, MXCSR
        // when it counts, and the XMM registers. The rest stays as the hypervisor gave it:
        // the processor's own word for MXCSR's bits, and the bytes at the end that are left
        // to software, where a kernel keeps notes about a signal's frame. A hypervisor may
        // refuse an area whose bytes there are not its own.
        compacted[..MXCSR].copy_from_slice(&standard[..MXCSR]);
        if vectors {
            compacted[MXCSR..MXCSR + 4].copy_from_slice(&standard[MXCSR..MXCSR + 4]);
        }
        compacted[REGISTERS].copy_from_slice(&standard[REGISTERS]);
        if vectors && valued & SSE == 0 {
            // The XMM registers are as a processor starts with them: zero.
            compacted[XMM..REGISTERS.end].fill(0);
            valued |= SSE;
        }
        for (part, at) in places {
            if valued & (1 << part.bit) != 0 {
                compacted[at..at + part.size]
                    .copy_from_slice(&standard[part.offset..part.offset + part.size]);
            }
        }
        let valued = (kept & !features) | valued;
        compacted[LEGACY..LEGACY + 8].copy_from_slice(&valued.to_le_bytes());
        true
    }
}

/// What an area's header and MXCSR say, for a message about an area that was refused.
pub fn described(area: &[u8]) -> String {
    match (header(area), area.get(MXCSR..MXCSR + 8)) {
        (Some((valued, held)), Some(mxcsr)) => format!(
            "{} bytes, parts with values {valued:#x}, layout {held:#x}, MXCSR and its mask {mxcsr:02x?}",
            area.len()
        ),
        _ => format!("{} bytes, too short for a header", area.len()),
    }
}

/// MXCSR in an area that has its legacy part.
fn mxcsr(area: &[u8]) -> u32 {
    u32::from_le_bytes(area[MXCSR..MXCSR + 4].try_into().expect("four bytes"))
}

/// The two words of an area's header: which parts hold values, and how the area is laid out.
pub fn header(area: &[u8]) -> Option<(u64, u64)> {
    let word = |at: usize| {
        Some(u64::from_le_bytes(
            area.get(at..at + 8)?.try_into().expect("eight bytes"),
        ))
    };
    Some((word(LEGACY)?, word(LEGACY + 8)?))
}

/// Makes every part of a compacted area what a processor starts with. The area keeps its
/// length and its layout, and the bytes no processor reads: a hypervisor is given back an
/// area as long as the one it gave. `false`, with the area as it was, when it has no header.
pub fn clear(area: &mut [u8]) -> bool {
    if area.len() < FIXED {
        return false;
    }
    area[..MXCSR + 4].fill(0);
    area[REGISTERS].fill(0);
    area[LEGACY..LEGACY + 8].fill(0);
    area[FIXED..].fill(0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AVX as every processor has it, a part user code cannot name, and an aligned part.
    fn layout() -> Layout {
        Layout::new(vec![
            Part {
                bit: 9,
                size: 8,
                offset: 2688,
                aligned: true,
            },
            Part {
                bit: 2,
                size: 256,
                offset: 576,
                aligned: false,
            },
            Part {
                bit: 11,
                size: 16,
                offset: 0,
                aligned: false,
            },
        ])
    }

    const HELD: u64 = 0xA07;
    const FEATURES: u64 = 0x207;

    fn compacted_area() -> Vec<u8> {
        // 576, then AVX (256), the keys register at the next multiple of 64 (832, 8), then
        // the part of bit 11 (840, 16).
        let mut area = vec![0u8; 856];
        area[LEGACY..LEGACY + 8].copy_from_slice(&0xA07u64.to_le_bytes());
        area[LEGACY + 8..LEGACY + 16].copy_from_slice(&(HELD | COMPACTED).to_le_bytes());
        area[24..28].copy_from_slice(&0x1F80u32.to_le_bytes());
        area[160] = 1;
        area[576] = 2;
        area[832] = 3;
        area[840] = 4;
        area
    }

    #[test]
    fn fr48_bytes_no_processor_reads_stay_as_the_hypervisor_gave_them() {
        let layout = layout();
        let mut area = vec![0u8; 4096];
        area[LEGACY + 8..LEGACY + 16]
            .copy_from_slice(&(FEATURES | 1 << 11 | COMPACTED).to_le_bytes());
        // The hypervisor's own word for MXCSR's bits, and its bytes at the end.
        area[28..32].copy_from_slice(&0xFFBFu32.to_le_bytes());
        area[416..512].fill(0x11);
        let mut standard = vec![0u8; layout.standard_len(FEATURES)];
        standard[LEGACY..LEGACY + 8].copy_from_slice(&(X87 | SSE).to_le_bytes());
        standard[..8].copy_from_slice(&7u64.to_le_bytes());
        standard[24..28].copy_from_slice(&0x1F80u32.to_le_bytes());
        standard[28..32].fill(0x22);
        standard[160..168].copy_from_slice(&9u64.to_le_bytes());
        // A kernel's notes about the frame.
        standard[416..512].fill(0x33);
        assert!(layout.into_compacted(&standard, FEATURES, 0xFFFF, &mut area));
        assert_eq!(area[..8], 7u64.to_le_bytes());
        assert_eq!(area[24..28], 0x1F80u32.to_le_bytes());
        assert_eq!(area[160..168], 9u64.to_le_bytes());
        assert_eq!(area[28..32], 0xFFBFu32.to_le_bytes());
        assert!(area[416..512].iter().all(|&byte| byte == 0x11));
    }

    #[test]
    fn fr48_the_standard_form_has_each_user_part_at_its_own_place() {
        let standard = layout().to_standard(&compacted_area(), FEATURES).unwrap();
        assert_eq!(standard.len(), 2696);
        assert_eq!(header(&standard), Some((0x207, 0)));
        assert_eq!((standard[160], standard[576], standard[2688]), (1, 2, 3));
        // Without the keys register the area ends behind AVX.
        assert_eq!(
            layout().to_standard(&compacted_area(), 7).unwrap().len(),
            832
        );
    }

    /// The bytes of a part that holds no values say nothing: neither the zeros of a hypervisor nor
    /// what another program left there is shown as the thread's.
    #[test]
    fn fr48_a_part_without_values_is_shown_as_a_processor_starts_with_it() {
        for left in [0, 0xEE] {
            for (valued, x87, sse) in [(0u64, false, false), (2, false, true), (5, true, false)] {
                let mut area = compacted_area();
                area[..28].fill(left);
                area[32..416].fill(left);
                area[576..832].fill(left);
                area[LEGACY..LEGACY + 8].copy_from_slice(&valued.to_le_bytes());
                let standard = layout().to_standard(&area, FEATURES).unwrap();
                assert_eq!(header(&standard), Some((valued, 0)));
                if x87 {
                    assert_eq!(
                        (&standard[..24], &standard[32..160]),
                        (&area[..24], &area[32..160])
                    );
                } else {
                    assert_eq!(standard[..2], 0x37Fu16.to_le_bytes());
                    assert!(standard[2..24].iter().all(|&byte| byte == 0));
                    assert!(standard[32..160].iter().all(|&byte| byte == 0));
                }
                if sse {
                    assert_eq!(standard[24..28], area[24..28]);
                    assert_eq!(standard[160..416], area[160..416]);
                } else {
                    assert_eq!(standard[24..28], 0x1F80u32.to_le_bytes());
                    assert!(standard[160..416].iter().all(|&byte| byte == 0));
                }
                let avx = if valued & 4 != 0 { left } else { 0 };
                assert!(standard[576..832].iter().all(|&byte| byte == avx));
            }
        }
    }

    #[test]
    fn fr48_a_standard_area_goes_back_without_touching_the_parts_user_code_cannot_name() {
        let layout = layout();
        let mut standard = layout.to_standard(&compacted_area(), FEATURES).unwrap();
        standard[576] = 20;
        standard[2688] = 30;
        let mut area = compacted_area();
        assert!(layout.into_compacted(&standard, FEATURES, 0xFFFF, &mut area));
        assert_eq!((area[576], area[832], area[840]), (20, 30, 4));
        assert_eq!(header(&area), Some((0xA07, HELD | COMPACTED)));

        // A part the standard area says holds no values is as a processor starts with it.
        standard[LEGACY..LEGACY + 8].copy_from_slice(&0x3u64.to_le_bytes());
        assert!(layout.into_compacted(&standard, FEATURES, 0xFFFF, &mut area));
        assert_eq!(header(&area), Some((0x803, HELD | COMPACTED)));
    }

    #[test]
    fn fr48_mxcsr_counts_when_only_the_avx_part_holds_values() {
        let layout = layout();
        let mut standard = layout.to_standard(&compacted_area(), FEATURES).unwrap();
        standard[LEGACY..LEGACY + 8].copy_from_slice(&0x4u64.to_le_bytes());
        standard[24..28].copy_from_slice(&0x1F00u32.to_le_bytes());
        let mut area = compacted_area();
        assert!(layout.into_compacted(&standard, FEATURES, 0xFFFF, &mut area));
        assert_eq!(header(&area).unwrap().0, 0x806);
        assert_eq!(area[24..28], 0x1F00u32.to_le_bytes());
        assert_eq!(area[160], 0, "the XMM registers start at zero");
    }

    #[test]
    fn fr48_an_area_the_thread_cannot_take_is_refused_and_changes_nothing() {
        let layout = layout();
        let good = layout.to_standard(&compacted_area(), FEATURES).unwrap();
        let before = compacted_area();
        let mut area = compacted_area();

        // Too short for the parts it says hold values.
        assert!(!layout.into_compacted(&good[..1000], FEATURES, 0xFFFF, &mut area));
        // A part the thread does not have.
        let mut unknown = good.clone();
        unknown[LEGACY..LEGACY + 8].copy_from_slice(&0x807u64.to_le_bytes());
        assert!(!layout.into_compacted(&unknown, FEATURES, 0xFFFF, &mut area));
        // A bit of MXCSR the processor does not know.
        let mut mxcsr = good.clone();
        mxcsr[24..28].copy_from_slice(&0x1_1F80u32.to_le_bytes());
        assert!(!layout.into_compacted(&mxcsr, FEATURES, 0xFFFF, &mut area));
        // The processor reads it also where neither SSE nor AVX holds values.
        mxcsr[LEGACY..LEGACY + 8].fill(0);
        assert!(!layout.into_compacted(&mxcsr, FEATURES, 0xFFFF, &mut area));
        // A word behind the first one of the header.
        for at in [LEGACY + 8, LEGACY + 16] {
            let mut form = good.clone();
            form[at] = 1;
            assert!(!layout.into_compacted(&form, FEATURES, 0xFFFF, &mut area));
        }
        assert_eq!(area, before);
    }

    /// A host's kernel gives the processor the frame as it is, and what the processor refuses would
    /// be the host's to answer.
    #[test]
    fn x_fr33_a_hosts_frame_gets_no_area_that_the_processor_refuses() {
        let layout = layout();
        let good = layout.to_standard(&compacted_area(), FEATURES).unwrap();
        let mut frame = good.clone();
        frame[28..32].copy_from_slice(&0xFFFFu32.to_le_bytes());
        // The host's notes about the frame, and what follows the area.
        frame[416..512].fill(0x11);
        frame.extend([0x22; 4]);
        let before = frame.clone();

        let broken = |at: usize, bytes: &[u8]| {
            let mut area = good.clone();
            area[at..at + bytes.len()].copy_from_slice(bytes);
            area
        };
        for area in [
            broken(24, &[0xFF; 4]),
            broken(LEGACY, &[0xFF; 8]),
            broken(LEGACY, &0x807u64.to_le_bytes()),
            broken(LEGACY + 8, &[1]),
            broken(LEGACY + 15, &[0x80]),
            broken(LEGACY + 16, &[1]),
            good[..1000].to_vec(),
            good[..LEGACY].to_vec(),
        ] {
            assert!(!layout.into_frame(&area, FEATURES, &mut frame));
        }
        assert!(!layout.into_frame(&good, FEATURES, &mut frame[..1000]));
        assert_eq!(frame, before);

        // One it takes: the thread's values, and the host's own words as they were. The mask that a
        // program wrote does not become the one its next area is looked over with.
        let mut area = broken(576, &[20]);
        area[28..32].fill(0xFF);
        area[416..512].fill(0x33);
        assert!(layout.into_frame(&area, FEATURES, &mut frame));
        assert_eq!((frame[160], frame[576], frame[2688]), (1, 20, 3));
        assert_eq!(frame[28..32], before[28..32]);
        assert_eq!(frame[416..512], before[416..512]);
        assert_eq!(frame[good.len()..], [0x22; 4]);
        assert!(!layout.into_frame(&broken(24, &[0xFF; 4]), FEATURES, &mut frame));

        // A frame without an extended state is given as zeros: MXCSR is as a processor starts.
        assert!(layout.into_frame(&vec![0; good.len()], FEATURES, &mut frame));
        assert_eq!(header(&frame), Some((0, 0)));
        assert_eq!(frame[24..28], SSE_CONTROL.to_le_bytes());
    }

    #[test]
    fn fr48_a_cleared_area_keeps_its_length_and_layout() {
        let mut area = compacted_area();
        area[28..32].copy_from_slice(&0xFFBFu32.to_le_bytes());
        let length = area.len();
        assert!(clear(&mut area));
        assert_eq!(area.len(), length);
        assert_eq!(header(&area), Some((0, HELD | COMPACTED)));
        assert_eq!(area[28..32], 0xFFBFu32.to_le_bytes());
        assert!(area[FIXED..].iter().all(|&byte| byte == 0));
        assert!(!clear(&mut [0; 100]));
    }
}
