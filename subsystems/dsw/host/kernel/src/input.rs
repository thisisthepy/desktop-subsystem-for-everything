//! The user's keyboard and mouse for the guest. A window of the host's tells of them in the words of the core's window
//! layer, and they go to the guest's input driver from here. Until the guest has windows, a list on the command line is the
//! only user.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dsw_nt::input::{Input, Mouse, Moved, Pen, Touch};
use dsx_window::input::seat_keys::{evdev_key as key, SeatInput};
use dsx_window::input::{buttons, CaptureInput, CapturedPointer};
use dsx_window::input::{PointerAction, PointerEvent, PointerTool};

/// What a pointer did in a window that shows all of a screen of `size` points.
pub fn pointer(input: &Input, event: &PointerEvent, size: (u32, u32)) {
    let screen = (size.0 as f32, size.1 as f32);
    if event.tool == PointerTool::Touch {
        let touch = match event.action {
            PointerAction::Down | PointerAction::Move => Touch::Is,
            PointerAction::Up => Touch::Left { is_meant: true },
            PointerAction::Cancel => Touch::Left { is_meant: false },
            // A finger does nothing before it touches.
            PointerAction::Scroll | PointerAction::HoverMove | PointerAction::HoverExit => return,
        };
        return input.touch(event.pointer_id, touch, (event.x, event.y), screen);
    }
    if matches!(event.tool, PointerTool::Pen | PointerTool::Eraser) {
        return input.pen(Pen {
            at: (event.x, event.y),
            screen,
            is_near: !matches!(
                event.action,
                PointerAction::HoverExit | PointerAction::Cancel
            ),
            touches: matches!(event.action, PointerAction::Down | PointerAction::Move),
            wipes: event.tool == PointerTool::Eraser,
            buttons: (
                event.buttons & buttons::STYLUS_PRIMARY != 0,
                event.buttons & buttons::STYLUS_SECONDARY != 0,
            ),
            pressure: event.pressure,
            leans: (event.tilt_x, event.tilt_y),
        });
    }
    let down = match event.action {
        PointerAction::Cancel => 0,
        // It is somewhere else, and nothing in the guest follows it there.
        PointerAction::HoverExit => return,
        _ => event.buttons,
    };
    input.mouse(Mouse {
        at: (event.x, event.y),
        screen,
        buttons: of_a_mouse(down),
        wheel: (event.scroll_x, event.scroll_y),
    });
}

/// The five buttons that a mouse has, which are in the same order there and here.
fn of_a_mouse(down: u32) -> u8 {
    const ALL: u32 = buttons::PRIMARY
        | buttons::SECONDARY
        | buttons::TERTIARY
        | buttons::BACK
        | buttons::FORWARD;
    (down & ALL) as u8
}

/// What the mouse did while the window holds the pointer for a program of the guest.
pub fn captured(input: &Input, event: &CaptureInput) {
    let moved = match event {
        CaptureInput::Pointer(pointer) => Moved {
            by: (pointer.dx, pointer.dy),
            buttons: of_a_mouse(pointer.buttons),
            wheel: (pointer.scroll_x, pointer.scroll_y),
        },
        // Nothing is down any more. The guest's own window hears that it lost the pointer from the guest.
        CaptureInput::Release { .. } => Moved::default(),
    };
    input.moved(moved);
}

/// What a key did. The guest types with the keyboard itself, so it hears of the keys by their places.
pub fn keyboard(input: &Input, event: &SeatInput) {
    match event {
        SeatInput::Key {
            code,
            down,
            caps_lock,
            num_lock,
            ..
        } => {
            input.key_with(*code, *down, *caps_lock, *num_lock);
        }
        // The guest's Windows has the layout that its user chose there.
        SeatInput::Layout { .. } => {}
    }
}

/// Something that the user does.
#[derive(Debug, Clone, PartialEq)]
enum Deed {
    /// Keys that go down one after the other, and up the other way round.
    Keys(Vec<u32>),
    Move(f32, f32),
    Click(f32, f32, u32),
    /// Counts of the mouse, while the window holds the pointer.
    MoveBy(f32, f32),
    /// Notches, up or down, where the mouse is.
    Wheel(f32),
    /// The pen comes near there, touches, moves, stops touching, or goes away.
    Pen(PointerAction, f32, f32),
    /// The finger of the number touches there, moves there, or leaves.
    Finger(u32, PointerAction, f32, f32),
    /// The user turns the locks in another program: whether each is on from here on.
    Locks {
        caps: bool,
        num: bool,
    },
}

/// Something that the user does at a time after the guest's start.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    after: Duration,
    deed: Deed,
}

/// Compared only by whoever looks at what was read.
impl Eq for Done {}

fn code(name: &str) -> Option<u32> {
    const LETTERS: [(&str, u32); 3] = [
        ("qwertyuiop", key::Q),
        ("asdfghjkl", key::A),
        ("zxcvbnm", key::Z),
    ];
    let mut letters = name.chars();
    if let (Some(letter), None) = (letters.next(), letters.next()) {
        let of = |(row, first): (&str, u32)| Some(first + row.find(letter)? as u32);
        return match letter {
            '0' => Some(key::KEY_0),
            '1'..='9' => Some(key::KEY_1 + letter as u32 - '1' as u32),
            _ => LETTERS.into_iter().find_map(of),
        };
    }
    Some(match name {
        "enter" => key::ENTER,
        "esc" => key::ESC,
        "space" => key::SPACE,
        "tab" => key::TAB,
        "backspace" => key::BACKSPACE,
        "delete" => key::DELETE,
        "shift" => key::LEFTSHIFT,
        "ctrl" => key::LEFTCTRL,
        "alt" => key::LEFTALT,
        "win" => key::LEFTMETA,
        "up" => key::UP,
        "down" => key::DOWN,
        "left" => key::LEFT,
        "right" => key::RIGHT,
        "capslock" => key::CAPSLOCK,
        "numlock" => key::NUMLOCK,
        "home" => key::HOME,
        "end" => key::END,
        _ => {
            let number: u32 = name.strip_prefix('f')?.parse().ok()?;
            match number {
                1..=10 => key::F1 + number - 1,
                11 => key::F11,
                12 => key::F12,
                _ => return None,
            }
        }
    })
}

impl Done {
    /// Out of `<seconds>:<what>=<of it>`.
    pub fn read(said: &str) -> Option<Self> {
        let (after, deed) = said.split_once(':')?;
        let after = Duration::try_from_secs_f64(after.parse().ok()?).ok()?;
        let (what, of) = deed.split_once('=')?;
        let number = |word: &str| word.parse().ok().filter(|number: &f32| number.is_finite());
        let parts: Vec<&str> = of.split(',').collect();
        let deed = match (what, &parts[..]) {
            ("key", _) => Deed::Keys(of.split('+').map(code).collect::<Option<_>>()?),
            ("finger", [number_of_it, does, x, y]) => {
                let does = match *does {
                    "down" => PointerAction::Down,
                    "move" => PointerAction::Move,
                    "up" => PointerAction::Up,
                    _ => return None,
                };
                Deed::Finger(number_of_it.parse().ok()?, does, number(x)?, number(y)?)
            }
            ("pen", [does, x, y]) => {
                let does = match *does {
                    "near" => PointerAction::HoverMove,
                    "down" => PointerAction::Down,
                    "move" => PointerAction::Move,
                    "up" => PointerAction::Up,
                    "away" => PointerAction::HoverExit,
                    _ => return None,
                };
                Deed::Pen(does, number(x)?, number(y)?)
            }
            ("locks", _) => {
                let of: Vec<&str> = of.split('+').collect();
                if of.iter().any(|one| !["none", "caps", "num"].contains(one)) {
                    return None;
                }
                Deed::Locks {
                    caps: of.contains(&"caps"),
                    num: of.contains(&"num"),
                }
            }
            ("wheel", [turns]) => Deed::Wheel(number(turns)?),
            ("move", [x, y]) => Deed::Move(number(x)?, number(y)?),
            ("by", [x, y]) => Deed::MoveBy(number(x)?, number(y)?),
            ("click", [x, y, rest @ ..]) => {
                let button = match rest {
                    [] => buttons::PRIMARY,
                    ["secondary"] => buttons::SECONDARY,
                    ["middle"] => buttons::TERTIARY,
                    _ => return None,
                };
                Deed::Click(number(x)?, number(y)?, button)
            }
            _ => return None,
        };
        Some(Self { after, deed })
    }
}

/// How the user's mouse and keyboard are between two deeds.
#[derive(Default)]
struct User {
    at: (f32, f32),
    /// The window holds the pointer for a program, so the mouse has no place until it is somewhere again.
    is_held: bool,
    /// Which locks are on, once the list says so. Before that they are as in the guest.
    locks: Option<(bool, bool)>,
}

fn act(input: &Input, deed: &Deed, size: (u32, u32), user: &mut User) {
    let User { at, is_held, locks } = user;
    match deed {
        Deed::MoveBy(..) => *is_held = true,
        Deed::Move(..) | Deed::Click(..) => *is_held = false,
        _ => {}
    }
    let moved = |dx: f32, dy: f32, scroll_y: f32| {
        let moved = CapturedPointer {
            task_id: 0,
            dx,
            dy,
            buttons: 0,
            scroll_x: 0.0,
            scroll_y,
        };
        captured(input, &CaptureInput::Pointer(moved));
    };
    let mouse = |action, down, scroll_y, at| {
        let mut event = PointerEvent::new(0, action, PointerTool::Mouse, at);
        (event.buttons, event.scroll_y) = (down, scroll_y);
        pointer(input, &event, size);
    };
    match deed {
        Deed::Keys(codes) => {
            let mut press = |code: &u32, down| {
                let Some((caps_lock, num_lock)) = locks else {
                    input.key(*code, down);
                    return;
                };
                // The user's own keyboard turns with the key.
                match *code {
                    key::CAPSLOCK if down => *caps_lock = !*caps_lock,
                    key::NUMLOCK if down => *num_lock = !*num_lock,
                    _ => {}
                }
                let event = SeatInput::Key {
                    task_id: 0,
                    code: *code,
                    down,
                    caps_lock: *caps_lock,
                    num_lock: *num_lock,
                };
                keyboard(input, &event);
            };
            codes.iter().for_each(|code| press(code, true));
            codes.iter().rev().for_each(|code| press(code, false));
        }
        Deed::Locks { caps, num } => *locks = Some((*caps, *num)),
        Deed::Move(x, y) => {
            *at = (*x, *y);
            mouse(PointerAction::HoverMove, 0, 0.0, *at);
        }
        Deed::Click(x, y, button) => {
            *at = (*x, *y);
            mouse(PointerAction::HoverMove, 0, 0.0, *at);
            mouse(PointerAction::Down, *button, 0.0, *at);
            mouse(PointerAction::Up, 0, 0.0, *at);
        }
        Deed::Pen(does, x, y) => {
            let mut event = PointerEvent::new(0, *does, PointerTool::Pen, (*x, *y));
            event.pressure = 0.5;
            pointer(input, &event, size);
        }
        Deed::Finger(number, does, x, y) => {
            let mut event = PointerEvent::new(0, *does, PointerTool::Touch, (*x, *y));
            event.pointer_id = *number;
            pointer(input, &event, size);
        }
        Deed::MoveBy(dx, dy) => moved(*dx, *dy, 0.0),
        Deed::Wheel(turns) if *is_held => moved(0.0, 0.0, *turns),
        Deed::Wheel(turns) => mouse(PointerAction::Scroll, 0, *turns, *at),
    }
}

/// The input of a guest that starts now, whose user does what `does` says. Its screen has `size` points.
pub fn user(does: &[Done], size: (u32, u32)) -> Arc<Input> {
    let input = Input::new(|what| println!("the input's driver: {what}"));
    let input = Arc::new(input);
    let mut does = does.to_vec();
    does.sort_by_key(|done| done.after);
    if does.is_empty() {
        return input;
    }
    let begun = Instant::now();
    let guest = Arc::downgrade(&input);
    std::thread::spawn(move || {
        let mut user = User::default();
        for done in does {
            std::thread::sleep(done.after.saturating_sub(begun.elapsed()));
            // The guest may have ended or started anew meanwhile, and another one does it for that.
            let Some(input) = guest.upgrade() else {
                return;
            };
            println!("the user does {:?} after {:?}", done.deed, begun.elapsed());
            act(&input, &done.deed, size, &mut user);
        }
    });
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr6_what_the_user_is_to_do_is_read() {
        let deed = |said: &str| Done::read(said).map(|done| done.deed);
        assert_eq!(deed("1:key=enter"), Some(Deed::Keys(vec![key::ENTER])));
        let keys = vec![key::LEFTCTRL, key::A + 1, key::KEY_1 + 8, key::F1 + 4];
        assert_eq!(deed("1:key=ctrl+s+9+f5"), Some(Deed::Keys(keys)));
        assert_eq!(deed("1:move=3,4.5"), Some(Deed::Move(3.0, 4.5)));
        let click = |button| Some(Deed::Click(3.0, 4.0, button));
        assert_eq!(deed("1:click=3,4"), click(buttons::PRIMARY));
        assert_eq!(deed("1:click=3,4,secondary"), click(buttons::SECONDARY));
        assert_eq!(deed("1:wheel=-3"), Some(Deed::Wheel(-3.0)));
        let locks = |caps, num| Some(Deed::Locks { caps, num });
        assert_eq!(deed("1:locks=caps"), locks(true, false));
        assert_eq!(deed("1:locks=caps+num"), locks(true, true));
        assert_eq!(deed("1:locks=none"), locks(false, false));
        let finger = Deed::Finger(2, PointerAction::Down, 3.0, 4.0);
        assert_eq!(deed("1:finger=2,down,3,4"), Some(finger));
        let pen = Deed::Pen(PointerAction::HoverMove, 3.0, 4.0);
        assert_eq!(deed("1:pen=near,3,4"), Some(pen));
        assert_eq!(deed("1:by=-3,4"), Some(Deed::MoveBy(-3.0, 4.0)));
        let after = Done::read("2.5:wheel=1").unwrap().after;
        assert_eq!(after, Duration::from_millis(2500));
        for wrong in [
            "key=enter",
            "1:enter",
            "-1:key=enter",
            "1:key=",
            "1:key=f13",
            "1:locks=scroll",
            "1:move=1",
            "1:click=1,2,fourth",
            "1:wheel=NaN",
        ] {
            assert_eq!(Done::read(wrong), None, "{wrong}");
        }
    }
}
