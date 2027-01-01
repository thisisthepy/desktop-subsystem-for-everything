//! Where a guest process's time goes is not counted on macOS: these are what the code that is the same on
//! every host says it by.

use dsx_syscall::Channel;
use std::time::Instant;

pub fn clock() -> Option<Instant> {
    None
}

pub enum On {
    Attaching,
    Running,
}

pub fn cycled(_channel: &Channel, _on: On) {}

pub fn stood<T>(wait: impl FnOnce() -> T) -> T {
    wait()
}

pub fn reached(_channel: &Channel, _from: u64, _has: bool, _constant: bool, _behind: bool) {}

pub fn attached(channel: &Channel, _from: Option<Instant>) {
    cycled(channel, On::Attaching);
}

/// Why a thread left the kernel's code in the middle.
#[derive(Debug, Clone, Copy)]
pub enum Leaves {
    Itself,
    Fault,
    Stopped,
    WithoutPiece,
}

pub fn leaves(_channel: &Channel, _why: Leaves, _call: Option<u64>) {}

pub enum Touch {
    Heard,
    There,
    Given,
    Stopped,
}

pub fn touched(_channel: &Channel, _way: Touch) {}
