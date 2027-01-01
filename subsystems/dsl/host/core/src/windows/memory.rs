//! The memory of the apps' own that a guest lent this program, and the frames made of it.
//!
//! The guest lends the pages of an app's buffer once and then names it in the frames. A frame
//! waits here until every buffer it names has arrived and its window can take one. When the next
//! one comes first, the two become one: what changed in either is shown. Each frame is answered
//! once nothing reads it any more, which gives its buffers back to the app.
//!
//! Nothing a guest says is trusted: a buffer that is not inside the pages it was lent in, or a
//! frame of buffers nobody lent, is not shown.

use std::collections::HashMap;
use std::sync::Arc;

use dsx_guest_windows::types::{
    LentBuffer, LentBufferGone, MemoryFrame as ToldFrame, MemoryLayer as ToldLayer,
};
use dsx_protocol::control::Rect;
use dsx_window::compositor::frame_damage::DamageRect;
use dsx_window::compositor::memory_frames::{MemoryLayer, PixelOrder, Turn};

/// The most pixels a window or a buffer has on a side. No GPU has a larger texture.
const MOST_PIXELS: u32 = 16_384;

/// The most surfaces a window is made of. Real ones have a handful.
const MOST_LAYERS: usize = 256;

/// Pages a guest lent, as this process has them. They stay readable while this is there.
pub trait Pages {
    /// Where the guest's program has them.
    fn address(&self) -> u64;
    fn at(&self) -> *const u8;
    fn length(&self) -> usize;
}

/// An app's buffer in the pages it was lent in.
#[derive(Debug)]
pub struct Picture<M> {
    pages: M,
    offset: usize,
    stride: usize,
    size: (u32, u32),
    order: PixelOrder,
    /// Its fourth channel means nothing.
    opaque: bool,
}

/// What a DRM format is to the window layer: the order of its bytes, and whether its fourth
/// channel means nothing.
fn order_of(fourcc: u32) -> Option<(PixelOrder, bool)> {
    Some(match &fourcc.to_le_bytes() {
        b"AR24" => (PixelOrder::Bgra, false),
        b"XR24" => (PixelOrder::Bgra, true),
        b"AB24" => (PixelOrder::Rgba, false),
        b"XB24" => (PixelOrder::Rgba, true),
        b"RG16" => (PixelOrder::Rgb565, true),
        _ => return None,
    })
}

impl<M: Pages> Picture<M> {
    /// The buffer `told` describes in `pages`, when it lies in them.
    fn new(told: &LentBuffer, pages: M) -> Option<Picture<M>> {
        let (order, opaque) = order_of(told.fourcc)?;
        let size = (told.width, told.height);
        let sides = 1..=MOST_PIXELS;
        let offset = usize::try_from(told.offset).ok()?;
        let picture = Picture {
            offset,
            stride: told.stride as usize,
            size,
            order,
            opaque,
            pages,
        };
        let fits = picture.pages.address() == told.address
            && picture.pages.length() as u64 == told.length
            && sides.contains(&size.0)
            && sides.contains(&size.1)
            && picture.whole(0)?.fits();
        fits.then_some(picture)
    }

    /// All of it, as a layer of a frame.
    fn whole(&self, key: u64) -> Option<MemoryLayer> {
        let len = self.pages.length().checked_sub(self.offset)?;
        Some(MemoryLayer {
            key,
            // SAFETY: not past the end of the pages, as the line above found.
            pixels: unsafe { self.pages.at().add(self.offset) },
            len,
            stride: self.stride,
            size: self.size,
            order: self.order,
            crop: [0.0, 0.0, self.size.0 as f32, self.size.1 as f32],
            place: [0, 0, self.size.0 as i32, self.size.1 as i32],
            turn: Turn::default(),
            opaque: self.opaque,
            changed: None,
        })
    }
}

/// Where a layer or a frame differs from the one before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Changed {
    Nowhere,
    Part(DamageRect),
    Anywhere,
}

impl Changed {
    fn and(self, other: Changed) -> Changed {
        match (self, other) {
            (Changed::Anywhere, _) | (_, Changed::Anywhere) => Changed::Anywhere,
            (Changed::Nowhere, other) | (other, Changed::Nowhere) => other,
            (Changed::Part(a), Changed::Part(b)) => Changed::Part([
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]),
        }
    }

    /// As the window layer has it, moved down by `down`.
    fn told(self, down: i32) -> Option<DamageRect> {
        match self {
            Changed::Nowhere => Some([0; 4]),
            Changed::Part([left, top, right, bottom]) => Some([
                left,
                top.saturating_add(down),
                right,
                bottom.saturating_add(down),
            ]),
            Changed::Anywhere => None,
        }
    }
}

fn side(rect: Rect) -> DamageRect {
    [rect.left, rect.top, rect.right, rect.bottom]
}

/// What a layer shows.
#[derive(Debug)]
enum Source<M> {
    /// One color: premultiplied red, green, blue and alpha.
    Color([u8; 4]),
    /// A buffer whose pages are on their way.
    Coming(u32),
    There(Arc<Picture<M>>),
}

#[derive(Debug)]
struct Layer<M> {
    source: Source<M>,
    crop: [f32; 4],
    place: DamageRect,
    opaque: bool,
    turn: Turn,
    surface: u32,
    changed: Changed,
}

/// How the guest numbers a turn.
fn turn_of(number: u32) -> Turn {
    let turn = |flip_x, flip_y, quarter| Turn {
        flip_x,
        flip_y,
        quarter,
    };
    match number {
        1 => turn(true, false, false),
        2 => turn(false, true, false),
        3 => turn(true, true, false),
        4 => turn(false, false, true),
        5 => turn(true, false, true),
        6 => turn(false, true, true),
        7 => turn(true, true, true),
        _ => Turn::default(),
    }
}

/// A frame of a window that nothing is missing of.
#[derive(Debug)]
pub struct Frame<M> {
    pub display: u32,
    /// The guest's number of it.
    pub number: u64,
    /// In pixels.
    pub size: (u32, u32),
    layers: Vec<Layer<M>>,
    changed: Changed,
}

impl<M: Pages> Frame<M> {
    fn new(told: ToldFrame, source: impl Fn(u32) -> Option<Source<M>>) -> Option<Frame<M>> {
        let sides = 1..=MOST_PIXELS;
        let fits = sides.contains(&told.width) && sides.contains(&told.height);
        if !fits || told.layers.len() > MOST_LAYERS {
            return None;
        }
        let layer = |layer: ToldLayer| {
            let one_color = layer.image == 0;
            Some(Layer {
                source: if one_color {
                    Source::Color(layer.color.to_le_bytes())
                } else {
                    source(layer.image)?
                },
                crop: if one_color {
                    [0.0, 0.0, 1.0, 1.0]
                } else {
                    [layer.left, layer.top, layer.right, layer.bottom]
                },
                place: side(layer.place?),
                opaque: layer.opaque,
                turn: turn_of(layer.turn),
                surface: layer.surface,
                changed: layer.changed.map_or(Changed::Nowhere, |part| {
                    // The one pixel is another when it changed at all.
                    if one_color {
                        Changed::Anywhere
                    } else {
                        Changed::Part(side(part))
                    }
                }),
            })
        };
        Some(Frame {
            display: told.display_id,
            number: told.frame,
            size: (told.width, told.height),
            layers: told.layers.into_iter().map(layer).collect::<Option<_>>()?,
            changed: (told.changed).map_or(Changed::Anywhere, |part| Changed::Part(side(part))),
        })
    }

    fn is_whole(&self) -> bool {
        !(self.layers.iter()).any(|layer| matches!(layer.source, Source::Coming(_)))
    }

    /// The buffer `image` arrived, or (`None`) never will.
    fn arrived(&mut self, image: u32, picture: Option<&Arc<Picture<M>>>) -> bool {
        for layer in &mut self.layers {
            if matches!(layer.source, Source::Coming(waits) if waits == image) {
                match picture {
                    Some(picture) => layer.source = Source::There(Arc::clone(picture)),
                    None => return false,
                }
            }
        }
        true
    }

    /// This frame is shown and `before`, which came before it, is not.
    fn after(&mut self, before: &Frame<M>) {
        self.changed = if self.size == before.size {
            self.changed.and(before.changed)
        } else {
            Changed::Anywhere
        };
        for layer in &mut self.layers {
            let was = (before.layers.iter()).find(|was| was.surface == layer.surface);
            layer.changed = match was {
                Some(was) => layer.changed.and(was.changed),
                // What it was in the frame before that one is not known here.
                None => Changed::Anywhere,
            };
        }
    }

    /// Nothing is known of what the window shows.
    fn renew(&mut self) {
        self.changed = Changed::Anywhere;
        for layer in &mut self.layers {
            layer.changed = Changed::Anywhere;
        }
    }

    /// The layers as the window layer draws them, `down` pixels from the window's top, where its
    /// title bar is. They point into the apps' memory, which stays while this frame does.
    pub fn layers(&self, down: u32) -> Vec<MemoryLayer> {
        let down = i32::try_from(down).unwrap_or(0);
        (self.layers.iter())
            .filter_map(|layer| {
                let key = u64::from(layer.surface);
                let mut shown = match &layer.source {
                    Source::Color(color) => MemoryLayer {
                        key,
                        pixels: color.as_ptr(),
                        len: color.len(),
                        stride: color.len(),
                        size: (1, 1),
                        order: PixelOrder::Rgba,
                        crop: layer.crop,
                        place: layer.place,
                        turn: layer.turn,
                        opaque: layer.opaque,
                        changed: None,
                    },
                    Source::There(picture) => picture.whole(key)?,
                    Source::Coming(_) => return None,
                };
                let [left, top, right, bottom] = layer.place;
                shown.crop = layer.crop;
                shown.place = [
                    left,
                    top.saturating_add(down),
                    right,
                    bottom.saturating_add(down),
                ];
                shown.turn = layer.turn;
                shown.opaque |= layer.opaque;
                shown.changed = layer.changed.told(0);
                Some(shown)
            })
            .collect()
    }

    /// Where it differs from the frame shown before, `down` pixels lower as [`Frame::layers`].
    pub fn changed(&self, down: u32) -> Option<DamageRect> {
        self.changed.told(i32::try_from(down).unwrap_or(0))
    }
}

/// What has to be done after something was heard.
#[derive(Debug)]
pub enum Do<M> {
    /// The guest is told that the buffer's pages arrived, so that it lends the next.
    Taken(u32),
    /// The guest is told that this frame of the display, and those before it, are read.
    Read { display: u32, frame: u64 },
    /// The frame goes to its window, and [`Pictures::drawn`] hears when it is there.
    Draw(Frame<M>),
    /// Something a guest did wrong, for the log.
    Say(String),
}

struct Coming {
    told: LentBuffer,
    /// The app has let it go already: only the frames that wait still need it.
    gone: bool,
}

struct Display<M> {
    /// Its window takes frames.
    open: bool,
    /// The frame that is drawn now.
    drawing: Option<u64>,
    waits: Option<Frame<M>>,
    /// What the window shows is not known: the next frame is shown whole.
    lost: bool,
    /// The last frame that is drawn or given up, and the last the guest was told of.
    finished: u64,
    answered: u64,
}

impl<M> Default for Display<M> {
    fn default() -> Self {
        Display {
            open: false,
            drawing: None,
            waits: None,
            lost: true,
            finished: 0,
            answered: 0,
        }
    }
}

/// One guest's lent buffers and its windows' frames.
pub struct Pictures<M> {
    there: HashMap<u32, Arc<Picture<M>>>,
    /// The one buffer that is on its way: a guest lends one at a time.
    coming: Option<Coming>,
    /// Pages that arrived before the guest's word of them.
    early: Option<M>,
    displays: HashMap<u32, Display<M>>,
}

impl<M> Default for Pictures<M> {
    fn default() -> Self {
        Pictures {
            there: HashMap::new(),
            coming: None,
            early: None,
            displays: HashMap::new(),
        }
    }
}

impl<M: Pages> Pictures<M> {
    /// The guest said which buffer it lends next.
    pub fn lent(&mut self, told: LentBuffer) -> Vec<Do<M>> {
        let mut done = Vec::new();
        if let Some(before) = self.coming.take() {
            // Only a guest that does not keep to the order gets here.
            done.push(Do::Say(format!(
                "the pages of buffer {} never came",
                before.told.image
            )));
            self.settle(before, None, &mut done);
        }
        let coming = Coming { told, gone: false };
        match self.early.take() {
            Some(pages) => self.settle(coming, Some(pages), &mut done),
            None => self.coming = Some(coming),
        }
        done
    }

    /// Lent pages arrived.
    pub fn arrived(&mut self, pages: M) -> Vec<Do<M>> {
        let mut done = Vec::new();
        match self.coming.take() {
            Some(coming) => self.settle(coming, Some(pages), &mut done),
            None => self.early = Some(pages),
        }
        done
    }

    /// The pages of the buffer that was on its way are here, or will not come.
    fn settle(&mut self, coming: Coming, pages: Option<M>, done: &mut Vec<Do<M>>) {
        let image = coming.told.image;
        let picture = pages.and_then(|pages| {
            let picture = Picture::new(&coming.told, pages).map(Arc::new);
            if picture.is_none() {
                done.push(Do::Say(format!(
                    "buffer {image} does not lie in the pages it was lent in"
                )));
            }
            picture
        });
        done.push(Do::Taken(image));
        for (id, display) in &mut self.displays {
            let kept =
                (display.waits.as_mut()).is_none_or(|frame| frame.arrived(image, picture.as_ref()));
            if let Some(frame) = display.waits.take_if(|_| !kept) {
                display.lost = true;
                display.finished = display.finished.max(frame.number);
            }
            display.next(*id, done);
        }
        if let Some(picture) = picture.filter(|_| !coming.gone) {
            self.there.insert(image, picture);
        }
    }

    /// The app's buffer is no more.
    pub fn gone(&mut self, gone: LentBufferGone) -> Vec<Do<M>> {
        let mut done = Vec::new();
        self.there.remove(&gone.image);
        if self
            .coming
            .as_ref()
            .is_some_and(|coming| coming.told.image == gone.image)
        {
            if gone.never_lent {
                if let Some(coming) = self.coming.take() {
                    self.settle(coming, None, &mut done);
                }
            } else if let Some(coming) = self.coming.as_mut() {
                coming.gone = true;
            }
        }
        done
    }

    /// A window's next frame.
    pub fn frame(&mut self, told: ToldFrame) -> Vec<Do<M>> {
        let mut done = Vec::new();
        let (id, number) = (told.display_id, told.frame);
        let source = |image: u32| {
            if let Some(picture) = self.there.get(&image) {
                return Some(Source::There(Arc::clone(picture)));
            }
            let coming = self.coming.as_ref()?;
            (coming.told.image == image).then_some(Source::Coming(image))
        };
        let frame = Frame::new(told, source);
        let display = self.displays.entry(id).or_default();
        match frame {
            Some(mut frame) => {
                if display.lost {
                    frame.renew();
                } else if let Some(before) = &display.waits {
                    frame.after(before);
                }
                if let Some(before) = display.waits.replace(frame) {
                    display.finished = display.finished.max(before.number);
                }
            }
            None => {
                done.push(Do::Say(format!("a frame of display {id} makes no picture")));
                display.lost = true;
                display.finished = display.finished.max(number);
            }
        }
        display.next(id, &mut done);
        done
    }

    /// The window of `display` takes frames from now on.
    pub fn open(&mut self, display: u32) -> Vec<Do<M>> {
        let mut done = Vec::new();
        let shown = self.displays.entry(display).or_default();
        shown.open = true;
        shown.next(display, &mut done);
        done
    }

    /// The window of `display` is gone, and with it what it still had to show.
    pub fn close(&mut self, display: u32) {
        self.displays.remove(&display);
    }

    /// The frame `number` of `display` is in its window, or (`shown` false) could not be shown.
    pub fn drawn(&mut self, display: u32, number: u64, shown: bool) -> Vec<Do<M>> {
        let mut done = Vec::new();
        let Some(of) = self.displays.get_mut(&display) else {
            return done;
        };
        if of.drawing != Some(number) {
            return done;
        }
        of.drawing = None;
        if !shown {
            of.lost = true;
            if let Some(frame) = of.waits.as_mut() {
                frame.renew();
            }
        }
        of.finished = of.finished.max(number);
        of.next(display, &mut done);
        done
    }
}

impl<M: Pages> Display<M> {
    /// Draws the frame that waits, when nothing is missing and the one before is done, and tells
    /// the guest how far its frames are read. That counts for the frames before one too, so it is
    /// never beyond a frame that is still to be read.
    fn next(&mut self, id: u32, done: &mut Vec<Do<M>>) {
        let waits = self.waits.as_ref().map(|frame| frame.number);
        let first = self.drawing.into_iter().chain(waits).min();
        let read = first.map_or(self.finished, |first| {
            self.finished.min(first.saturating_sub(1))
        });
        if read > self.answered {
            self.answered = read;
            done.push(Do::Read {
                display: id,
                frame: read,
            });
        }
        if !self.open || self.drawing.is_some() {
            return;
        }
        if let Some(frame) = self.waits.take_if(|frame| frame.is_whole()) {
            self.drawing = Some(frame.number);
            self.lost = false;
            done.push(Do::Draw(frame));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pages of this process, at an address of the guest's.
    #[derive(Debug)]
    struct Own(u64, Vec<u8>);

    impl Pages for Own {
        fn address(&self) -> u64 {
            self.0
        }
        fn at(&self) -> *const u8 {
            self.1.as_ptr()
        }
        fn length(&self) -> usize {
            self.1.len()
        }
    }

    fn pages(address: u64) -> Own {
        Own(address, vec![7; 4096])
    }

    /// A buffer of 10 by 5 pixels.
    fn buffer(image: u32, address: u64) -> LentBuffer {
        LentBuffer {
            image,
            address,
            length: 4096,
            offset: 16,
            stride: 48,
            width: 10,
            height: 5,
            fourcc: u32::from_le_bytes(*b"XR24"),
        }
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Option<Rect> {
        Some(Rect {
            left,
            top,
            right,
            bottom,
        })
    }

    fn frame(number: u64, image: u32, changed: Option<Rect>) -> ToldFrame {
        ToldFrame {
            display_id: 9,
            frame: number,
            width: 10,
            height: 5,
            layers: vec![ToldLayer {
                image,
                right: 10.0,
                bottom: 5.0,
                place: rect(0, 0, 10, 5),
                opaque: true,
                surface: 1,
                changed,
                ..Default::default()
            }],
            changed,
        }
    }

    /// What was asked, in few words.
    fn told(done: &[Do<Own>]) -> Vec<String> {
        done.iter()
            .map(|one| match one {
                Do::Taken(image) => format!("taken {image}"),
                Do::Read { frame, .. } => format!("read {frame}"),
                Do::Draw(frame) => format!("draw {} {:?}", frame.number, frame.changed),
                Do::Say(_) => "say".to_owned(),
            })
            .collect()
    }

    #[test]
    fn l_fr4_an_apps_buffer_is_read_where_the_app_drew_it() {
        let mut pictures = Pictures::default();
        assert!(pictures.lent(buffer(1, 0x1000)).is_empty());
        let own = pages(0x1000);
        let first = own.at();
        assert_eq!(told(&pictures.arrived(own)), ["taken 1"]);
        pictures.open(9);
        let done = pictures.frame(frame(1, 1, None));
        let [Do::Draw(shown)] = &done[..] else {
            panic!("{done:?}");
        };
        let layers = shown.layers(30);
        // SAFETY: only compared.
        assert_eq!(layers[0].pixels, unsafe { first.add(16) });
        assert_eq!(layers[0].len, 4080);
        assert!(layers[0].fits());
        // The title bar is above it.
        assert_eq!(layers[0].place, [0, 30, 10, 35]);
        assert_eq!(shown.changed(30), None);
        assert_eq!(told(&pictures.drawn(9, 1, true)), ["read 1"]);
    }

    #[test]
    fn l_fr4_a_frame_waits_for_its_buffer_and_for_its_window() {
        let mut pictures = Pictures::default();
        // The pages may come before the word of them.
        assert!(pictures.arrived(pages(0x1000)).is_empty());
        assert_eq!(told(&pictures.lent(buffer(1, 0x1000))), ["taken 1"]);
        assert!(pictures.frame(frame(1, 1, None)).is_empty());
        assert_eq!(told(&pictures.open(9)), ["draw 1 Anywhere"]);
        pictures.drawn(9, 1, true);

        pictures.lent(buffer(2, 0x9000));
        assert!(pictures.frame(frame(2, 2, rect(1, 1, 2, 2))).is_empty());
        assert_eq!(
            told(&pictures.arrived(pages(0x9000))),
            ["taken 2", "draw 2 Part([1, 1, 2, 2])"]
        );
    }

    #[test]
    fn l_fr4_what_changed_in_a_frame_that_was_not_shown_is_in_the_next() {
        let mut pictures = Pictures::default();
        pictures.lent(buffer(1, 0x1000));
        pictures.arrived(pages(0x1000));
        pictures.open(9);
        pictures.frame(frame(1, 1, None));
        // While the first is drawn, three more come.
        assert!(pictures.frame(frame(2, 1, rect(0, 0, 2, 2))).is_empty());
        assert!(pictures.frame(frame(3, 1, rect(5, 1, 6, 4))).is_empty());
        let done = pictures.drawn(9, 1, true);
        assert_eq!(told(&done), ["read 2", "draw 3 Part([0, 0, 6, 4])"]);
        let Do::Draw(shown) = &done[1] else {
            unreachable!()
        };
        assert_eq!(shown.layers(0)[0].changed, Some([0, 0, 6, 4]));
        // One that could not be shown is made up for.
        pictures.frame(frame(4, 1, rect(0, 0, 1, 1)));
        assert_eq!(
            told(&pictures.drawn(9, 3, false)),
            ["read 3", "draw 4 Anywhere"]
        );
    }

    #[test]
    fn l_fr4_a_buffer_the_app_let_go_stays_for_the_frame_that_waits() {
        let mut pictures = Pictures::default();
        pictures.open(9);
        pictures.lent(buffer(1, 0x1000));
        pictures.frame(frame(1, 1, None));
        let gone = |image, never_lent| LentBufferGone { image, never_lent };
        assert!(pictures.gone(gone(1, false)).is_empty());
        assert_eq!(
            told(&pictures.arrived(pages(0x1000))),
            ["taken 1", "draw 1 Anywhere"]
        );
        // The next frame cannot name it.
        assert_eq!(told(&pictures.frame(frame(2, 1, None))), ["say"]);
        assert_eq!(told(&pictures.drawn(9, 1, true)), ["read 2"]);

        // One that is not lent after all holds up no other.
        pictures.lent(buffer(2, 0x1000));
        pictures.frame(frame(3, 2, None));
        assert_eq!(told(&pictures.gone(gone(2, true))), ["taken 2", "read 3"]);
        pictures.lent(buffer(3, 0x1000));
        assert_eq!(told(&pictures.arrived(pages(0x1000))), ["taken 3"]);
    }

    #[test]
    fn l_fr4_a_buffer_outside_the_pages_it_was_lent_in_is_never_read() {
        let wrong: [fn(&mut LentBuffer); 9] = [
            |told| told.address += 4096,
            |told| told.length = 8192,
            |told| told.offset = 4096 - 47,
            |told| told.offset = u64::MAX,
            |told| told.stride = 39,
            |told| told.stride = u32::MAX,
            |told| told.width = 0,
            |told| told.height = 100,
            |told| told.fourcc = u32::from_le_bytes(*b"NV12"),
        ];
        for (at, wrong) in wrong.iter().enumerate() {
            let mut pictures = Pictures::default();
            pictures.open(9);
            let mut about = buffer(1, 0x1000);
            wrong(&mut about);
            pictures.lent(about);
            // The guest goes on with its other buffers all the same.
            assert_eq!(
                told(&pictures.arrived(pages(0x1000))),
                ["say", "taken 1"],
                "{at}"
            );
            assert_eq!(
                told(&pictures.frame(frame(1, 1, None))),
                ["say", "read 1"],
                "{at}"
            );
        }
    }

    #[test]
    fn l_fr4_a_surface_of_one_color_needs_no_memory() {
        let mut pictures = Pictures::<Own>::default();
        pictures.open(9);
        let mut told = frame(1, 0, None);
        told.layers[0].color = 0xff33_2211;
        let done = pictures.frame(told);
        let [Do::Draw(shown)] = &done[..] else {
            panic!("{done:?}");
        };
        let layers = shown.layers(0);
        assert!(layers[0].fits());
        assert_eq!(layers[0].order, PixelOrder::Rgba);
        // SAFETY: the frame has the four bytes.
        let color = unsafe { std::slice::from_raw_parts(layers[0].pixels, 4) };
        assert_eq!(color, [0x11, 0x22, 0x33, 0xff]);
    }
}
