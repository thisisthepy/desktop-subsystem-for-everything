//! Lays pictures over each other with the processor, where no GPU does it: on a Linux host whose GPU
//! programs may not use, or that has none.
//!
//! What is drawn is blue, green, red and alpha, the colors multiplied by the alpha, as a desktop of
//! Wayland takes it. Only the part that is out of date is drawn.

use crate::gfx::{Rect, Turn, ABGR8888, ARGB8888, RGB565, XBGR8888, XRGB8888};

/// A picture that something reads. Its memory may be changed by an app meanwhile, which only mixes
/// pixels.
#[derive(Clone, Copy)]
pub struct Source {
    pixels: *const u8,
    stride: usize,
    size: (u32, u32),
    drm: u32,
}

impl Source {
    /// The picture of `size` whose first pixel is `offset` bytes from `pixels`, where `length` bytes may be
    /// read. `None` when it does not lie in them, or has a format nobody shows.
    ///
    /// # Safety
    ///
    /// `length` bytes from `pixels` on may be read for as long as this is used.
    pub unsafe fn new(
        pixels: *const u8,
        length: usize,
        offset: usize,
        stride: usize,
        size: (u32, u32),
        drm: u32,
    ) -> Option<Source> {
        let pixel = match drm {
            ARGB8888 | XRGB8888 | ABGR8888 | XBGR8888 => 4,
            RGB565 => 2,
            _ => return None,
        };
        let row = size.0 as usize * pixel;
        let rows = (size.1 as usize).checked_sub(1)?.checked_mul(stride)?;
        let end = rows.checked_add(row)?.checked_add(offset)?;
        (row > 0 && stride >= row && end <= length).then(|| Source {
            // SAFETY: not past the end, as the line above found.
            pixels: unsafe { pixels.add(offset) },
            stride,
            size,
            drm,
        })
    }

    /// The pixel there, or the nearest there is.
    fn at(&self, x: i32, y: i32) -> [u8; 4] {
        let x = x.clamp(0, self.size.0 as i32 - 1) as usize;
        let y = y.clamp(0, self.size.1 as i32 - 1) as usize;
        let row = y * self.stride;
        // SAFETY: inside the picture, whose rows all lie in the memory ([`Source::new`]).
        unsafe {
            if self.drm == RGB565 {
                let bits = self.pixels.add(row + x * 2).cast::<[u8; 2]>().read();
                let bits = u16::from_le_bytes(bits);
                let wide = |part: u16, bits: u32| {
                    let most = (1u32 << bits) - 1;
                    ((u32::from(part) & most) * 255 / most) as u8
                };
                return [wide(bits, 5), wide(bits >> 5, 6), wide(bits >> 11, 5), 255];
            }
            let [a, b, c, alpha] = self.pixels.add(row + x * 4).cast::<[u8; 4]>().read();
            match self.drm {
                ARGB8888 => [a, b, c, alpha],
                XRGB8888 => [a, b, c, 255],
                ABGR8888 => [c, b, a, alpha],
                _ => [c, b, a, 255],
            }
        }
    }

    /// The color at a point between pixels: the four around it, each by how near it is.
    fn between(&self, x: f32, y: f32) -> [u8; 4] {
        let (left, top) = ((x - 0.5).floor(), (y - 0.5).floor());
        let (across, down) = (x - 0.5 - left, y - 0.5 - top);
        let (left, top) = (left as i32, top as i32);
        let [a, b] = [self.at(left, top), self.at(left + 1, top)];
        let [c, d] = [self.at(left, top + 1), self.at(left + 1, top + 1)];
        std::array::from_fn(|part| {
            let mix = |one: f32, other: f32, share: f32| one + (other - one) * share;
            let above = mix(f32::from(a[part]), f32::from(b[part]), across);
            let below = mix(f32::from(c[part]), f32::from(d[part]), across);
            mix(above, below, down).round() as u8
        })
    }
}

/// What is drawn into.
pub struct Target<'a> {
    pub pixels: &'a mut [u8],
    /// From one row to the next, in bytes.
    pub stride: usize,
    pub size: (u32, u32),
}

/// Where a picture goes, and how.
#[derive(Debug, Clone, Copy)]
pub struct Put {
    pub place: Rect,
    /// The part of the picture shown: left, top, right, bottom in its pixels.
    pub crop: [f32; 4],
    pub turn: Turn,
    /// Nothing below it shows through.
    pub opaque: bool,
}

/// The place in a picture, from 0 to 1 each way, of a place on the screen: the turn the other way round.
fn turned(turn: Turn, across: f32, down: f32) -> (f32, f32) {
    match turn {
        Turn::None => (across, down),
        Turn::FlipX => (1.0 - across, down),
        Turn::FlipY => (across, 1.0 - down),
        Turn::Half => (1.0 - across, 1.0 - down),
        Turn::Quarter => (down, 1.0 - across),
        Turn::FlipXQuarter => (1.0 - down, 1.0 - across),
        Turn::FlipYQuarter => (down, across),
        Turn::ThreeQuarters => (1.0 - down, across),
    }
}

impl Target<'_> {
    fn row(&mut self, y: i32, from: i32, to: i32) -> &mut [u8] {
        let start = y as usize * self.stride;
        &mut self.pixels[start + from as usize * 4..start + to as usize * 4]
    }

    fn whole(&self) -> Rect {
        Rect::sized(self.size.0, self.size.1)
    }

    /// Takes all away in `part`.
    pub fn clear(&mut self, part: &Rect) {
        let part = part.intersect(&self.whole());
        for y in part.top..part.bottom {
            self.row(y, part.left, part.right).fill(0);
        }
    }

    /// Draws `source` over what is there, inside `part` alone.
    pub fn draw(&mut self, source: &Source, put: &Put, part: &Rect) {
        let place = put.place;
        let part = part.intersect(&self.whole()).intersect(&place);
        if part.is_empty() {
            return;
        }
        let [left, top, right, bottom] = put.crop;
        let (wide, high) = (place.width() as f32, place.height() as f32);
        // Pixel for pixel, as nearly every window is.
        let exact = put.turn == Turn::None
            && right - left == wide
            && bottom - top == high
            && left.fract() == 0.0
            && top.fract() == 0.0;
        for y in part.top..part.bottom {
            let row = self.row(y, part.left, part.right);
            for (x, under) in (part.left..part.right).zip(row.chunks_exact_mut(4)) {
                let over = if exact {
                    let (x, y) = (x - place.left, y - place.top);
                    source.at(left as i32 + x, top as i32 + y)
                } else {
                    let across = ((x - place.left) as f32 + 0.5) / wide;
                    let down = ((y - place.top) as f32 + 0.5) / high;
                    let (across, down) = turned(put.turn, across, down);
                    source.between(left + across * (right - left), top + down * (bottom - top))
                };
                let [b, g, r, alpha] = over;
                if put.opaque || alpha == 255 {
                    under.copy_from_slice(&[b, g, r, 255]);
                } else if alpha > 0 || (b | g | r) != 0 {
                    let rest = 255 - u32::from(alpha);
                    for (under, over) in under.iter_mut().zip(over) {
                        let mixed = u32::from(over) + (u32::from(*under) * rest + 127) / 255;
                        *under = mixed.min(255) as u8;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [0, 0, 255, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];
    const NONE: [u8; 4] = [0; 4];

    fn source(pixels: &[[u8; 4]], size: (u32, u32), drm: u32) -> Source {
        let bytes = pixels.as_flattened();
        let stride = size.0 as usize * 4;
        // SAFETY: the pixels outlive the source in each test.
        unsafe { Source::new(bytes.as_ptr(), bytes.len(), 0, stride, size, drm) }.unwrap()
    }

    fn put(place: Rect, crop: [f32; 4]) -> Put {
        Put {
            place,
            crop,
            turn: Turn::None,
            opaque: false,
        }
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Draws on an empty picture of `size`.
    fn drawn(size: (u32, u32), draw: impl FnOnce(&mut Target)) -> Vec<[u8; 4]> {
        let mut pixels = vec![0; size.0 as usize * size.1 as usize * 4];
        draw(&mut Target {
            pixels: &mut pixels,
            stride: size.0 as usize * 4,
            size,
        });
        let pixel = |at: &[u8]| [at[0], at[1], at[2], at[3]];
        pixels.chunks_exact(4).map(pixel).collect()
    }

    #[test]
    fn l_fr4_a_window_without_a_gpu_shows_what_its_app_drew() {
        let own = source(&[RED, BLUE, BLUE, RED], (2, 2), ARGB8888);
        let whole = put(Rect::sized(2, 2), [0.0, 0.0, 2.0, 2.0]);
        let shown = drawn((2, 2), |on| on.draw(&own, &whole, &Rect::sized(2, 2)));
        assert_eq!(shown, [RED, BLUE, BLUE, RED]);
        // Only where it changed.
        let shown = drawn((2, 2), |on| on.draw(&own, &whole, &rect(1, 0, 2, 1)));
        assert_eq!(shown, [NONE, BLUE, NONE, NONE]);
        // The margin around a window is left out.
        let inside = put(Rect::sized(1, 1), [1.0, 1.0, 2.0, 2.0]);
        let shown = drawn((1, 1), |on| on.draw(&own, &inside, &Rect::sized(1, 1)));
        assert_eq!(shown, [RED]);
    }

    #[test]
    fn l_fr4_the_shadow_of_a_menu_lets_what_is_below_through() {
        let half = [0, 0, 0, 128];
        let shown = drawn((3, 1), |on| {
            let all = Rect::sized(3, 1);
            let below = source(&[BLUE], (1, 1), ARGB8888);
            on.draw(&below, &put(rect(1, 0, 2, 1), [0.0, 0.0, 1.0, 1.0]), &all);
            let above = source(&[half, half, NONE], (3, 1), ARGB8888);
            on.draw(&above, &put(all, [0.0, 0.0, 3.0, 1.0]), &all);
        });
        assert_eq!(shown, [half, [127, 0, 0, 255], NONE]);
    }

    #[test]
    fn l_fr4_every_format_an_app_draws_in_has_its_colors() {
        let one = |pixel: [u8; 4], drm| {
            let own = source(&[pixel], (1, 1), drm);
            let all = Rect::sized(1, 1);
            drawn((1, 1), |on| {
                on.draw(&own, &put(all, [0.0, 0.0, 1.0, 1.0]), &all)
            })[0]
        };
        assert_eq!(one([1, 2, 3, 0], XRGB8888), [1, 2, 3, 255]);
        assert_eq!(one([3, 2, 1, 255], ABGR8888), [1, 2, 3, 255]);
        assert_eq!(one([3, 2, 1, 0], XBGR8888), [1, 2, 3, 255]);
        let red = 0xf800_u16.to_le_bytes();
        // SAFETY: the two bytes outlive the source.
        let own = unsafe { Source::new(red.as_ptr(), 2, 0, 2, (1, 1), RGB565) }.unwrap();
        let all = Rect::sized(1, 1);
        let shown = drawn((1, 1), |on| {
            on.draw(&own, &put(all, [0.0, 0.0, 1.0, 1.0]), &all)
        });
        assert_eq!(shown, [RED]);
    }

    #[test]
    fn l_fr4_a_turned_picture_stands_as_its_app_means_it() {
        // Red at the top left of what the app drew, one pixel to the right of blue.
        let own = source(&[RED, BLUE], (2, 1), ARGB8888);
        let turned = |turn, size: (u32, u32)| {
            let all = Rect::sized(size.0, size.1);
            let put = Put {
                turn,
                ..put(all, [0.0, 0.0, 2.0, 1.0])
            };
            drawn(size, |on| on.draw(&own, &put, &all))
        };
        assert_eq!(turned(Turn::FlipX, (2, 1)), [BLUE, RED]);
        assert_eq!(turned(Turn::FlipY, (2, 1)), [RED, BLUE]);
        assert_eq!(turned(Turn::Half, (2, 1)), [BLUE, RED]);
        // Clockwise, what was left is on top.
        assert_eq!(turned(Turn::Quarter, (1, 2)), [RED, BLUE]);
        assert_eq!(turned(Turn::ThreeQuarters, (1, 2)), [BLUE, RED]);
    }

    #[test]
    fn l_fr4_a_picture_outside_its_memory_is_none() {
        let memory = [0u8; 64];
        // SAFETY: the memory outlives each.
        let is = |offset, stride, size| unsafe {
            Source::new(memory.as_ptr(), 64, offset, stride, size, ARGB8888).is_some()
        };
        assert!(is(0, 16, (4, 4)));
        for (offset, stride, size) in [
            (4, 16, (4, 4)),
            (0, 16, (4, 5)),
            (0, 12, (4, 4)),
            (0, 16, (0, 4)),
            (0, 16, (4, 0)),
            (usize::MAX, 16, (4, 4)),
            (0, usize::MAX, (4, 4)),
        ] {
            assert!(!is(offset, stride, size), "{offset} {stride} {size:?}");
        }
    }
}
