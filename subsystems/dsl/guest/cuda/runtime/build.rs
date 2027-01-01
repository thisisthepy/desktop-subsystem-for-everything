//! Writes the exported functions from the definition of the calls.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let table = dsl_cuda_calls::runtime().expect("the definition of the calls");
    let out = std::env::var_os("OUT_DIR").expect("cargo says where");
    let calls = match std::env::var_os("CARGO_FEATURE_CUDA13") {
        Some(_) => table.guest_in13(),
        None => table.guest(),
    };
    std::fs::write(std::path::Path::new(&out).join("calls.rs"), calls).expect("the generated file");
}
