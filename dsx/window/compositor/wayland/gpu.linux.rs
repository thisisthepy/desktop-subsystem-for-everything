//! Frames that stay on the GPU: the renderer's dmabufs as the desktop's buffers
//! (linux-dmabuf), cropped to the frame in them (viewporter), with the title bar's band on a
//! subsurface above them.
//!
//! The renderer keeps each task's images at the largest size the task can have, and a frame
//! fills their top-left region, so a window crops the image to the frame and shows it one to
//! one. Nothing of the frame passes through the CPU to be shown. Where the desktop lacks one
//! of the three protocols, every frame is read back instead. A frame that does not cover a
//! window whose size the desktop gave is on a subsurface of its own ([`FrameLayer`]), over the
//! window's surface, which is all of one color then.
//!
//! Two things read a GPU frame back, in whatever layout the GPU keeps it
//! ([`crate::compositor::dmabuf_read`]): the title bar's band, which samples two rows at most
//! every [`BAND_PROBE_EVERY`] to take the app's top color when the app leaves the band empty,
//! and a screenshot, which reads every row under the band once.

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::compositor::caption::BandSample;
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_shm::Format;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

use super::shm::{set_scale, ShmBuffer};
use super::{Event, State};
use crate::compositor::dmabuf_read::{read_linear, DmabufReader, Imported, Rows};
use crate::compositor::drawn_title_bar::rows_band_sample;
use crate::compositor::frame_display::{holds_no_secure_layer, task_display};
use crate::compositor::task_frames::{
    app_rows, band_probe_rows, check_app_image, fourcc, Frame, GpuFrame, GpuImage, GpuPlane,
    DRM_FORMAT_MOD_LINEAR,
};
use crate::program_names::names;

/// How often a GPU frame's band is sampled, at most: the app's top color changes with its
/// screens, not with every frame, and each sample waits for the GPU.
pub const BAND_PROBE_EVERY: Duration = Duration::from_millis(200);

/// One of a display's GPU images, as a buffer of the desktop.
pub struct GpuBuffer {
    buffer: WlBuffer,
    size: (u32, u32),
    image: GpuImage,
    /// The image's dmabuf, kept to read the frame back.
    fd: OwnedFd,
    /// The image in the compositor's own GPU context, once a read needed it there.
    imported: Option<Imported>,
    /// Whether the band could not be read from this image, which is logged once.
    band_unread: bool,
    /// Whose it is.
    held: Held,
}

/// Whose a GPU image is, and who has it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// The product's own renderer's, which knows itself when it may draw in it again.
    Renderer,
    /// An app's. `shown` while the desktop may read it, `gone` once its app is done with it.
    App { shown: bool, gone: bool },
}

/// The image of an app's a buffer is, by its display and its slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppBuffer(u32, u32);

impl Drop for GpuBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

/// The compositor's own GPU context for reading frames back, made the first time a frame in a
/// layout the CPU cannot read is read.
// One per compositor, so the reader stays inline rather than boxed.
#[allow(clippy::large_enum_variant)]
#[derive(Default)]
pub enum Reader {
    #[default]
    NotYet,
    Ready(DmabufReader),
    /// It could not be made; the reason was logged once.
    Failed(String),
}

impl Reader {
    fn get(&mut self) -> Result<&DmabufReader, String> {
        if matches!(self, Reader::NotYet) {
            *self = match DmabufReader::new() {
                Ok(reader) => Reader::Ready(reader),
                Err(why) => {
                    names().log(&format!(
                        "GPU frames in a tiled layout cannot be read back: {why}"
                    ));
                    Reader::Failed(why)
                }
            };
        }
        match self {
            Reader::Ready(reader) => Ok(reader),
            Reader::Failed(why) => Err(why.clone()),
            Reader::NotYet => Err("the GPU context is not made".into()),
        }
    }
}

/// Whether a GPU frame's band is due a new sample, last sampled at `last`.
pub fn band_probe_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|at| now.saturating_duration_since(at) >= BAND_PROBE_EVERY)
}

impl State {
    /// Reads `rows` (from the top, inside the frame) of GPU image `slot` of `display_id`,
    /// `width` pixels from the left: by mapping it when it is in the linear layout, else on
    /// the GPU.
    pub(crate) fn read_gpu_rows(
        &mut self,
        display_id: u32,
        slot: u32,
        width: u32,
        rows: &[u32],
    ) -> Result<Rows, String> {
        let gpu = self
            .gpu_buffers
            .get_mut(&(display_id, slot))
            .ok_or_else(|| "the frame's GPU image is gone".to_string())?;
        let width = width.min(gpu.image.width);
        if rows.iter().any(|row| *row >= gpu.image.height) {
            return Err("the rows asked for are not in the frame".into());
        }
        let mut linear_failed = None;
        if gpu.image.modifier == DRM_FORMAT_MOD_LINEAR {
            match read_linear(&gpu.image, gpu.fd.as_fd(), width, rows) {
                Ok(read) => return Ok(read),
                Err(why) => linear_failed = Some(why),
            }
        }
        let reader = self
            .dmabuf_reader
            .get()
            .map_err(|why| match &linear_failed {
                Some(linear) => format!("{linear}; {why}"),
                None => why,
            })?;
        if gpu.imported.is_none() {
            gpu.imported = Some(reader.import(&gpu.image, gpu.fd.as_fd())?);
        }
        let imported = gpu.imported.as_ref().ok_or("the frame was not imported")?;
        reader.read(imported, width, rows)
    }

    /// The pixels of a GPU frame of `display_id` under the title bar's `band`, for a
    /// screenshot: a frame of the rows under the band.
    pub(crate) fn read_gpu_frame(
        &mut self,
        display_id: u32,
        frame: GpuFrame,
        band: u32,
    ) -> Result<Frame, String> {
        let rows: Vec<u32> = app_rows(band, frame.height).collect();
        if rows.is_empty() {
            return Err("the window shows nothing under its title bar".into());
        }
        let read = self.read_gpu_rows(display_id, frame.slot, frame.width, &rows)?;
        Ok(Frame {
            width: read.width,
            height: read.count,
            pixels: read.pixels,
            no_secure_layer: self
                .gpu_buffers
                .get(&(display_id, frame.slot))
                .is_some_and(|gpu| match gpu.held {
                    Held::Renderer => holds_no_secure_layer(gpu.image.display_id),
                    // A guest whose apps give their own images has no secure layers.
                    Held::App { .. } => true,
                }),
        })
    }

    /// What a GPU frame shows under its band, from the two rows the band fill samples: the
    /// color the band takes when the app leaves it empty, and how light the band is. The
    /// default when the rows cannot be read (which is logged once for each image).
    fn gpu_band_sample(&mut self, display_id: u32, frame: GpuFrame, band: u32) -> BandSample {
        let Some([inside, below]) = band_probe_rows(band, frame.height) else {
            return BandSample::default();
        };
        match self.read_gpu_rows(display_id, frame.slot, frame.width, &[inside, below]) {
            Ok(read) => {
                let row = read.width as usize * 4;
                let (inside, below) = read.pixels.split_at(row.min(read.pixels.len()));
                rows_band_sample(inside, below, read.width)
            }
            Err(why) => {
                if let Some(gpu) = self.gpu_buffers.get_mut(&(display_id, frame.slot)) {
                    if !std::mem::replace(&mut gpu.band_unread, true) {
                        names().log(&format!(
                            "display {display_id}: the title bar cannot take the app's color: {why}"
                        ));
                    }
                }
                BandSample::default()
            }
        }
    }
}

/// The title bar's band over a GPU frame: a subsurface with a buffer of its own.
pub struct CaptionLayer {
    surface: WlSurface,
    subsurface: WlSubsurface,
    buffer: Option<ShmBuffer>,
    /// Says the scale the band is drawn at, where that is not a whole one.
    viewport: Option<WpViewport>,
    /// Where the layer stands in its window, in logical units.
    position: (i32, i32),
}

impl CaptionLayer {
    fn new(
        compositor: &wayland_client::protocol::wl_compositor::WlCompositor,
        subcompositor: &WlSubcompositor,
        parent: &WlSurface,
        task_id: i32,
        qh: &QueueHandle<State>,
    ) -> CaptionLayer {
        // The band's surface carries the task's ID, so a press on it reaches the window.
        let surface = compositor.create_surface(qh, task_id);
        let subsurface = subcompositor.get_subsurface(&surface, parent, qh, ());
        subsurface.set_sync();
        CaptionLayer {
            surface,
            subsurface,
            buffer: None,
            viewport: None,
            position: (0, 0),
        }
    }

    /// Takes the band away, as for a full screen window.
    pub fn hide(&mut self) {
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.buffer = None;
    }

    pub fn destroy(self) {
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

/// A GPU frame that does not cover its window: a subsurface where the frame is, under the
/// title bar's band. The window's own surface is one pixel of the window's fill, which the
/// desktop scales to the window's size.
pub struct FrameLayer {
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    /// The pixel, and its color.
    fill: Option<(ShmBuffer, u32)>,
    shown: bool,
}

impl FrameLayer {
    fn new(
        compositor: &wayland_client::protocol::wl_compositor::WlCompositor,
        subcompositor: &WlSubcompositor,
        viewporter: &WpViewporter,
        parent: &WlSurface,
        task_id: i32,
        qh: &QueueHandle<State>,
    ) -> FrameLayer {
        let surface = compositor.create_surface(qh, task_id);
        // Input goes to the window under it, whose points are the window's.
        let none = compositor.create_region(qh, ());
        surface.set_input_region(Some(&none));
        none.destroy();
        let subsurface = subcompositor.get_subsurface(&surface, parent, qh, ());
        subsurface.set_sync();
        // Under the title bar's band and the key map's overlay, which may be there already.
        subsurface.place_above(parent);
        let viewport = viewporter.get_viewport(&surface, qh, ());
        FrameLayer {
            surface,
            subsurface,
            viewport,
            fill: None,
            shown: false,
        }
    }

    /// Takes the frame away with the window's next commit. Returns whether it was there.
    pub fn hide(&mut self) -> bool {
        if !std::mem::replace(&mut self.shown, false) {
            return false;
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        true
    }

    pub fn destroy(self) {
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
    }

    /// The buffer of the one pixel in `color` (`0xAARRGGBB`).
    fn fill(
        &mut self,
        shm: &wayland_client::protocol::wl_shm::WlShm,
        qh: &QueueHandle<State>,
        color: u32,
    ) -> Option<&WlBuffer> {
        if self.fill.as_ref().is_none_or(|(_, drawn)| *drawn != color) {
            let mut buffer = ShmBuffer::new(shm, qh, (1, 1)).ok()?;
            buffer.write(&color.to_le_bytes());
            self.fill = Some((buffer, color));
        }
        self.fill.as_ref().map(|(buffer, _)| &buffer.buffer)
    }
}

impl State {
    /// The rows the title bar of the task's window stands above its app's frame.
    pub fn rows_above_frame(&self, task_id: i32) -> u32 {
        (self.windows.get(&task_id)).map_or(0, |window| window.model.rows_above_frame())
    }

    /// Whether `surface` is the title bar's of the task's window.
    pub(crate) fn is_caption(&self, task_id: i32, surface: &WlSurface) -> bool {
        (self.windows.get(&task_id))
            .and_then(|window| window.caption_layer.as_ref())
            .is_some_and(|layer| &layer.surface == surface)
    }

    /// Where `surface` sits in its task's window, in logical units: the title bar's layer
    /// where it was placed, the window's own surface at the origin, or below the title bar.
    pub(crate) fn surface_offset(&self, task_id: i32, surface: &WlSurface) -> (f64, f64) {
        let Some(window) = self.windows.get(&task_id) else {
            return (0.0, 0.0);
        };
        let own = f64::from(window.content_top);
        match &window.caption_layer {
            Some(layer) if &layer.surface == surface => (
                f64::from(layer.position.0),
                own + f64::from(layer.position.1),
            ),
            _ if window.pip.is_some() => (0.0, 0.0),
            _ => (0.0, own),
        }
    }

    /// Whether the desktop can show the renderer's dmabufs, cropped, with a title bar above.
    pub fn takes_gpu_frames(&self) -> bool {
        self.dmabuf.is_some() && self.viewporter.is_some() && self.subcompositor.is_some()
    }

    /// Whether the desktop can show images of the apps' own, cropped, with a title bar above.
    pub fn takes_app_frames(&self) -> bool {
        self.viewporter.is_some() && self.subcompositor.is_some()
    }

    /// The renderer exported a GPU image of a display: it becomes a buffer of the desktop.
    pub fn add_gpu_image(&mut self, image: GpuImage, fd: OwnedFd) {
        if let (Some(x11), Ok(copy)) = (&mut self.x11, fd.try_clone()) {
            x11.import(&image, copy);
        }
        let Some(dmabuf) = &self.dmabuf else {
            return;
        };
        let busy = Arc::new(AtomicBool::new(false));
        let buffer = buffer_of(dmabuf, &self.qh, &image, &[], &fd, busy);
        self.keep_image(image, fd, buffer, Held::Renderer);
    }

    /// An app gives an image it draws its window's frames in, with its planes after the first:
    /// it becomes a buffer of the desktop, unless the desktop cannot show it. `display_id` is
    /// that of a window of the app's. Each time the desktop is done with it,
    /// [`Event::BufferReleased`] says so.
    pub fn add_app_image(
        &mut self,
        image: GpuImage,
        others: &[GpuPlane],
        fd: OwnedFd,
    ) -> Result<(), String> {
        let Some(dmabuf) = &self.dmabuf else {
            return Err("the desktop shows nothing a GPU drew".into());
        };
        // SAFETY: a plain call on a descriptor of this process's.
        let length = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END) };
        check_app_image(
            &image,
            others,
            u64::try_from(length).ok(),
            |format, layout| self.gpu_formats.contains(&(format, layout)),
        )?;
        let its = AppBuffer(image.display_id, image.slot);
        let buffer = buffer_of(dmabuf, &self.qh, &image, others, &fd, its);
        let held = Held::App {
            shown: false,
            gone: false,
        };
        self.keep_image(image, fd, buffer, held);
        Ok(())
    }

    /// [`State::add_app_image`], for an image that the processor drew: `memory` is a file with its rows,
    /// blue first and with alpha, which the desktop reads there.
    pub fn add_app_memory(&mut self, image: GpuImage, memory: OwnedFd) -> Result<(), String> {
        // SAFETY: a plain call on a descriptor of this process's.
        let length = unsafe { libc::lseek(memory.as_raw_fd(), 0, libc::SEEK_END) };
        let length = i32::try_from(length)
            .ok()
            .filter(|length| *length > 0)
            .ok_or("its memory has no size a desktop takes")?;
        check_app_image(&image, &[], Some(length as u64), |format, layout| {
            (format, layout) == (fourcc(b"AR24"), DRM_FORMAT_MOD_LINEAR)
        })?;
        if image.stride / 4 < image.width {
            return Err("its rows are shorter than it is wide".into());
        }
        let pool = self.shm.create_pool(memory.as_fd(), length, &self.qh, ());
        // Each number is below the length, which is one of these.
        let buffer = pool.create_buffer(
            image.offset as i32,
            image.width as i32,
            image.height as i32,
            image.stride as i32,
            Format::Argb8888,
            &self.qh,
            AppBuffer(image.display_id, image.slot),
        );
        // The buffer keeps the memory.
        pool.destroy();
        let held = Held::App {
            shown: false,
            gone: false,
        };
        self.keep_image(image, memory, buffer, held);
        Ok(())
    }

    /// The app is done with its image `slot`: no frame will be in it again. What the desktop
    /// shows of it stays until another frame takes its place.
    pub fn drop_app_image(&mut self, display_id: u32, slot: u32) {
        let key = (display_id, slot);
        if let Some(Held::App { shown, gone }) =
            (self.gpu_buffers.get_mut(&key)).map(|b| &mut b.held)
        {
            *gone = true;
            if !*shown {
                self.forget_image(key);
            }
        }
    }

    /// The window of `display_id` is gone, and every image of its app's with it.
    pub fn drop_app_images(&mut self, display_id: u32) {
        let its: Vec<(u32, u32)> = (self.gpu_buffers.keys())
            .filter(|(display, _)| *display == display_id)
            .copied()
            .collect();
        for key in its {
            self.forget_image(key);
        }
    }

    /// The formats and modifiers of the GPU buffers the desktop shows, for the apps that draw in
    /// buffers of their own.
    pub fn gpu_formats(&self) -> &std::collections::BTreeSet<(u32, u64)> {
        &self.gpu_formats
    }

    fn keep_image(&mut self, image: GpuImage, fd: OwnedFd, buffer: WlBuffer, held: Held) {
        // The renderer's names tell its frames apart by their secure layers; an app's are whole.
        let display = match held {
            Held::Renderer => task_display(image.display_id),
            Held::App { .. } => image.display_id,
        };
        let key = (display, image.slot);
        self.forget_image(key);
        self.gpu_buffers.insert(
            key,
            GpuBuffer {
                buffer,
                size: (image.width, image.height),
                image,
                fd,
                imported: None,
                band_unread: false,
                held,
            },
        );
    }

    /// Lets an image go, out of the compositor's GPU context too.
    fn forget_image(&mut self, key: (u32, u32)) {
        let gone = self.gpu_buffers.remove(&key);
        if let (Some(imported), Reader::Ready(reader)) = (
            gone.and_then(|mut old| old.imported.take()),
            &self.dmabuf_reader,
        ) {
            reader.release(imported);
        }
    }

    /// The app may draw in the image again.
    fn tell_released(&self, display_id: u32, slot: u32) {
        self.events.send(Event::BufferReleased { display_id, slot });
    }

    /// The frame has no window to be shown in: an app's image goes back to it at once.
    pub fn pass_over(&self, display_id: u32, frame: GpuFrame) {
        let image = self.gpu_buffers.get(&(display_id, frame.slot));
        if image.is_some_and(|image| image.held != Held::Renderer) {
            self.tell_released(display_id, frame.slot);
        }
    }

    /// Keeps an app's frame that came before the desktop has the window: the app does not draw
    /// it again.
    fn keep_for_later(&mut self, task_id: i32, display_id: u32, frame: GpuFrame) {
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        let before = window.last_gpu.replace((display_id, frame));
        if let Some((_, over)) = before.filter(|(_, over)| over.slot != frame.slot) {
            self.tell_released(display_id, over.slot);
        }
    }

    /// Shows a frame that is in one of the display's GPU images.
    pub fn present_gpu(&mut self, task_id: i32, display_id: u32, frame: GpuFrame) {
        self.show_gpu(task_id, display_id, frame, false);
    }

    /// Shows a frame of the window, or (`again`) the one it shows with what changed around it.
    pub(crate) fn show_gpu(&mut self, task_id: i32, display_id: u32, frame: GpuFrame, again: bool) {
        let in_x11 = self
            .windows
            .get(&task_id)
            .is_some_and(|w| matches!(w.pip, Some(super::pip::Pip::X11)));
        if in_x11 {
            if let Some(x11) = &mut self.x11 {
                x11.show_gpu(task_id, display_id, frame);
            }
            if let Some(window) = self.windows.get_mut(&task_id) {
                window.last_gpu = Some((display_id, frame));
                window.model.frame_shown((frame.width, frame.height));
            }
            // The X server has only the renderer's images.
            self.pass_over(display_id, frame);
            return;
        }
        let Some((size, held)) =
            (self.gpu_buffers.get(&(display_id, frame.slot))).map(|gpu| (gpu.size, gpu.held))
        else {
            return;
        };
        let its_apps = held != Held::Renderer;
        let width = frame.width.min(size.0).max(1);
        let height = frame.height.min(size.1).max(1);
        if self.viewporter.is_none() || self.subcompositor.is_none() {
            return;
        }
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        // Counted even when this frame is not shown: the next one carries its change.
        // One of another size than the frame before it is new everywhere.
        let same_size = |(_, before): &(u32, GpuFrame)| {
            (before.width, before.height) == (frame.width, frame.height)
        };
        let known = window.last_gpu.as_ref().is_some_and(same_size);
        window.damage.add(frame.damage.filter(|_| known));
        if !window.is_configured() {
            if its_apps {
                self.keep_for_later(task_id, display_id, frame);
            }
            return;
        }
        window.last_gpu = Some((display_id, frame));
        let in_pip = window.pip.is_some();
        // The title bar's rows above the frame are the window's too.
        let above = window.model.rows_above_frame();
        // A task that keeps its density on a monitor of another scale fills the window at the
        // window's scale; the viewport scales it there.
        let layout = if in_pip {
            window
                .model
                .frame_shown(window.model.frame_in_window((width, height)));
            None
        } else {
            Some(window.model.show_frame((width, height + above)))
        };
        let filled = layout.filter(|layout| !layout.covers());
        // The band's fill and lightness, and the color beside a frame that does not cover its
        // window, from two rows of the frame read back, now and then.
        let now = Instant::now();
        let draws_apps_bar = window.model.desktop_app && window.model.has_caption() && !in_pip;
        if window.model.desktop_app {
            window.gpu_band = super::framed::plain_band(self.dark);
        }
        let probe = ((window.model.has_caption() || filled.is_some())
            && !window.model.desktop_app
            && !in_pip
            && band_probe_due(window.band_probed, now))
        // The band is the window's; the frame is read in its own pixels.
        .then(|| window.model.band_rows_in_frame());
        if let Some(band) = probe {
            let sample = self.gpu_band_sample(display_id, frame, band);
            if let Some(window) = self.windows.get_mut(&task_id) {
                window.gpu_band = sample;
                window.band_probed = Some(now);
            }
        }
        if draws_apps_bar {
            self.follow_scheme();
        }
        let Some(gpu) = self.gpu_buffers.get(&(display_id, frame.slot)) else {
            return;
        };
        let (Some(viewporter), Some(subcompositor)) = (&self.viewporter, &self.subcompositor)
        else {
            return;
        };
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        let view = layout.map_or(window.model.shown, |layout| layout.view);
        let (logical_width, logical_height) = window.model.to_logical(view);
        // Where the window's own surface begins, below a title bar that is above the app's frame.
        let top = if above > 0 {
            let caption = window.model.caption_height().min(i32::MAX as u32) as i32;
            window.model.place_to_logical((0, caption)).1
        } else {
            0
        };
        window.content_top = top;

        // Where the frame goes: the window's surface, or a layer over its fill.
        let own = window.target().clone();
        let target = if let Some(layout) = filled {
            let fill = window.fill(layout, window.gpu_band, self.dark);
            let layer = window.frame_layer.get_or_insert_with(|| {
                FrameLayer::new(
                    &self.compositor,
                    subcompositor,
                    viewporter,
                    &own,
                    task_id,
                    &self.qh,
                )
            });
            if !std::mem::replace(&mut layer.shown, true) {
                // This surface has none of the frames before.
                window.damage.forget();
            }
            let (x, y) = window.model.to_logical(layout.visible.origin);
            layer.subsurface.set_position(x, y.max(top) - top);
            if let Some(pixel) = layer.fill(&self.shm, &self.qh, fill) {
                own.set_buffer_scale(1);
                own.attach(Some(pixel), 0, 0);
                own.damage_buffer(0, 0, 1, 1);
            }
            layer.surface.clone()
        } else {
            if window.frame_layer.as_mut().is_some_and(FrameLayer::hide) {
                window.damage.forget();
            }
            own.clone()
        };
        // Only the part of the frame inside the window is shown, in the frame's own pixels.
        let (source, shown) = match layout {
            Some(layout) => {
                let part = |frame: u32, visible: u32, whole: u32| {
                    f64::from(frame) * f64::from(visible) / f64::from(whole.max(1))
                };
                let (visible, whole) = (layout.visible.size, layout.placement.size);
                let (across, down) = window.model.to_logical(visible);
                (
                    (
                        part(width, visible.0, whole.0),
                        // The title bar's rows of what is shown are not in the frame.
                        (part(height + above, visible.1, whole.1) - f64::from(above))
                            .clamp(1.0, f64::from(height)),
                    ),
                    (across, down - top),
                )
            }
            None => (
                (f64::from(width), f64::from(height)),
                (logical_width, logical_height),
            ),
        };
        let own_viewport = match window.pip.as_mut().and_then(|pip| pip.viewport()) {
            Some(viewport) => viewport,
            None => &mut window.viewport,
        };
        let own_viewport =
            own_viewport.get_or_insert_with(|| viewporter.get_viewport(&own, &self.qh, ()));
        let viewport = match &window.frame_layer {
            Some(layer) if filled.is_some() => {
                own_viewport.set_source(0.0, 0.0, 1.0, 1.0);
                own_viewport.set_destination(logical_width, (logical_height - top).max(1));
                &layer.viewport
            }
            _ => &*own_viewport,
        };
        viewport.set_source(0.0, 0.0, source.0, source.1);
        viewport.set_destination(shown.0.max(1), shown.1.max(1));

        // The title bar's band, on its own surface over the frame, filled with the app's top
        // color as sampled last when the app leaves the band empty, its glyphs in the tone
        // the band's lightness calls for.
        if window.model.has_caption() && !in_pip {
            let parent = window.surface.clone();
            let sample = window.gpu_band;
            let (layout, pixels) = window.band_pixels(self.text.as_ref(), sample);
            let pixels = pixels.to_vec();
            let size = (layout.width.max(1), layout.height.max(1));
            let layer = window.caption_layer.get_or_insert_with(|| {
                CaptionLayer::new(&self.compositor, subcompositor, &parent, task_id, &self.qh)
            });
            let reuse = layer
                .buffer
                .as_ref()
                .is_some_and(|buffer| buffer.size == size && !buffer.is_busy());
            if !reuse {
                layer.buffer =
                    ShmBuffer::with_format(&self.shm, &self.qh, size, Format::Argb8888).ok();
            }
            if let Some(buffer) = &mut layer.buffer {
                buffer.write(&pixels);
                buffer.set_busy();
                layer.position = (0, -top);
                layer.subsurface.set_position(0, -top);
                set_scale(
                    &layer.surface,
                    &mut layer.viewport,
                    Some(viewporter),
                    &self.qh,
                    &window.model,
                    size,
                );
                layer.surface.attach(Some(&buffer.buffer), 0, 0);
                layer
                    .surface
                    .damage_buffer(0, 0, size.0 as i32, size.1 as i32);
                layer.surface.commit();
            }
        } else if let Some(layer) = &mut window.caption_layer {
            layer.hide();
        }

        // The desktop says when this frame reaches the screen, for the guest's vsync.
        if let Some(presentation) = &self.presentation {
            let _ = presentation.feedback(&target, &self.qh, task_id);
        }
        // An app may have its image back by now and draw in it, so its frame is given to a
        // surface once, and stays on it.
        let there = again && its_apps && window.gpu_target.as_ref() == Some(&target);
        if !there {
            target.set_buffer_scale(1);
            target.attach(Some(&gpu.buffer), 0, 0);
            // Only where the frame changed is composed again; the whole buffer when that is not
            // known (a first frame, a new size, a frame shown again).
            match window.damage.take((width, height)) {
                None => target.damage_buffer(0, 0, gpu.size.0 as i32, gpu.size.1 as i32),
                Some([left, top, right, bottom]) if right > left && bottom > top => {
                    target.damage_buffer(left, top, right - left, bottom - top)
                }
                Some(_) => {}
            }
            window.gpu_target = Some(target.clone());
        }
        if !in_pip {
            window
                .xdg_surface()
                .set_window_geometry(0, -top, logical_width, logical_height);
        }
        if filled.is_some() {
            // The layer's state is applied with the window's commit below.
            target.commit();
        }
        own.commit();
        if let Some(Held::App { shown, .. }) =
            (self.gpu_buffers.get_mut(&(display_id, frame.slot))).map(|gpu| &mut gpu.held)
        {
            *shown = true;
        }
        // The key map's overlay follows the window's size and scale.
        self.key_map_follow_window(task_id);
    }
}

/// The desktop's buffer of `image`, whose planes after the first are `others`.
fn buffer_of<U: Send + Sync + 'static>(
    dmabuf: &ZwpLinuxDmabufV1,
    qh: &QueueHandle<State>,
    image: &GpuImage,
    others: &[GpuPlane],
    fd: &OwnedFd,
    data: U,
) -> WlBuffer
where
    State: Dispatch<WlBuffer, U>,
{
    let params = dmabuf.create_params(qh, ());
    let first = GpuPlane {
        offset: image.offset,
        stride: image.stride,
    };
    for (at, plane) in std::iter::once(&first).chain(others).enumerate() {
        params.add(
            fd.as_fd(),
            at as u32,
            plane.offset,
            plane.stride,
            (image.modifier >> 32) as u32,
            image.modifier as u32,
        );
    }
    let buffer = params.create_immed(
        image.width as i32,
        image.height as i32,
        image.fourcc,
        zwp_linux_buffer_params_v1::Flags::empty(),
        qh,
        data,
    );
    params.destroy();
    buffer
}

impl Dispatch<WlBuffer, AppBuffer> for State {
    fn event(
        state: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        AppBuffer(display_id, slot): &AppBuffer,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_buffer::Event::Release = event else {
            return;
        };
        let key = (*display_id, *slot);
        // One that took its place has nothing to do with it.
        let Some(known) = (state.gpu_buffers.get_mut(&key)).filter(|known| known.buffer == *buffer)
        else {
            return;
        };
        let Held::App { shown, gone } = &mut known.held else {
            return;
        };
        *shown = false;
        if *gone {
            state.forget_image(key);
        }
        state.tell_released(*display_id, *slot);
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zwp_linux_dmabuf_v1::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
        else {
            return;
        };
        if super::desktop_names().guest_model.apps_own_buffers {
            let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
            state.gpu_formats.insert((format, modifier));
        }
    }
}

delegate_noop!(State: ignore ZwpLinuxBufferParamsV1);
delegate_noop!(State: ignore WpViewporter);
delegate_noop!(State: ignore WpViewport);
delegate_noop!(State: ignore WlSubcompositor);
delegate_noop!(State: ignore WlSubsurface);
