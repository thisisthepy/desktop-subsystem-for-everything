//! What a container is told of the GPU by `nvidia-smi`, the program that comes with the host's driver.
//!
//! A distribution starts the host's program itself, as it does any other of Windows. A container cannot
//! start programs of the host, and must not: whoever is in it would be out of it. So this one is started
//! for it by the service, for what it says alone. The program can also write files of the host and change
//! how the GPU works, and it names the programs of the host that use the GPU. None of that is a
//! container's, so only what is known to do nothing of it is taken ([`allowed`]), and the list of programs
//! is left out ([`Lines`]). Everything else it says goes over as it is.

/// What a container is told in place of what it asked for.
const REFUSED: &str =
    "in a container this program only shows the GPU, by --query-gpu=... with --format=..., -L, \
                       -q with -d (not PIDS), -i, -l, or nothing. It does not take";

/// Options that stand alone.
const ALONE: [&str; 9] = [
    "-L",
    "--list-gpus",
    "-q",
    "--query",
    "-h",
    "--help",
    "--version",
    "--help-query-gpu",
    "--help-query-supported-clocks",
];
/// Options with a value, in the next argument or after a `=`.
const VALUED: [&str; 11] = [
    "-i",
    "--id",
    "-l",
    "--loop",
    "-lms",
    "--loop-ms",
    "-d",
    "--display",
    "--query-gpu",
    "--query-supported-clocks",
    "--format",
];

/// Whether a container may have the program started with `arguments`, and else what it is told.
pub fn allowed(arguments: &[String]) -> Result<(), String> {
    let refused = |one: &str| Err(format!("{REFUSED} {one}"));
    let mut all = arguments.iter();
    let (mut query, mut display) = (false, false);
    while let Some(one) = all.next() {
        query |= one == "-q" || one == "--query";
        if ALONE.contains(&one.as_str()) {
            continue;
        }
        let (name, value) = match one.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (one.as_str(), None),
        };
        if !VALUED.contains(&name) {
            return refused(one);
        }
        let value = match value {
            Some(value) => value,
            None => all.next().map_or("", String::as_str),
        };
        // No name of a file, and nothing the program could take for an option.
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_.,:- ".contains(&byte);
        if value.is_empty() || value.starts_with('-') || !value.bytes().all(plain) {
            return refused(&format!("{one} {value}"));
        }
        if name == "-d" || name == "--display" {
            display = true;
            let wanted = value.to_ascii_uppercase();
            if ["PID", "ACCOUNTING"].iter().any(|not| wanted.contains(not)) {
                return refused(&format!("{one} {value}"));
            }
        }
    }
    // By itself it has everything, the programs too.
    if query && !display {
        return refused("-q alone");
    }
    Ok(())
}

/// The lines the program writes, as they go over.
///
/// Its summary is a table of the GPUs and then one of the programs that use them. The second is left out,
/// from the word on that it begins with, and so it is in every further summary of a loop.
#[derive(Default)]
pub struct Lines {
    /// What came of a line that has no end yet.
    begun: Vec<u8>,
    /// An edge of a table, which goes with the line after it.
    edge: Vec<u8>,
    /// In the table that is left out.
    out: bool,
}

impl Lines {
    /// What of `bytes`, which the program wrote, goes over now. The ends of lines are the guest's.
    pub fn take(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut over = Vec::new();
        for &byte in bytes.iter().filter(|&&byte| byte != b'\r') {
            self.begun.push(byte);
            if byte == b'\n' {
                let line = std::mem::take(&mut self.begun);
                self.line(line, &mut over);
            }
        }
        over
    }

    /// The rest, when the program has ended.
    pub fn end(mut self) -> Vec<u8> {
        let mut over = Vec::new();
        let line = std::mem::take(&mut self.begun);
        self.line(line, &mut over);
        over.append(&mut self.edge);
        over
    }

    fn line(&mut self, line: Vec<u8>, over: &mut Vec<u8>) {
        let of_table = matches!(line.first(), Some(b'+' | b'|'));
        if self.out && of_table {
            return;
        }
        self.out = false;
        if line.starts_with(b"| Processes") {
            self.out = true;
            self.edge.clear();
            return;
        }
        over.append(&mut self.edge);
        if line.starts_with(b"+") {
            self.edge = line;
        } else {
            over.extend_from_slice(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn may(line: &str) -> bool {
        let arguments: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        allowed(&arguments).is_ok()
    }

    #[test]
    fn lfr8_a_container_may_ask_what_the_gpu_is_and_does() {
        for line in [
            "",
            "-L",
            "-i 0",
            "-l 5",
            "--query-gpu=name,memory.total --format=csv,noheader,nounits",
            "--query-gpu name --format csv -i 0,1 -lms 500",
            "-q -d MEMORY,UTILIZATION",
            "--version",
            "--help",
        ] {
            assert!(may(line), "{line}");
        }
        assert!(allowed(&["--query-gpu=name, memory.used".into()]).is_ok());
    }

    #[test]
    fn lfr8_a_container_writes_no_file_of_the_host_changes_nothing_and_sees_no_program_of_it() {
        for line in [
            "-f C:\\x",
            "--filename=x",
            "-L -f x",
            "-i -f x",
            "-i=-f",
            "--query-gpu=name -f",
            "-r",
            "-pl 30",
            "-e 0",
            "-dm 1",
            "dmon -f x",
            "drain",
            "-q",
            "-q -x",
            "-q -d PIDS",
            "-q -d MEMORY,pids",
            "-q -d ACCOUNTING",
            "--query-compute-apps=name --format=csv",
            "--show-all-processes",
            "--query-gpu=a/b",
            "--query-gpu",
        ] {
            assert!(!may(line), "{line}");
        }
    }

    #[test]
    fn lfr8_the_summary_ends_before_the_programs_of_the_host() {
        let one = "Wed Dec 30\r\n+--+\r\n| NVIDIA-SMI |\r\n+--+\r\n| 0 GPU |\r\n+--+\r\n   \r\n\
                   +--+\r\n| Processes: |\r\n|==|\r\n| 1 C:\\secret.exe |\r\n+--+\r\n";
        let said = one.repeat(2);
        // However the bytes come.
        for size in [1, 7, said.len()] {
            let mut lines = Lines::default();
            let mut over: Vec<u8> = Vec::new();
            for part in said.as_bytes().chunks(size) {
                over.extend(lines.take(part));
            }
            over.extend(lines.end());
            let expected = "Wed Dec 30\n+--+\n| NVIDIA-SMI |\n+--+\n| 0 GPU |\n+--+\n   \n";
            assert_eq!(String::from_utf8(over).unwrap(), expected.repeat(2));
        }
    }

    #[test]
    fn lfr8_every_other_line_goes_over_as_it_is() {
        let mut lines = Lines::default();
        let mut over = lines.take(b"name, memory\r\nA GPU, 1\r\n+--+\r\nno end");
        assert_eq!(over, b"name, memory\nA GPU, 1\n");
        over = lines.end();
        assert_eq!(over, b"+--+\nno end");
    }
}
