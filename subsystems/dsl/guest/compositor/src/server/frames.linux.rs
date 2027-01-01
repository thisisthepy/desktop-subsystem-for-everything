//! From an app's buffers to the host's frames.
//!
//! A buffer the GPU drew is an image of the host's already and is only named, as is one an app
//! drew with the CPU where the host reads the app's memory. Elsewhere what an app drew with the
//! CPU goes into an image kept for the surface, the changed part of it alone. A window
//! draws at most once in a refresh of the host's screen, and its apps are told of the refresh
//! their frame was shown at.

use std::collections::HashMap;
use std::io;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use dsx_guest_windows::types::envelope::Body;
use dsx_protocol::control;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::Buffer as _;
use smithay::backend::renderer::utils::{
    Buffer, CommitCounter, RendererSurfaceState, RendererSurfaceStateUserData, SurfaceView,
};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{
    Buffer as BufferSpace, Clock as SystemClock, Logical, Monotonic, Point, Rectangle, Transform,
};
use smithay::wayland::compositor::{
    with_surface_tree_downward, with_surface_tree_upward, SurfaceAttributes, TraversalAction,
};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::presentation::{
    PresentationFeedbackCachedState, PresentationFeedbackCallback, Refresh,
};
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;

use super::direct::Direct;
use super::drawn::Drawn;
use super::memory::Memory;
use super::mixed::{has_renderer, Mixed};
use super::pictures::{Pictures, Screen};
use super::windows::Role;
use super::x11_over::Overs;
use super::State;
use crate::frame::{frame_size, History, Layer, Plan};
use crate::gfx::{
    is_opaque, shared_image, upload_format, Composed, Rect, Turn, ABGR8888, ARGB8888, RGB565,
    XBGR8888, XRGB8888,
};

/// An image that holds what an app drew with the CPU.
struct Image {
    name: u32,
    size: (u32, u32),
    drm: u32,
    /// The surface's content it holds; `None` for nothing yet.
    holds: Option<CommitCounter>,
    /// It is the whole frame of its window, which the host shows.
    posted: bool,
}

/// What is kept of one surface. An app's CPU picture has two images when it is a window's whole
/// frame: the host shows one while the next goes into the other.
#[derive(Default)]
pub struct Kept {
    images: Vec<Image>,
    /// The content the last frame had.
    seen: Option<CommitCounter>,
}

/// What a window's frames need from one to the next.
#[derive(Default)]
pub struct Frames {
    history: History,
    /// The images frames of several surfaces are composed into, used in turn.
    targets: Vec<(u32, (u32, u32))>,
    next_target: usize,
    /// The size the window's frames were last said to have.
    display: Option<(u32, u32)>,
    /// The apps' buffers in the frame that went out in this refresh, with their images.
    held: Vec<(u32, Buffer)>,
    /// Those the host still reads until it shows that frame.
    before: Vec<(u32, Buffer)>,
    /// A frame went out in this refresh, so the next waits for the one after.
    out: bool,
    /// Something changed since that frame.
    waiting: bool,
    /// What the app hears at the next refresh, so that it draws on.
    pub callbacks: Vec<WlCallback>,
    feedback: Vec<PresentationFeedbackCallback>,
    /// The size of the last frame.
    pub size: Option<(u32, u32)>,
}

impl Frames {
    /// The next frame goes out whole, as the host lost the last one.
    pub fn send_again(&mut self) {
        self.history.forget();
        self.waiting = true;
        self.out = false;
    }

    /// What draws is another one: nothing it was given counts any more.
    fn forget(&mut self) {
        self.history.forget();
        self.targets.clear();
        self.next_target = 0;
        self.display = None;
        self.waiting = true;
        self.out = false;
    }

    /// The window is gone: its images go too.
    pub fn end(self, pictures: Option<&mut Pictures>, display: u32) {
        for callback in self.feedback {
            callback.discarded();
        }
        if let Some(pictures) = pictures {
            if self.display.is_some() {
                // A failure shows at the next call.
                let _ = pictures.screen.destroy_display(display);
            }
            for (image, _) in self.targets {
                pictures.drop_image(image);
            }
        }
    }
}

/// The DRM code of a CPU buffer's format.
pub fn shm_format(format: wl_shm::Format) -> Option<u32> {
    Some(match format {
        wl_shm::Format::Argb8888 => ARGB8888,
        wl_shm::Format::Xrgb8888 => XRGB8888,
        wl_shm::Format::Abgr8888 => ABGR8888,
        wl_shm::Format::Xbgr8888 => XBGR8888,
        wl_shm::Format::Rgb565 => RGB565,
        _ => return None,
    })
}

/// The formats an app may draw with the CPU, beside the two every compositor takes.
pub const SHM_FORMATS: [wl_shm::Format; 3] = [
    wl_shm::Format::Abgr8888,
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Rgb565,
];

/// The image a GPU buffer is, by its memory.
pub fn buffer_image(buffer: &Dmabuf) -> Option<u32> {
    let fd = buffer.handles().next()?;
    // SAFETY: a zeroed stat is a valid one to be filled for an open descriptor.
    let mut about: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut about) } != 0 {
        return None;
    }
    Some(shared_image(about.st_ino as u64))
}

fn turn(transform: Transform) -> Turn {
    match transform {
        Transform::Normal => Turn::None,
        Transform::Flipped => Turn::FlipX,
        Transform::Flipped180 => Turn::FlipY,
        Transform::_180 => Turn::Half,
        Transform::_270 => Turn::Quarter,
        Transform::Flipped90 => Turn::FlipXQuarter,
        Transform::Flipped270 => Turn::FlipYQuarter,
        Transform::_90 => Turn::ThreeQuarters,
    }
}

/// Copies `rect` of what an app drew with the CPU out in rows, a bounded piece at a time.
pub fn rows(
    buffer: &WlBuffer,
    rect: Rect,
    pixel: usize,
    put: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    const PIECE: usize = 256 * 1024;
    if let Ok(one) = get_single_pixel_buffer(buffer) {
        return put(&one.rgba8888());
    }
    with_buffer_contents(buffer, |start, length, about| {
        let row = rect.width() as usize * pixel;
        let all = row * rect.height() as usize;
        let mut piece: Vec<u8> = Vec::with_capacity(all.min(PIECE.max(row)));
        for y in rect.top..rect.bottom {
            let at = about.offset as usize
                + y as usize * about.stride as usize
                + rect.left as usize * pixel;
            if at + row > length {
                return Err(io::Error::other("a buffer ends before its last row"));
            }
            if piece.len() + row > piece.capacity() {
                put(&piece)?;
                piece.clear();
            }
            let filled = piece.len();
            // SAFETY: the row lies in the pool, which stays mapped while this runs, and in the
            // piece's own capacity. The app may write it meanwhile, which only mixes pixels.
            unsafe {
                std::ptr::copy_nonoverlapping(start.add(at), piece.as_mut_ptr().add(filled), row);
                piece.set_len(filled + row);
            }
        }
        put(&piece)
    })
    .map_err(|error| io::Error::other(error.to_string()))?
}

/// The changed part of a surface's content since `holds`, within its buffer.
fn damage(state: &RendererSurfaceState, holds: Option<CommitCounter>, size: (u32, u32)) -> Rect {
    state
        .damage_since(holds)
        .iter()
        .map(|rect| Rect {
            left: rect.loc.x,
            top: rect.loc.y,
            right: rect.loc.x + rect.size.w,
            bottom: rect.loc.y + rect.size.h,
        })
        .fold(Rect::default(), |all, one| all.unite(&one))
        .intersect(&Rect::sized(size.0, size.1))
}

/// A surface as a frame reads it.
struct Seen {
    surface: ObjectId,
    buffer: Buffer,
    commit: CommitCounter,
    layer: Layer,
    drm: u32,
    gpu: bool,
    /// The host reads the buffer itself, as the layer's image.
    named: bool,
    /// What each of its images lacks of the content, in their order.
    stale: Vec<Rect>,
}

fn see(
    surface: &WlSurface,
    state: &RendererSurfaceState,
    view: &SurfaceView,
    place: Point<i32, Logical>,
    kept: Option<&Kept>,
) -> Option<Seen> {
    let buffer = state.buffer()?;
    let (image, size, drm, gpu) = if let Ok(dmabuf) = get_dmabuf(buffer) {
        let size = dmabuf.size();
        (
            buffer_image(dmabuf)?,
            (size.w, size.h),
            dmabuf.format().code as u32,
            true,
        )
    } else if let Ok(pixel) = get_single_pixel_buffer(buffer) {
        let drm = if pixel.has_alpha() {
            ABGR8888
        } else {
            XBGR8888
        };
        (0, (1, 1), drm, false)
    } else {
        let (size, format) = with_buffer_contents(buffer, |_, _, about| {
            ((about.width, about.height), about.format)
        })
        .ok()?;
        (0, size, shm_format(format)?, false)
    };
    let size = (size.0.max(1) as u32, size.1.max(1) as u32);
    let crop: Rectangle<f64, BufferSpace> = view.src.to_buffer(
        f64::from(state.buffer_scale()),
        state.buffer_transform(),
        &state.buffer_size()?.to_f64(),
    );
    let whole = Rectangle::from_size(view.dst);
    let opaque = is_opaque(drm)
        || state
            .opaque_regions()
            .is_some_and(|regions| regions.iter().any(|region| region.contains_rect(whole)));
    let commit = state.current_commit();
    let seen = kept.and_then(|kept| kept.seen);
    Some(Seen {
        surface: surface.id(),
        buffer: buffer.clone(),
        commit,
        layer: Layer {
            surface: surface.id().protocol_id(),
            image,
            size,
            crop: [
                crop.loc.x as f32,
                crop.loc.y as f32,
                (crop.loc.x + crop.size.w) as f32,
                (crop.loc.y + crop.size.h) as f32,
            ],
            place: [
                f64::from(place.x),
                f64::from(place.y),
                f64::from(view.dst.w),
                f64::from(view.dst.h),
            ],
            turn: turn(state.buffer_transform()),
            opaque,
            showable: true,
            changed: (seen != Some(commit)).then(|| damage(state, seen, size)),
        },
        drm,
        gpu,
        named: gpu,
        stale: kept
            .map(|kept| {
                kept.images
                    .iter()
                    .map(|image| damage(state, image.holds, size))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// The surfaces over a window of X11, back to front, and where each lies in it.
fn over<'a>(
    overs: &'a Overs,
    role: &Role,
) -> impl Iterator<Item = (&'a WlSurface, (i32, i32))> + 'a {
    let window = match role {
        Role::X11(window) => Some(window.window_id()),
        _ => None,
    };
    (window.into_iter()).flat_map(|window| overs.of(window))
}

/// `surface` and those below it, back to front, with its corner at `place`.
fn see_all(surface: &WlSurface, place: Point<i32, Logical>, kept: &KeptSurfaces) -> Vec<Seen> {
    let mut seen: Vec<Seen> = Vec::new();
    with_surface_tree_upward(
        surface,
        place,
        |_, states, at| {
            let view = states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|state| state.lock().ok()?.view());
            match view {
                Some(view) => TraversalAction::DoChildren(*at + view.offset),
                None => TraversalAction::SkipChildren,
            }
        },
        |surface, states, at| {
            let Some(state) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return;
            };
            let Ok(state) = state.lock() else { return };
            let Some(view) = state.view() else { return };
            seen.extend(see(
                surface,
                &state,
                &view,
                *at + view.offset,
                kept.get(&surface.id()),
            ));
        },
        |_, _, _| true,
    );
    seen
}

/// Brings an image up to what the app drew in a surface. `alone`: the image is the window's
/// whole frame, so the one the host shows is not drawn over.
fn upload(pictures: &mut Pictures, kept: &mut Kept, one: &mut Seen, alone: bool) -> io::Result<()> {
    kept.seen = Some(one.commit);
    if one.named {
        for image in kept.images.drain(..) {
            pictures.drop_image(image.name);
        }
        return Ok(());
    }
    let (size, drm) = (one.layer.size, one.drm);
    // One that has this content already, else one the host does not show.
    let found = kept
        .images
        .iter()
        .position(|image| image.holds == Some(one.commit) && image.size == size)
        .or_else(|| kept.images.iter().position(|image| !image.posted));
    let at = match found {
        Some(at) if kept.images[at].size == size && kept.images[at].drm == drm => at,
        found => {
            let image = Image {
                name: pictures.screen.create(size, Some(drm))?,
                size,
                drm,
                holds: None,
                posted: false,
            };
            match found {
                Some(at) => {
                    let old = std::mem::replace(&mut kept.images[at], image);
                    pictures.drop_image(old.name);
                    at
                }
                None => {
                    kept.images.push(image);
                    kept.images.len() - 1
                }
            }
        }
    };
    let image = &mut kept.images[at];
    if image.holds != Some(one.commit) {
        let rect = match image.holds {
            Some(_) => one.stale.get(at).copied(),
            None => None,
        }
        .unwrap_or_else(|| Rect::sized(size.0, size.1));
        if !rect.is_empty() {
            let bytes = upload_format(drm).map_or(4, |(_, _, bytes)| bytes as usize);
            let buffer = &one.buffer;
            pictures.screen.update(image.name, rect, drm, &mut |put| {
                rows(buffer, rect, bytes, put)
            })?;
        }
        image.holds = Some(one.commit);
    }
    one.layer.image = image.name;
    for (index, image) in kept.images.iter_mut().enumerate() {
        image.posted = alone && index == at;
    }
    // Two are the most a surface needs: the shown one and the next.
    if kept.images.len() > 2 {
        let spare = (0..kept.images.len())
            .find(|index| *index != at)
            .unwrap_or(0);
        pictures.drop_image(kept.images.remove(spare).name);
    }
    Ok(())
}

impl State {
    /// Something of the window's surfaces changed: its frame goes out now, or with the next
    /// refresh when this one has had its frame.
    pub fn draw(&mut self, id: i32) {
        self.collect(id);
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        window.frames.waiting = true;
        if !window.frames.out && !window.suspended {
            self.send_frame(id);
        }
        self.follow_screen();
    }

    /// [`State::draw`], when what the window is made of is other than before.
    pub fn draw_whole(&mut self, id: i32) {
        if let Some(window) = self.windows.get_mut(&id) {
            window.frames.history.forget();
        }
        self.draw(id);
    }

    /// Takes the callbacks the window's surfaces asked for since the last commit.
    fn collect(&mut self, id: i32) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let own = window.surface();
        let over = over(&self.overs, &window.role).map(|(surface, _)| surface.clone());
        let frames = &mut window.frames;
        for surface in own.into_iter().chain(over) {
            with_surface_tree_downward(
                &surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |_, states, _| {
                    frames.callbacks.append(
                        &mut states
                            .cached_state
                            .get::<SurfaceAttributes>()
                            .current()
                            .frame_callbacks,
                    );
                    frames.feedback.append(
                        &mut states
                            .cached_state
                            .get::<PresentationFeedbackCachedState>()
                            .current()
                            .callbacks,
                    );
                },
                |_, _, _| true,
            );
        }
    }

    fn send_frame(&mut self, id: i32) {
        match self.try_frame(id) {
            Ok(true) => {
                if let Some(window) = self.windows.get_mut(&id) {
                    window.frames.out = true;
                    window.frames.waiting = false;
                }
            }
            Ok(false) => {}
            Err(error) => {
                eprintln!("dsl-compositor: what draws the windows failed: {error}");
                self.reopen_graphics();
            }
        }
    }

    /// Sends the window's frame. `false` when there is nothing to send, or nowhere yet.
    fn try_frame(&mut self, id: i32) -> io::Result<bool> {
        let Some(picture) = self.picture(id) else {
            return Ok(false);
        };
        let (Some(pictures), Some(window)) = (self.pictures.as_mut(), self.windows.get_mut(&id))
        else {
            return Ok(false);
        };
        pictures.close_unused()?;
        let Some(surface) = window.surface().filter(|_| window.display != 0) else {
            return Ok(false);
        };
        let kept = &mut self.kept;
        let mut seen = see_all(&surface, Point::from((0, 0)) - picture.loc, kept);
        for (surface, (x, y)) in over(&self.overs, &window.role) {
            let units = 1.0 / window.scale;
            for mut one in see_all(surface, Point::from((x, y)), kept) {
                // Its app draws in the X server's pixels, whatever units the window has.
                one.layer.place = one.layer.place.map(|side| side * units);
                seen.push(one);
            }
        }
        if seen.is_empty() {
            return Ok(false);
        }
        let scale = window.scale;
        let drawn = (picture.size.w, picture.size.h);
        let size = frame_size(drawn, window.asked, scale);
        let alone = seen.len() == 1;
        for one in &mut seen {
            if one.gpu {
                one.layer.showable = pictures.screen.shows(one.layer.image);
            } else if let Some(image) = pictures.screen.reads(&one.buffer) {
                one.named = true;
                one.layer.image = image;
                // The host is told of the layers, also when there is one.
                one.layer.showable = false;
            }
            upload(
                pictures,
                kept.entry(one.surface.clone()).or_default(),
                one,
                alone,
            )?;
        }
        let layers: Vec<Layer> = seen.iter().map(|one| one.layer.clone()).collect();
        let frames = &mut window.frames;
        let plan = frames.history.next(size, &layers, scale);
        let first = frames.display.is_none();
        if frames.display != Some(size) {
            pictures.screen.size_display(window.display, size, first)?;
            frames.display = Some(size);
        }
        match plan {
            Plan::Same => {}
            Plan::Post(image) => {
                let changed = layers
                    .iter()
                    .find(|layer| layer.image == image)
                    .and_then(|layer| layer.changed)
                    .filter(|_| !first);
                pictures.screen.post(window.display, image, size, changed)?;
            }
            Plan::Compose { layers, changed } => {
                let target = compose(pictures, frames, &layers, size, changed)?;
                pictures
                    .screen
                    .post(window.display, target, size, (!first).then_some(changed))?;
            }
        }
        frames.held = seen
            .into_iter()
            .filter(|one| one.named)
            .map(|one| (one.layer.image, one.buffer))
            .collect();
        let resized = frames.size.replace(size) != Some(size);
        let display = window.display;
        if first {
            self.tell(Body::WindowFrames(control::TaskFrames {
                task_id: id,
                display_id: display,
            }));
        }
        if resized {
            self.announce(id);
        }
        Ok(true)
    }

    /// Asks for the screen's next refresh when a window waits for it.
    pub fn follow_screen(&mut self) {
        let wanted = self.windows.values().any(|window| {
            let frames = &window.frames;
            !window.suspended
                && (frames.out || !frames.callbacks.is_empty() || !frames.feedback.is_empty())
        });
        if !wanted || self.ticking {
            return;
        }
        let timer = Timer::from_deadline(self.clock.next(Instant::now()));
        self.ticking = self
            .handle
            .insert_source(timer, |_, _, state| {
                state.ticking = false;
                state.refreshed();
                TimeoutAction::Drop
            })
            .is_ok();
    }

    /// The host's screen refreshed: what went out is shown.
    fn refreshed(&mut self) {
        let now: Duration = SystemClock::<Monotonic>::new().now().into();
        self.refreshes += 1;
        let refresh = Refresh::fixed(self.clock.period());
        let ids: Vec<i32> = self
            .windows
            .iter()
            .filter(|(_, window)| !window.suspended)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let output = self.output_of(id);
            let Some(window) = self.windows.get_mut(&id) else {
                continue;
            };
            let frames = &mut window.frames;
            if std::mem::take(&mut frames.out) {
                let held = std::mem::take(&mut frames.held);
                let pictures = self.pictures.as_ref();
                // The frame before is not on the screen any more; the host says so itself of
                // the buffers it shows without a renderer.
                frames.before.retain(|(image, _)| {
                    held.iter().any(|(now, _)| now == image)
                        || pictures.is_some_and(|pictures| pictures.screen.busy(*image))
                });
                frames.before.extend(held);
            }
            for callback in frames.callbacks.drain(..) {
                callback.done(now.as_millis() as u32);
            }
            for feedback in frames.feedback.drain(..) {
                match &output {
                    Some(output) => feedback.presented(
                        output,
                        now,
                        refresh,
                        self.refreshes,
                        wp_presentation_feedback::Kind::Vsync,
                    ),
                    None => feedback.discarded(),
                }
            }
            if frames.waiting {
                self.send_frame(id);
            }
        }
        self.follow_screen();
    }

    /// The host's desktop is done with a buffer it showed itself.
    pub fn buffer_released(&mut self, display: u32, image: u32) {
        let Some(pictures) = self.pictures.as_mut() else {
            return;
        };
        pictures.screen.released(display, image);
        for window in self.windows.values_mut().filter(|w| w.display == display) {
            // The frame that is out now is not what was released.
            let newest = window.frames.before.len().saturating_sub(1);
            let mut at = 0;
            window.frames.before.retain(|(held, _)| {
                let keep = *held != image || at == newest;
                at += 1;
                keep
            });
        }
    }

    /// The host read this frame of the window's, so the app may draw into its buffers again.
    pub fn frame_read(&mut self, display: u32, frame: u64) {
        let Some(pictures) = self.pictures.as_mut() else {
            return;
        };
        pictures.screen.read(display, frame);
        for window in self.windows.values_mut().filter(|w| w.display == display) {
            let before = &mut window.frames.before;
            before.retain(|(image, _)| pictures.screen.busy(*image));
        }
    }

    pub fn lose_graphics(&mut self) {
        self.pictures = None;
        self.kept.clear();
        for window in self.windows.values_mut() {
            window.frames.forget();
        }
    }

    /// What draws failed in the middle of something. It is opened again once the loop turns.
    fn reopen_graphics(&mut self) {
        self.lose_graphics();
        self.handle.insert_idle(|state| {
            if state.pictures.is_none() && state.host.is_some() {
                state.open_graphics();
            }
        });
    }

    /// Opens what draws and sends every window's frame to it. When there is none it is tried
    /// again with the next window manager, which starts it.
    pub fn open_graphics(&mut self) {
        self.lose_graphics();
        let direct = std::path::Path::new("/dev")
            .join(format!("host-{}", dsl_base_protocol::BUFFERS_LINK))
            .exists();
        let opened: io::Result<Box<dyn Screen>> =
            if let (Some(key), Some(host)) = (self.loans, self.host.as_ref()) {
                let memory = Memory::new(host.clone(), key);
                Ok(Box::new(Mixed::new(memory, has_renderer())))
            } else if direct {
                own_screen(self.host_takes_gpu)
            } else {
                // The host says next that it reads the apps' memory. Its renderer is not called before
                // an app draws with the GPU.
                return;
            };
        let mut pictures = match opened {
            Ok(screen) => Pictures::new(screen),
            Err(error) => {
                eprintln!("dsl-compositor: the host draws nothing yet: {error}");
                return;
            }
        };
        for window in self.windows.values() {
            (pictures.screen).numbered(window.display, window.renderer_display);
        }
        for (image, buffer) in self.buffers.values() {
            if let Err(error) = pictures.open(*image, buffer) {
                eprintln!("dsl-compositor: an app's buffer is not shown: {error}");
            }
        }
        self.offer_buffers(&*pictures.screen);
        self.pictures = Some(pictures);
        for id in self.windows.keys().copied().collect::<Vec<_>>() {
            self.draw(id);
        }
    }

    pub fn surface_gone(&mut self, surface: &ObjectId) {
        if let (Some(kept), Some(pictures)) = (self.kept.remove(surface), self.pictures.as_mut()) {
            for image in kept.images {
                pictures.drop_image(image.name);
            }
        }
    }
}

/// What draws on a Linux host: the GPU, or the processor where the GPU does not or its pictures are not
/// shown.
fn own_screen(gpu: bool) -> io::Result<Box<dyn Screen>> {
    if gpu {
        match Direct::open() {
            Ok(direct) => return Ok(Box::new(direct)),
            Err(why) => eprintln!("dsl-compositor: the windows are drawn without the GPU: {why}"),
        }
    }
    Ok(Box::new(Drawn::open()?))
}

/// Lays the layers into an image the host does not show now, and says which.
fn compose(
    pictures: &mut Pictures,
    frames: &mut Frames,
    layers: &[crate::gfx::ComposeLayer],
    size: (u32, u32),
    changed: Rect,
) -> io::Result<u32> {
    // Those of another size are of no more use.
    for (image, _) in frames.targets.extract_other(size) {
        pictures.drop_image(image);
    }
    for _ in 0..frames.targets.len() {
        let at = frames.next_target % frames.targets.len();
        frames.next_target = at + 1;
        let target = frames.targets[at].0;
        if let Composed::Done = pictures.screen.compose(target, layers, changed)? {
            return Ok(target);
        }
    }
    let target = pictures.screen.create(size, None)?;
    frames.targets.push((target, size));
    frames.next_target = 0;
    match pictures.screen.compose(target, layers, changed)? {
        Composed::Done => Ok(target),
        Composed::TargetBusy => Err(io::Error::other("a new image is shown already")),
    }
}

trait Other {
    fn extract_other(&mut self, size: (u32, u32)) -> Vec<(u32, (u32, u32))>;
}

impl Other for Vec<(u32, (u32, u32))> {
    fn extract_other(&mut self, size: (u32, u32)) -> Vec<(u32, (u32, u32))> {
        let (same, other) = std::mem::take(self)
            .into_iter()
            .partition(|(_, of)| *of == size);
        *self = same;
        other
    }
}

/// What is kept of each surface.
pub type KeptSurfaces = HashMap<ObjectId, Kept>;
