//! Starting an NT kernel as it is in its files, in the compartment of DSW's kernel process.
//!
//! No firmware and no loader of the system's runs here. This does a loader's work with the files the
//! user installed: it puts the kernel and the libraries it names into the guest's memory, at the
//! addresses where such a kernel stands, and hands it what a loader hands it. The files are read
//! and never changed, and no code in memory is but where the files themselves say that an address is to
//! be filled in, as every loader does. Nothing of those files is in this repository: what differs from
//! one build to the next, such as where a field of a structure is, is read from the files as well.
//!
//! - [`bytes`]: reading numbers and texts out of a file.
//! - [`pe`]: a program file of the guest's: its parts, addresses, imports and exports.
//! - [`api_sets`]: which library stands for a name that is no library's.
//! - [`symbols`]: the structures of the kernel, from its maker's file of symbols.
//! - [`hive`]: the guest's settings, as far as the start needs them.
//! - [`settings`]: settings as a tree, and the file of them.
//! - [`made`]: settings of our own, for a guest that has none to begin with.
//! - [`release`]: which release of the guest's system may be started.
//! - [`space`]: the guest's memory and the tables of the kernel's addresses.
//! - [`linked`]: the kernel and its libraries in the guest's memory, each knowing where the others are.
//! - [`acpi`]: what the computer has, in the tables an NT kernel looks for.
//! - [`computer`]: what the computer says of itself, which programs look for.
//! - [`processor`]: what the processor begins with, and its registers that no hypervisor knows.
//! - [`firmware`]: the services of the firmware that the kernel finds, and its map of memory.
//! - [`drivers`]: which drivers are there before the kernel can read a disk.
//! - [`disk`]: the disk that the guest starts from, and our driver of it.
//! - [`screen`]: what the guest shows, and our driver of it.
//! - [`handed`]: what the loader hands the kernel.
//! - [`start`]: all of it, and running the kernel.

pub mod acpi;
pub mod api_sets;
pub mod bytes;
pub mod closed;
pub mod computer;
pub mod disk;
pub mod drivers;
pub mod firmware;
pub mod handed;
pub mod hive;
pub mod input;
pub mod link;
pub mod linked;
pub mod logged;
pub mod made;
pub mod pe;
pub mod processor;
pub mod release;
pub mod screen;
pub mod settings;
pub mod space;
pub mod start;
pub mod symbols;
#[cfg(test)]
mod testing;
pub mod traced;
pub mod unit;
pub mod whole;
pub mod zone;

/// Why the kernel cannot be started, in words for the user.
pub type Result<T> = std::result::Result<T, String>;
