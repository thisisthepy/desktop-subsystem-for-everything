//! Linux: the processes there are, which every user may see by their names unless the computer's
//! administrator hid them.

/// How many processes run a program called `name`, whoever started them. A name has at most 15 letters.
pub fn count(name: &str) -> Result<usize, String> {
    let processes = std::fs::read_dir("/proc").map_err(|why| format!("/proc: {why}"))?;
    let runs = |process: &std::fs::DirEntry| {
        let number = process.file_name();
        number.to_string_lossy().bytes().all(|byte| byte.is_ascii_digit())
            // One that ended meanwhile has none.
            && std::fs::read_to_string(process.path().join("comm"))
                .is_ok_and(|own| own.trim_end_matches('\n') == name)
    };
    Ok(processes.flatten().filter(runs).count())
}
