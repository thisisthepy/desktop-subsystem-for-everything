//! A password while a program has it: in one piece of memory, which is wiped as it goes.

use std::fmt;

/// Overwrites `bytes` with zeros in a way the compiler keeps, for memory that held a password.
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // A volatile write, so the wipe is not optimised away.
        // SAFETY: a valid, aligned pointer to a byte of the slice.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

/// A password as typed, UTF-8, wiped from memory when dropped. It is never cloned, printed or
/// stored.
pub struct Password(Vec<u8>);

impl Password {
    pub fn new(bytes: Vec<u8>) -> Password {
        Password(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

impl PartialEq for Password {
    fn eq(&self, other: &Password) -> bool {
        self.0 == other.0
    }
}

impl Eq for Password {}
