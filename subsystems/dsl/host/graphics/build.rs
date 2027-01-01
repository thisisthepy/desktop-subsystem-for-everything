//! Links gfxstream's renderer into `dsl-gfx`, and gives the program its name, version and icon.

include!("../../../../dsx/hal/graphics/renderer/sys/link_renderer.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    dsl_exe_resources::embed("dsl-gfx", &dsl_exe_resources::names::GRAPHICS);
    // The package is the program alone.
    link_renderer_into("dsl-gfx", false);
}
