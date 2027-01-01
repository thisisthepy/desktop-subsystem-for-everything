//! Writes the exported functions from the definition of the calls.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let table = dsl_cuda_calls::blas().expect("the definition of the calls");
    let out = std::env::var_os("OUT_DIR").expect("cargo says where");
    std::fs::write(std::path::Path::new(&out).join("calls.rs"), table.guest())
        .expect("the generated file");
}
