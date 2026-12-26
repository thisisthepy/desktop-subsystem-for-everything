//! A program's CUDA from the library it loads to a driver that is this test's own, and back.

mod fake;

use cuda::calls::*;
use fake::{driver, fake, locked, Here, Mapped};
use std::ffi::{c_char, CStr};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// One test at a time: they have one device and one library.
fn begin() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let turn = locked(&ONE);
    cuda::reach(Arc::new(Here {
        serves: fake::with_cuda,
    }));
    driver::open(true);
    let mut context = 0u64;
    // SAFETY: a word to write.
    unsafe {
        assert_eq!(cuInit(0), 0);
        assert_eq!(cuDevicePrimaryCtxRetain((&raw mut context).cast(), 0), 0);
        assert_eq!(cuCtxSetCurrent(context), 0);
    }
    assert_eq!(context, driver::CONTEXT);
    turn
}

fn word(give: impl FnOnce(*mut u8) -> i32) -> u64 {
    let mut word = 0u64;
    assert_eq!(give((&raw mut word).cast()), 0);
    word
}

unsafe fn kernel(name: &CStr) -> u64 {
    let module = word(|to| cuModuleLoadData(to as u64, c"// kernels".as_ptr() as u64));
    word(|to| cuModuleGetFunction(to, module, name.as_ptr().cast()))
}

unsafe fn launch(function: u64, parameters: &[u64]) -> i32 {
    let parameters = match parameters.is_empty() {
        true => 0,
        false => parameters.as_ptr() as u64,
    };
    cuLaunchKernel(function, 1, 1, 1, 1, 1, 1, 0, 0, parameters, 0)
}

unsafe fn add(at: u64, count: u32, more: u32) -> i32 {
    let add = kernel(c"add");
    let each = [
        (&raw const at) as u64,
        (&raw const count) as u64,
        (&raw const more) as u64,
    ];
    launch(add, &each)
}

#[test]
fn lfr8_a_program_computes_on_the_device() {
    let _turn = begin();
    // SAFETY: memory of this test.
    unsafe {
        assert_eq!(word(|to| cuDeviceGetCount(to)), 1);
        // More than goes through a thread's block at once.
        let mut numbers: Vec<u32> = (0..500_000).collect();
        let size = numbers.len() * 4;
        let memory = word(|to| cuMemAlloc_v2(to, size));
        assert_eq!(cuMemcpyHtoD_v2(memory, numbers.as_ptr() as u64, size), 0);
        assert_eq!(add(memory, numbers.len() as u32, 7), 0);
        numbers.fill(0);
        let to = numbers.as_mut_ptr() as u64;
        assert_eq!(cuMemcpyDtoH_v2(to, memory, size), 0);
        assert!((7..).zip(&numbers).all(|(want, &got)| want == got));
        assert_eq!(cuMemFree_v2(memory), 0);
    }
}

#[test]
fn lfr8_the_device_uses_a_programs_memory_where_it_is() {
    let _turn = begin();
    // SAFETY: memory of this test.
    unsafe {
        let host = word(|to| cuMemAllocHost_v2(to as u64, 4000));
        assert!(driver::registered(host));
        std::slice::from_raw_parts_mut(host as *mut u32, 1000).fill(5);
        let device = word(|to| cuMemHostGetDevicePointer_v2(to as u64, host, 0));
        assert_eq!(device, host);
        assert_eq!(add(device, 1000, 1), 0);
        assert_eq!(cuCtxSynchronize(), 0);
        let numbers = std::slice::from_raw_parts(host as *const u32, 1000);
        assert!(numbers.iter().all(|&number| number == 6));
        assert_eq!(cuMemFreeHost(host), 0);
        assert!(!driver::registered(host));

        let mut own = vec![1u32; 5000];
        let at = own.as_mut_ptr() as u64;
        assert_eq!(cuMemHostRegister_v2(at, own.len() * 4, 0), 0);
        assert_eq!(cuMemHostRegister_v2(at, 4, 0), 712);
        assert_eq!(add(at, 5000, 1), 0);
        assert_eq!(cuCtxSynchronize(), 0);
        assert!(own.iter().all(|&number| number == 2));
        assert_eq!(cuMemHostUnregister(at), 0);
        assert_eq!(cuMemHostUnregister(at), 713);
        assert!(!driver::registered(at / 4096 * 4096));
    }
}

#[test]
fn lfr8_a_launch_does_not_wait_for_the_kernel() {
    let _turn = begin();
    // SAFETY: handles and memory of this test.
    unsafe {
        let event = word(|to| cuEventCreate(to, 0));
        let hold = kernel(c"hold");
        driver::open(false);
        assert_eq!(launch(hold, &[]), 0);
        assert_eq!(cuEventRecord(event, 0), 0);
        // The kernel still runs, and the call after the launch says so.
        assert_eq!(cuEventQuery(event), 600);
        driver::open(true);
        assert_eq!(cuCtxSynchronize(), 0);
        assert_eq!(cuEventQuery(event), 0);
    }
}

#[test]
fn lfr8_an_error_of_a_launch_comes_with_a_later_call() {
    let _turn = begin();
    // SAFETY: handles and memory of this test.
    unsafe {
        // No device has memory there, so the driver refuses the launch.
        let launched = add(8, 1, 1);
        let later = cuCtxSynchronize();
        assert!([(0, 719), (719, 0)].contains(&(launched, later)));
        assert_eq!(cuCtxSynchronize(), 0);
    }
}

#[test]
fn lfr8_a_handle_the_driver_never_gave_is_refused() {
    let _turn = begin();
    // SAFETY: the library takes any number.
    unsafe {
        assert_eq!(cuStreamSynchronize(0x1234_5678), 400);
        assert_eq!(cuModuleUnload(driver::CONTEXT), 400);
        let stream = word(|to| cuStreamCreate(to, 0));
        assert_eq!(cuStreamSynchronize(stream), 0);
        assert_eq!(cuStreamDestroy_v2(stream), 0);
        assert_eq!(cuStreamSynchronize(stream), 400);
        let mut text: *const c_char = std::ptr::null();
        assert_eq!(cuGetErrorString(400, (&raw mut text) as u64), 0);
        assert_eq!(CStr::from_ptr(text), c"invalid resource handle");
    }
}

#[test]
fn lfr8_what_one_thread_did_is_before_what_another_does_after_it() {
    let _turn = begin();
    // SAFETY: memory of this test.
    unsafe {
        let host = word(|to| cuMemAllocHost_v2(to as u64, 4));
        let hold = kernel(c"hold");
        for round in 1..50u32 {
            driver::open(false);
            assert_eq!(launch(hold, &[]), 0);
            assert_eq!(add(host, 1, 1), 0);
            let other = std::thread::spawn(move || {
                assert_eq!(cuCtxSetCurrent(driver::CONTEXT), 0);
                assert_eq!(cuCtxSynchronize(), 0);
                (host as *const u32).read_volatile()
            });
            driver::open(true);
            assert_eq!(other.join().unwrap(), round);
        }
        assert_eq!(cuMemFreeHost(host), 0);
    }
}

#[test]
fn lfr8_the_driver_calls_a_function_of_the_program() {
    static CALLED: AtomicU64 = AtomicU64::new(0);
    unsafe extern "C" fn called(data: u64) {
        CALLED.fetch_add(data, Ordering::SeqCst);
    }
    let _turn = begin();
    // SAFETY: a function that takes one word.
    unsafe {
        assert_eq!(cuLaunchHostFunc(0, called as *const () as u64, 5), 0);
        assert_eq!(cuLaunchHostFunc(0, called as *const () as u64, 6), 0);
        assert_eq!(cuCtxSynchronize(), 0);
    }
    assert_eq!(CALLED.load(Ordering::SeqCst), 11);
}

#[test]
fn lfr8_what_a_kernel_prints_is_there_when_the_program_waited_for_it() {
    let _turn = begin();
    // SAFETY: handles of this test.
    unsafe {
        assert_eq!(launch(kernel(c"print"), &[]), 0);
        assert_eq!(cuCtxSynchronize(), 0);
    }
    assert_eq!(*locked(&fake().printed), b"from a kernel\n");
}

#[test]
fn lfr8_an_unknown_call_returns_cudas_error_and_is_said_once_by_name() {
    let _turn = begin();
    // SAFETY: a call without a graph, and words to write.
    unsafe {
        // The host's driver has no such function here.
        for _ in 0..3 {
            assert_eq!(cuGraphCreate([0u64].as_mut_ptr().cast(), 0), 801);
        }
        let find = |name: &CStr| {
            let mut found = (0u64, 9u32);
            let result = cuGetProcAddress_v2(
                name.as_ptr() as u64,
                (&raw mut found.0) as u64,
                12080,
                0,
                (&raw mut found.1) as u64,
            );
            (result, found.0 != 0, found.1)
        };
        assert_eq!(find(c"cuMemAlloc"), (0, true, 0));
        assert!(!find(c"cuGraphCreate").1);
        assert_eq!(find(c"cuNoSuchCall"), (500, false, 1));
        assert_eq!(find(c"cuNoSuchCall"), (500, false, 1));
    }
    let said = locked(&fake().said);
    for name in ["cuGraphCreate", "cuNoSuchCall"] {
        let lines = said.iter().filter(|line| line.contains(name)).count();
        assert_eq!(lines, 1, "{said:?}");
    }
}

const MIB: usize = 1 << 20;

/// Copies `len` bytes from byte `from` of what the program has of a file, whose memory holds something else than
/// the file does where the program wrote and nothing of it anywhere else, and gives what the device has then.
fn sent(file: Mapped, memory: &[u8], from: usize, len: usize) -> (Vec<u8>, Mapped) {
    *locked(&fake().file) = Some(file);
    // SAFETY: handles and memory of this test.
    unsafe {
        let device = word(|to| cuMemAlloc_v2(to, len));
        let at = memory.as_ptr() as u64 + from as u64;
        assert_eq!(cuMemcpyHtoDAsync_v2(device, at, len, 0), 0);
        assert_eq!(cuCtxSynchronize(), 0);
        let mut has = vec![0u8; len];
        assert_eq!(cuMemcpyDtoH_v2(has.as_mut_ptr() as u64, device, len), 0);
        assert_eq!(cuMemFree_v2(device), 0);
        (has, locked(&fake().file).take().unwrap())
    }
}

#[test]
fn lfr8_a_file_in_a_programs_memory_goes_to_the_device_from_the_disk() {
    let _turn = begin();
    let bytes: Vec<u8> = (0..90 * MIB + 77).map(|at| (at / 9 % 251) as u8).collect();
    let bytes = Arc::new(bytes);
    // The program never touched it, and would find that it is not the file's here.
    let mut memory = vec![0xffu8; bytes.len() - 4096];
    let mapped = Mapped {
        address: memory.as_ptr() as u64,
        from: 4096,
        len: memory.len(),
        bytes: Arc::clone(&bytes),
        ..Mapped::default()
    };
    // From the middle of a page, and to the end of the file.
    let len = memory.len() - 100;
    let (has, after) = sent(mapped.clone(), &memory, 100, len);
    assert!(has[..] == bytes[4196..]);
    assert_eq!(
        after.lent,
        vec![Range {
            start: 100,
            end: memory.len()
        }]
    );
    assert_eq!(after.most, 8);
    // Nothing is left that the device could read.
    assert_eq!(driver::registrations(), 0);

    // What the program wrote is its own.
    let changed = 20 * MIB..20 * MIB + 8192;
    memory[changed.clone()].fill(7);
    let own = Mapped {
        changed: changed.clone(),
        ..mapped.clone()
    };
    let (has, after) = sent(own, &memory, 0, memory.len());
    assert!(has[..changed.start] == bytes[4096..4096 + changed.start]);
    assert!(has[changed.clone()].iter().all(|byte| *byte == 7));
    assert!(has[changed.end..] == bytes[4096 + changed.end..]);
    assert_eq!(after.lent, [0..changed.start, changed.end..memory.len()]);

    // The file is shorter by now: what it does not have is read where the program has it.
    let short = Mapped {
        bytes: Arc::new(bytes[..30 * MIB].to_vec()),
        ..mapped.clone()
    };
    let (has, _) = sent(short, &memory, 0, 40 * MIB);
    let cut = 30 * MIB - 4096;
    assert!(has[changed.end..cut] == bytes[4096 + changed.end..30 * MIB]);
    assert!(has[cut..].iter().all(|byte| *byte == 0xff));
    assert_eq!(driver::registrations(), 0);

    // A little goes as it always did.
    let (has, after) = sent(mapped, &memory, 0, MIB);
    assert!(has.iter().all(|byte| *byte == 0xff));
    assert!(after.lent.is_empty());
}
