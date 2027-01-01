//! Two kernels that start at the same time, as those of two users of one service do, or two of
//! one user's: neither keeps the other from starting.
#![cfg(windows)]

use dsx_process::contain::{contained, Container};
use dsx_process::sign::Signing;
use std::io::Result;
use std::path::Path;
use std::sync::Barrier;

/// Set for the runs of the test's program that are inside the container.
const INSIDE: &str = "DSX_TEST_INSIDE_AT_ONCE";
const ENDS: &str = "fr52_a_container_opened_by_many_at_once_is_there_for_each";

/// Each that opens the container may start a program in it at once: it is there as a whole.
#[test]
fn fr52_a_container_opened_by_many_at_once_is_there_for_each() {
    if std::env::var_os(INSIDE).is_some() {
        return;
    }
    let program = std::env::current_exe().unwrap();
    let programs = program.parent().unwrap();
    // The other test of this program neither reads nor changes the environment.
    std::env::set_var(INSIDE, "1");
    for turn in 0..10 {
        let name = format!("dsx.test.once.{}.{turn}", std::process::id());
        let together = Barrier::new(8);
        let run = || -> Result<u32> {
            together.wait();
            let container = Container::open(&name)?;
            container.admit(programs)?;
            container.start(&program, &["--exact", ENDS])?.wait()
        };
        let ended: Vec<Result<u32>> = std::thread::scope(|threads| {
            let runs: Vec<_> = (0..8).map(|_| threads.spawn(run)).collect();
            runs.into_iter().map(|run| run.join().unwrap()).collect()
        });
        Container::open(&name).unwrap().dismiss(programs).unwrap();
        Container::remove(&name).unwrap();
        for run in ended {
            assert_eq!(run.unwrap(), 0);
        }
    }
}

/// Whether a program finds somebody at the pipe where the user's sign-in is asked for.
fn answered(container: &str) -> Result<()> {
    let place = format!(
        r"\\.\pipe\dsx-sign-{}",
        Container::identity(container).unwrap()
    );
    let place = Path::new(&place);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).open(place).map(|_| ())
}

/// The sign-in for proxies is offered for each kernel, also where two run in one container, and
/// goes on for one when the other ends.
#[test]
fn fr28_the_sign_in_is_offered_for_two_kernels_at_once() {
    let names = ["one", "two"].map(|which| format!("dsx.test.sign.{which}"));
    let [one, two] = names.each_ref().map(|name| Container::open(name).unwrap());
    let first = Signing::start(&one).unwrap();
    let beside = Signing::start(&one).unwrap();
    let other = Signing::start(&two).unwrap();
    drop(first);
    let left = names.each_ref().map(|name| answered(name));
    drop((beside, other));
    let gone = answered(&names[0]);
    for name in &names {
        Container::remove(name).unwrap();
    }
    for found in left {
        found.unwrap();
    }
    assert!(gone.is_err(), "the pipe stayed when nobody kept it");
}

const LEFT: &str = "x_fr39_a_kernel_that_ends_takes_nothing_from_another_in_its_container";

/// Two kernels of one user share a container and the folder of their programs. The one that goes on starts
/// a program for each new process of its guest.
#[test]
fn x_fr39_a_kernel_that_ends_takes_nothing_from_another_in_its_container() {
    if contained() {
        return;
    }
    let program = std::env::current_exe().unwrap();
    let programs = program.parent().unwrap();
    let name = format!("dsx.test.left.{}", std::process::id());
    let [ends, goes_on] = [(); 2].map(|()| {
        let container = Container::open(&name).unwrap();
        container.admit(programs).unwrap();
        container
    });
    ends.dismiss(programs).unwrap();
    ends.leave(&name).unwrap();
    drop(ends);
    let run = goes_on.start(&program, &["--exact", LEFT]);
    let ended = run.and_then(|run| run.wait());
    goes_on.dismiss(programs).unwrap();
    goes_on.leave(&name).unwrap();
    assert_eq!(ended.unwrap(), 0);
}
