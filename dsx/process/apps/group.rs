// The process that an app's window and processes are children of, so that Windows' task manager shows them as
// one. It does nothing: it waits for the end of its input, whose other end somebody else holds while the app
// has a window or a process, and ends. The death of that one ends it too.
//
// A subsystem ships it under its own name around this file (`include!`), which has the program's `main`. Its
// file begins with what makes it as small as Windows allows, where a panic ends the program:
//
//     #![cfg_attr(all(windows, panic = "abort"), no_std)]
//     #![cfg_attr(all(windows, panic = "abort"), no_main)]
//     #![cfg_attr(not(all(windows, panic = "abort")), windows_subsystem = "windows")]

/// As it ships: without the start-up work and the memory of a runtime.
#[cfg(all(windows, panic = "abort"))]
mod small {
    use core::ffi::c_void;
    use core::ptr::null_mut;

    const STD_INPUT_HANDLE: u32 = -10i32 as u32;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn ReadFile(
            file: *mut c_void,
            to: *mut u8,
            room: u32,
            read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn ExitProcess(status: u32) -> !;
    }

    // Its file has the name of the app's processes, whose ends Windows may be asked about: it asks nobody
    // about one by this call.
    #[link(name = "ntdll", kind = "raw-dylib")]
    extern "system" {
        fn NtTerminateProcess(process: *mut c_void, status: i32) -> i32;
    }

    /// What stands for the calling process.
    const THIS_PROCESS: *mut c_void = -1isize as *mut c_void;

    /// # Safety
    ///
    /// Windows calls it once, as the program begins.
    #[no_mangle]
    unsafe extern "system" fn start() -> ! {
        let (mut one, mut read) = (0, 0);
        // SAFETY: both results are this frame's, and nothing follows the last call.
        unsafe {
            ReadFile(
                GetStdHandle(STD_INPUT_HANDLE),
                &mut one,
                1,
                &mut read,
                null_mut(),
            );
            NtTerminateProcess(THIS_PROCESS, 0);
            // It does not come back from that.
            ExitProcess(0)
        }
    }

    #[panic_handler]
    fn panicked(_: &core::panic::PanicInfo<'_>) -> ! {
        loop {}
    }
}

#[cfg(not(all(windows, panic = "abort")))]
fn main() {
    use std::io::Read;
    let _ = std::io::stdin().read(&mut [0]);
}
