//! Windows: a subsystem's profiles in the computer's terminal program, as a JSON fragment
//! extension. The terminal reads every file in
//! `%ProgramData%\Microsoft\Windows Terminal\Fragments\<product>` for every user, and in the
//! same folders of `%LOCALAPPDATA%` for that user alone, so writing the file adds the profiles
//! and removing the folder takes them away.

use std::path::{Path, PathBuf};

use super::{fragment_json, TerminalProfile};

/// The fragment's file name in the product's folder.
pub const FRAGMENT_FILE: &str = "profiles.json";

/// Where the terminal reads `product`'s fragments, under `data`: the computer's ProgramData
/// folder for every user, or one user's local application data.
pub fn fragment_folder_in(data: &Path, product: &str) -> PathBuf {
    data.join("Microsoft")
        .join("Windows Terminal")
        .join("Fragments")
        .join(product)
}

/// [`fragment_folder_in`] the computer's ProgramData folder.
pub fn fragment_folder(product: &str) -> Option<PathBuf> {
    std::env::var_os("ProgramData").map(|dir| fragment_folder_in(Path::new(&dir), product))
}

/// Writes `profiles` to `folder`, replacing the file whole, never half written.
pub fn write_in(folder: &Path, profiles: &[TerminalProfile]) -> Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let path = folder.join(FRAGMENT_FILE);
    let partial = folder.join(format!("{FRAGMENT_FILE}.partial"));
    std::fs::write(&partial, fragment_json(profiles))
        .map_err(|e| format!("{}: {e}", partial.display()))?;
    std::fs::rename(&partial, &path).map_err(|e| format!("{}: {e}", path.display()))
}

/// [`write_in`] `product`'s folder on this computer.
pub fn write(product: &str, profiles: &[TerminalProfile]) -> Result<(), String> {
    write_in(
        &fragment_folder(product).ok_or("ProgramData is not set")?,
        profiles,
    )
}

/// Removes a product's fragment folder. One already gone is no error.
pub fn remove_in(folder: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(folder) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", folder.display())),
    }
}

/// [`remove_in`] `product`'s folder on this computer.
pub fn remove(product: &str) -> Result<(), String> {
    remove_in(&fragment_folder(product).ok_or("ProgramData is not set")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::profile;

    #[test]
    fn fr46_the_fragment_goes_in_the_terminals_fragment_folder() {
        assert_eq!(
            fragment_folder_in(Path::new(r"C:\ProgramData"), "DSA"),
            Path::new(r"C:\ProgramData\Microsoft\Windows Terminal\Fragments\DSA")
        );
    }

    #[test]
    fn fr46_writing_adds_the_profiles_and_removing_takes_them_away() {
        let folder = std::env::temp_dir().join(format!("dsx-terminal-fr46-{}", std::process::id()));
        let _ = remove_in(&folder);
        let p = profile(
            "DSA",
            "Android 17",
            vec!["dsa".into(), "shell".into()],
            "i",
            "~",
        );
        write_in(&folder, &[p]).unwrap();
        let text = std::fs::read_to_string(folder.join(FRAGMENT_FILE)).unwrap();
        assert!(text.contains("Android 17 (DSA)"));
        remove_in(&folder).unwrap();
        assert!(!folder.exists());
        remove_in(&folder).unwrap();
    }
}
