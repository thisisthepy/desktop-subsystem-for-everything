//! Gives the program its name, version and icon, and the driver of the guest's system disk, which `guest/disk/build.ps1`
//! builds. Its path is in `DSW_DISK_DRIVER`. Without it the program starts a guest that has no disk.

use dsw_exe_resources::{embed, names};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    embed("dsw-kernel", &names::KERNEL);
    // It starts also where the host has no interface to its hypervisor, so that it can say so.
    let of = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}")).unwrap_or_default();
    if of("ENV") == "msvc" && of("ARCH") == "x86_64" {
        for argument in [
            "/DELAYLOAD:WinHvPlatform.dll",
            "/DELAYLOAD:WinHvEmulation.dll",
            "delayimp.lib",
            "/DEPENDENTLOADFLAG:0x800",
        ] {
            println!("cargo:rustc-link-arg-bin=dsw-kernel={argument}");
        }
    }

    let out = std::env::var_os("OUT_DIR").expect("cargo names the folder");
    println!("cargo:rerun-if-env-changed=DSW_DISK_DRIVER");
    let driver = std::env::var_os("DSW_DISK_DRIVER").filter(|path| !path.is_empty());
    let bytes = driver.map_or_else(Vec::new, |path| {
        println!("cargo:rerun-if-changed={}", path.to_string_lossy());
        std::fs::read(&path).unwrap_or_else(|why| panic!("{}: {why}", path.to_string_lossy()))
    });
    let into = std::path::Path::new(&out).join("dswdisk.sys");
    std::fs::write(into, bytes).expect("the driver is written for the program");
}
