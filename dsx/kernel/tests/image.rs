//! The kernel's image is read from a file and placed in memory with its addresses filled in.

use dsx_kernel::image::{Access, Image, ImageError, Machine, Stacks};

const HEADER: usize = 64;
const SEGMENT: usize = 56;

/// A small image: one part to load, whose file bytes hold a dynamic table, one relocation and
/// a word for it to fill, followed by room that starts as zeros.
struct Sample {
    bytes: Vec<u8>,
}

const DYNAMIC_AT: usize = HEADER + 2 * SEGMENT;
const RELOCATION_AT: usize = DYNAMIC_AT + 4 * 16;
const WORD_AT: usize = RELOCATION_AT + 24;
const FILE_SIZE: usize = WORD_AT + 8;
const MEMORY_SIZE: u64 = 0x1800;
const ENTRY: u64 = 0x40;
const ADDEND: u64 = 0x1234;

impl Sample {
    fn new() -> Self {
        let mut bytes = vec![0u8; FILE_SIZE];
        bytes[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        put16(&mut bytes, 16, 3);
        put16(&mut bytes, 18, 62);
        put64(&mut bytes, 24, ENTRY);
        put64(&mut bytes, 32, HEADER as u64);
        put16(&mut bytes, 54, SEGMENT as u16);
        put16(&mut bytes, 56, 2);

        // The part to load: the whole file at address 0, readable, writable and executable.
        let load = HEADER;
        put32(&mut bytes, load, 1);
        put32(&mut bytes, load + 4, 7);
        put64(&mut bytes, load + 8, 0);
        put64(&mut bytes, load + 16, 0);
        put64(&mut bytes, load + 32, FILE_SIZE as u64);
        put64(&mut bytes, load + 40, MEMORY_SIZE);

        // The dynamic table.
        let dynamic = HEADER + SEGMENT;
        put32(&mut bytes, dynamic, 2);
        put64(&mut bytes, dynamic + 8, DYNAMIC_AT as u64);
        put64(&mut bytes, dynamic + 16, DYNAMIC_AT as u64);
        put64(&mut bytes, dynamic + 32, 4 * 16);
        put64(&mut bytes, dynamic + 40, 4 * 16);

        for (index, (tag, value)) in [(7, RELOCATION_AT as u64), (8, 24), (9, 24), (0, 0)]
            .into_iter()
            .enumerate()
        {
            put64(&mut bytes, DYNAMIC_AT + index * 16, tag);
            put64(&mut bytes, DYNAMIC_AT + index * 16 + 8, value);
        }

        put64(&mut bytes, RELOCATION_AT, WORD_AT as u64);
        put64(&mut bytes, RELOCATION_AT + 8, 8);
        put64(&mut bytes, RELOCATION_AT + 16, ADDEND);

        // What the linker leaves in the word before it is relocated.
        put64(&mut bytes, WORD_AT, 0xdead_beef);
        Sample { bytes }
    }
}

fn put16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

#[test]
fn fr48_a_kernel_image_is_placed_where_the_host_has_room_and_its_addresses_follow() {
    let sample = Sample::new();
    let image = Image::parse(&sample.bytes).expect("the sample is an image");

    assert_eq!(image.span(), 0x2000, "the span is whole pages");
    assert_eq!(image.segments().len(), 1);
    assert_eq!(
        image.segments()[0].access,
        Access {
            read: true,
            write: true,
            execute: true
        }
    );

    for address in [0x7ff6_1234_0000u64, 0x1_0000_0000] {
        let mut memory = vec![0xaau8; image.span()];
        let placed = image.place(&mut memory, address).expect("it fits");

        assert_eq!(placed.entry, address + ENTRY);
        assert_eq!(placed.relocations, 1);
        assert_eq!(
            word(&memory, WORD_AT),
            address + ADDEND,
            "the word holds the image's address plus its constant"
        );
        assert_eq!(
            &memory[..DYNAMIC_AT],
            &sample.bytes[..DYNAMIC_AT],
            "the file's bytes are where the image says"
        );
        assert!(
            memory[FILE_SIZE..].iter().all(|byte| *byte == 0),
            "the room after the file's bytes starts as zeros"
        );
    }
}

/// An image with a set of branches in its code, and three of them in what it only reads.
fn with_branches() -> Vec<u8> {
    const SET: usize = 16;
    const AT: usize = 0x300;
    const SETS: usize = 0x340;
    let note = 0x380;
    let mut bytes = Sample::new().bytes;
    bytes.resize(0x400, 0);
    let (load, second) = (HEADER, HEADER + SEGMENT);
    // Read and run alone. The other segment is the note, so nothing is relocated.
    put32(&mut bytes, load + 4, 5);
    put64(&mut bytes, load + 32, 0x400);
    put32(&mut bytes, second, 4);
    put64(&mut bytes, second + 8, note as u64);
    put64(&mut bytes, second + 16, note as u64);
    put64(&mut bytes, second + 32, 16 + 32);
    for (index, word) in [4, 32, 3, u32::from_le_bytes(*b"DSX\0")].iter().enumerate() {
        put32(&mut bytes, note + 4 * index, *word);
    }
    for (index, word) in [AT, SETS, SET, 3].iter().enumerate() {
        put64(&mut bytes, note + 16 + 8 * index, *word as u64);
    }
    for (kind, at) in [(0, AT), (0, SETS), (1, SETS + SET), (2, SETS + 2 * SET)] {
        put32(&mut bytes, at, kind);
        bytes[at + 4..at + SET].fill(0xA0 + kind as u8);
    }
    bytes
}

#[test]
fn x_nfr5_the_image_branches_as_the_host_says_for_its_processor() {
    let bytes = with_branches();
    let image = Image::parse(&bytes).expect("it is an image");
    // The host shows no piece of the file that is written before the kernel runs.
    assert_eq!(image.first_moved().unwrap(), 0x300);
    for kind in 0..3 {
        let mut memory = vec![0; image.span()];
        image.place(&mut memory, 0x7ff6_1234_0000).unwrap();
        image.uses_branches(&mut memory, kind).unwrap();
        assert_eq!(memory[0x300..0x304], kind.to_le_bytes());
        assert_eq!(memory[0x304..0x310], [0xA0 + kind as u8; 12]);
        // Nothing else changed.
        assert_eq!(memory[..0x300], bytes[..0x300]);
        assert_eq!(memory[0x310..0x400], bytes[0x310..]);
    }
    let mut memory = vec![0; image.span()];
    assert_eq!(
        image.uses_branches(&mut memory, 3),
        Err(ImageError::Branches(3))
    );
}

#[test]
fn x_nfr5_an_image_that_cannot_branch_as_the_processor_needs_is_refused() {
    let sample = Sample::new();
    let image = Image::parse(&sample.bytes).unwrap();
    let mut memory = vec![0; image.span()];
    assert_eq!(image.uses_branches(&mut memory, 0), Ok(()));
    assert_eq!(
        image.uses_branches(&mut memory, 1),
        Err(ImageError::Branches(1))
    );
    // Sets that lie outside the image, or where the kernel writes.
    let mut bytes = with_branches();
    put64(&mut bytes, 0x380 + 16 + 8, 0x3F8);
    assert!(matches!(
        Image::parse(&bytes),
        Err(ImageError::OutOfBounds(_))
    ));
    let mut bytes = with_branches();
    put32(&mut bytes, HEADER + 4, 7);
    assert!(matches!(
        Image::parse(&bytes),
        Err(ImageError::OutOfBounds(_))
    ));
}

#[test]
fn fr48_an_image_with_no_relocations_is_placed_as_it_is() {
    let mut sample = Sample::new();
    // No dynamic table: the second segment becomes one the loader does not know.
    put32(&mut sample.bytes, HEADER + SEGMENT, 0x6000_0000);
    let image = Image::parse(&sample.bytes).unwrap();
    let mut memory = vec![0u8; image.span()];
    let placed = image.place(&mut memory, 0x4000_0000).unwrap();
    assert_eq!(placed.relocations, 0);
    assert_eq!(word(&memory, WORD_AT), 0xdead_beef);
}

#[test]
fn nfr5_a_file_that_is_not_a_kernel_image_is_refused_with_the_reason() {
    let sample = Sample::new();

    let mut other = sample.bytes.clone();
    other[0] = b'M';
    assert!(matches!(
        Image::parse(&other),
        Err(ImageError::NotAnImage(_))
    ));

    let mut arm32 = sample.bytes.clone();
    put16(&mut arm32, 18, 40);
    assert_eq!(
        Image::parse(&arm32).unwrap_err().to_string(),
        "the file is not a kernel image: it is not x86-64 or ARM64 code"
    );

    let mut fixed = sample.bytes.clone();
    put16(&mut fixed, 16, 2);
    assert_eq!(
        Image::parse(&fixed).unwrap_err().to_string(),
        "the file is not a kernel image: it is not position independent"
    );

    assert_eq!(
        Image::parse(&sample.bytes[..40]).unwrap_err(),
        ImageError::Truncated("header")
    );
    assert_eq!(
        Image::parse(&sample.bytes[..HEADER + 20]).unwrap_err(),
        ImageError::Truncated("segment table")
    );
    assert_eq!(
        Image::parse(&sample.bytes[..FILE_SIZE - 1]).unwrap_err(),
        ImageError::Truncated("segment")
    );
}

#[test]
fn nfr5_an_image_that_lies_about_its_sizes_never_writes_outside_the_memory_it_was_given() {
    let sample = Sample::new();

    // More bytes in the file than room in memory.
    let mut swollen = sample.bytes.clone();
    put64(&mut swollen, HEADER + 40, 8);
    assert!(matches!(
        Image::parse(&swollen),
        Err(ImageError::OutOfBounds(_))
    ));

    // An address so high that its end does not fit in 64 bits.
    let mut wrapped = sample.bytes.clone();
    put64(&mut wrapped, HEADER + 16, u64::MAX - 4);
    assert!(matches!(
        Image::parse(&wrapped),
        Err(ImageError::OutOfBounds(_))
    ));

    // An entry point outside the image.
    let mut astray = sample.bytes.clone();
    put64(&mut astray, 24, 0x10_0000);
    assert_eq!(
        Image::parse(&astray).unwrap_err(),
        ImageError::OutOfBounds("entry point")
    );

    // A dynamic table outside the image.
    let mut outside = sample.bytes.clone();
    put64(&mut outside, HEADER + SEGMENT + 16, 0x10_0000);
    assert_eq!(
        Image::parse(&outside).unwrap_err(),
        ImageError::OutOfBounds("dynamic table")
    );

    // A relocation that points outside the image.
    let mut far = sample.bytes.clone();
    put64(&mut far, RELOCATION_AT, 0x1ffc);
    let image = Image::parse(&far).unwrap();
    let mut memory = vec![0u8; image.span()];
    assert_eq!(
        image.place(&mut memory, 0x4000_0000).unwrap_err(),
        ImageError::OutOfBounds("relocated place")
    );

    // A relocation table that runs past the image.
    let mut long = sample.bytes.clone();
    put64(&mut long, DYNAMIC_AT + 16 + 8, 0x10_0000);
    let image = Image::parse(&long).unwrap();
    assert_eq!(
        image.place(&mut memory, 0x4000_0000).unwrap_err(),
        ImageError::OutOfBounds("relocation table")
    );

    // A relocation of a kind that needs a symbol.
    let mut symbolic = sample.bytes.clone();
    put64(&mut symbolic, RELOCATION_AT + 8, 1);
    let image = Image::parse(&symbolic).unwrap();
    assert_eq!(
        image.place(&mut memory, 0x4000_0000).unwrap_err(),
        ImageError::Relocation(1)
    );

    // Memory smaller than the image.
    let image = Image::parse(&sample.bytes).unwrap();
    let mut small = vec![0u8; image.span() - 1];
    assert_eq!(
        image.place(&mut small, 0x4000_0000).unwrap_err(),
        ImageError::TooSmall {
            needed: 0x2000,
            given: 0x1fff
        }
    );
}

/// An image of two parts: read-only bytes at address 0 from file offset 0x1000, two pieces of
/// 0x1000 bytes, then a writable part at 0x2000 from file offset 0x3000 with room after it.
fn two_parts(read_only_offset: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x3100];
    bytes[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    put16(&mut bytes, 16, 3);
    put16(&mut bytes, 18, 62);
    put64(&mut bytes, 24, 0);
    put64(&mut bytes, 32, HEADER as u64);
    put16(&mut bytes, 54, SEGMENT as u16);
    put16(&mut bytes, 56, 2);
    for (index, (flags, offset, address, file_size, size)) in [
        (4, read_only_offset, 0u64, 0x2000u64, 0x2000u64),
        (6, 0x3000, 0x2000, 0x100, 0x1000),
    ]
    .into_iter()
    .enumerate()
    {
        let at = HEADER + index * SEGMENT;
        put32(&mut bytes, at, 1);
        put32(&mut bytes, at + 4, flags);
        put64(&mut bytes, at + 8, offset);
        put64(&mut bytes, at + 16, address);
        put64(&mut bytes, at + 32, file_size);
        put64(&mut bytes, at + 40, size);
    }
    for (at, byte) in bytes.iter_mut().enumerate().skip(0x1000) {
        *byte = (at % 251) as u8 | 1;
    }
    bytes
}

#[test]
fn fr48_the_read_only_parts_of_an_image_are_pieces_of_its_file_and_the_rest_is_copied() {
    let bytes = two_parts(0x1000);
    let image = Image::parse(&bytes).unwrap();
    assert_eq!(image.file_piece(0, 0x1000), Some(0x1000));
    assert_eq!(image.file_piece(0x1000, 0x1000), Some(0x2000));
    assert_eq!(
        image.file_piece(0x2000, 0x1000),
        None,
        "a part the kernel writes is copied"
    );

    // The pieces of the file are in memory already, as the host showed them: untouched.
    let mut memory = vec![0xaau8; image.span()];
    image
        .place_around(&mut memory, 0x4000_0000, 0x1000, |at| at < 0x2000)
        .unwrap();
    assert!(memory[..0x2000].iter().all(|byte| *byte == 0xaa));
    assert_eq!(&memory[0x2000..0x2100], &bytes[0x3000..0x3100]);
    assert!(memory[0x2100..].iter().all(|byte| *byte == 0));
}

#[test]
fn fr48_a_part_that_lies_elsewhere_in_the_file_than_in_the_image_is_copied() {
    // Not at a multiple of the piece in the file: no piece of it can be shown from the file.
    let bytes = two_parts(0x800);
    let image = Image::parse(&bytes).unwrap();
    assert_eq!(image.file_piece(0, 0x1000), None);
    assert_eq!(image.file_piece(0, 0x800), Some(0x800));
}

#[test]
fn fr48_an_arm64_image_is_placed_with_arm64s_relocations() {
    let mut sample = Sample::new();
    put16(&mut sample.bytes, 18, 183);
    // ARM64 numbers "the image's address plus a constant" R_AARCH64_RELATIVE.
    put64(&mut sample.bytes, RELOCATION_AT + 8, 1027);
    let image = Image::parse(&sample.bytes).expect("an ARM64 image");
    assert_eq!(image.machine(), Machine::Aarch64);
    let mut memory = vec![0u8; image.span()];
    let placed = image.place(&mut memory, 0x4000_0000).unwrap();
    assert_eq!(placed.relocations, 1);
    assert_eq!(word(&memory, WORD_AT), 0x4000_0000 + ADDEND);

    // x86-64's number means something else on ARM64, and is not applied there.
    put64(&mut sample.bytes, RELOCATION_AT + 8, 8);
    let image = Image::parse(&sample.bytes).unwrap();
    assert_eq!(
        image.place(&mut memory, 0x4000_0000).unwrap_err(),
        ImageError::Relocation(8)
    );
    assert_eq!(
        Image::parse(&Sample::new().bytes).unwrap().machine(),
        Machine::X86_64
    );
}

#[test]
fn nfr1_an_image_placed_on_new_memory_leaves_its_zero_pages_untouched() {
    let bytes = two_parts(0x1000);
    let image = Image::parse(&bytes).unwrap();
    // A byte that is not zero stands for a page placing would have touched: memory the host
    // has just committed is zeros, and a page written with zeros is given memory all the same.
    let mut memory = vec![0xaau8; image.span()];
    image
        .place_on_zeros(&mut memory, 0x4000_0000, 0x1000, |at| at < 0x2000)
        .unwrap();
    assert!(memory[..0x2000].iter().all(|byte| *byte == 0xaa));
    assert_eq!(
        &memory[0x2000..0x2100],
        &bytes[0x3000..0x3100],
        "the file's bytes of a part that is copied are written"
    );
    assert!(
        memory[0x2100..].iter().all(|byte| *byte == 0xaa),
        "the room after the file's bytes is not written"
    );
}

/// An image that says in a note what its memory has to begin at a multiple of.
fn with_block(name: &[u8; 4], block: u64) -> Vec<u8> {
    with_note(name, 1, &[block])
}

/// An image with a note of the kind `kind` that says `words`.
fn with_note(name: &[u8; 4], kind: u32, words: &[u64]) -> Vec<u8> {
    let words: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    // No dynamic table: that segment becomes the notes, which are at the end of the file.
    let mut bytes = Sample::new().bytes;
    let (notes, at) = (HEADER + SEGMENT, bytes.len());
    // Another's note first, whose name and words are no whole four bytes.
    for (name, kind, said) in [
        (&b"GNU"[..], 3u32, &[1u8, 2, 3, 4, 5][..]),
        (&name[..], kind, &words[..]),
    ] {
        bytes.extend((name.len() as u32).to_le_bytes());
        bytes.extend((said.len() as u32).to_le_bytes());
        bytes.extend(kind.to_le_bytes());
        for part in [name, said] {
            bytes.extend(part);
            bytes.resize(at + (bytes.len() - at).next_multiple_of(4), 0);
        }
    }
    let size = (bytes.len() - at) as u64;
    put32(&mut bytes, notes, 4);
    put64(&mut bytes, notes + 8, at as u64);
    put64(&mut bytes, notes + 32, size);
    put64(&mut bytes, notes + 40, size);
    bytes
}

#[test]
fn fr51_an_image_says_what_its_memory_begins_at_a_multiple_of() {
    let block = |bytes: &[u8]| Image::parse(bytes).map(|image| image.block());
    assert_eq!(block(&with_block(b"DSX\0", 32 << 20)), Ok(Some(32 << 20)));
    assert_eq!(block(&Sample::new().bytes), Ok(None));
    assert_eq!(block(&with_block(b"XSD\0", 32 << 20)), Ok(None));
    for wrong in [0, 3 << 20] {
        assert!(matches!(
            block(&with_block(b"DSX\0", wrong)),
            Err(ImageError::NotAnImage(_))
        ));
    }
    // Notes that end before the file says they do are refused, not read past.
    let mut cut = with_block(b"DSX\0", 32 << 20);
    cut.pop();
    assert_eq!(block(&cut), Err(ImageError::Truncated("notes")));
}

#[test]
fn gfr1_an_image_says_where_its_stacks_are() {
    let stacks = |bytes: &[u8]| Image::parse(bytes).map(|image| image.stacks());
    let said = [16 << 10, 4096, 16, 24, 1];
    let mapped = Stacks {
        size: 16 << 10,
        after: 4096,
        interrupts_on: 16,
        processor: 24,
        mapped: true,
    };
    assert_eq!(stacks(&with_note(b"DSX\0", 2, &said)), Ok(mapped));
    // Those of an image that says nothing, or whose note is another's or says less.
    for silent in [
        Sample::new().bytes,
        with_note(b"XSD\0", 2, &said),
        with_note(b"DSX\0", 2, &said[..4]),
        with_block(b"DSX\0", 32 << 20),
    ] {
        assert_eq!(stacks(&silent), Ok(Stacks::LINUX));
    }
}

#[test]
fn x_nfr7_what_is_before_the_first_address_is_as_the_file_has_it() {
    let sample = Sample::new();
    let image = Image::parse(&sample.bytes).unwrap();
    assert_eq!(image.first_moved(), Ok(WORD_AT as u64));
    let mut memory = vec![0u8; image.span()];
    image.place(&mut memory, 0x7000_0000).unwrap();
    assert_eq!(memory[..WORD_AT], sample.bytes[..WORD_AT]);
    assert_ne!(memory[WORD_AT..], sample.bytes[WORD_AT..]);
}
