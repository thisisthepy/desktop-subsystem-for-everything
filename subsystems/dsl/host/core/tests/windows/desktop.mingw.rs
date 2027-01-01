//! The desktop of the user who runs the test, on Windows.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant, SystemTime};

use dsl_host_core::layout;
use dsl_host_core::windows::names::WINDOW_NAMES;
use dsx_window::compositor::occlusion::hidden_task_windows;
use dsx_window::compositor::window_marks::{read_time, task_windows_of, MarksChanged};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Foundation::{FILETIME, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, SRCCOPY,
};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClientRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, WM_CLOSE,
};

use super::{open, shell, Shell, Start, SHOWN};

/// The desktop, which is there already.
pub struct Desktop;

impl Desktop {
    pub fn begin() -> Desktop {
        Desktop
    }

    /// The windows of the apps.
    pub fn windows(&self) -> Vec<isize> {
        let all = task_windows_of(&WINDOW_NAMES).into_iter();
        all.map(|(hwnd, _)| hwnd).collect()
    }

    /// Waits until `count` windows show what their apps drew, and gives them.
    pub fn shown(&self, count: usize) -> Vec<isize> {
        shown(count)
    }

    pub fn title(&self, hwnd: isize) -> String {
        let mut title = [0; 64];
        // SAFETY: a window of the desktop, and room for the count the call is given.
        let length = unsafe {
            assert_ne!(IsWindowVisible(hwnd as _), 0, "the window is not visible");
            GetWindowTextW(hwnd as _, title.as_mut_ptr(), title.len() as i32)
        };
        String::from_utf16_lossy(&title[..length as usize])
    }

    /// Closes the windows and waits until nothing of them runs on the host.
    pub fn close(&self, windows: &[isize]) {
        close(windows);
    }

    /// The title bar was known before the first window opened.
    pub fn has_a_size_from_the_start(&self, shell: &Shell) {
        let log = std::fs::read(layout::windows_log(&shell.state)).unwrap_or_default();
        let log = String::from_utf8_lossy(&log).into_owned();
        assert!(
            !log.contains("the app drew a frame of another size"),
            "{log}"
        );
    }

    /// Each app has a program of its own, so one that hangs takes no other's window with it.
    pub fn has_a_program_for_each(&self, windows: &[isize]) {
        let mut programs: Vec<u32> = windows.iter().map(|hwnd| process_of(*hwnd).0).collect();
        programs.sort_unstable();
        programs.dedup();
        assert_eq!(programs.len(), windows.len());
    }

    /// What was started for the windows that are open, and when.
    pub fn starts(&self) -> Vec<(&'static str, SystemTime)> {
        let manager = Some(window_manager()).filter(|hwnd| *hwnd != 0);
        let manager = manager
            .and_then(started)
            .map(|at| ("the window manager", at));
        let windows = self.windows().into_iter().filter_map(started);
        let windows = windows.map(|at| ("the program of a window", at));
        manager.into_iter().chain(windows).collect()
    }

    /// Says at the test's end what the windows' programs said.
    pub fn log<'a>(&self, shell: &'a Shell) -> Log<'a> {
        Log(shell)
    }
}

/// The process that has the window `hwnd`, by its number, and held.
fn process_of(hwnd: isize) -> (u32, OwnedHandle) {
    let mut process = 0;
    // SAFETY: writes the local; the handle is this test's own.
    unsafe {
        GetWindowThreadProcessId(hwnd as _, &mut process);
        let held = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
        assert!(!held.is_null(), "no process has the window {hwnd:#x}");
        (process, OwnedHandle::from_raw_handle(held))
    }
}

fn ends(process: &OwnedHandle, what: &str) {
    // SAFETY: an open handle.
    let ended = unsafe { WaitForSingleObject(process.as_raw_handle(), 60_000) };
    assert_eq!(ended, WAIT_OBJECT_0, "{what} goes on");
}

/// Waits until `count` windows show what their apps drew, and gives them.
fn shown(count: usize) -> Vec<isize> {
    let marks = MarksChanged::of(&WINDOW_NAMES).unwrap();
    let end = Instant::now() + SHOWN;
    loop {
        marks.arm();
        let windows: Vec<isize> = (task_windows_of(&WINDOW_NAMES).into_iter())
            .map(|(hwnd, _)| hwnd)
            .collect();
        let drawn = (windows.iter())
            .filter(|hwnd| read_time(**hwnd, WINDOW_NAMES.first_frame_property).is_some())
            .count();
        assert!(windows.len() <= count, "{} windows opened", windows.len());
        if drawn == count {
            return windows;
        }
        if !marks.wait_until(end) {
            let marked = |property: &str| {
                let windows = task_windows_of(&WINDOW_NAMES);
                let times = windows.iter().map(|(hwnd, _)| read_time(*hwnd, property));
                format!("{:?}", times.collect::<Vec<_>>())
            };
            panic!(
                "nothing more was said of the windows: {drawn} of {count} apps had shown something. \
                 Now they say their first frames were at {}, and on the screen at {}",
                marked(WINDOW_NAMES.first_frame_property),
                marked(WINDOW_NAMES.first_shown_property)
            );
        }
    }
}

/// When the process that has the window `hwnd` started.
fn started(hwnd: isize) -> Option<SystemTime> {
    let (mut process, mut times) = (0, [FILETIME::default(); 4]);
    // SAFETY: writes the locals; the handle is this function's own, and closed with what has it.
    let read = unsafe {
        GetWindowThreadProcessId(hwnd as _, &mut process);
        let held = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if held.is_null() {
            return None;
        }
        let held = OwnedHandle::from_raw_handle(held);
        let [made, ended, kernel, user] = &mut times;
        GetProcessTimes(held.as_raw_handle(), made, ended, kernel, user)
    };
    // Windows counts tenths of a microsecond from 1601, which is so many seconds before 1970.
    const BEFORE: Duration = Duration::from_secs(11_644_473_600);
    let made = u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime);
    let since = Duration::from_nanos(made.checked_mul(100).filter(|_| read != 0)?);
    Some(SystemTime::UNIX_EPOCH + since.checked_sub(BEFORE)?)
}

fn window_manager() -> isize {
    let class: Vec<u16> = (WINDOW_NAMES.window_manager_class.encode_utf16())
        .chain([0])
        .collect();
    // SAFETY: a string that ends with a zero.
    unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) as isize }
}

/// Closes the windows and waits until nothing of them runs on the host.
fn close(windows: &[isize]) {
    let (_, manager) = process_of(window_manager());
    let hosts: Vec<_> = windows.iter().map(|hwnd| process_of(*hwnd)).collect();
    for hwnd in windows {
        // SAFETY: takes no pointers.
        unsafe { PostMessageW(*hwnd as _, WM_CLOSE, 0, 0) };
    }
    for (_, host) in &hosts {
        ends(host, "the program of a window");
    }
    // Nothing of the windows runs while no app does.
    ends(&manager, "the window manager");
}

pub struct Log<'a>(&'a Shell);

impl Drop for Log<'_> {
    fn drop(&mut self) {
        let log = std::fs::read(layout::windows_log(&self.0.state)).unwrap_or_default();
        println!("== windows.log\n{}", String::from_utf8_lossy(&log));
    }
}

/// Brings the window `hwnd` before all that are not kept before the others, and not to the keyboard.
/// It may come behind one that is kept there, so there is to be no other ([`put_back`]).
fn raise(hwnd: isize) {
    place(hwnd, HWND_TOPMOST);
}

/// Has the window `hwnd` be one like the others again, for the next one to come before it.
fn put_back(hwnd: isize) {
    place(hwnd, HWND_NOTOPMOST);
}

fn place(hwnd: isize, among: HWND) {
    let stays = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // SAFETY: a window of the desktop, and no pointers.
    let placed = unsafe { SetWindowPos(hwnd as _, among, 0, 0, 0, 0, stays) };
    let why = std::io::Error::last_os_error();
    assert_ne!(placed, 0, "the window {hwnd:#x} stays where it is: {why}");
}

/// Waits until the screen shows what the app of the window `hwnd` drew, which it does later than the
/// window has it: until then there is what lies behind. A window that others cover is never shown, so
/// it is raised first. Gives how long that took from when the window had it.
fn on_screen(hwnd: isize) -> Duration {
    let marks = MarksChanged::of(&WINDOW_NAMES).unwrap();
    let end = Instant::now() + SHOWN;
    raise(hwnd);
    loop {
        marks.arm();
        let [had, shown] = [
            WINDOW_NAMES.first_frame_property,
            WINDOW_NAMES.first_shown_property,
        ]
        .map(|property| read_time(hwnd, property));
        if let (Some(had), Some(shown)) = (had, shown) {
            return shown.saturating_sub(had);
        }
        if !marks.wait_until(end) {
            // Whether that is because of what lies before it.
            let task = (task_windows_of(&WINDOW_NAMES).into_iter())
                .find_map(|(window, task)| (window == hwnd).then_some(task));
            panic!(
                "the window of task {task:?} has a frame ({had:?}) and the screen does not show it. \
                 The tasks whose windows others cover are {:?}",
                hidden_task_windows(&WINDOW_NAMES)
            );
        }
    }
}

/// What the screen shows of a window's inside, a pixel after the other from the top left: blue,
/// green, red and one byte of nothing.
struct Picture {
    size: (i32, i32),
    pixels: Vec<[u8; 4]>,
}

impl Picture {
    /// Of the window `hwnd`, which is brought before the others and not to the keyboard.
    fn of(hwnd: isize) -> Picture {
        let (mut inside, mut corner) = (RECT::default(), POINT::default());
        // SAFETY: a window of the desktop and this function's own locals and objects, each let go
        // of below; the bits are read while their bitmap is there, and have the size asked for.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            raise(hwnd);
            // The desktop is drawn with it there.
            DwmFlush();
            assert_ne!(GetClientRect(hwnd as _, &mut inside), 0);
            assert_ne!(ClientToScreen(hwnd as _, &mut corner), 0);
            let size = (inside.right, inside.bottom);
            let screen = GetDC(std::ptr::null_mut());
            let memory = CreateCompatibleDC(screen);
            let mut about: BITMAPINFO = std::mem::zeroed();
            about.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            // From the top.
            (about.bmiHeader.biWidth, about.bmiHeader.biHeight) = (size.0, -size.1);
            (about.bmiHeader.biPlanes, about.bmiHeader.biBitCount) = (1, 32);
            let mut bits = std::ptr::null_mut();
            let none = std::ptr::null_mut();
            let bitmap = CreateDIBSection(memory, &about, DIB_RGB_COLORS, &mut bits, none, 0);
            assert!(!bitmap.is_null() && !bits.is_null());
            let before = SelectObject(memory, bitmap);
            let (x, y) = (corner.x, corner.y);
            assert_ne!(
                BitBlt(memory, 0, 0, size.0, size.1, screen, x, y, SRCCOPY),
                0
            );
            let count = (size.0 * size.1) as usize;
            let pixels = std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), count).to_vec();
            SelectObject(memory, before);
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);
            Picture { size, pixels }
        }
    }

    /// The color at `x` from the left and `y` from the bottom: red, green and blue.
    fn at(&self, x: i32, y: i32) -> [u8; 3] {
        let row = self.size.1 - 1 - y;
        let [blue, green, red, _] = self.pixels[(row * self.size.0 + x) as usize];
        [red, green, blue]
    }

    /// How many pixels are of a red that nothing of a desktop has by itself.
    fn reds(&self) -> usize {
        let red = |[blue, green, red, _]: &&[u8; 4]| *red > 100 && *green < 60 && *blue < 60;
        self.pixels.iter().filter(red).count()
    }
}

/// The renderers of `folder` that run, each held.
fn renderers(folder: &std::path::Path) -> Vec<OwnedHandle> {
    let mut numbers = vec![0u32; 16384];
    let mut bytes = 0;
    let room = (numbers.len() * size_of::<u32>()) as u32;
    // SAFETY: room of the length given.
    assert_ne!(
        unsafe { K32EnumProcesses(numbers.as_mut_ptr(), room, &mut bytes) },
        0
    );
    numbers.truncate(bytes as usize / size_of::<u32>());
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    let own = folder.canonicalize().unwrap().join("dsl-gfx.exe");
    let is_own = |process: &OwnedHandle| {
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        let handle = process.as_raw_handle();
        // SAFETY: an open handle, and room of the length given.
        let read = unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut length) };
        let path = String::from_utf16_lossy(&path[..length as usize]);
        read != 0
            && std::path::Path::new(&path)
                .canonicalize()
                .is_ok_and(|path| path == own)
    };
    (numbers.into_iter())
        .filter_map(|number| {
            // SAFETY: no pointers; a handle that is not null is this function's own.
            let handle = unsafe { OpenProcess(access, 0, number) };
            (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
        })
        .filter(is_own)
        .collect()
}

/// The cube of the Vulkan tools and the gears of Mesa's demos, each of Wayland and of X11. The
/// host's Vulkan is the computer's own: on one without a GPU, as CI's, the test needs a driver that
/// draws with the CPU, and says which it was. It has to share memory as a GPU's does, or the guest is
/// offered no device: Mesa's Dozen does, and its lavapipe on Windows does not. Mesa's OpenGL draws
/// with a Vulkan only where that has null descriptors, which every GPU's driver has and Dozen has not:
/// there the gears are drawn by the CPU, and the test says so.
#[test]
#[ignore = "needs DSL's kernel, a distribution's image, dsl-gfx and the guest's graphics driver"]
fn l_fr4_x_fr8_a_vulkan_app_and_opengl_apps_each_open_one_window_with_their_picture() {
    let desktop = Desktop::begin();
    let shell = shell("gpu");
    shell.has_dsls_x_server();
    // The driver opens the renderer's devices as the user an app runs as.
    shell.has_a_user();
    let _log = desktop.log(&shell);
    for file in ["dsl-gfx.exe", "graphics/libvulkan_dsl.so"] {
        assert!(shell.programs.join(file).is_file(), "there is no {file}");
    }
    shell.say_faults();
    shell.update();
    // Without what they recommend, which has drivers of Mesa's own that draw with the CPU in the
    // guest: a picture here is the host's.
    let packages = ["vulkan-tools", "mesa-utils", "foot", "fonts-dejavu-core"];
    let install = ["apt-get", "install", "--yes", "--no-install-recommends"];
    shell.must_as_root(&[&install[..], &packages].concat());
    shell.has_no_x_server();

    // An app that draws with the CPU calls no renderer.
    open(&shell, &shell.entry_of_foot());
    let foot = shown(1);
    assert_eq!(renderers(&shell.programs).len(), 0, "a renderer runs");
    let log = std::fs::read(layout::windows_log(&shell.state)).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    assert!(!log.contains("dsl-gfx"), "a renderer ran: {log}");

    // An app's driver opens the renderer, and the compositor's way to it is root's.
    shell.script("test -w /dev/host-graphics && test ! -r /dev/host-graphics-windows");
    shell.script_as_root("test -c /dev/host-graphics-windows");

    let about = shell.must(&["vulkaninfo", "--summary"]);
    println!("== the Vulkan of the guest\n{about}");
    assert!(about.contains("deviceName"), "no GPU: {about}");
    // Mesa draws OpenGL with a Vulkan of the CPU's only when it is asked to.
    let on_cpu = about.contains("PHYSICAL_DEVICE_TYPE_CPU");
    let asks = if on_cpu {
        "env MESA_LOADER_DRIVER_OVERRIDE=zink LIBGL_ALWAYS_SOFTWARE=1 "
    } else {
        ""
    };
    // One that opens no window. The X server ends with it, and the windows that are open stay.
    let nulls = shell.must(&["sh", "-c", "vulkaninfo | grep -w nullDescriptor || true"]);
    let on_vulkan = nulls.contains("true");
    println!("== OpenGL is to be drawn with the host's Vulkan: {on_vulkan}");
    for asked in [["glxinfo", "-B"], ["eglinfo", "-B"]] {
        let said = String::from_utf8_lossy(&shell.run(&asked).stdout).into_owned();
        if on_vulkan && !on_cpu {
            assert!(
                said.contains("zink"),
                "{asked:?} does not draw with it: {said}"
            );
        }
    }
    assert_eq!(shown(1), foot);

    let apps = [
        ("dsl-test-vulkan", "vkcube-wayland".to_owned()),
        ("dsl-test-vulkan-x11", "vkcube".to_owned()),
        ("dsl-test-gles", format!("{asks}es2gears_wayland")),
        ("dsl-test-glx", format!("{asks}glxgears")),
    ];
    for (name, command) in &apps {
        shell.script_as_root(&format!(
            "cat > /usr/share/applications/{name}.desktop <<'END'\n[Desktop Entry]\n\
             Type=Application\nName={name}\nExec={command}\nEND"
        ));
    }

    let mut known = foot.clone();
    for (name, _) in &apps {
        let app = format!("{name}.desktop");
        let start = Start {
            desktop: &desktop,
            shell: &shell,
            app: &app,
            asked: SystemTime::now(),
            opened: None,
        };
        open(&shell, &app);
        let windows = shown(known.len() + 1);
        drop(start);
        let new = (windows.iter().copied())
            .find(|hwnd| !known.contains(hwnd))
            .unwrap();
        let took = on_screen(new);
        println!("{name}: on the screen {took:.1?} after the window had its first frame");
        let first = Picture::of(new);
        println!(
            "{name}: {:?}, {:?} at its corner",
            first.size,
            first.at(24, 24)
        );
        // The app draws on, so a picture that comes only with a later frame shows as that.
        for _ in 0..60 {
            // SAFETY: takes no pointers.
            unsafe { DwmFlush() };
        }
        let picture = Picture::of(new);
        let corner = picture.at(24, 24);
        println!("{name}: {corner:?} at its corner after 60 more of the desktop's frames");
        // An app of X11 opens its window before it draws in it, and one of Wayland by drawing.
        if !["dsl-test-vulkan-x11", "dsl-test-glx"].contains(name) {
            assert_eq!(
                first.at(24, 24),
                corner,
                "{name}'s first picture is another"
            );
        }
        if name.starts_with("dsl-test-vulkan") {
            // The cube is before a fifth of white.
            let is_it = corner.iter().all(|part| part.abs_diff(51) <= 3);
            assert!(is_it, "{name} shows {corner:?}");
        } else {
            // The gears are before black, and one of them is red.
            let reds = picture.reds();
            assert!(corner.iter().all(|part| *part <= 3), "{name}: {corner:?}");
            assert!(reds > 200, "{name} shows {reds} red pixels");
        }
        put_back(new);
        known = windows;
    }
    // One for all of them.
    let running = renderers(&shell.programs);
    assert_eq!(running.len(), 1, "{} renderers run", running.len());

    let (_, manager) = process_of(window_manager());
    // Demos do not listen to a window's close button.
    shell.script("pkill -f 'gears|vkcube'");
    // SAFETY: takes no pointers.
    unsafe { PostMessageW(foot[0] as _, WM_CLOSE, 0, 0) };
    ends(&running[0], "the renderer");
    ends(&manager, "the window manager");
}
