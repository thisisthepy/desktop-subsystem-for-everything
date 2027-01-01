//! NVIDIA's libraries of CUDA that were fetched to this computer because a program needed them:
//! which there are, for a person and for the settings app, and removing them.
//!
//! Nobody removes them by themselves. They are big, and the next program would have them fetched
//! again.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

#[cfg_attr(windows, path = "cuda_packages.mingw.rs")]
#[cfg_attr(not(windows), path = "cuda_packages.native.rs")]
mod host;

pub const USAGE: &str = "dsl cuda-packages [--json] | \
             dsl cuda-packages remove <name> <version>|--all";

/// A package that is there.
#[derive(Debug, Clone, PartialEq, Eq)]
struct One {
    name: String,
    version: String,
    /// What it is to the person.
    what: String,
    bytes: u64,
    folder: PathBuf,
}

/// The folder they are in, which the guest's side of CUDA fetches them to.
pub fn store(state: &Path) -> PathBuf {
    state.join("cuda")
}

/// The folders whose changes say that a package came or went, of those that are there.
pub fn watched(state: &Path) -> Vec<PathBuf> {
    let store = store(state);
    let packages = std::fs::read_dir(&store).into_iter().flatten().flatten();
    let packages = packages.map(|entry| entry.path());
    // In this one a package comes, a piece at a time.
    let packages = packages.filter(|path| path.is_dir() && !path.ends_with("coming"));
    let mut folders: Vec<_> = packages.collect();
    folders.sort();
    if store.is_dir() {
        folders.insert(0, store);
    }
    folders
}

/// What the settings app shows: nothing on a host that fetches none.
pub fn shown(state: &Path) -> Value {
    let packages: Vec<Value> = (host::fetched(&store(state)).into_iter())
        .map(|one| {
            json!({
                "name": one.name,
                "version": one.version,
                "what": one.what,
                "bytes": one.bytes,
                "folder": one.folder.display().to_string(),
            })
        })
        .collect();
    json!({
        "packages": packages,
        // Of a package that did not come to its end. The next program goes on with it.
        "unfinished_bytes": host::unfinished(&store(state)),
    })
}

/// Megabytes, as a person reads them.
fn size(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1_000_000))
}

fn list(state: &Path) -> String {
    let store = store(state);
    let (known, unfinished) = (host::fetched(&store), host::unfinished(&store));
    let mut lines: Vec<String> = (known.iter())
        .map(|one| {
            format!(
                "{} {}  {}  NVIDIA's {}, in {}",
                one.name,
                one.version,
                size(one.bytes),
                one.what,
                one.folder.display()
            )
        })
        .collect();
    if unfinished > 0 {
        lines.push(format!(
            "{} of a package that has not come yet",
            size(unfinished)
        ));
    }
    if lines.is_empty() {
        lines.push("no library of NVIDIA's was fetched".to_owned());
    }
    lines.join("\n")
}

/// Does what `words` say after `dsl cuda-packages`, or gives none when they say nothing it knows.
pub fn run(state: &Path, words: &[&str]) -> Option<Result<(), String>> {
    let store = store(state);
    Some(match words {
        [] => {
            println!("{}", list(state));
            Ok(())
        }
        ["--json"] => {
            println!("{}", shown(state));
            Ok(())
        }
        ["remove", "--all"] => {
            let removed: Vec<Result<(), String>> = (host::fetched(&store).iter())
                .map(|one| host::remove(&store, &one.name, &one.version))
                .chain([host::remove_unfinished(&store)])
                .collect();
            let failed: Vec<String> = removed.into_iter().filter_map(Result::err).collect();
            if failed.is_empty() {
                Ok(())
            } else {
                Err(failed.join("\n"))
            }
        }
        ["remove", name, version] => host::remove(&store, name, version),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_what_was_fetched_is_listed_and_goes_by_its_name() {
        let state = std::env::temp_dir().join(format!("dsl-cuda-packages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        assert!(watched(&state).is_empty());
        assert_eq!(shown(&state)["packages"], json!([]));
        let package = store(&state).join("nvidia-cublas-cu12").join("12.6.4.1");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("cublas64_12.dll"), "library").unwrap();
        std::fs::create_dir_all(store(&state).join("coming")).unwrap();
        std::fs::write(store(&state).join("coming").join("some"), "part").unwrap();
        assert_eq!(watched(&state).len(), 2);
        // Only a host that has them this way lists them.
        if cfg!(windows) {
            let said = shown(&state);
            assert_eq!(said["packages"][0]["version"], "12.6.4.1");
            assert_eq!(said["packages"][0]["bytes"], 7);
            assert_eq!(said["unfinished_bytes"], 4);
            assert!(list(&state).contains("NVIDIA's cuBLAS"));
            let wrong = run(&state, &["remove", "nvidia-cublas-cu12", "12.6.4.2"]);
            assert!(wrong.unwrap().is_err());
            run(&state, &["remove", "--all"]).unwrap().unwrap();
            assert_eq!(
                (package.exists(), shown(&state)["unfinished_bytes"].as_u64()),
                (false, Some(0))
            );
        }
        assert!(run(&state, &["remove"]).is_none());
        std::fs::remove_dir_all(state).unwrap();
    }
}
