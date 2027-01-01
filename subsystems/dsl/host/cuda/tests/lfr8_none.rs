//! A host that takes no connection, as one whose driver cannot be loaded.

use cuda::calls::*;
use dsl_cuda_calls::{Hello, HANDLE};
use dsl_cuda_link::{Connection, Host};
use std::io;
use std::sync::Arc;

struct Nobody;

impl Host for Nobody {
    fn connect(&self, _: &[u8; Hello::LEN], _: &[u8]) -> io::Result<Box<dyn Connection>> {
        Err(io::ErrorKind::ConnectionRefused.into())
    }

    fn map(&self, _: u64, _: usize) -> io::Result<*mut u8> {
        Err(io::ErrorKind::OutOfMemory.into())
    }

    unsafe fn unmap(&self, _: *mut u8, _: usize) {}

    fn keep(&self, _: u64, _: usize) -> bool {
        false
    }

    fn release(&self, _: u64, _: usize) {}

    fn hand_over(&self, _: &[u8; Hello::LEN], _: &[u8; HANDLE]) -> io::Result<i32> {
        Err(io::ErrorKind::ConnectionRefused.into())
    }

    fn handed(&self, _: i32) -> io::Result<[u8; HANDLE]> {
        Err(io::ErrorKind::InvalidData.into())
    }

    fn chance(&self) -> io::Result<[u64; 2]> {
        Ok([1, 2])
    }

    fn copied(&self, _: extern "C" fn()) {}

    fn say(&self, _: &str) {}

    fn print(&self, _: bool, _: &[u8]) {}
}

#[test]
fn lfr8_without_a_driver_there_is_no_device() {
    cuda::reach(Arc::new(Nobody));
    // SAFETY: a call without memory.
    unsafe { assert_eq!(cuInit(0), 100) };
}
