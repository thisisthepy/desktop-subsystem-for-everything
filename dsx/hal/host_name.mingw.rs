//! Windows' name of the computer: its DNS host name (`ComputerNamePhysicalDnsHostname`), with the capitals it was
//! given and without a domain, which is the one WSL's service gives its guest (`GetLinuxHostName` of microsoft/WSL).
//!
//! It is the computer's from its start to its end: Windows takes a new one with the next start, so there is nothing
//! to watch.

use std::io::Result;

use windows_sys::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};

pub(super) fn now() -> Option<String> {
    // Room for a label of a DNS name and more.
    let mut name = [0u16; 256];
    let mut length = name.len() as u32;
    // SAFETY: room of as many letters as is said, which the call writes the length of into.
    let got = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            name.as_mut_ptr(),
            &mut length,
        )
    };
    let name = name.get(..length as usize).filter(|_| got != 0)?;
    Some(String::from_utf16_lossy(name))
}

pub(super) struct Watch;

impl Watch {
    pub(super) fn new(_: Box<dyn Fn() + Send + Sync>) -> Result<Self> {
        Ok(Self)
    }
}
