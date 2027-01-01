//! NVIDIA's cuFFT, cuSPARSE and cuSOLVER of the host, for one program of the guest. They are a part of
//! [`super`], as cuBLAS is: their calls come over the same rings, in their order with the driver's. All
//! of it is made from the definitions of their calls.

use super::*;

/// What the definition of a library's calls makes, and the library's functions for a [`State`].
macro_rules! library {
    ($library:ident, $file:literal) => {
        #[allow(
            non_snake_case,
            non_camel_case_types,
            unused_variables,
            unused_mut,
            dead_code,
            clippy::all
        )]
        pub mod $library {
            use super::*;
            include!(concat!(env!("OUT_DIR"), $file));

            /// None of the calls is the host's side's own, and none of the structures is looked into.
            mod own {}
            mod checks {}
        }

        impl State {
            /// The library's functions: none before the program asked for it.
            fn $library(&self) -> &$library::Api {
                self.process.$library.api()
            }
        }
    };
}

library!(fft, "/fft.rs");
library!(sparse, "/sparse.rs");
library!(solver, "/solver.rs");
