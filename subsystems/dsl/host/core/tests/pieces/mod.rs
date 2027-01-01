//! A distribution whose system comes from its publisher a piece at a time.

use super::*;
use dsl_host_core::disk_use;
use dsl_host_core::distros;
use dsl_host_core::fetch;
use dsl_host_core::image::comes::{Ahead, Disk};
use dsl_host_core::kernel::SYSTEM_FILE;
use dsl_host_core::system_pieces::{self, list_name, Image, List, Use, SAYS};
use dsx_files::bytes::{Bytes, Taker};
use dsx_files::features::Features;
use dsx_files::pieces::{Here, Pieces, PIECE};
use std::io;
use std::ops::Range;
use std::sync::{Arc, Mutex};

/// A new state with the distribution from its publisher's server, installed as `how` says.
fn fetched(name: &str, how: Option<&str>) -> Shell {
    let programs = given("DSL_TEST_PROGRAMS");
    let id = std::env::var("DSL_TEST_DISTRIBUTION").expect("DSL_TEST_DISTRIBUTION is not set");
    let state = std::env::var_os("DSL_TEST_STATE")
        .map_or_else(|| env!("CARGO_TARGET_TMPDIR").into(), PathBuf::from)
        .join(name);
    let _ = std::fs::remove_dir_all(&state);
    let mut install = program(&programs, "dsl");
    if let Some(how) = how {
        install.env("DSL_SYSTEM_IN_PIECES", how);
    }
    let installed = install
        .arg("--state")
        .arg(&state)
        .args(["install", &id])
        .status()
        .unwrap();
    assert!(installed.success());
    let shell = Shell {
        programs,
        state,
        id,
        asks: super::stuck::Asks::default(),
    };
    if how.is_some() {
        // The service says in its log what each question to the server was for, and how long it took.
        std::fs::write(system(&shell).join(format!("{SYSTEM_FILE}{SAYS}")), "").unwrap();
    }
    shell
}

/// Which pieces are there now, while the distribution runs.
fn here_now(shell: &Shell, count: u64) -> Here {
    let path = system(shell).join(SYSTEM_FILE);
    Pieces::look(&path, count * PIECE).unwrap().0
}

/// Prints how the questions to the server went that the log has from `from` on.
fn print_questions(shell: &Shell, from: usize) {
    let log = shell.log();
    let lines = log.get(from..).unwrap_or_default().lines();
    for line in lines.filter(|line| line.contains("dsl: pieces: ")) {
        println!("{line}");
    }
}

/// The time from the command that installs it to the end of its first program, and that of the install
/// alone.
fn first_use(name: &str, how: Option<&str>) -> (Shell, Duration, Duration) {
    let begin = Instant::now();
    let shell = fetched(name, how);
    let installed = begin.elapsed();
    shell.must(&["true"]);
    (shell, begin.elapsed(), installed)
}

/// What a user does first: a shell looks around, and a program of a package comes that no start reads.
fn look_and_run(shell: &Shell) {
    let done = shell.feed(&["sh"], "ls -l /usr/bin | wc -l; grep -c . /etc/passwd");
    assert!(done.status.success());
    python(shell);
}

fn python(shell: &Shell) -> Duration {
    let begin = Instant::now();
    let done = shell.feed(
        &["sh"],
        "python3 -c 'import json; print(json.dumps([6, 7]))'",
    );
    assert_eq!(String::from_utf8_lossy(&done.stdout).trim(), "[6, 7]");
    begin.elapsed()
}

/// How long a program takes from its start to its end that does nothing, in microseconds: of a thousand, one
/// after the other. The kernel looks at what each had in its memory as it ends.
fn start_and_end(shell: &Shell) -> u64 {
    let done = shell.feed(
        &["sh"],
        "from=$(date +%s%N); i=0; while [ $i -lt 1000 ]; do /bin/true; i=$((i + 1)); done; \
         echo $((($(date +%s%N) - from) / 1000000))",
    );
    let said = String::from_utf8_lossy(&done.stdout);
    said.trim().parse().unwrap()
}

/// Notes which parts of an image somebody wants of it, and has none for them.
struct Noted {
    image: Arc<dyn Bytes>,
    wanted: Mutex<Vec<Range<u64>>>,
}

impl Bytes for Noted {
    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        self.image.read(at, into)
    }

    fn read_each(&self, wanted: &[Range<u64>], _: Taker<'_>) -> io::Result<()> {
        self.wanted.lock().unwrap().extend_from_slice(wanted);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// What of the publisher's image has the pieces `these`, each part once and in the image's order.
fn parts_of(image: &Image, list: &List, these: &[u64]) -> Vec<Range<u64>> {
    let noted = Arc::new(Noted {
        image: fetch::remote(&image.url, image.size),
        wanted: Mutex::default(),
    });
    let places = Features::open(list.features.clone()).unwrap().places();
    let ahead = Ahead::of(Arc::clone(&noted) as _).unwrap();
    let disk = Disk::of(ahead, Some(&places.unwrap())).unwrap();
    noted.wanted.lock().unwrap().clear();
    for piece in these {
        // It ends without the piece, as nothing gives any of it.
        let _ = disk.take(piece * PIECE, PIECE as usize);
    }
    let mut wanted = std::mem::take(&mut *noted.wanted.lock().unwrap());
    wanted.sort_unstable_by_key(|part| part.start);
    let mut parts: Vec<Range<u64>> = Vec::new();
    for part in wanted {
        match parts.last_mut() {
            Some(last) if part.start <= last.end => last.end = last.end.max(part.end),
            _ => parts.push(part),
        }
    }
    parts
}

/// How long another program takes to get `parts` of `url` in one question: what the server and the way to it take
/// now, with nothing of DSL's in it.
fn plainly(url: &str, parts: &[Range<u64>]) -> Duration {
    let ranges: Vec<String> = parts
        .iter()
        .map(|part| format!("{}-{}", part.start, part.end - 1))
        .collect();
    let begin = Instant::now();
    let got = Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--max-time", "60"])
        .args(["--range", &ranges.join(",")])
        .arg(url)
        .output()
        .unwrap();
    let took = begin.elapsed();
    let bytes = parts.iter().map(|part| part.end - part.start).sum::<u64>();
    let came = got.stdout.len() as u64;
    // Between the parts are a few lines of each.
    let most = bytes + 1024 * (parts.len() as u64 + 1);
    assert!(
        got.status.success() && (bytes..=most).contains(&came),
        "{came} bytes came where {bytes} were asked for: {}",
        String::from_utf8_lossy(&got.stderr)
    );
    took
}

fn system(shell: &Shell) -> PathBuf {
    layout::system(&shell.state, &shell.id)
}

/// The list, and the pieces that are there. Nothing brings any meanwhile: the distribution is off.
fn pieces_of(shell: &Shell) -> (List, Pieces) {
    let path = shell.programs.join(list_name(&shell.id));
    let list = List::read(&std::fs::read(path).unwrap()).unwrap();
    let pieces = Pieces::open(&system(shell).join(SYSTEM_FILE), &list.sums.sum()).unwrap();
    (list, pieces)
}

fn mib(pieces: u64) -> u64 {
    (pieces * PIECE) >> 20
}

fn taken(shell: &Shell) -> u64 {
    disk_use::taken(&layout::distribution(&shell.state, &shell.id)).unwrap() >> 20
}

/// The list is given without what a first start reads. This finds that out, and leaves it in the list, as
/// a release has it. Then a first use of it is compared with one of the whole image, both from the
/// publisher's server.
#[test]
#[ignore = "needs DSL's kernel and the list of a distribution's pieces"]
fn x_fr36_a_distribution_in_pieces_is_first_used_no_later_than_a_whole_one() {
    let shell = fetched("pieces-0", Some("record"));
    // The first start makes some files that the others read. Both are over once nothing is left that waits to begin,
    // and all has come that a start may run: systemd begins to get that only once the distribution is up.
    let start = |shell: &Shell| {
        shell.must(&["true"]);
        shell.run(&["systemctl", "is-system-running", "--wait"]);
        has_all_to_start(shell);
    };
    for _ in 0..2 {
        start(&shell);
        shell.power_off();
    }
    let (mut list, pieces) = pieces_of(&shell);
    let here = pieces.here();
    list.first = (0..list.sums.count())
        .filter(|&piece| here.has(piece))
        .collect();
    drop(pieces);
    std::fs::write(shell.programs.join(list_name(&shell.id)), list.bytes()).unwrap();
    println!(
        "a first start reads {} MiB of {} MiB",
        mib(list.first.len() as u64),
        mib(list.sums.count())
    );
    // Each piece came by itself here, so what is there now is what was read. What came for starts meanwhile would pass
    // for the program's, and the next start would then bring all that the program reads.
    start(&shell);
    let all = list.sums.count();
    let features = Features::open(list.features.clone()).unwrap();
    // What a program reads that needs much of the image as it begins, in whichever distribution it runs first.
    let mut learn = |program: &[&str]| {
        let before = here_now(&shell, all);
        shell.must(program);
        let after = here_now(&shell, all);
        let read = (0..all).filter(|&piece| after.has(piece) && !before.has(piece));
        let one = Use::of(read.collect(), &features).unwrap();
        println!(
            "{program:?} reads {} pieces more",
            one.as_ref().map_or(0, |one| one.pieces.len())
        );
        let pieces = one.as_ref().map(|one| one.pieces.clone());
        list.uses.extend(one);
        pieces.unwrap_or_default()
    };
    // With what most programs in it have come first.
    let by_python = learn(&["python3", "-c", "import argparse, json, re, subprocess"]);
    look_and_run(&shell);
    let read = here_now(&shell, all);
    // These two are not run below, so what they read is not counted there.
    learn(&["perl", "-e", ""]);
    learn(&["apt-get", "--version"]);
    std::fs::write(shell.programs.join(list_name(&shell.id)), list.bytes()).unwrap();
    shell.power_off();
    let state = shell.state.clone();
    drop(shell);
    std::fs::remove_dir_all(state).unwrap();

    let (whole, whole_took, whole_installed) = first_use("pieces-whole", None);
    println!(
        "whole: {whole_took:?}, of it the install {whole_installed:?}; {} MiB",
        taken(&whole)
    );
    let python_whole = python(&whole);
    start_and_end(&whole);
    let ends_whole = start_and_end(&whole);
    let release = whole.must(&["cat", "/etc/os-release"]);
    let packages = whole.must(&["dpkg-query", "--show"]);
    let state = whole.state.clone();
    drop(whole);
    std::fs::remove_dir_all(state).unwrap();

    let (shell, took, installed) = first_use("pieces-1", Some("1"));
    println!(
        "in pieces: {took:?}, of it the install {installed:?}; {} MiB",
        taken(&shell)
    );
    print_questions(&shell, 0);
    assert_eq!(shell.must(&["cat", "/etc/os-release"]), release);
    assert_eq!(shell.must(&["dpkg-query", "--show"]), packages);
    // A program that no start reads comes now, and is there the next time, also after a new start.
    start_and_end(&shell);
    println!(
        "a program that does nothing takes {} us from its start to its end, and {ends_whole} us where all is there",
        start_and_end(&shell)
    );
    let said = shell.log().len();
    let first = python(&shell);
    print_questions(&shell, said);
    // The server is slower at some times than at others, so what it takes now for the same bytes is measured and not
    // assumed. It is asked twice, and the slower answer counts.
    let of_list = |pin| system_pieces::image(&pin).filter(|image| image.sha256 == list.image);
    let image = distros::pins().into_iter().find_map(of_list).unwrap();
    let parts = parts_of(&image, &list, &by_python);
    let plain = plainly(&image.url, &parts).max(plainly(&image.url, &parts));
    println!(
        "another program gets the {} KiB of python3's {} pieces in {plain:?}, in one question for {} parts",
        parts.iter().map(|part| part.end - part.start).sum::<u64>() >> 10,
        by_python.len(),
        parts.len()
    );
    // A quarter more for how much two answers of the same server differ.
    let most = python_whole + plain + plain / 4 + Duration::from_millis(200);
    assert!(
        first < most,
        "python3 took {first:?} the first time, and {python_whole:?} where all is there; its bytes alone take {plain:?}"
    );
    println!(
        "python3 took {first:?} the first time, and {python_whole:?} where all is there: {:?} longer",
        first.saturating_sub(python_whole)
    );
    for line in shell.log().lines() {
        if line.contains("dsl: a start may run ") {
            println!("{line}");
        }
    }
    look_and_run(&shell);
    let again = python(&shell);
    shell.power_off();
    let (list, pieces) = pieces_of(&shell);
    let came = pieces.here();
    let kept = pieces.kept();
    // What the next start may run is kept for use without a connection, whether it is read now or not.
    let to_start = |piece: u64| kept.has(piece) && !read.has(piece);
    let for_use = (0..list.sums.count()).filter(|&piece| came.has(piece) && !to_start(piece));
    let for_use = for_use.count() as u64;
    println!(
        "a shell and python3 read {} MiB, and {} MiB came for that; {} MiB more came for starts without a connection; \
         the distribution takes {} MiB",
        mib(read.count()),
        mib(for_use),
        mib(came.count() - for_use),
        taken(&shell)
    );
    let all = Features::open(list.features.clone()).unwrap();
    let all = (0..all.count()).map(|number| all.get(number).unwrap());
    let mut came_by_feature: Vec<_> = all
        .map(|one| {
            let count = |here: &Here| one.pieces.clone().filter(|&it| here.has(it)).count();
            (count(&came), count(&read), one.name)
        })
        .collect();
    came_by_feature.sort();
    for (came, read, name) in came_by_feature.iter().rev().take(20) {
        println!("  {name}: {came} pieces came, {read} were read");
    }
    assert!(
        for_use * 5 <= read.count() * 6,
        "{for_use} pieces came and {} were read",
        read.count()
    );
    assert!(list.first.iter().all(|&piece| kept.has(piece)));
    drop(pieces);
    println!(
        "python3 took {again:?} the second time, {:?} after a start",
        python(&shell)
    );
    let state = shell.state.clone();
    drop(shell);
    std::fs::remove_dir_all(state).unwrap();
    assert!(took <= whole_took, "{took:?} after {whole_took:?}");
}

/// Which pieces of a package are kept, of how many.
fn kept(shell: &Shell, package: &str) -> (u64, u64) {
    let (list, pieces) = pieces_of(shell);
    let all = Features::open(list.features.clone()).unwrap();
    let mut all = (0..all.count()).map(|number| all.get(number).unwrap());
    let own = all.find(|one| one.name == package).unwrap().pieces;
    let kept = pieces.kept();
    let count = own.clone().filter(|&piece| kept.has(piece)).count();
    (count as u64, own.end - own.start)
}

/// After the test above, whose list this one needs.
#[test]
#[ignore = "needs DSL's kernel and the recorded list of a distribution's pieces"]
fn x_fr38_what_the_user_installs_is_kept_with_what_it_needs() {
    let shell = fetched("pieces-kept", Some("1"));
    shell.is_default("root");
    shell.update();
    let quiet = ["-y", "-o", "Acquire::Retries=3"];
    let install = |package| {
        let command = [&["apt-get", "install"][..], &quiet, &[package]].concat();
        shell.must(&command)
    };
    // Each is there already, and is of no start: the user names one of them.
    let named = "bc";
    let nobodys = "ed";
    install(named);
    shell.power_off();
    let (is_kept, all) = kept(&shell, named);
    assert!(all > 0 && is_kept == all, "{is_kept} of {all}");
    assert_eq!(kept(&shell, nobodys).0, 0);
    let state = shell.state.clone();
    drop(shell);
    std::fs::remove_dir_all(state).unwrap();
}

/// `dsl features <words>` for the distribution, which must succeed.
fn features(shell: &Shell, words: &[&str]) -> String {
    let done = program(&shell.programs, "dsl")
        .arg("--state")
        .arg(&shell.state)
        .args(["features", &shell.id])
        .args(words)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&done.stdout).into_owned();
    println!(
        "dsl features {words:?}: {said}{}",
        String::from_utf8_lossy(&done.stderr)
    );
    assert!(done.status.success());
    said
}

/// What the list says: the size of everything together, and of one feature.
fn sizes(shell: &Shell, name: &str) -> (u64, u64) {
    let said: serde_json::Value = serde_json::from_str(&features(shell, &["--json"])).unwrap();
    let all = said["features"].as_array().unwrap();
    let size = |one: &serde_json::Value| one["size"].as_u64().unwrap();
    let sum: u64 = all.iter().map(size).sum();
    let one = all.iter().find(|one| one["name"] == name);
    let rest = said["always"].as_u64().unwrap() + said["shared"].as_u64().unwrap();
    (sum + rest, one.map_or(0, size))
}

/// What the file of the system takes on the host's disk: the lists beside it are no part of it.
fn on_disk(shell: &Shell) -> u64 {
    let system = system(shell);
    // NTFS gives a file with holes its room only as what was written goes to the disk.
    let file = std::fs::File::options()
        .write(true)
        .open(system.join(SYSTEM_FILE));
    file.unwrap().sync_all().unwrap();
    let beside = std::fs::read_dir(&system).unwrap().map(Result::unwrap);
    let beside = beside.filter(|file| file.file_name() != SYSTEM_FILE);
    let beside: u64 = beside.map(|file| file.metadata().unwrap().len()).sum();
    disk_use::taken(&system).unwrap() - beside
}

/// Every use was `days` earlier than it is.
fn move_back(shell: &Shell, days: u32) {
    let path = system(shell).join(format!("{SYSTEM_FILE}.uses"));
    let mut uses = std::fs::read(&path).unwrap();
    for one in uses.chunks_exact_mut(8) {
        let day = u32::from_le_bytes(one[..4].try_into().unwrap());
        one[..4].copy_from_slice(&day.saturating_sub(days).to_le_bytes());
    }
    std::fs::write(path, uses).unwrap();
}

/// Has the publisher's server be out of reach from the next start on, until what this gives is called.
fn away(shell: &Shell) -> impl Fn() {
    let from = system(shell).join(format!("{SYSTEM_FILE}.from"));
    let text = std::fs::read_to_string(&from).unwrap();
    let url = text.lines().next().unwrap().to_owned();
    // The rest of it may change meanwhile.
    let write = move |url: &str| {
        let text = std::fs::read_to_string(&from).unwrap();
        let (_, rest) = text.split_once('\n').unwrap();
        std::fs::write(&from, format!("{url}\n{rest}")).unwrap();
    };
    write("url https://dsl.invalid/image");
    move || write(&url)
}

/// After the first test of this file, whose list this one needs.
#[test]
#[ignore = "needs DSL's kernel and the recorded list of a distribution's pieces"]
fn x_fr38_features_go_and_come_while_the_distribution_runs() {
    const MIB: u64 = 1 << 20;
    let shell = fetched("pieces-go", Some("1"));
    shell.must(&["true"]);
    has_all_to_start(&shell);
    let is_all = |shell: &Shell| {
        // More may come meanwhile, though nobody waits for it.
        let (said, disk) = (sizes(shell, "").0, on_disk(shell));
        let after = sizes(shell, "").0;
        assert!(
            disk + disk / 100 >= said && disk <= after + disk / 100,
            "{said} to {after} of {disk}"
        );
        said
    };
    let before = is_all(&shell);

    // Python is opened and closed, and a program that has it in its memory goes on.
    python(&shell);
    let used = is_all(&shell);
    let (_, python3) = sizes(&shell, "python3.12-minimal");
    assert!(
        python3 > MIB && used >= before + python3,
        "{before} {used} {python3}"
    );
    shell.is_default("root");
    shell.script(
        "systemd-run --quiet --unit=long python3 -c 'import time; time.sleep(600)'; \
         until pgrep -f time.sleep > /dev/null; do sleep 0.1; done",
    );

    // What the user removes goes also from a program that has it, which has it again as it goes on.
    features(&shell, &["remove", "python3.12-minimal"]);
    let (_, left) = sizes(&shell, "python3.12-minimal");
    assert!(left < python3 / 2, "{left} of {python3} is left");
    python(&shell);
    shell.must(&["systemctl", "is-active", "long"]);
    shell.must(&["systemctl", "stop", "long"]);

    // One that the user added stays however long nobody uses it, and one that came by itself goes.
    features(&shell, &["add", "bc"]);
    let (_, bc) = sizes(&shell, "bc");
    assert!(bc > 0);
    shell.power_off();
    move_back(&shell, 400);
    features(&shell, &["after", "7", "30"]);
    assert_eq!(sizes(&shell, "bc").1, bc);
    assert_eq!(sizes(&shell, "python3.12-minimal").1, 0);
    let task = layout::maintenance(&shell.state);
    features(&shell, &["remove", "bc"]);
    features(&shell, &["remove", "--unchosen"]);
    let after = is_all(&shell);
    assert!(
        after <= before + MIB,
        "{after} after {before}; there are {}",
        features(&shell, &["list"])
    );
    assert!(
        !task.exists(),
        "nothing could go, and the host is to do something"
    );

    // Without a connection it still starts.
    let back = away(&shell);
    shell.must(&["true"]);
    shell.power_off();
    back();
    // And what went comes as it was.
    python(&shell);
    is_all(&shell);
    let state = shell.state.clone();
    drop(shell);
    std::fs::remove_dir_all(state).unwrap();
}

/// What `dsl status` says is wrong with the distribution.
fn problem(shell: &Shell) -> String {
    let done = program(&shell.programs, "dsl")
        .arg("--state")
        .arg(&shell.state)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let said: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    let all = said["distributions"].as_array().unwrap();
    let one = all.iter().find(|one| one["id"] == *shell.id).unwrap();
    one["problem"].as_str().unwrap().to_owned()
}

/// Returns once all that a start may run is there.
fn has_all_to_start(shell: &Shell) {
    let root = ["-u", "root", "--cd", "~"];
    let done = shell.run_as(None, &root, &["systemctl", "start", "dsl-starts.service"]);
    assert!(done.status.success());
}

/// After the first test of this file, whose list this one needs.
#[test]
#[ignore = "needs DSL's kernel and the recorded list of a distribution's pieces"]
fn x_fr37_without_a_connection_runs_what_ran_before_and_what_the_user_added() {
    let shell = fetched("pieces-away", Some("1"));
    shell.must(&["true"]);
    shell.power_off();
    // It was on once, for so short a time that not all came that a start may run. It starts all the same.
    let back = away(&shell);
    shell.must(&["true"]);
    shell.power_off();
    back();
    python(&shell);
    let before = sizes(&shell, "").0;
    has_all_to_start(&shell);
    println!(
        "all that a start may run is {} MiB more",
        (sizes(&shell, "").0 - before) >> 20
    );
    // Added, and never opened.
    features(&shell, &["add", "bc"]);
    // Turned on, and never started: its program was not used yet.
    let root = |command: &[&str]| {
        let done = shell.run_as(None, &["-u", "root", "--cd", "~"], command);
        let why = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{command:?}: {why}");
    };
    let unit = "[Service]\\nType=oneshot\\nExecStart=/usr/bin/strace -V\\nRemainAfterExit=yes\\n\
                [Install]\\nWantedBy=multi-user.target\\n";
    let write = format!("printf '{unit}' > /etc/systemd/system/traces.service");
    root(&["sh", "-c", &write]);
    root(&["systemctl", "enable", "traces.service"]);
    root(&["systemctl", "start", "dsl-starts-again.service"]);
    // It ends another program below, and is no such itself.
    shell.must(&["timeout", "5", "true"]);
    shell.power_off();
    let back = away(&shell);
    python(&shell);
    root(&["systemctl", "start", "traces.service"]);
    assert_eq!(problem(&shell), "", "nothing was missing as it started");
    let done = shell.feed(&["sh"], "echo '6 * 7' | bc");
    assert_eq!(String::from_utf8_lossy(&done.stdout).trim(), "42");
    // One that is not here waits. It can be ended meanwhile, and is in nobody's way.
    let ended = shell.feed(&["sh"], "timeout -s KILL 5 ed --version; echo $?");
    assert_eq!(String::from_utf8_lossy(&ended.stdout).trim(), "137");
    python(&shell);
    shell.power_off();
    back();
    let came = shell.must(&["ed", "--version"]);
    assert!(came.contains("ed"), "{came}");
    let state = shell.state.clone();
    drop(shell);
    std::fs::remove_dir_all(state).unwrap();
}
