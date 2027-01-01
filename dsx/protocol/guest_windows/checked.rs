//! What the host takes of what a guest says of its windows. A message that decodes may still say
//! what no window is, and the host makes windows, memory and pictures of these numbers. So each is
//! looked at once, here, before anybody uses it. One that says what cannot be is the end of its
//! connection: whoever sent it is broken, or somebody else, and nothing behind it can be trusted.

use std::collections::HashSet;

use dsx_protocol::control::Rect;

use crate::types::{envelope::Body, window_call::Call, CursorShape, Edge};

/// The longest title and the longest name of an app, in bytes.
pub const LONGEST_TITLE: usize = 4096;
pub const LONGEST_NAME: usize = 1024;
/// How large a side of a window can be, and how far from the desktop's corner anything of it, in
/// pixels.
pub const LONGEST_SIDE: i32 = 1 << 15;
pub const FARTHEST: i32 = 1 << 20;
/// The largest side of a pointer's picture, in pixels, and the largest icon of an app, in bytes.
pub const LARGEST_POINTER: u32 = 512;
pub const LARGEST_ICON: usize = 256 * 1024;
/// How many windows one message names at the most.
pub const MOST_WINDOWS: usize = 4096;

/// Whether what the guest says of its windows in `body` can be. The error says what cannot. A
/// message that is none of the news of windows is refused as well: whoever takes others looks at
/// these before.
pub fn news(body: &Body) -> Result<(), String> {
    match body {
        Body::WindowUpdated(told) => {
            let window = told.window.as_ref().ok_or("a window with nothing of it")?;
            id(window.task_id)?;
            let bounds = window.bounds.as_ref().ok_or("a window that is nowhere")?;
            place(bounds, "a window")?;
            text(&window.label, LONGEST_TITLE, "a title")?;
            text(&window.package_name, LONGEST_NAME, "the name of an app")?;
            let limits = [
                window.min_width,
                window.min_height,
                window.max_width,
                window.max_height,
            ];
            if limits.iter().any(|side| *side > FARTHEST as u32) {
                return Err(format!("a window with the limits {limits:?}"));
            }
            if let Some(button) = &told.maximize_button {
                place(button, "a button")?;
            }
            if told.parent_id < 0 || told.parent_id == window.task_id {
                return Err(format!(
                    "the window {} belongs to {}",
                    window.task_id, told.parent_id
                ));
            }
            if let Some(popup) = &told.popup {
                if told.parent_id == 0 {
                    return Err("a popup of no window".to_owned());
                }
                let far = [popup.left, popup.top, popup.offset_x, popup.offset_y];
                if far.iter().any(|one| !is_near(*one)) {
                    return Err(format!("a popup at {far:?}"));
                }
                if let Some(beside) = &popup.beside {
                    place(beside, "what a popup is beside")?;
                }
                if let Some(body) = &popup.body {
                    place(body, "a popup in its picture")?;
                }
            }
            Ok(())
        }
        Body::WindowRemoved(gone) => id(gone.task_id),
        Body::WindowCall(asked) => {
            id(asked.window_id)?;
            match &asked.call {
                None => Err("an app asks nothing of its window".to_owned()),
                Some(Call::Resize(edge)) if Edge::try_from(*edge).is_err() => {
                    Err(format!("a window has no edge {edge}"))
                }
                Some(Call::Menu(at)) if !is_near(at.x) || !is_near(at.y) => {
                    Err(format!("a menu at {}, {}", at.x, at.y))
                }
                Some(_) => Ok(()),
            }
        }
        Body::WindowCursor(look) => {
            id(look.window_id)?;
            let shape = CursorShape::try_from(look.shape);
            let shape = shape.map_err(|_| format!("there is no pointer {}", look.shape))?;
            let image = look.image.as_ref();
            match image.filter(|_| shape == CursorShape::Image) {
                None if shape == CursorShape::Image => {
                    Err("a pointer without a picture".to_owned())
                }
                None => Ok(()),
                Some(image) => {
                    let (width, height) = (image.width, image.height);
                    let is_size = |side: u32| (1..=LARGEST_POINTER).contains(&side);
                    // Only of sides that can be is there a length that is a number.
                    let is_whole = is_size(width)
                        && is_size(height)
                        && image.rgba.len() == width as usize * height as usize * 4;
                    if !is_whole {
                        return Err(format!(
                            "a pointer of {width} by {height} in {} bytes",
                            image.rgba.len()
                        ));
                    }
                    Ok(())
                }
            }
        }
        Body::AppDescribed(app) => {
            text(&app.app_id, LONGEST_NAME, "the name of an app")?;
            text(&app.name, LONGEST_NAME, "what an app is called")?;
            if app.app_id.is_empty() || app.icon_png.len() > LARGEST_ICON {
                return Err(format!(
                    "the app {:?} with an icon of {} bytes",
                    app.app_id,
                    app.icon_png.len()
                ));
            }
            Ok(())
        }
        Body::WindowOrder(order) => {
            let all = &order.window_ids;
            if all.len() > MOST_WINDOWS {
                return Err(format!("an order of {} windows", all.len()));
            }
            all.iter().try_for_each(|one| id(*one))?;
            let once: HashSet<&i32> = all.iter().collect();
            if once.len() != all.len() {
                return Err("an order with a window in it twice".to_owned());
            }
            Ok(())
        }
        _ => Err("a message that is no news of a window".to_owned()),
    }
}

/// Windows are numbered from 1 on.
fn id(id: i32) -> Result<(), String> {
    match id > 0 {
        true => Ok(()),
        false => Err(format!("a window of the number {id}")),
    }
}

fn text(text: &str, most: usize, what: &str) -> Result<(), String> {
    match text.len() <= most {
        true => Ok(()),
        false => Err(format!("{what} of {} bytes", text.len())),
    }
}

fn is_near(at: i32) -> bool {
    (-FARTHEST..=FARTHEST).contains(&at)
}

/// A place may be empty, as that of a window that shows nothing yet.
fn place(at: &Rect, what: &str) -> Result<(), String> {
    let sides = [at.left, at.top, at.right, at.bottom];
    let is_near = sides.iter().all(|side| is_near(*side));
    let is_side = |first: i32, last: i32| (0..=LONGEST_SIDE).contains(&(last - first));
    // The differences are of numbers that are near, so they are numbers too.
    match is_near && is_side(at.left, at.right) && is_side(at.top, at.bottom) {
        true => Ok(()),
        false => Err(format!("{what} at {sides:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        AppDescribed, CursorImage, MenuPlace, Popup, WindowCall, WindowCursor, WindowOrder,
        WindowUpdated,
    };
    use crate::{decode, encode};
    use dsx_protocol::control::{TaskRemoved, TaskUpdated};

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn window(change: impl FnOnce(&mut WindowUpdated, &mut TaskUpdated)) -> Body {
        let mut window = TaskUpdated {
            task_id: 7,
            bounds: Some(rect(-10, 0, 630, 480)),
            package_name: "notepad.exe".to_owned(),
            label: "Untitled".to_owned(),
            ..TaskUpdated::default()
        };
        let mut told = WindowUpdated::default();
        change(&mut told, &mut window);
        told.window = Some(window);
        Body::WindowUpdated(told)
    }

    #[test]
    fn x_fr9_news_of_a_window_that_can_be_are_taken() {
        let menu = Popup {
            left: 4,
            top: 20,
            ..Popup::default()
        };
        let call = |call| {
            Body::WindowCall(WindowCall {
                window_id: 7,
                call: Some(call),
            })
        };
        for body in [
            window(|_, _| {}),
            // One that shows nothing yet.
            window(|_, window| window.bounds = Some(rect(5, 5, 5, 5))),
            window(|told, _| (told.parent_id, told.popup) = (3, Some(menu.into()))),
            Body::WindowRemoved(TaskRemoved { task_id: 7 }),
            call(Call::Maximize(true)),
            call(Call::Menu(MenuPlace { x: -3, y: 9 })),
            Body::WindowOrder(WindowOrder {
                window_ids: vec![7, 3, 9],
            }),
            Body::AppDescribed(AppDescribed {
                app_id: "notepad.exe".to_owned(),
                ..AppDescribed::default()
            }),
        ] {
            assert_eq!(news(&body), Ok(()), "{body:?}");
            // As it comes.
            assert_eq!(decode(&encode(body.clone())).unwrap(), body);
        }
    }

    #[test]
    fn x_fr9_what_no_window_is_is_refused_and_nothing_breaks() {
        let pointer = |width, height, len| {
            Body::WindowCursor(WindowCursor {
                window_id: 7,
                shape: CursorShape::Image as i32,
                image: Some(CursorImage {
                    width,
                    height,
                    rgba: vec![0; len].into(),
                    ..CursorImage::default()
                }),
            })
        };
        assert_eq!(news(&pointer(2, 2, 16)), Ok(()));
        let order = |window_ids| Body::WindowOrder(WindowOrder { window_ids });
        for body in [
            Body::WindowUpdated(WindowUpdated::default()),
            window(|_, window| window.task_id = 0),
            window(|_, window| window.task_id = i32::MIN),
            window(|_, window| window.bounds = None),
            window(|_, window| window.bounds = Some(rect(i32::MIN, 0, i32::MAX, 1))),
            window(|_, window| window.bounds = Some(rect(10, 0, 0, 1))),
            window(|_, window| window.bounds = Some(rect(0, 0, LONGEST_SIDE + 1, 1))),
            window(|_, window| window.label = "a".repeat(LONGEST_TITLE + 1)),
            window(|_, window| window.package_name = "a".repeat(LONGEST_NAME + 1)),
            window(|_, window| window.max_width = u32::MAX),
            window(|told, _| told.parent_id = 7),
            window(|told, _| told.parent_id = -1),
            window(|told, _| told.popup = Some(Popup::default().into())),
            window(|told, _| {
                told.parent_id = 3;
                let inside_out = Popup {
                    body: Some(rect(10, 0, 0, 1)),
                    ..Popup::default()
                };
                told.popup = Some(inside_out.into());
            }),
            window(|told, _| {
                told.parent_id = 3;
                let far = Popup {
                    left: i32::MAX,
                    ..Popup::default()
                };
                told.popup = Some(far.into());
            }),
            Body::WindowRemoved(TaskRemoved::default()),
            Body::WindowCall(WindowCall {
                window_id: 7,
                call: None,
            }),
            Body::WindowCall(WindowCall {
                window_id: 7,
                call: Some(Call::Resize(99)),
            }),
            pointer(2, 2, 15),
            pointer(0, 2, 0),
            pointer(u32::MAX, u32::MAX, 4),
            // Sides whose length is 0 where a number goes around.
            pointer(1 << 31, 1 << 31, 0),
            pointer(LARGEST_POINTER + 1, 1, (LARGEST_POINTER as usize + 1) * 4),
            Body::AppDescribed(AppDescribed::default()),
            order(vec![1, 2, 1]),
            order(vec![0]),
            order((1..=MOST_WINDOWS as i32 + 1).collect()),
            // What the host says is nothing for a guest to say.
            Body::WindowConfigure(Default::default()),
        ] {
            assert!(news(&body).is_err(), "{body:?}");
        }
    }
}
