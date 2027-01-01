//! The graphics memory the guest's kernel lends the renderer, on Windows: sections, which are
//! mapped into the renderer's reservations. What it does with that memory is the same on every
//! host ([`dsx_hal::lent_graphics`]).

use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::sync::Arc;

use dsx_gfx_sys::EntryPoints;
use dsx_hal::graphics_memory::DataWindow;
use dsx_hal::lent_graphics::{LentGraphics, Log, Reservations};
use dsx_kernel::links::lent::Pieces;
use dsx_kernel::links::SHARED_PIECE;
use dsx_memory::gather::CommittedOnTouch;
use dsx_memory::host_facts::{host::ComputerFacts, HostFacts};
use dsx_process::pipe::Pipe;

use crate::reservations::RendererGraphicsMemory;

/// What the renderer holds of a guest kernel's graphics memory.
pub type KernelGraphics = LentGraphics<Sections>;

/// The reservations of one table the kernel lent, with its sections mapped in them.
pub struct Sections {
    views: RendererGraphicsMemory,
    /// The table's and the slots' reservations, where the kernel's pieces are committed as the
    /// renderer first touches them: an entry's page when it writes the entry.
    _touched: [CommittedOnTouch; 2],
}

impl Reservations for Sections {
    fn lent(window: &DataWindow, first: Pieces) -> io::Result<Self> {
        let views = RendererGraphicsMemory::lent(window, first.into_sections(), SHARED_PIECE)?;
        let watch = |(base, len): (*mut u8, u64)| {
            // SAFETY: the reservation holds the kernel's lent pieces where units are mapped and
            // placeholders elsewhere, and stays as long as `Sections`, which holds this.
            unsafe { CommittedOnTouch::new(base, len as usize, true) }
        };
        Ok(Sections {
            _touched: [watch(views.table())?, watch(views.slots())?],
            views,
        })
    }

    fn table(&self) -> (*mut u8, u64) {
        self.views.table()
    }

    fn slots(&self) -> (*mut u8, u64) {
        self.views.slots()
    }

    fn window(&self) -> (*mut u8, u64) {
        self.views.window()
    }

    fn map_piece(&self, offset: u64, length: u64, parts: Vec<(u64, Pieces)>) -> io::Result<()> {
        let parts = (parts.into_iter())
            .map(|(at, pieces)| (at, pieces.into_sections()))
            .collect();
        (self.views).map_lent_piece(offset, length, parts, SHARED_PIECE)
    }

    fn unmap_piece(&self, offset: u64) {
        self.views.unmap_piece(offset);
    }

    fn map_unit(&self, unit: u64, memory: Pieces) -> io::Result<()> {
        (self.views).map_lent_unit(unit, memory.into_sections(), SHARED_PIECE)
    }

    fn unmap_unit(&self, unit: u64) {
        self.views.unmap_table_unit(unit);
    }
}

/// The graphics memory of the guest the renderer behind `entry` draws for. `cap` is the cap the
/// user's settings put on what it holds (0 for none). It takes nothing before the guest's kernel
/// lends something ([`connection`]).
pub fn memory(entry: &'static EntryPoints, cap: u64, log: Log) -> Arc<KernelGraphics> {
    let host_bytes = ComputerFacts
        .physical_memory_kb()
        .map_or(0, |kb| kb.saturating_mul(1024));
    LentGraphics::new(entry.set_shared_graphics_memory, cap, host_bytes, log)
}

/// Serves `pipe`, a connection of the guest's kernel to [`dsx_hal::graphics_link::LINK_NAME`],
/// from its first byte until it ends.
pub fn connection(memory: &KernelGraphics, pipe: OwnedHandle) -> Result<(), String> {
    let pipe = Both::new(pipe).map_err(|why| format!("the connection cannot be read: {why}"))?;
    memory.connection(pipe, |pipe| Ok(Box::new(pipe.try_clone()?)))
}

/// The connection as the renderer reads it on one thread and writes its requests on others.
struct Both(Arc<Pipe>);

impl Both {
    fn new(pipe: OwnedHandle) -> io::Result<Both> {
        Pipe::new(pipe).map(|pipe| Both(Arc::new(pipe)))
    }

    fn try_clone(&self) -> io::Result<Both> {
        Ok(Both(Arc::clone(&self.0)))
    }
}

impl Read for Both {
    fn read(&mut self, room: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(room)
    }
}

impl Write for Both {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (&*self.0).write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

impl AsHandle for Both {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }
}
