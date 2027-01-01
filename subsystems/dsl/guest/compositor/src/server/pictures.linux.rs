//! Where the pictures of windows are kept and laid over each other: by the host's renderer,
//! which this program reaches over a stream, by the GPU itself, where the host lets the guest's
//! own drivers have it, by this program where such a host has no GPU, or by the host's window
//! manager, where it reads the apps' own memory.

use std::collections::HashMap;
use std::io;

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as _, Format, Fourcc, Modifier};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;

use crate::gfx::{image_format, ComposeLayer, Composed, Rect, FORMATS};

/// Writes the rows of a picture's part where it is told.
pub type Rows<'a> = dyn FnMut(&mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> + 'a;

/// What draws. An error means that it is gone, with everything it was given.
pub trait Screen {
    /// The formats an app's GPU buffers may have.
    fn formats(&self) -> Vec<Format>;
    /// The GPU the apps draw with, when they are to be told (its device number).
    fn device(&self) -> Option<libc::dev_t>;
    /// The number the renderer has for a window's display, where it draws beside what the host reads
    /// itself.
    fn numbered(&mut self, _display: u32, _own: u32) {}
    /// Makes an image for pixels of the format `drm`, or to lay others over each other in.
    fn create(&mut self, size: (u32, u32), drm: Option<u32>) -> io::Result<u32>;
    /// Whether an app's GPU buffer can be shown. What it says no to is the app's mistake, not
    /// the end of the screen.
    fn takes(&mut self, buffer: &Dmabuf) -> bool;
    /// Has `image` name an app's GPU buffer.
    fn open(&mut self, image: u32, buffer: &Dmabuf) -> io::Result<()>;
    /// Whether the host can show an app's buffer `image` as it is.
    fn shows(&self, _image: u32) -> bool {
        true
    }
    /// The host says what buffers it shows.
    fn host_shows(&mut self, _formats: &[Format]) {}
    /// The image an app's CPU buffer is, where what draws reads the app's own memory; `None`
    /// where the buffer's pixels are copied into images.
    fn reads(&mut self, buffer: &WlBuffer) -> Option<u32>;
    /// The app destroyed a buffer.
    fn buffer_gone(&mut self, buffer: &ObjectId);
    /// The host has the memory of `image`.
    fn lent(&mut self, image: u32);
    /// The host read this frame of the window's and those before it.
    fn read(&mut self, display: u32, frame: u64);
    fn close(&mut self, image: u32) -> io::Result<()>;
    /// Puts the pixels `rows` gives into `rect` of `image`.
    fn update(&mut self, image: u32, rect: Rect, drm: u32, rows: &mut Rows) -> io::Result<()>;
    /// Lays `layers` over each other in `target`, where it differs from what the last frame
    /// had there at `changed`.
    fn compose(
        &mut self,
        target: u32,
        layers: &[ComposeLayer],
        changed: Rect,
    ) -> io::Result<Composed>;
    /// The size of a window's frames, before the first and when it changes.
    fn size_display(&mut self, display: u32, size: (u32, u32), first: bool) -> io::Result<()>;
    fn destroy_display(&mut self, display: u32) -> io::Result<()>;
    /// The window's next frame is `image`; `changed` is where it differs from the last one.
    fn post(
        &mut self,
        display: u32,
        image: u32,
        size: (u32, u32),
        changed: Option<Rect>,
    ) -> io::Result<()>;
    /// The host's window took another frame than `image` and is done with it.
    fn released(&mut self, _display: u32, _image: u32) {}
    /// Whether the host may still read `image`, as far as it says so itself.
    fn busy(&self, _image: u32) -> bool {
        false
    }
}

/// The formats of the buffers the renderer shows. The guest's Vulkan driver makes them as the host's
/// images and lays nothing out itself.
pub fn renderer_formats() -> Vec<Format> {
    FORMATS
        .iter()
        .filter_map(|format| Fourcc::try_from(*format).ok())
        .flat_map(|code| {
            [Modifier::Linear, Modifier::Invalid].map(|modifier| Format { code, modifier })
        })
        .collect()
}

/// Whether `buffer` is of those.
pub fn renderer_takes(buffer: &Dmabuf) -> bool {
    buffer.num_planes() == 1 && image_format(buffer.format().code as u32).is_some()
}

/// The images that are open, whoever draws them.
pub struct Pictures {
    pub screen: Box<dyn Screen>,
    /// How many of an app's buffers are each image.
    opened: HashMap<u32, usize>,
    /// The images whose owner is gone.
    unused: Vec<u32>,
}

impl Pictures {
    pub fn new(screen: Box<dyn Screen>) -> Pictures {
        Pictures {
            screen,
            opened: HashMap::new(),
            unused: Vec::new(),
        }
    }

    /// Opens the image of a GPU buffer for as long as the buffer lives.
    pub fn open(&mut self, image: u32, buffer: &Dmabuf) -> io::Result<()> {
        let count = self.opened.entry(image).or_insert(0);
        *count += 1;
        if *count > 1 {
            return Ok(());
        }
        if let Some(at) = self.unused.iter().position(|unused| *unused == image) {
            self.unused.swap_remove(at);
            return Ok(());
        }
        self.screen.open(image, buffer)
    }

    pub fn close(&mut self, image: u32) {
        if let Some(count) = self.opened.get_mut(&image) {
            *count -= 1;
            if *count == 0 {
                self.opened.remove(&image);
                self.unused.push(image);
            }
        }
    }

    /// Lets go of an image this program made.
    pub fn drop_image(&mut self, image: u32) {
        self.unused.push(image);
    }

    /// Closes what nobody uses any more, as far as the host is done with it.
    pub fn close_unused(&mut self) -> io::Result<()> {
        let mut at = 0;
        while at < self.unused.len() {
            if self.screen.busy(self.unused[at]) {
                at += 1;
            } else {
                let image = self.unused.swap_remove(at);
                self.screen.close(image)?;
            }
        }
        Ok(())
    }
}
