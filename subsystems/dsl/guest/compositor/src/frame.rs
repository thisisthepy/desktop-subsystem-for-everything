//! What a window's frame is made of, and how it reaches the host.
//!
//! A window is a tree of surfaces. One surface that fills its window goes to the host as it is:
//! its buffer is the frame. More of them are laid over each other by the host's GPU into one
//! image; this program draws nothing itself. Either way the host is told which part of the
//! frame changed.

use crate::gfx::{Blend, ComposeLayer, Rect, Turn};

/// A surface of the window as it is now, back to front with its siblings.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// Tells the surface apart from the window's others, from frame to frame.
    pub surface: u32,
    /// The renderer's image of its content.
    pub image: u32,
    /// The image's size in pixels.
    pub size: (u32, u32),
    /// The part of the image shown, in its pixels: left, top, right, bottom.
    pub crop: [f32; 4],
    /// Where it is, from the window's top left corner, in the window's own units: left, top,
    /// width, height.
    pub place: [f64; 4],
    pub turn: Turn,
    /// Nothing below it shows through.
    pub opaque: bool,
    /// The host can show the image as it is.
    pub showable: bool,
    /// Its content changed since the last frame, here, in the image's pixels; `None` when it
    /// did not.
    pub changed: Option<Rect>,
}

/// How a frame gets to the host.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Nothing is different from the frame the host has.
    Same,
    /// This image is the frame.
    Post(u32),
    /// The host's GPU lays the layers over each other first.
    Compose {
        layers: Vec<ComposeLayer>,
        /// The part of the frame that differs from the one before it.
        changed: Rect,
    },
}

/// What a layer was in the last frame, without its content.
#[derive(Debug, Clone, PartialEq)]
struct Shape {
    surface: u32,
    place: Rect,
    crop: [f32; 4],
    turn: Turn,
    opaque: bool,
}

/// What the host was last sent for a window, which says what is new in the next frame.
#[derive(Debug, Default)]
pub struct History {
    size: (u32, u32),
    shapes: Vec<Shape>,
}

/// The pixels `value` of the window's units is at `scale`.
fn pixels(value: f64, scale: f64) -> i32 {
    (value * scale).round() as i32
}

/// The size a window has in its own units when the host's is `size` pixels: large enough to
/// fill it.
pub fn units(size: (u32, u32), scale: f64) -> (i32, i32) {
    let up = |pixels: u32| ((f64::from(pixels) / scale) - 1e-6).ceil().max(1.0) as i32;
    (up(size.0), up(size.1))
}

/// The size of a window's frame: what the app drew, or the host's own size when the app drew
/// what it was asked for and only the rounding of its units makes it a little larger.
pub fn frame_size(drawn: (i32, i32), asked: Option<(u32, u32)>, scale: f64) -> (u32, u32) {
    let size = (
        pixels(f64::from(drawn.0), scale).max(1) as u32,
        pixels(f64::from(drawn.1), scale).max(1) as u32,
    );
    match asked {
        Some(asked) if units(asked, scale) == drawn => asked,
        _ => size,
    }
}

/// Where the changed part of a layer's image is in the frame. The part of the image that is shown
/// is the one that lies at the layer's place there, after both were cut to the frame.
fn changed_in_frame(shape: &Shape, changed: &Rect) -> Rect {
    let place = &shape.place;
    let [left, top, right, bottom] = shape.crop;
    if shape.turn != Turn::None || right <= left || bottom <= top {
        return *place;
    }
    let across = place.width() as f32 / (right - left);
    let down = place.height() as f32 / (bottom - top);
    // Scaling mixes a pixel with its neighbours.
    let margin = if across == 1.0 && down == 1.0 { 0 } else { 1 };
    Rect {
        left: place.left + ((changed.left as f32 - left) * across).floor() as i32 - margin,
        top: place.top + ((changed.top as f32 - top) * down).floor() as i32 - margin,
        right: place.left + ((changed.right as f32 - left) * across).ceil() as i32 + margin,
        bottom: place.top + ((changed.bottom as f32 - top) * down).ceil() as i32 + margin,
    }
    .intersect(place)
}

/// Cuts a layer to the frame, its crop with it, so nothing lies outside the target.
fn cut(place: Rect, crop: [f32; 4], turn: Turn, frame: &Rect) -> (Rect, [f32; 4]) {
    let inside = place.intersect(frame);
    if inside == place || turn != Turn::None || inside.is_empty() {
        return (inside, crop);
    }
    let across = (crop[2] - crop[0]) / place.width() as f32;
    let down = (crop[3] - crop[1]) / place.height() as f32;
    (
        inside,
        [
            crop[0] + (inside.left - place.left) as f32 * across,
            crop[1] + (inside.top - place.top) as f32 * down,
            crop[2] - (place.right - inside.right) as f32 * across,
            crop[3] - (place.bottom - inside.bottom) as f32 * down,
        ],
    )
}

impl History {
    /// Forgets the last frame: the next one is new everywhere.
    pub fn forget(&mut self) {
        *self = History::default();
    }

    /// How the frame of `size` pixels made of `layers` (back to front) at `scale` gets to the
    /// host. The plan is taken as carried out.
    pub fn next(&mut self, size: (u32, u32), layers: &[Layer], scale: f64) -> Plan {
        let frame = Rect::sized(size.0, size.1);
        let mut shapes = Vec::with_capacity(layers.len());
        let mut composed = Vec::with_capacity(layers.len());
        let mut kept = Vec::with_capacity(layers.len());
        for layer in layers {
            let [left, top, width, height] = layer.place;
            let whole = Rect {
                left: pixels(left, scale),
                top: pixels(top, scale),
                right: pixels(left + width, scale),
                bottom: pixels(top + height, scale),
            };
            let (place, crop) = cut(whole, layer.crop, layer.turn, &frame);
            if place.is_empty() {
                continue;
            }
            if layer.opaque && place == frame {
                // Everything below it is hidden.
                shapes.clear();
                composed.clear();
                kept.clear();
            }
            shapes.push(Shape {
                surface: layer.surface,
                place,
                crop,
                turn: layer.turn,
                opaque: layer.opaque,
            });
            composed.push(ComposeLayer {
                surface: layer.surface,
                image: layer.image,
                place,
                crop,
                blend: if layer.opaque {
                    Blend::Opaque
                } else {
                    Blend::Premultiplied
                },
                turn: layer.turn,
                changed: layer.changed,
            });
            kept.push(layer);
        }
        let changed = if self.size != size || self.shapes != shapes {
            frame
        } else {
            kept.iter()
                .zip(&shapes)
                .filter_map(|(layer, shape)| {
                    let changed = layer.changed.as_ref()?;
                    Some(changed_in_frame(shape, changed))
                })
                .fold(Rect::default(), |all, one| all.unite(&one))
        };
        self.size = size;
        self.shapes = shapes;
        if changed.is_empty() {
            return Plan::Same;
        }
        if let ([layer], [only]) = (kept.as_slice(), composed.as_slice()) {
            let whole = [0.0, 0.0, layer.size.0 as f32, layer.size.1 as f32];
            if only.place == frame
                && layer.size == size
                && only.crop == whole
                && only.turn == Turn::None
                && layer.showable
            {
                return Plan::Post(only.image);
            }
        }
        Plan::Compose {
            layers: composed,
            changed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(surface: u32, place: [f64; 4], pixels: (u32, u32)) -> Layer {
        Layer {
            surface,
            image: surface * 10,
            size: pixels,
            crop: [0.0, 0.0, pixels.0 as f32, pixels.1 as f32],
            place,
            turn: Turn::None,
            opaque: false,
            showable: true,
            changed: None,
        }
    }

    #[test]
    fn lfr4_one_surface_goes_to_the_host_without_a_copy() {
        let mut history = History::default();
        let mut only = layer(1, [0.0, 0.0, 800.0, 600.0], (1200, 900));
        assert_eq!(
            history.next((1200, 900), &[only.clone()], 1.5),
            Plan::Post(10)
        );
        assert_eq!(history.next((1200, 900), &[only.clone()], 1.5), Plan::Same);
        only.changed = Some(Rect::sized(1, 1));
        assert_eq!(history.next((1200, 900), &[only], 1.5), Plan::Post(10));
    }

    #[test]
    fn lfr4_a_buffer_the_host_cannot_show_is_drawn_over() {
        let mut only = layer(1, [0.0, 0.0, 100.0, 100.0], (100, 100));
        only.showable = false;
        assert!(matches!(
            History::default().next((100, 100), &[only], 1.0),
            Plan::Compose { changed, .. } if changed == Rect::sized(100, 100)
        ));
    }

    #[test]
    fn lfr4_the_shadow_an_app_draws_around_its_window_is_cut_off() {
        // A window of 100 by 100 in a surface with a border of 10 around it.
        let only = layer(1, [-10.0, -10.0, 120.0, 120.0], (120, 120));
        let Plan::Compose { layers, .. } = History::default().next((100, 100), &[only], 1.0) else {
            panic!("the whole surface was posted");
        };
        assert_eq!(layers[0].place, Rect::sized(100, 100));
        assert_eq!(layers[0].crop, [10.0, 10.0, 110.0, 110.0]);
    }

    /// GTK keeps 12 units clear around a window for its own edges, also where the window is said
    /// to be in a frame. The buffer has them, the window has not, so a place in the one is not
    /// the same place in the other.
    #[test]
    fn lfr4_what_changed_in_a_window_with_a_margin_is_drawn_from_its_first_row_on() {
        const MARGIN: f64 = 12.0;
        for scale in [1.0_f64, 1.5, 2.0] {
            let at = |units: f64| (units * scale).round() as i32;
            let size = (at(360.0) as u32, at(600.0) as u32);
            let buffer = (at(384.0) as u32, at(624.0) as u32);
            let mut only = layer(1, [-MARGIN, -MARGIN, 384.0, 624.0], buffer);
            only.showable = false;
            let mut history = History::default();
            history.next(size, &[only.clone()], scale);
            // A button of the header bar, 6 units below the window's top.
            let button = Rect {
                left: at(100.0),
                top: at(6.0),
                right: at(190.0),
                bottom: at(40.0),
            };
            let margin = at(MARGIN);
            only.changed = Some(Rect {
                left: button.left + margin,
                top: button.top + margin,
                right: button.right + margin,
                bottom: button.bottom + margin,
            });
            let Plan::Compose { changed, .. } = history.next(size, &[only], scale) else {
                panic!("a buffer the host cannot show was posted");
            };
            assert_eq!(changed, button, "at {scale}");
        }
    }

    #[test]
    fn lfr4_a_subsurface_changes_only_its_own_part_of_the_window() {
        let mut history = History::default();
        let window = layer(1, [0.0, 0.0, 100.0, 100.0], (100, 100));
        let mut video = layer(2, [20.0, 30.0, 40.0, 20.0], (80, 40));
        let layers = [window.clone(), video.clone()];
        assert!(matches!(
            history.next((100, 100), &layers, 1.0),
            Plan::Compose { changed, .. } if changed == Rect::sized(100, 100)
        ));
        video.changed = Some(Rect {
            left: 0,
            top: 0,
            right: 20,
            bottom: 20,
        });
        let Plan::Compose { changed, layers } =
            history.next((100, 100), &[window.clone(), video.clone()], 1.0)
        else {
            panic!("two surfaces are composed");
        };
        assert_eq!(layers.len(), 2);
        assert_eq!(
            changed,
            Rect {
                left: 20,
                top: 30,
                right: 31,
                bottom: 41
            }
        );
        // It moved: the whole frame is drawn again.
        video.changed = None;
        video.place[0] = 21.0;
        assert!(matches!(
            history.next((100, 100), &[window, video], 1.0),
            Plan::Compose { changed, .. } if changed == Rect::sized(100, 100)
        ));
    }

    #[test]
    fn lfr4_what_an_opaque_surface_covers_is_not_drawn() {
        let below = layer(1, [0.0, 0.0, 50.0, 50.0], (50, 50));
        let mut above = layer(2, [0.0, 0.0, 50.0, 50.0], (50, 50));
        above.opaque = true;
        assert_eq!(
            History::default().next((50, 50), &[below, above], 1.0),
            Plan::Post(20)
        );
    }

    #[test]
    fn lfr4_a_window_fills_the_hosts_size_at_any_scale() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0] {
            for side in 200..420 {
                let asked = (side, side + 7);
                let drawn = units(asked, scale);
                assert!(f64::from(drawn.0) * scale >= f64::from(side) - 1e-3);
                assert_eq!(frame_size(drawn, Some(asked), scale), asked);
            }
        }
        // An app that did not take the size keeps its own.
        assert_eq!(frame_size((300, 200), Some((900, 900)), 1.5), (450, 300));
    }
}
