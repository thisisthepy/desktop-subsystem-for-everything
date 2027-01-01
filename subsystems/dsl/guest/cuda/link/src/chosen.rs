//! The GPUs that a container was given, when that is not all of them.
//!
//! Every GPU of the computer is behind one device, so what a container was given has to be said another
//! way: it has a folder for each in [`FOLDER`], by the number `nvidia-smi` has for it (`additions.rs`).
//! A program that is started in the container later sees that too, which it would not with a variable.
//! It is no lock: whoever has the device can ask the host for any GPU, as in a container of WSL.

use std::path::Path;
use std::sync::OnceLock;

const FOLDER: &str = "/run/dsl/gpus";

/// The numbers of the GPUs, or nothing when it is all of them.
pub fn chosen() -> &'static [u32] {
    static CHOSEN: OnceLock<Vec<u32>> = OnceLock::new();
    CHOSEN.get_or_init(|| in_folder(Path::new(FOLDER)))
}

fn in_folder(folder: &Path) -> Vec<u32> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let names = entries.map(|entry| entry.file_name());
    let mut numbers: Vec<u32> = names
        .filter_map(|name| name.to_str()?.parse().ok())
        .collect();
    numbers.sort_unstable();
    numbers
}

/// The value that the driver gets for the variable `name`, of which the program has `value`, when it may
/// see only `chosen`.
///
/// The driver numbers them as `nvidia-smi` then, and the numbers the program says itself are among those it
/// sees. A GPU it names in another way stays as it is.
pub(crate) fn variable(chosen: &[u32], name: &str, value: Option<String>) -> Option<String> {
    if chosen.is_empty() {
        return value;
    }
    match name {
        "CUDA_DEVICE_ORDER" => Some("PCI_BUS_ID".to_owned()),
        "CUDA_VISIBLE_DEVICES" => {
            let Some(value) = value else {
                let all: Vec<String> = chosen.iter().map(u32::to_string).collect();
                return Some(all.join(","));
            };
            let one = |asked: &str| match asked.trim().parse::<usize>() {
                Ok(number) => chosen.get(number).map(u32::to_string),
                // A name of the driver's. What is neither ends the list for the driver, too.
                Err(_) => Some(asked.trim().to_owned()),
            };
            // The driver stops at the first number that no GPU has, and so does this.
            let seen: Vec<String> = value.split(',').map_while(one).collect();
            Some(seen.join(","))
        }
        _ => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_a_container_with_some_of_the_gpus_has_these_and_numbers_them_from_nought() {
        let folder = std::env::temp_dir().join(format!("dsl-chosen-{}", std::process::id()));
        assert_eq!(in_folder(&folder), []);
        for name in ["10", "3", "x"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        let chosen = in_folder(&folder);
        std::fs::remove_dir_all(folder).unwrap();
        assert_eq!(chosen, [3, 10]);
        let seen = |value: Option<&str>| {
            variable(&chosen, "CUDA_VISIBLE_DEVICES", value.map(str::to_owned)).unwrap()
        };
        assert_eq!(seen(None), "3,10");
        assert_eq!(seen(Some("1")), "10");
        assert_eq!(seen(Some("1, 0")), "10,3");
        assert_eq!(seen(Some("0,2,1")), "3");
        assert_eq!(seen(Some("")), "");
        assert_eq!(seen(Some("-1")), "-1");
        assert_eq!(seen(Some("GPU-1234")), "GPU-1234");
        let order = variable(&chosen, "CUDA_DEVICE_ORDER", None);
        assert_eq!(order.as_deref(), Some("PCI_BUS_ID"));
        assert_eq!(variable(&chosen, "CUDA_LAUNCH_BLOCKING", None), None);
        // With all of them nothing is another.
        assert_eq!(variable(&[], "CUDA_VISIBLE_DEVICES", None), None);
        assert_eq!(variable(&[], "CUDA_DEVICE_ORDER", None), None);
    }
}
