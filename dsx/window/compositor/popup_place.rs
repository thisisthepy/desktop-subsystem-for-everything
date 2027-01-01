//! Where the popup of a window goes (a menu, a list, a tip), for a desktop that places popups
//! itself: which part of the parent it is beside, which way it grows, and how it may move to stay
//! on the monitor. The desktop knows where the parent is, which an app may not.

use crate::tasks::Bounds;

/// A side or a corner, numbered as `xdg_positioner` numbers its anchors and gravities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum PopupSide {
    #[default]
    Middle = 0,
    Top = 1,
    Bottom = 2,
    Left = 3,
    Right = 4,
    TopLeft = 5,
    BottomLeft = 6,
    TopRight = 7,
    BottomRight = 8,
}

/// How an app wants its popup placed, in the pixels of its parent, from the top left corner of
/// what the parent's app draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct PopupPlace {
    /// The part of the parent the popup is beside.
    pub beside: Bounds,
    /// Which side of that part it is on.
    pub anchor: PopupSide,
    /// Which way it grows from there.
    pub gravity: PopupSide,
    /// How far it is moved from there.
    pub offset: (i32, i32),
    /// What the desktop may do to keep it on the monitor, as `xdg_positioner` numbers it: 1 and 2
    /// slide it across and down, 4 and 8 turn it to the other side.
    pub adjust: u32,
    /// The part of the popup's picture that is placed, in its pixels, where the app draws a shadow
    /// around it; `None` for all of it.
    pub body: Option<Bounds>,
}

impl PopupPlace {
    /// A popup whose top left corner stays at this point.
    pub fn at((left, top): (i32, i32)) -> PopupPlace {
        PopupPlace {
            beside: Bounds {
                left,
                top,
                right: left.saturating_add(1),
                bottom: top.saturating_add(1),
            },
            anchor: PopupSide::TopLeft,
            gravity: PopupSide::BottomRight,
            offset: (0, 0),
            adjust: 0,
            body: None,
        }
    }
}

/// What the desktop is asked, in its units, from the top left corner of the parent's window with
/// its title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedPopup {
    pub size: (i32, i32),
    /// Left, top, width and height of the part it is beside, inside the parent.
    pub beside: (i32, i32, i32, i32),
    pub anchor: PopupSide,
    pub gravity: PopupSide,
    pub offset: (i32, i32),
    pub adjust: u32,
    /// Left, top, width and height of what is placed in the popup's own surface, where that has a
    /// shadow around it.
    pub body: Option<(i32, i32, i32, i32)>,
}

/// `pixels` at a scale in 120ths, in the desktop's units.
fn units_of(pixels: i32, scale: u32) -> i32 {
    (f64::from(pixels) * 120.0 / f64::from(scale.max(1))).round() as i32
}

/// A popup's `body` in its picture, in the desktop's units: left, top, width and height.
pub fn body_units(body: Bounds, scale: u32) -> (i32, i32, i32, i32) {
    let [left, top, right, bottom] =
        [body.left, body.top, body.right, body.bottom].map(|at| units_of(at, scale));
    (left, top, (right - left).max(1), (bottom - top).max(1))
}

/// Asks for a popup of `size` units as `place` says, over a parent at `scale` (in 120ths) whose
/// app draws `content` units, below a title bar `band` units high.
pub fn placed_popup(
    place: &PopupPlace,
    size: (i32, i32),
    content: (i32, i32),
    band: i32,
    scale: u32,
) -> PlacedPopup {
    let beside = place.beside;
    let part = if place.adjust == 0 && *place == PopupPlace::at((beside.left, beside.top)) {
        // A point, at every scale.
        let (left, top) = (units_of(beside.left, scale), units_of(beside.top, scale));
        [left, top, left + 1, top + 1]
    } else {
        [beside.left, beside.top, beside.right, beside.bottom].map(|at| units_of(at, scale))
    };
    // The part may not reach out of the parent; what is lost is made up for by the offset.
    let left = part[0].clamp(0, (content.0 - 1).max(0));
    let top = part[1].clamp(0, (content.1 - 1).max(0));
    let right = part[2].clamp(left + 1, content.0.max(left + 1));
    let bottom = part[3].clamp(top + 1, content.1.max(top + 1));
    use PopupSide::*;
    let across = match place.anchor {
        Left | TopLeft | BottomLeft => part[0] - left,
        Right | TopRight | BottomRight => part[2] - right,
        _ => (part[0] + part[2] - left - right) / 2,
    };
    let down = match place.anchor {
        Top | TopLeft | TopRight => part[1] - top,
        Bottom | BottomLeft | BottomRight => part[3] - bottom,
        _ => (part[1] + part[3] - top - bottom) / 2,
    };
    let body = place.body.map(|body| body_units(body, scale));
    let size = body.map_or(size, |(_, _, width, height)| (width, height));
    PlacedPopup {
        body,
        size: (size.0.max(1), size.1.max(1)),
        beside: (left, top + band, right - left, bottom - top),
        anchor: place.anchor,
        gravity: place.gravity,
        offset: (
            units_of(place.offset.0, scale) + across,
            units_of(place.offset.1, scale) + down,
        ),
        adjust: place.adjust,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr4_a_menu_keeps_the_side_its_app_asked_for() {
        let place = PopupPlace {
            beside: Bounds {
                left: 30,
                top: 0,
                right: 120,
                bottom: 45,
            },
            anchor: PopupSide::BottomLeft,
            gravity: PopupSide::BottomRight,
            offset: (0, 3),
            adjust: 9,
            body: None,
        };
        // At 150%, under a title bar 32 units high.
        let placed = placed_popup(&place, (200, 300), (800, 600), 32, 180);
        assert_eq!(placed.beside, (20, 32, 60, 30));
        assert_eq!(
            (placed.anchor, placed.gravity),
            (PopupSide::BottomLeft, PopupSide::BottomRight)
        );
        assert_eq!(placed.offset, (0, 2));
        // It slides across and turns up or down.
        assert_eq!(placed.adjust, 1 | 8);
        assert_eq!(placed.size, (200, 300));
    }

    #[test]
    fn lfr4_a_desktop_places_the_menu_and_not_the_shadow_around_it() {
        let place = PopupPlace {
            body: Some(Bounds {
                left: 30,
                top: 24,
                right: 330,
                bottom: 474,
            }),
            ..PopupPlace::at((300, 150))
        };
        // At 150%, of a picture of 360 by 516 pixels.
        let placed = placed_popup(&place, (240, 344), (800, 600), 0, 180);
        assert_eq!(placed.size, (200, 300));
        assert_eq!(placed.body, Some((20, 16, 200, 300)));
        assert_eq!(placed.offset, (0, 0));
    }

    #[test]
    fn lfr4_a_popup_outside_its_parent_is_asked_for_from_inside_it() {
        let place = PopupPlace::at((-40, 700));
        let placed = placed_popup(&place, (10, 10), (800, 600), 0, 120);
        assert_eq!(placed.beside, (0, 599, 1, 1));
        assert_eq!(placed.offset, (-40, 101));
    }

    #[test]
    fn lfr4_a_popup_at_a_point_is_there_at_every_scale() {
        for scale in [120, 150, 180, 240] {
            let place = PopupPlace::at((300, 150));
            let placed = placed_popup(&place, (0, 0), (800, 600), 0, scale);
            let at = (units_of(300, scale), units_of(150, scale));
            assert_eq!(placed.beside, (at.0, at.1, 1, 1));
            assert_eq!((placed.offset, placed.size), ((0, 0), (1, 1)));
        }
    }
}
