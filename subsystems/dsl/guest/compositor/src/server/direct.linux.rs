//! The GPU itself, where the host is Linux: the guest's own drivers have its render node, so
//! nothing goes through a renderer of the host. An app's GPU buffer is shown by the host's
//! desktop as it is. What an app drew with the CPU, and windows of several surfaces, become
//! such buffers here, drawn with the distribution's OpenGL ES.
//!
//! The buffers go to the host's window manager over a link of their own, each with its
//! descriptor; the host says when its desktop is done with one.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::MetadataExt;

use dsl_base_protocol::BUFFERS_LINK;
use dsx_guest_windows::types::{buffer_message::Body, BufferPlane, WindowFrame, WindowImage};
use dsx_guest_windows::{frame_buffer_message, local_hello};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as _, Format, Fourcc};
use smithay::backend::egl::{ffi::egl as ffi_egl, EGLContext, EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{
    Bind, Color32F, Frame, ImportDma, ImportMem, Offscreen, Renderer,
};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::utils::{Buffer as BufferSpace, Physical, Rectangle, Size, Transform};

use super::link::{dial, give};
use super::pictures::{Rows, Screen};
use super::windows::rect;
use crate::gfx::{Blend, ComposeLayer, Composed, Rect, Turn};

struct Picture {
    texture: GlesTexture,
    /// The buffer the host shows; an image that is only drawn from has none until it is posted.
    buffer: Option<Dmabuf>,
}

pub struct Direct {
    renderer: GlesRenderer,
    link: File,
    device: Option<libc::dev_t>,
    formats: Vec<Format>,
    /// What the host's desktop shows, once it said so.
    host: Option<HashSet<Format>>,
    images: HashMap<u32, Picture>,
    next: u32,
    /// The images each window's host has, by display.
    known: HashSet<(u32, u32)>,
    /// The images the host's desktop may read now.
    shown: HashSet<u32>,
}

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// What the apps are offered: what the driver takes and the host's desktop shows. When that is
/// nothing they are offered all the driver takes, and theirs are drawn over.
fn offered(driver: &[Format], host: Option<&HashSet<Format>>) -> Vec<Format> {
    let shown = |format: &&Format| host.is_none_or(|host| host.contains(format));
    let both: Vec<Format> = driver.iter().filter(shown).copied().collect();
    if both.is_empty() {
        driver.to_vec()
    } else {
        both
    }
}

/// Whether every plane is in the one memory, as one descriptor goes with a buffer.
fn in_one_piece(buffer: &Dmabuf) -> bool {
    let mut memories = buffer.handles().map(|handle| {
        let mut about = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: writes the structure, which is read only when it did.
        (unsafe { libc::fstat(handle.as_raw_fd(), about.as_mut_ptr()) } == 0).then(|| {
            // SAFETY: written just now.
            let about = unsafe { about.assume_init() };
            (about.st_dev, about.st_ino)
        })
    });
    let first = memories.next().flatten();
    buffer.num_planes() == 1 || first.is_some() && memories.all(|memory| memory == first)
}

/// Whether there is a GPU, and an EGL to draw with: the library that calls EGL ends the program where
/// there is none. Nothing is loaded without a GPU.
fn is_there() -> bool {
    let nodes = std::fs::read_dir("/dev/dri").into_iter().flatten();
    let has_gpu = nodes
        .flatten()
        .any(|node| node.file_name().as_encoded_bytes().starts_with(b"renderD"));
    // SAFETY: a system library, which stays loaded.
    has_gpu && !unsafe { libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_LAZY) }.is_null()
}

impl Direct {
    pub fn open() -> io::Result<Direct> {
        if !is_there() {
            return Err(other("the distribution has no GPU to draw with"));
        }
        let device = EGLDevice::enumerate()
            .map_err(other)?
            .find(|device| !device.is_software() && device.render_device_path().is_ok())
            .ok_or_else(|| other("no GPU that programs may draw with"))?;
        let number = device
            .render_device_path()
            .ok()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|about| about.rdev());
        // SAFETY: the display of a device is this program's alone; nothing else ends it.
        let display = unsafe { EGLDisplay::new(device) }.map_err(other)?;
        let context = EGLContext::new(&display).map_err(other)?;
        // SAFETY: the context was made just now and is current nowhere else.
        let renderer = unsafe { GlesRenderer::new(context) }.map_err(other)?;
        let formats = renderer.dmabuf_formats().iter().copied().collect();
        let mut link = File::from(dial(BUFFERS_LINK)?);
        let hello = local_hello(concat!("dsl-compositor ", env!("CARGO_PKG_VERSION")), "");
        link.write_all(&frame_buffer_message(Body::Hello(hello)))?;
        Ok(Direct {
            renderer,
            link,
            device: number,
            formats,
            host: None,
            images: HashMap::new(),
            next: 1,
            known: HashSet::new(),
            shown: HashSet::new(),
        })
    }

    /// Whether the host's desktop shows the buffer as it is. One it does not is drawn over.
    fn showable(&self, buffer: &Dmabuf) -> bool {
        let known = (self.host.as_ref()).is_none_or(|host| host.contains(&buffer.format()));
        known && !buffer.y_inverted() && in_one_piece(buffer)
    }

    /// Sends one message, with a buffer's descriptor when it has one.
    fn tell(&mut self, body: Body, descriptor: Option<RawFd>) -> io::Result<()> {
        let framed = frame_buffer_message(body);
        match descriptor {
            Some(descriptor) => give(&self.link, descriptor, &framed),
            None => self.link.write_all(&framed),
        }
    }

    /// The buffer behind an image this program drew.
    fn export(&mut self, image: u32) -> io::Result<Dmabuf> {
        let picture = self
            .images
            .get(&image)
            .ok_or_else(|| other("an image that is not there"))?;
        if let Some(buffer) = &picture.buffer {
            return Ok(buffer.clone());
        }
        let texture = picture.texture.clone();
        let size = smithay::backend::renderer::Texture::size(&texture);
        let context = self.renderer.egl_context();
        let display = context.display().clone();
        let handle = display.get_display_handle();
        const ATTRIBUTES: [ffi_egl::types::EGLint; 1] = [ffi_egl::NONE as _];
        // SAFETY: the texture is a complete one of this context's, made by it.
        let shared = unsafe {
            ffi_egl::CreateImageKHR(
                **handle,
                context.get_context_handle(),
                ffi_egl::GL_TEXTURE_2D,
                texture.tex_id() as usize as ffi_egl::types::EGLClientBuffer,
                ATTRIBUTES.as_ptr(),
            )
        };
        if shared == ffi_egl::NO_IMAGE_KHR {
            return Err(other("the driver shares no texture"));
        }
        let made = display.create_dmabuf_from_image(shared, size, false);
        // SAFETY: made above, and the buffer holds the memory by itself.
        unsafe { ffi_egl::DestroyImageKHR(**handle, shared) };
        let buffer = made.map_err(other)?;
        if !self.showable(&buffer) {
            return Err(other(
                "the host's desktop does not show what the driver draws in",
            ));
        }
        if let Some(picture) = self.images.get_mut(&image) {
            picture.buffer = Some(buffer.clone());
        }
        Ok(buffer)
    }

    fn name(&mut self) -> u32 {
        let name = self.next;
        // The upper half names the apps' own buffers.
        self.next = (self.next + 1) & 0x7fff_ffff;
        self.next = self.next.max(1);
        name
    }
}

fn transform(turn: Turn) -> Transform {
    match turn {
        Turn::None => Transform::Normal,
        Turn::FlipX => Transform::Flipped,
        Turn::FlipY => Transform::Flipped180,
        Turn::Half => Transform::_180,
        Turn::Quarter => Transform::_270,
        Turn::FlipXQuarter => Transform::Flipped90,
        Turn::FlipYQuarter => Transform::Flipped270,
        Turn::ThreeQuarters => Transform::_90,
    }
}

fn physical(rect: Rect) -> Rectangle<i32, Physical> {
    Rectangle::new(
        (rect.left, rect.top).into(),
        (rect.width() as i32, rect.height() as i32).into(),
    )
}

impl Screen for Direct {
    fn formats(&self) -> Vec<Format> {
        offered(&self.formats, self.host.as_ref())
    }

    fn shows(&self, image: u32) -> bool {
        (self.images.get(&image)).is_some_and(|picture| picture.buffer.is_some())
    }

    fn host_shows(&mut self, formats: &[Format]) {
        self.host = Some(formats.iter().copied().collect());
        let refused: Vec<u32> = (self.images.iter())
            .filter(|(_, picture)| {
                (picture.buffer.as_ref()).is_some_and(|buffer| !self.showable(buffer))
            })
            .map(|(image, _)| *image)
            .collect();
        for image in refused {
            if let Some(picture) = self.images.get_mut(&image) {
                picture.buffer = None;
            }
        }
    }

    fn device(&self) -> Option<libc::dev_t> {
        self.device
    }

    fn create(&mut self, size: (u32, u32), _drm: Option<u32>) -> io::Result<u32> {
        let size = Size::<i32, BufferSpace>::from((size.0 as i32, size.1 as i32));
        let texture: GlesTexture = self
            .renderer
            .create_buffer(Fourcc::Abgr8888, size)
            .map_err(other)?;
        let image = self.name();
        self.images.insert(
            image,
            Picture {
                texture,
                buffer: None,
            },
        );
        Ok(image)
    }

    fn takes(&mut self, buffer: &Dmabuf) -> bool {
        self.renderer.import_dmabuf(buffer, None).is_ok()
    }

    fn open(&mut self, image: u32, buffer: &Dmabuf) -> io::Result<()> {
        let texture = self.renderer.import_dmabuf(buffer, None).map_err(other)?;
        let buffer = self.showable(buffer).then(|| buffer.clone());
        self.images.insert(image, Picture { texture, buffer });
        Ok(())
    }

    fn reads(&mut self, _buffer: &WlBuffer) -> Option<u32> {
        None
    }

    // The host's desktop reads nothing the apps drew with the CPU, so none of these is about it.
    fn buffer_gone(&mut self, _buffer: &ObjectId) {}
    fn lent(&mut self, _image: u32) {}
    fn read(&mut self, _display: u32, _frame: u64) {}

    fn close(&mut self, image: u32) -> io::Result<()> {
        self.images.remove(&image);
        let told: Vec<(u32, u32)> = self
            .known
            .iter()
            .copied()
            .filter(|(_, known)| *known == image)
            .collect();
        for place in told {
            self.known.remove(&place);
            // An image without planes: the host lets go of it once it shows another.
            self.tell(
                Body::Image(WindowImage {
                    display_id: place.0,
                    image,
                    ..Default::default()
                }),
                None,
            )?;
        }
        self.renderer.cleanup_texture_cache().map_err(other)
    }

    fn update(&mut self, image: u32, rect: Rect, drm: u32, rows: &mut Rows) -> io::Result<()> {
        let mut pixels = Vec::with_capacity(rect.width() as usize * rect.height() as usize * 4);
        rows(&mut |piece| {
            pixels.extend_from_slice(piece);
            Ok(())
        })?;
        let format = Fourcc::try_from(drm).map_err(other)?;
        let size = Size::<i32, BufferSpace>::from((rect.width() as i32, rect.height() as i32));
        // The driver swizzles where the format is not the texture's own.
        let part = self
            .renderer
            .import_memory(&pixels, format, size, false)
            .map_err(other)?;
        let picture = self
            .images
            .get_mut(&image)
            .ok_or_else(|| other("an image that is not there"))?;
        let mut texture = picture.texture.clone();
        let whole = smithay::backend::renderer::Texture::size(&texture);
        let mut target = self.renderer.bind(&mut texture).map_err(other)?;
        let mut frame = self
            .renderer
            .render(&mut target, (whole.w, whole.h).into(), Transform::Normal)
            .map_err(other)?;
        let place = physical(rect);
        let all = Rectangle::from_size(place.size);
        frame
            .clear(Color32F::TRANSPARENT, &[place])
            .map_err(other)?;
        frame
            .render_texture_from_to(
                &part,
                Rectangle::from_size(size.to_f64()),
                place,
                &[all],
                &[all],
                Transform::Normal,
                1.0,
                None,
                &[],
            )
            .map_err(other)?;
        frame.finish().map(drop).map_err(other)
    }

    fn compose(
        &mut self,
        target: u32,
        layers: &[ComposeLayer],
        _changed: Rect,
    ) -> io::Result<Composed> {
        if self.shown.contains(&target) {
            return Ok(Composed::TargetBusy);
        }
        let Some(picture) = self.images.get(&target) else {
            return Err(other("a frame to be drawn nowhere"));
        };
        let mut texture = picture.texture.clone();
        let textures: Vec<GlesTexture> = layers
            .iter()
            .map(|layer| {
                self.images
                    .get(&layer.image)
                    .map(|picture| picture.texture.clone())
                    .ok_or_else(|| other("a layer whose image is not there"))
            })
            .collect::<io::Result<_>>()?;
        let whole = smithay::backend::renderer::Texture::size(&texture);
        let mut bound = self.renderer.bind(&mut texture).map_err(other)?;
        let mut frame = self
            .renderer
            .render(&mut bound, (whole.w, whole.h).into(), Transform::Normal)
            .map_err(other)?;
        // The target holds an older frame than the last one, so all of it is drawn.
        frame
            .clear(
                Color32F::TRANSPARENT,
                &[Rectangle::from_size((whole.w, whole.h).into())],
            )
            .map_err(other)?;
        for (layer, texture) in layers.iter().zip(&textures) {
            let place = physical(layer.place);
            let all = [Rectangle::from_size(place.size)];
            let [left, top, right, bottom] = layer.crop.map(f64::from);
            let opaque: &[_] = if layer.blend == Blend::Opaque {
                &all
            } else {
                &[]
            };
            frame
                .render_texture_from_to(
                    texture,
                    Rectangle::new((left, top).into(), (right - left, bottom - top).into()),
                    place,
                    &all,
                    opaque,
                    transform(layer.turn),
                    1.0,
                    None,
                    &[],
                )
                .map_err(other)?;
        }
        // What was drawn is submitted here; the driver has whoever reads the buffer wait for it.
        frame.finish().map(|_| Composed::Done).map_err(other)
    }

    fn size_display(&mut self, _: u32, _: (u32, u32), _: bool) -> io::Result<()> {
        Ok(())
    }

    fn destroy_display(&mut self, display: u32) -> io::Result<()> {
        // The host's window is gone, and what it showed with it.
        let shown = &mut self.shown;
        self.known.retain(|(of, image)| {
            if *of == display {
                shown.remove(image);
            }
            *of != display
        });
        Ok(())
    }

    fn post(
        &mut self,
        display: u32,
        image: u32,
        size: (u32, u32),
        changed: Option<Rect>,
    ) -> io::Result<()> {
        let buffer = self.export(image)?;
        if self.known.insert((display, image)) {
            let descriptor = buffer
                .handles()
                .next()
                .map(|handle| handle.as_raw_fd())
                .ok_or_else(|| other("a buffer without memory"))?;
            let whole = buffer.size();
            let about = WindowImage {
                display_id: display,
                image,
                width: whole.w as u32,
                height: whole.h as u32,
                fourcc: buffer.format().code as u32,
                modifier: buffer.format().modifier.into(),
                planes: (buffer.offsets().zip(buffer.strides()))
                    .map(|(offset, stride)| BufferPlane { offset, stride })
                    .collect(),
            };
            self.tell(Body::Image(about), Some(descriptor))?;
        }
        self.shown.insert(image);
        self.tell(
            Body::Frame(WindowFrame {
                display_id: display,
                image,
                width: size.0,
                height: size.1,
                damage: changed.map(|at| rect(at.left, at.top, at.right, at.bottom)),
            }),
            None,
        )
    }

    fn released(&mut self, _display: u32, image: u32) {
        self.shown.remove(&image);
    }

    fn busy(&self, image: u32) -> bool {
        self.shown.contains(&image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::allocator::dmabuf::DmabufFlags;
    use smithay::backend::allocator::Modifier;
    use std::os::fd::OwnedFd;

    fn memory(name: &std::ffi::CStr) -> OwnedFd {
        use std::os::fd::FromRawFd;
        // SAFETY: a new descriptor, which is owned from here on.
        unsafe { OwnedFd::from_raw_fd(libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC)) }
    }

    #[test]
    fn xfr16_a_buffer_of_several_planes_goes_as_it_is_only_from_one_memory() {
        let two = |first: OwnedFd, second: OwnedFd| {
            let mut buffer = Dmabuf::builder(
                (64, 64),
                Fourcc::Nv12,
                Modifier::Linear,
                DmabufFlags::empty(),
            );
            assert!(buffer.add_plane(first, 0, 0, 64));
            assert!(buffer.add_plane(second, 1, 4096, 64));
            buffer.build().unwrap()
        };
        let one = memory(c"one");
        assert!(in_one_piece(&two(one.try_clone().unwrap(), one)));
        assert!(!in_one_piece(&two(memory(c"one"), memory(c"other"))));
    }

    #[test]
    fn xfr16_the_apps_are_offered_what_the_hosts_desktop_shows() {
        let format = |modifier| Format {
            code: Fourcc::Argb8888,
            modifier,
        };
        let (linear, own) = (format(Modifier::Linear), format(Modifier::from(7)));
        let driver = [linear, own];
        assert_eq!(offered(&driver, None), driver);
        assert_eq!(offered(&driver, Some(&HashSet::from([own]))), [own]);
        assert_eq!(offered(&driver, Some(&HashSet::new())), driver);
    }
}
