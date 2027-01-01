//! The operating systems of a user and the kernel that each runs on.
//!
//! Every installed distribution has a kernel of its own, which is one process of the host and runs only
//! while the distribution does. A desktop with a file system of its own is a second system of the same
//! kernel, in namespaces of its own. Such a system is named after the distribution it was added to, so
//! that its name says which kernel is its own: a distribution's name has no [`JOINS`] in it
//! ([`crate::import::check_name`]).

pub use dsl_base_protocol::settings::JOINS;

/// The kernel that the system `id` runs on, by the name of the distribution that has it.
pub fn kernel_of(id: &str) -> &str {
    id.split_once(JOINS).map_or(id, |(kernel, _)| kernel)
}

/// The system of the desktop `desktop` that was added to `distribution` with a file system of its own.
pub fn system_of(distribution: &str, desktop: &str) -> String {
    format!("{distribution}{JOINS}{desktop}")
}

/// The desktop that the system `id` is; `None` for a distribution.
pub fn desktop_of(id: &str) -> Option<&str> {
    id.split_once(JOINS).map(|(_, desktop)| desktop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr39_a_system_says_by_its_name_which_kernel_it_runs_on() {
        assert_eq!(kernel_of("ubuntu-26.04"), "ubuntu-26.04");
        assert_eq!(kernel_of("ubuntu-26.04+zorin-18-core"), "ubuntu-26.04");
        assert_eq!(desktop_of("ubuntu-26.04"), None);
        let system = system_of("ubuntu-26.04", "zorin-18-core");
        assert_eq!(desktop_of(&system), Some("zorin-18-core"));
        assert!(crate::import::check_name("ubuntu-26.04+zorin-18-core").is_err());
    }
}
