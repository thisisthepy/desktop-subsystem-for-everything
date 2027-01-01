//! Writes the exported functions from the definitions of the calls.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::env::var_os("OUT_DIR").expect("cargo says where");
    let tables = [
        ("fft.rs", dsl_cuda_calls::fft()),
        ("sparse.rs", dsl_cuda_calls::sparse()),
        ("solver.rs", dsl_cuda_calls::solver()),
    ];
    for (name, table) in tables {
        let table = table.expect("the definition of the calls");
        std::fs::write(std::path::Path::new(&out).join(name), table.guest())
            .expect("the generated file");
    }
}
