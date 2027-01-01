//! `dsw-kernel`: DSW's kernel process. It holds the guest's memory, puts the kernel of an installed system
//! into it, and runs that kernel's own threads in a compartment of its own.
//!
//! ```text
//! dsw-kernel [--symbols <file>] [--memory <MiB>] [--options <words>] [--for <seconds>]
//!            [--show <place>[:<structure>]]... [--trace <depth>] [--mark <place>:<structure>[-<field>,...]]...
//!            [--reads <place>:<structure>]... [--no-disk] [--threads]
//!                          starts the guest's system. Without `--symbols` the kernel's file of symbols is got
//!                          from its maker the first time, and kept. A line on its input, such as an empty one, has it
//!                          say how it stands and go on. With `--for` it says ten times where it stands
//!                          in that time, then how, and ends. `--show` has it say what is
//!                          in a structure then, such as `KiInitialThread:_KTHREAD`,
//!                          `*KeLoaderBlock:_LOADER_PARAMETER_BLOCK` or
//!                          `processor+0x180:_KPRCB`, in several, such as
//!                          `CmpMachineHiveList:_HIVE_LIST_ENTRY[7]`, or in a word, such as `KeNumberNodes`. `--trace` has it say which
//!                          functions the kernel goes into, as many inside each other as `depth`, and
//!                          what each returns, which takes many times as long; with
//!                          `--from` it begins when the kernel first goes into that function, or to the instruction
//!                          at `Function+0x10`, or with `#2`
//!                          behind it the second time. `--mark` puts a
//!                          number of its own into every empty word of a structure, such as
//!                          `handed:_LOADER_PARAMETER_BLOCK`, to see where the kernel reads it, but for
//!                          the fields that are named. `--reads` has it say which fields of a structure
//!                          the kernel reads and writes, and where it first does. `--add` puts a part with
//!                          nothing in it into an empty list, such as
//!                          `*handed+0xf0:_LOADER_PARAMETER_EXTENSION.AttachedHives`, at `handed+0x800`. A
//!                          structure that no symbols tell of is `#` and its length: `handed+0x800:#0x80`.
//!                          `--word` puts a word somewhere: `handed+0x810=text:NAME` the address of a text, and
//!                          `handed+0x818=*handed+0x50` what is at another place
//!                          `--touches Function+0x10~0x40` has it say every address that the kernel reads or
//!                          writes in that stretch of the function and what was there, but for what handles an interrupt meanwhile and what the
//!                          stretch calls, until it leaves the stretch. Both are places of instructions
//!                          `--until <program>[:<time>]` has it stand still as a program of that name comes,
//!                          such as `csrss.exe:3` for the third one, and `--until-end <program>` just before
//!                          the first one of that name ends. It then says of each program that comes and of whoever
//!                          ends one, and with `--inside <program>`, as with `--for`, where that one's threads are
//!                          `--picture <file>` leaves the last picture that the guest showed in that file (PNG), at the end
//!                          and whenever it says how it stands
//!                          `--do <seconds>:<what>` has the user do that then, so many seconds after each start, such as
//!                          `90:key=enter`, `91:key=ctrl+a`, `92:move=640,400`, `93:click=640,400`, `94:click=640,400,secondary` or
//!                          `95:wheel=-0.5`, in points of the guest's screen and notches of the wheel, or `96:by=-20,5` in the
//!                          mouse's own counts. After `97:locks=caps` the user has that lock on, turned in another program,
//!                          and it is turned in the guest with the next key. `98:finger=1,down,640,700` is the finger 1, which then
//!                          moves (`move`) and leaves (`up`), and `99:pen=near,640,400` the pen, which also does `down`, `move`, `up` and
//!                          `away`
//!                          `--no-disk` starts it without its system disk. `--threads` has it say at the end where
//!                          every thread of the kernel is and what it waits for
//! dsw-kernel --call <library> <function> [<number>]...
//!                          calls one function that a library of it gives, and says what it returns
//! dsw-kernel --about       says which file of symbols belongs to its kernel
//! ```
//!
//! The system is this computer's own where that is a release that DSW starts. `--system <folder>` before the
//! rest names another one: the folder that has its System32, or an image of it (`.iso`).
//! `--settings <image>` instead has this computer's own begin with the settings of a new system out of the image.
//!
//! The files are read and never written, and nothing of them is said but names and numbers: what went
//! wrong and where the processor stood. It ends with 0 when a function returned, with 2 when its words
//! were wrong, and with 1 otherwise: a system that runs does not end by itself so far.

#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod devices;
mod got;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod heard;
#[cfg_attr(
    not(all(target_arch = "x86_64", any(windows, target_os = "linux"))),
    allow(dead_code)
)]
mod input;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod inside;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod news;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod picture;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod programs;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod reads;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod reasons;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod stopped;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod threads;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod trace;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod used;

use std::path::PathBuf;
use std::process::ExitCode;

use dsw_nt::disk::{is_first_start, Disk, Own};
use dsw_nt::linked::Files;
use dsw_nt::start::{function, prepare, Ready};
use dsx_memory::Pool;

/// How much memory the guest is told it has, in MiB. The host gives what is used of it alone.
const MEMORY: u64 = 2048;

const USAGE: &str = "usage: dsw-kernel [--system <folder> | --settings <image>] [--symbols <file>] [--memory <MiB>] \
    [--options <words>] [--for <seconds>] [--show <place>[:<structure>]]... [--trace <depth> [--from <function>[#<time>]]] \
    [--no-disk] [--again] [--picture <file>] [--do <seconds>:<what>]... [--threads] [--until <program>[:<time>]] [--until-end <program>] [--inside <program>]... [--names <folder>] [--touches <function>+<begin>~<end>[#<time>]] [--add <place>:<structure>.<field>]... [--word <place>=<value>]... [--mark <place>:<structure>[-<field>,...]]... [--reads <place>:<structure>]... | dsw-kernel [--system <folder>] --call <library> <function> [<number>]... | \
    dsw-kernel [--system <folder>] --about";

/// What the words ask for.
#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    system: Option<PathBuf>,
    settings: Option<PathBuf>,
    symbols: Option<PathBuf>,
    memory: Option<u64>,
    options: String,
    call: Option<(String, String, Vec<u64>)>,
    about: bool,
    seconds: Option<u64>,
    show: Vec<String>,
    trace: Option<u64>,
    from: Option<(String, u32)>,
    touches: Option<(String, u64, u64)>,
    no_disk: bool,
    again: bool,
    picture: Option<PathBuf>,
    does: Vec<input::Done>,
    inside: Vec<String>,
    names: Option<PathBuf>,
    until: Option<String>,
    until_end: Option<String>,
    threads: bool,
    add: Vec<String>,
    word: Vec<String>,
    mark: Vec<String>,
    reads: Vec<String>,
}

/// A number as it is typed, `0x` before one of base 16.
fn number(word: &str) -> Option<u64> {
    match word.strip_prefix("0x") {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => word.parse().ok(),
    }
}

fn read(words: &[String]) -> Option<Asked> {
    let mut asked = Asked::default();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--system" => asked.system = Some(words.next()?.into()),
            "--settings" => asked.settings = Some(words.next()?.into()),
            "--about" => asked.about = true,
            "--symbols" => asked.symbols = Some(words.next()?.into()),
            "--memory" => asked.memory = Some(number(words.next()?)?),
            "--for" => asked.seconds = Some(number(words.next()?)?),
            "--from" => {
                let said = words.next()?;
                let (name, time) = said.rsplit_once('#').unwrap_or((said, "1"));
                asked.from = Some((name.to_owned(), time.parse().ok().filter(|time| *time > 0)?));
            }
            "--trace" => asked.trace = Some(number(words.next()?)?),
            "--no-disk" => asked.no_disk = true,
            "--again" => asked.again = true,
            "--picture" => asked.picture = Some(words.next()?.into()),
            "--do" => asked.does.push(input::Done::read(words.next()?)?),
            "--inside" => asked.inside.push(words.next()?.clone()),
            "--until" => asked.until = Some(words.next()?.clone()),
            "--until-end" => asked.until_end = Some(words.next()?.clone()),
            "--names" => asked.names = Some(words.next()?.into()),
            "--threads" => asked.threads = true,
            "--touches" => {
                let said = words.next()?;
                let (said, time) = said.rsplit_once('#').unwrap_or((said, "1"));
                let (name, stretch) = said.split_once('+')?;
                let (begin, end) = stretch.split_once('~')?;
                asked.touches = Some((name.to_owned(), number(begin)?, number(end)?));
                asked.from = Some((name.to_owned(), time.parse().ok().filter(|time| *time > 0)?));
            }
            "--reads" => asked.reads.push(words.next()?.clone()),
            "--add" => asked.add.push(words.next()?.clone()),
            "--word" => asked.word.push(words.next()?.clone()),
            "--mark" => asked.mark.push(words.next()?.clone()),
            "--show" => asked.show.push(words.next()?.clone()),
            "--options" => asked.options = words.next()?.clone(),
            "--call" => {
                let (library, name) = (words.next()?.clone(), words.next()?.clone());
                let numbers = words.by_ref().map(|word| number(word));
                asked.call = Some((library, name, numbers.collect::<Option<_>>()?));
            }
            _ => return None,
        }
    }
    let wants = [asked.call.is_some(), asked.symbols.is_some(), asked.about];
    // None of them starts the system too, with the symbols that are got for it.
    (wants.iter().filter(|one| **one).count() <= 1).then_some(asked)
}

fn main() -> ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let Some(mut asked) = read(&words) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match start(&mut asked) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("dsw-kernel: {why}");
            ExitCode::FAILURE
        }
    }
}

/// Says what the kernel's maker knows its file of symbols by. The file itself is the user's to get.
fn about(files: &dyn Files) -> Result<(), String> {
    let symbols = got::wanted(files)?;
    println!("{} {}", symbols.name, symbols.key());
    Ok(())
}

/// The driver of the disk, which this program has in itself. Empty where it was built without.
const DRIVER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dswdisk.sys"));

/// The disk of the guest: of this computer's own system, where that is a guest's. It gets ready while the kernel does.
#[cfg(windows)]
fn first_disk(settings: Option<&std::path::Path>) -> Result<Option<impl Disk>, String> {
    if DRIVER.is_empty() {
        println!("this program was built without a driver for the guest's disk, so there is none");
        return Ok(None);
    }
    dsw_system::first_disk(settings, |line| println!("the disk: {line}"))
}

/// Only a Windows host has files that a disk is made of yet.
#[cfg(not(windows))]
fn first_disk(_: Option<&std::path::Path>) -> Result<Option<impl Disk>, String> {
    Ok(None::<NoDisk>)
}

#[cfg(not(windows))]
struct NoDisk;

#[cfg(not(windows))]
impl Disk for NoDisk {
    fn len(&self) -> u64 {
        0
    }

    fn id(&self) -> [u8; 16] {
        [0; 16]
    }

    fn read(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    fn write(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    fn keep(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    fn forget(&self, _: u64, _: u64) -> std::io::Result<()> {
        Err(std::io::ErrorKind::NotFound.into())
    }
}

fn start(asked: &mut Asked) -> Result<(), String> {
    let (files, said): (Box<dyn Files>, _) = match (&asked.system, &asked.settings) {
        (Some(path), None) => dsw_system::named(path)?,
        (None, Some(image)) => dsw_system::files_with(image)?,
        (None, None) => dsw_system::files()?,
        (Some(_), Some(_)) => return Err(USAGE.to_owned()),
    };
    println!("the guest's system: {said}");
    if asked.about {
        return about(&*files);
    }
    // The program starts without the host's interface to its hypervisor, so that it can say what is off.
    #[cfg(windows)]
    if dsx_process::hypervisor::usable().is_err() {
        return Err(dsx_process::hypervisor::explain(
            &"the guest's kernel needs it",
        ));
    }
    if asked.call.is_none() {
        if asked.symbols.is_none() {
            asked.symbols = Some(got::symbols(&*files)?);
        }
        if asked.seconds.is_none() {
            println!(
                "Enter has it say how it stands, and Ctrl+C ends it. --picture <file> keeps its last picture."
            );
        }
    }
    let asked = &*asked;
    let mut begun = std::time::Instant::now();
    let disk = match asked.symbols.is_some() && asked.system.is_none() && !asked.no_disk {
        true => first_disk(asked.settings.as_deref())?,
        false => None,
    };
    let first = std::time::Instant::now();
    // A computer that is started anew has nothing left but its disk.
    while once(asked, &*files, disk.as_ref(), begun)? {
        println!(
            "the guest starts again, as it asked to after {:?}",
            begun.elapsed()
        );
        // One that never ends to be the first would start for ever. Whoever looks for why may want just that.
        if asked.again {
            // Each start is stopped after that time, and one that ends sooner would never be.
            let longest = asked.seconds.map(std::time::Duration::from_secs);
            if longest.is_some_and(|longest| first.elapsed() > longest) {
                return Err("the guest still starts again and again".to_owned());
            }
            begun = std::time::Instant::now();
            continue;
        }
        if let Some(settings) = disk.as_ref().and_then(|disk| disk.settings()) {
            if is_first_start(&settings?)? {
                return Err("the guest's first start did not come to its end".to_owned());
            }
        }
        begun = std::time::Instant::now();
    }
    Ok(())
}

/// One start of the guest, from `begun` to its end. Whether it asked for another one.
fn once<D: Disk>(
    asked: &Asked,
    files: &dyn Files,
    disk: Option<&D>,
    begun: std::time::Instant,
) -> Result<bool, String> {
    let len = asked.memory.unwrap_or(MEMORY).checked_mul(1 << 20);
    let len = len.ok_or("that is more memory than there is")?;
    let memory = Pool::create(len).map_err(|why| format!("the guest's memory: {why}"))?;
    let ready = match (&asked.call, &asked.symbols) {
        (Some((library, name, numbers)), _) => function(&memory, files, library, name, numbers)?,
        (None, Some(symbols)) => {
            let read = std::fs::read(symbols);
            let read = read.map_err(|why| format!("reading {}: {why}", symbols.display()))?;
            let own = disk.map(|disk| Own {
                disk,
                drivers: &[(dsw_nt::disk::PATH, DRIVER)],
            });
            prepare(&memory, files, &read, &asked.options, own)?
        }
        (None, None) => return Err(USAGE.to_owned()),
    };
    println!("it was ready after {:?}", begun.elapsed());
    for (what, long) in &ready.spent {
        println!("  {what}: {long:?}");
    }
    for library in &ready.linked.libraries {
        println!("{:#x} {:#x} {}", library.base, library.len, library.name);
    }
    for missing in &ready.missing {
        println!("the installed system has no {missing}, a driver that begins with it");
    }
    for (driver, why) in &ready.refused {
        println!("{driver}, a driver that begins with the system, was left out: {why}");
    }
    let unchecked = ready.linked.libraries.iter().filter(|one| !one.is_checked);
    match unchecked.count() {
        0 => {}
        count => {
            println!("nobody looked at who signed {count} of these: the files were named by hand")
        }
    }
    for absent in &ready.linked.absent {
        println!("nothing stands for {absent}");
    }
    let symbols = match &asked.symbols {
        Some(symbols) => std::fs::read(symbols).unwrap_or_default(),
        None => Vec::new(),
    };
    run(&memory, &ready, &symbols, asked, disk.map(|disk| disk as _))
}

/// How often a run with an end says where it stands.
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
const LOOKS: u64 = 10;

/// Why a run was stopped from outside.
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
enum Why {
    /// Somebody asked how it stands.
    Asked,
    /// One of the looks of a run with an end, and its last.
    Look,
    Over,
}

/// Who is told when somebody asks. The guest may start more than once, and one thread hears for all of its starts.
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
type Stops = Box<dyn Fn() -> bool + Send>;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
static STOPS: std::sync::Mutex<Option<Stops>> = std::sync::Mutex::new(None);

/// Has `stopper` stop the run whenever somebody asks and, for one of `seconds`, at each look.
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
fn stop_when_asked(
    stopper: dsx_syscall::bare::Stopper,
    seconds: Option<u64>,
    says: std::sync::mpsc::Sender<Why>,
) {
    let stop = move |why| says.send(why).is_ok() && stopper.stop().is_ok();
    let asked = stop.clone();
    let stops = || STOPS.lock().unwrap_or_else(|it| it.into_inner());
    let before = stops().replace(Box::new(move || asked(Why::Asked)));
    if before.is_none() {
        std::thread::spawn(move || {
            for line in std::io::stdin().lines() {
                if line.is_err() {
                    break;
                }
                // Between two starts there is nothing to stop.
                if let Some(stop) = &*stops() {
                    stop();
                }
            }
        });
    }
    if let Some(seconds) = seconds {
        let each = std::time::Duration::from_secs(seconds) / LOOKS as u32;
        std::thread::spawn(move || {
            for look in 1..=LOOKS {
                std::thread::sleep(each);
                if !stop(if look == LOOKS { Why::Over } else { Why::Look }) {
                    break;
                }
            }
        });
    }
}

#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
fn run(
    memory: &Pool,
    ready: &Ready,
    symbols: &[u8],
    asked: &Asked,
    disk: Option<&dyn Disk>,
) -> Result<bool, String> {
    use dsw_nt::firmware::ANEW;
    use dsw_nt::start::{run_from, Ended, Ran, Watch};

    let (says, hears) = std::sync::mpsc::channel();
    // The programs that were there at a look. One that is gone at the end was perhaps what mattered.
    let mut seen = std::collections::HashSet::new();
    let picture = picture::Picture::default();
    let mut stands = |ran: &Ran| {
        let Ended::Stopped(_, standing) = &ran.ended else {
            return true;
        };
        let mut goes_on = true;
        // Two that came together stop it once.
        for why in hears.try_iter() {
            match why {
                Why::Look => {
                    println!("at {}", stopped::stands(ready, symbols, standing));
                    let all = match asked.threads {
                        true => programs::all(ready, symbols, memory, standing.tables),
                        false => Ok(Vec::new()),
                    };
                    for one in all.unwrap_or_default() {
                        if seen.insert((one.at, one.number)) {
                            println!("  new: {}, {}", one.name, one.origin());
                        }
                    }
                }
                Why::Asked => {
                    let place = stopped::told(ready, symbols, memory, ran, standing);
                    println!("it goes on at {place}");
                    picture.tell(asked.picture.as_deref());
                }
                Why::Over => goes_on = false,
            }
        }
        goes_on
    };
    let until = heard::Until {
        comes: match &asked.until {
            Some(said) => Some(heard::Until::comes(said).ok_or(USAGE)?),
            None => None,
        },
        ends: asked.until_end.clone(),
    };
    let mut heard = match until.is_never() || symbols.is_empty() {
        true => None,
        false => Some(heard::Heard::new(&until, ready, symbols, memory)?),
    };
    let addresses = heard.as_ref().map(heard::Heard::addresses);
    let mut hears = |standing: &_| heard.as_mut().is_none_or(|heard| heard.at(standing));
    let mut begins = |stopper: Option<_>| match stopper {
        Some(stopper) => stop_when_asked(stopper, asked.seconds, says.clone()),
        None => println!("on this host the run cannot be stopped from outside"),
    };
    for one in &asked.add {
        stopped::add(ready, symbols, memory, one);
    }
    let mut words = stopped::Words::default();
    for one in &asked.word {
        stopped::word(ready, symbols, memory, one, &mut words);
    }
    let mut marks = 0;
    for one in &asked.mark {
        stopped::mark(ready, symbols, memory, one, &words, &mut marks);
    }
    let from = match &asked.from {
        Some((function, _)) => {
            let (function, inside) = function.split_once('+').unwrap_or((function, "0"));
            let found = stopped::function(ready, symbols, function).zip(number(inside));
            let found = found.ok_or_else(|| format!("the kernel has no function {function}"))?;
            Some(found.0 + found.1 + asked.touches.as_ref().map_or(0, |(_, begin, _)| *begin))
        }
        None => None,
    };
    let depth = asked.trace.and_then(|depth| usize::try_from(depth).ok());
    let mut trace = depth.map(|depth| trace::Trace::new(ready, symbols, memory, depth));
    let mut step = |at: u64, standing: &dyn Fn() -> Option<_>| {
        if let Some(trace) = &mut trace {
            trace.step(at, standing);
        }
    };
    let mut reads = reads::Reads::new(ready, symbols, memory, &asked.reads);
    let stretches = reads.stretches();
    let mut touched = |touch: &_| reads.touched(touch);
    let mut touches = |touch: &_, address| stopped::touched(ready, symbols, touch, address);
    let within = asked.touches.as_ref().zip(from);
    let within = within.map(|((_, begin, end), from)| (from - begin + end, &mut touches));
    // Only whoever has the symbols looks into a run.
    let watch = (!symbols.is_empty()).then_some(Watch {
        begins: &mut begins,
        stands: &mut stands,
        steps: depth.is_some().then_some(&mut step),
        from,
        within: within.map(|(end, touched)| (end, touched as _)),
        before: asked.from.as_ref().map_or(0, |(_, time)| time - 1),
        looks: (!stretches.is_empty()).then_some((stretches, &mut touched)),
        heard: addresses.map(|addresses| (addresses, &mut hears as _)),
    });
    let used = disk.map(used::Used::new);
    let disk = used.as_ref().map(|used| used as &dyn Disk);
    let input = input::user(&asked.does, dsw_nt::screen::Screen::size(&picture));
    let link = std::sync::Arc::new(dsw_nt::link::Link::default());
    // The driver of the disk is the one that carries what the guest's programs say.
    if disk.is_some() {
        news::begin(std::sync::Arc::clone(&link));
    }
    let ran = run_from(
        memory,
        &ready.start,
        watch,
        disk,
        Some(&picture),
        Some(&input),
        Some(&*link),
    )?;
    println!("{}", input.tells());
    println!("the unit for the interrupts of devices:");
    ran.unit.iter().for_each(|told| println!("  {told}"));
    // Without a disk there is nobody who would tell of a picture.
    if disk.is_some() {
        picture.tell(asked.picture.as_deref());
    }
    if let Some(used) = &used {
        used.tell();
        let counts = &ran.asked.disk;
        println!(
            "the disk was read {} times, {} KiB in all",
            counts.reads,
            counts.bytes / 1024
        );
        println!(
            "and written {} times, {} KiB in all, and {} times it was to keep all",
            counts.writes,
            counts.written / 1024,
            counts.kept
        );
        println!("the last of these, the latest first:");
        for (at, len, is_write) in &counts.last {
            let did = if *is_write { "wrote" } else { "read" };
            let what = disk.map(|disk| disk.tells(*at)).unwrap_or_default();
            println!("  {did} {len:#x} bytes at {at:#x}: {what}");
        }
        for wrong in &ran.asked.wrong {
            println!("the disk: {wrong}");
        }
    }
    if let Some(trace) = &trace {
        println!("{} instructions were gone through", trace.steps);
    }
    match &ran.ended {
        Ended::Returned(result) => {
            println!("returned {result:#x}");
            Ok(false)
        }
        // Without a disk, it would be the same start again. One that ended by a mistake is not gone through once more.
        Ended::Stopped(why, standing)
            if why == ANEW
                && disk.is_some()
                && !symbols.is_empty()
                && !stopped::is_wrong_end(ready, symbols, memory, standing) =>
        {
            // Nothing else has yet how each program ended when one of them wants the computer to start again too early.
            if asked.threads {
                let all = programs::all(ready, symbols, memory, standing.tables);
                programs::tell(&all.unwrap_or_default());
            }
            Ok(true)
        }
        Ended::Stopped(why, standing) => {
            let place = stopped::told(ready, symbols, memory, &ran, standing);
            if asked.threads {
                threads::tell(ready, symbols, memory, standing);
                devices::tell(ready, symbols, memory, standing.tables);
            }
            let all = match asked.inside.is_empty() {
                true => Vec::new(),
                false => inside::all(ready, symbols, memory, standing.tables),
            };
            for one in &asked.inside {
                let all = (&*all, standing.tables);
                let told = inside::tell(symbols, memory, all, one, asked.names.as_deref());
                if let Err(why) = told {
                    println!("inside {one}: {why}");
                }
            }
            for one in &asked.show {
                stopped::show(ready, symbols, memory, standing, one);
            }
            let fault = standing.fault;
            Err(format!(
                "the kernel stopped at {place}: {why} (last fault at {fault:#x})"
            ))
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", any(windows, target_os = "linux"))))]
fn run(_: &Pool, _: &Ready, _: &[u8], _: &Asked, _: Option<&dyn Disk>) -> Result<bool, String> {
    Err("this computer has no compartment for a kernel of this kind yet".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr1_the_kernels_program_takes_a_system_to_start_or_a_function_to_call() {
        let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
        let asked = read(&words("--system s --symbols k.pdb --memory 512")).unwrap();
        assert_eq!((asked.memory, asked.call), (Some(512), None));
        let asked = read(&words("--system s --call a.dll F 0x10 3")).unwrap();
        let call = ("a.dll".to_owned(), "F".to_owned(), vec![16, 3]);
        assert_eq!(asked.call, Some(call));
        // Without a folder it is this computer's own system, or an image.
        let asked = read(&words("--symbols k.pdb")).unwrap();
        assert_eq!((asked.system, asked.about), (None, false));
        assert!(read(&words("--about")).unwrap().about);
        let asked = read(&words("--settings a.iso --symbols k.pdb")).unwrap();
        assert_eq!(asked.settings, Some("a.iso".into()));
        let asked = read(&words("--symbols k.pdb --for 20")).unwrap();
        assert_eq!(asked.seconds, Some(20));
        let asked = read(&words("--symbols k.pdb --show a:_B --show c:_D")).unwrap();
        assert_eq!(asked.show, ["a:_B", "c:_D"]);
        let asked = read(&words("--do 5:key=enter --do 6:wheel=1")).unwrap();
        assert_eq!(asked.does.len(), 2);
        assert!(read(&words("--do 5:key=nothing")).is_none());
        let asked = read(&words("--symbols k.pdb --trace 4")).unwrap();
        assert_eq!(asked.trace, Some(4));
        let asked = read(&words("--symbols k.pdb --trace 4 --from F")).unwrap();
        assert_eq!(asked.from, Some(("F".to_owned(), 1)));
        let asked = read(&words("--symbols k.pdb --trace 4 --from F#2")).unwrap();
        assert_eq!(asked.from, Some(("F".to_owned(), 2)));
        assert!(read(&words("--symbols k.pdb --trace 4 --from F#0")).is_none());
        let asked = read(&words("--symbols k.pdb --touches F+0x10~0x20#2")).unwrap();
        assert_eq!(asked.touches, Some(("F".to_owned(), 0x10, 0x20)));
        assert_eq!(asked.from, Some(("F".to_owned(), 2)));
        let asked = read(&words("--symbols k.pdb --mark handed:_B")).unwrap();
        assert_eq!(asked.mark, ["handed:_B"]);
        let asked = read(&words("--symbols k.pdb --add handed:_B.List")).unwrap();
        assert_eq!(asked.add, ["handed:_B.List"]);
        let asked = read(&words("--symbols k.pdb --word handed+8=text:A")).unwrap();
        assert_eq!(asked.word, ["handed+8=text:A"]);
        let asked = read(&words("--symbols k.pdb --inside a.exe --names n")).unwrap();
        assert_eq!(asked.inside, ["a.exe"]);
        assert_eq!(asked.names, Some("n".into()));
        let asked = read(&words("--symbols k.pdb --until a.exe:2 --until-end b.exe")).unwrap();
        assert_eq!(asked.until.as_deref(), Some("a.exe:2"));
        assert_eq!(asked.until_end.as_deref(), Some("b.exe"));
        let asked = read(&words("--symbols k.pdb --reads handed:_B")).unwrap();
        assert_eq!(asked.reads, ["handed:_B"]);
        // Without a file of symbols they are got.
        assert_eq!(read(&[]), Some(Asked::default()));
        let asked = read(&words("--system s")).unwrap();
        assert_eq!((asked.system, asked.symbols), (Some("s".into()), None));
        for wrong in [
            "--about --symbols k.pdb",
            "--system s --symbols k.pdb --call a F",
            "--system s --call a",
            "--system s --call a F x",
            "--other",
        ] {
            assert_eq!(read(&words(wrong)), None, "{wrong}");
        }
    }
}
