//! On Windows the driver has none of these libraries, and they are fetched.

use std::path::Path;

use dsl_host_cuda::published;
pub use dsl_host_cuda::published::{remove, remove_unfinished, unfinished};

use super::One;

pub fn fetched(store: &Path) -> Vec<One> {
    let fetched = published::fetched(store).into_iter();
    let one = |one: published::Fetched| One {
        name: one.name,
        version: one.version,
        what: one.what,
        bytes: one.bytes,
        folder: one.folder,
    };
    fetched.map(one).collect()
}
