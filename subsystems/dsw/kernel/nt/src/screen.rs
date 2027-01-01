//! The guest's screen, as far as a start has to do with it: what the settings say of our display driver, and what the
//! driver tells the kernel's process.
//!
//! The driver is one of the kind that Windows has for a display without a processor for graphics, in `guest/screen`.
//! Windows draws the whole picture itself and hands it over with the parts of it that are new. The driver tells of them by
//! one instruction for all of them, and they are read here where they are, line by line, before it goes on. Nothing is
//! asked of the guest and nothing is copied while the picture stays as it is.

use crate::settings::{wide, Settings, TEXTS};
use dsx_memory::Pool;

/// The port that the driver tells by, which no device ever had.
pub const PORT: u16 = 0xE7;

// What it asks, in the first register of a function, with two numbers and an address behind that.
const ABOUT: u64 = 0;
const MODE: u64 = 1;
const SHOWN: u64 = 2;
const PARTS: u64 = 3;
const REFUSED: u64 = 4;
const STEP: u64 = 5;

/// How far the driver came, by the number that it tells of a step with.
const STEPS: [&str; 19] = [
    "it was loaded",
    "it told Windows what it can do",
    "Windows took the device for it",
    "it was given the device",
    "it started the device",
    "it stopped the device",
    // 1 when signatures are looked at, and 2 beside that when those for a test are taken.
    "Windows says how it looks at signatures",
    "it said which monitors there are",
    "it said whether the monitor is there",
    "it said what the monitor says of itself",
    "it said what the monitor can show",
    "it said whether what Windows wants can be shown",
    "it recommended what to show",
    "it said what can be shown",
    "Windows chose what is shown",
    "Windows has it show the picture or not",
    "Windows changed the way to the monitor",
    "Windows changed the power",
    "it got a picture",
];
/// What is answered for one that was not done.
const WRONG: u32 = 1;

/// How many bytes a point has: blue, green, red, and one that is nothing.
pub const POINT: usize = 4;
/// The most that a side of the screen has, so that no number of the driver's asks for more than that.
const LONGEST: u32 = 16384;
/// How many parts the driver tells of at once, and the length of what it tells them with.
const MOST: usize = 16;
const TOLD: usize = 16 + MOST * 16;

const SERVICE: &str = "dswscreen";
/// Its file below the folder of the system.
pub const PATH: &str = r"System32\drivers\dswscreen.sys";

/// Who gets the picture of a guest.
pub trait Screen {
    /// How many points it has, across and down.
    fn size(&self) -> (u32, u32);

    /// Pictures of this size come from here on, and with a width of 0 none.
    fn mode(&self, width: u32, height: u32);

    /// Whether the picture is to be seen.
    fn shown(&self, is_shown: bool);

    /// New points, from `left` on in the line `line`.
    fn points(&self, left: u32, line: u32, points: &[u8]);

    /// With what came until now the picture is whole.
    fn whole(&self);

    /// What the driver tells of itself, as it comes: each step of its start, and what came of it.
    fn tells(&self, what: &str) {
        let _ = what;
    }
}

/// Does what the driver asks in `given`, for a processor whose tables are at `tables`. What it is answered, and 0 when it
/// was done. An error is for whoever runs the kernel to tell.
pub fn answer(
    screen: &dyn Screen,
    memory: &Pool,
    tables: u64,
    given: [u64; 4],
) -> (u32, Option<String>) {
    let [what, one, other, address] = given;
    let done = match what {
        ABOUT => {
            let (width, height) = screen.size();
            let about = [width.to_le_bytes(), height.to_le_bytes()].concat();
            match other == about.len() as u64 {
                true => crate::space::write(memory, tables, address, &about)
                    .ok_or_else(|| format!("the screen's driver has nothing at {address:#x}")),
                false => Err(format!(
                    "the screen's driver asks for {other} bytes about it"
                )),
            }
        }
        MODE => match (u32::try_from(one), u32::try_from(other)) {
            (Ok(width), Ok(height)) if width <= LONGEST && height <= LONGEST => {
                screen.mode(width, height);
                Ok(())
            }
            _ => Err(format!("the screen's driver shows {one} by {other} points")),
        },
        SHOWN => {
            screen.shown(one != 0);
            Ok(())
        }
        PARTS => parts(screen, memory, tables, (address, other)).map(|()| {
            if one != 0 {
                screen.whole();
            }
        }),
        REFUSED => Err(format!(
            "Windows asked the screen's driver about {one}, which it has no answer to"
        )),
        STEP => match usize::try_from(one).ok().and_then(|one| STEPS.get(one)) {
            Some(step) => {
                let (status, more) = (other as u32, other >> 32);
                screen.tells(&format!("{step}: {status:#x} (with {more:#x})"));
                Ok(())
            }
            None => Err(format!("the screen's driver tells of a step {one}")),
        },
        what => Err(format!("the screen's driver asks for {what}")),
    };
    match done {
        Ok(()) => (0, None),
        Err(why) => (WRONG, Some(why)),
    }
}

/// Reads the new parts that the driver tells of in the `len` bytes at `address`.
fn parts(
    screen: &dyn Screen,
    memory: &Pool,
    tables: u64,
    (address, len): (u64, u64),
) -> Result<(), String> {
    let nothing = |at: u64| format!("the screen's driver has nothing at {at:#x}");
    if len != TOLD as u64 {
        return Err(format!("the screen's driver tells of parts in {len} bytes"));
    }
    let mut told = [0; TOLD];
    let read = |at: u64, into: &mut [u8]| {
        crate::space::read_all(memory, tables, at, into).ok_or_else(|| nothing(at))
    };
    read(address, &mut told)?;
    let word = |at: usize| u32::from_le_bytes([told[at], told[at + 1], told[at + 2], told[at + 3]]);
    let picture = u64::from(word(0)) | u64::from(word(4)) << 32;
    let (pitch, count) = (word(8), word(12) as usize);
    let mut line = Vec::new();
    for index in 0..count.min(MOST) {
        let side = |which: usize| word(16 + index * 16 + which * 4);
        let [left, top, right, bottom] = [0, 1, 2, 3].map(side);
        let is_one = left < right && right <= LONGEST && top < bottom && bottom <= LONGEST;
        if !is_one || right as usize * POINT > pitch as usize {
            return Err(format!(
                "the screen's driver tells of points from {left}, {top} to {right}, {bottom} in lines of {pitch} bytes"
            ));
        }
        line.resize((right - left) as usize * POINT, 0);
        for down in top..bottom {
            let at = u64::from(pitch) * u64::from(down) + u64::from(left) * POINT as u64;
            read(picture.wrapping_add(at), &mut line)?;
            screen.points(left, down, &line);
        }
    }
    Ok(())
}

/// Adds the driver to the settings of a system: as a service, whose file is on the disk of the guest, and the device
/// itself, which nothing else tells of. `set` is the path of the set of settings that holds.
///
/// The device is there as one that was set up before. The kernel sets up only as much of one as a start needs where
/// nobody it knows signed the driver, and a display is more: it has a class, a number of its own among the displays, and a
/// place that leads from that number to the driver. What these are the settings of the class say, in its `Configuration`.
pub fn add_to_system(all: &mut Settings, set: &str) {
    /// The kind of device: a display.
    const CLASS: &str = "{4d36e968-e325-11ce-bfc1-08002be10318}";
    const DEVICE: &str = "DSWSCREEN";
    /// The number of this driver's display among all that there are.
    const DISPLAY: &str = "{9D1C7E52-3B0F-4C86-A5E4-6F2D81B7C093}";
    /// It is on nothing that has other parts as well.
    const ALONE: &str = "{00000000-0000-0000-FFFF-FFFFFFFFFFFF}";
    const DESCRIPTION: &str = "Screen of DSW";
    const MAKER: &str = "Thisisthepy";
    /// How well it does for a display, where less is better: before the system's own, which is for any.
    const SCORE: u32 = 0xE6;

    let driver = format!(r"{CLASS}\0000");
    let hardware = format!(r"ROOT\{DEVICE}");
    let hardware = [wide(&hardware), vec![0; 2]].concat();

    let service = all.key(&format!(r"{set}\Services\{SERVICE}"));
    service.text("ImagePath", PATH);
    service.text("Group", "Video");
    service.text("DisplayName", DESCRIPTION);
    // A driver of a device, which Windows loads when it comes to the device. The system starts without it as well.
    for (name, number) in [("Type", 1), ("Start", 3), ("ErrorControl", 1)] {
        service.number(name, number);
    }
    let video = service.key("Video");
    video.text("DeviceDesc", DESCRIPTION);
    video.text("Service", SERVICE);
    video.text("VideoID", DISPLAY);
    video.number("FeatureScore", SCORE);

    let device = all.key(&format!(r"{set}\Enum\ROOT\{DEVICE}\0000"));
    device.set("HardwareID", TEXTS, hardware);
    for (name, text) in [
        ("ClassGUID", CLASS),
        ("ContainerID", ALONE),
        ("DeviceDesc", DESCRIPTION),
        ("Driver", &driver),
        ("Mfg", MAKER),
        ("Service", SERVICE),
    ] {
        device.text(name, text);
    }
    device.number("Capabilities", 0);
    device.number("ConfigFlags", 0);
    device.key("Device Parameters").text("VideoID", DISPLAY);

    let own = all.key(&format!(r"{set}\Control\Class\{driver}"));
    for (name, text) in [
        ("DriverDesc", DESCRIPTION),
        ("ProviderName", MAKER),
        ("DriverVersion", "0.0.1.0"),
        ("DriverDate", "12-28-2026"),
        ("MatchingDeviceId", r"root\dswscreen"),
    ] {
        own.text(name, text);
    }
    own.number("FeatureScore", SCORE);

    let video = all.key(&format!(r"{set}\Control\Video\{DISPLAY}\Video"));
    video.text("DeviceDesc", DESCRIPTION);
    video.text("Driver", &driver);
    video.text("Service", SERVICE);
    video.number("FeatureScore", SCORE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hive::Hive;
    use crate::space::{Holds, Space, KERNEL};
    use dsx_memory::{Access, PAGE};
    use std::cell::RefCell;

    #[derive(Default)]
    struct Told(RefCell<Vec<String>>);

    impl Screen for Told {
        fn size(&self) -> (u32, u32) {
            (640, 480)
        }

        fn mode(&self, width: u32, height: u32) {
            let told = format!("{width} by {height}");
            self.0.borrow_mut().push(told);
        }

        fn shown(&self, is_shown: bool) {
            self.0.borrow_mut().push(format!("shown {is_shown}"));
        }

        fn points(&self, left: u32, line: u32, points: &[u8]) {
            let told = format!("{left}, {line}: {points:?}");
            self.0.borrow_mut().push(told);
        }

        fn whole(&self) {
            self.0.borrow_mut().push("whole".to_owned());
        }

        fn tells(&self, what: &str) {
            self.0.borrow_mut().push(what.to_owned());
        }
    }

    #[test]
    fn w_fr5_the_new_parts_of_a_picture_are_read_where_they_are() {
        const LINE: u32 = 32;
        let memory = Pool::create(16 << 20).unwrap();
        let mut space = Space::new(&memory).unwrap();
        // Eight points across and four down, each with its number, behind the end of a page.
        let at = space.take(2 * PAGE, PAGE, Holds::Data).unwrap();
        let picture = at + PAGE - 40;
        let points: Vec<u8> = (0..32u32).flat_map(u32::to_le_bytes).collect();
        space.put(picture, &points).unwrap();
        let told_at = space.take(PAGE, PAGE, Holds::Data).unwrap();
        let mut told = (KERNEL + picture).to_le_bytes().to_vec();
        let sides = [2u32, 1, 4, 3, 7, 0, 8, 1];
        let words = [LINE, 2].into_iter().chain(sides);
        told.extend(words.flat_map(u32::to_le_bytes));
        told.resize(TOLD, 0);
        space.put(told_at, &told).unwrap();
        for (at, len) in [(at, 2 * PAGE), (told_at, PAGE)] {
            space.map(KERNEL + at, at, len, Access::READ_WRITE).unwrap();
        }
        let tables = space.top();
        let screen = Told::default();
        let ask = |given: [u64; 4]| answer(&screen, &memory, tables, given);
        let given = [PARTS, 1, TOLD as u64, KERNEL + told_at];
        assert_eq!(ask(given), (0, None));
        let point = |number: u8| [number, 0, 0, 0];
        let two = |first: u8| [point(first), point(first + 1)].concat();
        let expected = [
            format!("2, 1: {:?}", two(10)),
            format!("2, 2: {:?}", two(18)),
            format!("7, 0: {:?}", point(7)),
            "whole".to_owned(),
        ];
        assert_eq!(screen.0.take(), expected);
        // More of them are to come.
        assert_eq!(ask([PARTS, 0, TOLD as u64, KERNEL + told_at]).0, 0);
        assert_eq!(screen.0.take().len(), 3);

        assert_eq!(ask([MODE, 640, 480, 0]).0, 0);
        assert_eq!(ask([SHOWN, 1, 0, 0]).0, 0);
        assert_eq!(screen.0.take(), ["640 by 480", "shown true"]);
        assert_eq!(ask([STEP, 2, 7 << 32 | 0xC000_00BB, 0]).0, 0);
        let step = "Windows took the device for it: 0xc00000bb (with 0x7)";
        assert_eq!(screen.0.take(), [step]);
        assert_eq!(ask([ABOUT, 0, 8, KERNEL + told_at + 512]).0, 0);
        let mut about = [0; 8];
        memory.read(told_at + 512, &mut about).unwrap();
        assert_eq!(about, [128, 2, 0, 0, 224, 1, 0, 0]);
        // What is not so is told, and nothing is taken from it.
        for given in [
            [PARTS, 1, 8, KERNEL + told_at],
            [PARTS, 1, TOLD as u64, 0x1000],
            [MODE, 1 << 32, 1, 0],
            [MODE, 20_000, 1, 0],
            [ABOUT, 0, 4, KERNEL + told_at],
            [STEP, 19, 0, 0],
            [9, 0, 0, 0],
        ] {
            let (answer, why) = ask(given);
            assert_eq!((answer, why.is_some()), (WRONG, true), "{given:?}");
        }
        // Points behind the end of a line.
        let sides = [2u32, 1, 9, 3];
        let sides: Vec<u8> = sides.into_iter().flat_map(u32::to_le_bytes).collect();
        memory.write(told_at + 16, &sides).unwrap();
        assert_eq!(ask([PARTS, 1, TOLD as u64, KERNEL + told_at]).0, WRONG);
        assert!(screen.0.take().is_empty());
    }

    #[test]
    fn w_fr5_the_screens_device_leads_to_its_driver_and_its_number() {
        let mut all = Settings::default();
        add_to_system(&mut all, "ControlSet001");
        let file = all.file("SYSTEM");
        crate::whole::check(&file).unwrap();
        let hive = Hive::read(&file).unwrap();
        let key = |path: &str| hive.key(&format!(r"ControlSet001\{path}")).unwrap();
        let device = key(r"Enum\ROOT\DSWSCREEN\0000");
        let service = device.text("Service").unwrap();
        assert_eq!(
            key(&format!(r"Services\{service}")).text("ImagePath"),
            Some(PATH.to_owned())
        );
        let driver = device.text("Driver").unwrap();
        assert!(driver.starts_with(&device.text("ClassGUID").unwrap()));
        assert!(key(&format!(r"Control\Class\{driver}"))
            .text("DriverDesc")
            .is_some());
        let number = key(r"Enum\ROOT\DSWSCREEN\0000\Device Parameters");
        let number = number.text("VideoID").unwrap();
        let video = key(&format!(r"Control\Video\{number}\Video"));
        assert_eq!(video.text("Driver"), Some(driver));
        assert_eq!(video.text("Service"), Some(service));
    }
}
