//! The guest's programs as its kernel keeps them, for whoever looks for why one of them ended: what each ended with, the
//! last thing that the kernel refused it, and which file a place in it belongs to.

use dsw_nt::space;
use dsw_nt::start::Ready;
use dsw_nt::symbols::Symbols;
use dsx_memory::Pool;

use crate::stopped::function;
use crate::threads::listed;

/// A program that runs or has just ended.
#[cfg_attr(test, derive(Default))]
pub struct Program {
    /// Where the kernel keeps what it has of it.
    pub at: u64,
    pub name: String,
    /// Its number, that of whoever started it, and the session it is in, as far as it can be read.
    pub number: u64,
    pub starter: u64,
    pub session: Option<u32>,
    /// The words that it was started with. None for one that has ended, whose memory is gone.
    pub words: Option<String>,
    /// What it ended with, or that it goes on.
    pub ended: u32,
    /// Its tables: those with the kernel, and those that it has by itself, where the two differ.
    tables: [u64; 2],
    /// The files that are in it, each with its first address and its length. None before it has got itself ready.
    pub files: Vec<(u64, u64, String)>,
    /// Its threads: what each ended with, and what the kernel answered last that was no success.
    pub threads: Vec<(u64, u32, Option<u32>)>,
    /// Its memory, where the kernel's symbols say where that is written down.
    pub memory: Option<Held>,
}

/// How many pages of memory a program has, as the guest's kernel counts them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    /// Those in memory that nobody else has, and those that others can have as well: the files of programs most of all.
    pub private: u64,
    pub shared: u64,
    /// What it was promised, whether it is in memory or not.
    pub promised: u64,
}

impl Held {
    fn read(known: &Symbols, word: &dyn Fn(usize) -> Option<u64>) -> Option<Held> {
        let field = |of: &str, name: &str| known.layout(of).ok()?.field(name).ok();
        let set = field("_EPROCESS", "Vm")? + field("_MMSUPPORT_FULL", "Instance")?;
        let count = |name: &str| word(set + field("_MMSUPPORT_INSTANCE", name)?);
        let private = count("WorkingSetLeafPrivateSize")?;
        Some(Held {
            private,
            shared: count("WorkingSetLeafSize")?.saturating_sub(private),
            promised: word(field("_EPROCESS", "CommitCharge")?)?,
        })
    }

    fn told(self) -> String {
        let [private, shared, promised] =
            [self.private, self.shared, self.promised].map(|pages| pages * 4);
        format!("{private} KiB in memory are its own, {shared} KiB shared, and it was promised {promised} KiB")
    }
}

impl Program {
    /// The tables in which its own memory is.
    pub fn own_tables(&self) -> u64 {
        self.tables[0]
    }

    /// Which one it is, who started it, and with which words.
    pub fn origin(&self) -> String {
        let session = self.session;
        let session = session.map_or("of no session".to_owned(), |it| format!("in session {it}"));
        let words = self.words.as_deref().unwrap_or("nothing that can be read");
        format!(
            "number {}, started by {}, {session}: {words}",
            self.number, self.starter
        )
    }
}

/// What is said of one that did not end.
const GOES_ON: u32 = 0x103;

/// What a program ended with, by the names of the public headers.
pub fn status(number: u32) -> String {
    let name = match number {
        0 => "SUCCESS",
        GOES_ON => "it goes on",
        0x8000_0003 => "BREAKPOINT",
        0xC000_0005 => "ACCESS_VIOLATION",
        0xC000_000D => "INVALID_PARAMETER",
        0xC000_001D => "ILLEGAL_INSTRUCTION",
        0xC000_0022 => "ACCESS_DENIED",
        0xC000_0034 => "OBJECT_NAME_NOT_FOUND",
        0xC000_003A => "OBJECT_PATH_NOT_FOUND",
        0xC000_007B => "INVALID_IMAGE_FORMAT",
        0xC000_0096 => "PRIVILEGED_INSTRUCTION",
        0xC000_009A => "INSUFFICIENT_RESOURCES",
        0xC000_00FD => "STACK_OVERFLOW",
        0xC000_0135 => "DLL_NOT_FOUND",
        0xC000_0139 => "ENTRYPOINT_NOT_FOUND",
        0xC000_0142 => "DLL_INIT_FAILED",
        0xC000_0409 => "STACK_BUFFER_OVERRUN",
        0xC000_0428 => "INVALID_IMAGE_HASH",
        _ => return format!("{number:#x}"),
    };
    format!("{number:#x} ({name})")
}

/// All of them, first to last. `tables` are any that the kernel is in.
pub fn all(
    ready: &Ready,
    symbols: &[u8],
    memory: &Pool,
    tables: u64,
) -> dsw_nt::Result<Vec<Program>> {
    let known = Symbols::read(symbols)?;
    let head = function(ready, symbols, "PsActiveProcessHead");
    let head = head.ok_or("the symbols do not say where the list of processes is")?;
    let [process, own, thread, runs] =
        ["_EPROCESS", "_KPROCESS", "_ETHREAD", "_KTHREAD"].map(|name| known.layout(name));
    let (process, own, thread, runs) = (process?, own?, thread?, runs?);
    let [about, loaded, file, block] =
        ["_PEB", "_PEB_LDR_DATA", "_LDR_DATA_TABLE_ENTRY", "_TEB"].map(|name| known.layout(name));
    let (about, loaded, file, block) = (about?, loaded?, file?, block?);
    // Whoever has other symbols still gets the rest.
    let given = known.layout("_RTL_USER_PROCESS_PARAMETERS").ok();
    let next = process.field("ActiveProcessLinks")? as u64;
    let read = |at: u64| space::read(memory, tables, at);
    let mut found = Vec::new();
    for at in listed(&read, head) {
        let at = at.wrapping_sub(next);
        let word = |of: usize| read(at + of as u64).unwrap_or(0);
        let name = word_bytes(memory, tables, at + process.field("ImageFileName")? as u64);
        let tables = [
            word(own.field("DirectoryTableBase")?),
            word(own.field("UserDirectoryTableBase")?),
        ];
        // What is the program's own is at the same addresses in every program.
        let its = |at: u64| space::read(memory, tables[0], at);
        let peb = Some(word(process.field("Peb")?)).filter(|peb| *peb != 0);
        let told = |name: &str| {
            let field = about.fields.get(name).copied()? as u64;
            its(peb? + field)
        };
        // A length in bytes, and behind it where the text is.
        let line = |at: u64| {
            let (len, text) = (its(at)? as u16, its(at + 8)?);
            let mut bytes = vec![0; len.into()];
            space::read_all(memory, tables[0], text, &mut bytes)?;
            Some(dsw_nt::bytes::wide(&bytes))
        };
        let words = given.as_ref().and_then(|given| {
            let field = given.fields.get("CommandLine").copied()? as u64;
            line(told("ProcessParameters").filter(|at| *at != 0)? + field)
        });
        let list = peb.and_then(|peb| its(peb + about.fields.get("Ldr").copied()? as u64));
        let mut files = Vec::new();
        if let Some(list) = list.filter(|list| *list != 0) {
            let links = file.field("InLoadOrderLinks")? as u64;
            for at in listed(&its, list + loaded.field("InLoadOrderModuleList")? as u64) {
                let at = at.wrapping_sub(links);
                let word = |of: usize| its(at + of as u64).unwrap_or(0);
                let text = line(at + file.field("BaseDllName")? as u64);
                let text = text.unwrap_or_else(|| "?".to_owned());
                let long = word(file.field("SizeOfImage")?) as u32;
                files.push((word(file.field("DllBase")?), long.into(), text));
            }
        }
        let mut threads = Vec::new();
        let links = thread.field("ThreadListEntry")? as u64;
        for at in listed(&read, at + process.field("ThreadListHead")? as u64) {
            let at = at.wrapping_sub(links);
            let ended = read(at + thread.field("ExitStatus")? as u64).unwrap_or(0) as u32;
            let last = read(at + runs.field("Teb")? as u64).filter(|teb| *teb != 0);
            let last = last
                .and_then(|teb| its(teb + block.fields.get("LastStatusValue").copied()? as u64));
            threads.push((at, ended, last.map(|word| word as u32)));
        }
        found.push(Program {
            at,
            name,
            number: word(process.field("UniqueProcessId")?),
            starter: word(process.field("InheritedFromUniqueProcessId")?),
            session: told("SessionId").map(|word| word as u32),
            words,
            ended: word(process.field("ExitStatus")?) as u32,
            tables,
            files,
            threads,
            memory: Held::read(&known, &|of| read(at + of as u64)),
        });
    }
    Ok(found)
}

/// The text of at most 15 letters at `at`.
fn word_bytes(memory: &Pool, tables: u64, at: u64) -> String {
    let mut bytes = [0; 15];
    let read = space::read_all(memory, tables, at, &mut bytes);
    let letters = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    read.map_or("?".to_owned(), |()| {
        String::from_utf8_lossy(letters).into_owned()
    })
}

/// The program whose tables are at `tables`, one of its two.
pub fn of_tables(all: &[Program], tables: u64) -> Option<&Program> {
    /// What of the register is where the tables are.
    const WHERE: u64 = 0x000F_FFFF_FFFF_F000;
    let is_its = |one: &&Program| {
        let mut own = one.tables.iter().filter(|own| **own & WHERE != 0);
        own.any(|own| own & WHERE == tables & WHERE)
    };
    all.iter().find(is_its)
}

/// What is at `at` for whoever has the tables at `tables`: a file of the program that they are of, or only the program.
pub fn place(all: &[Program], tables: u64, at: u64) -> Option<String> {
    /// The addresses that a program can have.
    const PROGRAMS: u64 = 1 << 47;
    if at >= PROGRAMS {
        return None;
    }
    let one = of_tables(all, tables)?;
    let file = (one.files.iter()).find(|(base, len, _)| (*base..base + len).contains(&at));
    Some(match file {
        Some((base, _, name)) => format!("{at:#x}, {name}+{:#x} in {}", at - base, one.name),
        None => format!("{at:#x} in {}", one.name),
    })
}

/// Says of every program how it is: one that ended stays in the kernel's list as long as another one asks after it.
pub fn tell(all: &[Program]) {
    all.iter().for_each(tell_one);
    let held = all.iter().filter_map(|one| one.memory);
    let own: u64 = held.map(|memory| memory.private).sum();
    println!(
        "the programs have {} KiB in memory that are each one's own",
        own * 4
    );
}

fn tell_one(one: &Program) {
    println!("{} at {:#x}: {}", one.name, one.at, status(one.ended));
    println!("  {}", one.origin());
    if let Some(memory) = one.memory {
        println!("  {}", memory.told());
    }
    // The kernel's own threads are never refused anything.
    let own = one.threads.iter().filter(|(.., last)| last.is_some());
    for (at, ended, last) in own {
        let last = last.map_or("nothing that can be read".to_owned(), status);
        println!(
            "  its thread {at:#x}: {}; the last that it was refused: {last}",
            status(*ended)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr1_a_place_in_a_program_is_told_by_its_file() {
        let one = |name: &str, tables, files| Program {
            at: 1,
            name: name.to_owned(),
            number: 4,
            starter: 0,
            session: Some(1),
            words: Some("b.exe -p 8".to_owned()),
            ended: GOES_ON,
            tables,
            files,
            threads: Vec::new(),
            memory: None,
        };
        let library = (0x7FF8_0000_0000, 0x1000, "a.dll".to_owned());
        let all = [
            one("System", [0x1000, 0], Vec::new()),
            one("b.exe", [0x2002, 0x3000], vec![library]),
        ];
        let told = |tables, at| place(&all, tables, at);
        let within = "0x7ff800000010, a.dll+0x10 in b.exe";
        for tables in [0x2000, 0x3001] {
            assert_eq!(told(tables, 0x7FF8_0000_0010).as_deref(), Some(within));
        }
        assert_eq!(told(0x2000, 0x10).as_deref(), Some("0x10 in b.exe"));
        assert_eq!(
            all[1].origin(),
            "number 4, started by 0, in session 1: b.exe -p 8"
        );
        // Of nobody's tables nothing is known, and what is the kernel's is told otherwise.
        assert_eq!(told(0x4000, 0x10), None);
        assert_eq!(told(0, 0x10), None);
        assert_eq!(told(0x2000, 0xFFFF_F800_0000_0000), None);
    }

    #[test]
    fn w_fr1_the_memory_of_a_program_is_told_with_what_is_shared_by_itself() {
        let held = Held {
            private: 3,
            shared: 5,
            promised: 8,
        };
        assert_eq!(
            held.told(),
            "12 KiB in memory are its own, 20 KiB shared, and it was promised 32 KiB"
        );
    }

    #[test]
    fn w_fr1_what_a_program_ended_with_is_told_by_its_name() {
        assert_eq!(status(0xC000_001D), "0xc000001d (ILLEGAL_INSTRUCTION)");
        assert_eq!(status(0xC123_4567), "0xc1234567");
    }
}
