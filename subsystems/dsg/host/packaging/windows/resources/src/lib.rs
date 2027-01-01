//! The names, version information and icon every DSG program carries, as resources of Windows.
//!
//! Task Manager and the taskbar name a program by them. The build script of the programs calls
//! [`embed`] with each program's name of [`names`].

use std::path::Path;

use dsx_exe_resources::{languages::COUNT, Product, Program};

/// What every DSG program says of where it is from.
const PRODUCT: Product<'static> = Product {
    name: "DSG",
    company: "ThisIsThePy",
    version_variable: "DSG_VERSION",
};

/// DSG's logo: `.github/assets/dsg-logo.svg` at each size, cut to the picture itself.
const ICON: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/logo.ico");

/// What the desktop calls a program, in the order of [`dsx_exe_resources::languages::TAGS`].
pub type Name = [&'static str; COUNT];

pub mod names {
    //! What the desktop calls each DSG program. Renaming one is a change here alone.

    use super::Name;

    /// `dsg-kernel.exe`: the kernel's process.
    pub const KERNEL: Name = [
        "Kernel for DSG",
        "DSG용 커널",
        "カーネル (DSG 用)",
        "适用于 DSG 的内核",
        "適用於 DSG 的核心",
        "Núcleo para DSG",
        "Noyau pour DSG",
        "Kernel für DSG",
        "Kernel para DSG",
        "Ядро для DSG",
        "Kernel per DSG",
        "Nhân cho DSG",
        "Kernel untuk DSG",
        "Çekirdek (DSG için)",
    ];
    /// `dsg-process.exe`: each process of the guest.
    pub const PROCESS: Name = [
        "Process of DSG",
        "DSG 프로세스",
        "DSG のプロセス",
        "DSG 进程",
        "DSG 處理程序",
        "Proceso de DSG",
        "Processus de DSG",
        "Prozess von DSG",
        "Processo do DSG",
        "Процесс DSG",
        "Processo di DSG",
        "Tiến trình của DSG",
        "Proses DSG",
        "DSG işlemi",
    ];
    /// `dsg-notice.exe`: what is started before one of those is ended from outside.
    pub const NOTICE: Name = ["DSG process ending"; super::COUNT];
}

/// For a build script: gives the program `bin` its name, DSG's version and DSG's logo.
pub fn embed(bin: &str, name: &Name) {
    let program = Program {
        bin,
        description: name[0],
        descriptions: Some(name),
        icon: Path::new(ICON),
    };
    PRODUCT.embed(&program, Vec::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr13_every_program_says_it_is_dsgs_and_has_no_other_companys_mark() {
        let all = [names::KERNEL, names::PROCESS, names::NOTICE];
        for text in all.iter().flatten() {
            assert!(text.contains("DSG"), "{text} does not say whose it is");
            for mark in ["Windows", "Darwin", "Apple", "macOS"] {
                assert!(!text.contains(mark), "{text} has the mark {mark}");
            }
        }
    }

    #[test]
    fn x_fr13_the_logo_is_an_icon_with_the_sizes_the_desktop_shows() {
        let images = dsx_exe_resources::parse_ico(&std::fs::read(ICON).unwrap()).unwrap();
        for side in [16, 20, 24, 32, 40, 48, 64, 0] {
            assert!(images.iter().any(|image| image.width == side), "no {side}");
        }
    }
}
