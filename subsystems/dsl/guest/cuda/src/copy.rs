//! Copies that have memory of the program on one side.
//!
//! The device reads and writes memory the program allocated or registered for it where it is.
//! Any other memory is copied as every driver does it: a piece at a time through memory the
//! device can reach, of which each thread keeps two blocks. The device copies one while the
//! program's side of the other is done, and only a block that is still in use is waited for.
//!
//! What the program has of a file in its memory, and never wrote to, does not come into its memory for
//! a large copy: the host reads the file itself and has the device copy that.
//!
//! While a stream is captured a copy runs later, and more than once. Then the program's pages
//! themselves are lent, and stay so.

use crate::memory::{self, Kind, Whose};
use crate::{context, done, either, error, give, list, wire, LINES};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// What goes through at once.
const BLOCK: usize = 512 << 10;

/// The stream a copy is on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct On {
    stream: u64,
    /// The thread's own default stream is meant when there is none.
    own: bool,
}

/// One block that both sides have.
#[derive(Default)]
struct Block {
    at: u64,
    there: u64,
    used: usize,
    /// The stream and the context that use it.
    by: Option<(On, u64)>,
}

/// A thread's blocks.
#[derive(Default)]
struct Blocks {
    blocks: [Block; 2],
    now: usize,
}

/// A place in a block, and the block's number.
#[derive(Clone, Copy)]
struct Room {
    at: u64,
    there: u64,
    block: u32,
}

impl Drop for Blocks {
    fn drop(&mut self) {
        for block in &self.blocks {
            if block.at != 0 {
                // SAFETY: this thread's own memory. The host waits for the copies on it first.
                unsafe { memory::exports::cuMemFreeHost(block.at) };
            }
        }
    }
}

impl Blocks {
    /// Room for `len` bytes that nothing uses.
    fn room(&mut self, len: usize, by: (On, u64)) -> Result<Room, i32> {
        let now = &self.blocks[self.now];
        if now.at == 0 || now.used + len > BLOCK || now.by != Some(by) {
            let next = if now.at == 0 { self.now } else { 1 - self.now };
            let block = &mut self.blocks[next];
            if block.at == 0 {
                block.at = memory::allocate(BLOCK, Kind::Host(0))?;
                block.there = memory::there(block.at, BLOCK as u64).ok_or(error::INVALID_VALUE)?;
            } else if block.by.is_some() {
                reach(next as u32)?;
            }
            (block.used, block.by) = (0, Some(by));
            self.now = next;
        }
        let block = &mut self.blocks[self.now];
        let room = Room {
            at: block.at + block.used as u64,
            there: block.there + block.used as u64,
            block: self.now as u32,
        };
        block.used = (block.used + len).next_multiple_of(64);
        Ok(room)
    }
}

fn reach(block: u32) -> Result<(), i32> {
    // SAFETY: a number.
    match unsafe { wire::reach(block) } {
        0 => Ok(()),
        error => Err(error),
    }
}

/// The program's side of a copy, without its beginning.
#[derive(Clone, Copy)]
struct Side {
    at: u64,
    /// From a row to the next, and from a layer to the next.
    pitch: usize,
    layer: usize,
}

/// How much is copied.
#[derive(Clone, Copy)]
struct Shape {
    width: usize,
    rows: usize,
    layers: usize,
}

/// A part of a copy, which lies whole in a block with rows of `width`.
#[derive(Clone, Copy)]
struct Piece {
    x: usize,
    y: usize,
    z: usize,
    width: usize,
    rows: usize,
}

fn pieces(shape: Shape) -> impl Iterator<Item = Piece> {
    let width = shape.width.clamp(1, BLOCK);
    let rows = (BLOCK / width).max(1);
    (0..shape.layers).flat_map(move |z| {
        (0..shape.rows).step_by(rows).flat_map(move |y| {
            (0..shape.width).step_by(width).map(move |x| Piece {
                x,
                y,
                z,
                width: width.min(shape.width - x),
                rows: rows.min(shape.rows - y),
            })
        })
    })
}

/// Copies between the program's rows and a block's.
///
/// # Safety
///
/// Both have the piece.
unsafe fn rows(side: &Side, piece: &Piece, block: u64, into_block: bool) {
    for row in 0..piece.rows {
        let program =
            side.at as usize + piece.z * side.layer + (piece.y + row) * side.pitch + piece.x;
        let block = block as usize + row * piece.width;
        // SAFETY: the caller's contract; a block is no memory the program knows of.
        unsafe {
            if into_block {
                std::ptr::copy_nonoverlapping(program as *const u8, block as *mut u8, piece.width);
            } else {
                std::ptr::copy_nonoverlapping(block as *const u8, program as *mut u8, piece.width);
            }
        }
    }
}

/// Copies through this thread's blocks. `issue` has the device copy a piece from or to where the
/// host has the block. What the program reads is all there when this returns.
///
/// # Safety
///
/// The program's side has the shape.
unsafe fn through(
    to_device: bool,
    side: Side,
    shape: Shape,
    on: On,
    issue: &dyn Fn(u64, &Piece) -> i32,
) -> i32 {
    thread_local! {
        static BLOCKS: RefCell<Blocks> = RefCell::new(Blocks::default());
    }
    let copy = |blocks: &mut Blocks| -> Result<(), i32> {
        let by = (on, context::current()?);
        let mut coming: VecDeque<(Room, Piece)> = VecDeque::new();
        let come = |coming: &mut VecDeque<(Room, Piece)>| -> Result<(), i32> {
            let Some((room, piece)) = coming.pop_front() else {
                return Ok(());
            };
            reach(room.block)?;
            // SAFETY: the caller's contract, and the device is done with the block.
            unsafe { rows(&side, &piece, room.at, false) };
            Ok(())
        };
        for piece in pieces(shape) {
            if coming.len() == 2 {
                come(&mut coming)?;
            }
            let room = blocks.room(piece.width * piece.rows, by)?;
            if to_device {
                // SAFETY: the caller's contract, and nobody else uses the room.
                unsafe { rows(&side, &piece, room.at, true) };
            }
            let result = issue(room.there, &piece);
            // SAFETY: numbers.
            let marked = unsafe { wire::mark(room.block, on.stream, u32::from(on.own)) };
            if result != 0 || marked != 0 {
                return Err(if result != 0 { result } else { marked });
            }
            if !to_device {
                coming.push_back((room, piece));
            }
        }
        while !coming.is_empty() {
            come(&mut coming)?;
        }
        Ok(())
    };
    let done = BLOCKS.try_with(|blocks| copy(&mut blocks.borrow_mut()));
    match done.unwrap_or_else(|_| copy(&mut Blocks::default())) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

/// How many streams of the program are being captured.
static CAPTURES: AtomicUsize = AtomicUsize::new(0);

/// A capture began, or one that did ended.
pub fn capture(begins: bool) {
    if begins {
        CAPTURES.fetch_add(1, Ordering::SeqCst);
    } else {
        CAPTURES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether a copy on the stream is only written down for later.
pub fn capturing(stream: u64, own: bool) -> bool {
    captured(On { stream, own })
}

fn captured(on: On) -> bool {
    let mut status = 0u32;
    let to = (&raw mut status).cast();
    CAPTURES.load(Ordering::SeqCst) != 0
        // SAFETY: a word to write.
        && unsafe {
            either!(
                on.own,
                cuStreamIsCapturing,
                cuStreamIsCapturing_ptsz,
                (on.stream, to)
            )
        } == 0
        && status != 0
}

/// Memory that is lent for good: how long it is, and where the host has it.
static LENT: Mutex<BTreeMap<u64, (u64, u64)>> = Mutex::new(BTreeMap::new());

/// Where the host has memory of the program for good, because a graph uses it.
pub fn for_good(at: u64, len: u64) -> Result<u64, i32> {
    const PAGE: u64 = 4096;
    if let Some(there) = memory::there(at, len) {
        return Ok(there);
    }
    let end = at.checked_add(len).ok_or(error::INVALID_VALUE)?;
    let mut lent = LENT.lock().unwrap_or_else(|held| held.into_inner());
    let found = lent
        .iter()
        .find(|(&from, &(pages, _))| from <= at && end <= from + pages);
    if let Some((from, (_, there))) = found {
        return Ok(there + (at - from));
    }
    let from = at / PAGE * PAGE;
    let pages = end.next_multiple_of(PAGE) - from;
    let (there, _) = memory::lend(from, pages, memory::MAP_ONLY, false)?;
    lent.insert(from, (pages, there));
    Ok(there + (at - from))
}

/// Waits for all of a stream, and then copies the program's memory itself.
///
/// # Safety
///
/// Both have the shape.
unsafe fn by_hand(to: Side, from: Side, shape: Shape, on: On) -> i32 {
    // SAFETY: numbers, and then the caller's contract.
    unsafe {
        done!(either!(
            on.own,
            cuStreamSynchronize,
            cuStreamSynchronize_ptsz,
            (on.stream)
        ));
        for z in 0..shape.layers {
            for y in 0..shape.rows {
                std::ptr::copy(
                    (from.at as usize + z * from.layer + y * from.pitch) as *const u8,
                    (to.at as usize + z * to.layer + y * to.pitch) as *mut u8,
                    shape.width,
                );
            }
        }
    }
    0
}

fn line(at: u64) -> Side {
    Side {
        at,
        pitch: 0,
        layer: 0,
    }
}

fn of(width: usize) -> Shape {
    Shape {
        width,
        rows: 1,
        layers: 1,
    }
}

/// From the program to the device.
///
/// # Safety
///
/// `from` has the bytes. `now`: they are read before this returns, whatever memory it is.
unsafe fn to_device(to: u64, from: u64, len: usize, on: On, waits: bool, now: bool) -> i32 {
    if len == 0 {
        return 0;
    }
    let mut there = if now {
        None
    } else {
        memory::there(from, len as u64)
    };
    if there.is_none() && captured(on) {
        there = match for_good(from, len as u64) {
            Ok(there) => Some(there),
            Err(error) => return error,
        };
    }
    // SAFETY: the host looks at where it copies, and the caller has the bytes.
    unsafe {
        if let Some(from) = there {
            return if waits {
                either!(
                    on.own,
                    cuMemcpyHtoD_v2,
                    cuMemcpyHtoD_v2_ptds,
                    (to, from, len)
                )
            } else {
                either!(
                    on.own,
                    cuMemcpyHtoDAsync_v2,
                    cuMemcpyHtoDAsync_v2_ptsz,
                    (to, from, len, on.stream)
                )
            };
        }
        let done = match file_to_device(to, from, len, on) {
            Ok(done) => done,
            Err(error) => return error,
        };
        send(to + done as u64, from + done as u64, len - done, on)
    }
}

/// From the program to the device through this thread's blocks.
///
/// # Safety
///
/// `from` has the bytes.
unsafe fn send(to: u64, from: u64, len: usize, on: On) -> i32 {
    if len == 0 {
        return 0;
    }
    // SAFETY: the host looks at where it copies, and the caller has the bytes.
    unsafe {
        through(true, line(from), of(len), on, &|there, piece| {
            either!(
                on.own,
                cuMemcpyHtoDAsync_v2,
                cuMemcpyHtoDAsync_v2_ptsz,
                (to + piece.x as u64, there, piece.width, on.stream)
            )
        })
    }
}

/// What is asked of the host's disk at once at the least. To lend a file and to have memory for the device to
/// read costs about as much as the way of less through the program's memory does.
const FILE_LEAST: usize = 4 << 20;

/// Has the host send what the program has of files in its memory. How much of the copy is done then.
///
/// # Safety
///
/// `from` has the bytes.
unsafe fn file_to_device(to: u64, from: u64, len: usize, on: On) -> Result<usize, i32> {
    /// How many parts that are not lent are looked behind: a program that wrote here and there in
    /// what it mapped has many.
    const OTHERS: usize = 8;
    let (mut done, mut others) = (0, 0);
    while len - done >= FILE_LEAST && others < OTHERS {
        let (to, from) = (to + done as u64, from + done as u64);
        let left = (len - done) as u64;
        let Some((alike, lent)) = LINES.lend_file(from, left, FILE_LEAST as u64) else {
            break;
        };
        let mut sent = 0u64;
        if lent {
            // SAFETY: a word to write.
            let result = unsafe {
                wire::send_file(
                    from,
                    alike,
                    to,
                    on.stream,
                    u32::from(on.own),
                    (&raw mut sent).cast(),
                )
            };
            if result != 0 {
                return Err(result);
            }
            sent = sent.min(alike);
        } else {
            others += 1;
        }
        // SAFETY: the caller's contract. What a file does not have any more ends the program here, as
        // it does wherever it reads it.
        let result = unsafe { send(to + sent, from + sent, (alike - sent) as usize, on) };
        if result != 0 {
            return Err(result);
        }
        done += alike as usize;
    }
    Ok(done)
}

/// From the device to the program.
///
/// # Safety
///
/// `to` has the bytes.
unsafe fn from_device(to: u64, from: u64, len: usize, on: On, waits: bool) -> i32 {
    if len == 0 {
        return 0;
    }
    let mut there = memory::there(to, len as u64);
    if there.is_none() && captured(on) {
        there = match for_good(to, len as u64) {
            Ok(there) => Some(there),
            Err(error) => return error,
        };
    }
    // SAFETY: as in `to_device`.
    unsafe {
        if let Some(to) = there {
            return if waits {
                either!(
                    on.own,
                    cuMemcpyDtoH_v2,
                    cuMemcpyDtoH_v2_ptds,
                    (to, from, len)
                )
            } else {
                either!(
                    on.own,
                    cuMemcpyDtoHAsync_v2,
                    cuMemcpyDtoHAsync_v2_ptsz,
                    (to, from, len, on.stream)
                )
            };
        }
        through(false, line(to), of(len), on, &|there, piece| {
            either!(
                on.own,
                cuMemcpyDtoHAsync_v2,
                cuMemcpyDtoHAsync_v2_ptsz,
                (there, from + piece.x as u64, piece.width, on.stream)
            )
        })
    }
}

/// Between any two addresses.
///
/// # Safety
///
/// Both have the bytes.
unsafe fn between(to: u64, from: u64, len: usize, on: On, waits: bool, now: bool) -> i32 {
    if len == 0 {
        return 0;
    }
    let (whose_to, whose_from) = (
        memory::whose(to, len as u64),
        memory::whose(from, len as u64),
    );
    // SAFETY: the caller's contract, and the host looks at the device's addresses.
    unsafe {
        match (whose_to, whose_from) {
            (Whose::Device, Whose::Device) if waits => either!(
                on.own,
                cuMemcpyDtoD_v2,
                cuMemcpyDtoD_v2_ptds,
                (to, from, len)
            ),
            (Whose::Device, Whose::Device) => either!(
                on.own,
                cuMemcpyDtoDAsync_v2,
                cuMemcpyDtoDAsync_v2_ptsz,
                (to, from, len, on.stream)
            ),
            (Whose::Device, _) => to_device(to, from, len, on, waits, now),
            (_, Whose::Device) => from_device(to, from, len, on, waits),
            _ if captured(on) => match (for_good(to, len as u64), for_good(from, len as u64)) {
                (Ok(to), Ok(from)) => {
                    let mut copy = Descriptor::default();
                    copy.put_to(to, len);
                    copy.take_from(from, len);
                    copy.size([len, 1, 1]);
                    copy.go(Way::Three, on, false)
                }
                (Err(error), _) | (_, Err(error)) => error,
            },
            _ => by_hand(line(to), line(from), of(len), on),
        }
    }
}

/// A description of a copy of up to three dimensions, as `CUDA_MEMCPY3D_PEER` has it. That of
/// `CUDA_MEMCPY3D` is the same without the contexts, and one of two dimensions is brought into
/// this shape.
#[repr(C, align(8))]
#[derive(Clone, Default)]
struct Descriptor([u64; 25]);

/// The places of a side's words in a description, counted in words.
struct Places {
    x: usize,
    y: usize,
    z: usize,
    level: usize,
    kind: usize,
    host: usize,
    device: usize,
    array: usize,
    context: usize,
    pitch: usize,
    height: usize,
}

const fn places(first: usize) -> Places {
    Places {
        x: first,
        y: first + 1,
        z: first + 2,
        level: first + 3,
        kind: first + 4,
        host: first + 5,
        device: first + 6,
        array: first + 7,
        context: first + 8,
        pitch: first + 9,
        height: first + 10,
    }
}

const FROM: Places = places(0);
const TO: Places = places(11);
const WIDTH: usize = 22;

/// `CUmemorytype`.
const HOST: u64 = 1;
const DEVICE: u64 = 2;
const UNIFIED: u64 = 4;

/// Which function the program called.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Two,
    Unaligned,
    Three,
    Peer,
}

impl Descriptor {
    /// # Safety
    ///
    /// `at` has a `CUDA_MEMCPY3D` or a `CUDA_MEMCPY3D_PEER`.
    unsafe fn three(at: *const u8, peer: bool) -> Self {
        // SAFETY: the caller's contract.
        let mut this = Self(unsafe { at.cast::<[u64; 25]>().read_unaligned() });
        for side in [&FROM, &TO] {
            this.0[side.kind] &= 0xffff_ffff;
            if !peer {
                this.0[side.context] = 0;
            }
        }
        this
    }

    /// # Safety
    ///
    /// `at` has a `CUDA_MEMCPY2D`.
    unsafe fn two(at: *const u8) -> Self {
        // SAFETY: the caller's contract.
        let two = unsafe { at.cast::<[u64; 16]>().read_unaligned() };
        let mut this = Self::default();
        for (side, first) in [(&FROM, 0), (&TO, 7)] {
            this.0[side.x] = two[first];
            this.0[side.y] = two[first + 1];
            this.0[side.kind] = two[first + 2] & 0xffff_ffff;
            this.0[side.host] = two[first + 3];
            this.0[side.device] = two[first + 4];
            this.0[side.array] = two[first + 5];
            this.0[side.pitch] = two[first + 6];
        }
        this.0[WIDTH..].copy_from_slice(&[two[14], two[15], 1]);
        this
    }

    fn as_two(&self) -> [u64; 16] {
        let mut two = [0; 16];
        for (side, first) in [(&FROM, 0), (&TO, 7)] {
            two[first] = self.0[side.x];
            two[first + 1] = self.0[side.y];
            two[first + 2] = self.0[side.kind];
            two[first + 3] = self.0[side.host];
            two[first + 4] = self.0[side.device];
            two[first + 5] = self.0[side.array];
            two[first + 6] = self.0[side.pitch];
        }
        two[14..].copy_from_slice(&self.0[WIDTH..WIDTH + 2]);
        two
    }

    fn shape(&self) -> Shape {
        Shape {
            width: self.0[WIDTH] as usize,
            rows: self.0[WIDTH + 1] as usize,
            layers: self.0[WIDTH + 2] as usize,
        }
    }

    fn size(&mut self, [width, rows, layers]: [usize; 3]) {
        self.0[WIDTH..].copy_from_slice(&[width as u64, rows as u64, layers as u64]);
    }

    fn put_host(&mut self, side: &Places, at: u64, pitch: usize) {
        for word in [
            side.x,
            side.y,
            side.z,
            side.level,
            side.height,
            side.context,
        ] {
            self.0[word] = 0;
        }
        self.0[side.kind] = HOST;
        self.0[side.host] = at;
        self.0[side.pitch] = pitch as u64;
    }

    fn take_from(&mut self, at: u64, pitch: usize) {
        self.put_host(&FROM, at, pitch);
    }

    fn put_to(&mut self, at: u64, pitch: usize) {
        self.put_host(&TO, at, pitch);
    }

    /// The host's memory a side is, from its first byte.
    fn host(&self, side: &Places) -> Side {
        let [x, y, z] = [side.x, side.y, side.z].map(|word| self.0[word] as usize);
        let pitch = match self.0[side.pitch] as usize {
            0 => x + self.shape().width,
            pitch => pitch,
        };
        let height = match self.0[side.height] as usize {
            0 => y + self.shape().rows,
            height => height,
        };
        let layer = pitch.wrapping_mul(height);
        Side {
            at: self.0[side.host]
                .wrapping_add((z.wrapping_mul(layer)) as u64)
                .wrapping_add((y.wrapping_mul(pitch)) as u64)
                .wrapping_add(x as u64),
            pitch,
            layer,
        }
    }

    /// How many bytes of the host's memory there are between a side's first and last.
    fn span(&self, side: &Side) -> Option<u64> {
        let shape = self.shape();
        let layers = (shape.layers - 1).checked_mul(side.layer)?;
        let rows = (shape.rows - 1).checked_mul(side.pitch)?;
        Some(layers.checked_add(rows)?.checked_add(shape.width)? as u64)
    }

    /// Has the host do it.
    ///
    /// # Safety
    ///
    /// The host looks at every address.
    unsafe fn go(&self, way: Way, on: On, waits: bool) -> i32 {
        let whole = self.0.as_ptr().cast::<u8>();
        let two = self.as_two();
        let plane = two.as_ptr().cast::<u8>();
        // SAFETY: descriptions of the kind each function takes.
        unsafe {
            match (way, waits) {
                (Way::Two, true) => {
                    either!(on.own, cuMemcpy2D_v2, cuMemcpy2D_v2_ptds, (plane))
                }
                (Way::Unaligned, true) => either!(
                    on.own,
                    cuMemcpy2DUnaligned_v2,
                    cuMemcpy2DUnaligned_v2_ptds,
                    (plane)
                ),
                (Way::Two | Way::Unaligned, false) => either!(
                    on.own,
                    cuMemcpy2DAsync_v2,
                    cuMemcpy2DAsync_v2_ptsz,
                    (plane, on.stream)
                ),
                (Way::Three, true) => {
                    either!(on.own, cuMemcpy3D_v2, cuMemcpy3D_v2_ptds, (whole))
                }
                (Way::Three, false) => either!(
                    on.own,
                    cuMemcpy3DAsync_v2,
                    cuMemcpy3DAsync_v2_ptsz,
                    (whole, on.stream)
                ),
                (Way::Peer, true) => {
                    either!(on.own, cuMemcpy3DPeer, cuMemcpy3DPeer_ptds, (whole))
                }
                (Way::Peer, false) => either!(
                    on.own,
                    cuMemcpy3DPeerAsync,
                    cuMemcpy3DPeerAsync_ptsz,
                    (whole, on.stream)
                ),
            }
        }
    }

    /// Finds out whose memory unified sides are, and puts the host's own addresses in the place
    /// of the program's. Says which sides, from and to, are memory the host does not have.
    fn resolve(&mut self) -> Result<[Option<Side>; 2], i32> {
        let mut left = [None, None];
        for (side, left) in [&FROM, &TO].into_iter().zip(&mut left) {
            if self.0[side.kind] == UNIFIED {
                let at = self.0[side.device];
                if memory::whose(at, 1) == Whose::Device {
                    self.0[side.kind] = DEVICE;
                } else {
                    self.0[side.kind] = HOST;
                    self.0[side.host] = at;
                }
            }
            if self.0[side.kind] == HOST {
                let program = self.host(side);
                let span = self.span(&program).ok_or(error::INVALID_VALUE)?;
                match memory::there(program.at, span) {
                    Some(there) => {
                        let base = self.0[side.host];
                        self.0[side.host] = base.wrapping_add(there.wrapping_sub(program.at));
                    }
                    None => *left = Some(program),
                }
            }
        }
        Ok(left)
    }

    /// # Safety
    ///
    /// The program has what the description says.
    unsafe fn copy(mut self, way: Way, on: On, waits: bool) -> i32 {
        let shape = self.shape();
        if [shape.width, shape.rows, shape.layers].contains(&0) {
            return 0;
        }
        let both_hosts = |this: &Self| [&FROM, &TO].iter().all(|side| this.0[side.kind] == HOST);
        let mut left = match self.resolve() {
            Ok(left) => left,
            Err(error) => return error,
        };
        if left.iter().any(Option::is_some) && captured(on) {
            if let Err(error) = self.for_good() {
                return error;
            }
            left = [None, None];
        }
        // SAFETY: the caller's contract for the program's sides; the host looks at the others.
        unsafe {
            let (to_device, program) = match left {
                [None, None] => return self.go(way, on, waits),
                _ if both_hosts(&self) => {
                    // One of them may be the host's address by now.
                    let [from, to] = left;
                    let from = from.unwrap_or_else(|| self.host(&FROM));
                    let to = to.unwrap_or_else(|| self.host(&TO));
                    return by_hand(to, from, shape, on);
                }
                [Some(from), _] => (true, from),
                [_, Some(to)] => (false, to),
            };
            through(to_device, program, shape, on, &|there, piece| {
                let mut part = self.clone();
                let (block, other) = if to_device {
                    (&FROM, &TO)
                } else {
                    (&TO, &FROM)
                };
                part.put_host(block, there, piece.width);
                // The other side's rows have to stay as long as the program's description made
                // them.
                if part.0[other.pitch] == 0 && part.0[other.kind] == DEVICE {
                    part.0[other.pitch] = self.0[other.x] + shape.width as u64;
                }
                if part.0[other.height] == 0 && part.0[other.kind] == DEVICE {
                    part.0[other.height] = self.0[other.y] + shape.rows as u64;
                }
                part.0[other.x] += piece.x as u64;
                part.0[other.y] += piece.y as u64;
                part.0[other.z] += piece.z as u64;
                part.size([piece.width, piece.rows, 1]);
                part.go(way, on, false)
            })
        }
    }

    /// Lends the program's memory for good, for a copy that runs again and again.
    pub fn for_good(&mut self) -> Result<(), i32> {
        let left = self.resolve()?;
        for (side, program) in [&FROM, &TO].into_iter().zip(left) {
            if let Some(program) = program {
                let span = self.span(&program).ok_or(error::INVALID_VALUE)?;
                let there = for_good(program.at, span)?;
                let base = self.0[side.host];
                self.0[side.host] = base.wrapping_add(there.wrapping_sub(program.at));
            }
        }
        Ok(())
    }
}

/// The description of a copy a graph does, with addresses the host has.
///
/// # Safety
///
/// `at` has a `CUDA_MEMCPY3D`.
pub unsafe fn for_graph(at: *const u8) -> Result<[u64; 25], i32> {
    // SAFETY: the caller's contract.
    let mut copy = unsafe { Descriptor::three(at, false) };
    let shape = copy.shape();
    if ![shape.width, shape.rows, shape.layers].contains(&0) {
        copy.for_good()?;
    }
    Ok(copy.0)
}

/// Puts the program's own addresses into the description of a copy that a graph gave.
///
/// # Safety
///
/// `at` is null or has a `CUDA_MEMCPY3D`.
pub unsafe fn from_graph(at: *mut u8) {
    let words = at.cast::<u64>();
    for side in [&FROM, &TO] {
        // SAFETY: the caller's contract.
        unsafe {
            if at.is_null() || words.add(side.kind).read_unaligned() as u32 as u64 != HOST {
                continue;
            }
            let there = words.add(side.host).read_unaligned();
            let lent = LENT.lock().unwrap_or_else(|held| held.into_inner());
            let mut lent = lent.iter();
            let found = lent.find(|(_, &(len, at))| at <= there && there < at + len);
            let here = match found {
                Some((from, (_, at))) => Some(from + (there - at)),
                None => memory::here(there),
            };
            if let Some(here) = here {
                words.add(side.host).write_unaligned(here);
            }
        }
    }
}

/// Whether a copy's source has to be read before the call returns. An attribute holds from its
/// index to the next one's.
///
/// # Safety
///
/// The arrays have as many elements as the counts say.
unsafe fn read_at_once(copy: usize, attributes: u64, from: u64, count: usize) -> bool {
    /// The size of `CUmemcpyAttributes`, whose first word says when the source is read.
    const ATTRIBUTES: usize = 24;
    /// `CU_MEMCPY_SRC_ACCESS_ORDER_DURING_API_CALL`.
    const DURING_CALL: u32 = 2;
    // SAFETY: the caller's contract.
    unsafe {
        let from = list::<usize>(from as *const u8, count);
        let which = from.partition_point(|&first| first <= copy);
        which > 0
            && attributes != 0
            && (attributes as *const u8)
                .add((which - 1) * ATTRIBUTES)
                .cast::<u32>()
                .read_unaligned()
                == DURING_CALL
    }
}

/// The exported functions.
#[allow(
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::too_many_arguments,
    unsafe_op_in_unsafe_fn
)]
pub mod exports {
    use super::*;

    const fn on(stream: u64, own: bool) -> On {
        On { stream, own }
    }

    pub unsafe fn cuMemcpy(dst: u64, src: u64, ByteCount: usize, own: bool) -> i32 {
        between(dst, src, ByteCount, on(0, own), true, false)
    }

    pub unsafe fn cuMemcpyAsync(
        dst: u64,
        src: u64,
        ByteCount: usize,
        hStream: u64,
        own: bool,
    ) -> i32 {
        between(dst, src, ByteCount, on(hStream, own), false, false)
    }

    fn peer(dst: u64, dst_context: u64, src: u64, src_context: u64, len: usize) -> Descriptor {
        let mut copy = Descriptor::default();
        for (side, at, context) in [(&FROM, src, src_context), (&TO, dst, dst_context)] {
            copy.0[side.kind] = DEVICE;
            copy.0[side.device] = at;
            copy.0[side.context] = context;
            copy.0[side.pitch] = len as u64;
            copy.0[side.height] = 1;
        }
        copy.size([len, 1, 1]);
        copy
    }

    pub unsafe fn cuMemcpyPeer(
        dstDevice: u64,
        dstContext: u64,
        srcDevice: u64,
        srcContext: u64,
        ByteCount: usize,
        own: bool,
    ) -> i32 {
        peer(dstDevice, dstContext, srcDevice, srcContext, ByteCount).copy(
            Way::Peer,
            on(0, own),
            true,
        )
    }

    pub unsafe fn cuMemcpyPeerAsync(
        dstDevice: u64,
        dstContext: u64,
        srcDevice: u64,
        srcContext: u64,
        ByteCount: usize,
        hStream: u64,
        own: bool,
    ) -> i32 {
        peer(dstDevice, dstContext, srcDevice, srcContext, ByteCount).copy(
            Way::Peer,
            on(hStream, own),
            false,
        )
    }

    pub unsafe fn cuMemcpyHtoD_v2(dst: u64, src: u64, ByteCount: usize, own: bool) -> i32 {
        to_device(dst, src, ByteCount, on(0, own), true, false)
    }

    pub unsafe fn cuMemcpyHtoDAsync_v2(
        dst: u64,
        src: u64,
        ByteCount: usize,
        hStream: u64,
        own: bool,
    ) -> i32 {
        to_device(dst, src, ByteCount, on(hStream, own), false, false)
    }

    pub unsafe fn cuMemcpyDtoH_v2(dst: u64, src: u64, ByteCount: usize, own: bool) -> i32 {
        from_device(dst, src, ByteCount, on(0, own), true)
    }

    pub unsafe fn cuMemcpyDtoHAsync_v2(
        dst: u64,
        src: u64,
        ByteCount: usize,
        hStream: u64,
        own: bool,
    ) -> i32 {
        from_device(dst, src, ByteCount, on(hStream, own), false)
    }

    /// An array's row, from an offset in bytes on.
    fn array(into: bool, array: u64, offset: usize, host: u64, len: usize) -> Descriptor {
        /// `CU_MEMORYTYPE_ARRAY`.
        const ARRAY: u64 = 3;
        let mut copy = Descriptor::default();
        let (array_side, host_side) = if into { (&TO, &FROM) } else { (&FROM, &TO) };
        copy.0[array_side.kind] = ARRAY;
        copy.0[array_side.array] = array;
        copy.0[array_side.x] = offset as u64;
        copy.put_host(host_side, host, len);
        copy.size([len, 1, 1]);
        copy
    }

    pub unsafe fn cuMemcpyHtoA_v2(
        dstArray: u64,
        dstOffset: usize,
        srcHost: u64,
        ByteCount: usize,
        own: bool,
    ) -> i32 {
        array(true, dstArray, dstOffset, srcHost, ByteCount).copy(Way::Two, on(0, own), true)
    }

    pub unsafe fn cuMemcpyHtoAAsync_v2(
        dstArray: u64,
        dstOffset: usize,
        srcHost: u64,
        ByteCount: usize,
        hStream: u64,
        own: bool,
    ) -> i32 {
        array(true, dstArray, dstOffset, srcHost, ByteCount).copy(Way::Two, on(hStream, own), false)
    }

    pub unsafe fn cuMemcpyAtoH_v2(
        dstHost: u64,
        srcArray: u64,
        srcOffset: usize,
        ByteCount: usize,
        own: bool,
    ) -> i32 {
        array(false, srcArray, srcOffset, dstHost, ByteCount).copy(Way::Two, on(0, own), true)
    }

    pub unsafe fn cuMemcpyAtoHAsync_v2(
        dstHost: u64,
        srcArray: u64,
        srcOffset: usize,
        ByteCount: usize,
        hStream: u64,
        own: bool,
    ) -> i32 {
        array(false, srcArray, srcOffset, dstHost, ByteCount).copy(
            Way::Two,
            on(hStream, own),
            false,
        )
    }

    unsafe fn plane(pCopy: *const u8, way: Way, on: On, waits: bool) -> i32 {
        if pCopy.is_null() {
            return error::INVALID_VALUE;
        }
        Descriptor::two(pCopy).copy(way, on, waits)
    }

    pub unsafe fn cuMemcpy2D_v2(pCopy: *const u8, own: bool) -> i32 {
        plane(pCopy, Way::Two, on(0, own), true)
    }

    pub unsafe fn cuMemcpy2DUnaligned_v2(pCopy: *const u8, own: bool) -> i32 {
        plane(pCopy, Way::Unaligned, on(0, own), true)
    }

    pub unsafe fn cuMemcpy2DAsync_v2(pCopy: *const u8, hStream: u64, own: bool) -> i32 {
        plane(pCopy, Way::Two, on(hStream, own), false)
    }

    unsafe fn volume(pCopy: *const u8, way: Way, on: On, waits: bool) -> i32 {
        if pCopy.is_null() {
            return error::INVALID_VALUE;
        }
        Descriptor::three(pCopy, way == Way::Peer).copy(way, on, waits)
    }

    pub unsafe fn cuMemcpy3D_v2(pCopy: *const u8, own: bool) -> i32 {
        volume(pCopy, Way::Three, on(0, own), true)
    }

    pub unsafe fn cuMemcpy3DAsync_v2(pCopy: *const u8, hStream: u64, own: bool) -> i32 {
        volume(pCopy, Way::Three, on(hStream, own), false)
    }

    pub unsafe fn cuMemcpy3DPeer(pCopy: *const u8, own: bool) -> i32 {
        volume(pCopy, Way::Peer, on(0, own), true)
    }

    pub unsafe fn cuMemcpy3DPeerAsync(pCopy: *const u8, hStream: u64, own: bool) -> i32 {
        volume(pCopy, Way::Peer, on(hStream, own), false)
    }

    pub unsafe fn cuMemcpyBatchAsync(
        dsts: u64,
        srcs: u64,
        sizes: u64,
        count: usize,
        attrs: u64,
        attrsIdxs: u64,
        numAttrs: usize,
        failIdx: u64,
        hStream: u64,
        own: bool,
    ) -> i32 {
        let dsts = list::<u64>(dsts as *const u8, count);
        let srcs = list::<u64>(srcs as *const u8, count);
        let sizes = list::<usize>(sizes as *const u8, count);
        give(failIdx as *mut u8, usize::MAX);
        if count == 0 || [dsts.len(), srcs.len(), sizes.len()] != [count; 3] {
            return error::INVALID_VALUE;
        }
        for at in 0..count {
            let now = read_at_once(at, attrs, attrsIdxs, numAttrs);
            let on = on(hStream, own);
            let result = between(dsts[at], srcs[at], sizes[at], on, false, now);
            if result != 0 {
                give(failIdx as *mut u8, at);
                return result;
            }
        }
        0
    }

    pub unsafe fn cuMemcpyBatchAsync_v2(
        dsts: u64,
        srcs: u64,
        sizes: u64,
        count: usize,
        attrs: u64,
        attrsIdxs: u64,
        numAttrs: usize,
        hStream: u64,
        own: bool,
    ) -> i32 {
        cuMemcpyBatchAsync(
            dsts, srcs, sizes, count, attrs, attrsIdxs, numAttrs, 0, hStream, own,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_a_copy_of_any_shape_is_cut_into_pieces_that_cover_it_once() {
        for shape in [
            of(1),
            of(BLOCK),
            of(BLOCK * 3 + 5),
            Shape {
                width: 1000,
                rows: 700,
                layers: 3,
            },
            Shape {
                width: BLOCK + 7,
                rows: 2,
                layers: 2,
            },
        ] {
            let mut bytes = 0;
            for piece in pieces(shape) {
                assert!(piece.width * piece.rows <= BLOCK);
                assert!(piece.x + piece.width <= shape.width);
                assert!(piece.y + piece.rows <= shape.rows && piece.z < shape.layers);
                bytes += piece.width * piece.rows;
            }
            assert_eq!(bytes, shape.width * shape.rows * shape.layers);
        }
    }

    #[test]
    fn lfr8_a_copy_of_two_dimensions_keeps_its_words() {
        let two: [u64; 16] = std::array::from_fn(|at| at as u64 + 1);
        // SAFETY: as many bytes as the description has.
        let copy = unsafe { Descriptor::two(two.as_ptr().cast()) };
        assert_eq!(copy.as_two(), two);
        assert_eq!(copy.0[WIDTH + 2], 1);
    }
}
