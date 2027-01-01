//! Writes the exported functions from the definition of the calls.

use dsl_cuda_calls::{generate::Table, hash, Library, CUDA};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libcuda.so.1");
    }
    let table = Table::parse(CUDA).expect("the definition of the calls");
    let out = std::env::var_os("OUT_DIR").expect("cargo says where");
    let together = hash(Library::Cuda).expect("the definitions of the calls");
    let code = format!(
        "{}/// Of the calls of all libraries here.\npub const TOGETHER: u64 = {together:#x};\n",
        table.guest()
    );
    std::fs::write(std::path::Path::new(&out).join("calls.rs"), code).expect("the generated file");
}
