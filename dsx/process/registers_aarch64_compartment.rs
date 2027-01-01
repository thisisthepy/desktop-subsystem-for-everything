// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! What a compartment's thread has of an ARM64 guest thread's registers, on Windows and macOS:
//! the addresses it can use, where it starts, how it is given a result or the kernel's frame, and
//! what its exits tell the kernel.

use dsx_kernel::spaces::KEY_WORDS;
use dsx_syscall::aarch64::{self, Reg, FRAME as GUEST_FRAME};
use dsx_syscall::{Call, Compartment, Exit, Frame, Request, Thread};

/// The addresses a guest process has: what its compartment gives.
pub(crate) fn addresses() -> (u64, u64) {
    (aarch64::USER_START, aarch64::USER_END)
}

/// Gives the thread the kernel's pointer authentication keys. `false`, with the thread as it
/// was, when its processor has none.
pub(crate) fn set_keys(thread: &Thread, keys: &[u64; KEY_WORDS], enabled: u64) -> bool {
    thread.set_keys(keys, enabled).unwrap_or(false)
}

/// The length in bytes of the SVE vector registers every guest thread has: 0 where the
/// hypervisor gives them no SVE, or cannot say.
pub(crate) fn vector_length() -> u64 {
    Compartment::vector_length()
        .ok()
        .flatten()
        .map_or(0, u64::from)
}

/// The call a thread makes on the host for its calls there to take tagged addresses, or not: none,
/// as the host carries out no call of a compartment's code.
pub(crate) fn tagged_call(_on: bool) -> Option<dsx_syscall::Call> {
    None
}

/// A thread that starts with no registers, which the kernel gives it.
pub(crate) const START: u64 = aarch64::USER_START;

/// Has the thread go on with `result` as its system call's.
pub(crate) fn set_result(thread: &Thread, result: u64) -> Result<(), dsx_syscall::Error> {
    thread.set(&[(Reg::X0, result)])
}

/// The thread's frame, for the kernel.
pub(crate) fn frame(thread: &Thread) -> Result<Frame, dsx_syscall::Error> {
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    frame[..GUEST_FRAME.len()].copy_from_slice(&thread.frame()?);
    Ok(frame)
}

/// Has the thread go on with exactly the kernel's frame.
pub(crate) fn set_frame(thread: &mut Thread, frame: &Frame) -> Result<(), dsx_syscall::Error> {
    let mut registers = [0; GUEST_FRAME.len()];
    registers.copy_from_slice(&frame[..GUEST_FRAME.len()]);
    registers[aarch64::FRAME_TPIDRRO] = 0;
    thread.set_frame(&registers)
}

/// The host has the registers of an ARM64 thread at hand, so it is always given them.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn goes_back(
    _thread: &mut Thread,
    _frame: &Frame,
    _write: impl FnOnce(u64, &[u64]) -> bool,
) -> bool {
    false
}

/// No ARM64 thread waits in its processor's place, so none has to: the kernel's code there never says so
/// (`asm/carries.h`), as it has no way back behind the one that leaves the compartment.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn goes_on(_thread: &mut Thread) -> bool {
    false
}

/// The parts the thread's extended state has: an ARM64 thread's records say it themselves.
pub(crate) fn features(_thread: &Thread) -> u64 {
    0
}

/// Gives the thread an x86-64 kernel's debug registers, which this processor has none of.
pub(crate) fn set_debug(_thread: &Thread, _registers: [u64; 5]) -> bool {
    false
}

/// Gives the thread the kernel's breakpoints and watchpoints. `false`, with the thread as it
/// was, when its processor refuses them.
pub(crate) fn set_debug_pairs(thread: &Thread, pairs: &[u64; 64]) -> bool {
    thread.set_debug_pairs(pairs).unwrap_or(false)
}

/// Whether the kernel reads all of the thread's registers for `request`, and not a call's alone:
/// `clone`, `clone3`, `rt_sigreturn` and `sigaltstack`.
pub(crate) fn wanted_whole(request: &Request) -> bool {
    const CALLS: [u64; 4] = [220, 435, 139, 132];
    matches!(request, Request::Syscall(call) if CALLS.contains(&call.number))
}

/// The processor says nothing beside its counter that would have to be found out.
#[cfg(windows)]
pub(crate) fn look_at_clock(_thread: &Thread, _request: &Request) {}

/// What the processor said of a fault of the kernel's code: the address, and the syndrome.
pub(crate) fn kernel_fault(exit: &Exit) -> (u64, u64) {
    match exit {
        &Exit::KernelFault { address, syndrome } => (address, syndrome),
        _ => (0, 0),
    }
}

/// Whether the kernel's code touched memory that it could not: it does that again when it goes on.
pub(crate) fn is_touch(exit: &Exit) -> bool {
    // A data abort of the level that the kernel's code runs at.
    matches!(exit, Exit::KernelFault { syndrome, .. } if syndrome >> 26 & 0x3f == 0x25)
}

/// The instruction the thread stands at.
pub(crate) fn stands_at(thread: &Thread) -> Result<u64, dsx_syscall::Error> {
    Ok(thread.get(&[aarch64::Reg::Pc])?[0])
}

/// What the thread tells the kernel for why it left its compartment. An error when the
/// hypervisor cannot run the thread any more.
pub(crate) fn request(thread: &Thread, exit: Exit) -> Result<Request, Box<dyn std::error::Error>> {
    Ok(match exit {
        Exit::Syscall => {
            let registers = thread.get(&aarch64::SYSCALL)?;
            Request::Syscall(Call {
                number: registers[0],
                arguments: std::array::from_fn(|index| registers[index + 1]),
                next: registers[7],
            })
        }
        Exit::Memory {
            address,
            write,
            execute,
        } => Request::Memory {
            address,
            write,
            execute,
        },
        Exit::Fault { syndrome, address } => Request::Exception { syndrome, address },
        Exit::Stopped => Request::Stopped,
        // A thread that has no way into the kernel's code does not leave for these.
        Exit::Outside
        | Exit::KernelMemory { .. }
        | Exit::KernelStopped
        | Exit::KernelFault { .. }
        | Exit::Rings { .. }
        | Exit::Touched
        | Exit::Changed => {
            return Err(format!("the thread was in the kernel's code: {exit:?}").into())
        }
        Exit::Broken { reason } => {
            return Err(format!("the hypervisor cannot run the thread (reason {reason})").into())
        }
    })
}
