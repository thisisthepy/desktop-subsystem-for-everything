//! What a distribution waits for when a command in it does not end. The test itself is stopped from
//! outside after its own time, and by then nobody can look into the guest any more.

use std::process::{Child, Output, Stdio};
use std::sync::mpsc::channel;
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

impl Shell {
    /// What `running`, which is `command` in the distribution, wrote until it ended. When it takes too
    /// long this says once what the distribution waits for, and waits on.
    pub fn output(&self, command: &str, running: Child) -> Output {
        let (says, ended) = channel();
        std::thread::spawn(move || says.send(running.wait_with_output()));
        let done = ended.recv_timeout(LONG).unwrap_or_else(|_| {
            println!("== not over after {LONG:?}: {command}");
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
            Err(_) => println!(
                "== no answer after {LOOK:?}: another shell of the distribution, process {number}, waits too"
            ),
        }
    }
}
