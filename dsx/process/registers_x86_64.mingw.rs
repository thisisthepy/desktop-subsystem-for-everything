// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! What a compartment's thread has of an x86-64 guest thread's registers, on Windows: where it
//! starts, how it is given a result or the kernel's frame, and what its exits tell the kernel.
//! A host whose guest threads run with no compartment (Linux) has none of this.

use dsx_syscall::x86_64::{self, Reg, Value, FRAME as GUEST_FRAME};
use dsx_syscall::{Call, Exit, Frame, Request, Thread};

/// A thread that starts with no registers, which the kernel gives it.
pub(crate) const START: u64 = x86_64::USER_START;

/// Has the thread go on with `result` as its system call's.
pub(crate) fn set_result(thread: &Thread, result: u64) -> Result<(), dsx_syscall::Error> {
    thread.set(&[(Reg::Rax, Value::Word(result))])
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
    thread.set_frame(&registers)
}

/// As [`set_frame`], for a thread that can go on with it by itself. `write` puts words at an address of the
/// kernel's, or says that it cannot.
pub(crate) fn goes_back(
    thread: &mut Thread,
    frame: &Frame,
    write: impl FnOnce(u64, &[u64]) -> bool,
) -> bool {
    let mut registers = [0; GUEST_FRAME.len()];
    registers.copy_from_slice(&frame[..GUEST_FRAME.len()]);
    thread.goes_back(&registers, write)
}

/// Has the thread go on where it left the kernel's code to wait. `false` when it did not leave so.
pub(crate) fn goes_on(thread: &mut Thread) -> bool {
    thread.goes_on()
}

/// The parts the thread's extended state has, as the bits of XCR0.
pub(crate) fn features(thread: &Thread) -> u64 {
    thread.features()
}

/// Gives the thread DR0 to DR3 and DR7. `false`, with the thread as it was, when its processor
/// refuses them.
pub(crate) fn set_debug(thread: &Thread, registers: [u64; 5]) -> bool {
    thread.set_debug(registers).unwrap_or(false)
}

/// Gives the thread an ARM64 kernel's debug registers, which this processor has none of.
pub(crate) fn set_debug_pairs(_thread: &Thread, _pairs: &[u64; 64]) -> bool {
    false
}

/// Gives the thread an ARM64 kernel's pointer authentication keys, which this processor has
/// none of.
pub(crate) fn set_keys(_thread: &Thread, _keys: &[u64; 10], _enabled: u64) -> bool {
    false
}

/// Whether the kernel reads all of the thread's registers for `request`, and not a call's alone:
/// `clone`, `fork`, `vfork`, `clone3`, `rt_sigreturn`, `sigaltstack` and `arch_prctl`.
pub(crate) fn wanted_whole(request: &Request) -> bool {
    const CALLS: [u64; 7] = [56, 57, 58, 435, 15, 131, 158];
    matches!(request, Request::Syscall(call) if CALLS.contains(&call.number))
}

/// Has the thread's processor say how its counter goes with the host's, if `request` is what a
/// program asks the kernel while it does not: `clock_gettime` of a clock that the counter gives
/// (the real time, the monotonic one, its raw form, the one since the start and TAI), and
/// `gettimeofday`.
pub(crate) fn look_at_clock(thread: &Thread, request: &Request) {
    const CLOCKS: [u64; 5] = [0, 1, 4, 7, 11];
    if let Request::Syscall(call) = request {
        let clock = call.number == 228 && CLOCKS.contains(&call.arguments[0]);
        if clock || call.number == 96 {
            thread.wants_clock();
        }
    }
}

/// What the processor said of a fault of the kernel's code: the address, and the error code.
pub(crate) fn kernel_fault(exit: &Exit) -> (u64, u64) {
    match exit {
        &Exit::KernelFault { address, code, .. } => (address, code.into()),
        _ => (0, 0),
    }
}

/// Whether the kernel's code touched memory that it could not: it does that again when it goes on. A
/// fault with ring 3's bit is none of that code's, whatever it was made in.
pub(crate) fn is_touch(exit: &Exit) -> bool {
    const RING3: u32 = 1 << 2;
    matches!(exit, Exit::KernelFault { vector: 14, code, .. } if code & RING3 == 0)
}

/// The instruction the thread stands at.
pub(crate) fn stands_at(thread: &Thread) -> Result<u64, dsx_syscall::Error> {
    Ok(thread.get(&[x86_64::Reg::Rip])?[0])
}

/// What the thread tells the kernel for why it left its compartment. An error when the
/// hypervisor cannot run the thread any more.
pub(crate) fn request(thread: &Thread, exit: Exit) -> Result<Request, Box<dyn std::error::Error>> {
    Ok(match exit {
        Exit::Syscall => {
            let registers = thread.get(&x86_64::SYSCALL)?;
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
        Exit::Fault { vector: 1 } => Request::Debug {
            status: thread.debug_status(),
        },
        Exit::Fault { vector } => Request::Fault { vector },
        Exit::Stopped => Request::Stopped,
        // What the kernel's code left for is told before this.
        exit @ (Exit::Outside
        | Exit::KernelMemory { .. }
        | Exit::KernelFault { .. }
        | Exit::KernelStopped
        | Exit::Rings { .. }
        | Exit::Touched
        | Exit::Changed) => {
            return Err(format!("no kernel's code runs in this compartment: {exit:?}").into())
        }
        Exit::Broken { reason } => {
            return Err(format!(
                "the hypervisor cannot run the thread (reason {reason}); {}",
                thread.stuck()
            )
            .into())
        }
    })
}
