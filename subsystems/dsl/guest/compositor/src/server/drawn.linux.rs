//! The processor, where the host is Linux and has no GPU for programs, or a desktop that shows nothing
//! a GPU drew. The windows are laid out here, in memory that is the host's own as well: its desktop shows
//! each picture where it was drawn, and nothing copies it on the way.
//!
//! Each picture's memory comes over a connection of its own ([`PICTURES_LINK`]). Its frames go the
//! way the GPU's go ([`super::direct`]), and the host says when its desktop is done with one.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

use dsl_base_protocol::{BUFFERS_LINK, PICTURES_LINK};
use dsx_guest_windows::types::{buffer_message::Body, BufferPlane, WindowFrame, WindowImage};
use dsx_guest_windows::{frame_buffer_message, local_hello};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::Format;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;

use super::frames::shm_format;
use super::link::dial;
use super::pictures::{Rows, Screen};
use super::windows::rect;
use crate::gfx::{Blend, ComposeLayer, Composed, Rect, ABGR8888, ARGB8888};
use crate::paint::{Put, Source, Target};

/// The most memory a connection carries (`HOSTED_LINK_SHARED_MOST`).
const MOST: usize = 256 << 20;

/// Memory that the host has too, while this has it.
struct Shared {
    start: *mut u8,
    length: usize,
}

impl Shared {
    /// Before anything is sent on the connection.
    fn map(link: &File, length: usize) -> io::Result<Shared> {
        // SAFETY: a new mapping, at a place the kernel chooses.
        let start = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                link.as_raw_fd(),
                0,
            )
        };
        if start == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Shared {
            start: start.cast(),
            length,
        })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: mapped for as long as this lives, and only this program writes there. The host reads
        // it only while the picture is shown, when nothing is drawn.
        unsafe { std::slice::from_raw_parts_mut(self.start, self.length) }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: mapped by `map`, and nothing refers to it any more.
        unsafe { libc::munmap(self.start.cast(), self.length) };
    }
}

struct Picture {
    /// `None` for a window larger than there is memory for, which is not shown.
    memory: Option<Shared>,
    size: (u32, u32),
    /// The connection the memory came over, until the host was told what is in it.
    link: Option<File>,
    display: Option<u32>,
    /// Where it lacks what the last frame of its window has.
    stale: Rect,
}

/// A buffer of an app's.
struct Named {
    image: u32,
    buffer: WlBuffer,
    /// The app destroyed it. A window may still show what is in it.
    gone: bool,
}

/// Memory of so many bytes that the host has too, and the connection it came over.
type Share = fn(usize) -> io::Result<(Shared, File)>;

pub struct Drawn {
    link: File,
    share: Share,
    pictures: HashMap<u32, Picture>,
    buffers: HashMap<ObjectId, Named>,
    /// The buffers in the frame that was laid out last, and in each window's last frame, by display.
    laid: Vec<u32>,
    last: HashMap<u32, Vec<u32>>,
    next: u32,
    /// The pictures the host's desktop may read now.
    shown: HashSet<u32>,
}

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn hello() -> Vec<u8> {
    let build = concat!("dsl-compositor ", env!("CARGO_PKG_VERSION"));
    frame_buffer_message(Body::Hello(local_hello(build, "")))
}

impl Drawn {
    pub fn open() -> io::Result<Drawn> {
        let mut link = File::from(dial(BUFFERS_LINK)?);
        link.write_all(&hello())?;
        let share = |length| {
            let link = File::from(dial(PICTURES_LINK)?);
            Ok((Shared::map(&link, length)?, link))
        };
        Ok(Drawn::on(link, share))
    }

    fn on(link: File, share: Share) -> Drawn {
        Drawn {
            link,
            share,
            pictures: HashMap::new(),
            buffers: HashMap::new(),
            laid: Vec::new(),
            last: HashMap::new(),
            next: 1,
            shown: HashSet::new(),
        }
    }

    fn name(&mut self) -> u32 {
        let name = self.next;
        self.next = (self.next + 1) & 0x7fff_ffff;
        self.next = self.next.max(1);
        name
    }

    /// Lets go of the buffers that are gone and in no window's last frame.
    fn forget_gone(&mut self) {
        let last = &self.last;
        let seen = |image: &u32| last.values().any(|images| images.contains(image));
        self.buffers.retain(|_, one| !one.gone || seen(&one.image));
    }

    fn tell(&mut self, body: Body) -> io::Result<()> {
        self.link.write_all(&frame_buffer_message(body))
    }
}

/// Draws an app's buffer inside `part`.
fn draw(on: &mut Target, buffer: &WlBuffer, put: &Put, part: &Rect) -> io::Result<()> {
    if let Ok(one) = get_single_pixel_buffer(buffer) {
        let color = one.rgba8888();
        // SAFETY: the four bytes outlive the source.
        let source = unsafe { Source::new(color.as_ptr(), 4, 0, 4, (1, 1), ABGR8888) };
        if let Some(source) = source {
            on.draw(&source, put, part);
        }
        return Ok(());
    }
    // An app may make its memory shorter meanwhile, which this call takes care of.
    with_buffer_contents(buffer, |start, length, about| {
        let number = |value: i32| usize::try_from(value).ok();
        let size = (
            u32::try_from(about.width).ok()?,
            u32::try_from(about.height).ok()?,
        );
        let (offset, stride) = (number(about.offset)?, number(about.stride)?);
        let drm = shm_format(about.format)?;
        // SAFETY: the pool is mapped while this runs.
        let source = unsafe { Source::new(start, length, offset, stride, size, drm) }?;
        on.draw(&source, put, part);
        Some(())
    })
    .map(drop)
    .map_err(other)
}

impl Screen for Drawn {
    // An app that is offered no GPU buffers draws with the processor.
    fn formats(&self) -> Vec<Format> {
        Vec::new()
    }

    fn device(&self) -> Option<libc::dev_t> {
        None
    }

    fn create(&mut self, size: (u32, u32), _drm: Option<u32>) -> io::Result<u32> {
        let length = (size.0 as usize * 4).saturating_mul(size.1 as usize);
        // The app says how large its window is, so this is no failure of what draws.
        let shared = if (1..=MOST).contains(&length) {
            Some((self.share)(length)?)
        } else {
            eprintln!("dsl-compositor: a window of {size:?} is not shown");
            None
        };
        let (memory, link) = shared.unzip();
        let image = self.name();
        self.pictures.insert(
            image,
            Picture {
                memory,
                size,
                link,
                display: None,
                stale: Rect::sized(size.0, size.1),
            },
        );
        Ok(image)
    }

    fn takes(&mut self, _buffer: &Dmabuf) -> bool {
        false
    }

    fn open(&mut self, _image: u32, _buffer: &Dmabuf) -> io::Result<()> {
        Err(other("no GPU draws the windows"))
    }

    fn reads(&mut self, buffer: &WlBuffer) -> Option<u32> {
        if let Some(known) = self.buffers.get(&buffer.id()) {
            return Some(known.image);
        }
        let image = self.name();
        self.buffers.insert(
            buffer.id(),
            Named {
                image,
                buffer: buffer.clone(),
                gone: !buffer.is_alive(),
            },
        );
        Some(image)
    }

    fn buffer_gone(&mut self, buffer: &ObjectId) {
        if let Some(named) = self.buffers.get_mut(buffer) {
            named.gone = true;
            self.forget_gone();
        }
    }

    // The host reads the pictures alone, so none of these is about an app's buffer.
    fn lent(&mut self, _image: u32) {}
    fn read(&mut self, _display: u32, _frame: u64) {}

    fn close(&mut self, image: u32) -> io::Result<()> {
        self.shown.remove(&image);
        let gone = self.pictures.remove(&image);
        match gone.and_then(|picture| picture.display) {
            // An image without planes: the host lets go of it once it shows another.
            Some(display_id) => self.tell(Body::Image(WindowImage {
                display_id,
                image,
                ..Default::default()
            })),
            None => Ok(()),
        }
    }

    fn update(&mut self, _: u32, _: Rect, _: u32, _: &mut Rows) -> io::Result<()> {
        Err(other("what the apps draw is read where it is"))
    }

    fn compose(
        &mut self,
        target: u32,
        layers: &[ComposeLayer],
        changed: Rect,
    ) -> io::Result<Composed> {
        if self.shown.contains(&target) {
            return Ok(Composed::TargetBusy);
        }
        let picture =
            (self.pictures.get_mut(&target)).ok_or_else(|| other("a frame to be drawn nowhere"))?;
        let Some(memory) = &mut picture.memory else {
            return Ok(Composed::Done);
        };
        let size = picture.size;
        let part = (picture.stale.unite(&changed)).intersect(&Rect::sized(size.0, size.1));
        let mut on = Target {
            pixels: memory.bytes(),
            stride: size.0 as usize * 4,
            size,
        };
        on.clear(&part);
        self.laid.clear();
        for layer in layers {
            self.laid.push(layer.image);
            let named = self.buffers.values().find(|one| one.image == layer.image);
            let buffer = &named
                .ok_or_else(|| other("a layer whose buffer is not there"))?
                .buffer;
            let put = Put {
                place: layer.place,
                crop: layer.crop,
                turn: layer.turn,
                opaque: layer.blend == Blend::Opaque,
            };
            if let Err(why) = draw(&mut on, buffer, &put, &part) {
                // The app's own fault, which takes no other's window with it.
                eprintln!("dsl-compositor: an app's picture is not shown: {why}");
            }
        }
        Ok(Composed::Done)
    }

    fn size_display(&mut self, _: u32, _: (u32, u32), _: bool) -> io::Result<()> {
        Ok(())
    }

    fn destroy_display(&mut self, display: u32) -> io::Result<()> {
        // The host's window is gone, and what it showed with it.
        for (image, picture) in &mut self.pictures {
            if picture.display == Some(display) {
                picture.display = None;
                self.shown.remove(image);
            }
        }
        self.last.remove(&display);
        self.forget_gone();
        Ok(())
    }

    fn post(
        &mut self,
        display: u32,
        image: u32,
        size: (u32, u32),
        changed: Option<Rect>,
    ) -> io::Result<()> {
        let picture =
            (self.pictures.get_mut(&image)).ok_or_else(|| other("a picture that is not there"))?;
        if picture.memory.is_none() {
            return Ok(());
        }
        if let Some(mut link) = picture.link.take() {
            let about = WindowImage {
                display_id: display,
                image,
                width: picture.size.0,
                height: picture.size.1,
                fourcc: ARGB8888,
                // In rows.
                modifier: 0,
                planes: vec![BufferPlane {
                    offset: 0,
                    stride: picture.size.0 * 4,
                }],
            };
            link.write_all(&hello())?;
            link.write_all(&frame_buffer_message(Body::Image(about)))?;
            // The frames go over another connection, so the host says that it knows the picture.
            link.read_exact(&mut [0])?;
        }
        picture.display = Some(display);
        picture.stale = Rect::default();
        for (one, picture) in &mut self.pictures {
            if *one != image && picture.display == Some(display) {
                let all = Rect::sized(picture.size.0, picture.size.1);
                picture.stale = picture.stale.unite(&changed.unwrap_or(all));
            }
        }
        self.last.insert(display, std::mem::take(&mut self.laid));
        self.forget_gone();
        self.shown.insert(image);
        self.tell(Body::Frame(WindowFrame {
            display_id: display,
            image,
            width: size.0,
            height: size.1,
            damage: changed.map(|at| rect(at.left, at.top, at.right, at.bottom)),
        }))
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
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;

    /// Memory of this program's alone, over a connection whose other end answers at once.
    fn shared(length: usize) -> io::Result<(Shared, File)> {
        // SAFETY: a new descriptor, which is owned from here on.
        let file = unsafe { File::from_raw_fd(libc::memfd_create(c"test".as_ptr(), 0)) };
        file.set_len(length as u64)?;
        let (ours, mut hosts) = UnixStream::pair()?;
        hosts.write_all(&[1])?;
        let ours = File::from(OwnedFd::from(ours));
        // It takes what is said until this end is gone.
        std::thread::spawn(move || io::copy(&mut hosts, &mut io::sink()));
        Ok((Shared::map(&file, length)?, ours))
    }

    fn drawn() -> Drawn {
        Drawn::on(File::create("/dev/null").unwrap(), shared)
    }

    fn rect(left: i32, right: i32) -> Rect {
        Rect {
            left,
            top: 0,
            right,
            bottom: 1,
        }
    }

    /// Which pixels of the picture are drawn anew for a frame that changed at `changed`.
    fn redrawn(drawn: &mut Drawn, image: u32, changed: Rect) -> Vec<bool> {
        let bytes = |drawn: &mut Drawn, what: &dyn Fn(&mut [u8]) -> Vec<bool>| {
            let picture = drawn.pictures.get_mut(&image).unwrap();
            what(picture.memory.as_mut().unwrap().bytes())
        };
        bytes(drawn, &|all| {
            all.fill(7);
            Vec::new()
        });
        let done = drawn.compose(image, &[], changed).unwrap();
        assert!(matches!(done, Composed::Done));
        bytes(drawn, &|all| {
            let pixels = all.chunks_exact(4);
            pixels.map(|pixel| pixel == [0; 4]).collect()
        })
    }

    #[test]
    fn l_fr4_a_picture_is_drawn_where_it_differs_from_its_windows_last_frame() {
        let mut drawn = drawn();
        let size = (4, 1);
        let [one, two] = [(); 2].map(|()| drawn.create(size, None).unwrap());
        // Nothing is in a new one.
        assert_eq!(redrawn(&mut drawn, one, rect(0, 1)), [true; 4]);
        drawn.post(3, one, size, None).unwrap();
        assert_eq!(redrawn(&mut drawn, two, rect(1, 2)), [true; 4]);
        drawn.post(3, two, size, Some(rect(1, 2))).unwrap();
        // The first is behind by the last frame, and by this one.
        drawn.released(3, one);
        let now = redrawn(&mut drawn, one, rect(3, 4));
        assert_eq!(now, [false, true, true, true]);
        drawn.post(3, one, size, Some(rect(3, 4))).unwrap();
    }

    #[test]
    fn l_fr4_a_window_larger_than_any_memory_ends_no_other() {
        let mut drawn = drawn();
        let size = (60_000, 60_000);
        let image = drawn.create(size, None).unwrap();
        drawn.compose(image, &[], rect(0, 4)).unwrap();
        drawn.post(3, image, size, None).unwrap();
        assert!(!drawn.busy(image));
    }

    #[test]
    fn l_fr4_a_picture_the_desktop_reads_is_not_drawn_in() {
        let mut drawn = drawn();
        let image = drawn.create((4, 1), None).unwrap();
        drawn.compose(image, &[], rect(0, 4)).unwrap();
        drawn.post(3, image, (4, 1), None).unwrap();
        assert!(drawn.busy(image));
        let busy = drawn.compose(image, &[], rect(0, 4)).unwrap();
        assert!(matches!(busy, Composed::TargetBusy));
        drawn.released(3, image);
        let done = drawn.compose(image, &[], rect(0, 4)).unwrap();
        assert!(matches!(done, Composed::Done));
    }
}
