//! Whether what a service starts has a CUDA runtime beside it, by the service's own words.
//!
//! A service names its program, and often its folder and where its programs are. A runtime that comes with
//! one of these is where its publisher puts it, so a few folders are looked into for it and no more. One that
//! is not found so is heard of when it calls the driver (`main.rs`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The names a program loads the runtime by. Another name is not one this subsystem has a library for.
const RUNTIMES: [&str; 2] = ["libcudart.so.12", "libcudart.so.13"];
/// Folders that everything of a system is in, where a library of one program is no other's.
const SHARED: [&str; 3] = ["/", "/usr", "/usr/local"];
/// The most folders in one that are looked into.
const MOST: usize = 64;

/// The paths that `text`, a service's file, has in it.
fn paths(text: &str) -> BTreeSet<&Path> {
    let lines = text.lines().map(str::trim);
    let lines = lines.filter(|line| !line.starts_with(['#', ';']));
    let parts = lines
        .flat_map(|line| line.split(|one: char| one.is_whitespace() || "=:,;\"'".contains(one)));
    // What systemd reads before a program's name.
    parts
        .map(|part| part.trim_start_matches(['-', '@', '+', '!', '|']))
        .filter(|part| part.starts_with('/') && part.len() > 1)
        .map(Path::new)
        .collect()
}

fn inside(folder: &Path) -> impl Iterator<Item = PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.take(MOST).map(|entry| entry.path())
}

fn has(folder: &Path) -> bool {
    RUNTIMES.iter().any(|name| folder.join(name).is_file())
}

/// Whether a package of Python's in `lib` brings one: NVIDIA's own for it, or one inside PyTorch.
fn python(lib: &Path) -> bool {
    let named = |folder: &PathBuf| {
        let name = folder.file_name().unwrap_or_default();
        name.to_string_lossy().starts_with("python3")
    };
    let packages = inside(lib).filter(named);
    let mut packages = packages
        .flat_map(|folder| ["site-packages", "dist-packages"].map(|name| folder.join(name)));
    packages.any(|folder| {
        has(&folder.join("torch/lib"))
            || inside(&folder.join("nvidia")).any(|one| has(&one.join("lib")))
    })
}

/// Whether a runtime comes with what is at `path`.
fn comes_with(path: &Path) -> bool {
    let is_folder = path.is_dir();
    let Some(folder) = (if is_folder { Some(path) } else { path.parent() }) else {
        return false;
    };
    let in_bin = folder.file_name().is_some_and(|name| name == "bin");
    let base = match folder.parent() {
        Some(above) if in_bin => above,
        _ => folder,
    };
    let shared = SHARED.iter().any(|one| Path::new(one) == base);
    let lib = base.join("lib");
    if !shared && [folder, &folder.join("lib"), &lib].into_iter().any(has) {
        return true;
    }
    // An environment of Python's, which has its programs in its own `bin`.
    let environment = |base: &Path| {
        let is = base.join("pyvenv.cfg").is_file() || base.join("conda-meta").is_dir();
        is && python(&base.join("lib"))
    };
    if environment(base)
        || [".venv", "venv"]
            .iter()
            .any(|name| environment(&folder.join(name)))
    {
        return true;
    }
    let Some(name) = path.file_name().filter(|_| !is_folder) else {
        return false;
    };
    // A program's own folder among the libraries, and one for each version of CUDA in it.
    let own = lib.join(name);
    if has(&own) || inside(&own).any(|one| has(&one)) {
        return true;
    }
    let system = name.to_string_lossy().starts_with("python3") && shared;
    system && (python(&base.join("lib")) || python(Path::new("/usr/local/lib")))
}

/// Whether the service of which `text` is the file starts something that comes with a runtime.
pub fn brings_a_runtime(text: &str) -> bool {
    paths(text).into_iter().any(|path| {
        let real = fs::canonicalize(path).ok().filter(|real| real != path);
        comes_with(path) || real.is_some_and(|real| comes_with(&real))
    })
}

/// The service that a process of the group `groups` is of, as the kernel says it (`/proc/<pid>/cgroup`). A
/// service of a user's own systemd is none of the system's.
pub fn service_of(groups: &str) -> Option<&str> {
    let path = groups.lines().find_map(|line| line.strip_prefix("0::"))?;
    let part = path
        .split('/')
        .find(|part| !part.is_empty() && !part.ends_with(".slice"))?;
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b":-_.\\@".contains(&byte);
    (part.ends_with(".service") && !part.starts_with(['.', '-']) && part.bytes().all(plain))
        .then_some(part)
        .filter(|part| !part.starts_with("user@"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_a_service_is_known_by_the_group_the_kernel_has_its_process_in() {
        let of = |path: &str| service_of(&format!("0::{path}\n")).map(str::to_owned);
        assert_eq!(
            of("/system.slice/ollama.service").as_deref(),
            Some("ollama.service")
        );
        assert_eq!(
            of("/system.slice/system-a.slice/a@x.service/run").as_deref(),
            Some("a@x.service")
        );
        for other in [
            "/",
            "/system.slice/docker-1234.scope",
            "/user.slice/user-1000.slice/user@1000.service/app.slice/x.service",
            "/user.slice/user-1000.slice/session-1.scope",
            "/system.slice/a b.service",
            "/system.slice/-r.service",
            "/system.slice/docker-1.scope/x.service",
        ] {
            assert_eq!(of(other), None, "{other}");
        }
        assert_eq!(service_of(""), None);
    }

    #[test]
    fn lfr8_the_paths_of_a_service_are_read_as_systemd_has_them() {
        let text = "[Service]\n# /not/this\nExecStart=-!/opt/a/bin/a serve --at=/srv/m\n\
                    Environment=\"PATH=/usr/bin:/opt/v/bin\" X=1\nWorkingDirectory=/\n";
        let expected = ["/opt/a/bin/a", "/opt/v/bin", "/srv/m", "/usr/bin"];
        assert!(paths(text).into_iter().eq(expected.map(Path::new)));
    }

    /// A folder of a test, which has these files and paths that begin as those of a guest do.
    #[cfg(target_os = "linux")]
    #[test]
    fn lfr8_a_service_that_brings_a_runtime_is_told_from_the_others() {
        let place = std::env::temp_dir().join(format!("dsl-services-{}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        for file in [
            "ollama/bin/ollama",
            "ollama/lib/ollama/cuda_v12/libcudart.so.12",
            "venv/pyvenv.cfg",
            "venv/bin/jupyter",
            "venv/lib/python3.12/site-packages/nvidia/cuda_runtime/lib/libcudart.so.12",
            "app/.venv/pyvenv.cfg",
            "app/.venv/lib/python3.13/site-packages/torch/lib/libcudart.so.13",
            "plain/bin/server",
            "plain/lib/libother.so.1",
            "old/lib/libcudart.so.11.0",
        ] {
            let file = place.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        fs::create_dir_all(place.join("links")).unwrap();
        let link = place.join("links/ollama");
        std::os::unix::fs::symlink(place.join("ollama/bin/ollama"), link).unwrap();
        let at = place.display();
        let brings = |line: String| brings_a_runtime(&format!("[Service]\n{line}\n"));
        assert!(brings(format!("ExecStart={at}/ollama/bin/ollama serve")));
        assert!(brings(format!("ExecStart={at}/links/ollama serve")));
        assert!(brings(format!("ExecStart={at}/venv/bin/jupyter lab")));
        assert!(brings(format!(
            "Environment=\"PATH=/usr/bin:{at}/venv/bin\""
        )));
        assert!(brings(format!("WorkingDirectory={at}/app")));
        for other in ["plain/bin/server", "old/bin/x", "none/bin/x"] {
            assert!(!brings(format!("ExecStart={at}/{other}")), "{other}");
        }
        fs::remove_dir_all(place).unwrap();
    }
}
