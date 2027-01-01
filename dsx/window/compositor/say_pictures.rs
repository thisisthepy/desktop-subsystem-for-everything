// Copyright 2026 The DSX Authors
// SPDX-License-Identifier: Apache-2.0

//! For a test: what a frame has at a few points, said of the texture a window is given. The
//! renderer says the same before the frame leaves it (`dsx_say_pictures.h`), so a window without
//! its picture shows which of the two lost it. Only where `DSX_SAY_PICTURES` is set, since each
//! read waits for the GPU.

use std::sync::OnceLock;

/// Whether the pictures of windows are said.
pub fn says_pictures() -> bool {
    static SAYS: OnceLock<bool> = OnceLock::new();
    *SAYS.get_or_init(|| std::env::var_os("DSX_SAY_PICTURES").is_some())
}

/// The frames of a window that are read: its first ones, and some once it goes on.
pub fn says_frame(number: u64) -> bool {
    matches!(number, 1 | 2 | 10 | 60)
}

/// The pixels of `rgba`, rows without a gap: near the lower left corner, in the middle and near
/// the upper right corner.
pub fn points_of(rgba: &[u8], (width, height): (u32, u32)) -> String {
    if width == 0 || height == 0 {
        return "nothing".to_owned();
    }
    const IN: u32 = 24;
    let (right, bottom) = (width - 1, height - 1);
    let points = [
        (IN.min(right), bottom.saturating_sub(IN)),
        (width / 2, height / 2),
        (right.saturating_sub(IN), IN.min(bottom)),
    ];
    let said = points.map(|(x, y)| {
        let at = (y as usize * width as usize + x as usize) * 4;
        match rgba.get(at..at + 4) {
            Some([red, green, blue, alpha]) => {
                format!("{x},{y}={red:02x}{green:02x}{blue:02x}{alpha:02x}")
            }
            _ => format!("{x},{y}=?"),
        }
    });
    said.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr8_a_frame_is_said_at_the_same_points_as_the_renderer_says_it() {
        let mut rgba = vec![0; 100 * 80 * 4];
        let at = |x: usize, y: usize| (y * 100 + x) * 4;
        rgba[at(24, 55)..][..4].copy_from_slice(&[0x33, 0x33, 0x33, 0xff]);
        rgba[at(75, 24)..][..4].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(
            points_of(&rgba, (100, 80)),
            "24,55=333333ff 50,40=00000000 75,24=01020304"
        );
        assert_eq!(points_of(&[], (0, 0)), "nothing");
        assert_eq!(points_of(&[9; 4], (1, 1)), ["0,0=09090909"; 3].join(" "));
    }
}
