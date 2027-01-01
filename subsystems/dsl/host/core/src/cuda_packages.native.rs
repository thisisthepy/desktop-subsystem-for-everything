//! On the other hosts a program has its own, which works with the driver, or there is no CUDA.

use std::path::Path;

use super::One;

pub fn fetched(_store: &Path) -> Vec<One> {
    Vec::new()
}

pub fn unfinished(_store: &Path) -> u64 {
    0
}

pub fn remove(_store: &Path, name: &str, version: &str) -> Result<(), String> {
    Err(format!(
        "no {name} {version} was fetched: this host fetches none"
    ))
}

pub fn remove_unfinished(_store: &Path) -> Result<(), String> {
    Ok(())
}
