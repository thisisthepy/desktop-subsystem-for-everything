// The part of each platform crate's build script that links gfxstream's renderer into the
// subsystem's renderer program and the integration tests, which play it, when the crate's `gfxstream` feature asks for it.
// Each platform's build.rs includes this file (include!), so the rule exists once.
//
// dsx-gfx-sys's build script found the static library and the system libraries it needs, and
// hands them on as DEP_DSX_GFX_BACKEND_LINK_ARGS. No other program of the crate is given them,
// so the service, the window manager and the other programs link none of the renderer.

/// Gives the renderer's link arguments to the program `program` (the subsystem's renderer
/// program, by its binary's name) with its own unit tests, and to the integration tests; returns
/// whether the `gfxstream` feature asked for them.
#[allow(dead_code)]
fn link_renderer(program: &str) -> bool {
    link_renderer_into(program, true)
}

/// [`link_renderer`], for a crate that says whether it has integration tests (`tests`): Cargo refuses
/// arguments for tests that are not there. The program's own unit tests are linked in either case.
fn link_renderer_into(program: &str, tests: bool) -> bool {
    /// What dsx-gfx-sys puts between the arguments.
    const SEPARATOR: char = '\u{9}';
    if std::env::var_os("CARGO_FEATURE_GFXSTREAM").is_none() {
        return false;
    }
    let args = std::env::var("DEP_DSX_GFX_BACKEND_LINK_ARGS")
        .expect("dsx-gfx-sys hands on the renderer's link arguments with its `link` feature");
    if let Ok(archive) = std::env::var("DEP_DSX_GFX_BACKEND_ARCHIVE") {
        // A new archive relinks the program.
        println!("cargo:rerun-if-changed={archive}");
    }
    for arg in args.split(SEPARATOR).filter(|arg| !arg.is_empty()) {
        println!("cargo:rustc-link-arg-bin={program}={arg}");
        if tests {
            println!("cargo:rustc-link-arg-tests={arg}");
        }
    }
    if let Ok(target) = std::env::var("DEP_DSX_GFX_BACKEND_MACOS_DEPLOYMENT_TARGET") {
        // rustc links for MACOSX_DEPLOYMENT_TARGET, or its own older default without it: the
        // crate's programs are linked for the macOS the archive was built for, the one the
        // app declares, whatever the environment of the cargo command says.
        println!("cargo:rustc-env=MACOSX_DEPLOYMENT_TARGET={target}");
    }
    true
}
