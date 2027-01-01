//! What Windows has in a page of a section after its memory was discarded.
//!
//! The kernel's records of its free pages are given back with `DiscardVirtualMemory`, and the kernel takes a page
//! of them for one that reads as it was or as zeros. Windows says no more than that it is undefined. A page that
//! was written to the paging file, came back and was changed since has an older copy there, and what is asked here
//! is whether a discarded page reads as that copy once its memory was taken for something else.
//!
//! Each page of a section is written (1), leaves memory, is written again (2), is discarded, leaves memory once
//! more and is read. Memory is left by filling the computer's, so this is for a computer that nobody uses:
//!
//!   older fill [<MiB to leave free>]
//!
//! On one that somebody uses it asks the same of its own pages alone, which are 144 MiB:
//!
//!   older own <minutes>
//!
//! It takes them out of its working set, at the lowest priority that memory has, and waits so many minutes, each of
//! the two times, for Windows to put them away by itself. Windows does not say where a page of a section is that is in
//! no working set, so each is timed as it is touched again: one that takes longer than 99 of 100 did that were in memory
//! for certain was put away. Where memory is plentiful few or none are, and then what is read says nothing.
//!
//! Two cases write again after the pages were discarded, once through the view that discarded them and once through
//! another that kept them: the kernel's memory is written so by the guest processes that have it. A page of those
//! that reads as anything but what was written last has lost a write.
//!
//! What it finds does not make it fail.

#[cfg(windows)]
fn main() {
    probe::main();
}

#[cfg(not(windows))]
fn main() {
    println!("only Windows discards memory this way");
}

#[cfg(windows)]
#[path = "common/leaves.rs"]
mod leaves;

#[cfg(windows)]
mod probe {
    use super::leaves::{fill, in_memory, touches};
    use std::ptr::{null, null_mut};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, DiscardVirtualMemory, MapViewOfFile, SetProcessWorkingSetSizeEx,
        FILE_MAP_WRITE, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, ProcessMemoryPriority, SetProcessInformation,
        MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_VERY_LOW,
    };

    const PAGE: usize = 4096;
    /// Pages of each case.
    const PAGES: usize = 4096;

    /// What is done with the pages of a case between the first time they leave memory and the second.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Case {
        /// Written again, and not discarded: they have to read as that.
        Kept,
        /// Written again and discarded.
        Discarded,
        /// The same, and read at once.
        ReadAtOnce,
        /// The same, and one word of eight is written after.
        PartWritten,
        /// Overwritten with zeros and discarded.
        ZeroedFirst,
        /// Written through another view and discarded through this one, as a guest process writes them.
        OtherView,
        /// Only read after they came back, and discarded.
        OnlyRead,
        /// Discarded, and written after that through the same view: they have to read as that.
        WrittenAfter,
        /// The same, written through another view that had the pages all the while and was told nothing.
        WrittenAfterByOther,
    }

    const CASES: [Case; 9] = [
        Case::Kept,
        Case::Discarded,
        Case::ReadAtOnce,
        Case::PartWritten,
        Case::ZeroedFirst,
        Case::OtherView,
        Case::OnlyRead,
        Case::WrittenAfter,
        Case::WrittenAfterByOther,
    ];

    fn view(section: HANDLE) -> *mut u8 {
        // SAFETY: a new view of the whole section, which is never taken away.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 0) };
        assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
        view.Value.cast()
    }

    /// The first and the last word of each page of the case say what was written last.
    fn write(view: *mut u8, what: u64) {
        for page in 0..PAGES {
            // SAFETY: inside the case's part of the view.
            unsafe {
                let words = view.add(page * PAGE).cast::<u64>();
                words.write_volatile(what);
                words.add(PAGE / 8 - 1).write_volatile(what);
            }
        }
    }

    /// How many pages read as zeros, as the first and as the second time, and as anything else.
    fn read(view: *const u8) -> [usize; 4] {
        let mut found = [0; 4];
        for page in 0..PAGES {
            // SAFETY: as above.
            let words = unsafe {
                let words = view.add(page * PAGE).cast::<u64>();
                [
                    words.read_volatile(),
                    words.add(PAGE / 8 - 1).read_volatile(),
                ]
            };
            found[match words {
                [0, 0] => 0,
                [1, 1] => 1,
                [2, 2] => 2,
                _ => 3,
            }] += 1;
        }
        found
    }

    /// Takes this process's pages out of its working set and has other memory take their place.
    fn leave_memory(leave: u64) {
        // SAFETY: only the working set is emptied.
        unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0) };
        fill(leave);
    }

    /// How this process has its pages leave memory.
    #[derive(Clone, Copy)]
    enum Leaves {
        /// By filling the computer's but for so many bytes.
        Fill(u64),
        /// By waiting for so long.
        Waits(Duration),
    }

    /// Takes every page of this process out of its working set. What was in one stays in memory.
    fn lets_go() {
        // SAFETY: only the working set is emptied.
        unsafe { K32EmptyWorkingSet(GetCurrentProcess()) };
    }

    /// Has the pages leave memory, by which way that is.
    fn leave(how: Leaves) {
        match how {
            Leaves::Fill(leave) => leave_memory(leave),
            Leaves::Waits(long) => {
                lets_go();
                std::thread::sleep(long);
            }
        }
    }

    /// Touches each page of `case`, which begins at `view`, and says how many had left memory.
    fn say_away(case: Case, view: *const u8, most: Duration) {
        let took = touches(view, PAGES);
        let away = took.iter().filter(|&&took| took > most).count();
        println!("{case:?}: {away} of {PAGES} pages took longer than {most:?}, as one in memory does at most");
    }

    pub fn main() {
        let mut words = std::env::args().skip(1);
        let (what, number) = (words.next(), words.next().and_then(|it| it.parse().ok()));
        let how = match (what.as_deref(), number) {
            (Some("fill"), leave) => Leaves::Fill(leave.unwrap_or(256) << 20),
            (Some("own"), Some(minutes)) => Leaves::Waits(Duration::from_secs(minutes * 60)),
            _ => {
                println!("older own <minutes>, or for a computer that nobody uses, whose memory it fills: older fill [<MiB to leave free>]");
                return;
            }
        };
        if let Leaves::Waits(_) = how {
            let lowest = MEMORY_PRIORITY_INFORMATION {
                MemoryPriority: MEMORY_PRIORITY_VERY_LOW,
            };
            // SAFETY: a structure of the size that is said, of this process alone.
            let done = unsafe {
                SetProcessInformation(
                    GetCurrentProcess(),
                    ProcessMemoryPriority,
                    (&raw const lowest).cast(),
                    size_of_val(&lowest) as u32,
                )
            };
            assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
        }
        let len = CASES.len() * PAGES * PAGE;
        // SAFETY: a new section of the paging file.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                0,
                len as u32,
                null_mut::<u16>(),
            )
        };
        assert!(!section.is_null(), "{}", std::io::Error::last_os_error());
        let (one, other) = (view(section), view(section));
        // SAFETY: inside the views.
        let of = |view: *mut u8, at: usize| unsafe { view.add(at * PAGES * PAGE) };
        for at in 0..CASES.len() {
            write(of(one, at), 1);
        }
        lets_go();
        let most = in_memory(of(one, 0), PAGES);
        leave(how);
        for (at, case) in CASES.into_iter().enumerate() {
            let its = of(one, at);
            say_away(case, its, most);
            match case {
                Case::OtherView | Case::WrittenAfterByOther => write(of(other, at), 2),
                Case::ZeroedFirst => write(its, 0),
                Case::OnlyRead => {
                    read(its);
                }
                _ => write(its, 2),
            }
            if case == Case::Kept {
                continue;
            }
            // SAFETY: the case's own pages, whose contents nobody needs.
            let error = unsafe { DiscardVirtualMemory(its.cast(), PAGES * PAGE) };
            assert_eq!(error, 0, "{case:?}");
            match case {
                Case::ReadAtOnce => println!("{case:?}, at once: {}", said(read(its))),
                Case::PartWritten => {
                    for page in (0..PAGES).step_by(8) {
                        // SAFETY: inside the case's pages. A word that nothing else here looks at.
                        unsafe { its.add(page * PAGE + 2048).write_volatile(7) };
                    }
                }
                Case::WrittenAfter => write(its, 2),
                Case::WrittenAfterByOther => write(of(other, at), 2),
                _ => {}
            }
        }
        leave(how);
        for (at, case) in CASES.into_iter().enumerate() {
            say_away(case, of(one, at), most);
            println!("{case:?}: {}", said(read(of(one, at))));
        }
    }

    fn said([zeros, first, second, else_]: [usize; 4]) -> String {
        format!("of {PAGES} pages {zeros} read as zeros, {second} as written last, {first} AS WRITTEN BEFORE THAT, {else_} as something else")
    }
}
