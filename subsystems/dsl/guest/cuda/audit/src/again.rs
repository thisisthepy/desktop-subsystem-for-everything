//! `dsl-again.so`: gives a program of a container the variable that has its loader ask `dsl-audit.so`
//! (`lib.rs`).
//!
//! What a device adds to a container's variables is there for the program the container starts with, and
//! for what that starts. A program that is started in the container later (`docker exec`, a check of its
//! health, an editor's own server) does not have it, nor does one whose starter clears them, as `sudo` does.
//! A loader takes the libraries that `/etc/ld.so.preload` names whatever the variables are, so that file of
//! the container names this one. It does one thing, before anything of the program runs: a program without
//! the variable is started again with it, at the same place, with the same arguments and open files. What
//! that starts has the variable from it.
//!
//! As every program of the container opens it, it needs no C library and is one function. A container
//! sees it only when it was given the GPU, and the distribution itself has no such file.
#![cfg_attr(not(test), no_std)]

/// What the variable begins with that names `dsl-audit.so`.
const VARIABLE: &[u8] = b"LD_AUDIT=";
/// The variable as the device gives it (`additions.rs`), with its zero.
const WHOLE: &[u8] = b"LD_AUDIT=/usr/lib/dsl-cuda/audit.so\0";

/// What the kernel tells a program about itself (`linux/auxvec.h`): the end of it, where its loader is,
/// whether it runs with rights its starter had not, and the name it was started by.
const END: usize = 0;
const LOADER: usize = 7;
const SECURE: usize = 23;
const NAME: usize = 31;

/// What there is to know of a program before it runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Start {
    /// How many variables it has.
    variables: usize,
    /// The name it was started by, or 0.
    name: usize,
}

/// The program whose variables are at `variables`, when it is to be started again.
///
/// One with the variable has it. One with rights that its starter had not is left alone, as is a loader
/// that was started itself, which has another program's arguments.
///
/// # Safety
///
/// `variables` is what the kernel gave the program: places of texts up to a zero, and after it pairs of
/// words up to one that begins with [`END`].
unsafe fn start(variables: *const *const u8) -> Option<Start> {
    let mut count = 0;
    // SAFETY: the caller's contract, here and below. Everything is read as it is, or the compiler would
    // call functions of a C library.
    unsafe {
        loop {
            let one = variables.add(count).read_volatile();
            if one.is_null() {
                break;
            }
            if begins(one, VARIABLE) {
                return None;
            }
            count += 1;
        }
        let mut told = variables.add(count + 1).cast::<usize>();
        let (mut loader, mut secure, mut name) = (0, 0, 0);
        loop {
            let value = told.add(1).read_volatile();
            match told.read_volatile() {
                END => break,
                LOADER => loader = value,
                SECURE => secure = value,
                NAME => name = value,
                _ => {}
            }
            told = told.add(2);
        }
        (loader != 0 && secure == 0).then_some(Start {
            variables: count,
            name,
        })
    }
}

/// # Safety
///
/// `text` ends with a zero, and `with` has none.
unsafe fn begins(text: *const u8, with: &[u8]) -> bool {
    let mut at = 0;
    while at < with.len() {
        // SAFETY: up to the zero, which is a difference.
        if unsafe { text.add(at).read_volatile() } != with[at] {
            return false;
        }
        at += 1;
    }
    true
}

/// Writes the program's variables to `to`, and [`WHOLE`] after them.
///
/// # Safety
///
/// There are `count` at `from`, and room for two more at `to`.
unsafe fn with_it(from: *const *const u8, count: usize, to: *mut *const u8) {
    let mut at = 0;
    // SAFETY: the caller's contract.
    unsafe {
        while at < count {
            to.add(at).write_volatile(from.add(at).read_volatile());
            at += 1;
        }
        to.add(count).write_volatile(WHOLE.as_ptr());
        to.add(count + 1).write_volatile(core::ptr::null());
    }
}

#[cfg(all(not(test), target_os = "linux"))]
mod program {
    use super::{start, with_it};

    #[cfg(target_arch = "x86_64")]
    mod number {
        pub const MMAP: usize = 9;
        pub const EXECVE: usize = 59;
        pub const NEWFSTATAT: usize = 262;
        pub const READLINKAT: usize = 267;
    }
    #[cfg(target_arch = "aarch64")]
    mod number {
        pub const MMAP: usize = 222;
        pub const EXECVE: usize = 221;
        pub const NEWFSTATAT: usize = 79;
        pub const READLINKAT: usize = 78;
    }

    /// The program itself, whatever its file is called now.
    const ITSELF: &[u8] = b"/proc/self/exe\0";
    /// `AT_FDCWD`.
    const HERE: usize = -100isize as usize;
    /// The longest name of a file, with its zero.
    const LONGEST: usize = 4096;

    /// # Safety
    ///
    /// As the kernel's call `number` asks.
    #[cfg(target_arch = "x86_64")]
    unsafe fn call(number: usize, given: [usize; 6]) -> isize {
        let result;
        // SAFETY: the caller's contract. The kernel changes these two others.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") number as isize => result,
                in("rdi") given[0], in("rsi") given[1], in("rdx") given[2],
                in("r10") given[3], in("r8") given[4], in("r9") given[5],
                lateout("rcx") _, lateout("r11") _,
                options(nostack),
            );
        }
        result
    }

    /// # Safety
    ///
    /// As the kernel's call `number` asks.
    #[cfg(target_arch = "aarch64")]
    unsafe fn call(number: usize, given: [usize; 6]) -> isize {
        let result;
        // SAFETY: the caller's contract.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") number,
                inlateout("x0") given[0] as isize => result,
                in("x1") given[1], in("x2") given[2], in("x3") given[3],
                in("x4") given[4], in("x5") given[5],
                options(nostack),
            );
        }
        result
    }

    /// Which file a name leads to: the numbers of its device and its own, which `struct stat` begins with.
    ///
    /// # Safety
    ///
    /// `name` ends with a zero, and there is a page at `room`.
    unsafe fn file(name: usize, room: usize) -> Option<(u64, u64)> {
        // SAFETY: the structure is far smaller than a page.
        unsafe {
            let given = [HERE, name, room, 0, 0, 0];
            (call(number::NEWFSTATAT, given) == 0).then(|| {
                let at = room as *const u64;
                (at.read_volatile(), at.add(1).read_volatile())
            })
        }
    }

    /// Runs before the program does, as the loader calls it.
    extern "C" fn begin(_: i32, arguments: *const *const u8, variables: *const *const u8) {
        // SAFETY: the loader gives every library's beginning what the kernel gave the program.
        unsafe {
            let Some(program) = start(variables) else {
                return;
            };
            let words = program.variables + 2;
            let bytes = words * size_of::<usize>() + 2 * LONGEST;
            // PROT_READ | PROT_WRITE, and MAP_PRIVATE | MAP_ANONYMOUS. It goes with the program.
            let room = call(number::MMAP, [0, bytes, 3, 0x22, usize::MAX, 0]);
            if (-4095..=0).contains(&room) {
                return;
            }
            let room = room as usize;
            let path = room + words * size_of::<usize>();
            let itself = ITSELF.as_ptr() as usize;
            let again = |name: usize| {
                let given = [name, arguments as usize, room, 0, 0, 0];
                // It comes back only when that is not possible.
                call(number::EXECVE, given);
            };
            // By the name it had, by which others know the program. A script had its own.
            let own = file(itself, path);
            let named = own.is_some() && program.name != 0 && file(program.name, path) == own;
            with_it(variables, program.variables, room as *mut *const u8);
            if named {
                again(program.name);
            }
            let read = call(number::READLINKAT, [HERE, itself, path, LONGEST - 1, 0, 0]);
            if read > 0 {
                ((path + read as usize) as *mut u8).write_volatile(0);
                if file(path, path + LONGEST).is_some() {
                    again(path);
                }
            }
            again(itself);
        }
    }

    #[used]
    #[link_section = ".init_array"]
    static BEGIN: extern "C" fn(i32, *const *const u8, *const *const u8) = begin;
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::ptr::null;

    /// What the kernel gives a program, in one piece.
    fn given(variables: &[&CStr], told: &[(usize, usize)]) -> Vec<*const u8> {
        let mut all: Vec<*const u8> = variables.iter().map(|one| one.as_ptr().cast()).collect();
        all.push(null());
        for &(what, value) in told.iter().chain(&[(END, 0)]) {
            all.extend([what as *const u8, value as *const u8]);
        }
        all
    }

    const USUAL: [(usize, usize); 4] = [(6, 4096), (LOADER, 1 << 20), (SECURE, 0), (NAME, 77)];

    #[test]
    fn lfr8_a_program_started_later_in_a_container_is_started_again_with_the_variable() {
        let variables = given(&[c"PATH=/bin", c"LD_AUDITX=1", c"HOME=/"], &USUAL);
        // SAFETY: made as the kernel makes it.
        let found = unsafe { start(variables.as_ptr()) };
        let expected = Start {
            variables: 3,
            name: 77,
        };
        assert_eq!(found, Some(expected));
        let mut room = vec![std::ptr::dangling::<u8>(); 5];
        // SAFETY: room for two more than there are.
        unsafe { with_it(variables.as_ptr(), 3, room.as_mut_ptr()) };
        assert_eq!(room[..3], variables[..3]);
        assert!(room[4].is_null());
        // SAFETY: a text that ends.
        let last = unsafe { CStr::from_ptr(room[3].cast()) };
        assert_eq!(last, c"LD_AUDIT=/usr/lib/dsl-cuda/audit.so");
    }

    #[test]
    fn lfr8_a_program_is_started_again_once_and_never_with_rights_its_starter_had_not() {
        let has = CString::from_vec_with_nul(WHOLE.to_vec()).unwrap();
        let begins = |variables: &[&CStr], told: &[(usize, usize)]| {
            let given = given(variables, told);
            // SAFETY: made as the kernel makes it.
            unsafe { start(given.as_ptr()) }.is_some()
        };
        assert!(begins(&[], &USUAL));
        assert!(!begins(&[c"A=b", &has], &USUAL));
        // The user's own.
        assert!(!begins(&[c"LD_AUDIT=/mine.so"], &USUAL));
        assert!(!begins(&[], &[(LOADER, 1 << 20), (SECURE, 1), (NAME, 77)]));
        // The loader, which somebody started by its own name.
        assert!(!begins(&[], &[(LOADER, 0), (SECURE, 0), (NAME, 77)]));
    }
}
