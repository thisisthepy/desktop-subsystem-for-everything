//! What the hypervisor keeps of this Windows computer's memory for a compartment's virtual processors, when it
//! gives that back, and how many a compartment has for threads that wake each other. Run it where no other
//! program makes compartments or virtual machines meanwhile, in release mode:
//!
//!   cargo run --release -p dsx-syscall --example processors
//!
//! The pages are the hypervisor's own count of all it was given by the host
//! (`\Hyper-V Hypervisor\Total Pages`), without those there were before each part: the host counts them to no
//! process.
//!
//! The first part asks the platform itself, with a partition that has nothing but processors: after they are
//! made, after all but the first went, after they are made again, and after what else the platform has that may
//! let go of something.
//!
//! The second has as many threads as the first column says run their code at once, and the third has them wake
//! each other: some of them have a turn at a time and hand it on to the next, as the threads of a program that
//! starts do. Beside the pages it says how many processors the compartment made and what a turn took. A program
//! with fewer has less memory, and one with too few takes longer.

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("this measures a compartment of an x86-64 computer with Windows");
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() {
    windows::main()
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows {
    use dsx_syscall::x86_64::{Reg, Value};
    use dsx_syscall::{Access, Compartment, Exit, Pages, SyscallTrap, Thread};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use std::sync::Barrier;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Hypervisor::{
        WHvCreatePartition, WHvCreateVirtualProcessor, WHvDeletePartition,
        WHvDeleteVirtualProcessor, WHvPartitionPropertyCodeProcessorCount, WHvResetPartition,
        WHvResumePartitionTime, WHvSetPartitionProperty, WHvSetupPartition,
        WHvSuspendPartitionTime, WHV_PARTITION_HANDLE,
    };

    const CODE_AT: u64 = 0x40_0000;
    /// dec rcx; jnz back to it; syscall
    const CODE: &[u8] = &[0x48, 0xFF, 0xC9, 0x75, 0xFB, 0x0F, 0x05];
    /// Long enough that all threads are in their code at once, some hundredths of a second.
    const TURNS: u64 = 100_000_000;

    pub fn main() {
        if !Compartment::available() {
            return eprintln!("this computer's hypervisor is off");
        }
        println!("the platform's own calls, pages after each:");
        for count in [2, 8, 24] {
            platform(count);
        }
        println!("\nthreads that run at once:");
        println!("threads  processors  pages  rested");
        for threads in [1, 8, 32, 64] {
            at_once(threads);
        }
        println!("\nthreads that wake each other, each with some work between:");
        println!("threads  turns at once  work, us  processors  pages  rested  a turn, us");
        for (threads, turns) in [(2, 1), (8, 1), (8, 4), (64, 1), (64, 4), (64, 16)] {
            for work in [5, 50, 500] {
                in_turns(threads, turns, work);
            }
        }
    }

    /// A partition that is let go of whatever comes.
    struct Partition(WHV_PARTITION_HANDLE);

    impl Drop for Partition {
        fn drop(&mut self) {
            // SAFETY: it is this one's own and not used again.
            unsafe { WHvDeletePartition(self.0) };
        }
    }

    fn platform(count: u32) {
        let before = pages();
        let say = |what: &str, code: i32| {
            let refused = match code {
                0 => String::new(),
                code => format!(" ({:#010x})", code as u32),
            };
            print!("  {what} {}{refused}", pages() - before);
        };
        print!("{count:4} processors:");
        let mut partition = Partition(0);
        let most = 240u32;
        // SAFETY: the calls take the handle, plain values and a value that lives across the call.
        unsafe {
            assert_eq!(WHvCreatePartition(&mut partition.0), 0);
            let asked = WHvSetPartitionProperty(
                partition.0,
                WHvPartitionPropertyCodeProcessorCount,
                (&raw const most).cast(),
                size_of::<u32>() as u32,
            );
            assert_eq!(asked, 0);
            assert_eq!(WHvSetupPartition(partition.0), 0);
        }
        say("none", 0);
        let handle = partition.0;
        // SAFETY: as above, here and below. No code runs in the partition.
        let make = |from| {
            (from..count)
                .map(|index| unsafe { WHvCreateVirtualProcessor(handle, index, 0) })
                .find(|&code| code < 0)
                .unwrap_or(0)
        };
        let goes = || {
            (1..count)
                .map(|index| unsafe { WHvDeleteVirtualProcessor(handle, index) })
                .find(|&code| code < 0)
                .unwrap_or(0)
        };
        say("made", make(0));
        say("all but one went", goes());
        say("made again", make(1));
        say("went", goes());
        say("time stopped", unsafe { WHvSuspendPartitionTime(handle) });
        say("time goes on", unsafe { WHvResumePartitionTime(handle) });
        say("reset", unsafe { WHvResetPartition(handle) });
        drop(partition);
        say("partition went", 0);
        println!();
    }

    /// A compartment with the code, which the pages have to outlive.
    fn with_code() -> (Compartment, Pages) {
        let mut text = Pages::new(CODE.len());
        text.bytes_mut()[..CODE.len()].copy_from_slice(CODE);
        let compartment = Compartment::new(SyscallTrap::Target).expect("a compartment");
        let (at, len) = (text.bytes_mut().as_mut_ptr(), text.len());
        // SAFETY: the pages are returned with the compartment and outlive its use of them.
        unsafe { compartment.attach(CODE_AT, at, len, Access::READ_EXECUTE) }.expect("its code");
        (compartment, text)
    }

    fn at_once(count: usize) {
        let before = pages();
        let (compartment, _text) = with_code();
        let go = Barrier::new(count);
        std::thread::scope(|scope| {
            for _ in 0..count {
                scope.spawn(|| {
                    let mut thread = compartment.thread(CODE_AT, 0).expect("a thread");
                    go.wait();
                    runs(&mut thread, TURNS);
                });
            }
        });
        let (made, all) = (compartment.processors(), pages() - before);
        compartment.rest(Duration::ZERO).expect("it rests");
        println!("{count:7} {made:11} {all:6} {:7}", pages() - before);
    }

    /// `count` threads, of which `turns` have a turn at a time: each runs its code and hands the turn on.
    fn in_turns(count: usize, turns: usize, work: u64) {
        const HANDED_ON: usize = 4000;
        // About three billion rounds of the code a second.
        let rounds = work * 3000;
        let before = pages();
        let (compartment, _text) = with_code();
        let compartment = &compartment;
        let (hands, takes): (Vec<_>, Vec<_>) = (0..count).map(|_| channel::<usize>()).unzip();
        let (hands, over) = (&hands, &AtomicUsize::new(0));
        let began = Instant::now();
        std::thread::scope(|scope| {
            for (number, turn) in takes.into_iter().enumerate() {
                scope.spawn(move || {
                    let mut thread = compartment.thread(CODE_AT, 0).expect("a thread");
                    loop {
                        match turn.recv().expect("a turn") {
                            // Every turn is over.
                            0 => break,
                            1 if over.fetch_add(1, Ordering::SeqCst) + 1 < turns => {}
                            1 => hands
                                .iter()
                                .for_each(|hand| hand.send(0).expect("a thread")),
                            left => {
                                runs(&mut thread, rounds);
                                let next = &hands[(number + 1) % count];
                                next.send(left - 1).expect("the next thread");
                            }
                        }
                    }
                });
            }
            for turn in 0..turns {
                hands[turn * count / turns]
                    .send(HANDED_ON / turns)
                    .expect("a thread");
            }
        });
        let took = began.elapsed();
        let (made, all) = (compartment.processors(), pages() - before);
        compartment.rest(Duration::ZERO).expect("it rests");
        println!(
            "{count:7} {turns:14} {work:9} {made:11} {all:6} {:7} {:11.1}",
            pages() - before,
            took.as_secs_f64() * 1e6 * turns as f64 / HANDED_ON as f64,
        );
    }

    /// Has the thread run its code until its call.
    fn runs(thread: &mut Thread<'_>, rounds: u64) {
        let registers = [
            (Reg::Rip, Value::Word(CODE_AT)),
            (Reg::Rcx, Value::Word(rounds)),
        ];
        thread.set(&registers).expect("its registers");
        assert_eq!(thread.run().expect("it runs"), Exit::Syscall);
    }

    /// How many pages the hypervisor has of the host, for everything it runs.
    fn pages() -> i64 {
        let told = Command::new("typeperf")
            .args(["-sc", "1", r"\Hyper-V Hypervisor\Total Pages"])
            .output()
            .expect("typeperf runs");
        // The line with the value is the time and the number, each between quotes.
        let told = String::from_utf8_lossy(&told.stdout).into_owned();
        let value = told.lines().filter(|line| line.starts_with('"')).nth(1);
        let value = value.and_then(|line| line.split('"').nth(3));
        value
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("typeperf said: {told}")) as i64
    }
}
