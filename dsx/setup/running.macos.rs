//! macOS: the processes there are, as `ps` lists them for every user.

use std::process::Command;

/// How many processes run a program whose file is called `name`, whoever started them.
pub fn count(name: &str) -> Result<usize, String> {
    let said = Command::new("/bin/ps")
        .args(["-axo", "comm="])
        .output()
        .map_err(|why| format!("ps: {why}"))?;
    if !said.status.success() {
        return Err(format!("ps: {}", said.status));
    }
    let list = String::from_utf8_lossy(&said.stdout);
    let runs = |line: &&str| line.trim_end().rsplit('/').next() == Some(name);
    Ok(list.lines().filter(runs).count())
}
