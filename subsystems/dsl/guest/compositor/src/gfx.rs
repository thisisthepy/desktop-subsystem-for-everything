//! The graphics stream to the host's renderer: what a frame needs of it and nothing more.
//!
//! The renderer is the shared core's (gfxstream), the same one every guest draws through, and
//! this speaks its render control calls as the renderer's own encoder writes them: the call's
//! number and the size of the whole call, then the arguments, each a little-endian word, and a
//! block of data as its length and its bytes. A call that answers is read back before the next.
//!
//! No pixel of a buffer the GPU drew passes here, only the buffer's name; what a program drew
//! with the CPU goes up a changed rectangle at a time, straight from the program's shared
//! memory.

use std::io::{self, Read, Write};

/// The render control calls used, by their numbers in the renderer's definition.
mod call {
    pub const CREATE_COLOR_BUFFER: u32 = 10012;
    pub const CLOSE_COLOR_BUFFER: u32 = 10014;
    pub const UPDATE_COLOR_BUFFER: u32 = 10024;
    pub const OPEN_COLOR_BUFFER: u32 = 10025;
    pub const SET_PUID: u32 = 10033;
    pub const DESTROY_DISPLAY: u32 = 10039;
    pub const SET_DISPLAY_COLOR_BUFFER: u32 = 10040;
    pub const SET_DISPLAY_POSE: u32 = 10044;
    pub const CREATE_COLOR_BUFFER_WITH_HANDLE: u32 = 10048;
    pub const COMPOSE_WITHOUT_POST: u32 = 10060;
    pub const CREATE_DISPLAY_BY_ID: u32 = 10062;
}

pub const GL_RGBA: u32 = 0x1908;
const GL_RGB: u32 = 0x1907;
const GL_BGRA: u32 = 0x80E1;
const GL_RGB565: u32 = 0x8D62;
const GL_RGBA16F: u32 = 0x881A;
const GL_BGR10_A2: u32 = 0x6AF9;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_UNSIGNED_SHORT_565: u32 = 0x8363;

/// What the renderer answers when the image to compose into is still being shown.
const TARGET_BUSY: i32 = -2;

/// A buffer's pixel format by its DRM code.
pub const fn fourcc(name: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*name)
}

pub const ARGB8888: u32 = fourcc(b"AR24");
pub const XRGB8888: u32 = fourcc(b"XR24");
pub const ABGR8888: u32 = fourcc(b"AB24");
pub const XBGR8888: u32 = fourcc(b"XB24");

pub const RGB565: u32 = fourcc(b"RG16");

/// The formats a program's GPU buffer may have.
pub const FORMATS: [u32; 7] = [
    ARGB8888,
    XRGB8888,
    ABGR8888,
    XBGR8888,
    RGB565,
    fourcc(b"AB4H"),
    fourcc(b"AB30"),
];

/// The format the renderer's image of a buffer has. It is the one the guest's Vulkan driver
/// gives the same buffer (`dsx_shared_color_buffer_gl_format`), since whichever comes first
/// makes the image for both.
pub fn image_format(drm: u32) -> Option<u32> {
    Some(match drm {
        ABGR8888 | XBGR8888 => GL_RGBA,
        ARGB8888 | XRGB8888 => GL_BGRA,
        RGB565 => GL_RGB565,
        _ if drm == fourcc(b"AB4H") => GL_RGBA16F,
        _ if drm == fourcc(b"AB30") => GL_BGR10_A2,
        _ => return None,
    })
}

/// Whether a format's fourth channel means nothing.
pub fn is_opaque(drm: u32) -> bool {
    drm == XRGB8888 || drm == XBGR8888 || drm == RGB565
}

/// How the bytes of a format a CPU drew go up as they are: the call's format and type, and the
/// bytes of a pixel (`dsx_cpu_upload.h`).
pub fn upload_format(drm: u32) -> Option<(u32, u32, u32)> {
    Some(match drm {
        ARGB8888 | XRGB8888 | ABGR8888 | XBGR8888 => (GL_RGBA, GL_UNSIGNED_BYTE, 4),
        RGB565 => (GL_RGB, GL_UNSIGNED_SHORT_565, 2),
        _ => return None,
    })
}

/// The image every process of the guest and the host's renderer name one GPU buffer by. The
/// buffer is a dma-buf, whose inode number is the same in every process and never used again
/// while the guest runs (`dsx_shared_color_buffer_handle`).
pub fn shared_image(inode: u64) -> u32 {
    0x8000_0000 | (inode as u32 & 0x7fff_ffff)
}

/// Whether `image` is the name of a GPU buffer ([`shared_image`]) and not one given here.
pub fn is_shared(image: u32) -> bool {
    image & 0x8000_0000 != 0
}

/// Added to a window's number at the renderer for frames that anybody may take a picture of
/// (`DSX_DISPLAY_NO_SECURE_LAYER`): no app of Linux has a window that may not be.
pub const NO_SECURE_LAYER: u32 = 64;

/// A rectangle: left, top, right, bottom.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn sized(width: u32, height: u32) -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn width(&self) -> u32 {
        (self.right - self.left).max(0) as u32
    }

    pub fn height(&self) -> u32 {
        (self.bottom - self.top).max(0) as u32
    }

    pub fn intersect(&self, other: &Rect) -> Rect {
        Rect {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    /// The smallest rectangle around both; an empty one adds nothing.
    pub fn unite(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        Rect {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// How a layer lies over the ones below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    Opaque,
    Premultiplied,
}

/// How a buffer is turned before it is shown, with the renderer's numbers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum Turn {
    #[default]
    None = 0,
    FlipX = 1,
    FlipY = 2,
    Half = 3,
    Quarter = 4,
    FlipXQuarter = 5,
    FlipYQuarter = 6,
    ThreeQuarters = 7,
}

/// One layer of a window's frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComposeLayer {
    /// The surface it is, which a frame may show from another image than the one before.
    pub surface: u32,
    pub image: u32,
    /// Where it goes in the frame.
    pub place: Rect,
    /// The part of the image shown: left, top, right, bottom in its pixels.
    pub crop: [f32; 4],
    pub blend: Blend,
    pub turn: Turn,
    /// Where the image differs from the surface's last one, in its pixels; `None` for nowhere.
    pub changed: Option<Rect>,
}

/// What the renderer reads to compose a frame: `layers`, back to front, into `target`, with
/// the part of the frame that changed (`None`: all of it).
pub fn compose_request(target: u32, layers: &[ComposeLayer], damage: Option<Rect>) -> Vec<u8> {
    const VERSION: u32 = 2;
    const DEVICE: i32 = 2;
    // "DSDM", the changed part, after the layers.
    const DAMAGE: u32 = 0x4d44_5344;
    let mut out = Vec::with_capacity(16 + layers.len() * 56 + 20);
    // The display it names is not posted to: the frame is posted once it is composed.
    for word in [VERSION, 0, target, layers.len() as u32] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for layer in layers {
        out.extend_from_slice(&layer.image.to_le_bytes());
        out.extend_from_slice(&DEVICE.to_le_bytes());
        let Rect {
            left,
            top,
            right,
            bottom,
        } = layer.place;
        for side in [left, top, right, bottom] {
            out.extend_from_slice(&side.to_le_bytes());
        }
        for side in layer.crop {
            out.extend_from_slice(&side.to_le_bytes());
        }
        let blend: i32 = match layer.blend {
            Blend::Opaque => 1,
            Blend::Premultiplied => 2,
        };
        out.extend_from_slice(&blend.to_le_bytes());
        out.extend_from_slice(&1f32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(layer.turn as i32).to_le_bytes());
    }
    if let Some(damage) = damage {
        out.extend_from_slice(&DAMAGE.to_le_bytes());
        for side in [damage.left, damage.top, damage.right, damage.bottom] {
            out.extend_from_slice(&side.to_le_bytes());
        }
    }
    out
}

/// What came of a composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Composed {
    Done,
    /// The host still shows the target; another one is needed.
    TargetBusy,
}

/// The stream to the renderer.
pub struct Renderer<S> {
    stream: S,
    /// Calls that answer nothing, waiting for one that does.
    out: Vec<u8>,
}

impl<S: Read + Write> Renderer<S> {
    /// Opens the stream: `process` first says who draws, which the renderer closes this
    /// process's images by when it ends, then `stream` carries the calls.
    pub fn open(process: &mut (impl Read + Write), stream: S) -> io::Result<Renderer<S>> {
        // The hello of a process that is given a number.
        process.write_all(&100i32.to_le_bytes())?;
        process.flush()?;
        let mut number = [0u8; 8];
        process.read_exact(&mut number)?;
        let mut renderer = Renderer {
            stream,
            out: Vec::with_capacity(256),
        };
        // The client's flags, before the first call.
        renderer.out.extend_from_slice(&0u32.to_le_bytes());
        renderer.call(call::SET_PUID, &[]);
        let at = renderer.out.len() - 4;
        renderer.out[at..].copy_from_slice(&16u32.to_le_bytes());
        renderer.out.extend_from_slice(&number);
        renderer.flush()?;
        Ok(renderer)
    }

    fn call(&mut self, number: u32, arguments: &[u32]) {
        let size = 8 + 4 * arguments.len() as u32;
        self.out.extend_from_slice(&number.to_le_bytes());
        self.out.extend_from_slice(&size.to_le_bytes());
        for argument in arguments {
            self.out.extend_from_slice(&argument.to_le_bytes());
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.write_all(&self.out)?;
        self.out.clear();
        self.stream.flush()
    }

    fn answer(&mut self) -> io::Result<i32> {
        self.flush()?;
        let mut word = [0u8; 4];
        self.stream.read_exact(&mut word)?;
        Ok(i32::from_le_bytes(word))
    }

    /// Makes an image of the renderer's own naming.
    pub fn create_image(&mut self, width: u32, height: u32, format: u32) -> io::Result<u32> {
        self.call(call::CREATE_COLOR_BUFFER, &[width, height, format]);
        match self.answer()? as u32 {
            0 => Err(io::Error::other(format!(
                "the renderer could not make an image of {width}x{height}"
            ))),
            image => {
                // Opened, so the renderer counts it as this process's and closes it with it.
                self.call(call::OPEN_COLOR_BUFFER, &[image]);
                self.answer().map(|_| image)
            }
        }
    }

    /// Opens the image a GPU buffer is, making it when the program's driver has not yet.
    pub fn open_shared(&mut self, image: u32, size: (u32, u32), format: u32) -> io::Result<()> {
        self.call(call::OPEN_COLOR_BUFFER, &[image]);
        if self.answer()? == 0 {
            return Ok(());
        }
        self.call(
            call::CREATE_COLOR_BUFFER_WITH_HANDLE,
            &[size.0, size.1, format, image],
        );
        self.call(call::OPEN_COLOR_BUFFER, &[image]);
        match self.answer()? {
            0 => Ok(()),
            code => Err(io::Error::other(format!(
                "the renderer did not open the image {image:#x} ({code})"
            ))),
        }
    }

    /// Opens the image a GPU buffer is, which the driver of the app that drew it made. False when
    /// there is none.
    pub fn open_made(&mut self, image: u32) -> io::Result<bool> {
        self.call(call::OPEN_COLOR_BUFFER, &[image]);
        self.answer().map(|code| code == 0)
    }

    pub fn close_image(&mut self, image: u32) -> io::Result<()> {
        self.call(call::CLOSE_COLOR_BUFFER, &[image]);
        self.flush()
    }

    /// Puts `rect` of a buffer of the format `drm` into `image`. `rows` writes its rows, each
    /// without padding, where it is told.
    pub fn update_image(
        &mut self,
        image: u32,
        rect: Rect,
        drm: u32,
        rows: impl FnOnce(&mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>,
    ) -> io::Result<()> {
        let (format, kind, bytes) = upload_format(drm)
            .ok_or_else(|| io::Error::other(format!("no upload for the format {drm:#x}")))?;
        let length = rect.width() * bytes * rect.height();
        self.call(
            call::UPDATE_COLOR_BUFFER,
            &[
                image,
                rect.left as u32,
                rect.top as u32,
                rect.width(),
                rect.height(),
                format,
                kind,
                length,
            ],
        );
        // The size of the call counts its data.
        let size = 8 + 8 * 4 + length;
        let at = self.out.len() - 8 * 4 - 4;
        self.out[at..at + 4].copy_from_slice(&size.to_le_bytes());
        self.flush()?;
        let mut left = length as usize;
        let stream = &mut self.stream;
        let written = rows(&mut |row| {
            let row = &row[..row.len().min(left)];
            left -= row.len();
            stream.write_all(row)
        });
        // The renderer waits for as many bytes as the call said, whatever became of the
        // program's memory.
        if left > 0 {
            let zeros = [0u8; 4096];
            while left > 0 {
                let piece = left.min(zeros.len());
                self.stream.write_all(&zeros[..piece])?;
                left -= piece;
            }
        }
        self.answer()?;
        written
    }

    pub fn compose(&mut self, request: &[u8]) -> io::Result<Composed> {
        let length = request.len() as u32;
        self.call(call::COMPOSE_WITHOUT_POST, &[length, length]);
        let at = self.out.len() - 12;
        self.out[at..at + 4].copy_from_slice(&(16 + length).to_le_bytes());
        self.out.extend_from_slice(request);
        match self.answer()? {
            TARGET_BUSY => Ok(Composed::TargetBusy),
            code if code > 0 => Ok(Composed::Done),
            code => Err(io::Error::other(format!(
                "the renderer refused a composition ({code})"
            ))),
        }
    }

    pub fn create_display(&mut self, display: u32, size: (u32, u32)) -> io::Result<()> {
        self.call(call::CREATE_DISPLAY_BY_ID, &[display]);
        match self.answer()? {
            0 => self.size_display(display, size),
            code => Err(io::Error::other(format!(
                "the renderer could not make display {display} ({code})"
            ))),
        }
    }

    pub fn size_display(&mut self, display: u32, size: (u32, u32)) -> io::Result<()> {
        let anywhere = -1i32 as u32;
        self.call(
            call::SET_DISPLAY_POSE,
            &[display, anywhere, anywhere, size.0, size.1],
        );
        self.answer().map(drop)
    }

    pub fn destroy_display(&mut self, display: u32) -> io::Result<()> {
        self.call(call::DESTROY_DISPLAY, &[display]);
        self.answer().map(drop)
    }

    /// Shows `image` on `display`: the frame the host's window takes next.
    pub fn post(&mut self, display: u32, image: u32) -> io::Result<()> {
        self.call(call::SET_DISPLAY_COLOR_BUFFER, &[display, image]);
        self.answer().map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A renderer that keeps what it is told and answers from a list.
    #[derive(Default)]
    struct Fake {
        told: Vec<u8>,
        answers: Vec<u8>,
    }

    impl Read for Fake {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = buffer.len().min(self.answers.len());
            buffer[..count].copy_from_slice(&self.answers[..count]);
            self.answers.drain(..count);
            Ok(count)
        }
    }

    impl Write for Fake {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.told.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn words(bytes: &[u8]) -> Vec<u32> {
        bytes
            .chunks(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect()
    }

    fn renderer(answers: &[i32]) -> Renderer<Fake> {
        Renderer {
            stream: Fake {
                told: Vec::new(),
                answers: answers.iter().flat_map(|a| a.to_le_bytes()).collect(),
            },
            out: Vec::new(),
        }
    }

    #[test]
    fn lfr4_the_stream_opens_as_the_renderer_expects() {
        let mut process = Fake {
            told: Vec::new(),
            answers: 7u64.to_le_bytes().to_vec(),
        };
        let renderer = Renderer::open(&mut process, Fake::default()).unwrap();
        assert_eq!(words(&process.told), [100]);
        assert_eq!(words(&renderer.stream.told), [0, 10033, 16, 7, 0]);
    }

    #[test]
    fn lfr4_an_update_carries_only_the_rectangle_that_changed() {
        let mut renderer = renderer(&[0]);
        let rect = Rect {
            left: 1,
            top: 2,
            right: 2,
            bottom: 4,
        };
        renderer
            .update_image(9, rect, ARGB8888, |put| {
                put(&[1, 2, 3, 4])?;
                put(&[5, 6, 7, 8])
            })
            .unwrap();
        assert_eq!(
            words(&renderer.stream.told),
            [
                10024,
                48,
                9,
                1,
                2,
                1,
                2,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                8,
                0x0403_0201,
                0x0807_0605
            ]
        );
    }

    #[test]
    fn lfr4_an_update_whose_program_shrank_its_memory_keeps_the_stream_in_step() {
        let mut renderer = renderer(&[0]);
        let failed = renderer.update_image(9, Rect::sized(2, 2), ARGB8888, |_| {
            Err(io::Error::other("gone"))
        });
        assert!(failed.is_err());
        // The head of the call, then as many bytes as it promised.
        assert_eq!(renderer.stream.told.len(), 40 + 16);
    }

    #[test]
    fn lfr4_a_composition_names_its_layers_and_what_changed() {
        let layer = ComposeLayer {
            surface: 1,
            image: 5,
            place: Rect::sized(10, 20),
            crop: [0.0, 0.0, 10.0, 20.0],
            blend: Blend::Premultiplied,
            turn: Turn::None,
            changed: None,
        };
        let request = compose_request(3, &[layer, layer], Some(Rect::sized(4, 4)));
        assert_eq!(request.len(), 16 + 2 * 56 + 20);
        assert_eq!(words(&request)[..6], [2, 0, 3, 2, 5, 2]);
        assert_eq!(&request[16 + 112..16 + 116], b"DSDM");
        let mut renderer = renderer(&[1, TARGET_BUSY]);
        assert_eq!(renderer.compose(&request).unwrap(), Composed::Done);
        let told = words(&renderer.stream.told);
        let length = request.len() as u32;
        assert_eq!(told[..4], [10060, 16 + length, length, length]);
        assert_eq!(renderer.compose(&request).unwrap(), Composed::TargetBusy);
    }

    #[test]
    fn l_fr4_a_buffer_no_driver_made_is_not_the_renderers() {
        let mut renderer = renderer(&[0, -1]);
        assert!(is_shared(shared_image(12)) && !is_shared(12));
        assert!(renderer.open_made(shared_image(12)).unwrap());
        assert!(!renderer.open_made(shared_image(13)).unwrap());
        // It is asked for and never made: its picture would be another's memory.
        assert_eq!(renderer.stream.told.len(), 2 * 12);
    }

    #[test]
    fn lfr4_a_gpu_buffer_has_one_name_in_every_process() {
        assert_eq!(shared_image(12), 0x8000_000c);
        assert_eq!(shared_image(0x1_8000_000c), 0x8000_000c);
        let mut renderer = renderer(&[-1, 0]);
        renderer
            .open_shared(shared_image(12), (64, 32), GL_BGRA)
            .unwrap();
        assert_eq!(
            words(&renderer.stream.told),
            [
                10025,
                12,
                0x8000_000c,
                10048,
                24,
                64,
                32,
                GL_BGRA,
                0x8000_000c,
                10025,
                12,
                0x8000_000c
            ]
        );
    }
}
