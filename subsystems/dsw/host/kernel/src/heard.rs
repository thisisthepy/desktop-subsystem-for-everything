//! The guest's programs as they come and go, for whoever wants the guest to stand still at one of these moments. The run is
//! told of the kernel's own functions for it, so nothing is asked again and again, and no program is missed that was only
//! there for a moment.

use std::collections::HashSet;
use std::time::Instant;

use dsw_nt::space;
use dsw_nt::start::Ready;
use dsw_nt::symbols::Symbols;
use dsx_memory::Pool;
use dsx_syscall::bare::Standing;

use crate::programs::{self, status, Program};
use crate::stopped::function;

/// The kernel's functions that are heard of: a thread is put into a program, somebody wants a program to end, and one
/// is ended by somebody else.
const COMES: &str = "PspInsertThread";
const ASKS: &str = "NtTerminateProcess";
const ENDS: &str = "PspTerminateProcess";

/// The most letters that the kernel keeps of a program's name.
const LETTERS: usize = 14;

/// When it stands still.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Until {
    /// As a program of this name comes for that many times.
    pub comes: Option<(String, u32)>,
    /// Before the first one of this name ends.
    pub ends: Option<String>,
}

impl Until {
    pub fn is_never(&self) -> bool {
        self.comes.is_none() && self.ends.is_none()
    }

    /// `<program>[:<time>]`, as it is typed.
    pub fn comes(said: &str) -> Option<(String, u32)> {
        let (name, time) = said.rsplit_once(':').unwrap_or((said, "1"));
        let time = time.parse().ok().filter(|time| *time > 0)?;
        Some((name.to_owned(), time))
    }
}

/// Whether the kernel calls a program `kept` that is called `wanted`.
fn is_it(wanted: &str, kept: &str) -> bool {
    let wanted: String = wanted.chars().take(LETTERS).collect();
    wanted.eq_ignore_ascii_case(kept)
}

pub struct Heard<'a> {
    until: &'a Until,
    ready: &'a Ready,
    symbols: &'a [u8],
    memory: &'a Pool,
    /// Where each function is, with its name.
    places: Vec<(u64, &'static str)>,
    /// Where a thread has its program.
    of: u64,
    /// Where the kernel has each program that came and is still there, with its number: a new one may be put where one was
    /// that ended.
    seen: HashSet<(u64, u64)>,
    came: u32,
    begun: Instant,
}

impl<'a> Heard<'a> {
    pub fn new(
        until: &'a Until,
        ready: &'a Ready,
        symbols: &'a [u8],
        memory: &'a Pool,
    ) -> dsw_nt::Result<Heard<'a>> {
        let place = |name: &'static str| {
            let at = function(ready, symbols, name);
            let at = at.ok_or_else(|| format!("the kernel has no function {name}"))?;
            Ok((at, name))
        };
        let places: dsw_nt::Result<_> = [COMES, ASKS, ENDS].into_iter().map(place).collect();
        let of = Symbols::read(symbols)?
            .layout("_KTHREAD")?
            .field("Process")?;
        Ok(Heard {
            until,
            ready,
            symbols,
            memory,
            places: places?,
            of: of as u64,
            seen: HashSet::new(),
            came: 0,
            begun: Instant::now(),
        })
    }

    /// The addresses that the run is to tell of.
    pub fn addresses(&self) -> Vec<u64> {
        self.places.iter().map(|(at, _)| *at).collect()
    }

    /// Hears that the kernel is at one of them, and says whether the guest goes on.
    pub fn at(&mut self, standing: &Standing) -> bool {
        let place = self.places.iter().find(|(at, _)| *at == standing.at);
        let Some((_, name)) = place else {
            return true;
        };
        let all = programs::all(self.ready, self.symbols, self.memory, standing.tables);
        let all = all.unwrap_or_default();
        let after = self.begun.elapsed().as_secs_f32();
        let [first, second, third, _] = standing.given;
        match *name {
            COMES => {
                let read = |at| space::read(self.memory, standing.tables, at);
                let of = read(first.wrapping_add(self.of));
                let one = all.iter().find(|one| Some(one.at) == of);
                let is_new = |one: &&Program| is_new(&mut self.seen, &all, one);
                let Some(one) = one.filter(is_new) else {
                    return true;
                };
                let starter = named(&all, one.starter);
                println!(
                    "{after:.1} s: {} comes, number {}, started by {starter}",
                    one.name, one.number
                );
                let Some((wanted, time)) = &self.until.comes else {
                    return true;
                };
                self.came += u32::from(is_it(wanted, &one.name));
                !(is_it(wanted, &one.name) && self.came == *time)
            }
            ASKS => {
                // Which one it means, for the numbers that are no handle: the one that asks.
                const ITSELF: [u64; 2] = [0, u64::MAX];
                let who = programs::of_tables(&all, standing.tables);
                let is_itself = ITSELF.contains(&first);
                let whom = match is_itself {
                    true => "itself".to_owned(),
                    false => format!("another one, which it knows as {first:#x}"),
                };
                println!(
                    "{after:.1} s: {} wants to end {whom}, with {}",
                    who.map_or("somebody".to_owned(), called),
                    status(second as u32)
                );
                !(is_itself && who.is_some_and(|who| self.is_wanted(who)))
            }
            _ => {
                let Some(one) = all.iter().find(|one| one.at == first) else {
                    return true;
                };
                let who = programs::of_tables(&all, standing.tables);
                println!(
                    "{after:.1} s: {} is ended by {}, with {}",
                    called(one),
                    who.map_or("somebody".to_owned(), called),
                    status(third as u32)
                );
                !self.is_wanted(one)
            }
        }
    }

    fn is_wanted(&self, one: &Program) -> bool {
        let wanted = self.until.ends.as_deref();
        wanted.is_some_and(|wanted| is_it(wanted, &one.name))
    }
}

/// Whether `one` was not `seen` yet, which it is from now on. What is not in `all` any more is forgotten.
fn is_new(seen: &mut HashSet<(u64, u64)>, all: &[Program], one: &Program) -> bool {
    seen.retain(|(at, number)| (all.iter()).any(|one| (one.at, one.number) == (*at, *number)));
    seen.insert((one.at, one.number))
}

fn called(one: &Program) -> String {
    format!("{} (number {})", one.name, one.number)
}

/// The program with this number, or only the number.
fn named(all: &[Program], number: u64) -> String {
    let one = all.iter().find(|one| one.number == number);
    one.map_or(format!("{number}, which is gone"), called)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr1_a_program_is_waited_for_by_its_name_and_how_often_it_came() {
        assert_eq!(Until::comes("a.exe"), Some(("a.exe".to_owned(), 1)));
        assert_eq!(Until::comes("a.exe:3"), Some(("a.exe".to_owned(), 3)));
        assert_eq!(
            (Until::comes("a.exe:0"), Until::comes("a.exe:b")),
            (None, None)
        );
        // The kernel keeps no more than its first letters.
        assert!(is_it("fontdrvhost.exe", "fontdrvhost.ex"));
        assert!(is_it("CSRSS.exe", "csrss.exe") && !is_it("smss.exe", "csrss.exe"));
        assert!(Until::default().is_never());
    }

    #[test]
    fn w_fr1_a_program_that_is_put_where_another_one_ended_is_new() {
        let one = |at, number| {
            let mut one = Program::default();
            (one.at, one.number) = (at, number);
            one
        };
        let mut seen = HashSet::new();
        let mut comes = |all: &[Program], one: &Program| is_new(&mut seen, all, one);
        assert!(comes(&[one(1, 10)], &one(1, 10)));
        assert!(!comes(&[one(1, 10)], &one(1, 10)));
        let all = [one(1, 12), one(2, 11)];
        assert!(comes(&all, &all[0]) && comes(&all, &all[1]) && !comes(&all, &all[0]));
        // Its number may be that of the first again.
        assert!(comes(&[one(1, 10)], &one(1, 10)));
    }
}
