//! The kernel's program that ends wrongly in its container waits until its starter has written
//! down what it was doing.
#![cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux")
))]

use dsx_process::contain::{Contained, Container};
use dsx_process::crash::{Fallen, Watch, DUMP, OPTION, WORD};
use dsx_process::orders::code;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const KERNEL: &str = env!("CARGO_BIN_EXE_dsx-process-kernel");

/// The ELF number of this computer's processor.
#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = 62;
#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = 183;

/// A kernel's code that halts with `code`. It is entered with the host's table in `rdi`.
#[cfg(target_arch = "x86_64")]
fn halt(code: u8) -> Vec<u8> {
    [
        &[0x53][..],            // push rbx
        &[0x48, 0x89, 0xfb],    // mov rbx, rdi
        &[0xbf, code, 0, 0, 0], // mov edi, code
        &[0xff, 0x53, 0x30],    // call [rbx + 48]: halt
        &[0x0f, 0x0b],          // ud2
    ]
    .concat()
}

/// As above, with the table in `x0`.
#[cfg(target_arch = "aarch64")]
fn halt(code: u8) -> Vec<u8> {
    [
        0xf940_1810,                        // ldr x16, [x0, #48]: halt
        0x5280_0000 | u32::from(code) << 5, // mov w0, code
        0xd63f_0200,                        // blr x16
        0xd420_0000,                        // brk #0
    ]
    .iter()
    .flat_map(|word| word.to_le_bytes())
    .collect()
}

/// A kernel's code that has the host print 64 bytes from address 16, where nothing is: the host's
/// own code faults, on the thread the kernel called it on.
#[cfg(target_arch = "x86_64")]
fn print_nothing() -> Vec<u8> {
    [
        &[0x53][..],          // push rbx
        &[0x48, 0x89, 0xfb],  // mov rbx, rdi
        &[0xbf, 16, 0, 0, 0], // mov edi, 16
        &[0xbe, 64, 0, 0, 0], // mov esi, 64
        &[0xff, 0x53, 0x28],  // call [rbx + 40]: print
        &[0x0f, 0x0b],        // ud2
    ]
    .concat()
}

/// As above, with the table in `x0`.
#[cfg(target_arch = "aarch64")]
fn print_nothing() -> Vec<u8> {
    [
        0xf940_1410u32, // ldr x16, [x0, #40]: print
        0xd280_0200,    // mov x0, #16
        0xd280_0801,    // mov x1, #64
        0xd63f_0200,    // blr x16
        0xd420_0000,    // brk #0
    ]
    .iter()
    .flat_map(|word| word.to_le_bytes())
    .collect()
}

/// A kernel image whose code is `program`.
fn image_of(program: Vec<u8>) -> Vec<u8> {
    const HEADER: usize = 64;
    const PART: usize = 56;
    const START: usize = HEADER + 2 * PART;
    // What every kernel says of itself: its memory begins at a multiple of 1 MiB.
    let note = [
        &4u32.to_le_bytes()[..],
        &8u32.to_le_bytes(),
        &1u32.to_le_bytes(),
        b"DSX\0",
        &(1u64 << 20).to_le_bytes(),
    ]
    .concat();
    let loaded = START + program.len();
    let mut image = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    image.extend(3u16.to_le_bytes());
    image.extend(MACHINE.to_le_bytes());
    image.extend(0u32.to_le_bytes());
    for word in [START, HEADER, 0] {
        image.extend((word as u64).to_le_bytes());
    }
    image.extend(0u32.to_le_bytes());
    for half in [0u16, PART as u16, 2, 0, 0, 0] {
        image.extend(half.to_le_bytes());
    }
    // The kind, the rights, and where: in the file, at which addresses, how long, how aligned.
    for (kind, rights, words) in [
        (1u32, 5u32, [0, 0, 0, loaded, loaded, 0]),
        (4, 0, [loaded, 0, 0, note.len(), 0, 0]),
    ] {
        image.extend(kind.to_le_bytes());
        image.extend(rights.to_le_bytes());
        for word in words {
            image.extend((word as u64).to_le_bytes());
        }
    }
    image.extend(program);
    image.extend(note);
    image
}

#[cfg(windows)]
fn pipe() -> (File, File) {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    let (mut reader, mut writer) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: both handles are written to this function's own, which the files then own.
    unsafe {
        assert_ne!(CreatePipe(&mut reader, &mut writer, std::ptr::null(), 0), 0);
        (File::from_raw_handle(reader), File::from_raw_handle(writer))
    }
}

#[cfg(unix)]
fn pipe() -> (File, File) {
    use std::os::fd::FromRawFd;
    let mut ends = [0; 2];
    // SAFETY: both ends are written to this function's own array, and the files then own them.
    unsafe {
        assert_eq!(libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC), 0);
        (File::from_raw_fd(ends[0]), File::from_raw_fd(ends[1]))
    }
}

/// The kernel's program with an image, in a container of its own.
struct Run {
    name: String,
    folder: PathBuf,
    container: Container,
    kernel: Contained,
    printed: File,
    input: File,
}

impl Run {
    fn start(which: &str, options: &[&str], program: Vec<u8>) -> Run {
        let name = format!("dsx.test.crash.{which}.{}", std::process::id());
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name);
        std::fs::create_dir_all(&folder).unwrap();
        let image = folder.join("image");
        std::fs::write(&image, image_of(program)).unwrap();
        let container = Container::open(&name).unwrap();
        container
            .admit(Path::new(KERNEL).parent().unwrap())
            .unwrap();
        container.admit(&folder).unwrap();
        let ((printed, output), (reads, input)) = (pipe(), pipe());
        let mut words = vec!["--memory", "64"];
        words.extend(options);
        words.push(image.to_str().unwrap());
        let kernel = container
            .start_into(Path::new(KERNEL), &words, &reads, &output)
            .unwrap();
        Run {
            name,
            folder,
            container,
            kernel,
            printed,
            input,
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.kernel.end();
        let _ = self.kernel.wait();
        let _ = (self.container).dismiss(Path::new(KERNEL).parent().unwrap());
        let _ = self.container.dismiss(&self.folder);
        let _ = std::fs::remove_dir_all(&self.folder);
        let _ = Container::remove(&self.name);
    }
}

/// Runs `program` until it says that it cannot go on, has its dump written, and ends it. What it
/// said, and the dump. It says so once.
fn written(which: &str, program: Vec<u8>) -> (Fallen, Vec<u8>) {
    let mut run = Run::start(which, &[OPTION], program);
    let mut watch = Watch::new([0x5a; WORD]);
    watch.begin(&mut run.input).unwrap();
    let (mut shown, mut fallen) = (Vec::new(), None::<Fallen>);
    let mut bytes = [0; 4096];
    while fallen.is_none() {
        let read = run.printed.read(&mut bytes).unwrap();
        assert_ne!(read, 0, "it ended: {}", String::from_utf8_lossy(&shown));
        watch.read(
            &bytes[..read],
            |text| shown.extend_from_slice(text),
            |one| fallen = Some(one),
        );
    }
    let fallen = fallen.unwrap();
    assert!(fallen.kernel);
    let path = run.folder.join("dump");
    let file = File::create(&path).unwrap();
    fallen.dump(&run.kernel, &file).unwrap();
    drop(file);
    let dump = std::fs::read(&path).unwrap();
    let begins: &[u8] = match DUMP {
        Some("dmp") => b"MDMP",
        _ => b"\x7fELF",
    };
    assert!(dump.starts_with(begins));
    // The stacks and what names them, and not the 64 MiB the kernel was given.
    assert!((4 << 10..8 << 20).contains(&dump.len()), "{}", dump.len());
    fallen.end(&run.kernel).unwrap();
    // Whoever stops the guest meanwhile finds a process that ends already, which is no failure.
    run.kernel.end().unwrap();
    run.kernel.wait().unwrap();
    run.kernel.end().unwrap();
    // Nothing else is left that prints.
    let mut rest = Vec::new();
    run.printed.read_to_end(&mut rest).unwrap();
    watch.read(&rest, |_| {}, |again| panic!("said again: {again:?}"));
    (fallen, dump)
}

#[test]
fn fr21_nfr5_a_panicked_kernels_process_waits_until_its_stacks_are_written() {
    let (fallen, _) = written("panic", halt(code::PANICKED));
    assert_eq!(fallen.code, code::PANICKED.into());
}

/// The system does not ask the program's own filter there: the thread's stack has the kernel's
/// functions between the fault and what would call it.
#[test]
fn fr21_nfr5_a_fault_of_the_hosts_code_that_the_kernel_called_is_written_down() {
    let (fallen, dump) = written("called", print_nothing());
    #[cfg(target_os = "linux")]
    {
        assert_eq!(fallen.code, 128 + libc::SIGSEGV as u32);
        drop(dump);
    }
    #[cfg(windows)]
    {
        const ACCESS_VIOLATION: u32 = 0xc000_0005;
        const EXCEPTION_STREAM: u32 = 6;
        assert_eq!(fallen.code, ACCESS_VIOLATION);
        let word = |at: usize| u32::from_le_bytes(dump[at..at + 4].try_into().unwrap());
        // The header has the number of streams and where their directory is; an entry of it has
        // the kind, the length and the place.
        let stream = (0..word(8) as usize)
            .map(|index| word(12) as usize + 12 * index)
            .find(|&entry| word(entry) == EXCEPTION_STREAM)
            .expect("the dump says what the exception was");
        let exception = word(stream + 8) as usize;
        assert_eq!(word(exception), fallen.thread, "whose it was");
        assert_eq!(word(exception + 8), ACCESS_VIOLATION);
    }
}

#[test]
fn fr21_a_kernel_that_halts_or_that_nobody_watches_ends_at_once() {
    for (which, options, halts_with) in [
        ("off", &[OPTION][..], code::HALTED),
        ("again", &[OPTION], code::RESTARTED),
        ("alone", &[], code::PANICKED),
    ] {
        let mut run = Run::start(which, options, halt(halts_with));
        if !options.is_empty() {
            run.input.write_all(&[0x5a; WORD]).unwrap();
        }
        assert_eq!(run.kernel.wait().unwrap(), halts_with.into(), "{which}");
        let mut printed = Vec::new();
        run.printed.read_to_end(&mut printed).unwrap();
        let printed = String::from_utf8_lossy(&printed);
        assert!(!printed.contains("dsx-crash"), "{which}: {printed}");
    }
}
