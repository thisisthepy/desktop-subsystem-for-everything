//! cuDNN's graphs. Their descriptors are the host's, except the one that says where the tensors of one
//! execution are (a variant pack). That one is kept here, and goes over with the execution: a program
//! makes it anew for each.

use crate::{error, give, wire, LINES};
use dsl_cuda_calls::described::{size_of_kind, OF_POINTER};
use dsl_cuda_joined::{whose, Whose};

/// `CUDNN_BACKEND_VARIANT_PACK_DESCRIPTOR`.
const PACK: u32 = 16;

/// `CUDNN_TYPE_INT64`.
const NUMBERS: u32 = 3;

/// A pack's attributes, `CUDNN_ATTR_VARIANT_PACK_...`.
const IDS: u32 = 1000;
const POINTERS: u32 = 1001;
const WORKSPACE: u32 = 1003;

#[derive(Default)]
struct Pack {
    ids: Vec<u64>,
    pointers: Vec<u64>,
    workspace: u64,
    whole: bool,
}

/// What tells a pack from a descriptor of the host's, whose addresses are even.
const MARK: u64 = 1;

unsafe fn pack<'a>(descriptor: u64) -> Option<&'a mut Pack> {
    // SAFETY: the caller's word that it is a descriptor, and only packs have the mark.
    (descriptor & MARK != 0).then(|| unsafe { &mut *((descriptor & !MARK) as *mut Pack) })
}

impl Pack {
    fn set(&mut self, attribute: u32, kind: u32, values: Vec<u64>) -> i32 {
        let wanted = if attribute == IDS {
            NUMBERS
        } else {
            OF_POINTER
        };
        if self.whole {
            return error::BAD_PARAM;
        }
        if kind != wanted {
            return error::ATTRIBUTE_TYPE;
        }
        match (attribute, values.as_slice()) {
            (IDS, _) => self.ids = values,
            (POINTERS, _) => self.pointers = values,
            (WORKSPACE, &[workspace]) => self.workspace = workspace,
            (WORKSPACE, _) => return error::BAD_PARAM,
            _ => return LINES.unsupported("this attribute of a variant pack in cuDNN"),
        }
        0
    }

    fn get(&self, attribute: u32) -> Option<Vec<u64>> {
        Some(match attribute {
            IDS => self.ids.clone(),
            POINTERS => self.pointers.clone(),
            WORKSPACE => vec![self.workspace],
            _ => return None,
        })
    }
}

/// The number at `at`, of whatever kind.
unsafe fn number(at: u64) -> u64 {
    let mut writer = dsl_cuda_calls::wire::Writer::default();
    // SAFETY: a number of the program's.
    unsafe { writer.number(at as *const u8) };
    let bytes = writer.bytes.last_chunk::<8>().copied();
    u64::from_le_bytes(bytes.unwrap_or_default())
}

#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
pub mod exports {
    use super::*;

    pub unsafe fn cudnnBackendCreateDescriptor(kind: u32, to: *mut u8) -> i32 {
        if kind != PACK {
            return wire::cudnnBackendCreateDescriptor(kind, to);
        }
        if to.is_null() {
            return error::NULL_POINTER;
        }
        let made = Box::into_raw(Box::<Pack>::default()) as u64;
        give(to as u64, made | MARK);
        0
    }

    pub unsafe fn cudnnBackendDestroyDescriptor(descriptor: u64) -> i32 {
        match pack(descriptor) {
            Some(pack) => drop(Box::from_raw(pack)),
            None => return wire::cudnnBackendDestroyDescriptor(descriptor),
        }
        0
    }

    pub unsafe fn cudnnBackendFinalize(descriptor: u64) -> i32 {
        let Some(pack) = pack(descriptor) else {
            return wire::cudnnBackendFinalize(descriptor);
        };
        if pack.ids.len() != pack.pointers.len() {
            return error::BAD_PARAM;
        }
        pack.whole = true;
        0
    }

    pub unsafe fn cudnnBackendSetAttribute(
        descriptor: u64,
        attribute: u32,
        kind: u32,
        count: i64,
        values: u64,
    ) -> i32 {
        let Some(size) = size_of_kind(kind) else {
            return error::ATTRIBUTE_TYPE;
        };
        let Some(all) = usize::try_from(count)
            .ok()
            .and_then(|n| n.checked_mul(size))
        else {
            return error::BAD_PARAM;
        };
        if values == 0 && count > 0 {
            return error::NULL_POINTER;
        }
        let from = values as *const u8;
        let Some(pack) = pack(descriptor) else {
            return wire::set_attribute(descriptor, attribute, kind, count, from, all);
        };
        let word = |at: usize| (values as *const u64).add(at).read_unaligned();
        // The size of another kind may be another, and that kind is refused.
        let count = if size == 8 { count as usize } else { 0 };
        pack.set(attribute, kind, (0..count).map(word).collect())
    }

    pub unsafe fn cudnnBackendGetAttribute(
        descriptor: u64,
        attribute: u32,
        kind: u32,
        requested: i64,
        count: u64,
        values: u64,
    ) -> i32 {
        let Some(size) = size_of_kind(kind) else {
            return error::ATTRIBUTE_TYPE;
        };
        let room = usize::try_from(requested).ok();
        let Some(all) = room.and_then(|room| room.checked_mul(size)) else {
            return error::BAD_PARAM;
        };
        let Some(pack) = pack(descriptor) else {
            let (count, values) = (count as *mut u8, values as *mut u8);
            return wire::get_attribute(descriptor, attribute, kind, requested, count, values, all);
        };
        let Some(own) = pack.get(attribute).filter(|_| size == 8) else {
            return error::ATTRIBUTE_TYPE;
        };
        give(count, own.len() as i64);
        if requested > 0 && values == 0 {
            return error::NULL_POINTER;
        }
        if requested > 0 && all < own.len() * size {
            return error::SIZE_INSUFFICIENT;
        }
        for (at, word) in own.into_iter().enumerate().take(all / size) {
            give(values + at as u64 * 8, word);
        }
        0
    }

    pub unsafe fn cudnnBackendExecute(handle: u64, plan: u64, variants: u64) -> i32 {
        let Some(pack) = pack(variants) else {
            return error::BAD_PARAM;
        };
        if !pack.whole {
            return error::NOT_FINALIZED;
        }
        let mut is_own = vec![0u8; pack.pointers.len()];
        let mut words = pack.pointers.clone();
        for (word, is_own) in words.iter_mut().zip(&mut is_own) {
            // A number that a graph has by its value lies in the program's memory.
            match whose(*word) {
                Whose::Program => (*word, *is_own) = (number(*word), 1),
                Whose::Lent(there) => *word = there,
                Whose::Device => {}
            }
        }
        wire::execute(
            handle,
            plan,
            pack.ids.as_ptr().cast(),
            words.as_ptr().cast(),
            is_own.as_ptr(),
            words.len(),
            pack.workspace,
        )
    }
}
