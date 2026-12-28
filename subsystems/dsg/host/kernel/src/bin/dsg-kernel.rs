//! DSG's kernel as a program of this computer: it enters the kernel's image and runs each process
//! of the guest as `dsg-process`.
//!
//! Without a word behind it, it starts what is installed beside it: DSG's kernel, `dsg-xnu`, with the
//! first program that is there for it, `dsg-first-program`.

use std::ffi::OsString;
use std::path::Path;

use dsx_process::programs::{kernel_given, Kernel};

/// The files beside this program in an installation.
const XNU: &str = "dsg-xnu";
const FIRST_PROGRAM: &str = "dsg-first-program";

/// 1 GiB, which the host gives as it is touched, and 512 GiB of addresses, as on a Mac: the kernel sets
/// some aside for each kind of its objects, and addresses are not memory.
const MEMORY: &str = "1024";
const ADDRESSES: &str = "524288";

fn main() {
    let mut arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if arguments.is_empty() {
        match std::env::current_exe().map(|own| installed(&own)) {
            Ok(installed) => arguments = installed,
            Err(why) => fail(&format!("this program cannot find itself: {why}")),
        }
        #[cfg(windows)]
        if dsx_process::hypervisor::usable().is_err() {
            fail(&dsx_process::hypervisor::explain(&"DSG needs it"));
        }
    }
    kernel_given(
        &Kernel {
            name: "dsg-kernel",
            // The release this program belongs to, which the installer's build sets.
            version: option_env!("DSG_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
            guest_program: "dsg-process",
        },
        arguments,
    )
}

fn fail(why: &str) -> ! {
    eprintln!("dsg-kernel: {why}");
    std::process::exit(1)
}

/// The words that start what is installed beside the program `own`.
fn installed(own: &Path) -> Vec<OsString> {
    let words = [
        "--memory",
        MEMORY,
        "--map-range",
        ADDRESSES,
        "--first-files",
    ];
    let files = [FIRST_PROGRAM, XNU].map(|name| own.with_file_name(name).into_os_string());
    words.map(OsString::from).into_iter().chain(files).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr11_without_a_word_it_starts_what_is_installed_beside_it() {
        let folder = Path::new("programs");
        let words = installed(&folder.join("dsg-kernel"));
        let command = dsx_process::programs::Command::parse(words.clone());
        assert!(command.is_some(), "{words:?}");
        assert_eq!(words.last(), Some(&folder.join(XNU).into_os_string()));
        assert!(words.contains(&folder.join(FIRST_PROGRAM).into_os_string()));
    }
}
