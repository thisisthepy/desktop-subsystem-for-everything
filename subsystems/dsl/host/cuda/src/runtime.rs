//! NVIDIA's CUDA runtime of the host, for one program of the guest. It is a part of [`super`]: its
//! calls come over the same rings, and streams, events, functions and memory are the driver's.
//!
//! The runtime is used as published, and it looks at the driver itself before it does anything. A
//! program's kernels are registered with it as a compiler has a program of the host do it, but
//! under the addresses that the guest's program knows them by, which are none here.

use super::*;
use std::sync::OnceLock;

/// What the definition of the calls makes.
#[allow(
    non_snake_case,
    non_camel_case_types,
    unused_variables,
    unused_mut,
    dead_code,
    clippy::all
)]
pub(super) mod calls {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/runtime.rs"));
}

pub use calls::Api;

/// The runtime of a program, once it asked for one, and what the program registered with it.
#[derive(Default)]
pub(super) struct Runtime {
    api: OnceLock<Api>,
    none: Api,
    parts: Mutex<Parts>,
}

#[derive(Default)]
struct Parts {
    /// The runtime's handles, by the guest's numbers.
    handles: BTreeMap<u64, u64>,
    /// Which part a kernel is of, and the driver's handles of those that were asked for.
    kernels: BTreeMap<u64, u64>,
    functions: BTreeMap<u64, Vec<(Kind, u64)>>,
    /// The code, which the runtime reads when it needs it, and what else it keeps addresses of.
    _files: Vec<Arc<dyn Memory>>,
    _kept: Vec<Vec<u64>>,
}

impl Runtime {
    pub fn is_open(&self) -> bool {
        self.api.get().is_some()
    }

    /// # Safety
    ///
    /// `find` gives the functions of the runtime.
    pub unsafe fn open(&self, find: &mut dyn FnMut(&'static str) -> *const ()) {
        // SAFETY: the caller's contract.
        let _ = self.api.set(unsafe { Api::load(find) });
    }
}

impl State {
    /// The runtime's functions: none before the program asked for a runtime.
    pub(super) fn runtime(&self) -> &Api {
        let runtime = &self.process.runtime;
        runtime.api.get().unwrap_or(&runtime.none)
    }
}

/// Bytes as the words they are.
fn words(bytes: &[u8]) -> Vec<u64> {
    let words = bytes.chunks(8).map(|word| {
        let mut whole = [0; 8];
        whole[..word.len()].copy_from_slice(word);
        u64::from_le_bytes(whole)
    });
    words.collect()
}

/// What the guest's `register` wrote.
struct Told<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Told<'_> {
    fn next<const N: usize>(&mut self) -> Option<[u64; N]> {
        let end = self.at.checked_add(N * 8)?;
        let bytes = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(std::array::from_fn(|word| word_at(bytes, word * 8)))
    }

    /// As many elements as the next word says, of which there cannot be more than there are bytes.
    fn many<const N: usize>(&mut self, count: u64) -> Option<Vec<[u64; N]>> {
        let count = usize::try_from(count).ok()?;
        (count <= self.bytes.len()).then_some(())?;
        (0..count).map(|_| self.next()).collect()
    }
}

struct Part {
    id: u64,
    code: (u64, u64),
    /// Each kernel's address, the place of its name, and its limit of threads.
    kernels: Vec<[u64; 3]>,
    /// Each variable's address, the place of its name, its size and its flags.
    variables: Vec<[u64; 4]>,
}

/// The ranges the code is in, the parts, and the names behind them.
type Registered<'a> = (Vec<[u64; 3]>, Vec<Part>, &'a [u8]);

fn read(bytes: &[u8]) -> Option<Registered<'_>> {
    let mut told = Told { bytes, at: 0 };
    let [ranges] = told.next()?;
    let ranges = told.many(ranges)?;
    let [count] = told.next()?;
    let mut parts = Vec::new();
    for _ in 0..count {
        let [id, at, len, kernels, variables] = told.next()?;
        parts.push(Part {
            id,
            code: (at, len),
            kernels: told.many(kernels)?,
            variables: told.many(variables)?,
        });
    }
    let names = bytes.get(told.at..)?;
    // Each name ends, or the last one would go on behind the bytes.
    (names.last().is_none_or(|&last| last == 0)).then_some((ranges, parts, names))
}

/// The calls that are the host's side's own.
#[allow(
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::too_many_arguments,
    unsafe_op_in_unsafe_fn
)]
pub(super) mod own {
    use super::*;

    /// Ends with the function's own error when the runtime has none of the name.
    macro_rules! get {
        ($state:ident.$name:ident) => {
            match $state.runtime().$name {
                Some(function) => function,
                None => return $state.unsupported(stringify!($name)),
            }
        };
    }

    pub unsafe fn begin(state: &mut State, device: i32) -> i32 {
        let mut device = device;
        if device < 0 {
            let result = get!(state.cudaGetDevice)((&raw mut device).cast());
            if result != 0 {
                return result;
            }
        }
        // It makes the device's context this thread's.
        let result = get!(state.cudaSetDevice)(device);
        if result == 0 {
            if let Some(context) = state.current() {
                state.made(Kind::CUcontext, context, &[]);
            }
        }
        result
    }

    pub unsafe fn runtime_text(
        state: &mut State,
        which: u32,
        error: i32,
        text: &mut Pointed,
        _room: usize,
        size: &mut Pointed,
    ) -> i32 {
        let found = match which {
            0 => get!(state.cudaGetErrorString)(error),
            _ => get!(state.cudaGetErrorName)(error),
        };
        if found.is_null() {
            return INVALID;
        }
        copy_text(found as u64, text, size);
        0
    }

    pub unsafe fn register(state: &mut State, parts: &mut Pointed, _size: usize) -> i32 {
        /// What a compiler puts around code: this, the version 1, and where the code is.
        const WRAPPER: u64 = 0x4662_43b1 | 1 << 32;
        let begin = get!(state.__cudaRegisterFatBinary);
        let end = get!(state.__cudaRegisterFatBinaryEnd);
        let kernel = get!(state.__cudaRegisterFunction);
        let variable = get!(state.__cudaRegisterVar);
        let Some((ranges, parts, names)) = parts.bytes().and_then(read) else {
            return INVALID;
        };
        // The code of all parts, by where the guest has it.
        let (mut files, mut kept) = (Vec::new(), Vec::new());
        let mut places: Vec<(u64, u64, u64)> = Vec::new();
        for [at, len, is_file] in ranges {
            let here = if is_file != 0 {
                let Some(file) = state.process.program.lent_view(at, len) else {
                    return OPERATING_SYSTEM;
                };
                let here = file.at();
                files.push(file);
                here
            } else {
                // The guest's own pages go back at once.
                let Some(memory) = state.process.program.lent(at, len) else {
                    return OUT_OF_MEMORY;
                };
                let bytes = std::slice::from_raw_parts(memory.at() as *const u8, len as usize);
                kept.push(words(bytes));
                kept.last().map_or(0, |copy| copy.as_ptr() as u64)
            };
            places.push((at, len, here));
        }
        let place = |(at, len): (u64, u64)| {
            let inside = |&&(from, size, _): &&(u64, u64, u64)| {
                from <= at && at - from <= size && len <= size - (at - from)
            };
            let &(from, _, here) = places.iter().find(inside)?;
            Some(here + (at - from))
        };
        // The runtime keeps the addresses of the names too.
        kept.push(words(names));
        let first = kept.last().map_or(0, |names| names.as_ptr() as u64);
        let name = |at: u64| (at < names.len() as u64).then_some(first + at);
        let mut known = locked(&state.process.runtime.parts);
        for part in &parts {
            let Some(code) = place(part.code) else {
                return INVALID;
            };
            kept.push(vec![WRAPPER, code, 0]);
            let wrapper = kept.last().map_or(0, |wrapper| wrapper.as_ptr() as u64);
            let handle = begin(wrapper) as u64;
            if handle == 0 {
                return INVALID;
            }
            for &[key, named, limit] in &part.kernels {
                let Some(named) = name(named) else {
                    return INVALID;
                };
                kernel(handle, key, named, named, limit as i32, 0, 0, 0, 0, 0);
                known.kernels.insert(key, part.id);
            }
            for &[key, named, size, flags] in &part.variables {
                let Some(named) = name(named) else {
                    return INVALID;
                };
                let flag = |bit: u64| i32::from(flags >> bit & 1 != 0);
                variable(
                    handle,
                    key,
                    named,
                    named,
                    flag(0),
                    size as usize,
                    flag(1),
                    flag(2),
                );
            }
            end(handle);
            known.handles.insert(part.id, handle);
        }
        known._files.append(&mut files);
        known._kept.append(&mut kept);
        0
    }

    pub unsafe fn unregister(state: &mut State, part: u64) -> i32 {
        let end = get!(state.__cudaUnregisterFatBinary);
        let (handle, functions) = {
            let mut known = locked(&state.process.runtime.parts);
            known.kernels.retain(|_, of| *of != part);
            let functions = known.functions.remove(&part).unwrap_or_default();
            (known.handles.remove(&part), functions)
        };
        for function in functions {
            state.dropped(function.0, function.1);
        }
        if let Some(handle) = handle {
            end(handle);
        }
        0
    }

    pub unsafe fn function(state: &mut State, found: &mut Pointed, func: u64) -> i32 {
        let ask = get!(state.cudaGetFuncBySymbol);
        let mut function = 0u64;
        let result = ask((&raw mut function) as u64, func);
        if result != 0 {
            return result;
        }
        let mut known = locked(&state.process.runtime.parts);
        if let Some(&part) = known.kernels.get(&func) {
            let functions = known.functions.entry(part).or_default();
            functions.push((Kind::CUfunction, function));
        }
        drop(known);
        set(found, function);
        0
    }

    pub unsafe fn kernel_of(state: &mut State, found: &mut Pointed, func: u64) -> i32 {
        let mut kernel = 0u64;
        let result = get!(state.cudaGetKernel)((&raw mut kernel) as u64, func);
        if result == 0 {
            // It stays as long as the program has the part that it is of.
            state.made(Kind::CUkernel, kernel, &[]);
            let mut known = locked(&state.process.runtime.parts);
            if let Some(&part) = known.kernels.get(&func) {
                let functions = known.functions.entry(part).or_default();
                functions.push((Kind::CUkernel, kernel));
            }
            drop(known);
            set(found, kernel);
        }
        result
    }

    pub unsafe fn variable(
        state: &mut State,
        at: &mut Pointed,
        size: &mut Pointed,
        variable: u64,
    ) -> i32 {
        let (mut found, mut len) = (0u64, 0usize);
        let result = get!(state.cudaGetSymbolAddress)((&raw mut found) as u64, variable);
        if result != 0 {
            return result;
        }
        let result = get!(state.cudaGetSymbolSize)((&raw mut len) as u64, variable);
        set(at, found);
        set(size, len as u64);
        result
    }
}

/// A structure of the runtime's is looked into by nobody here.
pub(super) mod checks {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_what_a_program_registers_is_read_only_when_all_of_it_holds_together() {
        let kernels = [[0x5000u64, 0, u64::MAX], [0x5010, 4, 0]];
        let mut told = vec![1u64, 0x1000, 0x2000, 1, 1, 16, 0x1010, 0x100, 2, 1];
        told.extend(kernels.iter().flatten());
        told.extend([0x6000, 0, 8, 5]);
        let mut bytes: Vec<u8> = told.iter().flat_map(|word| word.to_le_bytes()).collect();
        assert!(read(&bytes[..bytes.len() - 8]).is_none());
        bytes.extend_from_slice(b"add\0hold\0");
        let (ranges, parts, names) = read(&bytes).unwrap();
        assert_eq!(ranges, [[0x1000, 0x2000, 1]]);
        assert_eq!((parts[0].id, parts[0].code), (16, (0x1010, 0x100)));
        assert_eq!(parts[0].kernels, kernels);
        assert_eq!(parts[0].variables, [[0x6000, 0, 8, 5]]);
        assert_eq!(names, b"add\0hold\0");
        bytes.pop();
        assert!(read(&bytes).is_none(), "a name without an end");
        let many = [0u64, 1 << 60].map(u64::to_le_bytes).concat();
        assert!(read(&many).is_none());
    }
}
