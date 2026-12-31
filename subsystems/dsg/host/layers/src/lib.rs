//! Whose each layer of DSG's system is: Galapagos's, or Apple's own that the user brought.
//!
//! Galapagos's layers are made in another project. This package has the other half: what the user
//! chose, what the user confirms before a file of Apple's is touched, the system of
//! Apple's that the user brought (iOS first, then iPadOS and macOS), and the files that were taken of it, so that they can all go again.
//!
//! - Every layer is Galapagos's until the user chooses otherwise.
//! - No file of Apple's is in this repository or in what is installed.
//! - Nothing here makes a computer look like a Mac, and nothing gets around encryption or a check
//!   of a signature. What cannot be read as it comes is refused, with the reason.
//!
//! `README.md` beside this says what comes next.

mod choices;
mod consent;
mod layer;
mod store;
mod system;

pub use choices::{Change, Choices};
pub use consent::{Agreed, NOTICE};
pub use layer::{Layer, Maker};
pub use store::Store;
pub use system::{kernels_version, AppleSystem, Refused, System};
