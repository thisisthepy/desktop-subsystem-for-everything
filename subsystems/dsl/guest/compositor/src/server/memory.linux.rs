//! What the apps draw with the CPU, read by the host where it is: the window manager of the host
//! has the pages of each buffer, and a frame says which buffers make a window. No pixel is
//! copied in the guest. A window that has a buffer the GPU drew beside them goes another way
//! ([`super::mixed`]).
//!
//! An app's buffer is lent once, when it is first shown, and stays lent until the app destroys
//! it. The app may draw into it again when the host has read every frame it was in.

use std::collections::{HashMap, HashSet};
use std::io;

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{LentBuffer, LentBufferGone, MemoryFrame, MemoryLayer};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::Format;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::{Resource, Weak};
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;

use super::frames::shm_format;
use super::link::{Host, Key};
use super::pictures::{Rows, Screen};
use super::windows::rect;
use crate::gfx::{upload_format, Blend, ComposeLayer, Composed, Rect};
use crate::loans::{pages, Gone, Loans, Next};

pub struct Memory {
    host: Host,
    key: Key,
    page: u64,
    loans: Loans<WlBuffer, MemoryFrame>,
    /// The images the apps' buffers are.
    buffers: HashMap<ObjectId, (u32, Weak<WlBuffer>)>,
    /// The images of one color, which need no memory.
    colors: HashMap<u32, u32>,
    /// The frames that are laid out and not sent, by the image they stand for.
    laid: HashMap<u32, (Vec<ComposeLayer>, Rect)>,
    /// The displays that had a frame.
    known: HashSet<u32>,
}

/// What an app drew with the CPU.
pub enum Pixels {
    /// Of one color, the first byte red.
    Color(u32),
    /// A buffer of this size and DRM format.
    Buffer(WlBuffer, (u32, u32), u32),
}

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn told(at: Rect) -> dsx_protocol::control::Rect {
    rect(at.left, at.top, at.right, at.bottom)
}

/// The message that says where a buffer is in the app's memory, as it is mapped here now.
fn described(image: u32, buffer: &WlBuffer, page: u64) -> io::Result<LentBuffer> {
    with_buffer_contents(buffer, |start, length, about| {
        let fourcc = shm_format(about.format).ok_or_else(|| other("a format nobody shows"))?;
        let pixel = upload_format(fourcc).map_or(4, |(_, _, bytes)| bytes);
        let number = |value: i32| u32::try_from(value).map_err(other);
        let (width, height) = (number(about.width)?, number(about.height)?);
        let (offset, stride) = (number(about.offset)?, number(about.stride)?);
        let room = (length as u64).checked_sub(u64::from(offset));
        let at = start as u64 + u64::from(offset);
        let pages = room
            .and_then(|room| pages(at, room, stride, (width, height), pixel, page))
            .ok_or_else(|| other("a buffer that does not lie in its memory"))?;
        Ok(LentBuffer {
            image,
            address: pages.address,
            length: pages.length,
            offset: pages.offset,
            stride,
            width,
            height,
            fourcc,
        })
    })
    .map_err(other)?
}

impl Memory {
    pub fn new(host: Host, key: Key) -> Memory {
        // SAFETY: a question about the system.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Memory {
            host,
            key,
            page: u64::try_from(page).unwrap_or(4096),
            loans: Loans::default(),
            buffers: HashMap::new(),
            colors: HashMap::new(),
            laid: HashMap::new(),
            known: HashSet::new(),
        }
    }

    /// What `image` is, while its app has it.
    pub fn pixels(&self, image: u32) -> Option<Pixels> {
        if let Some(color) = self.colors.get(&image) {
            return Some(Pixels::Color(*color));
        }
        let (_, buffer) = self.buffers.values().find(|(known, _)| *known == image)?;
        let buffer = buffer.upgrade().ok()?;
        let (size, format) = with_buffer_contents(&buffer, |_, _, about| {
            ((about.width, about.height), about.format)
        })
        .ok()?;
        let size = (u32::try_from(size.0).ok()?, u32::try_from(size.1).ok()?);
        Some(Pixels::Buffer(buffer, size, shm_format(format)?))
    }

    /// Lends the next buffer, when the host has the one before, and sends the frames that waited for it.
    fn lend_next(&mut self) {
        self.lend_one();
        self.send_ready();
    }

    fn send_ready(&mut self) {
        for next in self.loans.ready() {
            self.host.send(match next {
                Next::Frame(frame) => Body::MemoryFrame(frame),
                Next::Gone(image) => Body::LentBufferGone(LentBufferGone {
                    image,
                    never_lent: false,
                }),
            });
        }
    }

    fn lend_one(&mut self) {
        while let Some((image, buffer)) = self.loans.take_next() {
            // Where it is mapped is asked now: an app that made its memory larger since may have
            // had it moved.
            let lent = described(image, &buffer, self.page).and_then(|about| {
                let (address, length) = (about.address, about.length);
                self.host.send(Body::LentBuffer(about));
                self.host.lend(address, length, self.key).inspect_err(|_| {
                    self.host.send(Body::LentBufferGone(LentBufferGone {
                        image,
                        never_lent: true,
                    }));
                })
            });
            match lent {
                Ok(()) => return,
                Err(error) => {
                    eprintln!("dsl-compositor: an app's picture is not shown: {error}");
                    self.loans.answered(image);
                }
            }
        }
    }
}

impl Screen for Memory {
    fn formats(&self) -> Vec<Format> {
        Vec::new()
    }

    fn device(&self) -> Option<libc::dev_t> {
        None
    }

    fn create(&mut self, _size: (u32, u32), _drm: Option<u32>) -> io::Result<u32> {
        // A frame to be laid out: it needs a name and no memory.
        Ok(self.loans.name())
    }

    fn takes(&mut self, _buffer: &Dmabuf) -> bool {
        false
    }

    fn open(&mut self, _image: u32, _buffer: &Dmabuf) -> io::Result<()> {
        Err(other("no GPU draws the windows"))
    }

    fn reads(&mut self, buffer: &WlBuffer) -> Option<u32> {
        if let Some((image, _)) = self.buffers.get(&buffer.id()) {
            return Some(*image);
        }
        let image = self.loans.name();
        self.buffers
            .insert(buffer.id(), (image, buffer.downgrade()));
        if let Ok(one) = get_single_pixel_buffer(buffer) {
            self.colors
                .insert(image, u32::from_le_bytes(one.rgba8888()));
        } else {
            self.loans.lend(image, buffer.clone());
            self.lend_next();
        }
        Some(image)
    }

    fn buffer_gone(&mut self, buffer: &ObjectId) {
        let Some((image, _)) = self.buffers.remove(buffer) else {
            return;
        };
        if self.colors.remove(&image).is_none() && self.loans.gone(image) == Gone::Now {
            self.host.send(Body::LentBufferGone(LentBufferGone {
                image,
                never_lent: false,
            }));
        }
    }

    fn close(&mut self, image: u32) -> io::Result<()> {
        self.laid.remove(&image);
        Ok(())
    }

    fn update(&mut self, _: u32, _: Rect, _: u32, _: &mut Rows) -> io::Result<()> {
        Err(other("the host reads what the apps draw itself"))
    }

    fn compose(
        &mut self,
        target: u32,
        layers: &[ComposeLayer],
        changed: Rect,
    ) -> io::Result<Composed> {
        self.laid.insert(target, (layers.to_vec(), changed));
        Ok(Composed::Done)
    }

    fn size_display(&mut self, display: u32, _: (u32, u32), _: bool) -> io::Result<()> {
        self.known.insert(display);
        Ok(())
    }

    fn destroy_display(&mut self, display: u32) -> io::Result<()> {
        self.known.remove(&display);
        self.loans.ended(display);
        self.send_ready();
        Ok(())
    }

    fn post(
        &mut self,
        display: u32,
        image: u32,
        size: (u32, u32),
        changed: Option<Rect>,
    ) -> io::Result<()> {
        let (layers, _) = self
            .laid
            .remove(&image)
            .ok_or_else(|| other("a frame that was not laid out"))?;
        let mut read = Vec::with_capacity(layers.len());
        let layers = layers
            .iter()
            .map(|layer| {
                let color = self.colors.get(&layer.image).copied();
                if color.is_none() {
                    read.push(layer.image);
                }
                let [left, top, right, bottom] = layer.crop;
                MemoryLayer {
                    image: if color.is_some() { 0 } else { layer.image },
                    color: color.unwrap_or(0),
                    left,
                    top,
                    right,
                    bottom,
                    place: Some(told(layer.place)),
                    opaque: layer.blend == Blend::Opaque,
                    turn: layer.turn as u32,
                    surface: layer.surface,
                    changed: layer.changed.filter(|part| !part.is_empty()).map(told),
                }
            })
            .collect();
        self.loans.send(display, read, |frame| MemoryFrame {
            display_id: display,
            frame,
            width: size.0,
            height: size.1,
            layers,
            changed: changed.map(told),
        });
        self.send_ready();
        Ok(())
    }

    fn lent(&mut self, image: u32) {
        self.loans.answered(image);
        self.lend_next();
    }

    fn read(&mut self, display: u32, frame: u64) {
        self.loans.read(display, frame);
    }

    fn released(&mut self, _display: u32, _image: u32) {}

    fn busy(&self, image: u32) -> bool {
        self.loans.busy(image)
    }
}
