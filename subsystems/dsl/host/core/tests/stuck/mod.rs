//! What a distribution waits for when a command in it does not end. The test itself is stopped from
//! outside after its own time, and by then nobody can look into the guest any more.

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, ChildStdin, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::Duration;

use super::{program, Shell};

/// Longer than any one command of these tests takes on a runner, and less than what its test has.
const LONG: Duration = Duration::from_secs(300);
/// How long the look itself may take: a kernel that stands still answers no other shell.
const LOOK: Duration = Duration::from_secs(60);

/// The kernel says of each thread what it is in before anything is asked for that a process which holds
/// a lock could keep back: the command lines of `ps` are read from the processes' own memory. The stacks
/// are addresses, which the kernel's image has the names of.
const LOOKS: &str = r#"
date; cat /proc/loadavg
for task in /proc/[0-9]*/task/[0-9]*; do
  echo "== $task: $(cat $task/comm 2>&1), state $(sed 's/.*) //; s/ .*//' $task/stat 2>&1), call $(cat $task/syscall 2>&1)"
  cat $task/stack 2>&1
done
echo '== the sockets'
ss -tuxpnao 2>&1
echo '== the processors'
cat /proc/interrupts /proc/stat 2>&1
echo '== the locks of files'
cat /proc/locks 2>&1
echo '== the jobs of systemd'
timeout 10 systemctl list-jobs --no-pager 2>&1
echo '== the kernel said last'
dmesg 2>&1 | tail -n 100
echo '== the processes'
ps -e -o pid,ppid,stat,etime,time,args 2>&1
"#;

/// Names a file that is made once the distribution stands still: whoever stops the test looks at it then,
/// and not only after the test's own time (`.github/scripts/kernel/timed.sh`). With it a shell waits for
/// questions beside the test's commands, and the kernel is one that has a magic SysRq.
const STANDS_STILL: &str = "STANDS_STILL";

/// What the kernel says once one of its processors has done nothing for 21 seconds.
const STALLS: &str = "detected stalls on CPUs";

/// How long the open shell may take for one question.
const ANSWER: Duration = Duration::from_secs(30);

/// A shell of root's in the distribution that was opened while all was well: once a processor of the kernel
/// stands still, no other may open.
#[derive(Default)]
pub struct Asks(Mutex<Option<Open>>);

struct Open {
    dsl: Child,
    input: ChildStdin,
    says: Receiver<String>,
}

impl Asks {
    /// Ends the shell, as before the distribution is shut down.
    pub fn close(&self) {
        if let Some(mut open) = self.0.lock().unwrap().take() {
            let _ = open.dsl.kill();
            let _ = open.dsl.wait();
        }
    }
}

impl Open {
    /// Has the shell run `command`, which needs no program but the shell itself: whether it is over in time.
    fn asks(&mut self, command: &str) -> bool {
        while self.says.try_recv().is_ok() {}
        writeln!(self.input, "{command}; echo done").is_ok()
            && self.says.recv_timeout(ANSWER).is_ok()
    }
}

impl Shell {
    /// Opens the shell of [`Asks`] if there is none. The distribution runs and is not about to end.
    pub fn opens_beside(&self) {
        if std::env::var_os(STANDS_STILL).is_none() {
            return;
        }
        let mut asks = self.asks.0.lock().unwrap();
        if let Some(open) = asks.as_mut() {
            if matches!(open.dsl.try_wait(), Ok(None)) {
                return;
            }
        }
        *asks = None;
        let mut dsl = program(&self.programs, "dsl")
            .arg("--state")
            .arg(&self.state)
            .args(["shell", "-u", "root", "--cd", "~", "--", "sh"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = dsl.stdin.take().unwrap();
        let output = BufReader::new(dsl.stdout.take().unwrap());
        let (said, says) = channel();
        std::thread::spawn(move || {
            let mut lines = output.lines().map_while(Result::ok);
            lines.try_for_each(|line| said.send(line))
        });
        let mut open = Open { dsl, input, says };
        // It is there once it answers.
        if open.asks("true") {
            *asks = Some(open);
        } else {
            println!("== no shell opened beside the test's commands");
            let _ = open.dsl.kill();
        }
    }

    /// Has the kernel say what each processor is at, twice, then what each task that waits is in, and then
    /// each other one. If a processor stands still, whoever stops the test is told to look at once.
    pub fn say_where_processors_are(&self) {
        let before = self.log().len();
        let mut asks = self.asks.0.lock().unwrap();
        let Some(open) = asks.as_mut() else { return };
        println!("== what each processor of the kernel is at");
        let mut answers = true;
        for key in ["l", "l", "w", "t"] {
            answers = answers && open.asks(&format!("echo {key} > /proc/sysrq-trigger"));
            if !answers {
                println!("== the shell that was open does not answer to {key}");
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        drop(asks);
        let log = self.log();
        println!("{}", log.get(before..).unwrap_or(&log));
        if !answers || log.contains(STALLS) {
            stands_still();
        }
    }

    /// What `running`, which is `command` in the distribution, wrote until it ended. When it takes too
    /// long this says once what the distribution waits for, and waits on.
    pub fn output(&self, command: &str, running: Child) -> Output {
        let (says, ended) = channel();
        std::thread::spawn(move || says.send(running.wait_with_output()));
        let done = ended.recv_timeout(LONG).unwrap_or_else(|_| {
            println!("== not over after {LONG:?}: {command}");
            self.say_where_processors_are();
            self.say_what_waits();
            ended.recv().unwrap()
        });
        done.unwrap()
    }

    fn say_what_waits(&self) {
        println!("== dsl.log until now\n{}", self.log());
        println!("== what each thread of the distribution is in");
        let mut dsl = program(&self.programs, "dsl")
            .arg("--state")
            .arg(&self.state)
            .args(["shell", "-u", "root", "--cd", "~", "--", "sh"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = dsl.stdin.take().unwrap();
        let (says, taken) = channel();
        std::thread::spawn(move || {
            let script = format!("{{\n{LOOKS}\n}} < /dev/null\n");
            let _ = std::io::Write::write_all(&mut input, script.as_bytes());
        });
        let number = dsl.id();
        std::thread::spawn(move || says.send(dsl.wait()));
        match taken.recv_timeout(LOOK) {
            Ok(ended) => println!("== the look ended with {ended:?}"),
            // It is left as it is: whoever stops the test looks at it too.
            Err(_) => {
                println!(
                    "== no answer after {LOOK:?}: another shell of the distribution, process {number}, waits too"
                );
                stands_still();
            }
        }
    }
}

/// Tells whoever stops the test, if they said how.
fn stands_still() {
    if let Some(file) = std::env::var_os(STANDS_STILL) {
        println!("== the distribution stands still");
        std::fs::write(file, "").unwrap();
    }
}
