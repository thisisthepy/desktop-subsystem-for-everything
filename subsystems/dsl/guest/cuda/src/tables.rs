//! How a program finds functions: by name and version, and in the driver's unnamed tables.
//!
//! The tables of `cuGetExportTable` have no documentation. What is here is what others have
//! published after watching what NVIDIA's runtime libraries ask for: some places of a table are
//! known, and the others say so when they are called, by table and place, instead of doing
//! something that was guessed.

use crate::{calls, context, done, error, give, image, wire, LINES};
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::sync::{Mutex, OnceLock};

/// Exported functions by name, with the number the host knows each by.
fn exports_by_name() -> &'static BTreeMap<&'static str, (crate::Export, u32)> {
    static NAMES: OnceLock<BTreeMap<&'static str, (crate::Export, u32)>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let named = |&(name, export, number)| (name, (export, number));
        calls::EXPORTS.iter().map(named).collect()
    })
}

/// Whether the host's own driver has the function of a number. A host that cannot say so has
/// none, and then the function says that itself.
fn offered(number: u32) -> bool {
    static OFFERED: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    if number == 0 {
        return true;
    }
    let mut offered = OFFERED.lock().unwrap_or_else(|held| held.into_inner());
    if offered.is_empty() {
        let mut bits = vec![0u8; 256];
        // SAFETY: room for as many bytes.
        if unsafe { wire::offered(bits.as_mut_ptr(), bits.len()) } != 0 {
            return true;
        }
        *offered = bits;
    }
    let byte = offered.get(number as usize / 8).copied().unwrap_or(0);
    byte >> (number % 8) & 1 != 0
}

/// `CUdriverProcAddressQueryResult`.
const FOUND: u32 = 0;
const NO_SYMBOL: u32 = 1;
const OLD_VERSION: u32 = 2;

fn find(name: &str, version: i32, per_thread: bool) -> Result<crate::Export, u32> {
    match dsl_cuda_calls::address(name, version, per_thread) {
        Ok(export) => match exports_by_name().get(export) {
            Some(&(export, number)) if offered(number) => Ok(export),
            _ => Err(NO_SYMBOL),
        },
        Err(true) => Err(OLD_VERSION),
        // NVIDIA's runtime asks for a function without a name too, which there is nothing to say of.
        Err(false) if name.is_empty() => Err(NO_SYMBOL),
        Err(false) => {
            LINES.say_once(
                name,
                &format!("{name} is not known to this subsystem's CUDA"),
            );
            Err(NO_SYMBOL)
        }
    }
}

/// A place of a table nothing is known of. Whoever calls it is told that it is not supported.
///
/// `TABLE` is the first four bytes of the table's name, as the name is written.
extern "C" fn unknown<const TABLE: u32, const PLACE: usize>() -> i32 {
    LINES.unsupported(&format!(
        "place {PLACE} of the table {TABLE:08X} of cuGetExportTable"
    ))
}

/// A table: words, most of them functions.
#[repr(transparent)]
struct Table<const N: usize>([*const (); N]);

// SAFETY: numbers and addresses of functions, which nobody changes.
unsafe impl<const N: usize> Sync for Table<N> {}

/// A table with what is known of it in its places, `unknown` in the others, and in place 0 its
/// size in bytes, unless it begins with a function.
macro_rules! table {
    ($name:ident: $table:literal, [$($place:literal)*], { $($at:literal => $function:expr),* $(,)? }) => {
        static $name: Table<{ [$($place),*].len() }> = {
            #[allow(unused_mut)]
            let mut words = [$(unknown::<$table, $place> as *const ()),*];
            words[0] = std::ptr::without_provenance(8 * [$($place),*].len());
            $(words[$at] = $function as *const ();)*
            Table(words)
        };
    };
}

/// The runtime's own way to modules and to a device's context.
mod runtime {
    use super::*;

    pub unsafe extern "C" fn module(module: *mut u8, image: *const u8) -> i32 {
        // SAFETY: the caller's contract, which is that of `cuModuleLoadData`.
        unsafe { image::load_module(module, image) }
    }

    pub unsafe extern "C" fn module_with(
        module: *mut u8,
        image: *const u8,
        third: usize,
        fourth: usize,
        fifth: u32,
    ) -> i32 {
        if (third, fourth, fifth) != (0, 0, 0) {
            return LINES.unsupported("a module with the runtime's own options");
        }
        // SAFETY: as above.
        unsafe { image::load_module(module, image) }
    }

    pub unsafe extern "C" fn module_from(
        image: *const u8,
        module: *mut u8,
        third: usize,
        fourth: usize,
        fifth: u32,
    ) -> i32 {
        // SAFETY: as above.
        unsafe { module_with(module, image, third, fourth, fifth) }
    }

    /// The device's context, which stays as it is: one that nobody retained is not made active.
    pub unsafe extern "C" fn primary(pctx: *mut u8, device: i32) -> i32 {
        if pctx.is_null() {
            return error::INVALID_VALUE;
        }
        if let Some(context) = context::primary(device) {
            // SAFETY: the caller's pointer.
            unsafe { give(pctx, context) };
            return 0;
        }
        let mut context = 0u64;
        // SAFETY: a word to write, and the caller's pointer.
        unsafe {
            done!(context::exports::cuDevicePrimaryCtxRetain(
                (&raw mut context).cast(),
                device
            ));
            done!(context::exports::cuDevicePrimaryCtxRelease_v2(device));
            give(pctx, context);
        }
        0
    }

    pub unsafe extern "C" fn retain(device: i32, flags: u32) -> i32 {
        let mut context = 0u64;
        // SAFETY: a word to write.
        unsafe {
            done!(context::exports::cuDevicePrimaryCtxRetain(
                (&raw mut context).cast(),
                device
            ));
            wire::cuDevicePrimaryCtxSetFlags_v2(device, flags)
        }
    }

    pub extern "C" fn nothing() -> i32 {
        0
    }
}

table!(RUNTIME: 0x6BD5_FB6C, [0 1 2 3 4 5 6 7 8 9 10 11 12], {
    1 => runtime::module,
    2 => runtime::primary,
    4 => runtime::retain,
    6 => runtime::module_with,
    7 => runtime::nothing,
    8 => runtime::module_from,
    // The compiler is the host driver's, and always there.
    12 => runtime::nothing,
});

/// Room the runtime keeps something of its own in for tools that watch it. No tool does here.
mod tools {
    use super::*;

    struct Room<const N: usize>(std::cell::UnsafeCell<[u64; N]>);

    // SAFETY: only the runtime reads and writes it, by its own rules; this library hands out the
    // address.
    unsafe impl<const N: usize> Sync for Room<N> {}

    static MANY: Room<1024> = Room(std::cell::UnsafeCell::new([0; 1024]));
    static FEW: Room<14> = Room(std::cell::UnsafeCell::new([0; 14]));

    pub unsafe extern "C" fn many(at: *mut u8, size: *mut u8) {
        // SAFETY: the caller's pointers.
        unsafe {
            give(at, MANY.0.get());
            give(size, 1024usize);
        }
    }

    pub unsafe extern "C" fn few(at: *mut u8, size: *mut u8) {
        // SAFETY: as above.
        unsafe {
            give(at, FEW.0.get());
            give(size, 14usize);
        }
    }
}

table!(TOOLS: 0xA094_798C, [0 1 2 3 4 5 6], { 2 => tools::many, 6 => tools::few });
table!(TOOLS_OF_THREADS: 0x42D8_5A81, [0 1 2 3], {});

table!(STORAGE: 0xC693_336E, [0 1 2 3], {
    0 => context::storage::put,
    1 => context::storage::delete,
    2 => context::storage::get,
});

unsafe extern "C" fn create_context(pctx: *mut u8, flags: u32, device: i32) -> i32 {
    // SAFETY: the caller's pointer.
    unsafe { wire::context_create(pctx, flags, device) }
}

table!(CONTEXTS: 0x0CA5_0B8C, [0 1], { 1 => create_context });

/// Two numbers kept under an address, which the runtime makes and gives back.
mod records {
    use super::*;

    pub unsafe extern "C" fn make(at: *mut u8, first: usize, second: usize) -> i32 {
        if at.is_null() {
            return error::INVALID_VALUE;
        }
        let record = Box::into_raw(Box::new([first, second]));
        // SAFETY: the caller's pointer.
        unsafe { give(at, record) };
        0
    }

    pub unsafe extern "C" fn free(record: *mut [usize; 2], second: *mut u8) -> i32 {
        if record.is_null() {
            return error::INVALID_VALUE;
        }
        // SAFETY: what `make` gave, and the caller is done with it.
        unsafe {
            let record = Box::from_raw(record);
            give(second, record[1]);
        }
        0
    }
}

table!(RECORDS: 0x195B_CBF4, [0 1 2], { 1 => records::make, 2 => records::free });

table!(DEVICES: 0xB105_41E1, [
    0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25
], {});

/// The driver's proof to NVIDIA's runtime that it is NVIDIA's. It is asked of the host's driver,
/// which is. Nothing here makes one up.
///
/// The runtime does not say what it makes of the proof, and one that refuses it ends with an error
/// whose words name no reason. So the person is told what it may be before it happens.
unsafe extern "C" fn integrity(version: u32, seconds: u64, result: *mut u8) -> i32 {
    static HEARD: std::sync::Once = std::sync::Once::new();
    HEARD.call_once(|| match crate::packages::unknown() {
        Some(line) => LINES.say_once("integrity", &line),
        None => LINES.say_once("integrity", crate::service::heard().unwrap_or(REFUSES)),
    });
    // SAFETY: the caller's pointer, with room for 16 bytes.
    unsafe { wire::integrity(version, seconds, result) }
}

const REFUSES: &str = "this program's CUDA runtime checks whether libcuda.so.1 is NVIDIA's own. \
    Here it is this subsystem's, which asks NVIDIA's driver on the host. If the program now fails \
    with \"integrity checks failed\" (error 103) or finds no GPU, the runtime refused it, and the \
    program cannot use the GPU here. Neither the GPU nor its driver is at fault";

table!(INTEGRITY: 0xD408_2055, [0 1 2], { 1 => integrity });

/// Questions about a context whose answer was only ever seen to be 0.
unsafe extern "C" fn about_context(_context: u64, first: *mut u8, _second: *mut u8) -> i32 {
    // SAFETY: the caller's pointer.
    unsafe { give(first, 0u32) };
    0
}

table!(ABOUT_CONTEXTS: 0x263E_8860, [0 1 2 3], {
    2 => about_context,
    3 => runtime::nothing,
});

/// The tables by the names they are asked for with.
fn table(name: &[u8; 16]) -> Option<*const *const ()> {
    Some(match u128::from_be_bytes(*name) {
        0x6BD5FB6C_5BF4_E74A_8987_D93912FD9DF9 => RUNTIME.0.as_ptr(),
        0x42D85A81_23F6_CB47_8298_F6E78A3AECDC => TOOLS_OF_THREADS.0.as_ptr(),
        0xA094798C_2E74_2E74_93F2_0800200C0A66 => TOOLS.0.as_ptr(),
        0xC693336E_1121_DF11_A8C3_68F355D89593 => STORAGE.0.as_ptr(),
        0x0CA50B8C_1004_929A_89A7_D0DF10E77286 => CONTEXTS.0.as_ptr(),
        0x195BCBF4_D67D_024A_ACC5_1D29CEA631AE => RECORDS.0.as_ptr(),
        0xB10541E1_F7C7_C74A_9F64_F223BE99F1E2 => DEVICES.0.as_ptr(),
        0xD4082055_BDE6_704B_8D34_BA123C66E1F2 => INTEGRITY.0.as_ptr(),
        0x263E8860_7CD2_6143_92F6_BBD5006DFA7E => ABOUT_CONTEXTS.0.as_ptr(),
        _ => return None,
    })
}

/// The exported functions.
#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
pub mod exports {
    use super::*;

    pub unsafe fn cuGetProcAddress_v2(
        symbol: u64,
        pfn: u64,
        cudaVersion: i32,
        flags: u64,
        symbolStatus: u64,
    ) -> i32 {
        /// `CU_GET_PROC_ADDRESS_PER_THREAD_DEFAULT_STREAM`; 1 is the older default stream.
        const PER_THREAD: u64 = 2;
        if symbol == 0 || pfn == 0 || flags > PER_THREAD {
            return error::INVALID_VALUE;
        }
        let name = CStr::from_ptr(symbol as *const _).to_string_lossy();
        let (found, status) = match find(&name, cudaVersion, flags == PER_THREAD) {
            Ok(export) => (export.0, FOUND),
            Err(status) => (std::ptr::null(), status),
        };
        give(pfn as *mut u8, found);
        give(symbolStatus as *mut u8, status);
        if status == FOUND {
            0
        } else {
            error::NOT_FOUND
        }
    }

    pub unsafe fn cuGetProcAddress(symbol: u64, pfn: u64, cudaVersion: i32, flags: u64) -> i32 {
        cuGetProcAddress_v2(symbol, pfn, cudaVersion, flags, 0)
    }

    pub unsafe fn cuGetExportTable(ppExportTable: u64, pExportTableId: u64) -> i32 {
        if ppExportTable == 0 || pExportTableId == 0 {
            return error::INVALID_VALUE;
        }
        let name = (pExportTableId as *const [u8; 16]).read_unaligned();
        match table(&name) {
            Some(table) => {
                give(ppExportTable as *mut u8, table);
                0
            }
            None => {
                give(ppExportTable as *mut u8, 0u64);
                let name = format!("{:032X}", u128::from_be_bytes(name));
                LINES.unsupported(&format!("the table {name} of cuGetExportTable"))
            }
        }
    }

    pub unsafe fn cuLogsDumpToFile(iterator: u64, pathToFile: u64, flags: u32) -> i32 {
        /// The most messages the driver keeps, by its documentation, are 100.
        const ROOM: usize = 64 << 10;
        if pathToFile == 0 {
            return error::INVALID_VALUE;
        }
        let (mut text, mut size) = (vec![0u8; ROOM], ROOM);
        done!(wire::cuLogsDumpToMemory(
            iterator as *mut u8,
            text.as_mut_ptr(),
            (&raw mut size).cast(),
            flags,
        ));
        text.truncate(size);
        while text.last() == Some(&0) {
            text.pop();
        }
        match std::fs::write(image::path_of(pathToFile), text) {
            Ok(()) => 0,
            Err(_) => error::OPERATING_SYSTEM,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_a_table_says_its_size_and_has_a_function_in_every_other_place() {
        let runtime = 0x6BD5FB6C_5BF4_E74A_8987_D93912FD9DF9u128.to_be_bytes();
        let table = table(&runtime).unwrap();
        // SAFETY: a table of 13 places.
        let places = unsafe { std::slice::from_raw_parts(table, 13) };
        assert_eq!(places[0] as usize, 13 * 8);
        assert!(places.iter().all(|place| !place.is_null()));
        assert!(super::table(&[0; 16]).is_none());
    }
}
