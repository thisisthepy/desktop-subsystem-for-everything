//! Gives DSG's programs their names, versions and icons, and links them. `dsg-process` is linked as the shared
//! core links the program of a guest process (link_guest_program.rs). `dsg-kernel` starts also where the host
//! has no interface to its hypervisor, so that it can say so.

use dsg_exe_resources::{embed, names};

include!("../../../../dsx/process/link_guest_program.rs");

fn main() {
    println!("cargo:rerun-if-changed=../../../../dsx/process/link_guest_program.rs");
    println!("cargo:rerun-if-changed=build.rs");
    link_guest_program("dsg-process");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for argument in [
            "/DELAYLOAD:WinHvPlatform.dll",
            "delayimp.lib",
            "/DEPENDENTLOADFLAG:0x800",
        ] {
            println!("cargo:rustc-link-arg-bin=dsg-kernel={argument}");
        }
    }
    embed("dsg-kernel", &names::KERNEL);
    embed("dsg-process", &names::PROCESS);
    embed("dsg-notice", &names::NOTICE);
}
