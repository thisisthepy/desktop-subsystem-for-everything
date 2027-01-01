//! What this Windows computer's Vulkan driver keeps of a process's memory for each device, and what of it the
//! process has back when the device goes. Run it in release mode:
//!
//!   cargo run --release -p dsx-hal --example driver_memory
//!
//! The graphics renderer makes a device for each device of a guest's process. This program makes devices as it
//! does, with nothing of the renderer's: whatever stays here after the devices went is the driver's, and what
//! stays in the renderer and not here is the renderer's own.
//!
//! Each way is tried in a process of its own, with a line for each step: the process's private commit and its
//! private memory in RAM, what the process's heap has and uses of the first, and how long the step took. The
//! ways differ in what the driver is given to allocate with (`VkAllocationCallbacks`): nothing, as now; calls that
//! count what it asks for; and a heap for each device that goes with it. A driver may ask for little of what it
//! takes that way.
//!
//! A device that nothing was submitted to has little yet. So each one's queue then runs command buffers, few and
//! many, and the pool they are from is reset, trimmed (`vkTrimCommandPool`) and destroyed, to see which of these
//! gives back what a device has more after it drew.
//!
//! The loader loads every driver of the computer, and the first device is used. The renderer has it load one
//! alone, as this program does with the path of that driver's file in `VK_DRIVER_FILES`.
//!
//! A driver may read all the pictures' programs it ever made for a program of this name as it starts. A copy
//! of this program with the renderer's name says what that costs:
//!
//!   copy target\release\examples\driver_memory.exe <folder>\dsa-gfx.exe

#[cfg(not(windows))]
fn main() {
    eprintln!("this measures a Vulkan driver on Windows");
}

#[cfg(windows)]
fn main() {
    windows_only::main()
}

#[cfg(windows)]
mod windows_only {
    use std::ffi::{c_char, c_void, CStr};
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Memory::{
        GetProcessHeap, HeapAlloc, HeapCompact, HeapCreate, HeapDestroy, HeapFree, HeapSummary,
        HEAP_SUMMARY,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    const DEVICES: usize = 4;
    const WAYS: [&str; 3] = [
        "nothing given, as now",
        "calls that count",
        "a heap for each device",
    ];

    pub fn main() {
        if let Some(way) = std::env::args().nth(1) {
            // SAFETY: the calls of the driver are given what the interface says, and what is made is
            // destroyed in order.
            return unsafe { one(way.parse().expect("which way")) };
        }
        let me = std::env::current_exe().expect("this program");
        for (way, name) in WAYS.iter().enumerate() {
            println!("{name}");
            println!(
                "  {:34} {:>14} {:>14} {:>8}",
                "MiB", "commit / RAM", "heap / used", "ms"
            );
            let told = Command::new(&me).arg(way.to_string()).output();
            let told = told.expect("this program starts");
            print!("{}", String::from_utf8_lossy(&told.stdout));
            if !told.status.success() {
                let why = String::from_utf8_lossy(&told.stderr).into_owned();
                println!("  ended with {}: {why}", told.status);
            }
        }
    }

    type Handle = usize;
    type Function = unsafe extern "system" fn() -> isize;
    type GetFunction = unsafe extern "system" fn(Handle, *const c_char) -> Option<Function>;

    const APPLICATION: u32 = 0;
    const INSTANCE: u32 = 1;
    const QUEUE: u32 = 2;
    const DEVICE: u32 = 3;
    const SUBMIT: u32 = 4;
    const MEMORY: u32 = 5;
    const SHADER: u32 = 16;
    const STAGE: u32 = 18;
    const COMPUTE_PIPELINE: u32 = 29;
    const LAYOUT: u32 = 30;
    const POOL: u32 = 39;
    const BUFFERS: u32 = 40;
    const BEGIN: u32 = 42;
    const COMPUTE: u32 = 0x20;
    /// What a program that draws gives a queue at a time, and a large one.
    const FEW: usize = 4;
    const MANY: usize = 64;
    /// How many times each command buffer binds its pipeline and runs it: as a frame of an app has them, and
    /// very many. What a buffer keeps grows with it.
    const SMALL: usize = 20;
    const LARGE: usize = 2000;
    /// How many pools of two buffers each device gets beside: gfxstream makes one for each window buffer.
    const POOLS: usize = 8;

    #[repr(C)]
    struct Application {
        kind: u32,
        next: *const c_void,
        name: *const c_char,
        version: u32,
        engine: *const c_char,
        engine_version: u32,
        api: u32,
    }

    #[repr(C)]
    struct MakeInstance {
        kind: u32,
        next: *const c_void,
        flags: u32,
        application: *const Application,
        layers: u32,
        layer_names: *const *const c_char,
        extensions: u32,
        extension_names: *const *const c_char,
    }

    #[repr(C)]
    struct MakeQueue {
        kind: u32,
        next: *const c_void,
        flags: u32,
        family: u32,
        count: u32,
        priorities: *const f32,
    }

    #[repr(C)]
    struct MakeDevice {
        kind: u32,
        next: *const c_void,
        flags: u32,
        queues: u32,
        queue: *const MakeQueue,
        layers: u32,
        layer_names: *const *const c_char,
        extensions: u32,
        extension_names: *const *const c_char,
        features: *const c_void,
    }

    #[repr(C)]
    struct MakeMemory {
        kind: u32,
        next: *const c_void,
        size: u64,
        type_index: u32,
    }

    #[repr(C)]
    struct MakeShader {
        kind: u32,
        next: *const c_void,
        flags: u32,
        size: usize,
        code: *const u32,
    }

    #[repr(C)]
    struct MakeLayout {
        kind: u32,
        next: *const c_void,
        flags: u32,
        sets: u32,
        set: *const Handle,
        ranges: u32,
        range: *const c_void,
    }

    #[repr(C)]
    struct Stage {
        kind: u32,
        next: *const c_void,
        flags: u32,
        stage: u32,
        module: Handle,
        name: *const c_char,
        specialized: *const c_void,
    }

    #[repr(C)]
    struct MakePipeline {
        kind: u32,
        next: *const c_void,
        flags: u32,
        stage: Stage,
        layout: Handle,
        base: Handle,
        base_index: i32,
    }

    #[repr(C)]
    struct MakePool {
        kind: u32,
        next: *const c_void,
        flags: u32,
        family: u32,
    }

    #[repr(C)]
    struct MakeBuffers {
        kind: u32,
        next: *const c_void,
        pool: Handle,
        level: u32,
        count: u32,
    }

    #[repr(C)]
    struct Begin {
        kind: u32,
        next: *const c_void,
        flags: u32,
        inherits: *const c_void,
    }

    #[repr(C)]
    struct Submit {
        kind: u32,
        next: *const c_void,
        waits: u32,
        wait: *const c_void,
        wait_stages: *const c_void,
        buffers: u32,
        buffer: *const Handle,
        signals: u32,
        signal: *const c_void,
    }

    /// What the driver allocates with, and where from.
    #[repr(C)]
    struct Callbacks {
        user: *mut c_void,
        allocate: unsafe extern "system" fn(*mut c_void, usize, usize, u32) -> *mut c_void,
        reallocate:
            unsafe extern "system" fn(*mut c_void, *mut c_void, usize, usize, u32) -> *mut c_void,
        free: unsafe extern "system" fn(*mut c_void, *mut c_void),
        allocated: *const c_void,
        freed: *const c_void,
    }

    /// What the driver has of [`Callbacks`] now, in bytes and in blocks.
    static BYTES: AtomicI64 = AtomicI64::new(0);
    static BLOCKS: AtomicI64 = AtomicI64::new(0);
    /// The most it had at once.
    static MOST: AtomicUsize = AtomicUsize::new(0);

    /// Before each block: where the heap's block begins, and how long the driver's is.
    type Head = [usize; 2];

    unsafe extern "system" fn allocate(
        heap: *mut c_void,
        size: usize,
        align: usize,
        _scope: u32,
    ) -> *mut c_void {
        if size == 0 {
            return null_mut();
        }
        // SAFETY: the heap lives as long as the device, and the block has room for the head before an
        // aligned beginning.
        unsafe {
            let align = align.max(size_of::<Head>());
            let whole = HeapAlloc(heap as HANDLE, 0, size + align + size_of::<Head>()) as usize;
            if whole == 0 {
                return null_mut();
            }
            let at = (whole + size_of::<Head>()).next_multiple_of(align);
            ((at - size_of::<Head>()) as *mut Head).write_unaligned([whole, size]);
            BLOCKS.fetch_add(1, Ordering::Relaxed);
            let now = BYTES.fetch_add(size as i64, Ordering::Relaxed) + size as i64;
            MOST.fetch_max(now as usize, Ordering::Relaxed);
            at as *mut c_void
        }
    }

    unsafe extern "system" fn free(heap: *mut c_void, at: *mut c_void) {
        if at.is_null() {
            return;
        }
        // SAFETY: the driver gives back what `allocate` gave it, once.
        unsafe {
            let [whole, size] = ((at as usize - size_of::<Head>()) as *const Head).read_unaligned();
            BLOCKS.fetch_sub(1, Ordering::Relaxed);
            BYTES.fetch_sub(size as i64, Ordering::Relaxed);
            HeapFree(heap as HANDLE, 0, whole as *const c_void);
        }
    }

    unsafe extern "system" fn reallocate(
        heap: *mut c_void,
        at: *mut c_void,
        size: usize,
        align: usize,
        scope: u32,
    ) -> *mut c_void {
        // SAFETY: as for the other two.
        unsafe {
            let new = allocate(heap, size, align, scope);
            if at.is_null() || (new.is_null() && size != 0) {
                return new;
            }
            if !new.is_null() {
                let old = ((at as usize - size_of::<Head>()) as *const Head).read_unaligned()[1];
                std::ptr::copy_nonoverlapping(at.cast::<u8>(), new.cast::<u8>(), old.min(size));
            }
            free(heap, at);
            new
        }
    }

    impl Callbacks {
        fn from(heap: HANDLE) -> Self {
            Self {
                user: heap.cast(),
                allocate,
                reallocate,
                free,
                allocated: null(),
                freed: null(),
            }
        }
    }

    fn ok(call: &str, code: isize) {
        assert_eq!(code as i32, 0, "{call} failed");
    }

    /// A compute shader that does nothing:
    /// `OpCapability Shader; OpMemoryModel; OpEntryPoint GLCompute %main "main"; OpExecutionMode LocalSize 1 1 1`.
    const NOTHING: &[u32] = &[
        0x0723_0203,
        0x0001_0000,
        0,
        5,
        0, //
        0x0002_0011,
        1, //
        0x0003_000E,
        0,
        1, //
        0x0005_000F,
        5,
        1,
        0x6E69_616D,
        0, //
        0x0006_0010,
        1,
        17,
        1,
        1,
        1, //
        0x0002_0013,
        2, //
        0x0003_0021,
        3,
        2, //
        0x0005_0036,
        2,
        1,
        0,
        3, //
        0x0002_00F8,
        4,           //
        0x0001_00FD, //
        0x0001_0038,
    ];

    struct Device {
        device: Handle,
        heap: HANDLE,
        callbacks: Option<Box<Callbacks>>,
        made: [Handle; 4],
        /// The pools its command buffers are from. The last one, 0 until it is made, gives the next ones.
        pools: Vec<Handle>,
    }

    impl Device {
        fn callbacks(&self) -> *const Callbacks {
            self.callbacks.as_deref().map_or(null(), |calls| calls)
        }
    }

    /// What is done with a pool of command buffers.
    #[derive(Clone, Copy, PartialEq)]
    enum Ends {
        Reset,
        Trimmed,
        Destroyed,
    }

    struct Vulkan {
        get: GetFunction,
        instance: Handle,
        physical: Handle,
        way: usize,
        device_function: GetFunction,
    }

    /// Calls the function of `$from` named `$name` as one that takes `$kind`.
    macro_rules! call {
        ($get:expr, $from:expr, $name:expr, ($($kind:ty),*), $($value:expr),*) => {{
            let found = $get($from, $name.as_ptr());
            let found = found.unwrap_or_else(|| panic!("the driver has no {:?}", $name));
            let found: unsafe extern "system" fn($($kind),*) -> isize = std::mem::transmute(found);
            found($($value),*)
        }};
    }

    unsafe fn one(way: usize) {
        // SAFETY: as the caller promises.
        unsafe {
            let step = |name: &str, began: Instant| {
                let took = began.elapsed();
                std::thread::sleep(Duration::from_millis(1500));
                say(name, took);
            };
            say("before", Duration::ZERO);
            let began = Instant::now();
            let name: Vec<u16> = "vulkan-1.dll\0".encode_utf16().collect();
            let library = LoadLibraryW(name.as_ptr());
            assert!(!library.is_null(), "this computer has no Vulkan");
            let get = GetProcAddress(library, c"vkGetInstanceProcAddr".as_ptr().cast());
            let get: GetFunction = std::mem::transmute(get.expect("the loader's first function"));
            let instance = make_instance(get);
            step("one instance", began);

            let mut count = 1u32;
            let mut physical = 0;
            let found = call!(
                get,
                instance,
                c"vkEnumeratePhysicalDevices",
                (Handle, *mut u32, *mut Handle),
                instance,
                &mut count,
                &mut physical
            ) as i32;
            assert!(found >= 0 && count == 1, "no device: {found}");
            // Its name is 256 bytes from byte 20 of what the driver says of it, which has 824.
            let mut told = [0u64; 128];
            call!(
                get,
                instance,
                c"vkGetPhysicalDeviceProperties",
                (Handle, *mut u64),
                physical,
                told.as_mut_ptr()
            );
            let name = CStr::from_ptr(told.as_ptr().cast::<c_char>().add(20));
            println!("  on {}", name.to_string_lossy());
            let device_function = get(instance, c"vkGetDeviceProcAddr".as_ptr());
            let vulkan = Vulkan {
                get,
                instance,
                physical,
                way,
                device_function: std::mem::transmute::<Function, GetFunction>(
                    device_function.expect("the devices' functions"),
                ),
            };
            for round in 1..=2 {
                let mut devices = Vec::new();
                for number in 1..=DEVICES {
                    let began = Instant::now();
                    devices.push(vulkan.make_device());
                    step(&format!("round {round}: {number} devices"), began);
                }
                let began = Instant::now();
                devices
                    .iter_mut()
                    .for_each(|device| vulkan.use_device(device));
                step(&format!("round {round}: each with a pipeline"), began);
                let began = Instant::now();
                for device in &mut devices {
                    for _ in 0..POOLS {
                        device.pools.push(0);
                        vulkan.submits(device, 2, 1);
                    }
                }
                step(&format!("round {round}: {POOLS} pools of 2 each"), began);
                for (count, runs) in [(FEW, SMALL), (MANY, SMALL), (FEW, LARGE), (MANY, LARGE)] {
                    let began = Instant::now();
                    (devices.iter_mut()).for_each(|device| vulkan.submits(device, count, runs));
                    step(&format!("round {round}: {count} ran {runs} each"), began);
                }
                for (name, ends) in [
                    ("reset", Ends::Reset),
                    ("trimmed", Ends::Trimmed),
                    ("destroyed", Ends::Destroyed),
                ] {
                    let began = Instant::now();
                    (devices.iter_mut()).for_each(|device| vulkan.ends_pool(device, ends));
                    step(&format!("round {round}: the pools {name}"), began);
                }
                for left in (0..DEVICES).rev() {
                    let began = Instant::now();
                    vulkan.destroy(devices.pop().expect("a device"));
                    step(&format!("round {round}: {left} devices left"), began);
                }
                let began = Instant::now();
                HeapCompact(GetProcessHeap(), 0);
                step(&format!("round {round}: the heap compacted"), began);
            }
            // As the renderer has one instance for each process of the guest's.
            let began = Instant::now();
            let more: Vec<Handle> = (0..DEVICES).map(|_| make_instance(get)).collect();
            step("4 more instances", began);
            let began = Instant::now();
            for instance in more {
                call!(
                    get,
                    instance,
                    c"vkDestroyInstance",
                    (Handle, *const c_void),
                    instance,
                    null()
                );
            }
            step("those went", began);
            let began = Instant::now();
            call!(
                get,
                instance,
                c"vkDestroyInstance",
                (Handle, *const c_void),
                instance,
                null()
            );
            step("no instance", began);
        }
    }

    unsafe fn make_instance(get: GetFunction) -> Handle {
        let application = Application {
            kind: APPLICATION,
            next: null(),
            name: c"driver_memory".as_ptr(),
            version: 1,
            engine: c"ANGLE".as_ptr(),
            engine_version: 1,
            api: 1 << 22 | 3 << 12,
        };
        let make = MakeInstance {
            kind: INSTANCE,
            next: null(),
            flags: 0,
            application: &application,
            layers: 0,
            layer_names: null(),
            extensions: 0,
            extension_names: null(),
        };
        let mut instance = 0;
        // SAFETY: the structures live across the call.
        unsafe {
            let code = call!(
                get,
                0,
                c"vkCreateInstance",
                (*const MakeInstance, *const c_void, *mut Handle),
                &make,
                null(),
                &mut instance
            );
            ok("vkCreateInstance", code);
        }
        instance
    }

    impl Vulkan {
        unsafe fn make_device(&self) -> Device {
            // SAFETY: the structures live across the calls. A heap of its own has a lock.
            unsafe {
                let heap = match self.way {
                    0 => null_mut(),
                    1 => GetProcessHeap(),
                    _ => HeapCreate(0, 0, 0),
                };
                let callbacks = (self.way != 0).then(|| Box::new(Callbacks::from(heap)));
                let priority = 1.0f32;
                let queue = MakeQueue {
                    kind: QUEUE,
                    next: null(),
                    flags: 0,
                    family: 0,
                    count: 1,
                    priorities: &priority,
                };
                // Those that the renderer asks for on any computer that has them.
                let extensions: [*const c_char; 1] = [c"VK_KHR_external_memory_win32".as_ptr()];
                let make = MakeDevice {
                    kind: DEVICE,
                    next: null(),
                    flags: 0,
                    queues: 1,
                    queue: &queue,
                    layers: 0,
                    layer_names: null(),
                    extensions: extensions.len() as u32,
                    extension_names: extensions.as_ptr(),
                    features: null(),
                };
                let mut made = Device {
                    device: 0,
                    heap,
                    callbacks,
                    made: [0; 4],
                    pools: Vec::new(),
                };
                let code = call!(
                    self.get,
                    self.instance,
                    c"vkCreateDevice",
                    (Handle, *const MakeDevice, *const Callbacks, *mut Handle),
                    self.physical,
                    &make,
                    made.callbacks(),
                    &mut made.device
                );
                ok("vkCreateDevice", code);
                made
            }
        }

        /// A little memory and a pipeline, for which the driver's compiler runs.
        unsafe fn use_device(&self, made: &mut Device) {
            let (get, device, calls) = (self.device_function, made.device, made.callbacks());
            // SAFETY: the structures live across the calls.
            unsafe {
                let memory = MakeMemory {
                    kind: MEMORY,
                    next: null(),
                    size: 1 << 20,
                    type_index: 0,
                };
                let shader = MakeShader {
                    kind: SHADER,
                    next: null(),
                    flags: 0,
                    size: size_of_val(NOTHING),
                    code: NOTHING.as_ptr(),
                };
                let layout = MakeLayout {
                    kind: LAYOUT,
                    next: null(),
                    flags: 0,
                    sets: 0,
                    set: null(),
                    ranges: 0,
                    range: null(),
                };
                let [at, module, laid, pipeline] = &mut made.made;
                let code = call!(
                    get,
                    device,
                    c"vkAllocateMemory",
                    (Handle, *const MakeMemory, *const Callbacks, *mut Handle),
                    device,
                    &memory,
                    calls,
                    at
                );
                ok("vkAllocateMemory", code);
                let code = call!(
                    get,
                    device,
                    c"vkCreateShaderModule",
                    (Handle, *const MakeShader, *const Callbacks, *mut Handle),
                    device,
                    &shader,
                    calls,
                    module
                );
                ok("vkCreateShaderModule", code);
                let code = call!(
                    get,
                    device,
                    c"vkCreatePipelineLayout",
                    (Handle, *const MakeLayout, *const Callbacks, *mut Handle),
                    device,
                    &layout,
                    calls,
                    laid
                );
                ok("vkCreatePipelineLayout", code);
                let make = MakePipeline {
                    kind: COMPUTE_PIPELINE,
                    next: null(),
                    flags: 0,
                    stage: Stage {
                        kind: STAGE,
                        next: null(),
                        flags: 0,
                        stage: COMPUTE,
                        module: *module,
                        name: c"main".as_ptr(),
                        specialized: null(),
                    },
                    layout: *laid,
                    base: 0,
                    base_index: -1,
                };
                let code = call!(
                    get,
                    device,
                    c"vkCreateComputePipelines",
                    (
                        Handle,
                        Handle,
                        u32,
                        *const MakePipeline,
                        *const Callbacks,
                        *mut Handle
                    ),
                    device,
                    0,
                    1,
                    &make,
                    calls,
                    pipeline
                );
                ok("vkCreateComputePipelines", code);
            }
        }

        /// Runs `count` command buffers that run the pipeline `runs` times each on the device's queue, from a pool that stays, and waits for them.
        unsafe fn submits(&self, made: &mut Device, count: usize, runs: usize) {
            let (get, device, calls) = (self.device_function, made.device, made.callbacks());
            // SAFETY: the structures live across the calls, and the queue is done before this returns.
            unsafe {
                if made.pools.last().is_none_or(|&pool| pool == 0) {
                    made.pools.pop();
                    let mut pool = 0;
                    // Each buffer may be begun again, as those of the guest's programs.
                    let make = MakePool {
                        kind: POOL,
                        next: null(),
                        flags: 2,
                        family: 0,
                    };
                    let code = call!(
                        get,
                        device,
                        c"vkCreateCommandPool",
                        (Handle, *const MakePool, *const Callbacks, *mut Handle),
                        device,
                        &make,
                        calls,
                        &mut pool
                    );
                    ok("vkCreateCommandPool", code);
                    made.pools.push(pool);
                }
                let make = MakeBuffers {
                    kind: BUFFERS,
                    next: null(),
                    pool: made.pools[made.pools.len() - 1],
                    level: 0,
                    count: count as u32,
                };
                let mut buffers = vec![0; count];
                let code = call!(
                    get,
                    device,
                    c"vkAllocateCommandBuffers",
                    (Handle, *const MakeBuffers, *mut Handle),
                    device,
                    &make,
                    buffers.as_mut_ptr()
                );
                ok("vkAllocateCommandBuffers", code);
                for &buffer in &buffers {
                    let begin = Begin {
                        kind: BEGIN,
                        next: null(),
                        flags: 0,
                        inherits: null(),
                    };
                    let code = call!(
                        get,
                        device,
                        c"vkBeginCommandBuffer",
                        (Handle, *const Begin),
                        buffer,
                        &begin
                    );
                    ok("vkBeginCommandBuffer", code);
                    for _ in 0..runs {
                        call!(
                            get,
                            device,
                            c"vkCmdBindPipeline",
                            (Handle, u32, Handle),
                            buffer,
                            1,
                            made.made[3]
                        );
                        call!(
                            get,
                            device,
                            c"vkCmdDispatch",
                            (Handle, u32, u32, u32),
                            buffer,
                            1,
                            1,
                            1
                        );
                    }
                    let code = call!(get, device, c"vkEndCommandBuffer", (Handle), buffer);
                    ok("vkEndCommandBuffer", code);
                }
                let mut queue = 0;
                call!(
                    get,
                    device,
                    c"vkGetDeviceQueue",
                    (Handle, u32, u32, *mut Handle),
                    device,
                    0,
                    0,
                    &mut queue
                );
                let submit = Submit {
                    kind: SUBMIT,
                    next: null(),
                    waits: 0,
                    wait: null(),
                    wait_stages: null(),
                    buffers: count as u32,
                    buffer: buffers.as_ptr(),
                    signals: 0,
                    signal: null(),
                };
                let code = call!(
                    get,
                    device,
                    c"vkQueueSubmit",
                    (Handle, u32, *const Submit, Handle),
                    queue,
                    1,
                    &submit,
                    0
                );
                ok("vkQueueSubmit", code);
                let code = call!(get, device, c"vkQueueWaitIdle", (Handle), queue);
                ok("vkQueueWaitIdle", code);
            }
        }

        /// Has the driver take back what the device's command buffers grew to, one way or another.
        unsafe fn ends_pool(&self, made: &mut Device, ends: Ends) {
            let (get, device, calls) = (self.device_function, made.device, made.callbacks());
            // SAFETY: the queue is done with every buffer of the pool.
            unsafe {
                for &pool in &made.pools {
                    match ends {
                        // The pool keeps what it has for the next buffers.
                        Ends::Reset => {
                            let code = call!(
                                get,
                                device,
                                c"vkResetCommandPool",
                                (Handle, Handle, u32),
                                device,
                                pool,
                                0
                            );
                            ok("vkResetCommandPool", code);
                        }
                        Ends::Trimmed => {
                            call!(
                                get,
                                device,
                                c"vkTrimCommandPool",
                                (Handle, Handle, u32),
                                device,
                                pool,
                                0
                            );
                        }
                        Ends::Destroyed => {
                            call!(
                                get,
                                device,
                                c"vkDestroyCommandPool",
                                (Handle, Handle, *const Callbacks),
                                device,
                                pool,
                                calls
                            );
                        }
                    }
                }
            }
            if ends == Ends::Destroyed {
                made.pools.clear();
            }
        }

        unsafe fn destroy(&self, made: Device) {
            let (get, device, calls) = (self.device_function, made.device, made.callbacks());
            let names: [&CStr; 4] = [
                c"vkFreeMemory",
                c"vkDestroyShaderModule",
                c"vkDestroyPipelineLayout",
                c"vkDestroyPipeline",
            ];
            // SAFETY: each was made on the device, and the device goes last. Its heap goes after it.
            unsafe {
                for (name, one) in names.into_iter().zip(made.made).rev() {
                    call!(
                        get,
                        device,
                        name,
                        (Handle, Handle, *const Callbacks),
                        device,
                        one,
                        calls
                    );
                }
                call!(
                    get,
                    device,
                    c"vkDestroyDevice",
                    (Handle, *const Callbacks),
                    device,
                    calls
                );
                if self.way == 2 {
                    HeapDestroy(made.heap);
                }
            }
        }
    }

    fn say(name: &str, took: Duration) {
        const MIB: f64 = (1 << 20) as f64;
        // SAFETY: zeros are a value of both structures, which the calls fill, as long as they are told.
        let (commit, private, has, uses) = unsafe {
            let mut told: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
            told.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
            let at = (&raw mut told).cast::<PROCESS_MEMORY_COUNTERS>();
            assert_ne!(K32GetProcessMemoryInfo(GetCurrentProcess(), at, told.cb), 0);
            let mut heap: HEAP_SUMMARY = std::mem::zeroed();
            heap.cb = size_of::<HEAP_SUMMARY>() as u32;
            HeapSummary(GetProcessHeap(), 0, &mut heap);
            (
                told.PrivateUsage as f64 / MIB,
                told.PrivateWorkingSetSize as f64 / MIB,
                heap.cbCommitted as f64 / MIB,
                heap.cbAllocated as f64 / MIB,
            )
        };
        let asked = match BLOCKS.load(Ordering::Relaxed) {
            0 if MOST.load(Ordering::Relaxed) == 0 => String::new(),
            blocks => format!(
                "  asked for {:.2} in {blocks}, {:.2} at most",
                BYTES.load(Ordering::Relaxed) as f64 / MIB,
                MOST.load(Ordering::Relaxed) as f64 / MIB
            ),
        };
        println!(
            "  {name:34} {:>14} {:>14} {:>8.1}{asked}",
            format!("{commit:.1}/{private:.1}"),
            format!("{has:.1}/{uses:.1}"),
            took.as_secs_f64() * 1e3
        );
    }
}
