//! DSL's compositor in a distribution.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    // As the X server's starter, by the name it is found under.
    if let Some(error) = dsl_compositor::server::xwayland::start_as_server() {
        eprintln!("dsl-compositor: the X server does not start: {error}");
        return std::process::ExitCode::FAILURE;
    }
    let uid = std::env::args().nth(1).and_then(|uid| uid.parse().ok());
    let Some(uid) = uid else {
        eprintln!("usage: dsl-compositor <the user's number>");
        return std::process::ExitCode::FAILURE;
    };
    match dsl_compositor::server::run(uid) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dsl-compositor: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("dsl-compositor runs in a distribution of Linux");
    std::process::exit(1);
}
