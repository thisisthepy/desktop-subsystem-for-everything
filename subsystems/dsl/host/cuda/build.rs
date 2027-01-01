//! Writes the host's side of the calls from their definition, which the guest's side is made of,
//! and gives `dsl-cuda` its name, version and icon.

use dsl_cuda_calls::{generate::Table, CUDA, NVML};
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    dsl_exe_resources::embed("dsl-cuda", &dsl_exe_resources::names::GPU);
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo says where"));
    let tables = [
        ("cuda.rs", Table::parse(CUDA)),
        ("runtime.rs", dsl_cuda_calls::runtime()),
        ("blas.rs", dsl_cuda_calls::blas()),
        ("dnn.rs", dsl_cuda_calls::dnn()),
        ("fft.rs", dsl_cuda_calls::fft()),
        ("sparse.rs", dsl_cuda_calls::sparse()),
        ("solver.rs", dsl_cuda_calls::solver()),
        ("nvml.rs", Table::parse(NVML)),
    ];
    for (name, table) in tables {
        let table = table.expect("the definition of the calls");
        std::fs::write(out.join(name), table.host()).expect("the generated file");
    }
}
