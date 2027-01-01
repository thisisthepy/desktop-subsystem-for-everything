//! What the loader hands the kernel: one structure with lists of the memory, of the libraries, and of
//! where the settings and the tables of letters are. Where each field is, the kernel's own symbols say.

use crate::acpi::Tables;
use crate::bytes::u32_at;
use crate::disk::Disk;
use crate::drivers::{Driver, List};
use crate::firmware;
use crate::linked::Linked;
use crate::space::{Holds, Space, KERNEL};
use crate::symbols::{Layout, Symbols};
use crate::Result;
use dsx_memory::PAGE;
use dsx_syscall::bare::Start;

/// How long the first stack is.
const STACK: u64 = 6 * PAGE;
/// How much room is behind it. The kernel takes more stacks of that length there, for its faults and its
/// interrupts, each behind a page that it leaves alone, without a word in what it is handed. It was seen to
/// use two.
const MORE_STACKS: u64 = 4 * STACK;
/// How long the large stacks are that the kernel gives to code that needs more: `KERNEL_LARGE_STACK_SIZE` of the
/// public `ntddk.h`. The kernel has no length of its own for them, and reserves too few addresses with none.
const LARGE_STACK: u32 = 0x12000;

/// The security version of its loader that the kernel is told. A kernel that asks for a higher one stops with
/// `LOADER_ROLLBACK_DETECTED`, so that nobody starts it with an old loader of its maker's.
///
/// This loader is one of our own and none of those. What its maker asks of a loader of version 2 is not public,
/// and nobody here could check it. So this is a number that a person wrote down for the kernels that were
/// looked at: it is never read out of a kernel or out of what one stops with. When a kernel asks for more, it
/// is right that it stops, until somebody has looked at what changed.
pub const LOADER_SECURITY_VERSION: u32 = 2;

/// The word of the command line by which the system takes drivers that were signed for a test.
pub const TESTSIGNING: &str = "TESTSIGNING";
/// The disk and the partition the system is on, by the names they had before any driver.
const DISK: &str = "multi(0)disk(0)rdisk(0)";
const PARTITION: &str = "multi(0)disk(0)rdisk(0)partition(1)";

/// The tables of letters: of the two old sets of them, and of small and large ones.
#[derive(Debug, Clone, Default)]
pub struct Letters {
    pub ansi: Vec<u8>,
    pub oem: Vec<u8>,
    pub cases: Vec<u8>,
}

/// What the system's maker knows of faults of others, each a file as it is.
#[derive(Debug, Clone, Default)]
pub struct Faults {
    /// Of computers and their firmware. The kernel does not start without it.
    pub computers: Vec<u8>,
    /// Of drivers: which of them are not to be loaded.
    pub drivers: Vec<u8>,
    /// What an update added to the list of drivers. Empty where none did.
    pub more_drivers: Vec<u8>,
}

/// What the kernel is handed beside itself.
pub struct Given<'a> {
    pub linked: &'a Linked,
    /// The hive `SYSTEM`, whole.
    pub settings: &'a [u8],
    pub letters: &'a Letters,
    pub faults: &'a Faults,
    /// The drivers that begin with it, in their order, each with its number among the linked ones.
    pub drivers: &'a [(&'a Driver, usize)],
    pub tables: Tables,
    /// The words of its command line.
    pub options: &'a str,
    /// How the first processor begins, with its tables.
    pub processor: &'a Start,
    /// The disk that it starts from.
    pub disk: Option<&'a dyn Disk>,
}

/// What the kernel begins with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handed {
    /// The kernel's address of the structure.
    pub block: u64,
    /// Where its first stack ends.
    pub stack: u64,
    /// What the kernel keeps of its first processor.
    pub processor: u64,
}

/// A structure that is being filled in.
struct Filled<'a> {
    layout: &'a Layout,
    bytes: Vec<u8>,
}

impl<'a> Filled<'a> {
    fn new(layout: &'a Layout) -> Self {
        Self {
            layout,
            bytes: vec![0; layout.len],
        }
    }

    fn put(&mut self, field: &str, bytes: &[u8]) -> Result<()> {
        self.put_at(self.layout.field(field)?, bytes)
            .map_err(|why| format!("{field}: {why}"))
    }

    fn put_at(&mut self, at: usize, bytes: &[u8]) -> Result<()> {
        let into = self.bytes.get_mut(at..at.saturating_add(bytes.len()));
        let into = into.ok_or_else(|| format!("it lies outside {}", self.layout.name))?;
        into.copy_from_slice(bytes);
        Ok(())
    }

    /// Whether this build has the field. Those that are only asked for here came with a later one.
    fn has(&self, field: &str) -> bool {
        self.layout.fields.contains_key(field)
    }

    fn word(&mut self, field: &str, word: u64) -> Result<()> {
        self.put(field, &word.to_le_bytes())
    }

    fn number(&mut self, field: &str, number: u32) -> Result<()> {
        self.put(field, &number.to_le_bytes())
    }

    /// A text as the system has them: its length twice, and where it is.
    fn text(&mut self, field: &str, (len, at): (usize, u64)) -> Result<()> {
        let len = u16::try_from(len).map_err(|_| format!("{field} is too long"))?;
        let mut bytes = [len.to_le_bytes(), len.to_le_bytes()].concat();
        bytes.extend([0; 4]);
        bytes.extend(at.to_le_bytes());
        self.put(field, &bytes)
    }
}

/// How fast the processor's counter is, which a loader measures: no clock beside it is there to measure by.
fn ticks() -> Option<u64> {
    #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
    {
        dsx_syscall::bare::ticks()
    }
    #[cfg(not(all(target_arch = "x86_64", any(windows, target_os = "linux"))))]
    {
        None
    }
}

/// The time now as the system counts it: tenths of a microsecond since the year 1601.
fn now() -> u64 {
    const UNTIL_1970: u64 = 11_644_473_600 * 10_000_000;
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    UNTIL_1970 + (since.unwrap_or_default().as_nanos() / 100) as u64
}

/// A list of the system's, which goes round: each part names the next one and the one before.
fn linked(space: &mut Space<'_>, head: u64, parts: &[u64]) -> Result<()> {
    let mut ring = vec![head];
    ring.extend(parts);
    for (index, part) in ring.iter().enumerate() {
        let next = ring[(index + 1) % ring.len()];
        let before = ring[(index + ring.len() - 1) % ring.len()];
        let words = [next, before].map(u64::to_le_bytes).concat();
        space.change(part - KERNEL, &words)?;
    }
    Ok(())
}

/// Puts everything into `space`, laid out as `symbols` say.
pub fn hand(space: &mut Space<'_>, symbols: &Symbols, given: &Given<'_>) -> Result<Handed> {
    let layout = symbols.layout("_LOADER_PARAMETER_BLOCK")?;
    let more = symbols.layout("_LOADER_PARAMETER_EXTENSION")?;
    let stack = KERNEL + space.take_stack(STACK + MORE_STACKS)? + STACK;

    // First a place for each, so that they can name each other.
    let block_at = space.give(&vec![0; layout.len], Holds::Heap)?;
    let more_at = space.give(&vec![0; more.len], Holds::Heap)?;

    let mut extension = Filled::new(&more);
    extension.number("Size", more.len as u32)?;
    if extension.has("SMBiosEPSHeader") {
        extension.word("SMBiosEPSHeader", given.tables.computer)?;
    }
    if extension.has("BootEntropyResult") {
        // The kernel's random numbers begin with the host's.
        let entropy = symbols.layout("_BOOT_ENTROPY_LDR_RESULT")?;
        let whole = more.field("BootEntropyResult")?;
        for (field, len) in [("SeedBytesForCng", 48), ("RngBytesForNtoskrnl", 1024)] {
            let mut random = vec![0; len];
            getrandom::getrandom(&mut random).map_err(|why| format!("random numbers: {why}"))?;
            extension.put_at(whole + entropy.field(field)?, &random)?;
        }
    }
    if extension.has("CodeIntegrityData") {
        // Signatures are looked at as on any computer.
        let layout = symbols.layout("_LOADER_PARAMETER_CI_EXTENSION")?;
        let mut signatures = Filled::new(&layout);
        const ENABLED: u32 = 1;
        /// Drivers that somebody signed for a test are taken as well. Every loader says so when the computer's settings of
        /// the start have that option, which then is among the words of the command line, where any program finds it.
        ///
        /// What a loader says it with is 8, by what is written of the kernel and of another free loader. The 2 is what the
        /// system tells programs, and with it alone such a driver was refused. The screen's driver tells what the system
        /// made of this.
        const FOR_TESTS: u32 = 2 | 8;
        let is_for_tests = given.options.split(' ').any(|word| word == TESTSIGNING);
        let options = ENABLED | if is_for_tests { FOR_TESTS } else { 0 };
        signatures.number("CodeIntegrityOptions", options)?;
        let at = space.give(&signatures.bytes, Holds::Heap)?;
        extension.word("CodeIntegrityData", at)?;
        extension.number("CodeIntegrityDataSize", layout.len as u32)?;
    }
    if let Some(ticks) = ticks().filter(|_| extension.has("ProcessorCounterFrequency")) {
        extension.word("ProcessorCounterFrequency", ticks)?;
    }
    if extension.has("KernelLargeStackSize") {
        extension.number("KernelLargeStackSize", LARGE_STACK)?;
    }
    if extension.has("KernelScpReserveSize") {
        extension.number("KernelScpReserveSize", given.linked.behind)?;
    }
    for (at, len, file) in [
        ("EmInfFileImage", "EmInfFileSize", &given.faults.computers),
        ("DrvDBImage", "DrvDBSize", &given.faults.drivers),
        (
            "DrvDBPatchImage",
            "DrvDBPatchSize",
            &given.faults.more_drivers,
        ),
    ] {
        if extension.has(at) && !file.is_empty() {
            extension.word(at, space.give(file, Holds::Settings)?)?;
            extension.number(len, file.len() as u32)?;
        }
    }
    if let Ok(layout) = symbols.layout("_RTL_FUNCTION_OVERRIDE_CAPABILITIES") {
        // Images have some functions twice, the second time for processors that can do more, and the kernel
        // asks here which kinds its loader has a say about, and which the user chose. Nothing is said of any,
        // so none is claimed that the processor has not.
        for field in [
            "FunctionOverrideCapabilityMask",
            "FunctionOverrideOptinCapabilities",
        ] {
            if extension.has(field) {
                extension.word(field, space.give(&vec![0; layout.len], Holds::Heap)?)?;
            }
        }
    }
    if extension.has("SystemTime") {
        extension.word("SystemTime", now())?;
    }
    if extension.has("ApiSetSchema") {
        let sets = space.give(&given.linked.sets, Holds::Heap)?;
        extension.word("ApiSetSchema", sets)?;
        extension.number("ApiSetSchemaSize", given.linked.sets.len() as u32)?;
    }

    let expected = expected(space, given.linked);
    if let Some(expected) = expected {
        let lens = [layout.len, more.len].map(|len| len as u32);
        if expected.lens != lens {
            return Err(format!(
                "the kernel expects to be handed {:?} bytes, and its symbols tell of {lens:?}",
                expected.lens
            ));
        }
        if extension.has("MajorRelease") {
            extension.number("MajorRelease", expected.release)?;
        }
    }
    let (major, minor) = expected.map_or((10, 0), |it| (it.major, it.minor));
    let mut block = Filled::new(&layout);
    block.number("OsMajorVersion", major)?;
    block.number("OsMinorVersion", minor)?;
    block.number("Size", layout.len as u32)?;
    if block.has("OsLoaderSecurityVersion") {
        block.number("OsLoaderSecurityVersion", LOADER_SECURITY_VERSION)?;
    }
    block.word("KernelStack", stack)?;
    if block.has("KernelStackSize") {
        block.number("KernelStackSize", STACK as u32)?;
    }
    // The first thread, which runs on when there is nothing to do, has a stack of its own: the kernel keeps
    // the one that it begins on for other things.
    let idle = KERNEL + space.take_stack(STACK)? + STACK;
    let (processor, inner) = first_processor(space, symbols, given.processor, idle)?;
    block.word("Prcb", inner)?;
    block.number("RegistryLength", given.settings.len() as u32)?;
    let settings = space.give(given.settings, Holds::Settings)?;
    block.word("RegistryBase", settings)?;
    // The disk and the folder the system is on, by the names it had before any driver.
    for (field, text) in [
        ("ArcBootDeviceName", PARTITION),
        ("ArcHalDeviceName", PARTITION),
        ("NtBootPathName", r"\Windows\"),
        ("NtHalPathName", r"\"),
        ("LoadOptions", given.options),
        ("ArcOSDataDeviceName", PARTITION),
        ("ArcWindowsSysPartName", PARTITION),
        ("OsBootstatPathName", r"\Windows\bootstat.dat"),
    ] {
        if !block.has(field) {
            continue;
        }
        let text = [text.as_bytes(), &[0]].concat();
        block.word(field, space.give(&text, Holds::Heap)?)?;
    }
    let letters = symbols.layout("_NLS_DATA_BLOCK")?;
    let mut filled = Filled::new(&letters);
    for (field, table) in [
        ("AnsiCodePageData", &given.letters.ansi),
        ("OemCodePageData", &given.letters.oem),
        ("UnicodeCaseTableData", &given.letters.cases),
    ] {
        filled.word(field, space.give(table, Holds::Letters)?)?;
    }
    block.word("NlsData", space.give(&filled.bytes, Holds::Heap)?)?;
    // The disks that the firmware would tell of: the one that the system is on, or none.
    let disks = space.give(&[0; 16], Holds::Heap)?;
    let told = given.disk.map(|disk| first_disk(space, disk)).transpose()?;
    linked(space, disks, told.as_slice())?;
    block.word("ArcDiskInformation", disks)?;
    block.word("ConfigurationRoot", parts(space, symbols, given.tables)?)?;
    let mut resources = None;
    if block.has("FirmwareInformation") {
        if let Some((told, list)) = firmware::put(space, symbols, given.tables.at)? {
            block.put("FirmwareInformation", &told)?;
            resources = Some(block_at + (layout.field("FirmwareInformation")? + list) as u64);
        }
    }
    block.word("Extension", more_at)?;

    space.change(block_at - KERNEL, &block.bytes)?;
    space.change(more_at - KERNEL, &extension.bytes)?;
    // Every list has its head there, and one with nothing in it names itself.
    for (at, layout) in [(block_at, &layout), (more_at, &more)] {
        let is_list = |name: &str| {
            name.ends_with("ListHead") || name.ends_with("List") || name == "AttachedHives"
        };
        for (_, field) in layout.fields.iter().filter(|(name, _)| is_list(name)) {
            linked(space, at + *field as u64, &[])?;
        }
    }
    // So it is with those inside its parts, which their own fields tell.
    for (at, name) in [(block_at, &layout.name), (more_at, &more.name)] {
        for (field, place) in symbols.addresses(name) {
            if field.ends_with(".Flink") {
                linked(space, at + place as u64, &[])?;
            }
        }
    }
    if let Some(list) = resources {
        linked(space, list, &[])?;
    }
    let libraries = libraries(space, symbols, given)?;
    let head = layout.field("LoadOrderListHead")? as u64;
    linked(space, block_at + head, &libraries)?;
    let link = symbols
        .layout("_KLDR_DATA_TABLE_ENTRY")?
        .field("InLoadOrderLinks")? as u64;
    for list in List::ALL {
        if !layout.fields.contains_key(list.field()) {
            continue;
        }
        let mut parts = Vec::new();
        for (driver, index) in given.drivers.iter().filter(|(one, _)| one.list == list) {
            let library = libraries
                .get(*index)
                .ok_or("a driver is not among the linked")?;
            parts.push(first_driver(space, driver, library - link)?);
        }
        let head = layout.field(list.field())? as u64;
        linked(space, block_at + head, &parts)?;
    }
    if more.fields.contains_key("AttachedHives") {
        let head = more.field("AttachedHives")? as u64;
        let hive = attached(space, given.settings, settings)?;
        linked(space, more_at + head, &[hive])?;
    }
    // Last: what was taken until here is in it.
    let memory = memory(space, symbols)?;
    let head = layout.field("MemoryDescriptorListHead")? as u64;
    linked(space, block_at + head, &memory)?;
    Ok(Handed {
        block: block_at,
        stack,
        processor,
    })
}

/// What the loader tells of the disk that the system is on. The kernel compares each disk that a driver finds with it, and
/// so knows which one has the partition that it was named.
///
/// No symbols of the kernel tell what it is. It is public by the older headers, as `ARC_DISK_SIGNATURE`.
fn first_disk(space: &mut Space<'_>, disk: &dyn Disk) -> Result<u64> {
    const LEN: usize = 56;
    const NAME: usize = 24;
    const SUM: usize = 32;
    const HAS_PARTITIONS: usize = 36;
    const IS_GPT: usize = 38;
    const ID: usize = 40;
    let mut first = [0; 512];
    let read = disk.read(0, &mut first);
    read.map_err(|why| format!("reading the first sector of the disk: {why}"))?;
    let sum = first.chunks_exact(4).fold(0u32, |sum, word| {
        sum.wrapping_add(u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
    });
    let name = space.give(format!("{DISK}\0").as_bytes(), Holds::Heap)?;
    let mut part = vec![0; LEN];
    part[NAME..NAME + 8].copy_from_slice(&name.to_le_bytes());
    // Both sums together are zero.
    part[SUM..SUM + 4].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
    (part[HAS_PARTITIONS], part[IS_GPT]) = (1, 1);
    part[ID..ID + 16].copy_from_slice(&disk.id());
    space.give(&part, Holds::Heap)
}

/// What one of the lists of drivers has of `driver`, whose entry among the libraries is at `library`.
///
/// No symbols of the kernel tell what it is. Its first four fields are public by the older headers, and what may be
/// behind them is zero.
fn first_driver(space: &mut Space<'_>, driver: &Driver, library: u64) -> Result<u64> {
    const LEN: usize = 0x100;
    const FILE: usize = 16;
    const SETTINGS: usize = 32;
    const LIBRARY: usize = 48;
    let mut part = vec![0; LEN];
    let settings = r"\Registry\Machine\System\CurrentControlSet\Services\";
    let settings = format!("{settings}{}", driver.service);
    for (place, text) in [(FILE, &driver.path), (SETTINGS, &settings)] {
        let units = text.encode_utf16().chain([0]);
        let text: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
        let at = space.give(&text, Holds::Heap)?;
        // How long it is, without the zero at its end and with it, and where it is.
        let with = u16::try_from(text.len()).map_err(|_| "a driver's name is too long")?;
        part[place..place + 2].copy_from_slice(&(with - 2).to_le_bytes());
        part[place + 2..place + 4].copy_from_slice(&with.to_le_bytes());
        part[place + 8..place + 16].copy_from_slice(&at.to_le_bytes());
    }
    part[LIBRARY..LIBRARY + 8].copy_from_slice(&library.to_le_bytes());
    space.give(&part, Holds::Heap)
}

/// The part that the hive `SYSTEM`, whose bytes are `file` and which is at `at`, has in the list of hives that the
/// loader attached. Without it the kernel stops with `CONFIG_INITIALIZATION_FAILED`: that list is what it mounts.
///
/// No symbols tell what such a part is. What is here was found out by handing one in and looking at which words the
/// kernel (26H2) read and what it did with them. Those that it was not seen to read are zero.
fn attached(space: &mut Space<'_>, file: &[u8], at: u64) -> Result<u64> {
    /// Longer than the last word that it read.
    const LEN: usize = 0x100;
    /// A text with a zero at its end: the kernel puts it behind the folder of its hives.
    const NAME: usize = 0x10;
    /// Two more: the kernel puts them behind `\REGISTRY\`, the first and then the second, for the place where the hive
    /// is mounted. It asks for nothing where one is zero.
    const PLACE: [(usize, &str); 2] = [(0x38, "MACHINE\\\0"), (0x30, "SYSTEM\0")];
    /// Where the hive is, with its first page. The kernel sums that page up and copies from behind it.
    const HIVE: usize = 0x20;
    /// What the hive is: bits, of which the lowest says that it is `SYSTEM` itself. With it the kernel's
    /// `CmpInitializeSystemHive` reads the hive, and `CmpMachineHiveList` has it as that one. Without it the hive is
    /// mounted as any other, and the kernel ends with `CONFIG_INITIALIZATION_FAILED` for want of `SYSTEM`. Each of the
    /// other 31 was tried alone and does not change that. What they say is not known.
    const KIND: usize = 0x18;
    const IS_SYSTEM: u64 = 1;
    /// Where bits are, twice, each with a word behind it. The kernel copied a bit for each 512 bytes of the hive from
    /// what the first said, whatever was in the word behind it. That one is taken to be how many bits there are, and
    /// the bits to say which parts the loader changed and the file does not have yet, as `DirtyVector` and
    /// `UnreconciledVector` of the kernel's `_HHIVE` do.
    const BITS: [(usize, usize); 2] = [(0x68, 0x70), (0x78, 0x80)];
    const BIT_IS: u32 = 512;
    let len = u32_at(file, 40).unwrap_or(0);
    let bits = len.div_ceil(BIT_IS);
    let mut part = vec![0; LEN];
    let mut put = |at: usize, word: u64| part[at..at + 8].copy_from_slice(&word.to_le_bytes());
    for (place, text) in [(NAME, "SYSTEM\0")].into_iter().chain(PLACE) {
        let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        put(place, space.give(&text, Holds::Heap)?);
    }
    put(HIVE, at);
    put(KIND, IS_SYSTEM);
    for (place, count) in BITS {
        // None is set: a hive that was not written to its end is refused before, and nobody changed this one.
        let none = vec![0; bits.div_ceil(64) as usize * 8];
        put(count, bits.into());
        put(place, space.give(&none, Holds::Heap)?);
    }
    space.give(&part, Holds::Heap)
}

/// The parts of the computer as the firmware tells of them, a tree: the computer, and below it the ACPI
/// tables, which are a part of it as well. The kernel finds them by the kind and the name of that part.
/// Every Windows computer shows its own tree in the registry, below `HARDWARE\DESCRIPTION\System`.
fn parts(space: &mut Space<'_>, symbols: &Symbols, tables: Tables) -> Result<u64> {
    let layout = symbols.layout("_CONFIGURATION_COMPONENT_DATA")?;
    let own = symbols.layout("_CONFIGURATION_COMPONENT")?;
    let inside = layout.field("ComponentEntry")?;
    // Each has the same length as the other, and names it.
    let [computer, table] = [(); 2].map(|()| space.give(&vec![0; layout.len], Holds::Heap));
    let (computer, table) = (computer?, table?);

    // What the part has is a list of resources with one entry, of the kind that only its owner knows: where
    // the list of the tables is in memory, how many stretches of memory there are, and those.
    const OF_ITS_OWN: u8 = 5;
    const ORDINARY: u32 = 1;
    const WITH_TABLES: u32 = 3;
    let after = tables.at + PAGE;
    let memory = [
        (0, tables.at, ORDINARY),
        (tables.at, after, WITH_TABLES),
        (after, space.memory().len() / PAGE * PAGE, ORDINARY),
    ];
    let mut told = Vec::new();
    told.extend(tables.list.to_le_bytes());
    told.extend((memory.len() as u64).to_le_bytes());
    for (from, to, kind) in memory {
        told.extend(from.to_le_bytes());
        told.extend((to - from).to_le_bytes());
        told.extend(u64::from(kind).to_le_bytes());
    }
    let mut has = vec![0; 28];
    has[4] = 1;
    has[8] = OF_ITS_OWN;
    has[12..16].copy_from_slice(&(told.len() as u32).to_le_bytes());
    has.extend(told);

    const ADAPTER: u32 = 3;
    const OF_SEVERAL_FUNCTIONS: u32 = 12;
    for (at, (class, kind), name, has, links) in [
        (
            computer,
            (0, 0),
            "AT/AT COMPATIBLE",
            Vec::new(),
            ("Child", table),
        ),
        (
            table,
            (ADAPTER, OF_SEVERAL_FUNCTIONS),
            "ACPI BIOS",
            has,
            ("Parent", computer),
        ),
    ] {
        let mut part = Filled::new(&own);
        part.number("Class", class)?;
        part.number("Type", kind)?;
        part.number("AffinityMask", u32::MAX)?;
        part.number("ConfigurationDataLength", has.len() as u32)?;
        part.number("IdentifierLength", name.len() as u32 + 1)?;
        let name = space.give(&[name.as_bytes(), &[0]].concat(), Holds::Heap)?;
        part.word("Identifier", name)?;
        let mut whole = Filled::new(&layout);
        whole.put_at(inside, &part.bytes)?;
        whole.word(links.0, links.1)?;
        if !has.is_empty() {
            whole.word("ConfigurationData", space.give(&has, Holds::Heap)?)?;
        }
        space.change(at - KERNEL, &whole.bytes)?;
    }
    Ok(computer)
}

/// What the kernel says that it expects of its loader.
#[derive(Clone, Copy)]
struct Expected {
    major: u32,
    minor: u32,
    /// The number of its release, as its maker's headers for programmers have it.
    release: u32,
    /// How long the structure and its extension are.
    lens: [u32; 2],
}

/// The kernel gives this to its loader under a name of its own: six numbers, of which the first says that
/// they are these. `None` for one that gives none.
fn expected(space: &Space<'_>, linked: &Linked) -> Option<Expected> {
    let at = linked.libraries.first()?.export("NtImageInfo")?;
    let read = |index: u64| crate::space::read(space.memory(), space.top(), at + index * 8);
    let words = [read(0)?, read(1)?, read(2)?];
    let [form, major, minor, release, len, more] = {
        let halves = words.map(|word| [word as u32, (word >> 32) as u32]);
        [
            halves[0][0],
            halves[0][1],
            halves[1][0],
            halves[1][1],
            halves[2][0],
            halves[2][1],
        ]
    };
    (form == 0).then_some(Expected {
        major,
        minor,
        release,
        lens: [len, more],
    })
}

/// What the kernel keeps of its first processor (KPCR), which its loader makes: empty, with where it is
/// itself and where the processor's tables are. Its place, and that of its inner part, which it is told.
fn first_processor(
    space: &mut Space<'_>,
    symbols: &Symbols,
    begins: &Start,
    idle: u64,
) -> Result<(u64, u64)> {
    let layout = symbols.layout("_KPCR")?;
    let at = space.give(&vec![0; layout.len], Holds::Processor)?;
    let inner = at + layout.field("Prcb")? as u64;
    let mut filled = Filled::new(&layout);
    filled.word("GdtBase", begins.segments.base)?;
    filled.word("IdtBase", begins.gates.base)?;
    filled.word("TssBase", begins.task.1.base)?;
    filled.word("Self", at)?;
    filled.word("CurrentPrcb", inner)?;
    space.change(at - KERNEL, &filled.bytes)?;
    // It takes the first thread's stack from where the processor's state has the one for whoever comes from a
    // program.
    const FOR_PROGRAMS: u64 = 4;
    let state = begins.task.1.base - KERNEL;
    space.change(state + FOR_PROGRAMS, &idle.to_le_bytes())?;
    // Beside the processor's tables it finds this structure again, and the stack.
    let area = symbols.layout("_KPROCESSOR_DESCRIPTOR_AREA")?;
    let begin = begins.gates.base - area.field("Idt")? as u64 - KERNEL;
    for (field, word) in [("KernelGsBase", at), ("IdleStack", idle)] {
        if let Some(place) = area.fields.get(field) {
            space.change(begin + *place as u64, &word.to_le_bytes())?;
        }
    }
    Ok((at, inner))
}

/// The addresses in the structure at `block`, in its extension and in what is inside both that lead nowhere
/// now, by the names of their fields.
pub fn empty(symbols: &Symbols, read: &dyn Fn(u64) -> Option<u64>, block: u64) -> Vec<String> {
    let Ok(more) = symbols.layout("_LOADER_PARAMETER_BLOCK") else {
        return Vec::new();
    };
    let more = more.field("Extension").ok();
    let more = more.and_then(|at| read(block + at as u64)).unwrap_or(0);
    let mut found = Vec::new();
    for (name, before, from) in [
        ("_LOADER_PARAMETER_BLOCK", "", block),
        ("_LOADER_PARAMETER_EXTENSION", "Extension.", more),
    ] {
        let mut addresses = symbols.addresses(name);
        addresses.retain(|(_, at)| from != 0 && read(from + *at as u64) == Some(0));
        found.extend((addresses.into_iter()).map(|(name, _)| format!("{before}{name}")));
    }
    found
}

/// Says of an entry that the image is there for another one that asked for it. The older headers call it
/// `LDRP_DRIVER_DEPENDENT_DLL`.
///
/// The kernel calls the function `DllInitialize` of such ones before it begins the drivers that asked for them, and
/// without that call a library of drivers has nothing set up when the first of them calls it.
const ASKED_FOR: u32 = 0x0400_0000;

/// Says of an entry whose image is not to run unchecked that its signature was looked at, and is right. The older headers
/// call it `LDRP_IMAGE_INTEGRITY_FORCED`. Some of the kernel's functions are only for the code of such images.
const CHECKED: u32 = 0x20;

/// How much longer an entry of the loader's is than the kernel's own, `_KLDR_DATA_TABLE_ENTRY`, which it begins with.
/// The kernel's symbols do not tell of it. The header `arc.h` of the driver kits of Windows 10 did, as
/// `_BLDR_DATA_TABLE_ENTRY`: who signed the image and its hash, and flags at the end, `0x48` bytes in all. It has grown
/// since, and how long it is now is not known: this is longer than what the kernel (26H2) was seen to read. All but the
/// flags is zero.
const OF_THE_LOADER: usize = 0xE0;
/// Where those flags are in that: the kernel (26H2) was seen to read them at `0x11C` of the entry.
const FLAGS_OF_THE_LOADER: usize = 0x7C;
/// A driver of the list for it asked for the image, or something that such a driver asked for. These are begun before
/// the others, and their libraries before them: `BLDR_FLAGS_CORE_DRIVER_DEPENDENT_DLL`, and
/// `BLDR_FLAGS_CORE_EXTENSION_DEPENDENT_DLL`.
const ASKED_FOR_BY: [(List, u32); 2] = [(List::Core, 1), (List::CoreExtensions, 2)];

/// The entries of the libraries, each at the place its part of the list is.
fn libraries(space: &mut Space<'_>, symbols: &Symbols, given: &Given<'_>) -> Result<Vec<u64>> {
    let layout = symbols.layout("_KLDR_DATA_TABLE_ENTRY")?;
    let link = layout.field("InLoadOrderLinks")? as u64;
    let mut parts = Vec::new();
    let asked_for = ASKED_FOR_BY.map(|(list, flag)| {
        let drivers = given.drivers.iter().filter(|(one, _)| one.list == list);
        let drivers: Vec<usize> = drivers.map(|(_, index)| *index).collect();
        (given.linked.asked_by(&drivers), flag)
    });
    for (index, library) in given.linked.libraries.iter().enumerate() {
        let wide = |text: &str| -> Vec<u8> {
            let units = text.encode_utf16().chain([0]);
            units.flat_map(u16::to_le_bytes).collect()
        };
        let path = wide(&format!(r"\SystemRoot\{}", library.path));
        let at = space.give(&path, Holds::Heap)?;
        let mut entry = Filled::new(&layout);
        entry.word("DllBase", library.base)?;
        entry.word("EntryPoint", library.entry)?;
        entry.number("SizeOfImage", library.len)?;
        // Without the zero at its end.
        entry.text("FullDllName", (path.len() - 2, at))?;
        let name = library.path.rsplit('\\').next().unwrap_or_default();
        let name = name.encode_utf16().count() * 2;
        let name = (name, at + (path.len() - 2 - name) as u64);
        entry.text("BaseDllName", name)?;
        entry.put("LoadCount", &1u16.to_le_bytes())?;
        let mut told = 0;
        if library.is_asked_for {
            told |= ASKED_FOR;
        }
        if library.asks_for_check && library.is_checked {
            told |= CHECKED;
        }
        entry.number("Flags", told)?;
        let by = asked_for.iter().filter(|(those, _)| those.contains(&index));
        let flags = by.fold(0, |flags, (_, flag)| flags | flag);
        let mut bytes = entry.bytes;
        let more = bytes.len();
        bytes.resize(more + OF_THE_LOADER, 0);
        bytes[more + FLAGS_OF_THE_LOADER..][..4].copy_from_slice(&u32::to_le_bytes(flags));
        parts.push(space.give(&bytes, Holds::Heap)? + link);
    }
    Ok(parts)
}

/// The entries of the stretches of memory.
fn memory(space: &mut Space<'_>, symbols: &Symbols) -> Result<Vec<u64>> {
    let layout = symbols.layout("_MEMORY_ALLOCATION_DESCRIPTOR")?;
    let link = layout.field("ListEntry")? as u64;
    let numbers = symbols.numbers("_TYPE_OF_MEMORY")?;
    let kinds: Vec<(Holds, u32)> = (Holds::ALL.into_iter())
        .map(|holds| Ok((holds, numbers.field(holds.name())? as u32)))
        .collect::<Result<_>>()?;
    let len = (layout.len as u64).next_multiple_of(16);
    // The entries are a stretch as well, and so may be a table that leads to them, so there is room for
    // more than there are now.
    let most = space.stretches().len() as u64 + 8;
    let room = space.give(&vec![0; (most * len) as usize], Holds::Heap)?;
    let all = space.stretches();
    if all.len() as u64 > most {
        return Err("the guest's memory is in too many stretches".to_owned());
    }
    let mut parts = Vec::new();
    for (index, stretch) in (0..).zip(&all) {
        let mut entry = Filled::new(&layout);
        let kind = kinds.iter().find(|(holds, _)| *holds == stretch.holds);
        entry.number("MemoryType", kind.map_or(0, |(_, number)| *number))?;
        entry.word("BasePage", stretch.at / PAGE)?;
        entry.word("PageCount", stretch.len / PAGE)?;
        let at = room + index * len;
        space.change(at - KERNEL, &entry.bytes)?;
        parts.push(at + link);
    }
    Ok(parts)
}
