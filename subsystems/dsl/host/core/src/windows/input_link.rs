//! What the user does in an app's window, on its way from the program that has the window to the
//! window manager. The window layer's own messages carry it, and DSL's own carry the keyboard,
//! which only a guest that types itself has.

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{KeyPressed, KeyboardLayout};
use dsx_protocol::host_api;
use dsx_protocol::host_api::types::envelope::Body as Shared;
use dsx_window::ime::ImeEvent;
use dsx_window::input::seat_keys::{LayoutKey, SeatInput, SeatLayout};
use dsx_window::input::{CaptureInput, InputEvent, PointerEvent};

use super::tasks::layout_body;

/// Which definition a frame's message is of.
const SHARED: u8 = 0;
const OWN: u8 = 1;

/// `event` as one frame. `None` for the keys of a guest that does not type itself.
pub fn encode(event: &InputEvent) -> Option<Vec<u8>> {
    let own = |body| [vec![OWN], dsx_guest_windows::encode(body)].concat();
    let shared = match event {
        InputEvent::Pointer(pointer) => Shared::PointerEvent(pointer.to_wire()),
        InputEvent::Capture(capture) => capture.to_wire(),
        InputEvent::Ime(ime) => ime.to_wire(),
        InputEvent::Seat(SeatInput::Key {
            task_id,
            code,
            down,
            caps_lock,
            num_lock,
        }) => {
            return Some(own(Body::Key(KeyPressed {
                window_id: *task_id,
                code: *code,
                down: *down,
                caps_lock: *caps_lock,
                num_lock: *num_lock,
            })))
        }
        InputEvent::Seat(SeatInput::Layout { layout, .. }) => {
            return Some(own(layout_body(layout)))
        }
        InputEvent::Key(_) => return None,
    };
    let envelope = host_api::types::Envelope { body: Some(shared) };
    Some([vec![SHARED], host_api::encode(&envelope)].concat())
}

/// What [`encode`] made a frame of, or why it is none.
pub fn decode(frame: &[u8]) -> Result<InputEvent, String> {
    let nothing = || "a frame that is no input".to_owned();
    let (kind, message) = frame.split_first().ok_or_else(nothing)?;
    match *kind {
        SHARED => {
            let envelope = host_api::decode(message).map_err(|why| why.to_string())?;
            Ok(match envelope.body.ok_or_else(nothing)? {
                Shared::PointerEvent(event) => {
                    InputEvent::Pointer(PointerEvent::from_wire(&event)?)
                }
                Shared::CapturedPointer(event) => {
                    InputEvent::Capture(CaptureInput::from_wire_pointer(&event)?)
                }
                Shared::PointerCapture(event) => {
                    InputEvent::Capture(CaptureInput::from_wire_capture(&event)?)
                }
                Shared::ImeComposition(event) => {
                    InputEvent::Ime(ImeEvent::from_wire_composition(&event)?)
                }
                Shared::ImeCommit(event) => InputEvent::Ime(ImeEvent::from_wire_commit(&event)?),
                Shared::ImeDeleteSurrounding(event) => {
                    InputEvent::Ime(ImeEvent::from_wire_delete(&event)?)
                }
                Shared::ImeSetSelection(event) => {
                    InputEvent::Ime(ImeEvent::from_wire_selection(&event)?)
                }
                Shared::ImeSetComposingRegion(event) => {
                    InputEvent::Ime(ImeEvent::from_wire_composing_region(&event)?)
                }
                _ => return Err(nothing()),
            })
        }
        OWN => match dsx_guest_windows::decode(message).map_err(|why| why.to_string())? {
            Body::Key(key) => Ok(InputEvent::Seat(SeatInput::Key {
                task_id: key.window_id,
                code: key.code,
                down: key.down,
                caps_lock: key.caps_lock,
                num_lock: key.num_lock,
            })),
            Body::KeyboardLayout(layout) => Ok(InputEvent::Seat(SeatInput::Layout {
                // The layout is the user's, whichever window has the keyboard.
                task_id: 0,
                layout: layout_of(layout),
            })),
            _ => Err(nothing()),
        },
        _ => Err(nothing()),
    }
}

fn layout_of(told: KeyboardLayout) -> SeatLayout {
    let keys = told.keys.iter().map(|key| {
        let mut levels = [0; 4];
        for (level, typed) in levels.iter_mut().zip(&key.levels) {
            *level = *typed;
        }
        LayoutKey {
            code: key.code,
            levels,
            dead: key.dead,
            caps: key.caps,
        }
    });
    SeatLayout {
        keys: keys.collect(),
        repeat_delay_ms: told.repeat_delay_ms,
        repeat_rate: told.repeat_rate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_window::input::{PointerAction, PointerTool};

    #[test]
    fn l_fr5_what_the_user_does_arrives_as_it_was() {
        let layout = SeatLayout {
            keys: vec![LayoutKey {
                code: 30,
                levels: [97, 65, 0, 0],
                dead: 4,
                caps: true,
            }],
            repeat_delay_ms: 250,
            repeat_rate: 30,
        };
        let (move_, mouse) = (PointerAction::Move, PointerTool::Mouse);
        for event in [
            InputEvent::Pointer(PointerEvent::new(7, move_, mouse, (3.5, 4.0))),
            InputEvent::Capture(CaptureInput::Release { task_id: 7 }),
            InputEvent::Ime(ImeEvent::Composition {
                task_id: 7,
                text: "한".into(),
                cursor: 1,
            }),
            InputEvent::Ime(ImeEvent::SetComposingRegion {
                task_id: 7,
                start: 2,
                end: 5,
            }),
            InputEvent::Seat(SeatInput::Key {
                task_id: 7,
                code: 30,
                down: true,
                caps_lock: true,
                num_lock: false,
            }),
            InputEvent::Seat(SeatInput::Layout { task_id: 0, layout }),
        ] {
            let frame = encode(&event).unwrap();
            assert_eq!(decode(&frame), Ok(event));
        }
    }

    #[test]
    fn l_fr5_a_frame_that_is_no_input_is_refused() {
        for frame in [&[][..], &[9], &[SHARED], &[SHARED, 0xff], &[OWN, 0xff]] {
            assert!(decode(frame).is_err(), "{frame:?}");
        }
        let other = dsx_guest_windows::encode(Body::Monitors(Default::default()));
        assert!(decode(&[vec![OWN], other].concat()).is_err());
    }
}
