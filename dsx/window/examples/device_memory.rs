//! What a Direct3D 11 device costs the process that has it on this Windows computer, for the ways to make
//! one that the window manager could use. Run it in release mode:
//!
//!   cargo run --release -p dsx-window --example device_memory
//!
//! The window manager has one device, on which it makes the textures that the renderer copies the frames of
//! the task windows into, and copies them on to the windows. Each way is tried in a process of its own, a few
//! times in turn: the driver's library, the device, three textures the size of windows with some hundred copies
//! between them, and the device let go of again. Each number is the process's private commit in MiB after
//! that, with its private memory in RAM behind the slash. The last columns are the threads there were with the
//! device, how long it took to make it, and how long a copy took, with the wait for the GPU.
//!
//! The second table is of the app's name in a title bar, which an app window's program draws into memory with
//! Direct2D, each time with a target of its own: with the kind of target it asks for now, for which Direct2D
//! makes a Direct3D device where there is a GPU, and with one that the processor draws. It says what the process
//! holds after the first and after more of them, how many libraries it has then and which of them are a GPU
//! driver's, and how long each took.
//!
//! Last it compares the pictures of both kinds at 100, 150 and 200%, of names in Latin letters, in Korean, with
//! an emoji and of one that is cut: the largest difference of a pixel, of 255, and how many pixels differ, as
//! coverage and as the text looks on a light and on a dark title bar. With the name of a folder behind `look`
//! it writes each pair there, one above the other, in both title bars.
//!
//!   cargo run --release -p dsx-window --example device_memory -- look <folder>

#[cfg(not(windows))]
fn main() {
    eprintln!("this measures a Direct3D device on Windows");
}

#[cfg(windows)]
fn main() {
    windows_only::main()
}

#[cfg(windows)]
mod windows_only {
    use std::process::Command;
    use std::time::{Duration, Instant};
    use windows::core::{Interface, Result};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
        D3D_FEATURE_LEVEL_10_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
        D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED,
        D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice3;
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    const TIMES: usize = 3;
    const COPIES: usize = 300;
    /// The name of each way, its driver, its flags beside those the window manager asks for, and the highest
    /// features it asks for.
    const WAYS: [(
        &str,
        D3D_DRIVER_TYPE,
        D3D11_CREATE_DEVICE_FLAG,
        Option<D3D_FEATURE_LEVEL>,
    ); 5] = [
        (
            "as now",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
        ),
        (
            "no threads of the driver's",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            None,
        ),
        (
            "features 10.0",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_FLAG(0),
            Some(D3D_FEATURE_LEVEL_10_0),
        ),
        (
            "both",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            Some(D3D_FEATURE_LEVEL_10_0),
        ),
        (
            "drawn by the processor",
            D3D_DRIVER_TYPE_WARP,
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
        ),
    ];

    pub fn main() {
        if let Some(way) = std::env::args().nth(1) {
            match way.as_str() {
                "title" => return titles::one(),
                "look" => return titles::compare(std::env::args().nth(2).as_deref()),
                _ => {}
            }
            let way = way.parse::<usize>().expect("which way");
            return match one(way) {
                Ok(line) => println!("{line}"),
                Err(why) => println!("{:28} {why}", WAYS[way].0),
            };
        }
        println!(
            "{:28} {:>11} {:>11} {:>11} {:>11} {:>7} {:>8} {:>8}",
            "MiB: commit / in RAM",
            "before",
            "device",
            "copies",
            "let go",
            "threads",
            "make ms",
            "copy us"
        );
        let me = std::env::current_exe().expect("this program");
        for _ in 0..TIMES {
            for (way, (name, ..)) in WAYS.iter().enumerate() {
                let told = Command::new(&me).arg(way.to_string()).output();
                let told = told.expect("this program starts");
                print!("{}", String::from_utf8_lossy(&told.stdout));
                if !told.status.success() {
                    println!("{name:28} ended with {}", told.status);
                }
            }
        }
        titles::all(&me);
    }

    /// An app's name as a title bar has it.
    mod titles {
        use super::{memory, settle, shown, TIMES};
        use std::path::Path;
        use std::process::Command;
        use std::time::Instant;
        use windows::core::{w, Result, PCWSTR};
        use windows::Win32::Foundation::{HMODULE, RECT};
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
        };
        use windows::Win32::Graphics::Direct2D::{
            D2D1CreateFactory, ID2D1Factory, D2D1_DRAW_TEXT_OPTIONS_NONE,
            D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
            D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE,
            D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
        };
        use windows::Win32::Graphics::DirectWrite::{
            DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
            DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TRIMMING,
            DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
            BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HDC,
        };
        use windows_sys::Win32::System::ProcessStatus::{
            K32EnumProcessModules, K32GetModuleFileNameExW,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        const KINDS: [(&str, D2D1_RENDER_TARGET_TYPE); 2] = [
            ("title, as now", D2D1_RENDER_TARGET_TYPE_DEFAULT),
            ("title, by the processor", D2D1_RENDER_TARGET_TYPE_SOFTWARE),
        ];
        const SIZE: (usize, usize) = (480, 46);
        /// The first face that a title bar looks for.
        const FACE: PCWSTR = w!("Segoe UI Variable Small");
        const MORE: usize = 20;

        pub fn all(me: &Path) {
            println!(
                "\n{:28} {:>11} {:>11} {:>11} {:>9} {:>8} {:>8}",
                "MiB: commit / in RAM", "before", "one", "more", "libraries", "first ms", "next ms"
            );
            for _ in 0..TIMES {
                for (kind, (name, _)) in KINDS.iter().enumerate() {
                    let told = Command::new(me).args(["title", &kind.to_string()]).output();
                    let told = told.expect("this program starts");
                    print!("{}", String::from_utf8_lossy(&told.stdout));
                    if !told.status.success() {
                        println!("{name:28} ended with {}", told.status);
                    }
                }
            }
            compare(None);
        }

        /// The names, each with what it is for.
        const NAMES: [(&str, &str); 4] = [
            ("latin", "Calculator, Files & Settings 0123"),
            ("korean", "계산기와 시계, 설정"),
            (
                "emoji",
                "Chat \u{1F600}\u{2764}\u{FE0F} \u{1F1F0}\u{1F1F7} 대화",
            ),
            (
                "cut",
                "A name that is far too long for the room that the title bar leaves for it",
            ),
        ];
        /// The colors of the text and of the title bar under it.
        const BARS: [(&str, [u8; 3], [u8; 3]); 2] = [
            ("light", [0x1A, 0x1A, 0x1A], [0xF3, 0xF3, 0xF3]),
            ("dark", [0xFF, 0xFF, 0xFF], [0x20, 0x20, 0x20]),
        ];

        /// `coverage` of the text's color over the bar's.
        fn over(coverage: u8, text: u8, bar: u8) -> u8 {
            let (coverage, text, bar) = (coverage as u32, text as u32, bar as u32);
            ((text * coverage + bar * (255 - coverage) + 127) / 255) as u8
        }

        /// The largest difference of two pictures, and how many of their pixels differ.
        fn apart(one: &[u8], other: &[u8]) -> String {
            let apart = one.iter().zip(other).map(|(a, b)| a.abs_diff(*b));
            let most = apart.clone().max().unwrap_or(0);
            let count = apart.filter(|&by| by != 0).count();
            format!("{most} in {count}")
        }

        pub fn compare(folder: Option<&str>) {
            println!(
                "\n{:8} {:>6} {:>8} {:>16} {:>16} {:>16}",
                "name", "scale", "inked", "coverage", "light", "dark"
            );
            for (name, text) in NAMES {
                for scale in [100, 150, 200] {
                    // The name's height at 100%, and a title bar's.
                    let (px, size) = (12 * scale / 100, (260 * scale / 100, 31 * scale / 100));
                    let drawn = KINDS.map(|(_, kind)| draw(kind, text, px as f32, size));
                    let [gpu, processor] = drawn.map(|drawn| drawn.expect("a title"));
                    let on = |mask: &[u8], bar: usize| -> Vec<u8> {
                        let (_, text, under) = BARS[bar];
                        (mask.iter())
                            .map(|&at| over(at, text[0], under[0]))
                            .collect()
                    };
                    println!(
                        "{name:8} {scale:>5}% {:>8} {:>16} {:>16} {:>16}",
                        gpu.iter().filter(|&&at| at != 0).count(),
                        apart(&gpu, &processor),
                        apart(&on(&gpu, 0), &on(&processor, 0)),
                        apart(&on(&gpu, 1), &on(&processor, 1)),
                    );
                    if let Some(folder) = folder {
                        for (bar, (tone, ..)) in BARS.iter().enumerate() {
                            let rows = [on(&gpu, bar), on(&processor, bar)].concat();
                            let file = Path::new(folder).join(format!("{name}-{scale}-{tone}.pgm"));
                            let mut bytes =
                                format!("P5 {} {} 255\n", size.0, 2 * size.1).into_bytes();
                            bytes.extend(rows);
                            std::fs::write(&file, bytes).expect("the picture is written");
                        }
                    }
                }
            }
        }

        pub fn one() {
            let kind = std::env::args().nth(2).and_then(|kind| kind.parse().ok());
            let (name, kind) = KINDS[kind.unwrap_or(0usize)];
            let before = memory();
            let began = Instant::now();
            draw(kind, NAMES[0].1, 18.0, SIZE).expect("a title");
            let first = began.elapsed();
            settle();
            let with_one = memory();
            let began = Instant::now();
            for more in 0..MORE {
                // As when a window's width changes.
                let size = (SIZE.0 + more, SIZE.1);
                draw(kind, NAMES[more % 2].1, 18.0, size).expect("a title");
            }
            let next = began.elapsed() / MORE as u32;
            settle();
            println!(
                "{name:28} {:>11} {:>11} {:>11} {:>9} {:>8.1} {:>8.1}  {}",
                shown(before),
                shown(with_one),
                shown(memory()),
                libraries(),
                first.as_secs_f64() * 1e3,
                next.as_secs_f64() * 1e3,
                drivers().join(" ")
            );
        }

        /// The names of the libraries that are a GPU driver's, as those lie in Windows' store of drivers.
        fn drivers() -> Vec<String> {
            let (all, count) = modules();
            (all[..count].iter())
                .filter_map(|&module| {
                    let mut path = [0; 512];
                    // SAFETY: the library is this process's, and the path has as many units as said.
                    let len = unsafe {
                        K32GetModuleFileNameExW(
                            GetCurrentProcess(),
                            module.0,
                            path.as_mut_ptr(),
                            512,
                        )
                    };
                    let path = String::from_utf16_lossy(&path[..len as usize]);
                    let its = path.to_ascii_lowercase().contains("driverstore");
                    its.then(|| path.rsplit('\\').next().unwrap_or_default().to_string())
                })
                .collect()
        }

        fn libraries() -> usize {
            modules().1
        }

        fn modules() -> ([HMODULE; 512], usize) {
            let mut all = [HMODULE::default(); 512];
            let mut needed = 0;
            // SAFETY: the call writes as many handles as the length says at most, and how many bytes
            // there are.
            let told = unsafe {
                K32EnumProcessModules(
                    GetCurrentProcess(),
                    all.as_mut_ptr().cast(),
                    size_of_val(&all) as u32,
                    &mut needed,
                )
            };
            assert_ne!(told, 0);
            (all, (needed as usize / size_of::<HMODULE>()).min(all.len()))
        }

        /// The coverage of each of `size` pixels of `text`, `px` pixels to the em, as the title bar takes it.
        fn draw(
            kind: D2D1_RENDER_TARGET_TYPE,
            text: &str,
            px: f32,
            size: (usize, usize),
        ) -> Result<Vec<u8>> {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size.0 as i32,
                    biHeight: -(size.1 as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            // SAFETY: the DC and the bitmap are this call's own, and the bitmap has as many bytes as are
            // read once Direct2D is done with it.
            unsafe {
                let dc = CreateCompatibleDC(None);
                let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
                let old = SelectObject(dc, bitmap.into());
                let done = draw_into(dc, kind, text, px, size);
                let _ = GdiFlush();
                let bytes = std::slice::from_raw_parts(bits.cast::<u8>(), size.0 * size.1 * 4);
                let covered = (bytes.chunks_exact(4))
                    .map(|pixel| pixel[0].max(pixel[1]).max(pixel[2]))
                    .collect();
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                done.map(|()| covered)
            }
        }

        /// # Safety
        ///
        /// `dc` has a bitmap of `size`.
        unsafe fn draw_into(
            dc: HDC,
            kind: D2D1_RENDER_TARGET_TYPE,
            text: &str,
            px: f32,
            size: (usize, usize),
        ) -> Result<()> {
            // SAFETY: plain calls of objects made here, with values that live across each.
            unsafe {
                let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                let format = write.CreateTextFormat(
                    FACE,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    px,
                    w!("en-us"),
                )?;
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                format.SetTrimming(&trimming, &write.CreateEllipsisTrimmingSign(&format)?)?;
                let text: Vec<u16> = text.encode_utf16().collect();
                let layout =
                    write.CreateTextLayout(&text, &format, size.0 as f32, size.1 as f32)?;
                let factory: ID2D1Factory =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                let target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: kind,
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    usage: D2D1_RENDER_TARGET_USAGE_NONE,
                    minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
                })?;
                let whole = RECT {
                    right: size.0 as i32,
                    bottom: size.1 as i32,
                    ..Default::default()
                };
                target.BindDC(dc, &whole)?;
                let white = D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                };
                let brush = target.CreateSolidColorBrush(&white, None)?;
                target.BeginDraw();
                target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                target.Clear(Some(&D2D1_COLOR_F::default()));
                target.DrawTextLayout(
                    windows_numerics::Vector2 { X: 0.0, Y: 0.0 },
                    &layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                target.EndDraw(None, None)
            }
        }
    }

    /// What [`memory`] says, in MiB.
    fn shown((commit, private): (u64, u64)) -> String {
        format!("{:.1}/{:.1}", commit as f64 / MIB, private as f64 / MIB)
    }

    fn one(way: usize) -> Result<String> {
        let (name, driver, flags, features) = WAYS[way];
        let before = memory();
        let began = Instant::now();
        let (device, context) = make(driver, flags, features)?;
        let took = began.elapsed();
        settle();
        let with_device = memory();
        let textures = (0..3)
            .map(|_| texture(&device, 1280, 1792))
            .collect::<Result<Vec<_>>>()?;
        let began = Instant::now();
        for copy in 0..COPIES {
            // SAFETY: both textures are of this device and of one size.
            unsafe {
                context.CopyResource(&textures[(copy + 1) % 3], &textures[copy % 3]);
                context.Flush();
            }
            finish(&device, &context)?;
        }
        let copied = began.elapsed() / COPIES as u32;
        settle();
        let (with_copies, threads) = (memory(), threads());
        drop(textures);
        // SAFETY: plain calls of a live device and its context.
        unsafe {
            context.ClearState();
            context.Flush();
            device.cast::<IDXGIDevice3>()?.Trim();
        }
        drop((context, device));
        settle();
        Ok(format!(
            "{name:28} {:>11} {:>11} {:>11} {:>11} {threads:>7} {:>8.1} {:>8.0}",
            shown(before),
            shown(with_device),
            shown(with_copies),
            shown(memory()),
            took.as_secs_f64() * 1e3,
            copied.as_secs_f64() * 1e6,
        ))
    }

    fn make(
        driver: D3D_DRIVER_TYPE,
        flags: D3D11_CREATE_DEVICE_FLAG,
        features: Option<D3D_FEATURE_LEVEL>,
    ) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut device, mut context) = (None, None);
        // SAFETY: every out pointer is a local.
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | flags,
                features.as_ref().map(std::slice::from_ref),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        Ok((device.expect("a device"), context.expect("its context")))
    }

    /// A texture as a task window's frames arrive in.
    fn texture(device: &ID3D11Device, width: u32, height: u32) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
                as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: the description lives across the call, and the out pointer is a local.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        Ok(texture.expect("a texture"))
    }

    /// Returns once the GPU did what the context was given.
    fn finish(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<()> {
        let asks = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            ..Default::default()
        };
        let mut query: Option<ID3D11Query> = None;
        // SAFETY: the description lives across the call, and the out pointer is a local.
        unsafe { device.CreateQuery(&asks, Some(&mut query))? };
        let query = query.expect("a query");
        // SAFETY: plain calls of a live context with a query of its device. No data is asked for: it
        // says with its code whether the GPU is there yet.
        unsafe {
            context.End(&query);
            while (Interface::vtable(context).GetData)(
                Interface::as_raw(context),
                Interface::as_raw(&query),
                std::ptr::null_mut(),
                0,
                0,
            )
            .0 == 1
            {
                std::thread::yield_now();
            }
        }
        Ok(())
    }

    /// The driver's own threads do what they do after a device was made or let go of.
    fn settle() {
        std::thread::sleep(Duration::from_millis(700));
    }

    const MIB: f64 = (1 << 20) as f64;

    /// This process's private commit, and its private memory in RAM.
    fn memory() -> (u64, u64) {
        // SAFETY: zeros are a value of the counters, which the call fills, as long as it is told.
        unsafe {
            let mut told: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
            told.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
            let at = (&raw mut told).cast::<PROCESS_MEMORY_COUNTERS>();
            assert_ne!(K32GetProcessMemoryInfo(GetCurrentProcess(), at, told.cb), 0);
            (told.PrivateUsage as u64, told.PrivateWorkingSetSize as u64)
        }
    }

    fn threads() -> usize {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        };
        // SAFETY: the entry says how long it is, and the snapshot is closed once.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            assert_ne!(all, INVALID_HANDLE_VALUE);
            let mut one: THREADENTRY32 = std::mem::zeroed();
            one.dwSize = size_of::<THREADENTRY32>() as u32;
            let (mut count, mut more) = (0, Thread32First(all, &mut one));
            while more != 0 {
                count += usize::from(one.th32OwnerProcessID == std::process::id());
                more = Thread32Next(all, &mut one);
            }
            CloseHandle(all);
            count
        }
    }
}
