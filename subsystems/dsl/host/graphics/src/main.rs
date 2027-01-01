//! `dsl-gfx`, DSL's graphics renderer: Task Manager shows it as "Graphics renderer for Linux".
//!
//! DSL's window manager (`dsl-wm`) starts one for each kernel whose distributions have an app that
//! draws with the GPU, with the place to call back at, and hands it those apps' connections and the
//! textures of their windows. gfxstream is linked into it (the `gfxstream` feature). It has no
//! window and no console, and ends with its window manager, or when no app is left that draws so.
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("dsl-gfx runs on Windows only");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
fn main() {
    use dsx_process::link_listener::connect;
    use dsx_renderer::names::{use_names, Names};
    use dsx_renderer::process::{run, Program};

    static NAMES: Names = Names { program: "dsl-gfx" };
    use_names(&NAMES);
    #[cfg(feature = "gfxstream")]
    let renderer = Some(dsx_gfx_sys::linked!());
    #[cfg(not(feature = "gfxstream"))]
    let renderer = None;
    let program = Program {
        build: concat!("dsl-gfx ", env!("CARGO_PKG_VERSION")).to_owned(),
        renderer,
        connect: |place| connect(place).map_err(|why| why.to_string()),
        adopted: None,
        cap: || 0,
        color_buffers: || None,
    };
    run(&program, &std::env::args().collect::<Vec<_>>())
}
