//! The guest's keyboard and mouse, as far as a start has to do with them: what the settings and the tables of devices say
//! of our input driver, and what the driver asks the kernel's process for.
//!
//! The driver is a HID minidriver, in `guest/input`: it is one device with a keyboard, the keys of a player, and a mouse
//! that says where it is on the screen. What the user does waits here in reports, in the form that the device says it has.
//! The first one that waits interrupts the guest's processor, as a device would, and the driver gets all that is there by
//! one instruction. So nobody asks while the user does nothing.

use crate::settings::Settings;
use dsx_memory::Pool;
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// The port that the driver asks by, which no device ever had.
pub const PORT: u16 = 0xE8;

// What it asks, in the first register of a function, with two numbers and an address behind that.
/// The number is the interrupt that it hears, or 0 when it does not hear any more.
const READY: u64 = 0;
/// How many reports it has room for at the address, and how many bytes that is. The answer is how many came.
const NEXT: u64 = 1;
const STEP: u64 = 2;
/// Windows said something to the report of the number, and this is the first byte of it.
const SAID: u64 = 3;

/// How far the driver came, by the number that it tells of a step with.
const STEPS: [&str; 8] = [
    "it was loaded and told Windows of itself",
    "it was given the device",
    "Windows gave the device an interrupt, of the number",
    "it hears the interrupt",
    "it said which keys and buttons there are",
    "Windows waits for the first report",
    "the first interrupt came",
    "it hears the interrupt of the messages for programs",
];

/// What is answered for one that was not done, which is also what a port that nobody is at says.
const NOTHING: u32 = u32::MAX;

/// The length of a place for a report: how long the report is, and the report.
const PLACE: usize = 32;
/// How many reports wait at the most.
const MOST: usize = 1024;

/// The numbers of the reports, as the driver's descriptor has them.
const KEYBOARD: u8 = 1;
const MOUSE: u8 = 2;
const PLAYER: u8 = 3;
const MOVES: u8 = 4;
const FINGERS: u8 = 5;
const PEN: u8 = 6;
/// The first and the last key that has a bit in the keyboard's report, behind the eight that go with others.
const FIRST_KEY: u8 = 0x04;
const LAST_KEY: u8 = 0xDF;
const KEYS: usize = ((LAST_KEY - FIRST_KEY) as usize + 1).div_ceil(8);
const FIRST_WITH_OTHERS: u8 = 0xE0;
/// The keys that turn a lock on and off, each with the bit of its light.
const LOCKS: [(u8, u8); 2] = [(0x53, NUM), (0x39, CAPS)];
const NUM: u8 = 1;
const CAPS: u8 = 1 << 1;

/// The last place on the screen in each direction.
const LAST_PLACE: f32 = 32767.0;

const SERVICE: &str = "dswinput";
/// Its file below the folder of the system.
pub const PATH: &str = r"System32\drivers\dswinput.sys";
/// What the tables of devices call the device, and which one of those it is.
pub(crate) const DEVICE: &str = "DSWI0001";
/// The line of the unit for the interrupts of devices that it has. The first 16 were those of the devices of old.
pub(crate) const LINE: u32 = 16;

/// How many fingers there may be at once, and how many of them a report has room for.
const MOST_FINGERS: usize = 10;
const TOGETHER: usize = 4;

/// How a key is told of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    /// By its number on the page of keyboards.
    Keyboard(u8),
    /// By its number on the page of players and the like.
    Player(u16),
}

/// The key that evdev has as `code`, as the public tables of HID number it.
fn key(code: u32) -> Option<Key> {
    /// Those of evdev from 1 to 88, which are the places of the first keyboards of 101 keys.
    const FIRST: [u8; 88] = [
        0x29, 0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2D, 0x2E, 0x2A, 0x2B,
        0x14, 0x1A, 0x08, 0x15, 0x17, 0x1C, 0x18, 0x0C, 0x12, 0x13, 0x2F, 0x30, 0x28, 0xE0, 0x04,
        0x16, 0x07, 0x09, 0x0A, 0x0B, 0x0D, 0x0E, 0x0F, 0x33, 0x34, 0x35, 0xE1, 0x31, 0x1D, 0x1B,
        0x06, 0x19, 0x05, 0x11, 0x10, 0x36, 0x37, 0x38, 0xE5, 0x55, 0xE2, 0x2C, 0x39, 0x3A, 0x3B,
        0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x53, 0x47, 0x5F, 0x60, 0x61, 0x56, 0x5C,
        0x5D, 0x5E, 0x57, 0x59, 0x5A, 0x5B, 0x62, 0x63, 0, 0x94, 0x64, 0x44, 0x45,
    ];
    let keyboard = match code {
        1..=88 => match FIRST[code as usize - 1] {
            0 => return None,
            key => key,
        },
        // Those of Japanese, Brazilian and Korean keyboards.
        89 => 0x87,
        90 => 0x92,
        91 => 0x93,
        92 => 0x8A,
        93 => 0x88,
        94 => 0x8B,
        121 => 0x85,
        122 => 0x90,
        123 => 0x91,
        124 => 0x89,
        // The right half of the keypad's block, and the keys between it and the letters.
        96 => 0x58,
        97 => 0xE4,
        98 => 0x54,
        99 => 0x46,
        100 => 0xE6,
        102 => 0x4A,
        103 => 0x52,
        104 => 0x4B,
        105 => 0x50,
        106 => 0x4F,
        107 => 0x4D,
        108 => 0x51,
        109 => 0x4E,
        110 => 0x49,
        111 => 0x4C,
        117 => 0x67,
        119 => 0x48,
        125 => 0xE3,
        126 => 0xE7,
        127 => 0x65,
        // F13 to F24.
        183..=194 => 0x68 + (code - 183) as u8,
        _ => {
            return Some(Key::Player(match code {
                113 => 0xE2,
                114 => 0xEA,
                115 => 0xE9,
                163 => 0xB5,
                164 => 0xCD,
                165 => 0xB6,
                166 => 0xB7,
                // The calculator, the mail, and the browser's keys.
                140 => 0x192,
                155 => 0x18A,
                128 => 0x226,
                156 => 0x22A,
                158 => 0x224,
                159 => 0x225,
                172 => 0x223,
                173 => 0x227,
                217 => 0x221,
                _ => return None,
            }));
        }
    };
    Some(Key::Keyboard(keyboard))
}

/// Where the point `at` is on a screen of so many points, as a report has it. Windows finds the point again by the share of
/// the screen: the middle of it, so that no rounding leads to the one beside it.
fn place(at: (f32, f32), screen: (f32, f32)) -> [u8; 4] {
    let one = |at: f32, points: f32| {
        let share = (at.floor() + 0.5) / points.max(1.0);
        ((share * (LAST_PLACE + 1.0)).clamp(0.0, LAST_PLACE) as u16).to_le_bytes()
    };
    let ([left, right], [top, bottom]) = (one(at.0, screen.0), one(at.1, screen.1));
    [left, right, top, bottom]
}

/// What the mouse did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Mouse {
    /// The point of the screen that it is at, and how many the screen has.
    pub at: (f32, f32),
    pub screen: (f32, f32),
    /// The buttons that are down now: the first, the second, the wheel's, back and forward, from the lowest bit on.
    pub buttons: u8,
    /// How far the wheel turned, in notches: to the right, and up.
    pub wheel: (f32, f32),
}

/// What the mouse did for a program that holds the pointer and hears of nothing but how it moves.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Moved {
    /// How far, in the mouse's own counts: to the right, and down.
    pub by: (f32, f32),
    /// As those of [`Mouse`].
    pub buttons: u8,
    pub wheel: (f32, f32),
}

/// What a finger did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    /// It is there, from now on or still.
    Is,
    /// It is gone. One that was not meant did nothing, such as one that the host took for its own.
    Left { is_meant: bool },
}

/// How a pen is.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Pen {
    /// As those of [`Mouse`].
    pub at: (f32, f32),
    pub screen: (f32, f32),
    /// It is near enough to be seen, and it touches.
    pub is_near: bool,
    pub touches: bool,
    /// The end that is near is the one that wipes out.
    pub wipes: bool,
    /// The two buttons on its side.
    pub buttons: (bool, bool),
    /// From 0 to 1.
    pub pressure: f32,
    /// In degrees from upright: to the right, and to the user.
    pub leans: (f32, f32),
}

impl Pen {
    /// What of it is so or not, by the bits of its report.
    fn is(&self) -> u8 {
        let bits = [
            self.touches && !self.wipes,
            self.buttons.0,
            self.touches && self.wipes,
            self.wipes,
            true,
            self.buttons.1,
        ];
        let bits = bits.into_iter().enumerate();
        // One that is away is nothing else.
        let all = bits.map(|(bit, is)| u8::from(is && self.is_near) << bit);
        all.sum()
    }

    fn report(&self) -> Vec<u8> {
        /// The hardest that it may be pressed.
        const HARDEST: f32 = 4095.0;
        let mut bytes = vec![PEN, self.is()];
        bytes.extend(place(self.at, self.screen));
        let touches = self.touches && self.is_near;
        let pressure = if touches { self.pressure } else { 0.0 };
        bytes.extend(((pressure.clamp(0.0, 1.0) * HARDEST) as u16).to_le_bytes());
        for degrees in [self.leans.0, self.leans.1] {
            bytes.extend(((degrees.clamp(-90.0, 90.0) * 100.0) as i16).to_le_bytes());
        }
        bytes
    }
}

/// A finger on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Finger {
    /// Its number for whoever tells of it, and for the guest.
    id: u32,
    number: u8,
    place: [u8; 4],
}

/// A report that waits.
struct Report {
    bytes: Vec<u8>,
    /// It says nothing but where the mouse is, so a later place takes its place.
    is_place: bool,
}

/// What raises the line that the device has.
pub type Raises = Box<dyn Fn() -> std::io::Result<()> + Send>;

#[derive(Default)]
struct Held {
    reports: VecDeque<Report>,
    raises: Option<Raises>,
    /// The driver hears its interrupt. Nobody hears of anything before.
    is_heard: bool,
    /// The driver was told, and has not got all of them yet.
    is_told: bool,
    /// How many reports of each number it got.
    got: [u64; PEN as usize + 1],
    /// The keys that are down: those that go with others, and the rest.
    with_others: u8,
    keys: [u8; KEYS],
    /// The locks that are on in the guest, by the lights of the keyboard, once it said so. One that was pressed here counts
    /// before the light comes.
    lights: Option<u8>,
    /// How the lights will come to be, one after the other, by what was pressed and not answered by them yet.
    lights_to_come: VecDeque<u8>,
    player: u16,
    /// The buttons that are down of the mouse that has a place, and of the one that moves. The user has one, so one of them
    /// has none.
    buttons: u8,
    buttons_of_moves: u8,
    wheels: Wheels,
    wheels_of_moves: Wheels,
    /// How far the mouse moved beyond whole counts.
    rest: (f32, f32),
    /// The last report of the mouse that has a place, but for what it did there.
    place: [u8; 4],
    fingers: Vec<Finger>,
    pen: Pen,
    /// When the first finger came, from which the time of the others counts.
    touched: Option<Instant>,
}

/// The two wheels of a mouse.
#[derive(Default)]
struct Wheels {
    /// What they turned beyond what was told, in notches: to the right, and up.
    rest: (f32, f32),
    /// What Windows said of how they are to turn: two bits for the one that goes up, and two for the other.
    said: u8,
}

impl Wheels {
    /// How far they are to be told to have turned when they turn by `turned` notches: to the right, and up.
    fn turn(&mut self, turned: (f32, f32)) -> (i16, i16) {
        /// The parts that a notch has for Windows.
        const PARTS: f32 = 120.0;
        let one = |rest: &mut f32, turned: f32, takes_parts: bool| {
            let parts = if takes_parts { PARTS } else { 1.0 };
            let all = *rest + turned;
            // A part of a notch is no number that is exact here, so the nearest one that is not beyond it counts.
            let whole = (all * parts * 1.000_01).trunc();
            *rest = all - whole / parts;
            whole.clamp(-32767.0, 32767.0) as i16
        };
        let right = one(&mut self.rest.0, turned.0, self.said & 0b1100 != 0);
        let up = one(&mut self.rest.1, turned.1, self.said & 0b11 != 0);
        (right, up)
    }
}

impl Held {
    /// Has `bytes` wait, and the driver hear of it if it does not know that something does.
    fn push(&mut self, bytes: Vec<u8>, is_place: bool) -> std::io::Result<()> {
        if !self.is_heard {
            return Ok(());
        }
        let is_full = self.reports.len() == MOST;
        // Each says how things are and not what changed, so the last one of a kind is the one that counts.
        let last = match is_place || is_full {
            true => self.reports.back_mut(),
            false => None,
        };
        let last = last.filter(|last| last.bytes[0] == bytes[0] && (is_full || last.is_place));
        match last {
            Some(last) => *last = Report { bytes, is_place },
            None => {
                if is_full {
                    self.reports.pop_front();
                }
                self.reports.push_back(Report { bytes, is_place });
            }
        }
        if self.is_told {
            return Ok(());
        }
        self.is_told = true;
        self.raises.as_ref().map_or(Ok(()), |raises| raises())
    }

    /// Has the mouse that has a place stay there with `buttons`.
    fn mouse(
        &mut self,
        buttons: u8,
        (right, up): (i16, i16),
        is_place: bool,
    ) -> std::io::Result<()> {
        self.buttons = buttons;
        let mut bytes = vec![MOUSE, buttons];
        bytes.extend(self.place);
        bytes.extend([up, right].map(i16::to_le_bytes).concat());
        self.push(bytes, is_place)
    }

    fn moves(
        &mut self,
        buttons: u8,
        by: (i16, i16),
        (right, up): (i16, i16),
    ) -> std::io::Result<()> {
        let is_place = self.buttons_of_moves == buttons && (right, up) == (0, 0);
        self.buttons_of_moves = buttons;
        let report = |(x, y): (i16, i16)| {
            let mut bytes = vec![MOVES, buttons];
            bytes.extend([x, y, up, right].map(i16::to_le_bytes).concat());
            bytes
        };
        // A move that nobody got yet goes on with this one, as far as there is a number for it.
        let last = self.reports.back().filter(|_| is_place);
        let last = last.filter(|last| last.is_place && last.bytes[0] == MOVES);
        let sum = last.and_then(|last| {
            let one = |at: usize| i16::from_le_bytes([last.bytes[at], last.bytes[at + 1]]);
            Some((one(2).checked_add(by.0)?, one(4).checked_add(by.1)?))
        });
        match sum {
            Some(sum) => self.push(report(sum), true),
            // One that is not to take the place of the last one.
            None if last.is_some() => {
                if let Some(last) = self.reports.back_mut() {
                    last.is_place = false;
                }
                self.push(report(by), true)
            }
            None => self.push(report(by), is_place),
        }
    }

    /// Tells of all fingers that are there, among them one that `left` just now: its number, and whether it was meant.
    fn fingers(&mut self, left: Option<(u8, bool)>, is_place: bool) -> std::io::Result<()> {
        const TOUCHES: u8 = 1;
        const MEANT: u8 = 1 << 1;
        let since = self.touched.get_or_insert_with(Instant::now).elapsed();
        let time = (since.as_micros() / 100) as u16;
        let all = self.fingers.clone();
        let mut done = Ok(());
        for (index, some) in all.chunks(TOGETHER).enumerate() {
            let mut bytes = vec![FINGERS];
            for finger in some {
                let is = match left {
                    Some((number, true)) if number == finger.number => MEANT,
                    Some((number, false)) if number == finger.number => 0,
                    _ => TOUCHES | MEANT,
                };
                bytes.extend([is, finger.number]);
                bytes.extend(finger.place);
            }
            bytes.resize(1 + TOGETHER * 6, 0);
            bytes.extend(time.to_le_bytes());
            bytes.push(if index == 0 { all.len() as u8 } else { 0 });
            done = done.and(self.push(bytes, is_place && all.len() <= TOGETHER));
        }
        done
    }

    /// The finger `id` is gone.
    fn lift(&mut self, id: u32, is_meant: bool) -> std::io::Result<()> {
        let Some(at) = self.fingers.iter().position(|one| one.id == id) else {
            return Ok(());
        };
        let number = self.fingers[at].number;
        let done = self.fingers(Some((number, is_meant)), false);
        self.fingers.remove(at);
        done
    }

    fn keyboard(&self) -> Vec<u8> {
        let mut bytes = vec![KEYBOARD, self.with_others];
        bytes.extend(self.keys);
        bytes
    }

    /// The bit of a key of the keyboard, and the byte of the keys that has it.
    fn bit(key: u8) -> (usize, u8) {
        let place = key - FIRST_KEY;
        (usize::from(place / 8), 1 << (place % 8))
    }

    /// Has the locks `which` be on in the guest that are on in `on`, and the others of them off, by pressing their keys as
    /// the user would.
    fn lock(&mut self, on: u8, which: u8) -> std::io::Result<()> {
        let mut done = Ok(());
        for (key, light) in LOCKS {
            let (byte, bit) = Self::bit(key);
            // Nobody knows yet how it is there, or the user has the key down.
            let Some(lights) = self.lights.filter(|_| self.keys[byte] & bit == 0) else {
                continue;
            };
            if which & light == 0 || (lights ^ on) & light == 0 {
                continue;
            }
            self.keys[byte] |= bit;
            let down = self.keyboard();
            self.keys[byte] &= !bit;
            let up = self.keyboard();
            done = done.and(self.push(down, false)).and(self.push(up, false));
            self.turned(light);
        }
        done
    }

    /// The key of the lock with the light `light` was pressed.
    fn turned(&mut self, light: u8) {
        /// More of them than anybody presses before the first is answered.
        const MANY: usize = 16;
        let Some(lights) = self.lights.map(|lights| lights ^ light) else {
            return;
        };
        self.lights = Some(lights);
        if self.lights_to_come.len() == MANY {
            self.lights_to_come.pop_front();
        }
        self.lights_to_come.push_back(lights);
    }

    /// The guest says how its lights are. Those on the way to how they will be are no news.
    fn lit(&mut self, lights: u8) {
        match self.lights_to_come.iter().position(|one| *one == lights) {
            Some(at) => drop(self.lights_to_come.drain(..=at)),
            None => {
                self.lights = Some(lights);
                self.lights_to_come.clear();
            }
        }
    }

    fn player(&self) -> Vec<u8> {
        let [low, high] = self.player.to_le_bytes();
        vec![PLAYER, low, high]
    }
}

/// The keyboard and the mouse of a guest, for whoever has the user's. Any thread may tell it of them.
pub struct Input {
    held: Mutex<Held>,
    says: Box<dyn Fn(&str) + Send + Sync>,
}

impl Input {
    /// `says` hears how far the guest's driver comes.
    pub fn new(says: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self {
            held: Mutex::default(),
            says: Box::new(says),
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The guest begins, and `raises` has its processor hear of the device.
    pub fn begins(&self, raises: Raises) {
        *self.held() = Held {
            raises: Some(raises),
            ..Held::default()
        };
    }

    /// How much of what the user did the guest got, for whoever looks into a start.
    pub fn tells(&self) -> String {
        const NAMES: [&str; PEN as usize + 1] = [
            "",
            "the keyboard",
            "the mouse",
            "the keys of a player",
            "the mouse that moves",
            "the fingers",
            "the pen",
        ];
        let held = self.held();
        let some = NAMES.iter().zip(held.got).filter(|(_, count)| *count != 0);
        let some: Vec<_> = some
            .map(|(name, count)| format!("{count} of {name}"))
            .collect();
        let waits = held.reports.len();
        format!(
            "reports that the guest got: {}, and {waits} wait",
            some.join(", ")
        )
    }

    fn done(&self, done: std::io::Result<()>) {
        if let Err(why) = done {
            (self.says)(&format!("the guest was not told of the input: {why}"));
        }
    }

    /// The locks of the user's keyboard are so: one that was turned in another program is turned here as well. Whoever tells
    /// of a key says it before.
    pub fn locks(&self, caps: bool, num: bool) {
        self.lock(caps, num, NUM | CAPS);
    }

    fn lock(&self, caps: bool, num: bool, which: u8) {
        let on = if caps { CAPS } else { 0 } | if num { NUM } else { 0 };
        let mut held = self.held();
        let done = held.lock(on, which);
        drop(held);
        self.done(done);
    }

    /// As [`Input::key`], with how the locks of the user's keyboard are now. Those of a key that turns one are already as it
    /// left them, and the guest turns its own by the key.
    pub fn key_with(&self, code: u32, is_down: bool, caps: bool, num: bool) -> bool {
        let turns = LOCKS
            .iter()
            .find(|(lock, _)| key(code) == Some(Key::Keyboard(*lock)));
        let turns = turns.filter(|_| is_down).map_or(0, |(_, light)| *light);
        self.lock(caps, num, (NUM | CAPS) & !turns);
        self.key(code, is_down)
    }

    /// The key that evdev has as `code` went down or up. Whether there is such a key.
    pub fn key(&self, code: u32, is_down: bool) -> bool {
        let Some(key) = key(code) else {
            return false;
        };
        let mut held = self.held();
        // What was done before the driver was there did nothing, and neither did letting go of it.
        if !held.is_heard {
            return true;
        }
        let set = |bits: &mut u8, bit: u8| match is_down {
            true => *bits |= 1 << bit,
            false => *bits &= !(1 << bit),
        };
        let report = match key {
            Key::Keyboard(key) => {
                match key.checked_sub(FIRST_WITH_OTHERS) {
                    Some(bit) => set(&mut held.with_others, bit),
                    None => {
                        let (byte, bit) = Held::bit(key);
                        let was_down = held.keys[byte] & bit != 0;
                        set(&mut held.keys[byte], bit.trailing_zeros() as u8);
                        let turns = LOCKS.iter().find(|(lock, _)| *lock == key);
                        if let Some((_, light)) = turns.filter(|_| is_down && !was_down) {
                            held.turned(*light);
                        }
                    }
                }
                held.keyboard()
            }
            Key::Player(key) => {
                // It has one at a time, and the end of one that another followed is no news.
                if !is_down && held.player != key {
                    return true;
                }
                held.player = if is_down { key } else { 0 };
                held.player()
            }
        };
        let done = held.push(report, false);
        drop(held);
        self.done(done);
        true
    }

    pub fn mouse(&self, mouse: Mouse) {
        let mut held = self.held();
        if !held.is_heard {
            return;
        }
        let wheels = held.wheels.turn(mouse.wheel);
        held.place = place(mouse.at, mouse.screen);
        // The program let go of the pointer, and what is down there is down here now.
        let mut done = Ok(());
        if held.buttons_of_moves != 0 {
            done = held.moves(0, (0, 0), (0, 0));
        }
        let is_place = held.buttons == mouse.buttons && wheels == (0, 0);
        done = done.and(held.mouse(mouse.buttons, wheels, is_place));
        drop(held);
        self.done(done);
    }

    /// The mouse moved while a program holds the pointer.
    pub fn moved(&self, moved: Moved) {
        let mut held = self.held();
        if !held.is_heard {
            return;
        }
        let whole = |rest: &mut f32, by: f32| {
            let all = *rest + by;
            *rest = all.fract();
            all.trunc() as i16
        };
        let by = (
            whole(&mut held.rest.0, moved.by.0),
            whole(&mut held.rest.1, moved.by.1),
        );
        let wheels = held.wheels_of_moves.turn(moved.wheel);
        let mut done = Ok(());
        if held.buttons != 0 {
            done = held.mouse(0, (0, 0), false);
        }
        if by != (0, 0) || wheels != (0, 0) || held.buttons_of_moves != moved.buttons {
            done = done.and(held.moves(moved.buttons, by, wheels));
        }
        drop(held);
        self.done(done);
    }

    /// The finger that whoever tells of it calls `id` did `touch` at the point `at` of a screen of so many points.
    pub fn touch(&self, id: u32, touch: Touch, at: (f32, f32), screen: (f32, f32)) {
        let mut held = self.held();
        if !held.is_heard {
            return;
        }
        let done = match touch {
            Touch::Left { is_meant } => held.lift(id, is_meant),
            Touch::Is => {
                let place = place(at, screen);
                let known = held.fingers.iter_mut().find(|one| one.id == id);
                let is_known = known.is_some();
                if let Some(known) = known {
                    known.place = place;
                }
                let mut numbers = 0..MOST_FINGERS as u8;
                let free =
                    numbers.find(|number| held.fingers.iter().all(|one| one.number != *number));
                match free.filter(|_| !is_known) {
                    Some(number) => held.fingers.push(Finger { id, number, place }),
                    // There are as many as there may be, and this one never came.
                    None if !is_known => return,
                    None => {}
                }
                held.fingers(None, is_known)
            }
        };
        drop(held);
        self.done(done);
    }

    pub fn pen(&self, pen: Pen) {
        let mut held = self.held();
        if !held.is_heard {
            return;
        }
        let before = std::mem::replace(&mut held.pen, pen);
        // One that is away stays so, wherever it is.
        if !pen.is_near && !before.is_near {
            return;
        }
        let done = held.push(pen.report(), before.is() == pen.is());
        drop(held);
        self.done(done);
    }

    /// Lets go of every key and takes every finger and the pen away, as when the user goes on with another program.
    pub fn let_go(&self) {
        let mut held = self.held();
        let mut done = Ok(());
        if held.with_others != 0 || held.keys != [0; KEYS] {
            (held.with_others, held.keys) = (0, [0; KEYS]);
            let report = held.keyboard();
            done = held.push(report, false);
        }
        if held.player != 0 {
            held.player = 0;
            let report = held.player();
            done = done.and(held.push(report, false));
        }
        while let Some(finger) = held.fingers.last() {
            let id = finger.id;
            done = done.and(held.lift(id, false));
        }
        if held.pen.is_near {
            held.pen.is_near = false;
            let report = held.pen.report();
            done = done.and(held.push(report, false));
        }
        drop(held);
        self.done(done);
    }
}

/// Does what the driver asks in `given`, for a processor whose tables are at `tables`. What it is answered. An error is for
/// whoever runs the kernel to tell.
pub fn answer(input: &Input, memory: &Pool, tables: u64, given: [u64; 4]) -> (u32, Option<String>) {
    let [what, one, other, address] = given;
    let done = match what {
        READY => {
            ready(input, one);
            Ok(0)
        }
        NEXT => next(input, one, other, |bytes| {
            crate::space::write(memory, tables, address, bytes)
                .ok_or_else(|| format!("the input's driver has nothing at {address:#x}"))
        }),
        STEP => match usize::try_from(one).ok().and_then(|one| STEPS.get(one)) {
            Some(step) => {
                (input.says)(&format!("{step}: {other:#x}"));
                Ok(0)
            }
            None => Err(format!("the input's driver tells of a step {one}")),
        },
        SAID => said(input, one, other as u8).map(|()| 0),
        what => Err(format!("the input's driver asks for {what}")),
    };
    match done {
        Ok(answer) => (answer, None),
        Err(why) => (NOTHING, Some(why)),
    }
}

/// The driver hears its interrupt from here on, of the number `vector`, or none. The number is only for whoever looks into
/// a start: the unit for the interrupts of devices has it from the system itself.
fn ready(input: &Input, vector: u64) {
    let mut held = input.held();
    *held = Held {
        raises: held.raises.take(),
        is_heard: vector != 0,
        got: held.got,
        ..Held::default()
    };
}

/// Windows said `what` to the report of the number `report`.
fn said(input: &Input, report: u64, what: u8) -> Result<(), String> {
    match u8::try_from(report) {
        Ok(KEYBOARD) => {
            input.held().lit(what);
            (input.says)(&format!("the lights of the guest's keyboard are {what:#x}"));
            Ok(())
        }
        Ok(report @ (MOUSE | MOVES)) => {
            let mut held = input.held();
            match report {
                MOUSE => held.wheels.said = what,
                _ => held.wheels_of_moves.said = what,
            }
            drop(held);
            (input.says)(&format!(
                "Windows wants the wheels of the mouse {report} to turn as {what:#x}"
            ));
            Ok(())
        }
        _ => Err(format!("Windows said {what:#x} to a report {report}")),
    }
}

/// Hands over as many reports as there is room for.
fn next(
    input: &Input,
    room: u64,
    len: u64,
    put: impl FnOnce(&[u8]) -> Result<(), String>,
) -> Result<u32, String> {
    if room == 0 || room > MOST as u64 || len != room * PLACE as u64 {
        return Err(format!(
            "the input's driver has {len} bytes for {room} reports"
        ));
    }
    let mut held = input.held();
    let count = held.reports.len().min(room as usize);
    let mut bytes = Vec::with_capacity(count * PLACE);
    for report in held.reports.iter().take(count) {
        let end = bytes.len() + PLACE;
        bytes.push(report.bytes.len() as u8);
        bytes.extend(&report.bytes);
        bytes.resize(end, 0);
    }
    if count != 0 {
        // When it has nothing there, whatever comes next tells it again.
        held.is_told = false;
        put(&bytes)?;
    }
    for report in held.reports.drain(..count).collect::<Vec<_>>() {
        held.got[usize::from(report.bytes[0])] += 1;
    }
    // With as many as it had room for, it asks again. With fewer, it hears of the next one.
    held.is_told = !held.reports.is_empty() || count == room as usize;
    Ok(count as u32)
}

/// Adds the driver to the settings of a system: as a service, whose file is on the disk of the guest, and the device as one
/// that was set up before. The device itself is in the tables of devices. `set` is the path of the set of settings that
/// holds.
pub fn add_to_system(all: &mut Settings, set: &str) {
    /// The kind of device: one for people.
    const CLASS: &str = "{745a17a0-74d3-11d0-b6fe-00a0c90f57da}";
    const DESCRIPTION: &str = "Keyboard and mouse of DSW";
    const MAKER: &str = "Thisisthepy";

    let driver = format!(r"{CLASS}\0000");
    let service = all.key(&format!(r"{set}\Services\{SERVICE}"));
    service.text("ImagePath", PATH);
    service.text("DisplayName", DESCRIPTION);
    // A driver of a device, which Windows loads when it comes to the device. The system starts without it as well.
    for (name, number) in [("Type", 1), ("Start", 3), ("ErrorControl", 1)] {
        service.number(name, number);
    }
    // The last part is the number that the tables give it.
    let device = all.key(&format!(r"{set}\Enum\ACPI\{DEVICE}\0"));
    for (name, text) in [
        ("ClassGUID", CLASS),
        ("DeviceDesc", DESCRIPTION),
        ("Driver", &driver),
        ("Mfg", MAKER),
        ("Service", SERVICE),
    ] {
        device.text(name, text);
    }
    device.number("ConfigFlags", 0);
    let own = all.key(&format!(r"{set}\Control\Class\{driver}"));
    for (name, text) in [
        ("DriverDesc", DESCRIPTION),
        ("ProviderName", MAKER),
        ("DriverVersion", "0.0.1.0"),
        ("DriverDate", "12-28-2026"),
        ("MatchingDeviceId", r"acpi\dswi0001"),
    ] {
        own.text(name, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hive::Hive;
    use std::sync::Arc;

    /// An input whose driver hears its interrupt, and how often that came.
    fn heard() -> (Input, Arc<Mutex<u32>>) {
        let input = Input::new(|_| {});
        let raised = Arc::new(Mutex::new(0));
        let raises = Arc::clone(&raised);
        input.begins(Box::new(move || {
            *raises.lock().unwrap() += 1;
            Ok(())
        }));
        ready(&input, 0x81);
        (input, raised)
    }

    /// The reports that come next, with room for `room`.
    fn come(input: &Input, room: u64) -> Vec<Vec<u8>> {
        let mut all = Vec::new();
        let count = next(input, room, room * PLACE as u64, |bytes| {
            all = bytes.to_vec();
            Ok(())
        });
        let places = all.chunks_exact(PLACE);
        let all: Vec<_> = places
            .map(|one| one[1..=usize::from(one[0])].to_vec())
            .collect();
        assert_eq!(count, Ok(all.len() as u32));
        all
    }

    #[test]
    fn w_fr6_keys_come_as_the_keyboard_that_the_driver_says_there_is() {
        let (shift, a, volume_up) = (42, 30, 115);
        let (input, raised) = heard();
        for (code, is_down) in [(shift, true), (a, true), (a, false), (shift, false)] {
            assert!(input.key(code, is_down));
        }
        // One interrupt for all of them, until they were got.
        assert_eq!(*raised.lock().unwrap(), 1);
        let reports = come(&input, 16);
        let first = |report: &Vec<u8>| (report.len(), report[0], report[1], report[2]);
        let reports: Vec<_> = reports.iter().map(first).collect();
        let len = 2 + KEYS;
        assert_eq!(
            reports,
            [
                (len, 1, 2, 0),
                (len, 1, 2, 1),
                (len, 1, 2, 0),
                (len, 1, 0, 0)
            ]
        );
        assert!(input.key(volume_up, true) && input.key(volume_up, false));
        assert_eq!(*raised.lock().unwrap(), 2);
        assert_eq!(come(&input, 16), [[3, 0xE9, 0], [3, 0, 0]]);
        assert!(!input.key(0, true) && !input.key(84, true) && !input.key(700, true));
        // The last one that has a bit, and what is let go of all at once.
        input.key(194, true);
        input.key(a, true);
        input.let_go();
        input.let_go();
        let reports = come(&input, 16);
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0][2 + (0x73 - 4) / 8], 1 << ((0x73 - 4) % 8));
        assert_eq!(reports[2][1..], [0; 1 + KEYS]);
    }

    #[test]
    fn w_fr6_a_lock_that_was_turned_elsewhere_is_turned_in_the_guest() {
        let (caps, num, a) = (58, 69, 30);
        let (input, _) = heard();
        // Which of the three keys are down in each report that comes.
        let come = || -> Vec<Vec<u32>> {
            let is_down = |report: &[u8], code: u32| match key(code) {
                Some(Key::Keyboard(key)) => {
                    let (byte, bit) = Held::bit(key);
                    report[2 + byte] & bit != 0
                }
                _ => false,
            };
            let all = come(&input, 16);
            let down = all.iter().map(|report| {
                let keys = [caps, num, a].into_iter();
                keys.filter(|code| is_down(report, *code)).collect()
            });
            down.collect()
        };
        // Nothing is turned before the guest said how its own are.
        input.key_with(a, true, true, false);
        input.key_with(a, false, true, false);
        assert_eq!(come(), [vec![a], vec![]]);
        said(&input, KEYBOARD.into(), NUM).unwrap();
        input.key_with(a, true, true, false);
        let expected = [vec![num], vec![], vec![caps], vec![], vec![a]];
        assert_eq!(come(), expected);
        // Once: the lights come later, and one after the other.
        said(&input, KEYBOARD.into(), 0).unwrap();
        input.key_with(a, false, true, false);
        assert_eq!(come(), [vec![]]);
        said(&input, KEYBOARD.into(), CAPS).unwrap();
        // The user turns it off with the guest's window in front, so the key does it.
        input.key_with(caps, true, false, false);
        input.key_with(caps, false, false, false);
        input.key_with(a, true, false, false);
        assert_eq!(come(), [vec![caps], vec![], vec![a]]);
        // One key does not hide that another lock was turned elsewhere.
        input.key_with(caps, true, true, true);
        assert_eq!(come(), [vec![num, a], vec![a], vec![caps, a]]);
    }

    #[test]
    fn w_fr6_every_key_has_a_number_of_its_own_that_the_report_has_room_for() {
        let keys: Vec<_> = (0..256).filter_map(key).collect();
        for (index, one) in keys.iter().enumerate() {
            assert!(!keys[..index].contains(one), "{one:?}");
            if let Key::Keyboard(key) = one {
                assert!((FIRST_KEY..FIRST_WITH_OTHERS + 8).contains(key));
            }
        }
        assert!(keys.len() > 120);
    }

    #[test]
    fn w_fr6_the_mouse_is_at_a_point_and_only_its_last_place_waits() {
        let (input, raised) = heard();
        let at = |x: f32, y: f32| Mouse {
            at: (x, y),
            screen: (1280.0, 800.0),
            ..Mouse::default()
        };
        for x in 0..50 {
            input.mouse(at(x as f32, 0.0));
        }
        let down = |x| Mouse {
            buttons: 1,
            ..at(x, 799.0)
        };
        input.mouse(down(1279.0));
        // A move with the button down is behind where that went down.
        input.mouse(down(640.0));
        input.mouse(down(641.0));
        input.mouse(at(641.0, 799.0));
        let reports = come(&input, 16);
        assert_eq!(*raised.lock().unwrap(), 1);
        let point = |report: &[u8], from: usize, points: u32| {
            let place = u32::from(u16::from_le_bytes([report[from], report[from + 1]]));
            place * points / 32768
        };
        let told = reports
            .iter()
            .map(|it| (it[1], point(it, 2, 1280), point(it, 4, 800)));
        let told: Vec<_> = told.collect();
        assert_eq!(
            told,
            [(0, 49, 0), (1, 1279, 799), (1, 641, 799), (0, 641, 799)]
        );
        // Two halves of a notch are one.
        let turn = |up| Mouse {
            wheel: (0.0, up),
            ..at(0.0, 0.0)
        };
        for up in [-0.5, -0.5, 2.0] {
            input.mouse(turn(up));
        }
        let wheels = || -> Vec<i16> {
            let reports = come(&input, 16);
            let up = reports.iter().map(|it| i16::from_le_bytes([it[6], it[7]]));
            up.collect()
        };
        assert_eq!(wheels(), [0, -1, 2]);
        // A part of a notch is one when Windows takes them, and all of the parts are the whole.
        said(&input, MOUSE.into(), 0b0101).unwrap();
        for _ in 0..10 {
            input.mouse(turn(0.1));
        }
        assert_eq!(wheels(), [12; 10]);
        input.mouse(turn(-1.5));
        assert_eq!(wheels(), [-180]);
        assert!(said(&input, 9, 0).is_err());
    }

    #[test]
    fn w_fr6_a_mouse_whose_pointer_is_held_says_how_far_it_moved() {
        let (input, _) = heard();
        let by = |x: f32, y: f32, buttons| Moved {
            by: (x, y),
            buttons,
            ..Moved::default()
        };
        let told = |reports: &[Vec<u8>]| -> Vec<_> {
            let number = |it: &Vec<u8>, at: usize| i16::from_le_bytes([it[at], it[at + 1]]);
            let one = |it: &Vec<u8>| (it[0], it[1], number(it, 2), number(it, 4));
            reports.iter().map(one).collect()
        };
        // All of the way is told, also what nobody got in between, and what is less than a count.
        for _ in 0..10 {
            input.moved(by(1.5, -3.0, 0));
        }
        input.moved(by(1.0, 0.0, 1));
        input.moved(by(2.0, 0.0, 1));
        input.moved(by(3.0, 0.0, 1));
        assert_eq!(
            told(&come(&input, 16)),
            [(4, 0, 15, -30), (4, 1, 1, 0), (4, 1, 5, 0)]
        );
        // More than there is a number for comes in two.
        input.moved(by(30_000.0, 0.0, 1));
        input.moved(by(30_000.0, 0.0, 1));
        input.moved(by(5.0, 0.0, 1));
        let all = told(&come(&input, 16));
        assert_eq!(all, [(4, 1, 30_000, 0), (4, 1, 30_005, 0)]);
        assert!(input
            .tells()
            .contains("5 of the mouse that moves, and 0 wait"));
        // A button is down on one of the two alone.
        let place = Mouse {
            screen: (100.0, 100.0),
            buttons: 1,
            ..Mouse::default()
        };
        input.mouse(place);
        input.moved(by(0.0, 0.0, 1));
        let all = come(&input, 16);
        let all: Vec<_> = all.iter().map(|it| (it[0], it[1])).collect();
        assert_eq!(all, [(4, 0), (2, 1), (2, 0), (4, 1)]);
    }

    #[test]
    fn w_fr6_every_finger_is_told_of_until_it_left() {
        let (input, _) = heard();
        let screen = (1280.0, 800.0);
        let is = |id: u32, x: f32| input.touch(id, Touch::Is, (x, 0.0), screen);
        // Of each report: how many fingers there are, and each with whether it touches, its number and its point.
        type Told = (u8, Vec<(u8, u8, u32)>);
        let told = || -> Vec<Told> {
            let one = |report: &Vec<u8>| {
                assert_eq!((report.len(), report[0]), (28, FINGERS));
                let fingers = report[1..25].chunks_exact(6);
                let fingers = fingers.map(|it| {
                    let place = u32::from(u16::from_le_bytes([it[2], it[3]]));
                    (it[0], it[1], place * 1280 / 32768)
                });
                let fingers = fingers.filter(|it| *it != (0, 0, 0));
                (report[27], fingers.collect())
            };
            come(&input, 16).iter().map(one).collect()
        };
        is(700, 5.0);
        is(700, 6.0);
        is(700, 7.0);
        is(9, 100.0);
        let left = |id, is_meant| input.touch(id, Touch::Left { is_meant }, (0.0, 0.0), screen);
        left(700, true);
        is(9, 101.0);
        left(9, false);
        // One that never came.
        left(9, true);
        let expected = [
            (1, vec![(3, 0, 5)]),
            (1, vec![(3, 0, 7)]),
            (2, vec![(3, 0, 7), (3, 1, 100)]),
            (2, vec![(2, 0, 7), (3, 1, 100)]),
            (1, vec![(3, 1, 101)]),
            (1, vec![(0, 1, 101)]),
        ];
        assert_eq!(told(), expected);
        // Ten are told of in three reports, and an eleventh is not there.
        for id in 0..11 {
            is(id, 200.0 + id as f32);
        }
        let _ = (come(&input, 16), come(&input, 16));
        is(3, 300.0);
        let all = told();
        let counts: Vec<_> = all
            .iter()
            .map(|(count, some)| (*count, some.len()))
            .collect();
        assert_eq!(counts, [(10, 4), (0, 4), (0, 2)]);
        assert_eq!(all[0].1[3], (3, 3, 300));
        input.let_go();
        assert!(input.held().fingers.is_empty());
    }

    #[test]
    fn w_fr6_a_pen_says_how_it_is_held() {
        let (input, _) = heard();
        let near = Pen {
            screen: (1280.0, 800.0),
            is_near: true,
            leans: (-45.5, 90.0),
            pressure: 0.5,
            ..Pen::default()
        };
        let touches = Pen {
            touches: true,
            ..near
        };
        // One that was never near does not leave.
        input.pen(Pen::default());
        input.pen(near);
        input.pen(touches);
        for x in 0..5 {
            let at = (x as f32, 0.0);
            input.pen(Pen { at, ..touches });
        }
        input.pen(Pen {
            wipes: true,
            buttons: (true, true),
            ..touches
        });
        input.let_go();
        let reports = come(&input, 16);
        let number = |it: &Vec<u8>, at: usize| i16::from_le_bytes([it[at], it[at + 1]]);
        let told = reports
            .iter()
            .map(|it| (it.len(), it[0], it[1], number(it, 6)));
        let told: Vec<_> = told.collect();
        let (is_near, tip, wiping) = (0b1_0000, 0b1_0001, 0b11_1110);
        let is = |is: u8, pressure: i16| (12, PEN, is, pressure);
        let expected = [
            is(is_near, 0),
            is(tip, 2047),
            is(tip, 2047),
            is(wiping, 2047),
            is(0, 0),
        ];
        assert_eq!(told, expected);
        assert_eq!(
            (number(&reports[0], 8), number(&reports[0], 10)),
            (-4550, 9000)
        );
        // The last of the places.
        assert_eq!(number(&reports[2], 2), (4.5 / 1280.0 * 32768.0) as i16);
    }

    #[test]
    fn w_fr6_what_waits_is_told_of_once_and_none_of_it_before_there_is_a_driver() {
        let (input, raised) = heard();
        for turn in 0..5 {
            input.key(30, turn % 2 == 0);
        }
        // There was only room for some, so it asks again without another interrupt.
        assert_eq!(come(&input, 2).len(), 2);
        input.key(30, false);
        assert_eq!(come(&input, 4).len(), 4);
        assert_eq!(*raised.lock().unwrap(), 1);
        assert!(come(&input, 4).is_empty());
        input.key(30, true);
        assert_eq!(*raised.lock().unwrap(), 2);
        // One that nobody gets does not grow for ever, and what is true at last is still there.
        for turn in 0..3 * MOST {
            input.key(30, turn % 2 == 0);
        }
        assert_eq!(input.held().reports.len(), MOST);
        let last = come(&input, MOST as u64).pop().unwrap();
        assert_eq!(last[2] & 1, 0);

        ready(&input, 0);
        input.key(30, true);
        input.mouse(Mouse::default());
        ready(&input, 0x91);
        assert!(come(&input, 4).is_empty());
        for (room, len) in [(0, 0), (1, 31), (MOST as u64 + 1, 0)] {
            assert!(next(&input, room, len, |_| Ok(())).is_err());
        }
    }

    #[test]
    fn w_fr6_the_settings_lead_from_the_device_to_its_driver() {
        let mut all = Settings::default();
        add_to_system(&mut all, "ControlSet001");
        let file = all.file("SYSTEM");
        crate::whole::check(&file).unwrap();
        let hive = Hive::read(&file).unwrap();
        let key = |path: &str| hive.key(&format!(r"ControlSet001\{path}")).unwrap();
        let device = key(&format!(r"Enum\ACPI\{DEVICE}\0"));
        let service = key(&format!(r"Services\{}", device.text("Service").unwrap()));
        assert_eq!(service.text("ImagePath"), Some(PATH.to_owned()));
        assert_eq!(service.number("Start"), Some(3));
        let driver = device.text("Driver").unwrap();
        assert!(driver.starts_with(&device.text("ClassGUID").unwrap()));
        assert!(key(&format!(r"Control\Class\{driver}"))
            .text("DriverDesc")
            .is_some());
    }
}
