//! The picture of a guest, for whoever wants to see whether it shows anything: the parts that come are put together, and
//! somebody who asks gets them in a file. It is what the guest's system draws, so it goes nowhere else.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use dsw_nt::screen::{Screen, POINT};
use dsx_base::png::{encode, Rgba};

/// How large the guest's screen is until it is the one of a window of the host's.
const SIZE: (u32, u32) = (1280, 800);

#[derive(Default)]
struct Shown {
    width: u32,
    height: u32,
    /// Blue, green, red and nothing, line after line.
    points: Vec<u8>,
    is_shown: bool,
    /// How many whole pictures came, and how many bytes in all.
    pictures: u64,
    bytes: u64,
    /// What the driver told of itself, and how often each.
    told: HashMap<String, u64>,
}

#[derive(Default)]
pub struct Picture(RefCell<Shown>);

impl Screen for Picture {
    fn size(&self) -> (u32, u32) {
        SIZE
    }

    fn mode(&self, width: u32, height: u32) {
        println!("the guest shows {width} by {height} points");
        let mut shown = self.0.borrow_mut();
        // The last picture stays to be seen when there are none any more.
        if width != 0 && height != 0 {
            (shown.width, shown.height) = (width, height);
            shown.points = vec![0; width as usize * height as usize * POINT];
        }
    }

    fn shown(&self, is_shown: bool) {
        self.0.borrow_mut().is_shown = is_shown;
    }

    fn points(&self, left: u32, line: u32, points: &[u8]) {
        let mut shown = self.0.borrow_mut();
        let at = (line as usize * shown.width as usize + left as usize) * POINT;
        let is_in_line = left as usize + points.len() / POINT <= shown.width as usize;
        shown.bytes += points.len() as u64;
        let into = shown.points.get_mut(at..at + points.len());
        if let Some(into) = into.filter(|_| is_in_line) {
            into.copy_from_slice(points);
        }
    }

    fn whole(&self) {
        self.0.borrow_mut().pictures += 1;
    }

    fn tells(&self, what: &str) {
        let mut shown = self.0.borrow_mut();
        let times = shown.told.entry(what.to_owned()).or_default();
        *times += 1;
        // Some of it comes again with every change of what is shown.
        if *times == 1 {
            println!("the screen's driver: {what}");
        }
    }
}

impl Picture {
    /// The picture as it is now. `None` before there was one.
    fn image(&self) -> Option<Rgba> {
        let shown = self.0.borrow();
        let points = shown.points.chunks_exact(POINT);
        let pixels = points.flat_map(|one| [one[2], one[1], one[0], 0xFF]);
        (shown.pictures > 0).then(|| Rgba {
            width: shown.width,
            height: shown.height,
            pixels: pixels.collect(),
        })
    }

    /// Says what came, and puts the picture as it is now into the file `into`, if one is named.
    pub fn tell(&self, into: Option<&Path>) {
        {
            let shown = self.0.borrow();
            println!(
                "{} pictures of {} by {} points came, {} KiB in all{}",
                shown.pictures,
                shown.width,
                shown.height,
                shown.bytes / 1024,
                match shown.is_shown {
                    true => "",
                    false => ", and the last is not to be seen",
                }
            );
        }
        for (what, times) in self.0.borrow().told.iter().filter(|(_, times)| **times > 1) {
            println!("the screen's driver told {times} times: {what}");
        }
        let Some(into) = into else {
            return;
        };
        let Some(image) = self.image() else {
            println!("there is no picture for {}", into.display());
            return;
        };
        match std::fs::write(into, encode(&image, false)) {
            Ok(()) => println!("the picture is in {}", into.display()),
            Err(why) => println!("the picture did not go into {}: {why}", into.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr5_the_parts_that_come_make_one_picture() {
        let picture = Picture::default();
        picture.mode(3, 2);
        assert!(picture.image().is_none());
        picture.points(1, 1, &[1, 2, 3, 0, 4, 5, 6, 0]);
        // Behind the end of a line, and behind the last one.
        picture.points(2, 0, &[9; 8]);
        picture.points(0, 2, &[9; 4]);
        picture.whole();
        let image = picture.image().unwrap();
        assert_eq!((image.width, image.height), (3, 2));
        let black = [0, 0, 0, 255];
        let expected = [black, black, black, black, [3, 2, 1, 255], [6, 5, 4, 255]];
        assert_eq!(image.pixels, expected.concat());
        // When it shows nothing any more, the last one is still there.
        picture.mode(0, 0);
        assert_eq!(picture.image().unwrap(), image);
    }
}
