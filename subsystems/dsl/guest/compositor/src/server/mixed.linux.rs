//! Windows of apps that draw with the CPU, which the host reads where they are ([`Memory`]), and of
//! apps that draw with the GPU, whose pictures the host's renderer has ([`Graphics`]).
//!
//! A window goes the first way until a buffer the GPU drew is in it. The renderer lays such a frame
//! out, and what a surface beside it drew with the CPU goes up to it, the changed part alone. A frame
//! of one such buffer is only named.
//!
//! The renderer is called when the first buffer comes and let go of with the last one, so nothing
//! of it runs for apps that draw with the CPU.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::unix::fs::MetadataExt;

use dsl_base_protocol::{GRAPHICS_LINK, GRAPHICS_NODE};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::Format;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;

use super::frames::rows;
use super::link::Graphics;
use super::memory::{Memory, Pixels};
use super::pictures::{renderer_formats, renderer_takes, Rows, Screen};
use crate::gfx::{
    compose_request, image_format, is_shared, upload_format, ComposeLayer, Composed, Rect,
    ABGR8888, GL_RGBA, NO_SECURE_LAYER,
};

/// A picture of what a surface drew with the CPU, at the renderer.
struct Copied {
    image: u32,
    size: (u32, u32),
    drm: u32,
    /// It has what the surface had in the last frame.
    current: bool,
}

/// The renderer, and what it has beside the apps' buffers.
struct Gpu {
    link: Graphics,
    /// The windows it shows, by its own numbers, with their sizes.
    displays: HashMap<u32, (u32, u32)>,
    /// The images frames are laid out in, by their names here.
    targets: HashMap<u32, u32>,
    /// By surface.
    copies: HashMap<u32, Copied>,
}

pub struct Mixed {
    memory: Memory,
    /// The host has a renderer.
    there: bool,
    gpu: Option<Gpu>,
    /// The apps' buffers that are open at the renderer.
    buffers: HashSet<u32>,
    /// The renderer's own number of each window, by its display.
    own: HashMap<u32, u32>,
    /// The frames that are to be laid out, by their names, with their sizes; and those of them that
    /// the renderer did.
    frames: HashMap<u32, (u32, u32)>,
    drawn: HashSet<u32>,
    said: bool,
}

/// Whether the host has a renderer for the apps.
pub fn has_renderer() -> bool {
    std::path::Path::new("/dev")
        .join(format!("host-{GRAPHICS_LINK}"))
        .exists()
}

impl Gpu {
    fn open() -> io::Result<Gpu> {
        Ok(Gpu {
            link: Graphics::open()?,
            displays: HashMap::new(),
            targets: HashMap::new(),
            copies: HashMap::new(),
        })
    }

    /// The image with what the layer's surface drew with the CPU, brought up to it.
    fn copied(&mut self, layer: &ComposeLayer, pixels: Pixels) -> io::Result<u32> {
        let renderer = &mut self.link.renderer;
        let (size, drm) = match &pixels {
            Pixels::Color(_) => ((1, 1), ABGR8888),
            Pixels::Buffer(_, size, drm) => (*size, *drm),
        };
        let known = self.copies.get(&layer.surface);
        if known.is_none_or(|known| (known.size, known.drm) != (size, drm)) {
            let format = image_format(drm).unwrap_or(GL_RGBA);
            let copied = Copied {
                image: renderer.create_image(size.0, size.1, format)?,
                size,
                drm,
                current: false,
            };
            if let Some(old) = self.copies.insert(layer.surface, copied) {
                renderer.close_image(old.image)?;
            }
        }
        let copied = (self.copies.get_mut(&layer.surface)).expect("made above when it was not");
        let all = Rect::sized(size.0, size.1);
        let part = if copied.current {
            layer.changed.unwrap_or_default().intersect(&all)
        } else {
            all
        };
        if !part.is_empty() {
            let bytes = upload_format(drm).map_or(4, |(_, _, bytes)| bytes as usize);
            renderer.update_image(copied.image, part, drm, |put| match &pixels {
                Pixels::Color(color) => put(&color.to_le_bytes()),
                Pixels::Buffer(buffer, ..) => rows(buffer, part, bytes, put),
            })?;
        }
        copied.current = true;
        Ok(copied.image)
    }

    fn compose(
        &mut self,
        target: u32,
        size: (u32, u32),
        layers: &[ComposeLayer],
        changed: Rect,
        memory: &Memory,
    ) -> io::Result<Composed> {
        let mut own = Vec::with_capacity(layers.len());
        for layer in layers {
            let mut layer = *layer;
            if !is_shared(layer.image) {
                let Some(pixels) = memory.pixels(layer.image) else {
                    // Its app took the buffer away. The next frame has another.
                    continue;
                };
                layer.image = self.copied(&layer, pixels)?;
            }
            own.push(layer);
        }
        let (image, changed) = match self.targets.get(&target) {
            Some(image) => (*image, changed),
            None => {
                let image = self.link.renderer.create_image(size.0, size.1, GL_RGBA)?;
                self.targets.insert(target, image);
                (image, Rect::sized(size.0, size.1))
            }
        };
        (self.link.renderer).compose(&compose_request(image, &own, Some(changed)))
    }

    fn post(&mut self, own: u32, image: u32, size: (u32, u32)) -> io::Result<()> {
        let renderer = &mut self.link.renderer;
        let display = own | NO_SECURE_LAYER;
        match self.displays.insert(own, size) {
            None => renderer.create_display(display, size)?,
            Some(before) if before != size => renderer.size_display(display, size)?,
            Some(_) => {}
        }
        renderer.post(display, image)
    }
}

impl Mixed {
    pub fn new(memory: Memory, there: bool) -> Mixed {
        Mixed {
            memory,
            there,
            gpu: None,
            buffers: HashSet::new(),
            own: HashMap::new(),
            frames: HashMap::new(),
            drawn: HashSet::new(),
            said: false,
        }
    }

    /// Has the renderer do something, when there is one. One that fails is gone, with every buffer
    /// it had: the apps hear so from their own driver, and what the CPU draws goes on.
    fn renderer<T>(&mut self, work: impl FnOnce(&mut Gpu, &Memory) -> io::Result<T>) -> Option<T> {
        match work(self.gpu.as_mut()?, &self.memory) {
            Ok(done) => Some(done),
            Err(why) => {
                eprintln!("dsl-compositor: the host's renderer is gone: {why}");
                self.gpu = None;
                self.buffers.clear();
                None
            }
        }
    }

    /// The renderer shows this window no longer, if it did.
    fn leave_renderer(&mut self, display: u32) {
        let Some(own) = self.own.get(&display).copied() else {
            return;
        };
        self.renderer(|gpu, _| match gpu.displays.remove(&own) {
            Some(_) => gpu.link.renderer.destroy_display(own | NO_SECURE_LAYER),
            None => Ok(()),
        });
    }
}

impl Screen for Mixed {
    fn formats(&self) -> Vec<Format> {
        // An app that finds none draws into shared memory.
        if self.there {
            renderer_formats()
        } else {
            Vec::new()
        }
    }

    fn device(&self) -> Option<libc::dev_t> {
        // Mesa has OpenGL drawn by the GPU for an app of Wayland only when it is told the device.
        let node = std::fs::metadata(GRAPHICS_NODE).ok()?;
        self.there.then(|| node.rdev())
    }

    fn numbered(&mut self, display: u32, own: u32) {
        if display != 0 && own != 0 {
            self.own.insert(display, own);
        }
    }

    fn create(&mut self, size: (u32, u32), drm: Option<u32>) -> io::Result<u32> {
        let name = self.memory.create(size, drm)?;
        self.frames.insert(name, size);
        Ok(name)
    }

    fn takes(&mut self, buffer: &Dmabuf) -> bool {
        self.there && renderer_takes(buffer)
    }

    fn open(&mut self, image: u32, _buffer: &Dmabuf) -> io::Result<()> {
        if self.gpu.is_none() {
            self.gpu = Some(Gpu::open()?);
        }
        // The driver of the app that drew it made it there. One that is not there is memory of
        // another kind, which no renderer has.
        match self.renderer(|gpu, _| gpu.link.renderer.open_made(image)) {
            Some(true) => {
                self.buffers.insert(image);
                Ok(())
            }
            _ => {
                if self.buffers.is_empty() {
                    self.gpu = None;
                }
                Err(io::Error::other("the host's renderer has no such buffer"))
            }
        }
    }

    fn reads(&mut self, buffer: &WlBuffer) -> Option<u32> {
        self.memory.reads(buffer)
    }

    fn buffer_gone(&mut self, buffer: &ObjectId) {
        self.memory.buffer_gone(buffer);
    }

    fn lent(&mut self, image: u32) {
        self.memory.lent(image);
    }

    fn read(&mut self, display: u32, frame: u64) {
        self.memory.read(display, frame);
    }

    fn close(&mut self, image: u32) -> io::Result<()> {
        if is_shared(image) {
            if self.buffers.remove(&image) {
                self.renderer(|gpu, _| gpu.link.renderer.close_image(image));
            }
            if self.buffers.is_empty() {
                // Everything it had for this program goes with the connection.
                self.gpu = None;
            }
            return Ok(());
        }
        self.frames.remove(&image);
        self.drawn.remove(&image);
        self.renderer(|gpu, _| match gpu.targets.remove(&image) {
            Some(target) => gpu.link.renderer.close_image(target),
            None => Ok(()),
        });
        self.memory.close(image)
    }

    fn update(&mut self, image: u32, rect: Rect, drm: u32, rows: &mut Rows) -> io::Result<()> {
        self.memory.update(image, rect, drm, rows)
    }

    fn compose(
        &mut self,
        target: u32,
        layers: &[ComposeLayer],
        changed: Rect,
    ) -> io::Result<Composed> {
        if !layers.iter().any(|layer| is_shared(layer.image)) {
            self.drawn.remove(&target);
            if let Some(gpu) = &mut self.gpu {
                // The renderer does not hear of this frame.
                for layer in layers {
                    if let Some(copied) = gpu.copies.get_mut(&layer.surface) {
                        copied.current = false;
                    }
                }
            }
            return self.memory.compose(target, layers, changed);
        }
        self.drawn.insert(target);
        let size = self.frames.get(&target).copied().unwrap_or((1, 1));
        let done = self.renderer(|gpu, memory| gpu.compose(target, size, layers, changed, memory));
        Ok(done.unwrap_or(Composed::Done))
    }

    fn size_display(&mut self, display: u32, size: (u32, u32), first: bool) -> io::Result<()> {
        // The renderer is told with the first frame it has for the window.
        self.memory.size_display(display, size, first)
    }

    fn destroy_display(&mut self, display: u32) -> io::Result<()> {
        self.leave_renderer(display);
        self.own.remove(&display);
        self.memory.destroy_display(display)
    }

    fn post(
        &mut self,
        display: u32,
        image: u32,
        size: (u32, u32),
        changed: Option<Rect>,
    ) -> io::Result<()> {
        if !is_shared(image) && !self.drawn.contains(&image) {
            // The renderer's last frame of it would keep its textures.
            self.leave_renderer(display);
            return self.memory.post(display, image, size, changed);
        }
        let Some(own) = self.own.get(&display).copied() else {
            if !std::mem::replace(&mut self.said, true) {
                eprintln!("dsl-compositor: more windows are open than the host's renderer shows");
            }
            return Ok(());
        };
        self.renderer(|gpu, _| {
            let image = if is_shared(image) {
                Some(image)
            } else {
                gpu.targets.get(&image).copied()
            };
            image.map_or(Ok(()), |image| gpu.post(own, image, size))
        });
        Ok(())
    }

    fn busy(&self, image: u32) -> bool {
        // The renderer holds what it still reads itself.
        !is_shared(image) && self.memory.busy(image)
    }
}
