//! The guest's libraries of CUDA on NVIDIA's own for Windows, on the GPU of this computer. No guest runs:
//! the guest's are in this process, and what they lend is its own memory. It needs the driver, and
//! what the folder has that DSL_CUDA_STORE names (the libraries themselves, or packages as DSL fetches
//! them) or else the CUDA Toolkit 12, which has no cuDNN. With DSL_CUDA_FAMILY=13 the libraries are those
//! of CUDA 13:
//!
//!     cargo test --release -p dsl-host-cuda --test on_this_gpu -- --ignored --nocapture --test-threads 1
//!
//! Each test runs in a process of its own, so that one that ends with it leaves the others to run.
#![cfg(windows)]

mod fake;

use cublas::calls::*;
use cudart::calls::*;
use cudnn::calls::*;
use cumath::fft::calls::*;
use cumath::solver::calls::*;
use cumath::sparse::calls::*;
use dsl_cuda_calls::{Family, Package, OF_BLAS, OF_DNN, PACKAGES};
use dsl_host_cuda::{published, Opened};
use fake::{Here, Real, REAL, SLEPT};
use std::cell::Cell;
use std::ffi::CString;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

fn load(file: PathBuf) -> usize {
    step(&format!("loads {}", file.display()));
    let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
    // SAFETY: a path that ends with a zero, of a library as published.
    let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), flags) };
    let why = std::io::Error::last_os_error();
    assert!(!module.is_null(), "{}: {why}", file.display());
    module as usize
}

fn find(module: usize, name: &str) -> *const () {
    let name = CString::new(name).unwrap();
    // SAFETY: a library that stays loaded, and a name.
    let found = unsafe { GetProcAddress(module as HMODULE, name.as_ptr().cast()) };
    found.map_or(std::ptr::null(), |found| found as *const ())
}

fn real_driver(name: &'static str) -> *const () {
    static DRIVER: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let system = || dsl_host_cuda::service::system_folder().unwrap();
    find(
        *DRIVER.get_or_init(|| load(system().join("nvcuda.dll"))),
        name,
    )
}

/// The family that is looked at.
fn family() -> Family {
    match std::env::var("DSL_CUDA_FAMILY").as_deref() {
        Ok("13") => Family::Cuda13,
        _ => Family::Cuda12,
    }
}

fn of_family(library: u32) -> &'static Package {
    &PACKAGES[family().package(library) as usize]
}

fn real_package(package: &'static Package) -> Opened {
    let store = std::env::var_os("DSL_CUDA_STORE").map_or("none".into(), PathBuf::from);
    let fetched = published::fetched(&store).into_iter();
    let versions = fetched
        .filter(|one| one.name == package.name)
        .map(|one| one.version);
    // The Toolkit has them by the first two numbers.
    let versions = versions.chain((0..=9).rev().map(|minor| format!("12.{minor}.0")));
    let mut folders = versions.filter_map(|version| published::find(&store, package, &version));
    let has = |folder: &PathBuf| package.files.iter().all(|file| folder.join(file).is_file());
    let own = Some(store.clone()).filter(has);
    let folder = own
        .or_else(|| folders.next())
        .unwrap_or_else(|| panic!("no {} on this computer", package.what));
    println!("{}: {}", package.what, folder.display());
    let files = published::files(&folder, package).into_iter();
    let modules: Vec<_> = files.map(load).collect();
    Opened::Here(Box::new(move |name| {
        let mut found = modules.iter().map(|&module| find(module, name));
        found
            .find(|found| !found.is_null())
            .unwrap_or(std::ptr::null())
    }))
}

/// Says how long a call takes until it returns, by the guest's library and by a program of the host that
/// calls NVIDIA's itself. The two take turns, so that what else the computer does then is in both.
fn side_by_side<'a>(what: &str, guest: &'a mut dyn FnMut(), host: &'a mut dyn FnMut()) {
    /// So few that the device's queue does not fill up, which a call waits for.
    const CALLS: u32 = 100;
    const TURNS: usize = 21;
    let settled = || {
        // SAFETY: it takes nothing.
        assert_eq!(unsafe { cudaDeviceSynchronize() }, 0);
    };
    let mut took = [const { Vec::new() }; 2];
    let mut slept = 0;
    // The first turn is not counted.
    for turn in 0..=TURNS {
        for (took, run) in took.iter_mut().zip([&mut *guest, &mut *host]) {
            settled();
            let before = SLEPT.load(Ordering::Relaxed);
            let began = Instant::now();
            (0..CALLS).for_each(|_| run());
            let each = began.elapsed().as_secs_f64() * 1e6 / f64::from(CALLS);
            if turn > 0 {
                took.push(each);
                slept += SLEPT.load(Ordering::Relaxed) - before;
            }
        }
    }
    settled();
    let said = took.map(|mut took| {
        took.sort_by(f64::total_cmp);
        let (least, most) = (took[0], took[TURNS - 1]);
        format!("{:.1} ({least:.1} to {most:.1})", took[TURNS / 2])
    });
    let [guest, host] = said;
    println!(
        "{what}, us until the call returns, the middle of {TURNS} turns (least to most): \
         {guest} by the guest, {host} by the host; the guest slept {slept} times in {} calls",
        CALLS * TURNS as u32
    );
}

/// A 4x4 product by a program of the host that calls cuBLAS itself.
unsafe fn by_the_host_alone(a: u64, b: u64, c: u64) -> impl Fn() {
    type Create = unsafe extern "C" fn(*mut u64) -> i32;
    type Numbers = *const f32;
    type Product = unsafe extern "C" fn(
        u64,
        u32,
        u32,
        i32,
        i32,
        i32,
        Numbers,
        u64,
        i32,
        u64,
        i32,
        Numbers,
        u64,
        i32,
    ) -> i32;
    let Opened::Here(mut find) = real_package(of_family(OF_BLAS)) else {
        unreachable!("it was opened above")
    };
    let create: Create = std::mem::transmute(find("cublasCreate_v2"));
    let product: Product = std::mem::transmute(find("cublasSgemm_v2"));
    let mut handle = 0;
    assert_eq!(create(&mut handle), 0);
    move || {
        let one = 1f32;
        // SAFETY: the library's function, its handle, and memory of the device.
        let result = unsafe { product(handle, 0, 0, 4, 4, 4, &one, a, 4, b, 4, &one, c, 4) };
        assert_eq!(result, 0);
    }
}

fn word(give: impl FnOnce(u64) -> i32) -> u64 {
    let mut word = 0u64;
    assert_eq!(give((&raw mut word) as u64), 0);
    word
}

/// Numbers between -1 and 1, the same every time.
fn numbers(count: usize, mut seed: u32) -> Vec<f32> {
    let next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / (1 << 23) as f32 - 1.
    };
    std::iter::repeat_with(next).take(count).collect()
}

unsafe fn there(numbers: &[f32]) -> u64 {
    let size = size_of_val(numbers);
    let at = word(|to| cudaMalloc(to, size));
    assert_eq!(cudaMemcpyAsync(at, numbers.as_ptr() as u64, size, 1, 0), 0);
    at
}

unsafe fn here(at: u64, count: usize) -> Vec<f32> {
    let mut numbers = vec![0f32; count];
    let size = count * 4;
    assert_eq!(cudaMemcpy(numbers.as_mut_ptr() as u64, at, size, 2), 0);
    numbers
}

/// The product on the processor, column by column as cuBLAS has them.
fn product(a: &[f32], b: &[f32], [m, n, k]: [usize; 3]) -> Vec<f32> {
    let mut c = vec![0f64; m * n];
    for column in 0..n {
        for middle in 0..k {
            let factor = f64::from(b[middle + column * k]);
            for row in 0..m {
                c[row + column * m] += f64::from(a[row + middle * m]) * factor;
            }
        }
    }
    c.into_iter().map(|one| one as f32).collect()
}

fn apart_by(one: &[f32], other: &[f32]) -> f32 {
    assert_eq!(one.len(), other.len());
    let apart = one
        .iter()
        .zip(other)
        .map(|(one, other)| (one - other).abs());
    // What is no number is as far away as can be, and not left out.
    apart
        .map(|one| if one.is_nan() { f32::INFINITY } else { one })
        .fold(0f32, f32::max)
}

/// What there is of some numbers, for a line that says why they are not those that are wanted.
fn range(numbers: &[f32]) -> String {
    let least = numbers.iter().copied().fold(f32::INFINITY, f32::min);
    let most = numbers.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    format!("{least:.4} to {most:.4}")
}

fn near(got: &[f32], want: &[f32], what: &str) {
    let most = apart_by(got, want);
    let (of_got, of_want) = (range(got), range(want));
    println!("{what}: at most {most:.2e} from the processor's ({of_got}, and {of_want})");
    assert!(most < 2e-4, "{what}: {most}");
}

/// Says a step before it is done, so that it is known which one a library of the host's did not survive.
fn step(what: &str) {
    println!("... {what}");
    let _ = std::io::stdout().flush();
}

/// Runs a test in a process of its own: what ends one of them leaves the others to run, and a library
/// that is loaded for one is not there for the next.
fn apart(name: &str, test: fn()) {
    const INSIDE: &str = "ON_THIS_GPU_INSIDE";
    if std::env::var(INSIDE).as_deref() == Ok(name) {
        return test();
    }
    let ended = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--ignored", "--nocapture"])
        .env(INSIDE, name)
        .status()
        .unwrap();
    // An access that the processor refused ends one with 0xc0000005.
    let code = ended.code().unwrap_or_default();
    assert!(ended.success(), "{name} ended with {code:#x}");
}

/// The guest's libraries on NVIDIA's of this computer.
fn begin() {
    // cuDNN says why it refuses something. It looks at these when it is loaded.
    for (name, value) in [("CUDNN_LOGLEVEL_DBG", "2"), ("CUDNN_LOGDEST_DBG", "stderr")] {
        if std::env::var_os(name).is_none() {
            std::env::set_var(name, value);
        }
    }
    let real = Real {
        driver: real_driver,
        package: real_package,
    };
    let _ = REAL.set(real);
    cuda::packages::family_is(family());
    cuda::reach(Arc::new(Here {
        serves: fake::with_cuda,
    }));
    // SAFETY: a number.
    assert_eq!(unsafe { cudaSetDevice(0) }, 0);
}

#[test]
#[ignore = "it needs NVIDIA's GPU, driver and cuBLAS"]
fn lfr8_products_on_this_computers_gpu_are_those_of_the_processor() {
    apart(
        "lfr8_products_on_this_computers_gpu_are_those_of_the_processor",
        products,
    );
}

fn products() {
    const SHAPE: [usize; 3] = [300, 200, 260];
    let began = Instant::now();
    begin();
    println!("the runtime and a device: {:.0?}", began.elapsed());
    let [m, n, k] = SHAPE;
    let (a, b) = (numbers(m * k, 1), numbers(k * n, 2));
    let want = product(&a, &b, SHAPE);
    // SAFETY: memory and handles of this test.
    unsafe {
        let began = Instant::now();
        let handle = word(|to| cublasCreate_v2(to as *mut u8));
        println!("cuBLAS and a handle: {:.0?}", began.elapsed());
        let (at_a, at_b, at_c) = (there(&a), there(&b), there(&vec![9.; m * n]));
        let (one, zero) = (1f32, 0f32);
        let (alpha, beta) = ((&raw const one).cast(), (&raw const zero).cast());
        let [mi, ni, ki] = SHAPE.map(|size| size as i32);
        let gemm = |alpha, beta| {
            cublasSgemm_v2(
                handle, 0, 0, mi, ni, ki, alpha, at_a, mi, at_b, ki, beta, at_c, mi,
            )
        };
        assert_eq!(gemm(alpha, beta), 0);
        near(&here(at_c, m * n), &want, "sgemm");

        // With numbers that the device has, and a result there.
        let (there_one, there_zero, result) = (there(&[1.]), there(&[0.]), there(&[0.]));
        assert_eq!(cublasSetPointerMode_v2(handle, 1), 0);
        assert_eq!(gemm(there_one as *const u8, there_zero as *const u8), 0);
        near(&here(at_c, m * n), &want, "sgemm with the device's numbers");
        let count = m * k;
        let dot = |to| cublasSdot_v2(handle, count as i32, at_a, 1, at_a, 1, to);
        assert_eq!(dot(result as *mut u8), 0);
        let there_dot = here(result, 1)[0];
        assert_eq!(cublasSetPointerMode_v2(handle, 0), 0);
        let mut own_dot = 0f32;
        assert_eq!(dot((&raw mut own_dot).cast()), 0);
        let want_dot: f64 = a.iter().map(|one| f64::from(*one) * f64::from(*one)).sum();
        assert_eq!(there_dot, own_dot);
        assert!(
            (f64::from(own_dot) - want_dot).abs() < 0.1,
            "{own_dot} {want_dot}"
        );

        // As PyTorch asks for a batch of products, and as it asks cuBLASLt.
        let (alpha, beta) = (alpha as u64, beta as u64);
        let result = cublasGemmStridedBatchedEx(
            handle,
            0,
            0,
            mi,
            100,
            ki,
            alpha,
            at_a,
            0,
            mi,
            0,
            at_b,
            0,
            ki,
            ki as i64 * 100,
            beta,
            at_c,
            0,
            mi,
            mi as i64 * 100,
            2,
            68,
            0,
        );
        assert_eq!(result, 0);
        near(&here(at_c, m * n), &want, "two products in a batch");
        let desc = word(|to| cublasLtMatmulDescCreate(to as *mut u8, 68, 0));
        let layout = |rows: usize, columns: usize| {
            let make = |to: u64| {
                let to = to as *mut u8;
                cublasLtMatrixLayoutCreate(to, 0, rows as u64, columns as u64, rows as i64)
            };
            word(make)
        };
        let layouts = [layout(m, k), layout(k, n), layout(m, n)];
        let preference = word(|to| cublasLtMatmulPreferenceCreate(to as *mut u8));
        let (mut found, mut count) = ([0u64; 12], 0i32);
        let [of_a, of_b, of_c] = layouts;
        let result = cublasLtMatmulAlgoGetHeuristic(
            handle,
            desc,
            of_a,
            of_b,
            of_c,
            of_c,
            preference,
            1,
            found.as_mut_ptr().cast(),
            (&raw mut count).cast(),
        );
        assert_eq!((result, count), (0, 1));
        let size = found[8] as usize;
        let room = word(|to| cudaMalloc(to, size.max(1)));
        let algorithm = found.as_ptr().cast();
        let result = cublasLtMatmul(
            handle, desc, alpha, at_a, of_a, at_b, of_b, beta, at_c, of_c, at_c, of_c, algorithm,
            room, size, 0,
        );
        assert_eq!(result, 0);
        near(&here(at_c, m * n), &want, "a product of cuBLASLt");

        // How long a call takes, and how much the device does.
        let small = |count: i32| {
            let one = (&raw const one).cast();
            let result = cublasSgemm_v2(
                handle, 0, 0, count, count, count, one, at_a, count, at_b, count, one, at_c, count,
            );
            assert_eq!(result, 0);
        };
        let alone = by_the_host_alone(at_a, at_b, at_c);
        side_by_side("SMALL PRODUCT 4x4", &mut || small(4), &mut || alone());
        const LARGE: usize = 4096;
        let memory = word(|to| cudaMalloc(to, LARGE * LARGE * 12));
        assert_eq!(cudaMemset(memory, 0, LARGE * LARGE * 12), 0);
        let part = |at: u64| memory + at * (LARGE * LARGE * 4) as u64;
        let side = LARGE as i32;
        let large = || {
            let (one, zero) = ((&raw const one).cast(), (&raw const zero).cast());
            let result = cublasSgemm_v2(
                handle,
                0,
                0,
                side,
                side,
                side,
                one,
                part(0),
                side,
                part(1),
                side,
                zero,
                part(2),
                side,
            );
            assert_eq!(result, 0);
        };
        large();
        assert_eq!(cudaDeviceSynchronize(), 0);
        let began = Instant::now();
        (0..10).for_each(|_| large());
        assert_eq!(cudaDeviceSynchronize(), 0);
        let work = 20. * (LARGE as f64).powi(3) / began.elapsed().as_secs_f64();
        println!("a {LARGE}x{LARGE} product: {:.2} TFLOPS", work / 1e12);
        for layout in layouts {
            assert_eq!(cublasLtMatrixLayoutDestroy(layout), 0);
        }
        assert_eq!(cublasLtMatmulPreferenceDestroy(preference), 0);
        assert_eq!(cublasLtMatmulDescDestroy(desc), 0);
        for memory in [memory, room] {
            assert_eq!(cudaFree(memory), 0);
        }
        assert_eq!(cublasDestroy_v2(handle), 0);
    }
}

/// Images, their channels, rows and columns; what comes of them; and the filters.
const IMAGES: [usize; 4] = [4, 8, 20, 24];
const RESULTS: [usize; 4] = [4, 16, 10, 12];
const FILTERS: [usize; 4] = [16, 8, 3, 3];

fn place([_, b, c, d]: [usize; 4], [i, j, k, l]: [usize; 4]) -> usize {
    ((i * b + j) * c + k) * d + l
}

/// Each number of the images with each of the filters that it meets, and the result it counts for: a step
/// of 2 and an edge of 1.
fn meet(mut pair: impl FnMut(usize, usize, usize)) {
    let [images, channels, rows, columns] = IMAGES;
    let [_, results, down, across] = RESULTS;
    for at in 0..images * results * down * across {
        let (l, k) = (at % across, at / across % down);
        let (j, i) = (at / across / down % results, at / across / down / results);
        for from in 0..channels * 9 {
            let (channel, y, x) = (from / 9, from / 3 % 3, from % 3);
            let (row, column) = (k * 2 + y, l * 2 + x);
            if (1..=rows).contains(&row) && (1..=columns).contains(&column) {
                pair(
                    place(IMAGES, [i, channel, row - 1, column - 1]),
                    place(FILTERS, [j, channel, y, x]),
                    at,
                );
            }
        }
    }
}

fn sum(count: usize, add: impl Fn(&mut [f64])) -> Vec<f32> {
    let mut sums = vec![0f64; count];
    add(&mut sums);
    sums.into_iter().map(|one| one as f32).collect()
}

fn count(shape: [usize; 4]) -> usize {
    shape.iter().product()
}

fn numbers_of<T: TryFrom<usize>>(shape: [usize; 4]) -> [T; 4] {
    shape.map(|one| T::try_from(one).ok().unwrap())
}

/// What a graph is made and run with: the guest's functions, or the host's library itself.
struct Graphs {
    create: unsafe extern "C" fn(u32, *mut u8) -> i32,
    destroy: unsafe extern "C" fn(u64) -> i32,
    finalize: unsafe extern "C" fn(u64) -> i32,
    set: unsafe extern "C" fn(u64, u32, u32, i64, u64) -> i32,
    get: unsafe extern "C" fn(u64, u32, u32, i64, u64, u64) -> i32,
    execute: unsafe extern "C" fn(u64, u64, u64) -> i32,
    last_error: unsafe extern "C" fn(u64, usize) -> i32,
    /// Whether the steps are not said, while they are timed.
    quiet: Cell<bool>,
}

fn of_the_guest() -> Graphs {
    Graphs {
        create: cudnnBackendCreateDescriptor,
        destroy: cudnnBackendDestroyDescriptor,
        finalize: cudnnBackendFinalize,
        set: cudnnBackendSetAttribute,
        get: cudnnBackendGetAttribute,
        execute: cudnnBackendExecute,
        last_error: cudnnGetLastErrorString,
        quiet: Cell::new(false),
    }
}

impl Graphs {
    fn step(&self, what: &str) {
        if !self.quiet.get() {
            step(what);
        }
    }

    /// What came of a step, with the library's own words for it.
    unsafe fn went(&self, step: &str, result: i32) -> Result<(), String> {
        if result == 0 {
            return Ok(());
        }
        let mut said = [0u8; 4096];
        (self.last_error)(said.as_mut_ptr() as u64, said.len());
        let end = said.iter().position(|&byte| byte == 0);
        let said = String::from_utf8_lossy(&said[..end.unwrap_or(said.len())]);
        Err(format!("{step}: {result}: {said}"))
    }

    unsafe fn make(&self, step: &str, kind: u32) -> Result<u64, String> {
        let mut one = 0u64;
        self.step(&format!("{step}, kind {kind}"));
        self.went(step, (self.create)(kind, (&raw mut one).cast()))?;
        Ok(one)
    }

    unsafe fn give(&self, step: &str, to: u64, all: &[(u32, u32, &[u64])]) -> Result<(), String> {
        for &(attribute, kind, values) in all {
            // An element of a type or a mode is shorter than a word, and there is one of it.
            let (count, at) = (values.len() as i64, values.as_ptr() as u64);
            self.step(&format!("{step}, attribute {attribute}"));
            let result = (self.set)(to, attribute, kind, count, at);
            self.went(&format!("attribute {attribute} of {step}"), result)?;
        }
        Ok(())
    }

    /// One with its attributes, and finished.
    unsafe fn whole(
        &self,
        step: &str,
        kind: u32,
        all: &[(u32, u32, &[u64])],
    ) -> Result<u64, String> {
        let one = self.make(step, kind)?;
        self.give(step, one, all)?;
        self.step(&format!("{step}, finished"));
        self.went(&format!("the end of {step}"), (self.finalize)(one))?;
        Ok(one)
    }
}

/// The convolution as a graph, with the plan that the library finds for it. What comes back runs it once
/// more, as PyTorch does with a plan that it kept: the addresses are said anew each time. Before that is
/// where the result is.
unsafe fn graph<'a>(
    by: &'a Graphs,
    handle: u64,
    [at_x, at_w]: [u64; 2],
    with_handle: bool,
    count: usize,
) -> Result<(u64, impl Fn() -> Result<(), String> + use<'a>), String> {
    /// Kinds of elements: a handle, a type, 64 bits, an address, a mode, a heuristic, a float and a
    /// descriptor.
    const HANDLE: u32 = 0;
    const TYPE: u32 = 1;
    const WIDE: u32 = 3;
    const ADDRESS: u32 = 6;
    const MODE: u32 = 7;
    const HEURISTIC: u32 = 8;
    const FLOAT: u32 = 4;
    const PART: u32 = 15;
    let result = there(&vec![9.; count]);
    let node = |step: &str, shape: [usize; 4], number: u64, at: u64| {
        // As PyTorch says it: what the address is a multiple of, up to 32.
        let alignment = 1u64 << at.trailing_zeros().min(5);
        let sizes = numbers_of::<u64>(shape);
        let [_, b, c, d] = sizes;
        let strides = [b * c * d, c * d, d, 1];
        by.whole(
            step,
            17,
            &[
                (901, TYPE, &[0]),
                (902, WIDE, &sizes),
                (903, WIDE, &strides),
                (900, WIDE, &[alignment]),
                (906, WIDE, &[number]),
            ],
        )
    };
    let x = node("the images", IMAGES, 1, at_x)?;
    let w = node("the filters", FILTERS, 2, at_w)?;
    let y = node("the results", RESULTS, 3, result)?;
    let layer = by.whole(
        "the convolution",
        1,
        &[
            (100, TYPE, &[0]),
            (101, MODE, &[1]),
            (102, WIDE, &[1; 2]),
            (103, WIDE, &[2; 2]),
            (104, WIDE, &[1; 2]),
            (105, WIDE, &[1; 2]),
            (106, WIDE, &[2]),
        ],
    )?;
    // Of the kind that the numbers have. The first half of a double's 1 is a float's 0, and the library
    // takes it without a word.
    let (one, zero) = (u64::from(1f32.to_bits()), u64::from(0f32.to_bits()));
    let parts: [(u32, u32, &[u64]); 6] = [
        (700, FLOAT, &[one]),
        (701, FLOAT, &[zero]),
        (702, PART, &[layer]),
        (704, PART, &[x]),
        (703, PART, &[w]),
        (705, PART, &[y]),
    ];
    let operation = by.whole("the operation", 10, &parts)?;
    let of_graph: [(u32, u32, &[u64]); 2] = [(800, HANDLE, &[handle]), (801, PART, &[operation])];
    let of_graph = &of_graph[usize::from(!with_handle)..];
    let graph = by.whole("the graph", 15, of_graph)?;
    let asked: [(u32, u32, &[u64]); 2] = [(201, PART, &[graph]), (200, HEURISTIC, &[3])];
    let search = by.whole("the search", 4, &asked)?;
    let mut ways = 0i64;
    let to = (&raw mut ways) as u64;
    by.step("how many ways");
    by.went("how many ways", (by.get)(search, 202, PART, 0, to, 0))?;
    println!("{ways} ways to do it");
    let mut found = Vec::new();
    for _ in 0..ways {
        found.push(by.make("a way", 3)?);
    }
    let at = found.as_mut_ptr() as u64;
    by.step("the ways");
    by.went("the ways", (by.get)(search, 202, PART, ways, to, at))?;
    let mut plan = Err("no way at all".to_owned());
    let began = Instant::now();
    for &way in found.iter().take(ways as usize) {
        let of_plan: [(u32, u32, &[u64]); 2] = [(400, HANDLE, &[handle]), (401, PART, &[way])];
        plan = by.whole("the plan", 5, &of_plan);
        if plan.is_ok() {
            break;
        }
        println!("a way that this GPU has not: {plan:?}");
    }
    let plan = plan?;
    println!("a plan: {:.0?}", began.elapsed());
    let (mut size, mut got) = (0i64, 0i64);
    let (to_size, to_got) = ((&raw mut size) as u64, (&raw mut got) as u64);
    by.step("its room");
    by.went("its room", (by.get)(plan, 402, WIDE, 1, to_got, to_size))?;
    let work = word(|to| cudaMalloc(to, (size as usize).max(1)));
    let run = move || {
        let addresses: [(u32, u32, &[u64]); 3] = [
            (1001, ADDRESS, &[at_x, at_w, result]),
            (1000, WIDE, &[1, 2, 3]),
            (1003, ADDRESS, &[work]),
        ];
        // SAFETY: as below.
        let pack = unsafe { by.whole("the addresses", 16, &addresses) }?;
        by.step("the run");
        // SAFETY: what the library made, and has whole.
        unsafe {
            by.went("the run", (by.execute)(handle, plan, pack))?;
            by.went("the end", (by.destroy)(pack))
        }
    };
    assert_eq!(cudaDeviceSynchronize(), 0);
    let on_device = |what: &str| {
        let [x, w] = [(at_x, IMAGES), (at_w, FILTERS)]
            .map(|(at, shape)| range(&here(at, self::count(shape))));
        let y = range(&here(result, count));
        println!("on the device {what} the run: images {x}, filters {w}, results {y}");
    };
    on_device("before");
    run()?;
    assert_eq!(cudaDeviceSynchronize(), 0);
    on_device("after");
    Ok((result, run))
}

/// The host's library itself, as a program of the host calls it.
struct Native {
    find: Box<dyn FnMut(&'static str) -> *const ()>,
    create: unsafe extern "C" fn(u64) -> i32,
    destroy: unsafe extern "C" fn(u64) -> i32,
    graph: Graphs,
}

// The fields and the names beside say which types they are.
#[allow(clippy::missing_transmute_annotations)]
impl Native {
    /// # Safety
    ///
    /// The library is NVIDIA's.
    unsafe fn open() -> Self {
        // cuDNN looks for cuBLAS, and finds the one that is loaded.
        let _ = real_package(of_family(OF_BLAS));
        let Opened::Here(mut open) = real_package(of_family(OF_DNN)) else {
            unreachable!("it is on this computer")
        };
        let mut find = move |name| {
            let found = open(name);
            assert!(!found.is_null(), "{name}");
            found
        };
        use std::mem::transmute;
        // As the documentation has them.
        let graph = Graphs {
            create: transmute(find("cudnnBackendCreateDescriptor")),
            destroy: transmute(find("cudnnBackendDestroyDescriptor")),
            finalize: transmute(find("cudnnBackendFinalize")),
            set: transmute(find("cudnnBackendSetAttribute")),
            get: transmute(find("cudnnBackendGetAttribute")),
            execute: transmute(find("cudnnBackendExecute")),
            last_error: transmute(find("cudnnGetLastErrorString")),
            quiet: Cell::new(false),
        };
        Self {
            create: transmute(find("cudnnCreate")),
            destroy: transmute(find("cudnnDestroy")),
            graph,
            find: Box::new(find),
        }
    }

    /// The convolution by the older functions, described anew each time as a program does it: the
    /// guest's side has it so too. It says its steps the first time.
    unsafe fn convolution(
        &mut self,
        [x, w, y]: [u64; 3],
        algorithm: u32,
        (work, size): (u64, usize),
    ) -> impl Fn() {
        type Make = unsafe extern "C" fn(u64) -> i32;
        type Tensor = unsafe extern "C" fn(u64, u32, i32, *const i32, *const i32) -> i32;
        type Filter = unsafe extern "C" fn(u64, u32, u32, i32, *const i32) -> i32;
        type Numbers = *const i32;
        type Layer = unsafe extern "C" fn(u64, i32, Numbers, Numbers, Numbers, u32, u32) -> i32;
        type Forward = unsafe extern "C" fn(
            u64,
            *const f32,
            u64,
            u64,
            u64,
            u64,
            u64,
            u32,
            u64,
            usize,
            *const f32,
            u64,
            u64,
        ) -> i32;
        use std::mem::transmute;
        let find = &mut self.find;
        let tensor: Tensor = transmute(find("cudnnSetTensorNdDescriptor"));
        let filter: Filter = transmute(find("cudnnSetFilterNdDescriptor"));
        let layer: Layer = transmute(find("cudnnSetConvolutionNdDescriptor"));
        let forward: Forward = transmute(find("cudnnConvolutionForward"));
        let makes: [Make; 3] = [
            transmute(find("cudnnCreateTensorDescriptor")),
            transmute(find("cudnnCreateFilterDescriptor")),
            transmute(find("cudnnCreateConvolutionDescriptor")),
        ];
        let ends: [Make; 3] = [
            transmute(find("cudnnDestroyTensorDescriptor")),
            transmute(find("cudnnDestroyFilterDescriptor")),
            transmute(find("cudnnDestroyConvolutionDescriptor")),
        ];
        step("the host's: a handle");
        let handle = word(|to| (self.create)(to));
        let [images, filters, results] = [IMAGES, FILTERS, RESULTS].map(numbers_of::<i32>);
        let (one, zero) = (1f32, 0f32);
        // Said in full: that no strides are those side by side is nowhere in its documentation.
        let beside = |[_, b, c, d]: [i32; 4]| [b * c * d, c * d, d, 1];
        let (images_beside, results_beside) = (beside(images), beside(results));
        let (edge, twos) = ([1, 1], [2, 2]);
        let said = Cell::new(false);
        // SAFETY: the library's functions, what they made, and numbers that are here for each call.
        move || unsafe {
            let first = !said.replace(true);
            let step = |what: &str| {
                if first {
                    step(what);
                }
            };
            step("the host's: the descriptors");
            let of_x = word(|to| makes[0](to));
            let of_y = word(|to| makes[0](to));
            let of_w = word(|to| makes[1](to));
            let of_layer = word(|to| makes[2](to));
            step("the host's: the tensors");
            let set = tensor(of_x, 0, 4, images.as_ptr(), images_beside.as_ptr());
            assert_eq!(set, 0);
            let set = tensor(of_y, 0, 4, results.as_ptr(), results_beside.as_ptr());
            assert_eq!(set, 0);
            step("the host's: the filter");
            assert_eq!(filter(of_w, 0, 0, 4, filters.as_ptr()), 0);
            step("the host's: the layer");
            let (edge, twos) = (edge.as_ptr(), twos.as_ptr());
            assert_eq!(layer(of_layer, 2, edge, twos, edge, 1, 0), 0);
            step("the host's: the convolution");
            let went = forward(
                handle, &one, of_x, x, of_w, w, of_layer, algorithm, work, size, &zero, of_y, y,
            );
            assert_eq!(went, 0);
            step("the host's: the end of the descriptors");
            for (end, made) in [(0, of_x), (0, of_y), (1, of_w), (2, of_layer)] {
                assert_eq!(ends[end](made), 0);
            }
        }
    }
}

/// A tensor of the guest's, side by side.
unsafe fn tensor(shape: [usize; 4]) -> u64 {
    let one = word(|to| cudnnCreateTensorDescriptor(to));
    let sizes = numbers_of::<i32>(shape);
    let set = cudnnSetTensorNdDescriptor(one, 0, 4, sizes.as_ptr() as u64, 0);
    assert_eq!(set, 0);
    one
}

/// What the guest's older functions are told of the convolution: images, filters, itself and results.
unsafe fn described() -> [u64; 4] {
    let of_w = word(|to| cudnnCreateFilterDescriptor(to));
    let sizes = numbers_of::<i32>(FILTERS);
    let set = cudnnSetFilterNdDescriptor(of_w, 0, 0, 4, sizes.as_ptr() as u64);
    assert_eq!(set, 0);
    let layer = word(|to| cudnnCreateConvolutionDescriptor(to));
    let [ones, twos] = [[1i32, 1], [2, 2]];
    let (ones, twos) = (ones.as_ptr() as u64, twos.as_ptr() as u64);
    let set = cudnnSetConvolutionNdDescriptor(layer, 2, ones, twos, ones, 1, 0);
    assert_eq!(set, 0);
    [tensor(IMAGES), of_w, layer, tensor(RESULTS)]
}

/// Memory of the device of the size that a function of the guest's asks for, and the size.
unsafe fn room(ask: &dyn Fn(*mut u8) -> i32) -> (u64, usize) {
    let size = word(|to| ask(to as *mut u8)) as usize;
    (word(|to| cudaMalloc(to, size.max(1))), size)
}

/// The algorithm the library takes for the convolution, and room for it.
unsafe fn chosen(handle: u64, [of_x, of_w, layer, of_y]: [u64; 4]) -> (u32, u64, usize) {
    let (mut found, mut perf) = (0i32, [0u32; 12]);
    let (to_found, to_perf) = ((&raw mut found).cast(), perf.as_mut_ptr().cast());
    let asked = cudnnGetConvolutionForwardAlgorithm_v7(
        handle, of_x, of_w, layer, of_y, 1, to_found, to_perf,
    );
    assert_eq!((asked, found), (0, 1));
    let algorithm = perf[0];
    println!("algorithm {algorithm}");
    let (work, size) = room(&|to| {
        cudnnGetConvolutionForwardWorkspaceSize(handle, of_x, of_w, layer, of_y, algorithm, to)
    });
    (algorithm, work, size)
}

/// The images, the filters, and what the processor makes of them.
fn convolution() -> [Vec<f32>; 3] {
    let (x, w) = (numbers(count(IMAGES), 1), numbers(count(FILTERS), 2));
    let mul = |a: f32, b: f32| f64::from(a) * f64::from(b);
    let y = sum(count(RESULTS), |y| meet(|i, j, k| y[k] += mul(x[i], w[j])));
    [x, w, y]
}

#[test]
#[ignore = "it needs NVIDIA's GPU, driver, cuBLAS and cuDNN"]
fn lnfr2_a_small_convolution_takes_as_long_as_on_the_host() {
    apart(
        "lnfr2_a_small_convolution_takes_as_long_as_on_the_host",
        small_convolution,
    );
}

fn small_convolution() {
    begin();
    let [x, w, y] = convolution();
    // SAFETY: memory and descriptors of this test.
    unsafe {
        let handle = word(|to| cudnnCreate(to as *mut u8));
        let (at_x, at_w, result) = (there(&x), there(&w), there(&vec![9.; y.len()]));
        let all = described();
        let [of_x, of_w, layer, of_y] = all;
        let (algorithm, work, size) = chosen(handle, all);
        let (one, zero) = (1f32, 0f32);
        let (alpha, beta) = ((&raw const one).cast(), (&raw const zero).cast());
        let forward = || {
            let went = cudnnConvolutionForward(
                handle, alpha, of_x, at_x, of_w, at_w, layer, algorithm, work, size, beta, of_y,
                result,
            );
            assert_eq!(went, 0);
        };
        forward();
        near(&here(result, y.len()), &y, "a convolution by the guest");
        let mut native = Native::open();
        let alone = native.convolution([at_x, at_w, result], algorithm, (work, size));
        assert_eq!(cudaDeviceSynchronize(), 0);
        alone();
        near(&here(result, y.len()), &y, "a convolution by the host");
        side_by_side("SMALL CONVOLUTION", &mut || forward(), &mut || alone());

        // As a graph, whose plan is kept.
        let (of_the_guest, own) = (of_the_guest(), word(|to| (native.create)(to)));
        let memory = [at_x, at_w];
        let (by_guest, guest) = graph(&of_the_guest, handle, memory, true, y.len())
            .or_else(|_| graph(&of_the_guest, handle, memory, false, y.len()))
            .unwrap();
        let (by_host, host) = graph(&native.graph, own, memory, true, y.len())
            .or_else(|_| graph(&native.graph, own, memory, false, y.len()))
            .unwrap();
        of_the_guest.quiet.set(true);
        native.graph.quiet.set(true);
        // Whatever the test described, both have made the same of it.
        let (by_guest, by_host) = (here(by_guest, y.len()), here(by_host, y.len()));
        let apart = apart_by(&by_guest, &by_host);
        let (of_guest, of_host) = (range(&by_guest), range(&by_host));
        println!("GRAPH, the guest's result and the host's: {apart:.2e} apart at most ({of_guest}, and {of_host})");
        assert!(apart < 1e-5, "the guest's graph is another one");
        near(&by_guest, &y, "a convolution as a graph");
        side_by_side("SMALL GRAPH", &mut || guest().unwrap(), &mut || {
            host().unwrap();
        });
        assert_eq!((native.destroy)(own), 0);
        assert_eq!(cudnnDestroy(handle), 0);
    }
}

// The convolution as PyTorch asks for it, by the guest's functions and by the host's library itself. What
// both refuse is the test's fault, and what only the guest's does is this subsystem's.
#[test]
#[ignore = "it needs NVIDIA's GPU, driver, cuBLAS and cuDNN"]
fn lfr8_a_graph_by_the_hosts_library_itself_is_the_processors() {
    apart(
        "lfr8_a_graph_by_the_hosts_library_itself_is_the_processors",
        || {
            begin();
            // SAFETY: the library's own handle.
            unsafe {
                let native = Native::open();
                step("the host's: a handle");
                let handle = word(|to| (native.create)(to));
                graphs("host", &native.graph, handle);
            }
        },
    );
}

#[test]
#[ignore = "it needs NVIDIA's GPU, driver, cuBLAS and cuDNN"]
fn lfr8_a_graph_by_the_guests_functions_is_the_processors() {
    apart(
        "lfr8_a_graph_by_the_guests_functions_is_the_processors",
        || {
            begin();
            // SAFETY: as above.
            unsafe {
                let handle = word(|to| cudnnCreate(to as *mut u8));
                graphs("guest", &of_the_guest(), handle);
            }
        },
    );
}

/// Runs it with the handle said to the graph, which newer libraries call out of use, and without.
unsafe fn graphs(who: &str, by: &Graphs, handle: u64) {
    let [x, w, y] = convolution();
    let memory = [there(&x), there(&w)];
    let went = [true, false].map(|with_handle| {
        println!("GRAPH by the {who}, its handle said: {with_handle}");
        let went = graph(by, handle, memory, with_handle, y.len());
        let went = went.map(|(result, _)| here(result, y.len()));
        let said = went.as_ref().map(|_| "it ran");
        println!("GRAPH by the {who}, its handle said: {with_handle}: {said:?}");
        went
    });
    assert!(went.iter().any(Result::is_ok), "no graph was run");
    for got in went.iter().flatten() {
        near(got, &y, "a convolution as a graph");
    }
}

#[test]
#[ignore = "it needs NVIDIA's GPU, driver, cuBLAS and cuDNN"]
fn lfr8_layers_on_this_computers_gpu_are_those_of_the_processor() {
    apart(
        "lfr8_layers_on_this_computers_gpu_are_those_of_the_processor",
        layers,
    );
}

fn layers() {
    begin();
    let (x, w) = (numbers(count(IMAGES), 1), numbers(count(FILTERS), 2));
    let dy = numbers(count(RESULTS), 3);
    let mul = |a: f32, b: f32| f64::from(a) * f64::from(b);
    let y = sum(count(RESULTS), |y| meet(|i, j, k| y[k] += mul(x[i], w[j])));
    let dx = sum(count(IMAGES), |dx| {
        meet(|i, j, k| dx[i] += mul(w[j], dy[k]))
    });
    let dw = sum(count(FILTERS), |dw| {
        meet(|i, j, k| dw[j] += mul(x[i], dy[k]))
    });
    // SAFETY: memory and descriptors of this test.
    unsafe {
        let began = Instant::now();
        let handle = word(|to| cudnnCreate(to as *mut u8));
        println!("cuDNN, cuBLAS and a handle: {:.0?}", began.elapsed());
        println!("cuDNN {}", cudnnGetVersion());
        let (at_x, at_w, at_dy) = (there(&x), there(&w), there(&dy));
        let result = there(&vec![9.; count(IMAGES).max(count(RESULTS))]);

        // By the older functions.
        let [of_x, of_w, layer, of_y] = described();
        let (one, zero) = (1f32, 0f32);
        let (alpha, beta) = ((&raw const one).cast(), (&raw const zero).cast());
        let (algorithm, work, size) = chosen(handle, [of_x, of_w, layer, of_y]);
        let forward = || {
            cudnnConvolutionForward(
                handle, alpha, of_x, at_x, of_w, at_w, layer, algorithm, work, size, beta, of_y,
                result,
            )
        };
        assert_eq!(forward(), 0);
        near(&here(result, y.len()), &y, "a convolution");
        let (work, size) = room(&|to| {
            cudnnGetConvolutionBackwardDataWorkspaceSize(handle, of_w, of_y, layer, of_x, 0, to)
        });
        let went = cudnnConvolutionBackwardData(
            handle, alpha, of_w, at_w, of_y, at_dy, layer, 0, work, size, beta, of_x, result,
        );
        assert_eq!(went, 0);
        near(&here(result, dx.len()), &dx, "its way back to the images");
        let (work, size) = room(&|to| {
            cudnnGetConvolutionBackwardFilterWorkspaceSize(handle, of_x, of_y, layer, of_w, 0, to)
        });
        let went = cudnnConvolutionBackwardFilter(
            handle, alpha, of_x, at_x, of_y, at_dy, layer, 0, work, size, beta, of_w, result,
        );
        assert_eq!(went, 0);
        near(&here(result, dw.len()), &dw, "its way back to the filters");

        // A normalisation, as a program that trains asks for it.
        let [images, channels, rows, columns] = IMAGES;
        let (scale, bias) = (numbers(channels, 4), numbers(channels, 5));
        let each = (images * rows * columns) as f64;
        let channel = |at: usize| at / rows / columns % channels;
        let mut means = vec![0f64; channels];
        (0..x.len()).for_each(|at| means[channel(at)] += f64::from(x[at]) / each);
        let mut spread = vec![0f64; channels];
        for (at, &one) in x.iter().enumerate() {
            spread[channel(at)] += (f64::from(one) - means[channel(at)]).powi(2) / each;
        }
        let want: Vec<f32> = (x.iter().enumerate())
            .map(|(at, &one)| {
                let c = channel(at);
                let normal = (f64::from(one) - means[c]) / (spread[c] + 1e-5).sqrt();
                (normal * f64::from(scale[c]) + f64::from(bias[c])) as f32
            })
            .collect();
        let of_scale = tensor([1, channels, 1, 1]);
        let (at_scale, at_bias) = (there(&scale), there(&bias));
        let [mean, variance, kept_mean, kept_variance] =
            [0; 4].map(|_: i32| there(&vec![0.; channels]));
        /// `CUDNN_BATCHNORM_SPATIAL`.
        const SPATIAL: u32 = 1;
        let (reserve, reserve_size) = room(&|to| {
            cudnnGetBatchNormalizationTrainingExReserveSpaceSize(handle, SPATIAL, 0, 0, of_x, to)
        });
        let (work, size) = room(&|to| {
            cudnnGetBatchNormalizationForwardTrainingExWorkspaceSize(
                handle, SPATIAL, 0, of_x, 0, of_x, of_scale, 0, to,
            )
        });
        let went = cudnnBatchNormalizationForwardTrainingEx(
            handle,
            SPATIAL,
            0,
            alpha,
            beta,
            of_x,
            at_x,
            0,
            0,
            of_x,
            result,
            of_scale,
            at_scale,
            at_bias,
            0.1,
            mean,
            variance,
            1e-5,
            kept_mean,
            kept_variance,
            0,
            work,
            size,
            reserve,
            reserve_size,
        );
        assert_eq!(went, 0);
        near(&here(result, want.len()), &want, "a normalisation");
        let want: Vec<f32> = means.iter().map(|mean| (mean * 0.1) as f32).collect();
        near(&here(mean, channels), &want, "its running mean");

        assert_eq!(cudnnDestroy(handle), 0);
    }
}

#[test]
#[ignore = "it needs NVIDIA's GPU, driver and libraries"]
fn lfr8_transforms_sparse_products_and_solutions_are_those_of_the_processor() {
    apart(
        "lfr8_transforms_sparse_products_and_solutions_are_those_of_the_processor",
        || {
            begin();
            // SAFETY: memory and handles of each.
            unsafe {
                transform();
                sparse_product();
                solutions();
            }
        },
    );
}

/// Two transforms of 64 complex numbers, and back.
unsafe fn transform() {
    const SIZE: usize = 64;
    /// `CUFFT_C2C`.
    const COMPLEX: u32 = 0x29;
    let from = numbers(SIZE * 4, 6);
    let want: Vec<f32> = (0..SIZE * 2)
        .flat_map(|at| {
            let (batch, k) = (at / SIZE, at % SIZE);
            let mut sums = [0f64; 2];
            for n in 0..SIZE {
                let place = (batch * SIZE + n) * 2;
                let (re, im) = (f64::from(from[place]), f64::from(from[place + 1]));
                let angle = -std::f64::consts::TAU * ((k * n) % SIZE) as f64 / SIZE as f64;
                let (sin, cos) = angle.sin_cos();
                sums[0] += re * cos - im * sin;
                sums[1] += re * sin + im * cos;
            }
            sums.map(|sum| sum as f32)
        })
        .collect();
    let (at, result) = (there(&from), there(&vec![9.; from.len()]));
    let mut plan = 0i32;
    let made = cufftPlan1d((&raw mut plan).cast(), SIZE as i32, COMPLEX, 2);
    assert_eq!(made, 0);
    assert_eq!(cufftExecC2C(plan, at, result, -1), 0);
    near(&here(result, want.len()), &want, "a transform");
    assert_eq!(cufftExecC2C(plan, result, result, 1), 0);
    let whole: Vec<f32> = from.iter().map(|one| one * SIZE as f32).collect();
    near(&here(result, whole.len()), &whole, "the way back");
    assert_eq!(cufftDestroy(plan), 0);
}

/// `y = 2 A x - y` for a small matrix that is mostly zeros, with numbers of the program's and the device's.
unsafe fn sparse_product() {
    let handle = word(|to| cusparseCreate(to as *mut u8));
    let integers = |all: &[i32]| {
        let at = word(|to| cudaMalloc(to, size_of_val(all)));
        assert_eq!(cudaMemcpy(at, all.as_ptr() as u64, size_of_val(all), 1), 0);
        at
    };
    // Rows of 2, 0, 1 and 2 numbers.
    let (rows, columns) = (integers(&[0, 2, 2, 3, 5]), integers(&[0, 3, 1, 2, 3]));
    let values = there(&[1., 2., 3., 4., 5.]);
    let (x, y) = (there(&[1., 2., 3., 4.]), there(&[1.; 4]));
    /// `CUSPARSE_INDEX_32I`.
    const INDEX: u32 = 2;
    let matrix = word(|to| {
        let to = to as *mut u8;
        cusparseCreateCsr(to, 4, 4, 5, rows, columns, values, INDEX, INDEX, 0, 0)
    });
    let vector = |at| word(|to| cusparseCreateDnVec(to as *mut u8, 4, at, 0));
    let (of_x, of_y) = (vector(x), vector(y));
    let (two, less) = (2f32, -1f32);
    let (alpha, beta) = ((&raw const two).cast(), (&raw const less).cast());
    let (room, _) =
        room(&|to| cusparseSpMV_bufferSize(handle, 0, alpha, matrix, of_x, beta, of_y, 0, 0, to));
    let went = cusparseSpMV(handle, 0, alpha, matrix, of_x, beta, of_y, 0, 0, room);
    assert_eq!(went, 0);
    near(&here(y, 4), &[17., -1., 11., 63.], "a sparse product");
    assert_eq!(cusparseSetPointerMode(handle, 1), 0);
    let (alpha, beta) = (there(&[1.]), there(&[0.]));
    let (alpha, beta) = (alpha as *const u8, beta as *const u8);
    let went = cusparseSpMV(handle, 0, alpha, matrix, of_x, beta, of_y, 0, 0, room);
    assert_eq!(went, 0);
    near(
        &here(y, 4),
        &[9., 0., 6., 32.],
        "one with the device's numbers",
    );
    assert_eq!(cusparseDestroySpMat(matrix), 0);
    assert_eq!(cusparseDestroyDnVec(of_x), 0);
    assert_eq!(cusparseDestroyDnVec(of_y), 0);
    assert_eq!(cusparseDestroy(handle), 0);
}

/// A system of equations, and what a symmetric matrix is made of, which wants room on the host too.
unsafe fn solutions() {
    let handle = word(|to| cusolverDnCreate(to as *mut u8));
    // Column by column.
    let (matrix, result) = (
        there(&[2., 1., 1., 1., 3., 2., 1., 0., 0.]),
        there(&[4., 5., 6.]),
    );
    let mut size = 0i32;
    let to = (&raw mut size).cast();
    assert_eq!(cusolverDnSgetrf_bufferSize(handle, 3, 3, matrix, 3, to), 0);
    let work = word(|to| cudaMalloc(to, size as usize * 4));
    let pivots = word(|to| cudaMalloc(to, 12));
    let info = word(|to| cudaMalloc(to, 4));
    assert_eq!(
        cusolverDnSgetrf(handle, 3, 3, matrix, 3, work, pivots, info),
        0
    );
    assert_eq!(
        cusolverDnSgetrs(handle, 0, 3, 1, matrix, 3, pivots, result, 3, info),
        0
    );
    near(&here(result, 3), &[8., -1., -11.], "a system of equations");

    let params = word(|to| cusolverDnCreateParams(to as *mut u8));
    let mut chain = [0f32; 16];
    for at in 0..4 {
        chain[at * 5] = 2.;
        if at > 0 {
            chain[at * 5 - 1] = -1.;
            chain[at * 5 - 4] = -1.;
        }
    }
    let (matrix, found) = (there(&chain), there(&[0.; 4]));
    let (mut device, mut host) = (0usize, 0usize);
    let (to_device, to_host) = ((&raw mut device).cast(), (&raw mut host).cast());
    let asked = cusolverDnXsyevd_bufferSize(
        handle, params, 1, 0, 4, 0, matrix, 4, 0, found, 0, to_device, to_host,
    );
    assert_eq!(asked, 0);
    println!("room for it: {device} on the device and {host} on the host");
    let work = word(|to| cudaMalloc(to, device.max(1)));
    let mut own = vec![0u8; host.max(1)];
    let went = cusolverDnXsyevd(
        handle,
        params,
        1,
        0,
        4,
        0,
        matrix,
        4,
        0,
        found,
        0,
        work,
        device,
        own.as_mut_ptr(),
        host,
        info,
    );
    assert_eq!(went, 0);
    let want = [1f64, 2., 3., 4.].map(|k| 2. - 2. * (k * std::f64::consts::PI / 5.).cos());
    near(
        &here(found, 4),
        &want.map(|one| one as f32),
        "the values of a matrix",
    );
    assert_eq!(cusolverDnDestroyParams(params), 0);
    assert_eq!(cusolverDnDestroy(handle), 0);
}

#[test]
#[ignore = "it needs NVIDIA's GPU and driver"]
fn lfr8_a_device_that_is_full_says_so_and_goes_on() {
    apart("lfr8_a_device_that_is_full_says_so_and_goes_on", || {
        begin();
        // SAFETY: words to write, and memory of this test.
        unsafe {
            let (mut free, mut total) = (0usize, 0usize);
            let (to_free, to_total) = ((&raw mut free) as u64, (&raw mut total) as u64);
            assert_eq!(cudaMemGetInfo(to_free, to_total), 0);
            println!("{} of {} MiB are free", free >> 20, total >> 20);
            let mut none = 0u64;
            /// `cudaErrorMemoryAllocation`.
            const FULL: i32 = 2;
            // More than there is, also with the memory of the computer that the driver takes when its own
            // is full, as a program finds out that it has to give back what it kept.
            assert_eq!(cudaMalloc((&raw mut none) as u64, total * 64), FULL);
            let text = std::ffi::CStr::from_ptr(cudaGetErrorString(FULL).cast());
            println!("the runtime calls it: {}", text.to_string_lossy());
            assert_eq!(cudaGetLastError(), FULL);
            let memory = there(&[1., 2.]);
            assert_eq!(here(memory, 2), [1., 2.]);
            // A device that this computer has not.
            let mut count = 0i32;
            assert_eq!(cudaGetDeviceCount((&raw mut count).cast()), 0);
            println!("{count} devices");
            assert_eq!(cudaSetDevice(count), 101);
            assert_eq!(cudaSetDevice(count - 1), 0);
            assert_eq!(cudaFree(memory), 0);
        }
    });
}
