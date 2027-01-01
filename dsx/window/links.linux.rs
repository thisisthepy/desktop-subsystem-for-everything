//! Linux: `xdg-open` starts the browser that the user chose on their desktop.

pub fn open(url: &str) -> Result<(), String> {
    super::run("xdg-open", url)
}
