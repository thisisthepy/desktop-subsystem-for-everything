//! Starts itself in a container as another user, the way a service does for a user it serves,
//! and says what it is there. For the test of that, which the host's SYSTEM user runs.
//!
//!     service <user's SID> <file for what is said>
//!
//! Ends with 0 when the program inside ran as the user, could make compartments, was refused
//! the user's files and could make a window, as the libraries of the kernel's devices do.

/// Makes a window nobody sees. A program linked to `user32` does not even start where it has no
/// desktop it may use.
#[cfg(all(windows, target_arch = "x86_64"))]
fn window() -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowExW(
            more: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            told: *const c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
    }
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: a class the host has, its name ending with a zero; the window is this thread's own.
    unsafe {
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            0,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        if window.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        DestroyWindow(window);
    }
    Ok(())
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() {
    use dsx_base::user::current_user_sid;
    use dsx_process::contain::Container;
    use std::fs::File;
    use std::path::Path;
    use std::process::exit;

    const NAME: &str = "dsx.test.service";
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    if let ["inside", user] = words[..] {
        let own = current_user_sid().expect("who this is");
        let home = std::env::var_os("USERPROFILE").expect("the user's folder is named");
        let files = std::fs::read_dir(&home).map(|_| ());
        let compartments = dsx_syscall::Compartment::available();
        let window = window();
        println!(
            "inside as {own}; compartments: {compartments}; files of {home:?}: {files:?}; \
             window: {window:?}"
        );
        exit(i32::from(
            own != user || !compartments || files.is_ok() || window.is_err(),
        ));
    }
    let [user, said] = words[..] else {
        eprintln!("usage: service <user's SID> <file for what is said>");
        exit(64);
    };
    let mut output = File::create(said).expect("the file for what is said");
    let run = || -> std::io::Result<u32> {
        let program = std::env::current_exe()?;
        let folder = program.parent().unwrap_or(Path::new("."));
        // The kernel's own program has it open for as long as the guest runs, and the service opens it once more
        // for each app that it shows as one.
        let _kernels = Container::open_for(NAME, user)?;
        let container = Container::open_for(NAME, user)?;
        container.admit(folder)?;
        let ended = File::open("NUL")
            .and_then(|input| container.start_into(&program, &["inside", user], &input, &output))
            .and_then(|inside| inside.wait());
        container.dismiss(folder)?;
        ended
    };
    let ended = run();
    use std::io::Write;
    let own = current_user_sid();
    writeln!(output, "started by {own:?}; ended with {ended:?}").expect("the file can be written");
    exit(ended.map_or(1, |code| code as i32));
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("only a service on Windows starts a guest for another user so far");
}
