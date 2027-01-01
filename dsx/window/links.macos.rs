//! macOS: `open` starts the browser that the user chose in System Settings.

pub fn open(url: &str) -> Result<(), String> {
    super::run("/usr/bin/open", url)
}
