//! Gives the library the drivers that go onto the guest's disk: that of its screen, which `guest/screen/build.ps1` builds,
//! and that of its keyboard and mouse (`guest/input/build.ps1`). Their paths are in `DSW_SCREEN_DRIVER` and
//! `DSW_INPUT_DRIVER`. Without the first the guest shows nothing, and without the second it hears nothing of the user.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::env::var_os("OUT_DIR").expect("cargo names the folder");
    for (named, name) in [
        ("DSW_SCREEN_DRIVER", "dswscreen.sys"),
        ("DSW_INPUT_DRIVER", "dswinput.sys"),
    ] {
        println!("cargo:rerun-if-env-changed={named}");
        let driver = std::env::var_os(named).filter(|path| !path.is_empty());
        let bytes = driver.map_or_else(Vec::new, |path| {
            println!("cargo:rerun-if-changed={}", path.to_string_lossy());
            std::fs::read(&path).unwrap_or_else(|why| panic!("{}: {why}", path.to_string_lossy()))
        });
        let into = std::path::Path::new(&out).join(name);
        std::fs::write(into, bytes).expect("the driver is written for the library");
    }
}
