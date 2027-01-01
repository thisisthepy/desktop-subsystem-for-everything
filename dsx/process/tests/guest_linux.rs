//! A guest program on a Linux host: the kernel's process enters a kernel image, the kernel runs
//! the program as its first, and the program runs in a host process of its own, whose calls
//! reach the kernel.
//!
//! It needs a kernel image and the kernel's program with a static host process beside it, which
//! the test of the core's kernel builds, so it runs only when asked for:
//!
//! ```text
//! cargo build --release -p dsx-process --bin dsx-process-kernel
//! cargo rustc --release -p dsx-process --bin dsx-process-host -- -C target-feature=+crt-static
//! DSX_TEST_KERNEL_IMAGE=<vmlinux> DSX_TEST_PROCESS_KERNEL=target/release/dsx-process-kernel \
//!     cargo test -p dsx-process --test guest_linux -- --ignored
//! ```
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

mod first_files;
mod program;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use program::{elf, number, Steps, BASE, HEADERS, STATUS, WRONG};

/// What the program writes before it ends.
const SAID: &[u8] = b"fr49: a guest program runs on a Linux host\n";

/// The statuses it ends with instead: it could not register itself for barriers, and the process
/// it made could not have one.
const NOT_REGISTERED: u8 = 8;
const NO_BARRIER: u8 = 9;

/// membarrier()'s commands: a barrier on every processor that runs the process, and what a
/// process registers itself with first.
const PRIVATE_EXPEDITED: u8 = 1 << 3;
const REGISTER_PRIVATE_EXPEDITED: u8 = 1 << 4;

/// Code that waits, starts a thread that ends at once, waits again, registers itself for barriers,
/// makes a process that has one, waits for it, writes the words behind it, [`SAID`], and ends with
/// [`STATUS`]. The kernel asks the host process's first thread for the new one after that had
/// nothing to do for a while. As the process is made, the kernel says anew what its maker has at
/// every address. The new process never registers itself: its maker did, and that is enough on
/// Linux.
#[cfg(target_arch = "x86_64")]
fn code() -> Vec<u8> {
    let mut code = Vec::new();
    // A tenth of a second, on the stack: sub rsp, 16; mov qword [rsp], 0; mov qword [rsp + 8], ns
    code.extend([0x48, 0x83, 0xec, 0x10]);
    code.extend([0x48, 0xc7, 0x04, 0x24, 0, 0, 0, 0]);
    code.extend([0x48, 0xc7, 0x44, 0x24, 0x08]);
    code.extend(100_000_000u32.to_le_bytes());
    // nanosleep(rsp, 0)
    let wait = [0xb8, 35, 0, 0, 0, 0x48, 0x89, 0xe7, 0x31, 0xf6, 0x0f, 0x05];
    code.extend(wait);
    // clone(CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD, 0, 0, 0, 0): the
    // thread has its maker's stack pointer and uses no stack.
    code.extend([0xb8, 56, 0, 0, 0, 0xbf]);
    code.extend(0x1_0f00u32.to_le_bytes());
    code.extend([0x31, 0xf6, 0x31, 0xd2, 0x45, 0x31, 0xd2, 0x45, 0x31, 0xc0]);
    code.extend([0x0f, 0x05]);
    // The new thread, which finds 0: exit(0). Its maker goes on past it.
    code.extend([0x85, 0xc0, 0x75, 9]);
    code.extend([0xb8, 60, 0, 0, 0, 0x31, 0xff, 0x0f, 0x05]);
    code.extend(wait);
    // membarrier(command, 0, 0)
    let barrier = |command: u8| {
        let mut call = vec![0xb8, 68, 1, 0, 0, 0xbf, command, 0, 0, 0];
        call.extend([0x31, 0xf6, 0x31, 0xd2, 0x0f, 0x05]);
        call
    };
    // exit_group(status), unless the test before it found 0
    let end_with = |status: u8| {
        let mut call = vec![0x74, 12, 0xb8, 231, 0, 0, 0];
        call.extend([0xbf, status, 0, 0, 0, 0x0f, 0x05]);
        call
    };
    code.extend(barrier(REGISTER_PRIVATE_EXPEDITED));
    code.extend([0x85, 0xc0]); // test eax, eax
    code.extend(end_with(NOT_REGISTERED));
    // fork(). The new process, which finds 0, ends with what its barrier returned: mov edi, eax;
    // exit(edi). Its maker goes on past it.
    let mut child = barrier(PRIVATE_EXPEDITED);
    child.extend([0x89, 0xc7, 0xb8, 60, 0, 0, 0, 0x0f, 0x05]);
    code.extend([0xb8, 57, 0, 0, 0, 0x0f, 0x05, 0x85, 0xc0]);
    code.extend([0x75, child.len() as u8]);
    code.extend(child);
    // wait4(-1, rsp, 0, 0)
    code.extend([0xb8, 61, 0, 0, 0, 0x48, 0xc7, 0xc7, 0xff, 0xff, 0xff, 0xff]);
    code.extend([0x48, 0x89, 0xe6, 0x31, 0xd2, 0x45, 0x31, 0xd2, 0x0f, 0x05]);
    code.extend([0x83, 0x3c, 0x24, 0]); // cmp dword [rsp], 0
    code.extend(end_with(NO_BARRIER));
    // write(1, said, length)
    code.extend([0xb8, 1, 0, 0, 0]);
    code.extend([0xbf, 1, 0, 0, 0]);
    // lea rsi, [rip + to the words], which follow the code
    code.extend([0x48, 0x8d, 0x35]);
    let lea_end = code.len() + 4;
    let code_len = lea_end + 5 + 2 + 5 + 5 + 2;
    code.extend(((code_len - lea_end) as u32).to_le_bytes());
    code.push(0xba);
    code.extend((SAID.len() as u32).to_le_bytes());
    code.extend([0x0f, 0x05]);
    // exit_group(STATUS)
    code.extend([0xb8, 231, 0, 0, 0]);
    code.extend([0xbf, STATUS, 0, 0, 0]);
    code.extend([0x0f, 0x05]);
    assert_eq!(code.len(), code_len);
    code
}

/// As above, for ARM64.
#[cfg(target_arch = "aarch64")]
fn code() -> Vec<u8> {
    /// `movz x<register>, #<value>`
    fn put(register: u32, value: u32) -> u32 {
        0xd280_0000 | value << 5 | register
    }
    /// `movk x<register>, #<value>, lsl #16`
    fn put_high(register: u32, value: u32) -> u32 {
        0xf2a0_0000 | value << 5 | register
    }
    const SVC: u32 = 0xd400_0001;
    const WAIT: u32 = 100_000_000;
    // mov x0, sp; nanosleep(x0, 0)
    let wait = [0x9100_03e0, put(1, 0), put(8, 101), SVC];
    let mut code = vec![
        // A tenth of a second, on the stack: sub sp, sp, #16; stp xzr, x9, [sp]
        0xd100_43ff,
        put(9, WAIT & 0xffff),
        put_high(9, WAIT >> 16),
        0xa900_27ff,
    ];
    code.extend(wait);
    code.extend([
        // clone(CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD, 0, 0, 0, 0): the
        // thread has its maker's stack pointer and uses no stack.
        put(0, 0x0f00),
        put_high(0, 1),
        put(1, 0),
        put(2, 0),
        put(3, 0),
        put(4, 0),
        put(8, 220),
        SVC,
        // The new thread, which finds 0: exit(0). Its maker goes on past it: cbnz x0
        0xb500_0000 | 4 << 5,
        put(0, 0),
        put(8, 93),
        SVC,
    ]);
    code.extend(wait);
    code.extend([
        // membarrier(REGISTER_PRIVATE_EXPEDITED, 0, 0)
        put(0, REGISTER_PRIVATE_EXPEDITED.into()),
        put(1, 0),
        put(2, 0),
        put(8, 283),
        SVC,
        // exit_group(NOT_REGISTERED), unless it returned 0: cbz x0
        0xb400_0000 | 4 << 5,
        put(0, NOT_REGISTERED.into()),
        put(8, 94),
        SVC,
        // clone(SIGCHLD, 0, 0, 0, 0): a new process, as fork() makes it.
        put(0, 17),
        put(1, 0),
        put(2, 0),
        put(3, 0),
        put(4, 0),
        put(8, 220),
        SVC,
        // The new process, which finds 0, ends with what its barrier returned. Its maker goes on
        // past it: cbnz x0
        0xb500_0000 | 8 << 5,
        put(0, PRIVATE_EXPEDITED.into()),
        put(1, 0),
        put(2, 0),
        put(8, 283),
        SVC,
        put(8, 93),
        SVC,
        // wait4(-1, sp, 0, 0): movn x0, #0; mov x1, sp
        0x9280_0000,
        0x9100_03e1,
        put(2, 0),
        put(3, 0),
        put(8, 260),
        SVC,
        // exit_group(NO_BARRIER), unless the status is 0: ldr w9, [sp]; cbz w9
        0xb940_03e9,
        0x3400_0009 | 4 << 5,
        put(0, NO_BARRIER.into()),
        put(8, 94),
        SVC,
        // write(1, said, length), with `adr x1` of the words behind the eight instructions
        put(0, 1),
        0x1000_0001 | 7 << 5,
        put(2, SAID.len() as u32),
        put(8, 64),
        SVC,
        // exit_group(STATUS)
        put(0, STATUS.into()),
        put(8, 94),
        SVC,
    ]);
    code.iter().flat_map(|it| it.to_le_bytes()).collect()
}

/// A static program of [`code`].
fn program() -> Vec<u8> {
    let mut code = code();
    code.extend(SAID);
    elf(&code, 0)
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr49_a_guest_program_runs_in_its_own_host_process_on_linux() {
    let said = run("guest-linux", &program());
    assert!(
        said.contains("Run /init as init process"),
        "the kernel did not start its first program"
    );
    assert!(
        said.contains(std::str::from_utf8(SAID).unwrap().trim_end()),
        "the program's line did not come out of the kernel's console"
    );
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "the program did not end with its status"
    );
}

// A program that reads the time through the vDSO the kernel gave it. It ends with status 7 when
// what the vDSO says is always between what two system calls say, and reading the time there
// took less than the calls, and with another one when not. It refers to nothing by address, and
// keeps what it needs on its stack.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".pushsection .rodata.reads_the_time,\"a\",@progbits",
    ".globl reads_the_time",
    ".globl reads_the_time_end",
    "reads_the_time:",
    // The vDSO's header is where the auxiliary vector says (33), after the environment.
    "mov rcx, [rsp]",
    "lea rsi, [rsp + rcx * 8 + 16]",
    "2: lodsq",
    "test rax, rax",
    "jnz 2b",
    "mov edi, 2",
    "3: lodsq",
    "mov rdx, rax",
    "lodsq",
    "test rdx, rdx",
    "jz 90f",
    "cmp rdx, 33",
    "jne 3b",
    "mov rbx, rax",
    // Its dynamic table (2), and there its table of symbols (4, 5, 6).
    "mov rsi, [rbx + 32]",
    "add rsi, rbx",
    "4: cmp dword ptr [rsi], 2",
    "je 5f",
    "add rsi, 56",
    "jmp 4b",
    "5: mov rsi, [rsi + 16]",
    "add rsi, rbx",
    "6: lodsq",
    "mov rdx, rax",
    "lodsq",
    "add rax, rbx",
    "cmp rdx, 4",
    "cmove r8, rax",
    "cmp rdx, 5",
    "cmove r9, rax",
    "cmp rdx, 6",
    "cmove r10, rax",
    "test rdx, rdx",
    "jnz 6b",
    "mov r8d, [r8 + 4]",
    "7: mov edi, 3",
    "test r8d, r8d",
    "jz 90f",
    "mov edi, [r10]",
    "add rdi, r9",
    "lea rsi, [rip + 95f]",
    "mov ecx, 21",
    "repe cmpsb",
    "je 8f",
    "add r10, 24",
    "dec r8d",
    "jmp 7b",
    "8: add rbx, [r10 + 8]",
    // r12 to r14: the times of a call, the vDSO and another call; r15: rounds.
    "and rsp, -16",
    "sub rsp, 32",
    "mov r15d, 10000",
    "9: call 80f",
    "mov r12, rax",
    "call 70f",
    "mov r13, rax",
    "call 80f",
    "mov edi, 4",
    "cmp r13, r12",
    "jb 90f",
    "cmp rax, r13",
    "jb 90f",
    "dec r15d",
    "jnz 9b",
    // How long ten thousand of each take.
    "call 80f",
    "mov r12, rax",
    "mov r15d, 10000",
    "22: call 80f",
    "dec r15d",
    "jnz 22b",
    "mov r13, rax",
    "mov r15d, 10000",
    "23: call 70f",
    "dec r15d",
    "jnz 23b",
    "sub rax, r13",
    "sub r13, r12",
    "mov edi, 5",
    "cmp rax, r13",
    "jae 90f",
    "mov edi, 7",
    // exit_group
    "90: mov eax, 231",
    "syscall",
    "ud2",
    // The monotonic time by the vDSO, in nanoseconds: all ones when it failed.
    "70: sub rsp, 24",
    "mov edi, 1",
    "mov rsi, rsp",
    "call rbx",
    "jmp 81f",
    // The same by a system call, clock_gettime.
    "80: sub rsp, 24",
    "mov eax, 228",
    "mov edi, 1",
    "mov rsi, rsp",
    "syscall",
    "81: test eax, eax",
    "jnz 82f",
    "imul rax, qword ptr [rsp], 1000000000",
    "add rax, [rsp + 8]",
    "add rsp, 24",
    "ret",
    "82: mov edi, 6",
    "jmp 90b",
    "95: .asciz \"__vdso_clock_gettime\"",
    "reads_the_time_end:",
    ".popsection",
);

#[cfg(target_arch = "x86_64")]
extern "C" {
    static reads_the_time: u8;
    static reads_the_time_end: u8;
}

// A program that prints the last lines of the boot before, the console's and then the programs', and
// writes ten thousand lines of its own to pmsg0. It makes that device itself, by the number the
// kernel says in /sys, as Android's init does: not every kernel has a file system that makes them.
// It ends with status 7, and with another one when a call failed: 2 and 3 are the mounts, 4 and 5
// the last lines, 6 and 8 opening and writing the device, 9 and 10 its number and making it.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".pushsection .rodata.keeps_lines,\"a\",@progbits",
    ".globl keeps_lines",
    ".globl keeps_lines_end",
    "keeps_lines:",
    "sub rsp, 4096",
    // mkdir, and mount the two file systems.
    "lea rdi, [rip + 90f]",
    "mov esi, 493",
    "mov eax, 83",
    "syscall",
    "lea rdi, [rip + 92f]",
    "mov esi, 493",
    "mov eax, 83",
    "syscall",
    "mov r12d, 2",
    "lea rsi, [rip + 90f]",
    "lea rdx, [rip + 91f]",
    "call 60f",
    "mov r12d, 3",
    "lea rsi, [rip + 92f]",
    "lea rdx, [rip + 93f]",
    "call 60f",
    "mov r12d, 4",
    "lea rdi, [rip + 94f]",
    "call 50f",
    "mov r12d, 5",
    "lea rdi, [rip + 95f]",
    "call 50f",
    // Reads the device's number, "<major>:0", into edx.
    "mov r12d, 9",
    "lea rdi, [rip + 98f]",
    "xor esi, esi",
    "mov eax, 2",
    "syscall",
    "test eax, eax",
    "js 70f",
    "mov edi, eax",
    "mov rsi, rsp",
    "mov edx, 16",
    "xor eax, eax",
    "syscall",
    "test rax, rax",
    "jle 70f",
    "xor edx, edx",
    "mov rsi, rsp",
    "3: movzx eax, byte ptr [rsi]",
    "inc rsi",
    "sub eax, 48",
    "cmp eax, 9",
    "ja 4f",
    "imul edx, edx, 10",
    "add edx, eax",
    "jmp 3b",
    // mknod(/pmsg0, S_IFCHR | 0600, major << 8)
    "4: shl edx, 8",
    "mov r12d, 10",
    "lea rdi, [rip + 96f]",
    "mov esi, 0x2180",
    "mov eax, 133",
    "syscall",
    "test eax, eax",
    "jnz 70f",
    // open(/pmsg0, O_WRONLY)
    "mov r12d, 6",
    "lea rdi, [rip + 96f]",
    "mov esi, 1",
    "mov eax, 2",
    "syscall",
    "test eax, eax",
    "js 70f",
    "mov ebx, eax",
    "mov r12d, 8",
    "mov r13d, 10000",
    "2: mov edi, ebx",
    "lea rsi, [rip + 97f]",
    "mov edx, 7",
    "mov eax, 1",
    "syscall",
    "cmp rax, 7",
    "jne 70f",
    "dec r13d",
    "jnz 2b",
    "mov r12d, 7",
    // exit_group
    "70: mov edi, r12d",
    "mov eax, 231",
    "syscall",
    "ud2",
    // Prints the file rdi names.
    "50: xor esi, esi",
    "mov eax, 2",
    "syscall",
    "test eax, eax",
    "js 70b",
    "mov edi, eax",
    "lea rsi, [rsp + 8]",
    "mov edx, 4000",
    "xor eax, eax",
    "syscall",
    "test rax, rax",
    "jle 70b",
    "mov rdx, rax",
    "mov edi, 1",
    "lea rsi, [rsp + 8]",
    "mov eax, 1",
    "syscall",
    "ret",
    // Mounts the file system rdx names at rsi.
    "60: mov rdi, rdx",
    "xor r10d, r10d",
    "xor r8d, r8d",
    "mov eax, 165",
    "syscall",
    "test eax, eax",
    "jnz 70b",
    "ret",
    "90: .asciz \"/last\"",
    "91: .asciz \"pstore\"",
    "92: .asciz \"/sys\"",
    "93: .asciz \"sysfs\"",
    "94: .asciz \"/last/console-ramoops-0\"",
    "95: .asciz \"/last/pmsg-ramoops-0\"",
    "96: .asciz \"/pmsg0\"",
    "98: .asciz \"/sys/class/pmsg/pmsg0/dev\"",
    "97: .ascii \"a line\\n\"",
    "keeps_lines_end:",
    ".popsection",
);

// As above, for ARM64.
#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    ".pushsection .rodata.keeps_lines,\"a\",@progbits",
    ".p2align 2",
    ".globl keeps_lines",
    ".globl keeps_lines_end",
    "keeps_lines:",
    "sub sp, sp, #4096",
    // mkdirat, and mount the two file systems. w20: the status of the step that fails.
    "mov x0, #-100",
    "adr x1, 90f",
    "mov x2, #493",
    "mov x8, #34",
    "svc #0",
    "mov x0, #-100",
    "adr x1, 92f",
    "mov x2, #493",
    "mov x8, #34",
    "svc #0",
    "mov w20, #2",
    "adr x1, 90f",
    "adr x2, 91f",
    "bl 60f",
    "mov w20, #3",
    "adr x1, 92f",
    "adr x2, 93f",
    "bl 60f",
    "mov w20, #4",
    "adr x1, 94f",
    "bl 50f",
    "mov w20, #5",
    "adr x1, 95f",
    "bl 50f",
    // Reads the device's number, "<major>:0", into w3.
    "mov w20, #9",
    "mov x0, #-100",
    "adr x1, 98f",
    "mov x2, #0",
    "mov x3, #0",
    "mov x8, #56",
    "svc #0",
    "tbnz w0, #31, 70f",
    "mov x1, sp",
    "mov x2, #16",
    "mov x8, #63",
    "svc #0",
    "cmp x0, #0",
    "b.le 70f",
    "mov w3, #0",
    "mov w5, #10",
    "mov x1, sp",
    "3: ldrb w4, [x1], #1",
    "sub w4, w4, #48",
    "cmp w4, #9",
    "b.hi 4f",
    "madd w3, w3, w5, w4",
    "b 3b",
    // mknodat(AT_FDCWD, /pmsg0, S_IFCHR | 0600, major << 8)
    "4: lsl w3, w3, #8",
    "mov w20, #10",
    "mov x0, #-100",
    "adr x1, 96f",
    "mov x2, #0x2180",
    "mov x8, #33",
    "svc #0",
    "cbnz w0, 70f",
    // openat(AT_FDCWD, /pmsg0, O_WRONLY, 0)
    "mov w20, #6",
    "mov x0, #-100",
    "adr x1, 96f",
    "mov x2, #1",
    "mov x3, #0",
    "mov x8, #56",
    "svc #0",
    "tbnz w0, #31, 70f",
    "mov w21, w0",
    "mov w20, #8",
    "mov w22, #10000",
    "2: mov w0, w21",
    "adr x1, 97f",
    "mov x2, #7",
    "mov x8, #64",
    "svc #0",
    "cmp x0, #7",
    "b.ne 70f",
    "subs w22, w22, #1",
    "b.ne 2b",
    "mov w20, #7",
    // exit_group
    "70: mov w0, w20",
    "mov x8, #94",
    "svc #0",
    "brk #0",
    // Prints the file x1 names.
    "50: mov x0, #-100",
    "mov x2, #0",
    "mov x3, #0",
    "mov x8, #56",
    "svc #0",
    "tbnz w0, #31, 70b",
    "mov x1, sp",
    "mov x2, #4000",
    "mov x8, #63",
    "svc #0",
    "cmp x0, #0",
    "b.le 70b",
    "mov x2, x0",
    "mov x0, #1",
    "mov x1, sp",
    "mov x8, #64",
    "svc #0",
    "ret",
    // Mounts the file system x2 names at x1.
    "60: mov x0, x2",
    "mov x3, #0",
    "mov x4, #0",
    "mov x8, #40",
    "svc #0",
    "cbnz w0, 70b",
    "ret",
    "90: .asciz \"/last\"",
    "91: .asciz \"pstore\"",
    "92: .asciz \"/sys\"",
    "93: .asciz \"sysfs\"",
    "94: .asciz \"/last/console-ramoops-0\"",
    "95: .asciz \"/last/pmsg-ramoops-0\"",
    "96: .asciz \"/pmsg0\"",
    "98: .asciz \"/sys/class/pmsg/pmsg0/dev\"",
    "97: .ascii \"a line\\n\"",
    "keeps_lines_end:",
    ".popsection",
);

extern "C" {
    static keeps_lines: u8;
    static keeps_lines_end: u8;
}

#[cfg(target_arch = "x86_64")]
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr49_a_guest_program_on_linux_reads_the_hosts_time_without_a_call() {
    // A host that sealed its vDSO does not let a process move it, and the guest makes the call.
    let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let vdso = smaps.split_once("[vdso]").expect("the host has no vDSO").1;
    let flags = vdso.lines().find(|line| line.starts_with("VmFlags:"));
    if flags.unwrap().split(' ').any(|flag| flag == "sl") {
        eprintln!("skipped: this host's vDSO is sealed");
        return;
    }
    // SAFETY: both are in the bytes of one section, in this order.
    let code = unsafe {
        let (start, end) = (&raw const reads_the_time, &raw const reads_the_time_end);
        std::slice::from_raw_parts(start, end as usize - start as usize)
    };
    let said = run("guest-linux-time", &elf(code, 0));
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "the program did not end with its status: 4 is a time out of order, 5 one that took long"
    );
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr21_what_guest_programs_wrote_last_outlives_the_kernel_and_the_next_boot_has_it() {
    use dsx_process::last_lines::{LastLines, OPTION, ROOM};
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("guest-linux-last-lines");
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let lines = LastLines::new(file);
    lines
        .begin(b"the console before\n", b"the programs before\n")
        .unwrap();
    // SAFETY: both are in the bytes of one section, in this order.
    let code = unsafe {
        let (start, end) = (&raw const keeps_lines, &raw const keeps_lines_end);
        std::slice::from_raw_parts(start, end as usize - start as usize)
    };
    let options = [OPTION, path.to_str().unwrap()];
    let said = run_with("guest-linux-lines", &elf(code, 0), &options, "");
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "a step of the program failed: its status says which"
    );
    assert!(said.contains("the console before") && said.contains("the programs before"));
    // The kernel's process is gone, and wrote more than there is room for: the newest are left.
    let written = "a line\n".repeat(10_000);
    let expected = &written.as_bytes()[written.len() - ROOM..];
    assert!(lines.left().unwrap().as_deref() == Some(expected));
}

/// Runs the kernel with `program` as its first, and gives what came out of its console.
fn run(name: &str, program: &[u8]) -> String {
    run_with(name, program, &[], "")
}

/// [`run`], with `options` for the kernel's program and `line` as the kernel's command line.
fn run_with(name: &str, program: &[u8], options: &[&str], line: &str) -> String {
    run_heard(name, program, options, line, |_, _| {})
}

/// What to do with the kernel's process, by its number, once its console showed a text.
type Meanwhile = (&'static str, Box<dyn FnOnce(u32) + Send>);

/// [`run_with`], and `meanwhile`.
fn run_meanwhile(
    name: &str,
    program: &[u8],
    options: &[&str],
    line: &str,
    mut meanwhile: Option<Meanwhile>,
) -> String {
    run_heard(name, program, options, line, move |kernel, said| {
        let shown = |text: &str| said.windows(text.len()).any(|it| it == text.as_bytes());
        if let Some((_, does)) = meanwhile.take_if(|(text, _)| shown(text)) {
            std::thread::spawn(move || does(kernel));
        }
    })
}

/// [`run_with`], which calls `heard` whenever the kernel wrote more, with its process and all it
/// wrote until then.
fn run_heard(
    name: &str,
    program: &[u8],
    options: &[&str],
    line: &str,
    mut heard: impl FnMut(u32, &[u8]) + Send + 'static,
) -> String {
    let image = std::env::var_os("DSX_TEST_KERNEL_IMAGE").expect("DSX_TEST_KERNEL_IMAGE");
    let kernel = std::env::var_os("DSX_TEST_PROCESS_KERNEL").expect("DSX_TEST_PROCESS_KERNEL");
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let files = folder.join("first.cpio");
    std::fs::write(&files, first_files::with_init(program)).unwrap();

    let mut command = Command::new(kernel);
    command.arg("--first-files").arg(&files);
    command.args(options).arg(image);
    if !line.is_empty() {
        command.arg(line);
    }
    let mut run = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the kernel's process did not start");
    let pid = run.id() as libc::pid_t;
    let (mut out, mut errors) = (run.stdout.take().unwrap(), run.stderr.take().unwrap());
    let (send, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut said, mut some) = (Vec::new(), [0; 4096]);
        while let Ok(count @ 1..) = out.read(&mut some) {
            said.extend(&some[..count]);
            heard(pid as u32, &said);
        }
        let mut told = Vec::new();
        let _ = errors.read_to_end(&mut told);
        let _ = send.send((said, told, run.wait()));
    });
    let (said, told, status) = match ended.recv_timeout(Duration::from_secs(120)) {
        Ok(ended) => ended,
        Err(_) => {
            // SAFETY: plain values; the process is this test's child, not waited for yet.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            ended.recv().unwrap()
        }
    };
    let said = String::from_utf8_lossy(&said);
    let told = String::from_utf8_lossy(&told);
    println!("{said}\n{told}\nthe kernel's process ended: {status:?}");
    assert!(
        !told.contains("hosted: a processor stands still:"),
        "a processor of the kernel stood still"
    );
    // A status has room for one of the two, and the number of an error may be any.
    let wrong = said.lines().find_map(|line| line.split_once(WRONG));
    if let Some((_, step)) = wrong {
        panic!("{WRONG}{step}: its status is the number of the error the step had");
    }
    said.into_owned()
}

/// The first byte of the file that stands for a device's memory, and what the processes of
/// [`device_program`] write behind it.
const FILLED: u8 = 0x5a;
const WRITTEN: [u8; 3] = [0x21, 0x33, 0x42];
/// What a process is ended by that touches an address where it has nothing (SIGSEGV).
const NOTHING_THERE: u64 = 11;

/// A program that maps the memory of the host's render node of minor number `minor`, makes a
/// process, and has both use the memory. The new one takes its map away and touches the place.
/// The first gives its map other rights, moves it, and makes another process, which goes on with
/// this same program: that finds the node made already, and touches the place where the map was.
/// Then the guest's kernel copies between the device's memory and its own: a call reads its
/// argument there, another writes its answer there across two pages, and the program reads and
/// writes the memory through its own `/proc/self/mem`. The first writes [`SAID`] at last and ends
/// with [`STATUS`].
fn device_program(minor: u64) -> Vec<u8> {
    const HERE: u64 = -100i64 as u64;
    const PAGE: u64 = 4096;
    const SIZE: u64 = 2 * PAGE;
    const AT: u64 = 0x1000_0000;
    const WORD: u64 = 0x1100_0000;
    const MOVED: u64 = 0x1200_0000;
    let (node, init) = (b"/gpu\0", b"/init\0");
    let (look, proc, mem) = (b"/look\0", b"proc\0", b"/look/self/mem\0");
    let node_at = BASE + HEADERS;
    let init_at = node_at + node.len() as u64;
    let look_at = init_at + init.len() as u64;
    let proc_at = look_at + look.len() as u64;
    let mem_at = proc_at + proc.len() as u64;
    let said_at = mem_at + mem.len() as u64;

    let mut steps = Steps::default();
    // A character device that everybody may read and write, of DRM's major number.
    steps.call(
        number::MKNODAT,
        &[HERE, node_at, 0o020_666, 226 << 8 | minor],
    );
    let mut second = Steps::default();
    second.read(MOVED);
    second.call(number::EXIT_GROUP, &[90]);
    // EEXIST
    steps.branch(-17i64 as u64, true, &second);
    steps.expect(0, 91);
    // To read and write: the first descriptor after the three the program has.
    steps.call(number::OPENAT, &[HERE, node_at, 2, 0]);
    steps.expect(3, 92);
    // Shared, and at that address.
    steps.call(number::MMAP, &[AT, SIZE, 3, 0x11, 3, 0]);
    steps.expect(AT, 93);
    // Memory of its own for wait4's word.
    steps.call(number::MMAP, &[WORD, PAGE, 3, 0x32, u64::MAX, 0]);
    steps.expect(WORD, 94);
    steps.read(AT);
    steps.expect(FILLED.into(), 95);
    steps.write(AT + 1, WRITTEN[0]);

    // The new process has the maker's map, and the same memory in it.
    let mut child = Steps::default();
    child.read(AT + 1);
    child.expect(WRITTEN[0].into(), 80);
    child.write(AT + 2, WRITTEN[1]);
    child.call(number::MUNMAP, &[AT, SIZE]);
    child.expect(0, 81);
    child.read(AT);
    child.call(number::EXIT_GROUP, &[82]);
    // SIGCHLD
    steps.call(number::CLONE, &[17, 0, 0, 0, 0]);
    steps.branch(0, true, &child);
    // Its own is there after the new process was made, before it waits for that.
    steps.read(AT);
    steps.expect(FILLED.into(), 96);
    // How a new process ended: by the signal, or with a status of its own.
    let ended_there = |steps: &mut Steps, otherwise: u64| {
        steps.call(number::WAIT4, &[u64::MAX, WORD, 0, 0]);
        steps.read(WORD + 1);
        steps.expect(0, otherwise);
        steps.read(WORD);
        steps.expect(NOTHING_THERE, otherwise + 1);
    };
    ended_there(&mut steps, 97);
    steps.read(AT + 2);
    steps.expect(WRITTEN[1].into(), 99);

    // To read alone, and to write again.
    steps.call(number::MPROTECT, &[AT, SIZE, 1]);
    steps.expect(0, 100);
    steps.read(AT);
    steps.expect(FILLED.into(), 101);
    steps.call(number::MPROTECT, &[AT, SIZE, 3]);
    steps.expect(0, 102);
    steps.write(AT + 3, WRITTEN[2]);
    // MREMAP_MAYMOVE | MREMAP_FIXED
    steps.call(number::MREMAP, &[AT, SIZE, SIZE, 3, MOVED]);
    steps.expect(MOVED, 103);
    steps.read(MOVED + 3);
    steps.expect(WRITTEN[2].into(), 104);
    // A process that nobody was made from goes on with a program in the same host process.
    let mut child = Steps::default();
    child.read(MOVED);
    child.expect(FILLED.into(), 83);
    child.call(number::EXECVE, &[init_at, 0, 0]);
    child.call(number::EXIT_GROUP, &[84]);
    steps.call(number::CLONE, &[17, 0, 0, 0, 0]);
    steps.branch(0, true, &child);
    ended_there(&mut steps, 105);
    steps.read(MOVED);
    steps.expect(FILLED.into(), 107);
    // The guest's kernel reads what is written into a pipe from the device's memory, and writes
    // what is read from it there, over the end of a page.
    steps.call(number::PIPE2, &[WORD + 16, 0]);
    steps.expect(0, 108);
    steps.call(number::WRITE, &[5, MOVED, 4]);
    steps.expect(4, 109);
    steps.call(number::READ, &[4, MOVED + PAGE - 2, 4]);
    steps.expect(4, 110);
    steps.read(MOVED + PAGE + 1);
    steps.expect(WRITTEN[2].into(), 111);
    // It does the same for a process that reaches memory by its address.
    steps.call(number::MKDIRAT, &[HERE, look_at, 0o755]);
    steps.expect(0, 112);
    steps.call(number::MOUNT, &[proc_at, look_at, proc_at, 0, 0]);
    steps.expect(0, 113);
    steps.call(number::OPENAT, &[HERE, mem_at, 2, 0]);
    steps.expect(6, 114);
    steps.call(number::PREAD64, &[6, WORD + 32, 4, MOVED]);
    steps.expect(4, 115);
    steps.read(WORD + 33);
    steps.expect(WRITTEN[0].into(), 116);
    steps.call(number::PWRITE64, &[6, WORD + 32, 4, MOVED + 8]);
    steps.expect(4, 117);
    steps.read(MOVED + 10);
    steps.expect(WRITTEN[1].into(), 118);
    steps.call(number::WRITE, &[1, said_at, SAID.len() as u64]);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);

    let mut code = [&node[..], init, look, proc, mem, SAID].concat();
    // An instruction of ARM64 is at a multiple of four.
    code.resize(code.len().next_multiple_of(4), 0);
    let entry = code.len() as u64;
    code.extend(steps.0);
    elf(&code, entry)
}

/// What the program of the next test says once the process it made waits in the kernel.
const ASLEEP: &str = "the new process is about to wait";

/// A program that makes a process, which computes for a while, says [`ASLEEP`] and waits for what nobody
/// writes into a pipe. The program writes [`SAID`] and ends with [`STATUS`] once that one was killed.
fn waits_for_ever() -> Vec<u8> {
    const WORD: u64 = 0x1100_0000;
    let text = format!("{ASLEEP}\n");
    let said_at = BASE + HEADERS + text.len() as u64;
    let mut steps = Steps::default();
    steps.call(number::MMAP, &[WORD, 4096, 3, 0x32, u64::MAX, 0]);
    steps.expect(WORD, 120);
    steps.call(number::PIPE2, &[WORD + 16, 0]);
    steps.expect(0, 121);
    steps.read(WORD + 16);
    steps.expect(3, 122);
    let mut child = Steps::default();
    child.computes(1 << 30);
    child.call(number::WRITE, &[1, BASE + HEADERS, text.len() as u64]);
    child.call(number::READ, &[3, WORD + 32, 1]);
    child.call(number::EXIT_GROUP, &[123]);
    // SIGCHLD
    steps.call(number::CLONE, &[17, 0, 0, 0, 0]);
    steps.branch(0, true, &child);
    steps.call(number::WAIT4, &[u64::MAX, WORD, 0, 0]);
    // By the signal, and not by itself.
    steps.read(WORD);
    steps.expect(9, 124);
    steps.call(number::WRITE, &[1, said_at, SAID.len() as u64]);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let mut code = [text.as_bytes(), SAID].concat();
    code.resize(code.len().next_multiple_of(4), 0);
    let entry = code.len() as u64;
    code.extend(steps.0);
    elf(&code, entry)
}

/// The parent of `process`, and the processor time it had, as the host counts it.
fn known(process: u32) -> Option<(u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{process}/stat")).ok()?;
    // The name may have any sign in it.
    let words: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some((words[1].parse().ok()?, words[11].parse().ok()?))
}

/// Something of the host's ends the host process of a program whose only thread waits in the kernel. The
/// kernel ends the program, and who waits for it hears so: the thread itself is never to run again.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn x_fr35_the_kernel_ends_a_program_whose_process_is_gone_as_it_waits() {
    let ends = |kernel: u32| {
        // It is in the kernel by then. Before that its thread would find out by itself.
        std::thread::sleep(Duration::from_secs(1));
        let below = |mut process: u32| loop {
            match known(process) {
                Some((parent, _)) if parent == kernel => return true,
                Some((parent, _)) if parent > 1 => process = parent,
                _ => return false,
            }
        };
        let all = std::fs::read_dir("/proc").unwrap();
        let busiest = all
            .filter_map(|it| it.ok()?.file_name().to_str()?.parse().ok())
            .filter(|&it| below(it))
            .max_by_key(|&it| known(it).map(|(_, time)| time))
            .expect("the guest has processes");
        println!("host process {busiest} is killed: {:?}", known(busiest));
        // SAFETY: a plain call on a process of the kernel's process, which this test started.
        assert_eq!(unsafe { libc::kill(busiest as i32, libc::SIGKILL) }, 0);
    };
    let said = run_meanwhile(
        "guest-gone",
        &waits_for_ever(),
        &[],
        "",
        Some((ASLEEP, Box::new(ends))),
    );
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "nobody heard that the program was gone"
    );
}

/// The render node of the tests is one file, which a test fills as it needs it. Who holds this has
/// it alone: the tests of this file run at once, and one that made it shorter meanwhile would take
/// the memory away from under the other's program.
static NODE: Mutex<()> = Mutex::new(());

/// The render node, for as long as the first part is kept.
fn node() -> (MutexGuard<'static, ()>, PathBuf) {
    // A test that failed while it held the node left nothing the next one needs.
    let alone = NODE.lock().unwrap_or_else(|failed| failed.into_inner());
    let node = std::env::var_os("DSX_TEST_NODE").expect("DSX_TEST_NODE");
    (alone, node.into())
}

/// The host's kernel maps a device's memory in a guest process, and the guest's kernel has no
/// page of it. A file stands for the render node, which the host's kernel maps the same way.
#[test]
#[ignore = "needs a kernel image, a static host process and a file as a render node (.github/scripts/kernel/with-node.sh)"]
fn fr49_a_devices_memory_outlives_a_fork_and_goes_with_its_map() {
    let (_alone, node) = node();
    let name = node.file_name().unwrap().to_str().unwrap();
    let minor = name.strip_prefix("renderD").unwrap().parse().unwrap();
    let mut filled = vec![0; 8192];
    filled[0] = FILLED;
    std::fs::write(&node, filled).unwrap();
    let said = run("guest-device", &device_program(minor));
    assert!(
        said.contains(std::str::from_utf8(SAID).unwrap().trim_end()),
        "the program did not come to its end"
    );
    let left = std::fs::read(&node).unwrap();
    assert_eq!(left[1..4], WRITTEN, "the processes used another memory");
    assert_eq!(left[4094..4098], left[..4], "what a read wrote there");
    assert_eq!(left[8..12], left[..4], "what was written by address");
}

/// What the file of the host says that [`memory_program`] reads, and a byte of the disk's first
/// page, whose first word is 0.
const WORDS: &[u8] = b"from the host\n";
const MARK: usize = 8;

/// A program whose calls use memory that the host's kernel does not find: pages nobody touched,
/// and one that a new process shares until it is written. Then a thread sleeps on a futex that is
/// not private while the disk's first page is read straight into the futex's page, which takes the
/// page into the guest's kernel and back, and a wake has to find the thread. It ends with
/// [`STATUS`], or says the step that went wrong.
fn memory_program() -> Vec<u8> {
    const HERE: u64 = -100i64 as u64;
    const PAGE: u64 = 4096;
    const AT: u64 = 0x1000_0000;
    const PAGES: u64 = 16;
    const FUTEX: u64 = libc::SYS_futex as u64;
    const PREAD: u64 = libc::SYS_pread64 as u64;
    const WAIT: u64 = libc::FUTEX_WAIT as u64;
    const WAKE: u64 = libc::FUTEX_WAKE as u64;
    const PRIVATE: u64 = libc::FUTEX_PRIVATE_FLAG as u64;
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    let failed = |error: i32| -i64::from(error) as u64;
    let page = |index: u64| AT + index * PAGE;

    let mut data = Vec::new();
    let mut place = |bytes: &[u8]| {
        let at = BASE + HEADERS + data.len() as u64;
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(8), 0);
        at
    };
    let time = |seconds: u64, nanoseconds: u64| {
        [seconds.to_le_bytes(), nanoseconds.to_le_bytes()].concat()
    };
    let tenth = place(&time(0, 100_000_000));
    let minute = place(&time(60, 0));
    // A name of its own: a kernel for tests has folders built in, as /host.
    let folder = place(b"/words\0");
    let shared = place(b"shared\0");
    let kind = place(b"hosted\0");
    let options = place(b"uid=0,gid=0\0");
    let file = place(b"/words/words.txt\0");
    let disk = place(b"/disk\0");

    let mut steps = Steps::default();
    // To read and write, private, anonymous and at that address: nothing is there yet.
    steps.call(number::MMAP, &[AT, PAGES * PAGE, 3, 0x32, u64::MAX, 0]);
    steps.expect(AT, 20);
    steps.call(libc::SYS_mkdirat as u64, &[HERE, folder, 0o755]);
    steps.expect(0, 21);
    steps.call(libc::SYS_mount as u64, &[shared, folder, kind, 0, options]);
    steps.expect(0, 22);
    // The first descriptor after the three the program has.
    steps.call(number::OPENAT, &[HERE, file, 0, 0]);
    steps.expect(3, 23);
    // The guest's kernel makes the first read, and lets those that follow pass.
    steps.call(PREAD, &[3, page(0), 8, 0]);
    steps.expect(8, 24);
    steps.call(PREAD, &[3, page(1), 8, 0]);
    steps.expect(8, 25);
    steps.read(page(1));
    steps.expect(WORDS[0].into(), 26);
    // Half in one page and half in the next, of which only the first is there.
    steps.write(page(2), 1);
    steps.call(PREAD, &[3, page(3) - 4, 8, 0]);
    steps.expect(8, 27);
    steps.read(page(3));
    steps.expect(WORDS[4].into(), 28);

    // The word is 0, as in every new page.
    steps.call(FUTEX, &[page(4), WAIT | PRIVATE, 1, 0]);
    steps.expect(failed(libc::EAGAIN), 29);
    steps.call(FUTEX, &[page(5), WAIT | PRIVATE, 0, tenth]);
    steps.expect(failed(libc::ETIMEDOUT), 30);

    // A new process shares the page, so nobody writes it before the guest's kernel copied it.
    steps.write(page(6), 1);
    let mut child = Steps::default();
    child.call(number::EXIT_GROUP, &[0]);
    // SIGCHLD
    steps.call(number::CLONE, &[17, 0, 0, 0, 0]);
    steps.branch(0, true, &child);
    let clock = libc::CLOCK_MONOTONIC as u64;
    steps.call(libc::SYS_clock_gettime as u64, &[clock, page(6)]);
    steps.expect(0, 31);

    // The disk, past the guest's cache.
    steps.call(number::MKNODAT, &[HERE, disk, 0o060_600, 259 << 8]);
    steps.expect(0, 32);
    steps.call(number::OPENAT, &[HERE, disk, libc::O_DIRECT as u64, 0]);
    steps.expect(4, 33);
    let (word, woken) = (page(8), page(9));
    steps.write(woken, 0);
    let mut thread = Steps::default();
    thread.call(FUTEX, &[word, WAIT, 0, minute]);
    thread.expect(0, 40);
    thread.write(woken, 1);
    thread.call(libc::SYS_exit as u64, &[0]);
    steps.call(number::CLONE, &[THREAD, 0, 0, 0, 0]);
    steps.branch(0, true, &thread);
    let mut a_while = Steps::default();
    a_while.call(libc::SYS_nanosleep as u64, &[tenth, 0]);
    // The thread sleeps by then. If it does not yet, the wake finds nobody and is made again.
    steps.0.extend(&a_while.0);
    let mut moved = Steps::default();
    moved.call(PREAD, &[4, word, PAGE, 0]);
    moved.expect(PAGE, 34);
    moved.read(word + MARK as u64);
    moved.expect(FILLED.into(), 35);
    moved.call(FUTEX, &[word, WAKE, 1]);
    steps.until(1, &moved);
    let mut looked = a_while;
    looked.read(woken);
    steps.until(1, &looked);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);

    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr49_a_passed_call_finds_the_programs_memory_and_a_wake_its_thread_wherever_the_page_is() {
    let shared = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("guest-memory-shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("words.txt"), WORDS).unwrap();
    let mut disk = vec![0; 1 << 20];
    disk[MARK] = FILLED;
    std::fs::write(shared.join("disk.img"), disk).unwrap();
    let said = run_with(
        "guest-memory",
        &memory_program(),
        &["--folder", &format!("shared={}", shared.display())],
        "hosted_disk_writable=spare=shared/disk.img",
    );
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "the program did not come to its end"
    );
}

/// An address and a port as the guest's kernel takes them (`struct sockaddr_in`).
fn socket_address(at: std::net::SocketAddrV4) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..2].copy_from_slice(&(libc::AF_INET as u16).to_le_bytes());
    bytes[2..4].copy_from_slice(&at.port().to_be_bytes());
    bytes[4..8].copy_from_slice(&at.ip().octets());
    bytes
}

/// A program that listens and takes datagrams at every address of `port`, connects to `caller` to
/// say so, and writes [`SAID`] to who comes. It ends with [`STATUS`], or says the step
/// that went wrong.
fn listening_program(port: u16, caller: std::net::SocketAddrV4) -> Vec<u8> {
    let every = std::net::SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, port);
    let (every_at, caller_at) = (BASE + HEADERS, BASE + HEADERS + 16);
    let said_at = caller_at + 16;
    let mut data = [socket_address(every), socket_address(caller)].concat();
    data.extend(SAID);
    let (inet, stream) = (libc::AF_INET as u64, libc::SOCK_STREAM as u64);

    let mut steps = Steps::default();
    // The first descriptor after the three the program has.
    steps.call(libc::SYS_socket as u64, &[inet, stream, 0]);
    steps.expect(3, 20);
    steps.call(libc::SYS_bind as u64, &[3, every_at, 16]);
    steps.expect(0, 21);
    steps.call(libc::SYS_listen as u64, &[3, 1]);
    steps.expect(0, 22);
    steps.call(libc::SYS_socket as u64, &[inet, libc::SOCK_DGRAM as u64, 0]);
    steps.expect(4, 23);
    steps.call(libc::SYS_bind as u64, &[4, every_at, 16]);
    steps.expect(0, 24);
    steps.call(libc::SYS_socket as u64, &[inet, stream, 0]);
    steps.expect(5, 25);
    steps.call(libc::SYS_connect as u64, &[5, caller_at, 16]);
    steps.expect(0, 26);
    steps.call(libc::SYS_accept4 as u64, &[3, 0, 0, 0]);
    steps.expect(6, 27);
    steps.call(number::WRITE, &[6, said_at, SAID.len() as u64]);
    steps.expect(SAID.len() as u64, 28);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);

    // An instruction of ARM64 is at a multiple of four.
    data.resize(data.len().next_multiple_of(4), 0);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

/// Its own process makes the sockets for each address, while the thread that listens waits.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr28_a_guest_program_listens_at_a_port_the_host_has_at_localhost() {
    use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
    // Choosing the address sends nothing.
    let own = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    own.connect("192.0.2.1:9").unwrap();
    let IpAddr::V4(own) = own.local_addr().unwrap().ip() else {
        panic!("an address of IPv4 was asked for");
    };
    let (host, _datagrams) = (0..1000)
        .find_map(|_| {
            let host = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let datagrams = UdpSocket::bind(host.local_addr().unwrap()).ok()?;
            Some((host, datagrams))
        })
        .expect("the host gives no port for both");
    let port = host.local_addr().unwrap().port();
    let caller = TcpListener::bind((own, 0)).unwrap();
    let caller_at = SocketAddrV4::new(own, caller.local_addr().unwrap().port());
    let (tell, heard) = std::sync::mpsc::channel();
    // It waits for the guest, and ends with the test when the guest never comes.
    std::thread::spawn(move || {
        let _guest = caller.accept();
        let mut said = Vec::new();
        let came = TcpStream::connect((own, port)).and_then(|mut it| it.read_to_end(&mut said));
        let _ = tell.send(came.map(|_| said));
    });
    let said = run("guest-listens", &listening_program(port, caller_at));
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "the program did not come to its end"
    );
    let heard = heard.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(heard.unwrap(), SAID);
}

/// A program that asks the server at port 53 of its own address for `localhost`, in a datagram,
/// again and again: until it was answered once, or with `until_nobody` until it hears that there
/// is nobody to answer. An answer that does not come within ten seconds is a failure. With
/// `until_nobody` it has a connection to the same server too, so that who answers runs all along.
/// It ends with [`STATUS`], or says the step that went wrong.
fn names_program(until_nobody: bool) -> Vec<u8> {
    use dsx_names::wire::{self, Name, TYPE_A};
    const PAGE: u64 = 4096;
    const AT: u64 = 0x1000_0000;
    let failed = |error: i32| -i64::from(error) as u64;
    let mut data = Vec::new();
    let mut place = |bytes: &[u8]| {
        let at = BASE + HEADERS + data.len() as u64;
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(8), 0);
        at
    };
    let name = Name::from_dotted("localhost").unwrap();
    let query = wire::encode(&wire::query(1, &name, TYPE_A));
    let asked = place(&query);
    // struct sockaddr_in: 127.0.0.1, port 53.
    let server = place(&[2, 0, 0, 53, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    // struct ifreq: the loopback device, up.
    let mut device = [0; 40];
    device[..2].copy_from_slice(b"lo");
    device[16] = libc::IFF_UP as u8;
    let device = place(&device);
    let ten_seconds = place(&[10u64.to_le_bytes(), 0u64.to_le_bytes()].concat());

    let (inet, datagrams, stream) = (
        libc::AF_INET as u64,
        libc::SOCK_DGRAM as u64,
        libc::SOCK_STREAM as u64,
    );
    let (socket, connect) = (libc::SYS_socket as u64, libc::SYS_connect as u64);
    let mut steps = Steps::default();
    // To read and write, private, anonymous and at that address, for the answer.
    steps.call(number::MMAP, &[AT, PAGE, 3, 0x32, u64::MAX, 0]);
    steps.expect(AT, 20);
    // The first descriptors after the three the program has.
    steps.call(socket, &[inet, datagrams, 0]);
    steps.expect(3, 21);
    steps.call(libc::SYS_ioctl as u64, &[3, libc::SIOCSIFFLAGS, device]);
    steps.expect(0, 22);
    steps.call(connect, &[3, server, 16]);
    steps.expect(0, 23);
    steps.call(
        libc::SYS_setsockopt as u64,
        &[
            3,
            libc::SOL_SOCKET as u64,
            libc::SO_RCVTIMEO as u64,
            ten_seconds,
            16,
        ],
    );
    steps.expect(0, 24);
    let mut end = Steps::default();
    end.call(number::EXIT_GROUP, &[STATUS.into()]);
    let mut late = Steps::default();
    late.call(number::EXIT_GROUP, &[25]);
    let mut refused = Steps::default();
    refused.call(number::EXIT_GROUP, &[31]);
    let length = query.len() as u64;
    let mut once = Steps::default();
    // The error of the question before may be heard as the next is sent.
    once.call(libc::SYS_sendto as u64, &[3, asked, length, 0, 0, 0]);
    once.branch(failed(libc::ECONNREFUSED), true, &end);
    once.expect(length, 26);
    once.call(libc::SYS_recvfrom as u64, &[3, AT, PAGE, 0, 0, 0]);
    once.branch(failed(libc::EAGAIN), true, &late);
    if until_nobody {
        steps.call(socket, &[inet, stream, 0]);
        steps.expect(4, 27);
        steps.call(connect, &[4, server, 16]);
        steps.expect(0, 28);
        steps.until(failed(libc::ECONNREFUSED), &once);
    } else {
        steps.0.extend(once.0);
        steps.branch(failed(libc::ECONNREFUSED), true, &refused);
        // The answer to this question, by its ID.
        steps.read(AT + 1);
        steps.expect(1, 32);
        // An answer (QR, RD and RA) without an error. Whether it says that it has authority (AA) is
        // the host's resolver's to say, as systemd's does of this name.
        let mut without = Steps::default();
        without.expect(0x81, 29);
        steps.read(AT + 2);
        steps.branch(0x85, false, &without);
        steps.read(AT + 3);
        steps.expect(0x80, 30);
    }
    steps.0.extend(end.0);

    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

fn ended_well(said: &str) -> bool {
    said.contains(&format!(
        "Attempted to kill init! exitcode=0x{:08x}",
        u32::from(STATUS) << 8
    ))
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr28_a_guest_program_on_linux_has_names_answered() {
    let said = run("guest-names", &names_program(false));
    assert!(ended_well(&said), "the program did not come to its end");
}

/// Who answers names is killed whenever it is seen, until the guest's program has a question
/// that it had not answered. The program hears an error then, and does not wait.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr28_a_guest_program_hears_at_once_that_who_answers_names_died() {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let over = done.clone();
    let killer = std::thread::spawn(move || {
        let mut killed = 0;
        while !over.load(std::sync::atomic::Ordering::Relaxed) {
            for entry in std::fs::read_dir("/proc").unwrap().flatten() {
                let name = entry.file_name();
                let Some(pid) = name.to_str().and_then(|it| it.parse().ok()) else {
                    continue;
                };
                let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                if line.ends_with(b"/dsx-process-host\0--answers\0") {
                    // SAFETY: plain values.
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                    killed += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        killed
    });
    let said = run("guest-names-gone", &names_program(true));
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    println!("killed {} times", killer.join().unwrap());
    assert!(
        ended_well(&said),
        "its status says which step went wrong: 25 is a question that nobody answered or refused"
    );
}

/// What [`looked_at_program`] says once it runs, and then waits.
const LOOK: &[u8] = b"fr49: look at this process now\n";

/// A program that uses a page of its own, says [`LOOK`] and sleeps.
fn looked_at_program() -> Vec<u8> {
    const AT: u64 = 0x1000_0000;
    let mut data = LOOK.to_vec();
    data.resize(data.len().next_multiple_of(8), 0);
    let long = BASE + HEADERS + data.len() as u64;
    data.extend(600u64.to_le_bytes());
    data.extend(0u64.to_le_bytes());
    let mut steps = Steps::default();
    // To read and write, private, anonymous and at that address.
    steps.call(number::MMAP, &[AT, 4096, 3, 0x32, u64::MAX, 0]);
    steps.expect(AT, 20);
    steps.write(AT, 1);
    steps.call(number::WRITE, &[1, BASE + HEADERS, LOOK.len() as u64]);
    steps.expect(LOOK.len() as u64, 21);
    steps.call(libc::SYS_nanosleep as u64, &[long, 0]);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

/// A program that reads a host's file from its start to its end (descriptor 3), another at a place it
/// names (4), and one more like that, which it closes (5). Then it says [`LOOK`] and sleeps.
fn reads_program() -> Vec<u8> {
    const HERE: u64 = -100i64 as u64;
    const AT: u64 = 0x1000_0000;
    let mut data = LOOK.to_vec();
    let mut place = |bytes: &[u8]| {
        data.resize(data.len().next_multiple_of(8), 0);
        let at = BASE + HEADERS + data.len() as u64;
        data.extend(bytes);
        at
    };
    let long = place(&[600u64.to_le_bytes(), 0u64.to_le_bytes()].concat());
    let folder = place(b"/words\0");
    let shared = place(b"shared\0");
    let kind = place(b"hosted\0");
    let options = place(b"uid=0,gid=0\0");
    let file = place(b"/words/words.txt\0");
    data.resize(data.len().next_multiple_of(8), 0);
    let words = WORDS.len() as u64;

    let mut steps = Steps::default();
    // To read and write, private, anonymous and at that address.
    steps.call(number::MMAP, &[AT, 4096, 3, 0x32, u64::MAX, 0]);
    steps.expect(AT, 20);
    steps.call(libc::SYS_mkdirat as u64, &[HERE, folder, 0o755]);
    steps.expect(0, 21);
    steps.call(libc::SYS_mount as u64, &[shared, folder, kind, 0, options]);
    steps.expect(0, 22);
    for descriptor in 3..=5 {
        steps.call(number::OPENAT, &[HERE, file, 0, 0]);
        steps.expect(descriptor, 23);
    }
    steps.call(libc::SYS_read as u64, &[3, AT, 4096]);
    steps.expect(words, 24);
    steps.call(libc::SYS_read as u64, &[3, AT, 4096]);
    steps.expect(0, 25);
    for descriptor in [4, 5] {
        steps.call(libc::SYS_pread64 as u64, &[descriptor, AT, 4096, 0]);
        steps.expect(words, 26);
    }
    steps.call(libc::SYS_close as u64, &[5]);
    steps.expect(0, 27);
    steps.call(number::WRITE, &[1, BASE + HEADERS, LOOK.len() as u64]);
    steps.expect(LOOK.len() as u64, 28);
    steps.call(libc::SYS_nanosleep as u64, &[long, 0]);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

/// The host process of a guest process has a file of the host's only for calls that can use it there,
/// which are those that name their place, and no more once the program closed it.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr1_a_file_is_handed_over_only_for_calls_that_name_a_place_in_it() {
    let shared = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("guest-reads-shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("words.txt"), WORDS).unwrap();
    let folder = format!("shared={}", shared.display());
    let options = ["--folder", &folder];
    while_runs("guest-reads", &reads_program(), &options, |guest| {
        let guests_from = dsx_syscall::trap::guests_from().unwrap();
        let has = |descriptor: u64| {
            let theirs = guests_from + descriptor;
            let what = std::fs::read_link(format!("/proc/{guest}/fd/{theirs}"));
            println!("descriptor {descriptor}: {what:?}");
            what.is_ok_and(|what| what.ends_with("words.txt"))
        };
        assert_eq!([3, 4, 5].map(has), [false, true, false]);
    });
}

/// How many threads [`threads_program`] makes that end before the next.
const THREADS: u32 = 1_000;

/// A program that makes [`THREADS`] threads one after the other, each of which ends, and one more that
/// sleeps. Then it says [`LOOK`] and sleeps as well.
fn threads_program() -> Vec<u8> {
    const AT: u64 = 0x1000_0000;
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    let mut data = LOOK.to_vec();
    data.resize(data.len().next_multiple_of(8), 0);
    let long = BASE + HEADERS + data.len() as u64;
    data.extend(600u64.to_le_bytes());
    data.extend(0u64.to_le_bytes());
    let begins = |then: &dyn Fn(&mut Steps)| {
        let mut thread = Steps::default();
        thread.write(AT, 1);
        then(&mut thread);
        thread.call(libc::SYS_exit as u64, &[0]);
        let mut steps = Steps::default();
        steps.write(AT, 0);
        steps.call(number::CLONE, &[THREAD, 0, 0, 0, 0]);
        steps.branch(0, true, &thread);
        let mut runs = Steps::default();
        runs.read(AT);
        steps.until(1, &runs);
        steps
    };
    let mut steps = Steps::default();
    // To read and write, private, anonymous and at that address.
    steps.call(number::MMAP, &[AT, 4096, 3, 0x32, u64::MAX, 0]);
    steps.expect(AT, 20);
    steps.times(THREADS, &begins(&|_| {}));
    let sleeps = |steps: &mut Steps| steps.call(libc::SYS_nanosleep as u64, &[long, 0]);
    steps.0.extend(begins(&sleeps).0);
    steps.call(number::WRITE, &[1, BASE + HEADERS, LOOK.len() as u64]);
    steps.expect(LOOK.len() as u64, 21);
    sleeps(&mut steps);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

/// The kernel does not wait for the host thread of a thread that ends. What the host has for it goes
/// all the same, and its addresses are given to threads that come later.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr5_what_the_host_has_for_a_thread_goes_after_its_end() {
    use dsx_process::layout::THREAD_PAGES;
    while_runs("guest-threads", &threads_program(), &[], |guest| {
        // Every guest thread has one: its channel's page, on ARM64 with the page to write its code.
        let channels = || {
            let mut found = maps(guest);
            found.retain(|it| it.shared && it.writable && it.name.contains("memfd:channel"));
            found
        };
        let since = std::time::Instant::now();
        while channels().len() > 2 && since.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let channels = channels();
        println!("the channels of the two threads: {channels:#x?}");
        assert_eq!(
            channels.len(),
            2,
            "what threads had that ended is there still"
        );
        let apart = channels[1].from - channels[0].from;
        let every = u64::from(THREADS) * THREAD_PAGES * 4096;
        assert!(
            apart < every / 2,
            "the last thread is {apart:#x} from the first: the addresses between were not given again"
        );
    });
}

/// A program that says that it is only kept (`oom_score_adj`), makes a thread, says [`LOOK`] and sleeps
/// as that thread does.
fn kept_program() -> Vec<u8> {
    const HERE: u64 = -100i64 as u64;
    const AT: u64 = 0x1000_0000;
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    let mut data = LOOK.to_vec();
    data.resize(data.len().next_multiple_of(8), 0);
    let mut place = |bytes: &[u8]| {
        let at = BASE + HEADERS + data.len() as u64;
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(8), 0);
        at
    };
    let long = place(&[600u64.to_le_bytes(), 0u64.to_le_bytes()].concat());
    let (folder, kind) = (place(b"/seen\0"), place(b"proc\0"));
    let (file, kept) = (place(b"/seen/self/oom_score_adj\0"), place(b"950"));

    let mut steps = Steps::default();
    // To read and write, private, anonymous and at that address.
    steps.call(number::MMAP, &[AT, 4096, 3, 0x32, u64::MAX, 0]);
    steps.expect(AT, 20);
    steps.write(AT, 0);
    steps.call(libc::SYS_mkdirat as u64, &[HERE, folder, 0o755]);
    steps.expect(0, 21);
    steps.call(libc::SYS_mount as u64, &[kind, folder, kind, 0, 0]);
    steps.expect(0, 22);
    // The first descriptor after the three the program has.
    steps.call(number::OPENAT, &[HERE, file, libc::O_WRONLY as u64, 0]);
    steps.expect(3, 23);
    steps.call(number::WRITE, &[3, kept, 3]);
    steps.expect(3, 24);
    let sleep = |steps: &mut Steps| steps.call(libc::SYS_nanosleep as u64, &[long, 0]);
    let mut thread = Steps::default();
    thread.write(AT, 1);
    sleep(&mut thread);
    thread.call(libc::SYS_exit as u64, &[0]);
    steps.call(number::CLONE, &[THREAD, 0, 0, 0, 0]);
    steps.branch(0, true, &thread);
    let mut runs = Steps::default();
    runs.read(AT);
    steps.until(1, &runs);
    steps.call(number::WRITE, &[1, BASE + HEADERS, LOOK.len() as u64]);
    steps.expect(LOOK.len() as u64, 25);
    sleep(&mut steps);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    // An instruction of ARM64 is at a multiple of four.
    data.resize(data.len().next_multiple_of(4), 0);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

/// What the host's scheduler was told of the thread `id`: its nice value, how long it runs at a time,
/// and the most of a processor's speed that is asked for it.
fn treated(id: u32) -> (i32, u64, u32) {
    // `struct sched_attr`, in words of four bytes.
    let mut told = [0u32; 14];
    let len = size_of_val(&told);
    // SAFETY: the call writes at most as many bytes as said.
    let got = unsafe { libc::syscall(libc::SYS_sched_getattr, id, told.as_mut_ptr(), len, 0) };
    assert_eq!(got, 0, "{}", std::io::Error::last_os_error());
    let runtime = u64::from(told[6]) | u64::from(told[7]) << 32;
    (told[4] as i32, runtime, told[13])
}

/// The host puts a program that is only kept behind every other. The two threads of its process that
/// act for the kernel's process are not behind with it: the kernel waits for what they do.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr1_what_works_for_the_kernel_is_not_put_behind_with_its_process() {
    while_runs("guest-kept", &kept_program(), &[], |guest| {
        let status = std::fs::read_to_string(format!("/proc/{guest}/status")).unwrap();
        let parent = status.lines().find_map(|line| line.strip_prefix("PPid:"));
        let kernels = treated(parent.unwrap().trim().parse().unwrap());
        let mut threads: Vec<(u32, _)> = std::fs::read_dir(format!("/proc/{guest}/task"))
            .unwrap()
            .map(|it| it.unwrap().file_name().to_str().unwrap().parse().unwrap())
            .map(|id| (id, treated(id)))
            .collect();
        threads.sort_unstable();
        println!("the kernel's process: {kernels:?}\nthe threads: {threads:?}");
        let as_kernel = |it: &&(u32, (i32, u64, u32))| it.1 == kernels;
        let usual = treated(std::process::id());
        if kernels == usual && threads.iter().all(|it| it.1 == usual) {
            println!("this host's kernel treats every thread the same");
            return;
        }
        assert_eq!(
            threads.len(),
            4,
            "two of the program's and two of the kernel's"
        );
        assert_eq!(threads.iter().filter(as_kernel).count(), 2);
        let leader = threads.iter().find(|it| it.0 == guest).unwrap();
        assert_eq!(leader.1, kernels);
        // The program's two have the same, which is not the kernel's.
        let others: Vec<_> = threads.iter().filter(|it| !as_kernel(it)).collect();
        assert_eq!(others[0].1, others[1].1);
        assert!(others[0].1 .0 >= kernels.0 && others[0].1 .2 <= kernels.2);
        if kernels.1 != usual.1 {
            assert_eq!((kernels.1, others[0].1 .1), (100_000, usual.1));
        }
    });
}

/// One line of a process's `/proc/<pid>/maps`.
#[derive(Debug)]
struct Mapped {
    from: u64,
    to: u64,
    readable: bool,
    writable: bool,
    runs: bool,
    shared: bool,
    /// Where in the file what is at `from` is.
    offset: u64,
    name: String,
}

fn maps(pid: u32) -> Vec<Mapped> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/maps")).unwrap();
    (text.lines())
        .map(|line| {
            let mut words = line.split_ascii_whitespace();
            let (from, to) = words.next().unwrap().split_once('-').unwrap();
            let rights = words.next().unwrap().as_bytes();
            let offset = words.next().unwrap();
            Mapped {
                from: u64::from_str_radix(from, 16).unwrap(),
                to: u64::from_str_radix(to, 16).unwrap(),
                readable: rights[0] == b'r',
                writable: rights[1] == b'w',
                runs: rights[2] == b'x',
                shared: rights[3] == b's',
                offset: u64::from_str_radix(offset, 16).unwrap(),
                name: words.skip(2).collect::<Vec<_>>().join(" "),
            }
        })
        .collect()
}

/// The file name of the program of a guest process.
const GUEST_PROGRAM: &str = "dsx-process-host";

/// The program of a guest process that is beside the kernel's program.
fn guest_program() -> PathBuf {
    let kernel = std::env::var_os("DSX_TEST_PROCESS_KERNEL").expect("DSX_TEST_PROCESS_KERNEL");
    Path::new(&kernel).with_file_name(GUEST_PROGRAM)
}

/// Whether the process `pid` runs a guest process: the same program answers names too, and says so
/// in its command line.
fn runs_a_guest(pid: u32) -> bool {
    let program = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
    let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    program.file_name() == Some(GUEST_PROGRAM.as_ref()) && !line.ends_with(b"\0--answers\0")
}

/// The line that the host process `pid` of a guest process was started with. The program moved
/// itself, so what it was started with last is not in its `/proc/<pid>/cmdline`: it is at the top
/// of the stack that it made for itself.
fn start_of(pid: u32) -> dsx_process::Start {
    use dsx_process::layout::{self, STACK};
    use std::os::unix::fs::FileExt;
    const MOST: usize = 4096;
    let maps = maps(pid);
    let first = (maps.iter()).find(|it| it.name.ends_with(GUEST_PROGRAM));
    let own_at = first.expect("the process has none of its program").from;
    let image = layout::image_len(&std::fs::read(guest_program()).unwrap()).unwrap();
    let top = own_at + layout::up(image) + STACK;
    let mut words = [0; MOST];
    let memory = std::fs::File::open(format!("/proc/{pid}/mem")).unwrap();
    (memory.read_exact_at(&mut words, top - MOST as u64)).expect("its first stack cannot be read");
    // The first word is the highest, so the line is right below `--placed`.
    let placed = b"\0--placed\0";
    let end = (words.windows(placed.len()).rposition(|it| it == placed))
        .expect("its first stack has no words of a start");
    let from = (words[..end].iter().rposition(|&byte| byte == 0)).map_or(0, |at| at + 1);
    let line = String::from_utf8_lossy(&words[from..end]);
    let start = dsx_process::Start::from_line(&line);
    let start = start.unwrap_or_else(|| panic!("{line:?} is no start line"));
    assert_eq!(
        start.own_at, own_at,
        "the program is not where it was to go"
    );
    start
}

/// The host processes of guest processes that run for the kernel's process `kernel`.
fn guests_of(kernel: u32) -> Vec<u32> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|it| it.parse().ok()) else {
            continue;
        };
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let parent = status.lines().find_map(|line| line.strip_prefix("PPid:"));
        if parent.and_then(|it| it.trim().parse().ok()) == Some(kernel) && runs_a_guest(pid) {
            found.push(pid);
        }
    }
    found
}

/// Runs the kernel with [`looked_at_program`] as its first program, and has `look` look at the
/// program's host process while it sleeps.
fn while_it_runs(name: &str, look: impl FnOnce(u32)) {
    while_runs(name, &looked_at_program(), &[], look);
}

/// As [`while_it_runs`], with `program`, which says [`LOOK`] too, and a kernel with `options`.
fn while_runs(name: &str, program: &[u8], options: &[&str], look: impl FnOnce(u32)) {
    let image = std::env::var_os("DSX_TEST_KERNEL_IMAGE").expect("DSX_TEST_KERNEL_IMAGE");
    let kernel = std::env::var_os("DSX_TEST_PROCESS_KERNEL").expect("DSX_TEST_PROCESS_KERNEL");
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let files = folder.join("first.cpio");
    std::fs::write(&files, first_files::with_init(program)).unwrap();
    let mut run = Command::new(kernel)
        .arg("--first-files")
        .arg(&files)
        .args(options)
        .arg(image)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the kernel's process did not start");
    let pid = run.id();
    let mut out = run.stdout.take().unwrap();
    let (send, says) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut said, mut some) = (Vec::new(), [0; 4096]);
        let word = LOOK.trim_ascii_end();
        while let Ok(count @ 1..) = out.read(&mut some) {
            let before = said.len();
            said.extend(&some[..count]);
            let from = before.saturating_sub(word.len());
            if said[from..].windows(word.len()).any(|it| it == word) {
                let _ = send.send(true);
            }
        }
        println!("{}", String::from_utf8_lossy(&said));
        let _ = send.send(false);
    });
    let runs = says.recv_timeout(Duration::from_secs(120)) == Ok(true);
    let guests = guests_of(pid);
    let looked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(runs, "the program did not say that it runs");
        let [guest] = guests[..] else {
            panic!("one guest process was to run: {guests:?}");
        };
        look(guest);
    }));
    let _ = run.kill();
    let _ = run.wait();
    if let Err(why) = looked {
        std::panic::resume_unwind(why);
    }
}

/// How often the programs of [`changes_program`] change their memory.
const CHANGES: u32 = 1000;

/// A program that makes `once` [`CHANGES`] times, with a thread beside it that sleeps if `beside`, says
/// [`LOOK`] and sleeps. A page of its own is at [`CHANGED`] before, and nothing behind that.
fn changes_program(once: &Steps, beside: bool) -> Vec<u8> {
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    let mut data = LOOK.to_vec();
    data.resize(data.len().next_multiple_of(8), 0);
    let long = BASE + HEADERS + data.len() as u64;
    data.extend(600u64.to_le_bytes());
    data.extend(0u64.to_le_bytes());
    let mut steps = Steps::default();
    steps.call(number::MMAP, &[CHANGED, 4096, 3, 0x32, u64::MAX, 0]);
    steps.expect(CHANGED, 20);
    steps.write(CHANGED, 1);
    if beside {
        let mut sleeps = Steps::default();
        sleeps.call(libc::SYS_nanosleep as u64, &[long, 0]);
        steps.call(number::CLONE, &[THREAD, 0, 0, 0, 0]);
        steps.branch(0, true, &sleeps);
    }
    steps.times(CHANGES, once);
    steps.call(number::WRITE, &[1, BASE + HEADERS, LOOK.len() as u64]);
    steps.expect(LOOK.len() as u64, 21);
    steps.call(libc::SYS_nanosleep as u64, &[long, 0]);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}
const CHANGED: u64 = 0x1000_0000;

/// How often each thread of the process `pid` slept until something woke it, from the first made on: the one
/// that has its descriptors, the one that changes its memory, then the guest's.
fn slept(pid: u32) -> Vec<u32> {
    let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).unwrap();
    let mut threads: Vec<u32> = tasks
        .map(|it| it.unwrap().file_name().to_string_lossy().parse().unwrap())
        .collect();
    threads.sort_unstable();
    let of = |thread: u32| -> u32 {
        let says = std::fs::read_to_string(format!("/proc/{pid}/task/{thread}/status")).unwrap();
        let line = says
            .lines()
            .find_map(|it| it.strip_prefix("voluntary_ctxt_switches:"));
        line.unwrap().trim().parse().unwrap()
    };
    threads.into_iter().map(of).collect()
}

/// A program with one thread that maps, writes and unmaps a page, or changes what it may do with one, has
/// nobody else of its process take a turn on a processor for that. What it takes with a thread beside it
/// is said.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr1_a_change_of_memory_wakes_no_other_thread() {
    let lets = dsx_memory::outside::offer().map(|it| it.protects());
    println!("this host lets a process's memory be changed from outside: {lets:?}");
    let next = CHANGED + 4096;
    let mut comes = Steps::default();
    comes.call(number::MMAP, &[next, 4096, 3, 0x32, u64::MAX, 0]);
    comes.write(next, 1);
    comes.call(number::MUNMAP, &[next, 4096]);
    let mut rights = Steps::default();
    rights.call(number::MPROTECT, &[CHANGED, 4096, 1]);
    rights.call(number::MPROTECT, &[CHANGED, 4096, 3]);
    rights.write(CHANGED, 1);
    for (what, once) in [("mapped and unmapped", &comes), ("rights", &rights)] {
        for beside in [false, true] {
            while_runs("guest-wakes", &changes_program(once, beside), &[], |pid| {
                let slept = slept(pid);
                println!("nfr1: {what}, {CHANGES} times, a thread beside: {beside}: {slept:?}");
                println!("nfr1: ... the host has {} mappings for it", maps(pid).len());
                if lets.as_ref().is_ok_and(|protects| *protects) && !beside {
                    assert!(slept[1] < CHANGES / 4, "{what}: {slept:?}");
                }
            });
        }
    }
}

/// What is looked at is the descriptors and the mappings a guest process has while its program
/// waits, not what a program could do to get others.
/// The host says that a process ended only once its core is written, which takes long with a guest's memory.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr5_the_host_writes_no_core_of_a_guest_process() {
    while_it_runs("guest-core", |guest| {
        let limits = std::fs::read_to_string(format!("/proc/{guest}/limits")).unwrap();
        let core = (limits.lines()).find(|line| line.starts_with("Max core file size"));
        let words: Vec<_> = core.unwrap().split_whitespace().skip(4).take(2).collect();
        assert_eq!(words, ["1", "1"], "{limits}");
    });
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr49_a_guest_process_has_no_descriptor_of_the_kernels_memory() {
    while_it_runs("guest-descriptors", |guest| {
        let held = |folder: String| -> Vec<String> {
            let entries = std::fs::read_dir(folder).unwrap().map(Result::unwrap);
            let what = entries.map(|entry| {
                let what = std::fs::read_link(entry.path()).unwrap();
                format!("{:?} {}", entry.file_name(), what.display())
            });
            what.collect()
        };
        let all = held(format!("/proc/{guest}/fd"));
        println!("the guest process's descriptors: {all:#?}");
        let pool = all.iter().filter(|it| it.contains("memfd:pool"));
        assert_eq!(pool.count(), 0, "the kernel's memory is among {all:?}");
        // The thread that maps has a table of its own, and none has what the process's memory is
        // changed by from outside.
        for thread in std::fs::read_dir(format!("/proc/{guest}/task")).unwrap() {
            let thread = thread.unwrap().file_name();
            let all = held(format!("/proc/{guest}/task/{}/fd", thread.display()));
            let changes = all.iter().filter(|it| it.contains("userfaultfd"));
            assert_eq!(changes.count(), 0, "it is among {all:?} of {thread:?}");
        }
    });
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr49_a_guest_process_cannot_write_the_queue_of_changes_or_the_books() {
    use dsx_memory::Room;
    use dsx_process::layout::Layout;
    while_it_runs("guest-maps", |guest| {
        let start = start_of(guest);
        let program = std::fs::read(guest_program()).unwrap();
        let image = dsx_process::layout::image_len(&program).unwrap();
        let layout = Layout::new(image, Room::len_for(start.pool_len));
        let room = Room::new(start.own_at + layout.room, start.pool_len);
        // The shelf has the program's own pages that are at none of its addresses. They are its
        // memory like any other.
        let shelf = room.shelf(0)..room.shelf(0) + start.pool_len;
        // What the kernel's process has the process's own threads do, and which descriptors passed.
        let orders = start.own_at + layout.descriptors..start.own_at + layout.room;
        let maps = maps(guest);
        let writable = |range: &std::ops::Range<u64>| {
            (maps.iter())
                .filter(|it| it.writable && it.from < range.end && it.to > range.start)
                .collect::<Vec<_>>()
        };
        let host = start.own_at..start.own_at + layout.len;
        let pool: Vec<&Mapped> = (writable(&host).into_iter())
            .filter(|it| it.shared && it.name.contains("memfd:pool"))
            .filter(|it| it.from < shelf.start || it.to > shelf.end)
            .collect();
        let orders = writable(&orders);
        // The program's own code, which those threads and the handler of a call run.
        let program = start.own_at..start.own_at + layout.stack;
        let code: Vec<&Mapped> = (writable(&program).into_iter())
            .filter(|it| it.runs)
            .collect();
        println!("of the pool: {pool:#x?}\nthe orders: {orders:#x?}\nthe code: {code:#x?}");
        // The queue and the books are pages of the pool, wherever they would be.
        assert!(
            pool.is_empty() && orders.is_empty() && code.is_empty(),
            "the program can write what says where its memory is"
        );
    });
}

/// The kernel's memory is the pool, and its image is at the pool's start. The queue of changes and the
/// books are pages of the kernel's in it, or are in its process alone, so neither is where the
/// program has pages of its own.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr52_a_guest_process_shows_its_program_nothing_of_the_kernels_memory() {
    use dsx_memory::Room;
    use dsx_process::layout::Layout;
    /// Less than the code any kernel begins with.
    const IMAGE: u64 = 4 << 20;
    let image = std::env::var_os("DSX_TEST_KERNEL_IMAGE").expect("DSX_TEST_KERNEL_IMAGE");
    assert!(std::fs::metadata(image).unwrap().len() > IMAGE);
    while_it_runs("guest-shows", |guest| {
        let start = start_of(guest);
        let program = std::fs::read(guest_program()).unwrap();
        let image = dsx_process::layout::image_len(&program).unwrap();
        let layout = Layout::new(image, Room::len_for(start.pool_len));
        let room = Room::new(start.own_at + layout.room, start.pool_len);
        let shelf = room.shelf(0)..room.shelf(0) + start.pool_len;
        let host = start.own_at..start.own_at + layout.len;
        let maps = maps(guest);
        let of_the_pool: Vec<&Mapped> = (maps.iter())
            .filter(|it| it.name.contains("memfd:pool"))
            .filter(|it| it.readable || it.writable || it.runs)
            .collect();
        println!("of the pool: {of_the_pool:#x?}");
        for it in of_the_pool {
            assert!(it.offset >= IMAGE, "the kernel's own code is at {it:#x?}");
            let on_the_shelf = it.from >= shelf.start && it.to <= shelf.end;
            let the_programs = it.to <= host.start || it.from >= host.end;
            assert!(
                on_the_shelf || the_programs,
                "a page of the kernel's is among the host's own at {it:#x?}"
            );
        }
    });
}

/// What [`timed_program`] does, and how often: with the host's processors free, and with every one
/// of them busy.
const TIMED: [(&str, [u32; 2]); 8] = [
    ("a call the guest's kernel answers", [20_000, 2_000]),
    ("a read that passes to the host's kernel", [20_000, 2_000]),
    ("a first write to a page", [2_048, 1_024]),
    ("a change of a page's rights, and back", [2_000, 500]),
    (PROCESSES[0], [200, 20]),
    ("a thread made, until it runs", [500, 50]),
    // One of these is last: the processor time up to the program's end cannot be read for certain.
    (PROCESSES[1], [100, 10]),
    (PROCESSES[2], [100, 10]),
];
/// Those whose processor time is not measured: it is in processes that have ended.
const PROCESSES: [&str; 3] = [
    "a process made, ended and waited for",
    "a process that ends while a thread of it runs, with 1024 pages or more",
    "a process that ends while a thread of it runs, with a few pages",
];

/// What [`timed_program`] says before it begins with one of [`TIMED`], by its place there, and with
/// the last number once it is done.
fn mark(which: usize) -> String {
    format!("nfr1: now {which}\n")
}

/// Makes a thread with the flags `thread`, which writes at `here` and then runs for good without asking for
/// anything, and ends the process once it does.
fn ends_beside_a_thread(thread: u64, here: u64) -> Steps {
    let mut steps = beside_a_thread(thread, here, 1);
    steps.call(number::EXIT_GROUP, &[0]);
    steps
}

/// Makes a task with the flags `made`, which writes `mark` at `here` and then runs for good without asking
/// for anything, and goes on once it does.
fn beside_a_thread(made: u64, here: u64, mark: u8) -> Steps {
    let mut look = Steps::default();
    look.read(here);
    let mut runs = Steps::default();
    runs.write(here, mark);
    // Never what a byte holds.
    runs.until(256, &look);
    let mut steps = Steps::default();
    steps.call(number::CLONE, &[made, 0, 0, 0, 0]);
    steps.branch(0, true, &runs);
    steps.until(mark.into(), &look);
    steps
}

/// A program whose processes end while a thread of each runs and asks for nothing: by a kill, by a kill
/// of a process and of the one that waits for it in its memory (vfork), by another program that takes the
/// place of the old one, and by a fault. It ends with [`STATUS`], or with the number of the step that went
/// wrong.
fn ending_program() -> Vec<u8> {
    const HERE: u64 = -100i64 as u64;
    const PAGE: u64 = 4096;
    const SHARED: u64 = 0x1000_0000;
    const OWN: u64 = 0x1100_0000;
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    // CLONE_VM | CLONE_VFORK, and SIGCHLD
    const IN_ITS_MEMORY: u64 = 0x4111;
    const SIGKILL: u64 = libc::SIGKILL as u64;
    const SECOND: u64 = 7;
    let mut data = Vec::new();
    let mut place = |bytes: &[u8]| {
        let at = BASE + HEADERS + data.len() as u64;
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(8), 0);
        at
    };
    let folder = place(b"/second\0");
    let this = place(b"/init\0");
    let nothing = place(&[0; 8]);

    let mut steps = Steps::default();
    steps.call(number::MKDIRAT, &[HERE, folder, 0o755]);
    let mut again = Steps::default();
    again.call(number::EXIT_GROUP, &[SECOND]);
    steps.branch(-i64::from(libc::EEXIST) as u64, true, &again);
    steps.expect(0, 20);
    // To read and write at that address, with no file: shared, and private.
    steps.call(number::MMAP, &[SHARED, PAGE, 3, 0x31, u64::MAX, 0]);
    steps.expect(SHARED, 21);
    steps.call(number::MMAP, &[OWN, PAGE, 3, 0x32, u64::MAX, 0]);
    steps.expect(OWN, 22);
    let status = OWN;
    steps.write(status, 0);

    // Its one child runs `child`.
    let makes = |steps: &mut Steps, child: &Steps| {
        steps.write(SHARED, 0);
        steps.call(number::CLONE, &[17, 0, 0, 0, 0]);
        steps.branch(0, true, child);
    };
    // A child ended, with `byte` at that place of its status.
    let ended = |steps: &mut Steps, at: u64, byte: u64, step: u64| {
        steps.call(number::WAIT4, &[u64::MAX, status, 0, 0]);
        steps.read(status + at);
        steps.expect(byte, step);
    };
    let mut there = Steps::default();
    there.read(SHARED);

    let mut child = beside_a_thread(THREAD, SHARED, 1);
    let mut spins = Steps::default();
    spins.read(SHARED);
    child.until(256, &spins);
    makes(&mut steps, &child);
    steps.until(1, &there);
    // Every process but the first.
    steps.call(libc::SYS_kill as u64, &[u64::MAX, SIGKILL]);
    steps.expect(0, 30);
    ended(&mut steps, 0, SIGKILL, 31);

    makes(&mut steps, &beside_a_thread(IN_ITS_MEMORY, SHARED, 2));
    steps.until(2, &there);
    steps.call(libc::SYS_kill as u64, &[u64::MAX, SIGKILL]);
    steps.expect(0, 32);
    // The one that waited, and the one it waited for, whichever is first.
    ended(&mut steps, 0, SIGKILL, 33);
    ended(&mut steps, 0, SIGKILL, 34);

    let mut child = beside_a_thread(THREAD, SHARED, 3);
    child.call(number::EXECVE, &[this, nothing, nothing]);
    child.call(number::EXIT_GROUP, &[1]);
    makes(&mut steps, &child);
    ended(&mut steps, 1, SECOND, 35);

    let mut child = beside_a_thread(THREAD, SHARED, 4);
    child.write(8, 1);
    makes(&mut steps, &child);
    ended(&mut steps, 0, NOTHING_THERE, 36);

    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr5_a_process_ends_whatever_its_threads_do() {
    let said = run("guest-ending", &ending_program());
    assert!(ended_well(&said), "the program did not come to its end");
}

/// A program that has every thread of it take a filter while another of its threads only runs: that one
/// makes no call that the filter refuses once the call returned. It ends with [`STATUS`], or with the number
/// of the step that went wrong.
fn filtering_program() -> Vec<u8> {
    const SHARED: u64 = 0x1000_0000;
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    const REFUSED: u64 = libc::SYS_getppid as u64;
    let refuses: [libc::sock_filter; 4] = [
        // The call's number.
        (0x20, 0, 0, 0),
        (0x15, 0, 1, REFUSED as u32),
        (0x06, 0, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
        (0x06, 0, 0, libc::SECCOMP_RET_ALLOW),
    ]
    .map(|(code, jt, jf, k)| libc::sock_filter { code, jt, jf, k });
    let mut data = Vec::new();
    for it in &refuses {
        data.extend(it.code.to_le_bytes());
        data.extend([it.jt, it.jf]);
        data.extend(it.k.to_le_bytes());
    }
    let filter = BASE + HEADERS + data.len() as u64;
    data.extend((refuses.len() as u64).to_le_bytes());
    data.extend((BASE + HEADERS).to_le_bytes());

    let mut steps = Steps::default();
    // To read and write at that address, with no file.
    steps.call(number::MMAP, &[SHARED, 4096, 3, 0x32, u64::MAX, 0]);
    steps.expect(SHARED, 20);
    steps.write(SHARED, 0);
    let mut look = Steps::default();
    look.read(SHARED);
    let mut runs = Steps::default();
    runs.write(SHARED, 1);
    runs.until(2, &look);
    runs.call(REFUSED, &[]);
    runs.expect(-i64::from(libc::EPERM) as u64, 30);
    runs.write(SHARED, 3);
    runs.until(256, &look);
    steps.call(number::CLONE, &[THREAD, 0, 0, 0, 0]);
    steps.branch(0, true, &runs);
    steps.until(1, &look);
    let all = libc::SECCOMP_FILTER_FLAG_TSYNC;
    let mode = u64::from(libc::SECCOMP_SET_MODE_FILTER);
    steps.call(libc::SYS_seccomp as u64, &[mode, all, filter]);
    steps.expect(0, 21);
    steps.write(SHARED, 2);
    steps.until(3, &look);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr49_a_filter_for_every_thread_holds_for_one_that_runs() {
    let said = run("guest-filtering", &filtering_program());
    assert!(ended_well(&said), "the program did not come to its end");
}

/// A program that makes more threads than the host lets leave at once, and waits for none of them: each
/// ends at once. It ends with [`STATUS`].
fn many_threads_program() -> Vec<u8> {
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    let mut thread = Steps::default();
    thread.call(libc::SYS_exit as u64, &[0]);
    let mut made = Steps::default();
    made.call(number::CLONE, &[THREAD, 0, 0, 0, 0]);
    made.branch(0, true, &thread);
    let mut steps = Steps::default();
    steps.times(6000, &made);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    elf(&steps.0, 0)
}

/// More threads than leave at once is nothing that a process is ended for.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr5_a_process_that_makes_many_short_threads_goes_on() {
    let said = run("guest-many-threads", &many_threads_program());
    assert!(ended_well(&said), "it did not come to its end");
}

/// A program that does each of [`TIMED`] as often as `counts` says, says a [`mark`] before each and
/// after the last, and writes the time when each began and ended into the file `times` of the host's
/// folder.
fn timed_program(counts: [u32; TIMED.len()]) -> Vec<u8> {
    const HERE: u64 = -100i64 as u64;
    const PAGE: u64 = 4096;
    const AT: u64 = 0x1000_0000;
    const FRESH: u64 = 0x2000_0000;
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD
    const THREAD: u64 = 0x1_0f00;
    let mut data = Vec::new();
    let mut place = |bytes: &[u8]| {
        let at = BASE + HEADERS + data.len() as u64;
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(8), 0);
        at
    };
    let folder = place(b"/words\0");
    let shared = place(b"shared\0");
    let kind = place(b"hosted\0");
    let options = place(b"uid=0,gid=0\0");
    let file = place(b"/words/words.txt\0");
    let times = place(b"/words/times\0");
    let marks: Vec<(u64, u64)> = (0..=TIMED.len())
        .map(|which| {
            let mark = mark(which);
            (place(mark.as_bytes()), mark.len() as u64)
        })
        .collect();

    let mut steps = Steps::default();
    // To read and write, private, anonymous and at that address.
    steps.call(number::MMAP, &[AT, 4 * PAGE, 3, 0x32, u64::MAX, 0]);
    steps.expect(AT, 20);
    let (taken, other, here) = (AT, AT + PAGE, AT + 2 * PAGE);
    for page in [taken, other, here] {
        steps.write(page, 0);
    }
    steps.call(libc::SYS_mkdirat as u64, &[HERE, folder, 0o755]);
    steps.expect(0, 21);
    steps.call(libc::SYS_mount as u64, &[shared, folder, kind, 0, options]);
    steps.expect(0, 22);
    steps.call(number::OPENAT, &[HERE, file, 0, 0]);
    steps.expect(3, 23);
    let made = (libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC) as u64;
    steps.call(number::OPENAT, &[HERE, times, made, 0o644]);
    steps.expect(4, 24);
    let fresh = u64::from(counts[2]) * PAGE;
    steps.call(number::MMAP, &[FRESH, fresh, 3, 0x32, u64::MAX, 0]);
    steps.expect(FRESH, 25);

    let look = |steps: &mut Steps, which: u64| {
        let clock = libc::CLOCK_MONOTONIC as u64;
        steps.call(libc::SYS_clock_gettime as u64, &[clock, taken + which * 16]);
        steps.expect(0, 50 + which);
    };
    let begin = |steps: &mut Steps, which: usize| {
        let (at, length) = marks[which];
        steps.call(number::WRITE, &[1, at, length]);
        steps.expect(length, 43);
        if which < TIMED.len() {
            look(steps, which as u64 * 2);
        }
    };
    let end = |steps: &mut Steps, which: u64| look(steps, which * 2 + 1);
    let mut once = Steps::default();
    once.call(libc::SYS_getppid as u64, &[]);
    begin(&mut steps, 0);
    steps.times(counts[0], &once);
    end(&mut steps, 0);

    let mut once = Steps::default();
    once.call(libc::SYS_pread64 as u64, &[3, other, 8, 0]);
    once.expect(8, 40);
    begin(&mut steps, 1);
    steps.times(counts[1], &once);
    end(&mut steps, 1);

    begin(&mut steps, 2);
    for page in 0..u64::from(counts[2]) {
        steps.write(FRESH + page * PAGE, 1);
    }
    end(&mut steps, 2);

    let mut once = Steps::default();
    once.call(number::MPROTECT, &[other, PAGE, 1]);
    once.call(number::MPROTECT, &[other, PAGE, 3]);
    once.expect(0, 41);
    once.write(other, 1);
    begin(&mut steps, 3);
    steps.times(counts[3], &once);
    end(&mut steps, 3);

    let mut child = Steps::default();
    child.call(number::EXIT_GROUP, &[0]);
    let mut once = Steps::default();
    // SIGCHLD
    once.call(number::CLONE, &[17, 0, 0, 0, 0]);
    once.branch(0, true, &child);
    once.call(number::WAIT4, &[u64::MAX, other, 0, 0]);
    begin(&mut steps, 4);
    steps.times(counts[4], &once);
    end(&mut steps, 4);

    let mut thread = Steps::default();
    thread.write(here, 1);
    thread.call(libc::SYS_exit as u64, &[0]);
    let mut once = Steps::default();
    once.write(here, 0);
    once.call(number::CLONE, &[THREAD, 0, 0, 0, 0]);
    once.branch(0, true, &thread);
    let mut runs = Steps::default();
    runs.read(here);
    once.until(1, &runs);
    begin(&mut steps, 5);
    steps.times(counts[5], &once);
    end(&mut steps, 5);

    let mut once = Steps::default();
    once.write(here, 0);
    once.call(number::CLONE, &[17, 0, 0, 0, 0]);
    once.branch(0, true, &ends_beside_a_thread(THREAD, here));
    once.call(number::WAIT4, &[u64::MAX, other, 0, 0]);
    begin(&mut steps, 6);
    steps.times(counts[6], &once);
    end(&mut steps, 6);
    steps.call(number::MUNMAP, &[FRESH, fresh]);
    steps.expect(0, 44);
    begin(&mut steps, 7);
    steps.times(counts[7], &once);
    end(&mut steps, 7);
    begin(&mut steps, 8);

    let length = TIMED.len() as u64 * 2 * 16;
    steps.call(number::WRITE, &[4, taken, length]);
    steps.expect(length, 42);
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

/// A program that opens a card of the guest kernel's own, `card`, and the host's render node of
/// minor number `node`, by their numbers, and finds both under their names in /sys. The guest's
/// kernel answers for the card, and the node's memory is the host's. It ends with [`STATUS`], or
/// says the step that went wrong.
fn numbers_program(node: u64, card: u64) -> Vec<u8> {
    const HERE: u64 = -100i64 as u64;
    const PAGE: u64 = 4096;
    const ABOUT: u64 = 0x1000_0000;
    const NODE_AT: u64 = 0x1100_0000;
    // DRM_IOCTL_VERSION, whose argument has the length of the driver's name at its byte 16.
    const VERSION: u64 = 0xc040_6400;
    const NAME_LENGTH: u64 = 16;
    const READ_AND_WRITE: u64 = libc::O_RDWR as u64;

    let mut data = Vec::new();
    let mut place = |text: &str| {
        let at = BASE + HEADERS + data.len() as u64;
        data.extend(text.as_bytes());
        data.push(0);
        at
    };
    let (sys, sysfs) = (place("/sys"), place("sysfs"));
    let (card_at, node_at) = (place("/card"), place("/node"));
    let named = [
        place(&format!("/sys/class/drm/card{card}/dev")),
        place(&format!("/sys/class/drm/renderD{node}/dev")),
        place(&format!("/sys/dev/char/226:{node}/uevent")),
    ];

    let mut steps = Steps::default();
    steps.call(number::MMAP, &[ABOUT, PAGE, 3, 0x32, u64::MAX, 0]);
    steps.expect(ABOUT, 20);
    for (at, minor, otherwise) in [(card_at, card, 21), (node_at, node, 22)] {
        steps.call(number::MKNODAT, &[HERE, at, 0o020_666, 226 << 8 | minor]);
        steps.expect(0, otherwise);
    }
    // The first descriptor after the three the program has.
    steps.call(number::OPENAT, &[HERE, card_at, READ_AND_WRITE, 0]);
    steps.expect(3, 23);
    steps.call(libc::SYS_ioctl as u64, &[3, VERSION, ABOUT]);
    steps.expect(0, 24);
    steps.read(ABOUT + NAME_LENGTH);
    steps.expect("vkms".len() as u64, 25);
    steps.call(number::OPENAT, &[HERE, node_at, READ_AND_WRITE, 0]);
    steps.expect(4, 26);
    steps.call(number::MMAP, &[NODE_AT, PAGE, 3, 0x11, 4, 0]);
    steps.expect(NODE_AT, 27);
    steps.read(NODE_AT);
    steps.expect(FILLED.into(), 28);
    steps.call(libc::SYS_mkdirat as u64, &[HERE, sys, 0o755]);
    steps.expect(0, 29);
    steps.call(libc::SYS_mount as u64, &[sysfs, sys, sysfs, 0, 0]);
    steps.expect(0, 30);
    for (index, path) in named.into_iter().enumerate() {
        let index = index as u64;
        steps.call(number::OPENAT, &[HERE, path, 0, 0]);
        steps.expect(5 + index, 31 + index);
    }
    steps.call(number::EXIT_GROUP, &[STATUS.into()]);

    // An instruction of ARM64 is at a multiple of four.
    data.resize(data.len().next_multiple_of(4), 0);
    let entry = data.len() as u64;
    data.extend(steps.0);
    elf(&data, entry)
}

/// The processor time that all threads of the process `pid` had so far, also those that ended. `None`
/// when it is gone.
fn processor_time(pid: u32) -> Option<Duration> {
    let (mut clock, mut time) = (0, [0u64; 2]);
    // SAFETY: the first call writes `clock`, the second the two words, a `timespec`.
    let read = unsafe {
        libc::clock_getcpuclockid(pid as libc::pid_t, &mut clock) == 0
            && libc::clock_gettime(clock, time.as_mut_ptr().cast()) == 0
    };
    read.then(|| Duration::new(time[0], time[1] as u32))
}

/// Threads that keep every processor of this computer busy, until this is dropped.
struct Busy(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Busy {
    fn new() -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        let over = std::sync::Arc::new(AtomicBool::new(false));
        for _ in 0..std::thread::available_parallelism().unwrap().get() {
            let over = over.clone();
            std::thread::spawn(move || {
                while !over.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        Self(over)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Runs [`timed_program`] once and prints how long each of [`TIMED`] took, and how much processor time
/// the kernel's process and the program's host process had for it in all their threads together. With
/// `busy` every processor has something else to do from the first [`mark`] on.
fn measure(shared: &Path, round: u32, busy: bool) {
    let counts = TIMED.map(|(_, counts)| counts[usize::from(busy)]);
    let (send, spent) = std::sync::mpsc::channel();
    let (mut next, mut guest, mut others) = (0, None, None);
    let said = run_heard(
        "guest-times",
        &timed_program(counts),
        &["--folder", &format!("shared={}", shared.display())],
        "",
        move |kernel, said| {
            // More than one may have come at once.
            while next <= TIMED.len() {
                let mark = mark(next);
                let mark = mark.trim_ascii_end().as_bytes();
                if !said.windows(mark.len()).any(|it| it == mark) {
                    return;
                }
                if next == 0 {
                    guest = guests_of(kernel).first().copied();
                    others = busy.then(Busy::new);
                }
                let of = |pid: Option<u32>| pid.and_then(processor_time);
                let _ = send.send(of(Some(kernel)).zip(of(guest)));
                next += 1;
                if next > TIMED.len() {
                    drop(others.take());
                }
            }
        },
    );
    assert!(ended_well(&said), "the program did not come to its end");
    let times: Vec<u128> = (std::fs::read(shared.join("times")).unwrap())
        .chunks_exact(16)
        .map(|it| {
            let part = |from: usize| u64::from_le_bytes(it[from..from + 8].try_into().unwrap());
            u128::from(part(0)) * 1_000_000_000 + u128::from(part(8))
        })
        .collect();
    assert_eq!(times.len(), TIMED.len() * 2);
    // The program ends right after its last mark, so there may be no reading at that one.
    let spent: Vec<Option<Duration>> = (spent.iter())
        .map(|it| it.map(|(kernel, guest)| kernel + guest))
        .collect();
    assert_eq!(spent.len(), TIMED.len() + 1);
    let how = if busy { ", every processor busy" } else { "" };
    for (which, (what, _)) in TIMED.iter().enumerate() {
        let count = u128::from(counts[which]);
        let each = (times[which * 2 + 1] - times[which * 2]) / count;
        println!("measured, round {round}: {what}{how}: {each} ns");
        if !PROCESSES.contains(what) {
            let at = |mark: usize| {
                spent[mark].unwrap_or_else(|| panic!("a process was gone at the mark {mark}"))
            };
            let each = (at(which + 1) - at(which)).as_nanos() / count;
            println!("measured, round {round}: {what}{how}, processor time: {each} ns");
        }
    }
}

/// Printed, and not held to a bound: it is compared with the same test of another build.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr1_what_calls_faults_processes_and_threads_take_is_measured() {
    let shared = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("guest-times-shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("words.txt"), WORDS).unwrap();
    // How long a woken thread waits for a busy processor is the host's kernel's own way.
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    println!("measured on Linux {}", kernel.trim_ascii_end());
    for round in 1..=3 {
        measure(&shared, round, false);
        measure(&shared, round, true);
    }
}

/// Printed: how long the host's kernel takes to give a thread its filter, the one that makes a
/// process's guest threads once and each of these. Those measured have the same instructions, but let
/// every call run, so that the thread that takes one can go on.
#[test]
#[ignore = "it only measures"]
fn nfr1_what_a_guest_threads_filter_takes_is_measured() {
    use dsx_syscall::pass::{bpf, filters, Instruction, List, Processor, VERDICT_ALLOW};
    let named_from = dsx_process::kernel::BELL as u32;
    let parts = filters(&List::first(), Processor::this().unwrap(), named_from).unwrap();
    let lets_all_run = |mut program: Vec<Instruction>| {
        for it in &mut program {
            if it.code & 7 == bpf::RET {
                *it = Instruction::statement(bpf::RET | bpf::K, VERDICT_ALLOW);
            }
        }
        program
    };
    // What taking any filter costs, however short, is told from what each instruction does.
    let least = vec![Instruction::statement(bpf::RET | bpf::K, VERDICT_ALLOW)];
    for program in [lets_all_run(parts.maker), lets_all_run(parts.thread), least] {
        let mut took: Vec<u128> = (0..300)
            .map(|_| {
                let program = program.clone();
                let thread = std::thread::spawn(move || {
                    let given = libc::sock_fprog {
                        len: program.len() as u16,
                        filter: program.as_ptr().cast_mut().cast(),
                    };
                    // SAFETY: plain values.
                    assert_eq!(
                        unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
                        0
                    );
                    let start = std::time::Instant::now();
                    // SAFETY: the host's kernel reads the program, which lives for the call.
                    let set = unsafe {
                        let mode = libc::SECCOMP_SET_MODE_FILTER;
                        libc::syscall(libc::SYS_seccomp, mode, 0, &given)
                    };
                    let took = start.elapsed();
                    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
                    took.as_nanos()
                });
                thread.join().unwrap()
            })
            .collect();
        took.sort_unstable();
        println!(
            "measured, a filter of {} instructions: median {} ns, {} to {} ns",
            program.len(),
            took[took.len() / 2],
            took[0],
            took[took.len() - 1]
        );
    }
}

/// Printed: the memory a guest process has while its program waits, its own and what it shares, and
/// how many threads the host has for it.
#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn nfr1_what_a_guest_process_that_waits_holds_is_measured() {
    while_it_runs("guest-memory-held", |guest| {
        let read = |name: &str| std::fs::read_to_string(format!("/proc/{guest}/{name}")).unwrap();
        for (name, wanted) in [
            (
                "smaps_rollup",
                ["Pss", "Private", "Shared", "Rss"].as_slice(),
            ),
            ("status", ["Threads", "VmPTE"].as_slice()),
        ] {
            for line in read(name).lines() {
                if wanted.iter().any(|it| line.starts_with(it)) {
                    println!("measured, a guest process that waits: {line}");
                }
            }
        }
        // Which mappings have pages in memory: each one's line, then what it has.
        let mut mapping = String::new();
        for line in read("smaps").lines() {
            let of = line.split_whitespace().next().unwrap_or_default();
            if !of.ends_with(':') {
                mapping = line.split_whitespace().collect::<Vec<_>>().join(" ");
            } else if of == "Rss:" && !line.ends_with(" 0 kB") {
                println!("measured, a guest process that waits: {mapping}: {line}");
            }
        }
    });
}

/// A file stands for the host's render node. Named as the first card's number is, it has the
/// number the guest's own card would get.
#[test]
#[ignore = "needs a kernel image, a static host process and a file as a render node (.github/scripts/kernel/with-node.sh)"]
fn fr49_the_hosts_render_node_and_a_card_of_the_guests_have_their_own_numbers() {
    let (_alone, node) = node();
    let name = node.file_name().unwrap().to_str().unwrap();
    let minor = name.strip_prefix("renderD").unwrap().parse().unwrap();
    std::fs::write(&node, vec![FILLED; 4096]).unwrap();
    // The first number from 0 on that is not the host's.
    let card = u64::from(minor == 0);
    let said = run("guest-numbers", &numbers_program(minor, card));
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "the program did not come to its end"
    );
}
