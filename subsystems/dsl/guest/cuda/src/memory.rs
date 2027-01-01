//! Memory of the program that the device uses where it is, and whose memory an address is.
//!
//! What a program allocates or registers for the device is lent to the host once, and registered
//! there with the driver at the same addresses. The guest's own memory is the memory: nothing is
//! reserved for it and nothing is copied. `cuMemAllocManaged` is such memory too: the program
//! and the device use the same pages, which is what managed memory is to a program. Advice about
//! where its pages should lie has nothing to move, and is taken.

use crate::{done, error, give, list, wire, LINES};
use dsl_cuda_link::BLOCK;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, RwLock};

/// `CU_MEMHOSTREGISTER_PORTABLE` and `CU_MEMHOSTREGISTER_DEVICEMAP`: every context has it, and
/// kernels may use it.
const REGISTER: u32 = 1 | 2;
/// `CU_MEMHOSTREGISTER_READ_ONLY`.
const READ_ONLY: u32 = 8;
/// To `borrow`: the host only maps the memory.
pub const MAP_ONLY: u32 = 0x100;

/// Where the device's memory and the program's are allocated from, so that nothing else of the
/// program or of the host's process is likely to be there.
const NEAR: u64 = 0x6000_0000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `cuMemAllocHost` and `cuMemHostAlloc`, with the flags.
    Host(u32),
    Managed,
    /// `cuMemHostRegister`, with the flags.
    Registered(u32),
}

/// Memory both sides have.
#[derive(Clone, Copy, Debug)]
struct Range {
    /// What the program asked for.
    len: u64,
    /// The pages of it.
    from: u64,
    pages: u64,
    /// Where the host has `from`, and where the device has it.
    there: u64,
    device: u64,
    kind: Kind,
}

static RANGES: RwLock<BTreeMap<u64, Range>> = RwLock::new(BTreeMap::new());

fn ranges() -> std::sync::RwLockReadGuard<'static, BTreeMap<u64, Range>> {
    RANGES.read().unwrap_or_else(|held| held.into_inner())
}

fn ranges_mut() -> std::sync::RwLockWriteGuard<'static, BTreeMap<u64, Range>> {
    RANGES.write().unwrap_or_else(|held| held.into_inner())
}

fn range(at: u64) -> Option<(u64, Range)> {
    let ranges = ranges();
    let (&start, range) = ranges.range(..=at).next_back()?;
    (at - start < range.len).then_some((start, *range))
}

/// Where the host has `len` bytes at `at`, when they are lent.
pub fn there(at: u64, len: u64) -> Option<u64> {
    let (start, range) = range(at)?;
    (at - start)
        .checked_add(len)
        .is_some_and(|end| end <= range.len)
        .then(|| range.there + (at - range.from))
}

/// The program's address of memory the host has at `there`.
pub fn here(there: u64) -> Option<u64> {
    let ranges = ranges();
    let has = |range: &&Range| range.there <= there && there < range.there + range.pages;
    let range = ranges.values().find(has)?;
    Some(range.from + (there - range.there))
}

fn managed(at: u64) -> bool {
    range(at).is_some_and(|(_, range)| range.kind == Kind::Managed)
}

/// Lends pages to the host and has it use them. Gives where the host and the device have them.
pub fn lend(from: u64, pages: u64, flags: u32, read_only: bool) -> Result<(u64, u64), i32> {
    LINES.lend(from, pages, read_only)?;
    let (mut there, mut device) = (0u64, 0u64);
    // SAFETY: two words to write.
    let result = unsafe {
        wire::borrow(
            from,
            pages,
            flags,
            (&raw mut there).cast(),
            (&raw mut device).cast(),
        )
    };
    if result == 0 {
        Ok((there, device))
    } else {
        Err(result)
    }
}

pub fn allocate(len: usize, kind: Kind) -> Result<u64, i32> {
    if len == 0 {
        return Err(error::INVALID_VALUE);
    }
    let host = &LINES.process()?.host;
    let whole = len
        .checked_next_multiple_of(BLOCK)
        .ok_or(error::OUT_OF_MEMORY)?;
    let near = {
        // After the last one here.
        let ranges = ranges();
        let last = ranges
            .range(NEAR..NEAR + (1 << 44))
            .next_back()
            .map(|(_, range)| range.from + range.pages);
        last.unwrap_or(NEAR).next_multiple_of(BLOCK as u64)
    };
    let at = host.map(near, whole).map_err(|_| error::OUT_OF_MEMORY)?;
    let given_back = |error: i32| {
        // SAFETY: made just now, and nobody else knows of it.
        unsafe { host.unmap(at, whole) };
        error
    };
    let from = at as u64;
    let (there, device) = lend(from, whole as u64, REGISTER, false).map_err(given_back)?;
    // A program has one address for managed memory, so the device's has to be the same.
    if kind == Kind::Managed && device != from {
        // SAFETY: what was just lent.
        unsafe { wire::give_back(from) };
        return Err(given_back(error::OUT_OF_MEMORY));
    }
    ranges_mut().insert(
        from,
        Range {
            len: len as u64,
            from,
            pages: whole as u64,
            there,
            device,
            kind,
        },
    );
    Ok(from)
}

/// Frees what [`allocate`] gave, if `which` says it is what is meant.
fn free(at: u64, which: impl Fn(Kind) -> bool) -> Option<i32> {
    let range = {
        let mut ranges = ranges_mut();
        if !which(ranges.get(&at)?.kind) {
            return None;
        }
        ranges.remove(&at)?
    };
    // SAFETY: a number.
    let result = unsafe { wire::give_back(range.from) };
    if let Ok(process) = LINES.process() {
        // SAFETY: what `allocate` mapped, and the program says it is done with it. The pages stay
        // as long as the host still has them.
        unsafe { process.host.unmap(at as *mut u8, range.pages as usize) };
    }
    Some(result)
}

fn register(at: u64, len: usize, flags: u32) -> i32 {
    let Some(end) = at.checked_add(len as u64).filter(|_| at != 0 && len > 0) else {
        return error::INVALID_VALUE;
    };
    {
        let ranges = ranges();
        let before = ranges.range(..end).next_back();
        if before.is_some_and(|(&start, range)| start + range.len > at) {
            return error::ALREADY_REGISTERED;
        }
    }
    let from = at / PAGE * PAGE;
    let pages = end.next_multiple_of(PAGE) - from;
    let passed = REGISTER | (flags & READ_ONLY);
    match lend(from, pages, passed, flags & READ_ONLY != 0) {
        Ok((there, device)) => {
            ranges_mut().insert(
                at,
                Range {
                    len: len as u64,
                    from,
                    pages,
                    there,
                    device,
                    kind: Kind::Registered(flags),
                },
            );
            0
        }
        Err(error) => error,
    }
}

const PAGE: u64 = 4096;

/// Whose memory an address is that may be anybody's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    /// The program's, and the host has it here.
    Lent(u64),
    /// The program's alone.
    Program,
    Device,
}

/// The device's memory the host said something about, until something is freed.
#[derive(Default)]
struct Known {
    /// Which state of the device's memory it is from.
    of: u64,
    ranges: BTreeMap<u64, u64>,
    /// Those whose addresses this process keeps from being used for something else.
    kept: Vec<(u64, usize)>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
    of: 0,
    ranges: BTreeMap::new(),
    kept: Vec::new(),
});

fn known() -> MutexGuard<'static, Known> {
    let mut known = KNOWN.lock().unwrap_or_else(|held| held.into_inner());
    let now = LINES.memory();
    if known.of != now {
        known.of = now;
        known.ranges.clear();
        if let Ok(process) = LINES.process() {
            for (at, len) in known.kept.drain(..) {
                process.host.release(at, len);
            }
        }
    }
    known
}

/// Whose memory `len` bytes at `at` are.
pub fn whose(at: u64, len: u64) -> Whose {
    if let Some(there) = there(at, len) {
        return Whose::Lent(there);
    }
    let holds = |known: &Known| {
        let found = known.ranges.range(..=at).next_back();
        found.is_some_and(|(&start, &len)| at - start < len)
    };
    if holds(&known()) {
        return Whose::Device;
    }
    let (mut start, mut size) = (0u64, 0usize);
    // SAFETY: two words to write.
    let result = unsafe {
        wire::cuMemGetAddressRange_v2((&raw mut start).cast(), (&raw mut size).cast(), at)
    };
    // Memory of the program that the host's process has at other addresses is no device's.
    if result != 0 || size == 0 {
        return Whose::Program;
    }
    let mut known = known();
    known.ranges.insert(start, size as u64);
    if let Ok(process) = LINES.process() {
        let (from, end) = (start / PAGE * PAGE, start + size as u64);
        let len = (end.next_multiple_of(PAGE) - from) as usize;
        if process.host.keep(from, len) {
            known.kept.push((from, len));
        }
    }
    Whose::Device
}

/// `CUpointer_attribute`, those this library knows better than the host.
mod pointer {
    pub const MEMORY_TYPE: u32 = 2;
    pub const DEVICE_POINTER: u32 = 3;
    pub const HOST_POINTER: u32 = 4;
    pub const IS_MANAGED: u32 = 8;
    pub const RANGE_START_ADDR: u32 = 11;
    pub const RANGE_SIZE: u32 = 12;
    pub const ALLOWED_HANDLE_TYPES: u32 = 14;
}
/// `CU_MEMORYTYPE_HOST` and `CU_MEMORYTYPE_DEVICE`.
const HOST: u32 = 1;
const DEVICE: u32 = 2;

/// Kinds of what `attribute` asks about.
pub const OF_POINTER: u32 = 0;
pub const OF_POOL: u32 = 1;
pub const OF_GRAPH_MEMORY: u32 = 2;

/// Asks the host for an attribute whose size only the driver knows, and writes just the bytes it
/// wrote.
///
/// # Safety
///
/// `to` has room for what the attribute is.
unsafe fn attribute(which: u32, of: u64, attribute: u32, to: *mut u8) -> i32 {
    let (mut value, mut written) = ([0u8; 64], [0u8; 64]);
    // SAFETY: room for as many bytes.
    let result = unsafe {
        wire::attribute(
            which,
            of,
            attribute,
            value.as_mut_ptr(),
            written.as_mut_ptr(),
            value.len(),
        )
    };
    if result == 0 && !to.is_null() {
        for at in (0..value.len()).filter(|&at| written[at] != 0) {
            // SAFETY: the driver writes these bytes of the attribute, so the caller has them.
            unsafe { to.add(at).write(value[at]) };
        }
    }
    result
}

/// # Safety
///
/// As for `cuPointerGetAttribute`.
unsafe fn pointer_attribute(to: *mut u8, which: u32, of: u64) -> i32 {
    if to.is_null() {
        return error::INVALID_VALUE;
    }
    let Some((start, range)) = range(of) else {
        let mut kind = 0u32;
        // SAFETY: a word of that size, and then the caller's contract. What is the host's own
        // memory to the driver is not this program's.
        return unsafe {
            done!(attribute(
                OF_POINTER,
                of,
                pointer::MEMORY_TYPE,
                (&raw mut kind).cast()
            ));
            if kind == HOST {
                return error::INVALID_VALUE;
            }
            if which == pointer::ALLOWED_HANDLE_TYPES {
                let mut kinds = 0u64;
                done!(attribute(OF_POINTER, of, which, (&raw mut kinds).cast()));
                give(to, u64::from(crate::sharing::kinds(kinds as u32)));
                return 0;
            }
            attribute(OF_POINTER, of, which, to)
        };
    };
    let managed = range.kind == Kind::Managed;
    let device = range.device + (of - range.from);
    // SAFETY: each is the attribute's own type.
    unsafe {
        match which {
            pointer::MEMORY_TYPE => give(to, if managed { DEVICE } else { HOST }),
            pointer::DEVICE_POINTER => give(to, device),
            pointer::HOST_POINTER => give(to, of),
            pointer::IS_MANAGED => give(to, u32::from(managed)),
            pointer::RANGE_START_ADDR => give(to, start),
            pointer::RANGE_SIZE => give(to, range.len),
            _ => return attribute(OF_POINTER, device, which, to),
        }
    }
    0
}

/// `CUmem_range_attribute`: managed memory here lies where the program and the device both use it.
mod advice {
    pub const READ_MOSTLY: u32 = 1;
    pub const PREFERRED_LOCATION: u32 = 2;
    pub const ACCESSED_BY: u32 = 3;
    pub const LAST_PREFETCH_LOCATION: u32 = 4;
}

/// # Safety
///
/// `to` has room for `size` bytes.
unsafe fn range_attribute(to: *mut u8, size: usize, which: u32, at: u64, count: usize) -> i32 {
    /// `CU_DEVICE_INVALID`: nobody gave such advice.
    const NOWHERE: i32 = -2;
    let whole = range(at).is_some_and(|(start, range)| {
        range.kind == Kind::Managed && (at - start).saturating_add(count as u64) <= range.len
    });
    if !whole || to.is_null() || size == 0 || size % 4 != 0 {
        return error::INVALID_VALUE;
    }
    let value = match which {
        advice::READ_MOSTLY => 0,
        advice::PREFERRED_LOCATION | advice::ACCESSED_BY | advice::LAST_PREFETCH_LOCATION => {
            NOWHERE
        }
        _ => return error::UNSUPPORTED,
    };
    for at in 0..size / 4 {
        // SAFETY: inside the caller's room.
        unsafe { to.cast::<i32>().add(at).write_unaligned(value) };
    }
    0
}

/// Moving pages to where they are used first: they are where everybody uses them.
///
/// # Safety
///
/// The arrays have as many elements as `count` says.
unsafe fn all_managed(at: *const u8, sizes: *const u8, count: usize) -> i32 {
    // SAFETY: the caller's contract.
    let (at, sizes) = unsafe { (list::<u64>(at, count), list::<usize>(sizes, count)) };
    let whole = |(&at, &size): (&u64, &usize)| managed(at) && there(at, size as u64).is_some();
    if count == 0 || at.len() != sizes.len() || !at.iter().zip(sizes).all(whole) {
        return error::INVALID_VALUE;
    }
    0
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
    use crate::either;

    pub unsafe fn cuMemAllocHost_v2(pp: u64, bytesize: usize) -> i32 {
        cuMemHostAlloc(pp, bytesize, 0)
    }

    pub unsafe fn cuMemHostAlloc(pp: u64, bytesize: usize, Flags: u32) -> i32 {
        // PORTABLE, DEVICEMAP and WRITECOMBINED: the first two always hold, and the last one is
        // only advice about how the program will use it.
        if pp == 0 || Flags & !7 != 0 {
            return error::INVALID_VALUE;
        }
        match allocate(bytesize, Kind::Host(Flags)) {
            Ok(at) => {
                give(pp as *mut u8, at);
                0
            }
            Err(error) => error,
        }
    }

    pub unsafe fn cuMemFreeHost(p: u64) -> i32 {
        free(p, |kind| matches!(kind, Kind::Host(_))).unwrap_or(error::INVALID_VALUE)
    }

    pub unsafe fn cuMemAllocManaged(dptr: u64, bytesize: usize, flags: u32) -> i32 {
        // CU_MEM_ATTACH_GLOBAL or CU_MEM_ATTACH_HOST.
        if dptr == 0 || !(1..=2).contains(&flags) {
            return error::INVALID_VALUE;
        }
        match allocate(bytesize, Kind::Managed) {
            Ok(at) => {
                give(dptr as *mut u8, at);
                0
            }
            Err(error) => error,
        }
    }

    pub unsafe fn cuMemFree_v2(dptr: u64) -> i32 {
        free(dptr, |kind| kind == Kind::Managed).unwrap_or_else(|| wire::cuMemFree_v2(dptr))
    }

    pub unsafe fn cuMemHostRegister(p: u64, bytesize: usize, Flags: u32) -> i32 {
        register(p, bytesize, Flags)
    }

    pub unsafe fn cuMemHostRegister_v2(p: u64, bytesize: usize, Flags: u32) -> i32 {
        register(p, bytesize, Flags)
    }

    pub unsafe fn cuMemHostUnregister(p: u64) -> i32 {
        let range = {
            let mut ranges = ranges_mut();
            match ranges.get(&p) {
                Some(range) if matches!(range.kind, Kind::Registered(_)) => ranges.remove(&p),
                _ => None,
            }
        };
        range.map_or(error::NOT_REGISTERED, |range| wire::give_back(range.from))
    }

    pub unsafe fn cuMemHostGetDevicePointer_v2(pdptr: u64, p: u64, Flags: u32) -> i32 {
        match range(p) {
            Some((_, range)) if Flags == 0 && range.kind != Kind::Managed => {
                give(pdptr as *mut u8, range.device + (p - range.from));
                0
            }
            _ => error::INVALID_VALUE,
        }
    }

    pub unsafe fn cuMemHostGetFlags(pFlags: u64, p: u64) -> i32 {
        match range(p) {
            Some((_, range)) => match range.kind {
                Kind::Host(flags) | Kind::Registered(flags) => {
                    give(pFlags as *mut u8, flags);
                    0
                }
                Kind::Managed => error::INVALID_VALUE,
            },
            None => error::INVALID_VALUE,
        }
    }

    pub unsafe fn cuMemGetAddressRange_v2(pbase: *mut u8, psize: *mut u8, dptr: u64) -> i32 {
        match range(dptr) {
            Some((start, range)) => {
                give(pbase, start + range.device - range.from);
                give(psize, range.len);
                0
            }
            None => wire::cuMemGetAddressRange_v2(pbase, psize, dptr),
        }
    }

    pub unsafe fn cuPointerGetAttribute(data: u64, attribute: u32, ptr: u64) -> i32 {
        pointer_attribute(data as *mut u8, attribute, ptr)
    }

    pub unsafe fn cuPointerGetAttributes(
        numAttributes: u32,
        attributes: u64,
        data: u64,
        ptr: u64,
    ) -> i32 {
        let count = numAttributes as usize;
        let which = list::<u32>(attributes as *const u8, count);
        let to = list::<*mut u8>(data as *const u8, count);
        if which.len() != count || to.len() != count {
            return error::INVALID_VALUE;
        }
        for (&which, &to) in which.iter().zip(to) {
            // An address nobody knows is no error here: what is asked about it is 0.
            let result = pointer_attribute(to, which, ptr);
            if result != 0 && result != error::INVALID_VALUE {
                return result;
            }
            if result == error::INVALID_VALUE && !to.is_null() {
                match which {
                    pointer::MEMORY_TYPE | pointer::IS_MANAGED | 6 | 9 | 10 | 13 | 15 | 16 => {
                        give(to, 0u32);
                    }
                    _ => give(to, 0u64),
                }
            }
        }
        0
    }

    pub unsafe fn cuPointerSetAttribute(value: *const u8, attribute: u32, ptr: u64) -> i32 {
        let ptr = range(ptr).map_or(ptr, |(_, range)| range.device + (ptr - range.from));
        wire::cuPointerSetAttribute(value, attribute, ptr)
    }

    pub unsafe fn cuMemRangeGetAttribute(
        data: u64,
        dataSize: usize,
        attribute: u32,
        devPtr: u64,
        count: usize,
    ) -> i32 {
        range_attribute(data as *mut u8, dataSize, attribute, devPtr, count)
    }

    pub unsafe fn cuMemRangeGetAttributes(
        data: u64,
        dataSizes: u64,
        attributes: u64,
        numAttributes: usize,
        devPtr: u64,
        count: usize,
    ) -> i32 {
        let to = list::<*mut u8>(data as *const u8, numAttributes);
        let sizes = list::<usize>(dataSizes as *const u8, numAttributes);
        let which = list::<u32>(attributes as *const u8, numAttributes);
        if to.is_empty() || sizes.len() != to.len() || which.len() != to.len() {
            return error::INVALID_VALUE;
        }
        for at in 0..to.len() {
            done!(range_attribute(to[at], sizes[at], which[at], devPtr, count));
        }
        0
    }

    pub unsafe fn cuMemAdvise(devPtr: u64, count: usize, advice: u32, device: i32) -> i32 {
        if managed(devPtr) {
            return if there(devPtr, count as u64).is_some() {
                0
            } else {
                error::INVALID_VALUE
            };
        }
        wire::cuMemAdvise(devPtr, count, advice, device)
    }

    pub unsafe fn cuMemAdvise_v2(devPtr: u64, count: usize, advice: u32, location: u64) -> i32 {
        if managed(devPtr) {
            return if there(devPtr, count as u64).is_some() {
                0
            } else {
                error::INVALID_VALUE
            };
        }
        wire::cuMemAdvise_v2(devPtr, count, advice, location)
    }

    pub unsafe fn cuMemPrefetchAsync(
        devPtr: u64,
        count: usize,
        dstDevice: i32,
        hStream: u64,
        own: bool,
    ) -> i32 {
        if managed(devPtr) {
            return all_managed((&raw const devPtr).cast(), (&raw const count).cast(), 1);
        }
        either!(
            own,
            cuMemPrefetchAsync,
            cuMemPrefetchAsync_ptsz,
            (devPtr, count, dstDevice, hStream)
        )
    }

    pub unsafe fn cuMemPrefetchAsync_v2(
        devPtr: u64,
        count: usize,
        location: u64,
        flags: u32,
        hStream: u64,
        own: bool,
    ) -> i32 {
        if managed(devPtr) {
            return all_managed((&raw const devPtr).cast(), (&raw const count).cast(), 1);
        }
        either!(
            own,
            cuMemPrefetchAsync_v2,
            cuMemPrefetchAsync_v2_ptsz,
            (devPtr, count, location, flags, hStream)
        )
    }

    pub unsafe fn cuMemPrefetchBatchAsync(
        dptrs: u64,
        sizes: u64,
        count: usize,
        _prefetchLocs: u64,
        _prefetchLocIdxs: u64,
        _numPrefetchLocs: usize,
        _flags: u64,
        _hStream: u64,
        _own: bool,
    ) -> i32 {
        all_managed(dptrs as *const u8, sizes as *const u8, count)
    }

    pub unsafe fn cuMemDiscardBatchAsync(
        dptrs: u64,
        sizes: u64,
        count: usize,
        _flags: u64,
        _hStream: u64,
        _own: bool,
    ) -> i32 {
        // What the memory holds may be lost, and is not.
        all_managed(dptrs as *const u8, sizes as *const u8, count)
    }

    pub unsafe fn cuMemDiscardAndPrefetchBatchAsync(
        dptrs: u64,
        sizes: u64,
        count: usize,
        _prefetchLocs: u64,
        _prefetchLocIdxs: u64,
        _numPrefetchLocs: usize,
        _flags: u64,
        _hStream: u64,
        _own: bool,
    ) -> i32 {
        all_managed(dptrs as *const u8, sizes as *const u8, count)
    }

    /// The first three attributes of a pool are numbers of 4 bytes, the others of 8.
    fn pool_attribute(which: u32) -> usize {
        if (1..=3).contains(&which) {
            4
        } else {
            8
        }
    }

    pub unsafe fn cuMemPoolGetAttribute(pool: u64, attr: u32, value: u64) -> i32 {
        attribute(OF_POOL, pool, attr, value as *mut u8)
    }

    pub unsafe fn cuMemPoolSetAttribute(pool: u64, attr: u32, value: u64) -> i32 {
        let size = pool_attribute(attr);
        if value == 0 {
            return error::INVALID_VALUE;
        }
        wire::set_attribute(OF_POOL, pool, attr, value as *const u8, size)
    }

    pub unsafe fn cuDeviceGetGraphMemAttribute(device: i32, attr: u32, value: u64) -> i32 {
        attribute(
            OF_GRAPH_MEMORY,
            device as u32 as u64,
            attr,
            value as *mut u8,
        )
    }

    pub unsafe fn cuDeviceSetGraphMemAttribute(device: i32, attr: u32, value: u64) -> i32 {
        if value == 0 {
            return error::INVALID_VALUE;
        }
        wire::set_attribute(
            OF_GRAPH_MEMORY,
            device as u32 as u64,
            attr,
            value as *const u8,
            8,
        )
    }
}
