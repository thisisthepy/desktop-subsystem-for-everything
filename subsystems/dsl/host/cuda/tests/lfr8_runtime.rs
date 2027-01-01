//! A program that a compiler made, on the runtime: from its kernels being registered as it is loaded
//! to their work on a device, with a runtime and a driver that are this test's own.

mod fake;

use cudart::calls::*;
use fake::{driver, fake, locked, runtime, Here, Mapped};
use std::ffi::{c_char, CStr};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

#[repr(C)]
#[derive(Clone, Copy)]
struct Shape(u32, u32, u32);

extern "C" {
    fn __cudaRegisterFatBinary(wrapper: *const u64) -> u64;
    fn __cudaRegisterFatBinaryEnd(part: u64);
    fn __cudaUnregisterFatBinary(part: u64);
    fn __cudaRegisterFunction(
        part: u64,
        key: u64,
        device: u64,
        name: *const c_char,
        limit: i32,
        thread: u64,
        block: u64,
        block_size: u64,
        grid_size: u64,
        words: u64,
    );
    fn __cudaRegisterVar(
        part: u64,
        key: u64,
        address: u64,
        name: *const c_char,
        external: i32,
        size: usize,
        constant: i32,
        global: i32,
    );
    fn __cudaPushCallConfiguration(grid: Shape, block: Shape, shared: usize, stream: u64) -> i32;
    fn __cudaPopCallConfiguration(
        grid: *mut Shape,
        block: *mut Shape,
        shared: *mut usize,
        stream: *mut u64,
    ) -> i32;
    fn cudaLaunchKernel(
        func: u64,
        grid: Shape,
        block: Shape,
        args: u64,
        shared: usize,
        stream: u64,
    ) -> i32;
}

extern "C" {
    fn __cudaGetKernel(kernel: *mut u64, func: u64) -> i32;
    fn __cudaLaunchKernel(
        kernel: u64,
        grid: Shape,
        block: Shape,
        args: u64,
        shared: usize,
        stream: u64,
    ) -> i32;
}

/// One test at a time: they have one device, one runtime and one library.
fn turn() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let turn = locked(&ONE);
    cuda::reach(Arc::new(Here {
        serves: fake::with_cuda,
    }));
    driver::open(true);
    turn
}

/// A page of a library, which the kernel has at the beginning of one.
#[repr(align(4096))]
#[derive(Clone, Copy)]
struct Page([u64; 512]);

/// Code as a compiler makes it, in whole pages: this, a version, the size of this, and that of the
/// rest.
fn code() -> Vec<Page> {
    let mut code = vec![Page([7; 512]); 4];
    code[0].0[0] = 0xba55_ed50 | 1 << 32 | 16 << 48;
    code[0].0[1] = 3 * 4096;
    code
}

/// Registers a part with kernels under these addresses, as a program's libraries do.
fn part(code: &'static [Page], kernels: &[(u64, &'static CStr)]) -> u64 {
    let wrapper = [0x4662_43b1 | 1 << 32, code.as_ptr() as u64, 0];
    // SAFETY: the code and the names stay.
    unsafe {
        let part = __cudaRegisterFatBinary(wrapper.as_ptr());
        for (key, name) in kernels {
            __cudaRegisterFunction(part, *key, 0, name.as_ptr(), -1, 0, 0, 0, 0, 0);
        }
        __cudaRegisterVar(part, 0x9000, 0, c"table".as_ptr(), 0, 24, 1, 0);
        __cudaRegisterFatBinaryEnd(part);
        part
    }
}

fn word(give: impl FnOnce(u64) -> i32) -> u64 {
    let mut word = 0u64;
    assert_eq!(give((&raw mut word) as u64), 0);
    word
}

#[test]
fn lfr8_a_compiled_programs_kernels_run_under_the_addresses_it_knows_them_by() {
    const ADD: u64 = 0x5555_0010;
    let _turn = turn();
    let opened = || locked(&fake().opened).len();
    let code: &'static [Page] = Vec::leak(code());
    let before = opened();
    let this = part(code, &[(ADD, c"add"), (ADD + 16, c"hold")]);
    // Being loaded asks nobody for anything: most programs that are linked so compute nothing.
    assert_eq!((opened(), locked(&runtime::KNOWN).parts.len()), (before, 0));

    // The code is a file's, as a library's is.
    *locked(&fake().file) = Some(Mapped {
        address: code.as_ptr() as u64,
        len: size_of_val(code),
        ..Mapped::default()
    });
    // SAFETY: memory and handles of this test.
    unsafe {
        let memory = word(|to| cudaMalloc(to, 4000));
        let mut numbers: Vec<u32> = (0..1000).collect();
        let at = numbers.as_mut_ptr() as u64;
        assert_eq!(cudaMemcpy(memory, at, 4000, 1), 0);
        let (count, more) = (1000u32, 5u32);
        let args = [
            (&raw const memory) as u64,
            (&raw const count) as u64,
            (&raw const more) as u64,
        ];
        // As the compiler has a launch.
        let one = Shape(1, 1, 1);
        assert_eq!(__cudaPushCallConfiguration(Shape(4, 1, 1), one, 0, 0), 0);
        let (mut grid, mut block, mut shared, mut stream) = (one, one, 1usize, 1u64);
        let popped = __cudaPopCallConfiguration(&mut grid, &mut block, &mut shared, &mut stream);
        assert_eq!((popped, grid.0, shared, stream), (0, 4, 0, 0));
        for _ in 0..2 {
            let launched = cudaLaunchKernel(ADD, grid, block, args.as_ptr() as u64, 0, 0);
            assert_eq!(launched, 0);
        }
        // As one of CUDA 13 has it: the kernel is asked for once, and is not the program's address.
        let mut kernel = 0;
        assert_eq!(__cudaGetKernel(&mut kernel, ADD), 0);
        assert_ne!(kernel, ADD);
        let launched = __cudaLaunchKernel(kernel, grid, block, args.as_ptr() as u64, 0, 0);
        assert_eq!(launched, 0);
        assert_eq!(__cudaGetKernel(&mut kernel, 0x77), 98);
        assert_eq!(cudaGetLastError(), 98);
        assert_eq!(cudaMemcpy(at, memory, 4000, 2), 0);
        assert!((15..).zip(&numbers).all(|(want, &got)| want == got));
        assert_eq!(cudaFree(memory), 0);
        // A function nobody registered.
        assert_eq!(cudaLaunchKernel(0x77, one, one, 0, 0, 0), 98);
        assert_eq!((cudaGetLastError(), cudaGetLastError()), (98, 0));
        let size = word(|to| cudaGetSymbolSize(to, 0x9000));
        assert_eq!(size, 24);
    }
    {
        let known = locked(&runtime::KNOWN);
        assert_eq!(known.parts, [(code.as_ptr() as u64, true)]);
        assert_eq!(known.variables[&0x9000].0, "table");
    }
    // The host maps the file, and nothing of the code is copied.
    assert_eq!(fake().views.load(Ordering::SeqCst), 1);
    // The person heard that it is fetched, before it was.
    let said = locked(&fake().said).clone();
    assert!(said
        .iter()
        .any(|line| line == "CUDA runtime is fetched first"));
    // Once for all of a program, whichever test here came first.
    let version = || "12.9.79".to_owned();
    let opened = locked(&fake().opened).clone();
    let steps = [false, true, true];
    assert_eq!(
        opened,
        steps.map(|fetch| ("CUDA runtime", version(), fetch))
    );

    // One that is loaded later, of no file: its code is copied once.
    *locked(&fake().file) = None;
    let own: &'static [Page] = Vec::leak(self::code());
    let other = part(own, &[(ADD + 32, c"hold")]);
    // SAFETY: a registered kernel.
    let held = unsafe { cudaLaunchKernel(ADD + 32, Shape(1, 1, 1), Shape(1, 1, 1), 0, 0, 0) };
    assert_eq!(held, 0);
    assert_eq!(locked(&runtime::KNOWN).parts.len(), 2);
    assert_ne!(locked(&runtime::KNOWN).parts[1].0, own.as_ptr() as u64);
    // SAFETY: parts of this test, each once.
    unsafe {
        __cudaUnregisterFatBinary(this);
        __cudaUnregisterFatBinary(other);
        assert_eq!(cudaDeviceSynchronize(), 0);
        let one = Shape(1, 1, 1);
        assert_eq!(cudaLaunchKernel(ADD, one, one, 0, 0, 0), 98);
        assert_eq!(cudaGetLastError(), 98);
    }
    assert_eq!(locked(&runtime::KNOWN).removed, [1, 2]);
}

#[test]
fn lfr8_what_the_runtime_refuses_is_refused_and_nothing_is_done_in_its_place() {
    let _turn = turn();
    locked(&runtime::KNOWN).refuses = 103;
    let results = std::thread::spawn(|| {
        let mut to = 0u64;
        // SAFETY: a word to write.
        let result = unsafe { cudaMalloc((&raw mut to) as u64, 64) };
        // SAFETY: gives a text that stays.
        let text = unsafe { CStr::from_ptr(cudaGetErrorString(103).cast()) };
        (result, to, text.to_owned())
    });
    let (result, to, text) = results.join().unwrap();
    locked(&runtime::KNOWN).refuses = 0;
    assert_eq!((result, to), (103, 0));
    assert_eq!(text.as_c_str(), c"some error of the runtime");
}

#[test]
fn lfr8_both_apis_are_one_program_on_one_device() {
    let _turn = turn();
    // SAFETY: handles and memory of this test.
    unsafe {
        let mut device = 9i32;
        assert_eq!(cudaSetDevice(0), 0);
        assert_eq!(cudaGetDevice((&raw mut device).cast()), 0);
        assert_eq!(device, 0);
        let mut context = 0u64;
        let to = (&raw mut context).cast();
        assert_eq!(cuda::calls::cuCtxGetCurrent(to), 0);
        assert_eq!(context, driver::CONTEXT);
        // A stream and an event of the one are the other's.
        let stream = word(|to| cudaStreamCreate(to));
        let event = word(|to| cudaEventCreate(to));
        assert_eq!(cuda::calls::cuEventRecord(event, stream), 0);
        assert_eq!(cudaEventSynchronize(event), 0);
        assert_eq!(cudaEventDestroy(event), 0);
        assert_eq!(cudaStreamDestroy(stream), 0);
        // Memory the driver knows nothing of is the program's own.
        let (own, mut about) = (5u64, [9u32; 6]);
        let at = (&raw const own) as u64;
        assert_eq!(cudaPointerGetAttributes(about.as_mut_ptr() as u64, at), 0);
        assert_eq!((about[0], about[1] as i32), (0, -2));
        // A call that is not there says so by name.
        assert_eq!(cudaCreateTextureObject(), 801);
        let mut free = 1u64;
        assert_eq!(cudaMalloc((&raw mut free) as u64, 0), 0);
        assert_eq!((free, cudaFree(0)), (0, 0));
    }
    let said = locked(&fake().said);
    assert!(said
        .iter()
        .any(|line| line.contains("cudaCreateTextureObject")));
}
