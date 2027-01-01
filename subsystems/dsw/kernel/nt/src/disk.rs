//! The guest's system disk, as far as a start has to do with it: our driver among those that begin with the kernel, what
//! the settings say of it, and what the driver asks the kernel's process for.
//!
//! The driver is an ordinary one of Windows' own storage (a miniport of Storport), in `guest/disk`. It has no hardware
//! and asks by one instruction for each request, which comes back when the request is done. What is read goes where the
//! guest's tables say, page by page, so whole pages may later be shown there instead of copied.

use crate::hive::Hive;
use crate::settings::{self, Settings, BYTES, EXPANDING_TEXT, TEXTS};
use crate::whole;
use crate::zone::Zone;
use dsx_memory::Pool;
use std::collections::VecDeque;

/// The port that the driver asks by, which no device ever had.
pub const PORT: u16 = 0xE6;

// What it asks, in the first register of a function. Behind that are a place on the disk, a length, and an address.
const ABOUT: u64 = 0;
const READ: u64 = 1;
const WRITE: u64 = 2;
const KEEP: u64 = 3;
const FORGET: u64 = 4;
/// What is answered for one that was not done.
const WRONG: u32 = 1;
/// How much is copied in one go.
const PART: u64 = 64 << 10;

const SERVICE: &str = "dswdisk";
/// The service of the file system that is on the disk.
pub const FILE_SYSTEM: &str = "Ntfs";
/// Its file below the folder of the system.
pub const PATH: &str = r"System32\drivers\dswdisk.sys";

/// A disk that a guest starts from.
pub trait Disk {
    /// How many bytes it has.
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What tells it from others, as its list of partitions has it.
    fn id(&self) -> [u8; 16];

    fn read(&self, at: u64, into: &mut [u8]) -> std::io::Result<()>;

    fn write(&self, at: u64, bytes: &[u8]) -> std::io::Result<()>;

    /// Has all that was written until now be there after whatever happens to the host.
    fn keep(&self) -> std::io::Result<()>;

    /// Nobody needs these bytes any more. They read as zeros from then on.
    fn forget(&self, at: u64, len: u64) -> std::io::Result<()>;

    /// The settings of the system that is on the disk, as whoever used it last left them. `None` where the disk has none.
    fn settings(&self) -> Option<Result<Vec<u8>, String>> {
        None
    }

    /// What is at `at`, in words for whoever looks into a start.
    fn tells(&self, at: u64) -> String {
        let _ = at;
        String::new()
    }
}

/// The disk of a start, and the drivers that are this project's own: each with its path below the folder of the system.
#[derive(Clone, Copy)]
pub struct Own<'a> {
    pub disk: &'a dyn Disk,
    pub drivers: &'a [(&'a str, &'a [u8])],
}

/// How often the disk was asked, and for how much.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    pub reads: u64,
    pub bytes: u64,
    pub writes: u64,
    pub written: u64,
    /// How often all was to be kept.
    pub kept: u64,
    /// Where the last reads and writes were, how long, and which of the two each was.
    pub last: VecDeque<(u64, u64, bool)>,
}

/// How many of them are kept.
const LAST: usize = 64;

/// Does what the driver asks in `given`, for a processor whose tables are at `tables`. What it is answered, and 0 when it
/// was done. An error is for whoever runs the kernel to tell.
pub fn answer(
    disk: &dyn Disk,
    memory: &Pool,
    tables: u64,
    given: [u64; 4],
    counts: &mut Counts,
) -> (u32, Option<String>) {
    let [what, at, len, into] = given;
    let put = |address: u64, bytes: &[u8]| {
        let done = crate::space::write(memory, tables, address, bytes);
        done.ok_or_else(|| format!("the disk's driver has nothing at {address:#x}"))
    };
    let done = match what {
        ABOUT => {
            let about = [&disk.len().to_le_bytes()[..], &disk.id()].concat();
            match len == about.len() as u64 {
                true => put(into, &about),
                false => Err(format!("the disk's driver asks for {len} bytes about it")),
            }
        }
        READ => {
            counts.reads += 1;
            counts.bytes += len;
            counts.last.truncate(LAST - 1);
            counts.last.push_front((at, len, false));
            let mut part = vec![0; len.min(PART) as usize];
            (0..len.div_ceil(PART)).try_for_each(|index| {
                let from = index * PART;
                let part = &mut part[..(len - from).min(PART) as usize];
                let read = disk.read(at.saturating_add(from), part);
                read.map_err(|why| format!("reading the disk at {at:#x}: {why}"))?;
                put(into.wrapping_add(from), part)
            })
        }
        WRITE => {
            counts.writes += 1;
            counts.written += len;
            counts.last.truncate(LAST - 1);
            counts.last.push_front((at, len, true));
            let mut part = vec![0; len.min(PART) as usize];
            (0..len.div_ceil(PART)).try_for_each(|index| {
                let from = index * PART;
                let part = &mut part[..(len - from).min(PART) as usize];
                let address = into.wrapping_add(from);
                let read = crate::space::read_all(memory, tables, address, part);
                read.ok_or_else(|| format!("the disk's driver has nothing at {address:#x}"))?;
                let written = disk.write(at.saturating_add(from), part);
                written.map_err(|why| format!("writing to the disk at {at:#x}: {why}"))
            })
        }
        KEEP => {
            counts.kept += 1;
            let kept = disk.keep();
            kept.map_err(|why| format!("keeping what is on the disk: {why}"))
        }
        FORGET => {
            let done = disk.forget(at, len);
            done.map_err(|why| format!("forgetting a part of the disk at {at:#x}: {why}"))
        }
        what => Err(format!("the disk's driver asks for {what}")),
    };
    match done {
        Ok(()) => (0, None),
        Err(why) => (WRONG, Some(why)),
    }
}

/// Which of our drivers have their files on the disk of the guest, beside that of the disk itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct OnDisk {
    pub has_screen: bool,
    pub has_input: bool,
}

/// The settings `file` of a new system for a guest that starts from our disk. Its other drivers
/// of ours are those of `own` whose files are on the disk.
pub fn for_a_start(file: &[u8], own: OnDisk) -> Result<Vec<u8>, String> {
    let hive = Hive::read(file)?;
    let set = current(&hive)?;
    let mut more = Settings::default();
    add_to_system(&mut more, &set);
    if own.has_screen {
        crate::screen::add_to_system(&mut more, &set);
    }
    if own.has_input {
        crate::input::add_to_system(&mut more, &set);
    }
    // There is no file for what has no room in memory: the guest's memory is the host's own, which has one already.
    // A user who wants none says it so too.
    let memory = more.key(&format!(r"{set}\Control\Session Manager\Memory Management"));
    memory.set("PagingFiles", TEXTS, vec![0; 2]);
    // Who starts it says which one it is, each time.
    Zone::default().put(&mut more, &set);
    named(&hive, &mut more, &set);
    first_start(&hive, &mut more, &set);
    settings::with(file, &more)
}

/// The settings `file` of a new system's programs, for a guest whose memory is the host's: the host compresses what is not
/// in use, and the guest would only do so once more. These are what Windows writes down when it is told to stop with it.
pub fn programs_for_a_start(file: &[u8]) -> Result<Vec<u8>, String> {
    const COMPRESSES: u32 = 0x200;
    let mut more = Settings::default();
    let key = more.key(r"Microsoft\Windows NT\CurrentVersion\Superfetch");
    key.number("AdminEnable", 0);
    key.number("AdminDisable", COMPRESSES);
    settings::with(file, &more)
}

/// Has the network know the computer by the name that it has. An installer writes it down for both.
fn named(hive: &Hive<'_>, more: &mut Settings, set: &str) {
    let name = hive.key(&format!(r"{set}\Control\ComputerName\ComputerName"));
    let Some(name) = name.and_then(|key| key.text("ComputerName")) else {
        return;
    };
    let network = more.key(&format!(r"{set}\Services\Tcpip\Parameters"));
    for one in ["Hostname", "NV Hostname"] {
        network.text(one, &name);
    }
}

/// The settings `file` with the drivers that are in folders of their own where the settings `own` have them.
pub fn with_drivers_of(file: &[u8], own: &[u8]) -> Result<Vec<u8>, String> {
    const FOLDERS: &str = r"\driverstore\filerepository\";
    const PLACE: &str = "ImagePath";
    let (hive, own) = (Hive::read(file)?, Hive::read(own)?);
    let services = |hive: &Hive<'_>| -> Result<Vec<(String, String)>, String> {
        let all = hive.key(&format!(r"{}\Services", current(hive)?));
        let all = all
            .and_then(|all| all.keys())
            .unwrap_or_default()
            .into_iter();
        let places = all.filter_map(|one| Some((one.name(), one.text(PLACE)?)));
        let places = places.filter(|(_, place)| place.to_lowercase().contains(FOLDERS));
        Ok(places.collect())
    };
    let own = services(&own)?;
    let mut more = Settings::default();
    let set = current(&hive)?;
    for (service, _) in services(&hive)? {
        let same = own
            .iter()
            .find(|(one, _)| one.eq_ignore_ascii_case(&service));
        if let Some((_, place)) = same {
            let service = more.key(&format!(r"{set}\Services\{service}"));
            service.set(PLACE, EXPANDING_TEXT, settings::wide(place));
        }
    }
    settings::with(file, &more)
}

/// Has the settings `file` of an image name files on the disk that a guest has. The maker put its image together on a disk
/// with a letter of its own, and an installer writes the right one in its place. Half of all classes are named by it.
/// Only texts are looked at: a number may have the same bytes.
pub fn on_the_guests_disk(file: &mut [u8]) -> Result<(), String> {
    const THEIRS: u8 = b'X';
    const GUESTS: u8 = b'C';
    let is_theirs = |byte: u8| byte.eq_ignore_ascii_case(&THEIRS);
    let is_letter = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_alphanumeric);
    for text in whole::texts(file)? {
        let bytes = &mut file[text.at..text.at + text.len];
        // How long a letter is, and what is behind the one of the disk.
        let (step, behind) = match text.is_wide {
            true => (2, &b"\0:\0\\\0"[..]),
            false => (1, &b":\\"[..]),
        };
        for at in (0..bytes.len()).step_by(step) {
            let before = at.checked_sub(step).and_then(|at| bytes.get(at));
            let is_disk = bytes[at + 1..].starts_with(behind) && !is_letter(before);
            if is_theirs(bytes[at]) && is_disk {
                bytes[at] = GUESTS;
            }
        }
    }
    Ok(())
}

/// The settings `file` of the programs, in which the libraries that are there side by side are of the versions in `own`.
/// `below` is the key where both say it.
pub fn with_versions_of(file: &[u8], own: &[u8], below: &str) -> Result<Vec<u8>, String> {
    let (hive, own) = (Hive::read(file)?, Hive::read(own)?);
    let mut more = Settings::default();
    let parts = own.key(below).and_then(|key| key.keys());
    for part in parts.unwrap_or_default() {
        for first in part.keys().unwrap_or_default() {
            let path = format!(r"{below}\{}\{}", part.name(), first.name());
            let values = first.values().unwrap_or_default();
            let into = more.key(&path);
            let had = hive.key(&path).and_then(|key| key.values());
            // Those that are not here are not to be looked for.
            for (name, ..) in had.unwrap_or_default() {
                if !values.iter().any(|(own, ..)| own == &name) {
                    into.without(&name);
                }
            }
            for (name, kind, bytes) in values {
                into.set(&name, kind, bytes);
            }
        }
    }
    settings::with(file, &more)
}

/// What ends the first start: it is no installer any more, and the next start is an ordinary one. The programs are the
/// system's own. Windows starts anew when this has ended. The second is done only after the first, so a start that is
/// broken off in between ends as a first one again.
///
/// Before that it says which workgroup the computer is in ([`first_file`]). What came of it is in a file beside that one,
/// and a computer that is in none still starts.
const END_OF_FIRST: &str = concat!(
    r"cmd /d /c reg import C:\Windows\Setup\DSW\first.reg >C:\Windows\Setup\DSW\first.log 2>&1",
    r"&reg add HKLM\SYSTEM\Setup /v SystemSetupInProgress /t REG_DWORD /d 0 /f",
    r"&&reg add HKLM\SYSTEM\Setup /v SetupType /t REG_DWORD /d 0 /f"
);

/// Where the file of the first start is, below the top of the disk.
pub const FIRST_FILE: &str = r"Windows\Setup\DSW\first.reg";

/// What the first start adds to the settings once Windows made its own secrets: the workgroup of the computer.
///
/// Windows makes the domain of its own accounts itself, and only its installer says what the computer is a member of. A
/// computer that is a member of nothing at all logs nobody on, since there is no domain. The name is the one that every
/// computer gets whose user gives no other. It is written down as the name of the computer's own domain is there: how long
/// it is, how much room it has, where it begins, and the name. A workgroup has no identity, unlike a domain.
pub fn first_file() -> Vec<u8> {
    const WORKGROUP: &str = "WORKGROUP";
    let name = settings::wide(WORKGROUP);
    let room = name.len() as u16;
    let lens = [room - 2, room].map(u16::to_le_bytes).concat();
    let bytes = [&lens[..], &8u32.to_le_bytes(), &name].concat();
    let bytes: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let text = format!(
        "\u{FEFF}Windows Registry Editor Version 5.00\r\n\r\n\
         [HKEY_LOCAL_MACHINE\\SECURITY\\Policy\\PolPrDmN]\r\n@=hex(0):{}\r\n\r\n\
         [HKEY_LOCAL_MACHINE\\SECURITY\\Policy\\PolPrDmS]\r\n@=hex(0):\r\n",
        bytes.join(",")
    );
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Whether the next start with the settings `file` is the first one still.
pub fn is_first_start(file: &[u8]) -> Result<bool, String> {
    let hive = Hive::read(file)?;
    let kind = hive
        .key("Setup")
        .and_then(|setup| setup.number("SetupType"));
    Ok(kind.unwrap_or(0) != 0)
}

/// Has the first start make what each computer has of its own, and nothing else of an installer, which would ask its
/// user for what DSW knows.
///
/// A new system has no accounts and no secrets: the files for them are empty in the maker's image. Windows fills them
/// itself, with an identity that no other computer has, but only while the settings say that it is being installed. The
/// maker's own small system, which its installer runs in, starts in the same way and from the same empty files.
fn first_start(hive: &Hive<'_>, more: &mut Settings, set: &str) {
    const SETUP: &str = "Setup";
    const NUMBERS: [(&str, u32); 5] = [
        ("OOBEInProgress", 0),
        ("RestartSetup", 0),
        ("SetupPhase", 0),
        // A program is run before anybody can log on, and the computer is started anew behind it.
        ("SetupType", 1),
        ("SystemSetupInProgress", 1),
    ];
    let setup = more.key(SETUP);
    for (name, number) in NUMBERS {
        setup.number(name, number);
    }
    setup.text("CmdLine", END_OF_FIRST);
    // An image that was made to be copied says that a copy is to be made one of its own first, by a program of the
    // maker's. This system is new, and has nothing of another computer.
    const COPIED: &str = "Respecialize";
    if (hive.key(SETUP)).is_some_and(|key| key.number(COPIED).is_some()) {
        setup.number(COPIED, 0);
    }
    // What would be done before any program: it gives a copy of an installed system another identity, and this one has
    // none yet.
    const FIRST: &str = "SETUPEXECUTE";
    let sessions = format!(r"{set}\Control\Session Manager");
    let has_first = hive.key(&sessions).is_some_and(|key| {
        let values = key.values().unwrap_or_default();
        values
            .iter()
            .any(|(name, ..)| name.eq_ignore_ascii_case(FIRST))
    });
    if has_first {
        more.key(&sessions).set(FIRST, TEXTS, vec![0; 2]);
    }
}

/// The path of the set of settings that holds.
pub fn current(settings: &Hive<'_>) -> Result<String, String> {
    let set = (settings.key("Select"))
        .and_then(|select| select.number("Current"))
        .ok_or("the settings do not say which set of them holds")?;
    Ok(format!("ControlSet{set:03}"))
}

/// Adds the driver to the settings of a system: as a service that begins with the kernel, as a package of drivers, by
/// which the kernel finds the driver of a device, and the device itself, which nothing else tells of. `set` is the path of
/// the set of settings that holds.
pub fn add_to_system(all: &mut Settings, set: &str) {
    /// The kind of device: what a disk is connected to.
    const CLASS: &str = "{4d36e97b-e325-11ce-bfc1-08002be10318}";
    const CLASS_BYTES: [u8; 16] = [
        0x7B, 0xE9, 0x36, 0x4D, 0x25, 0xE3, 0xCE, 0x11, 0xBF, 0xC1, 0x08, 0x00, 0x2B, 0xE1, 0x03,
        0x18,
    ];
    const FILE: &str = "dswdisk.inf";
    const PACKAGE: &str = "dswdisk.inf_amd64_0000000000000001";
    const CONFIGURATION: &str = "DSWDisk";
    const DEVICE: &str = "DSWDISK";
    /// 28 December 2026, as the system counts time, and version 0.0.1.0.
    const DATE: u64 = 134_428_896_000_000_000;
    const VERSION: u64 = 1 << 16;

    let texts = |some: &[&str]| -> Vec<u8> {
        let units = some.iter().flat_map(|one| one.encode_utf16().chain([0]));
        units.chain([0]).flat_map(u16::to_le_bytes).collect()
    };
    let service = all.key(&format!(r"{set}\Services\{SERVICE}"));
    service.text("ImagePath", PATH);
    service.text("Group", "SCSI Miniport");
    service.text("DisplayName", "System disk of DSW");
    // A driver of a device, which begins with the kernel, and without which nothing is to start.
    for (name, number) in [("Type", 1), ("Start", 0), ("ErrorControl", 3)] {
        service.number(name, number);
    }
    service.set("Owners", TEXTS, texts(&[FILE]));
    /// What says of the driver that it is one of Storport's, for a device that is on no bus, and of its disk that it is
    /// nothing one can touch.
    fn parameters(all: &mut Settings) {
        const VIRTUAL: u32 = 0xE;
        all.number("BusType", VIRTUAL);
        all.key("PnpInterface").number("0", 1);
    }
    parameters(service.key("Parameters"));

    let drivers = all.key("DriverDatabase");
    // For a device that has exactly this name.
    let device = drivers.key(&format!(r"DeviceIds\Root\{DEVICE}"));
    device.set(FILE, BYTES, vec![1, 0xFF, 0, 0]);
    let class = drivers.key(&format!(r"DeviceIds\{CLASS}"));
    class.set(FILE, 0, Vec::new());
    let file = drivers.key(&format!(r"DriverInfFiles\{FILE}"));
    file.set("", TEXTS, texts(&[PACKAGE]));
    file.text("Active", PACKAGE);
    file.set("Configurations", TEXTS, texts(&[CONFIGURATION]));
    let package = drivers.key(&format!(r"DriverPackages\{PACKAGE}"));
    let mut version = vec![0xFF, 0xFF, 9, 0, 0, 0, 0, 0];
    version.extend(CLASS_BYTES);
    version.extend(DATE.to_le_bytes());
    version.extend(VERSION.to_le_bytes());
    package.set("Version", BYTES, version);
    package.text("", FILE);
    package.text("Provider", "Thisisthepy");
    // Somebody signed it whom the system does not know: neither its maker nor one that it asked to look at drivers.
    package.number("SignerScore", 0x0F00_0000);
    package.number("StatusFlags", 0x12);
    let descriptor = package.key(&format!(r"Descriptors\Root\{DEVICE}"));
    descriptor.text("Configuration", CONFIGURATION);
    descriptor.text("Manufacturer", "Thisisthepy");
    descriptor.text("Description", "System disk of DSW");
    let configuration = package.key(&format!(r"Configurations\{CONFIGURATION}"));
    configuration.text("Service", SERVICE);
    configuration.number("ConfigScope", 0xF7F);
    configuration.number("ConfigFlags", 0);
    parameters(configuration.key(&format!(r"Services\{SERVICE}\Parameters")));

    // As the system's maker leaves the devices that nothing finds, for the kernel to set up at the first start.
    const TO_BE_SET_UP: u32 = 0x20;
    let device = all.key(&format!(r"{set}\Enum\ROOT\{DEVICE}\0000"));
    device.set("HardwareID", TEXTS, texts(&[&format!(r"ROOT\{DEVICE}")]));
    device.number("ConfigFlags", TO_BE_SET_UP);
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A disk whose bytes tell where they are, but for those that were written.
    pub struct Counted(pub u64, pub RefCell<HashMap<u64, u8>>);

    impl Counted {
        pub fn new(len: u64) -> Counted {
            Counted(len, RefCell::default())
        }
    }

    impl Disk for Counted {
        fn len(&self) -> u64 {
            self.0
        }

        fn id(&self) -> [u8; 16] {
            *b"a disk of tests!"
        }

        fn read(&self, at: u64, into: &mut [u8]) -> std::io::Result<()> {
            if at + into.len() as u64 > self.0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            for (index, into) in into.iter_mut().enumerate() {
                *into = ((at + index as u64) / 512) as u8;
            }
            let written = self.1.borrow();
            for (index, into) in into.iter_mut().enumerate() {
                if let Some(byte) = written.get(&(at + index as u64)) {
                    *into = *byte;
                }
            }
            Ok(())
        }

        fn write(&self, at: u64, bytes: &[u8]) -> std::io::Result<()> {
            let all = (at..).zip(bytes.iter().copied());
            self.1.borrow_mut().extend(all);
            Ok(())
        }

        fn keep(&self) -> std::io::Result<()> {
            Ok(())
        }

        fn forget(&self, at: u64, len: u64) -> std::io::Result<()> {
            self.write(at, &vec![0; len as usize])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::{first, List};
    use crate::made;

    #[test]
    fn w_fr8_a_driver_in_a_folder_of_its_own_is_where_this_computer_has_it() {
        let system = |folder: &str| {
            let mut all = Settings::default();
            all.key("Select").number("Current", 1);
            let place = format!(r"\SystemRoot\System32\DriverStore\FileRepository\{folder}\a.sys");
            for (service, place) in [("A", &*place), ("B", r"System32\drivers\b.sys")] {
                let service = all.key(&format!(r"ControlSet001\Services\{service}"));
                service.set("ImagePath", EXPANDING_TEXT, settings::wide(place));
                service.number("Start", 1);
            }
            all.file("SYSTEM")
        };
        let both = with_drivers_of(&system("a.inf_1"), &system("a.inf_2")).unwrap();
        let both = Hive::read(&both).unwrap();
        let place = |service: &str| {
            let service = both
                .key(&format!(r"ControlSet001\Services\{service}"))
                .unwrap();
            assert_eq!(service.number("Start"), Some(1));
            service.text("ImagePath").unwrap()
        };
        assert!(place("A").ends_with(r"\a.inf_2\a.sys"));
        assert_eq!(place("B"), r"System32\drivers\b.sys");
    }

    #[test]
    fn w_fr8_the_settings_of_an_image_name_the_disk_of_the_guest() {
        let mut all = Settings::default();
        let key = all.key("A");
        key.text("", r"X:\Windows\a.dll");
        key.text(r"x:\b", r#""x:\c" /d @X:\e,-1"#);
        key.text("Other", r"D:\f FOX:\g");
        // A number, and letters of another language, that have the same bytes.
        key.number("Number", u32::from_le_bytes(*b"X:\\\x03"));
        key.text("Letters", "\u{3A58}\u{5C}");
        let mut file = all.file("SOFTWARE");
        on_the_guests_disk(&mut file).unwrap();
        let hive = Hive::read(&file).unwrap();
        let key = hive.key("A").unwrap();
        assert_eq!(key.text("").unwrap(), r"C:\Windows\a.dll");
        assert_eq!(key.text(r"C:\b").unwrap(), r#""C:\c" /d @C:\e,-1"#);
        assert_eq!(key.text("Other").unwrap(), r"D:\f FOX:\g");
        assert_eq!(key.number("Number"), Some(0x035C_3A58));
        assert_eq!(key.text("Letters").unwrap(), "\u{3A58}\u{5C}");
    }

    #[test]
    fn w_fr8_the_libraries_that_an_image_names_are_of_the_versions_that_are_here() {
        const BELOW: &str = r"A\Winners";
        let file = |version: &str, other: &str| {
            let mut all = Settings::default();
            for (part, version) in [("controls", version), (other, "1.0.0.1")] {
                let key = all.key(&format!(r"{BELOW}\{part}\6.0"));
                key.text("", version);
                key.set(version, BYTES, vec![1]);
            }
            all.file("SOFTWARE")
        };
        let both = with_versions_of(&file("6.0.0.1", "x"), &file("6.0.0.2", "y"), BELOW).unwrap();
        let both = Hive::read(&both).unwrap();
        let versions = |part: &str| -> Vec<String> {
            let key = both.key(&format!(r"{BELOW}\{part}\6.0")).unwrap();
            let values = key.values().unwrap().into_iter();
            let mut names: Vec<_> = values.map(|(name, ..)| name).collect();
            names.sort();
            assert_eq!(key.text("").as_ref(), names.get(1));
            names
        };
        assert_eq!(versions("controls"), ["", "6.0.0.2"]);
        assert_eq!(versions("x"), ["", "1.0.0.1"]);
        assert_eq!(versions("y"), ["", "1.0.0.1"]);
    }

    #[test]
    fn w_fr4_a_new_system_is_in_the_workgroup_that_every_computer_begins_in() {
        let file = first_file();
        let units: Vec<u16> = file
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect();
        let text = String::from_utf16(&units).unwrap();
        let mut lines = text.lines();
        let first = lines.next();
        assert_eq!(first, Some("\u{FEFF}Windows Registry Editor Version 5.00"));
        // As the domain of the computer's own accounts is there: `10 00 12 00 08 00 00 00` before eight letters.
        let name = lines.find(|line| line.starts_with("@=")).unwrap();
        let expected = "@=hex(0):12,00,14,00,08,00,00,00,57,00,4f,00,52,00,4b,00,47,00,52,00,4f,00,55,00,50,00,00,00";
        assert_eq!(name, expected);
        assert_eq!(lines.next_back(), Some("@=hex(0):"));
        let (_, file) = FIRST_FILE.split_once('\\').unwrap();
        assert!(END_OF_FIRST.contains(&format!(r"reg import C:\Windows\{file} >")));
    }

    #[test]
    fn w_fr9_the_guest_does_not_compress_the_memory_that_the_host_does() {
        let file = programs_for_a_start(&Settings::default().file("SOFTWARE")).unwrap();
        whole::check(&file).unwrap();
        let hive = Hive::read(&file).unwrap();
        let key = hive.key(r"Microsoft\Windows NT\CurrentVersion\Superfetch");
        let key = key.unwrap();
        assert_eq!(key.number("AdminEnable"), Some(0));
        assert_eq!(key.number("AdminDisable"), Some(0x200));
    }

    #[test]
    fn w_fr8_the_disks_driver_begins_with_the_kernel_by_the_settings() {
        let all = OnDisk {
            has_screen: true,
            has_input: true,
        };
        let system = for_a_start(&made::system(), all).unwrap();
        let hive = Hive::read(&system).unwrap();
        let drivers = first(&hive, "ControlSet001", None);
        let paths: Vec<_> = drivers.iter().map(|one| &*one.path).collect();
        assert_eq!(paths, [PATH]);
        assert!(drivers.iter().all(|one| one.list == List::Boot));
        assert!(drivers[0].is_critical);
        // The others come with their devices, from the disk, and only where their files are.
        let without = for_a_start(&made::system(), OnDisk::default()).unwrap();
        let without = Hive::read(&without).unwrap();
        for name in ["dswscreen", "dswinput"] {
            let service = format!(r"ControlSet001\Services\{name}");
            let found = hive.key(&service).unwrap();
            assert_eq!(found.number("Start"), Some(3), "{name}");
            assert!(without.key(&service).is_none(), "{name}");
        }
        assert!(is_first_start(&system).unwrap());
        assert!(!is_first_start(&made::system()).unwrap());
        // Windows makes the accounts and the secrets itself while it is being installed, and that has an end.
        let setup = hive.key("Setup").unwrap();
        for name in ["SetupType", "SystemSetupInProgress"] {
            assert_eq!(setup.number(name), Some(1));
        }
        assert_eq!(setup.number("OOBEInProgress"), Some(0));
        assert_eq!(setup.number("Respecialize"), None);
        let parameters = r"ControlSet001\Services\Tcpip\Parameters";
        assert!(hive.key(parameters).is_none());
        let mut has_name = Settings::default();
        let key = has_name.key(r"ControlSet001\Control\ComputerName\ComputerName");
        key.text("ComputerName", "GUEST");
        let has_name = settings::with(&made::system(), &has_name).unwrap();
        let has_name = for_a_start(&has_name, OnDisk::default()).unwrap();
        let key = Hive::read(&has_name).unwrap().key(parameters).unwrap();
        for one in ["Hostname", "NV Hostname"] {
            assert_eq!(key.text(one).as_deref(), Some("GUEST"));
        }
        let mut copied = Settings::default();
        copied.key("Setup").number("Respecialize", 1);
        let copied = settings::with(&made::system(), &copied).unwrap();
        let copied = for_a_start(&copied, OnDisk::default()).unwrap();
        let key = Hive::read(&copied).unwrap().key("Setup").unwrap();
        assert_eq!(key.number("Respecialize"), Some(0));
        let end = setup.text("CmdLine").unwrap();
        let ends = |name: &str| end.find(&format!(r"\Setup /v {name} /t REG_DWORD /d 0 /f"));
        assert!(ends("SystemSetupInProgress").unwrap() < ends("SetupType").unwrap());
        // As long as a path may be, which is what a program's name has room for in many places.
        assert!(end.len() < 260);
        // What was there is there still.
        assert_eq!(hive.key("Select").unwrap().number("Current"), Some(1));
        // The kernel goes from the device's name to the package, from there to the service, and finds it.
        let database = |path: &str| hive.key(&format!(r"DriverDatabase\{path}")).unwrap();
        let device = hive.key(r"ControlSet001\Enum\ROOT\DSWDISK\0000").unwrap();
        assert!(device
            .values()
            .unwrap()
            .iter()
            .any(|(name, ..)| name == "HardwareID"));
        let files = database(r"DeviceIds\Root\DSWDISK").values().unwrap();
        let file = &files[0].0;
        let package = database(&format!(r"DriverInfFiles\{file}"))
            .text("Active")
            .unwrap();
        let package = |path: &str| database(&format!(r"DriverPackages\{package}\{path}"));
        let configuration = package(r"Descriptors\Root\DSWDISK")
            .text("Configuration")
            .unwrap();
        let service = package(&format!(r"Configurations\{configuration}")).text("Service");
        assert_eq!(service, Some(drivers[0].service.clone()));
    }
}
