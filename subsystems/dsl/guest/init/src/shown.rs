//! What the host has for a part and shows the guest: folders of its files, and devices that
//! programs of the host answer. The parts say which (`guest/<part>/additions.rs`).

/// Everyone may read and run what is in the host's folders, and nobody may change it. Without this
/// they would be for root alone, as the guest's kernel has folders of the host otherwise.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const ACCESS: &str = "fmode=555,dmode=555";

/// Mounts the host's folder `name` in `here`, once for every distribution. Whether it is there.
#[cfg(target_os = "linux")]
pub fn mounted(here: &str, name: &str) -> bool {
    let place = std::path::Path::new(here).join(name);
    if place.is_dir() {
        return true;
    }
    let fixed = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV;
    match crate::sys::mount(name, &place, "hosted", fixed, ACCESS) {
        Ok(()) => true,
        Err(why) => {
            eprintln!("dsl-init: the host's folder {name} is not there: {why}");
            let _ = std::fs::remove_dir(&place);
            false
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn mounted(_here: &str, _name: &str) -> bool {
    false
}

/// Any user of a distribution may use the device, as with the nodes of a GPU's driver. Each
/// distribution's node is made with the access this one has.
#[cfg(target_os = "linux")]
pub fn open_to_all(node: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(why) = std::fs::set_permissions(node, std::fs::Permissions::from_mode(0o666)) {
        eprintln!("dsl-init: only root may use {node}: {why}");
    }
}

#[cfg(not(target_os = "linux"))]
pub fn open_to_all(_node: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_every_user_may_read_and_run_the_hosts_files_and_nobody_may_write_them() {
        for option in ACCESS.split(',') {
            let (_, mode) = option.split_once('=').unwrap();
            assert_eq!(u32::from_str_radix(mode, 8), Ok(0o555), "{option}");
        }
        assert!(ACCESS.contains("fmode=") && ACCESS.contains("dmode="));
    }
}
