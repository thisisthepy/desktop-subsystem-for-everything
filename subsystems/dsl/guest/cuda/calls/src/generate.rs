//! Reads a definition of calls and writes both sides of them.
//!
//! A definition is lines; one that begins with `#` is a comment:
//!
//! ```text
//! errors unsupported=801 handle=400 lost=46
//! handle CUstream 1 2                     a kind of handle, and values that are always one
//! value CUdevice i32                      a type that is a number
//! struct CUuuid 16                        a type that is bytes
//! struct CUmemMap 24 CUstream@0 0@16      one with a handle in it, and a word that must be 0
//! struct CUDA_RESOURCE_DESC 144 checked   the host looks into it before it is used
//! call cuEventQuery sync (hEvent: CUevent)
//! call cuEventRecord+ptsz async (hEvent: CUevent, hStream: CUstream)
//! struct nvmlTemperature_t 12 sized       one that begins with a version, which says its size
//! guest nvmlErrorString (result: i32) -> text
//! guest cudnnGetVersion () -> size
//! guest cuGetExportTable (table: ptr, id: ptr)
//! bent cuMemFree_v2 sync forget (dptr: CUdeviceptr)
//! host borrow sync (address: u64)
//! absent cuGLInit cuGLCtxCreate
//! in13 cudaMemAdvise=cudaMemAdvise_v2      the name a function has in CUDA 13
//! ```
//!
//! - `call`: the guest exports it and the host's library is called with what came;
//! - `guest`: the guest exports it, and the library itself has its code (`own`);
//! - `bent`: as `guest`, and that code has the plain call as well (`wire`);
//! - `host`: the guest's own code uses it (`wire`), and the host's side has its code (`own`);
//! - `library`: a function of the host's library that only the host's side calls. No program does;
//! - `absent`: the host is never asked. The guest exports it, and it says that it is not
//!   supported.
//!
//! `in13` says which functions have another name in the libraries of CUDA 13, which dropped older
//! functions and gave the newer ones their names. The library for programs made with it exports them by
//! those ([`Table::guest_in13`]), and the host finds them by those ([`Table::host`]'s `in13`). Everything
//! else is the same, the numbers of the calls too. A function that there is only there has a name here
//! that ends with `_in13`.
//!
//! `+ptsz` or `+ptds` after a name says that the function exists with that ending as well, which
//! is for callers whose default stream is their thread's own. The guest's own code is told by one
//! more argument. An `async` call returns once it is written. `forget` before the arguments says that what the
//! guest remembers of the device's memory and of its context may be wrong after the call, and
//! `forget_all` that what it remembers of functions may be, too.
//!
//! An argument is a value of its type, or one of: `out T`, `in T` (a pointer to one), `io T` (one
//! that is read and written), `out T[n]`, `in T[n]` (as many as argument `n` says, or `n-1`),
//! `out T[*n]` (as many as what `n` points at says before the call), `text` (a string), `drop T`
//! (a handle that is none after the call), `device` (an address CUDA knows), `lent[n]` (an address
//! of memory the guest lent, for `n` bytes), `scalar T`, `scalar out T`, `scalar io T`, each also
//! `T[5]` or `of <argument>`, whose kind is that `cudaDataType` (numbers of the program's, or the address of ones of the device's, as the guest's own code
//! says of the first argument: `on_device`), `beside[n]` (room on the host that
//! the function wants for the call alone: made there), `number` (one of the program's, whose kind only the
//! library knows), `described` (what the guest's own code has of it goes over: `described`, and
//! the host's side makes the library's own of it for the call: `state.<library>_made`) and `ptr` (an address that means nothing to this
//! table).
//!
//! NVIDIA's other libraries stand on the driver's: their calls go through the same rings, so that
//! what a program does with both stays in order, and streams, events and memory are the same ones.
//! Such a definition is read as more of the driver's ([`Table::joined`]). It uses what that says of
//! types, and says only what is its own.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// How many numbers the calls of one library have ([`Table::joined`]).
pub const EACH: u32 = 1 << 16;

/// Numbers below this one are not functions ([`PART`], [`MORE`], [`PRINTED`]).
pub const FIRST: u32 = 3;
/// The beginning of arguments that are longer than a call may be.
pub const PART: u32 = 0;
/// More of an answer that is longer than there is room for: the argument is where it goes on.
pub const MORE: u32 = 1;
/// What the driver printed since it was asked the last time, as the program's kernels had it do:
/// the argument is [`OUTPUT`] or [`ERRORS`].
pub const PRINTED: u32 = 2;

/// An answer's result, whose lower half is the function's, says with these that there is something
/// for the program's standard output, or for its standard error.
pub const OUTPUT: u64 = 1 << 32;
pub const ERRORS: u64 = 1 << 33;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Whose {
    Call,
    Guest,
    Bent,
    Host,
    Library,
}

impl Whose {
    fn is_exported(self) -> bool {
        !matches!(self, Self::Host | Self::Library)
    }

    /// Whether the guest's side asks the host's for it.
    fn has_number(self) -> bool {
        !matches!(self, Self::Guest | Self::Library)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Type {
    Handle(String),
    Value(String),
    Struct {
        name: String,
        size: usize,
        checked: bool,
        /// Whether its first word says its size, which may not be more than the size here.
        sized: bool,
        /// Which handle is where, or no name for a word that must be 0.
        words: Vec<(String, usize)>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Count {
    One,
    /// The argument that says it, and how many fewer it is.
    Argument(usize, usize),
    /// The argument that points at it.
    Pointed(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Way {
    Value(Type),
    Drop(String),
    /// Whether what it holds before is read, too.
    Out(Type, Count, bool),
    In(Type, Count),
    Text,
    Address,
    Device,
    Lent(usize),
    /// How many, and whether they are read and written.
    Scalar(Type, usize, [bool; 2]),
    /// One number of the kind that an argument says.
    Typed(usize, [bool; 2]),
    /// Room of as many bytes as an argument says.
    Beside(usize),
    Number,
    Described,
}

#[derive(Clone, Debug)]
struct Function {
    name: String,
    whose: Whose,
    waits: bool,
    /// 1 for `forget`, 2 for `forget_all`.
    forget: u32,
    arguments: Vec<(String, Way)>,
    /// Whether it is the one for a thread's own default stream, for a function that has one.
    own_stream: Option<bool>,
    /// What it returns.
    returns: &'static str,
}

#[derive(Clone, Default)]
struct Struct {
    size: usize,
    checked: bool,
    sized: bool,
    words: Vec<(String, usize)>,
}

/// A definition.
pub struct Table {
    errors: BTreeMap<String, i32>,
    handles: BTreeMap<String, Vec<u64>>,
    values: BTreeMap<String, String>,
    structs: BTreeMap<String, Struct>,
    functions: Vec<Function>,
    absent: BTreeSet<String>,
    /// The names of functions in CUDA 13, by those here.
    in13: BTreeMap<String, String>,
    hash: u64,
    /// For a library that stands on the driver's: how the host's side has its functions, and what
    /// its calls are numbered from.
    joined: Option<(&'static str, u32)>,
}

const NUMBERS: [&str; 9] = [
    "u8", "u16", "u32", "u64", "usize", "i32", "i64", "f32", "f64",
];

fn size_of_number(name: &str) -> usize {
    match name {
        "u8" => 1,
        "u16" => 2,
        "u32" | "i32" | "f32" => 4,
        _ => 8,
    }
}

impl Type {
    fn size(&self) -> usize {
        match self {
            Self::Handle(_) => 8,
            Self::Value(number) => size_of_number(number),
            Self::Struct { size, .. } => *size,
        }
    }

    fn rust(&self) -> String {
        match self {
            Self::Handle(_) => "u64".to_owned(),
            Self::Value(number) => number.clone(),
            // By value: eight bytes go in a register of their own on both systems.
            Self::Struct { size: 8, .. } => "u64".to_owned(),
            Self::Struct { size, .. } => format!("Bytes<{size}>"),
        }
    }
}

impl Type {
    /// Writes what looks into each of the elements at `a` before the library sees them.
    fn checks(&self, a: &str, out: &mut String) {
        let Self::Struct {
            name,
            size,
            checked,
            sized,
            words,
        } = self
        else {
            return;
        };
        if !checked && !sized && words.is_empty() {
            return;
        }
        let _ = writeln!(
            out,
            "for one in {a}.bytes_mut().unwrap_or_default().chunks_exact_mut({size}) {{"
        );
        if *sized {
            let _ = writeln!(
                out,
                "if word_at(one, 0) as usize & 0xff_ffff > {size} {{ return Ok(VERSION); }}"
            );
        }
        for (kind, at) in words {
            let _ = if kind.is_empty() {
                writeln!(
                    out,
                    "if word_at(one, {at}) != 0 {{ return Ok(UNSUPPORTED); }}"
                )
            } else {
                writeln!(
                    out,
                    "if !state.has(Kind::{kind}, word_at(one, {at})) {{ return Ok(HANDLE); }}"
                )
            };
        }
        if *checked {
            let _ = writeln!(
                out,
                "if let Err(error) = checks::{name}(state, one) {{ return Ok(error); }}"
            );
        }
        out.push_str("}\n");
    }
}

impl Way {
    fn rust(&self) -> String {
        match self {
            Self::Value(kind) => kind.rust(),
            Self::Drop(_) | Self::Address | Self::Device | Self::Lent(_) | Self::Described => {
                "u64".to_owned()
            }
            Self::Out(..)
            | Self::Scalar(_, _, [_, true])
            | Self::Typed(_, [_, true])
            | Self::Beside(_) => "*mut u8".to_owned(),
            Self::In(..) | Self::Text | Self::Scalar(..) | Self::Typed(..) | Self::Number => {
                "*const u8".to_owned()
            }
        }
    }
}

impl Table {
    /// Reads a definition. The error says which line is wrong and how.
    pub fn parse(text: &str) -> Result<Self, String> {
        Self::empty().read(text)
    }

    /// Reads the definition of a library that stands on the driver's, whose own is this. The calls
    /// of each such library have numbers of their own, by its `place` (from 1). The host's side has
    /// its functions as `state.<name>()`.
    pub fn joined(&self, name: &'static str, place: u32, text: &str) -> Result<Self, String> {
        Self {
            errors: self.errors.clone(),
            handles: self.handles.clone(),
            values: self.values.clone(),
            structs: self.structs.clone(),
            hash: self.hash,
            joined: Some((name, place * EACH)),
            ..Self::empty()
        }
        .read(text)
    }

    fn empty() -> Self {
        Self {
            errors: BTreeMap::new(),
            handles: BTreeMap::new(),
            values: BTreeMap::new(),
            structs: BTreeMap::new(),
            functions: Vec::new(),
            absent: BTreeSet::new(),
            in13: BTreeMap::new(),
            // FNV-1a, over the definition without its comments and empty lines.
            hash: 0xcbf2_9ce4_8422_2325,
            joined: None,
        }
    }

    fn read(mut self, text: &str) -> Result<Self, String> {
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            for byte in line.bytes().chain(*b"\n") {
                self.hash = (self.hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
            self.line(line)
                .map_err(|error| format!("line {}: {error}: {line}", number + 1))?;
        }
        Ok(self)
    }

    fn line(&mut self, line: &str) -> Result<(), String> {
        let (what, rest) = line.split_once(' ').ok_or("nothing is said")?;
        let words = || rest.split_whitespace();
        let number = |word: &str| word.parse::<u64>().map_err(|_| "no number".to_owned());
        match what {
            "errors" => {
                for word in words() {
                    let (name, value) = word.split_once('=').ok_or("no value")?;
                    self.errors.insert(name.into(), number(value)? as i32);
                }
            }
            "handle" => {
                let name = words().next().ok_or("no name")?;
                let always = words().skip(1).map(number).collect::<Result<_, _>>()?;
                self.handles.insert(name.into(), always);
            }
            "value" => {
                let (name, kind) = rest.split_once(' ').ok_or("no type")?;
                if !NUMBERS.contains(&kind) {
                    return Err("no number's type".into());
                }
                self.values.insert(name.into(), kind.into());
            }
            "struct" => {
                let mut words = words();
                let name = words.next().ok_or("no name")?;
                let mut this = Struct {
                    size: number(words.next().ok_or("no size")?)? as usize,
                    ..Struct::default()
                };
                for word in words {
                    if word == "checked" || word == "sized" {
                        this.checked |= word == "checked";
                        this.sized |= word == "sized";
                        continue;
                    }
                    let (kind, at) = word.split_once('@').ok_or("no place")?;
                    if kind != "0" && !self.handles.contains_key(kind) {
                        return Err(format!("{kind} is no handle"));
                    }
                    let at = number(at)? as usize;
                    if at + 8 > this.size {
                        return Err(format!("{word} is outside"));
                    }
                    this.words.push((kind.trim_matches('0').to_owned(), at));
                }
                self.structs.insert(name.into(), this);
            }
            "absent" => self.absent.extend(words().map(str::to_owned)),
            "in13" => {
                for word in words() {
                    let (there, here) = word.split_once('=').ok_or("no other name")?;
                    if !self.functions.iter().any(|f| f.name == here) {
                        return Err(format!("{here} is no function"));
                    }
                    self.in13.insert(here.into(), there.into());
                }
            }
            "call" => self.function(Whose::Call, rest)?,
            "bent" => self.function(Whose::Bent, rest)?,
            "guest" => self.function(Whose::Guest, rest)?,
            "host" => self.function(Whose::Host, rest)?,
            "library" => self.function(Whose::Library, rest)?,
            _ => return Err("not known".into()),
        }
        Ok(())
    }

    fn function(&mut self, whose: Whose, rest: &str) -> Result<(), String> {
        let (head, arguments) = rest.split_once('(').ok_or("no arguments")?;
        let (arguments, returns) = match arguments.split_once(" -> ") {
            Some((arguments, "text")) => (arguments, "*const u8"),
            Some((arguments, "size")) => (arguments, "usize"),
            Some((_, other)) => return Err(format!("nothing returns {other}")),
            None => (arguments, "i32"),
        };
        let arguments = arguments.strip_suffix(')').ok_or("no end")?;
        let mut head = head.split_whitespace();
        let names = head.next().ok_or("no name")?;
        let (mut waits, mut forget, mut told) =
            (true, 0, matches!(whose, Whose::Guest | Whose::Library));
        for word in head {
            match word {
                "sync" => told = true,
                "async" => (told, waits) = (true, false),
                "forget" => forget = 1,
                "forget_all" => forget = 2,
                _ => return Err(format!("{word} is not known")),
            }
        }
        if !told {
            return Err("sync or async".into());
        }
        let given: Vec<(&str, &str)> = arguments
            .split(',')
            .map(str::trim)
            .filter(|argument| !argument.is_empty())
            .map(|argument| argument.split_once(':').ok_or("no type"))
            .collect::<Result<_, _>>()?;
        let place = |name: &str| given.iter().position(|(other, _)| *other == name);
        let mut parsed = Vec::new();
        for (name, way) in &given {
            parsed.push(((*name).to_owned(), self.way(way.trim(), &place)?));
        }
        let gives = |way: &Way| {
            matches!(
                way,
                Way::Out(..)
                    | Way::Drop(_)
                    | Way::Scalar(_, _, [_, true])
                    | Way::Typed(_, [_, true])
            )
        };
        if !waits && parsed.iter().any(|(_, way)| gives(way)) {
            return Err("a call that does not wait gives nothing back".into());
        }
        let named = match names.split_once('+') {
            None => vec![(names.to_owned(), None)],
            Some((name, end)) => vec![
                (name.to_owned(), Some(false)),
                (format!("{name}_{end}"), Some(true)),
            ],
        };
        for (name, own_stream) in named {
            if self.knows(&name) {
                return Err(format!("{name} was there already"));
            }
            self.functions.push(Function {
                name,
                whose,
                waits,
                forget,
                arguments: parsed.clone(),
                own_stream,
                returns,
            });
        }
        Ok(())
    }

    fn way(&self, way: &str, place: &dyn Fn(&str) -> Option<usize>) -> Result<Way, String> {
        let (word, rest) = way.split_once(' ').unwrap_or((way, ""));
        Ok(match word {
            "text" => Way::Text,
            "ptr" => Way::Address,
            "number" => Way::Number,
            "described" => Way::Described,
            "device" => Way::Device,
            _ if way.starts_with("beside[") => {
                let count = way[7..].strip_suffix(']').ok_or("no end")?;
                Way::Beside(place(count).ok_or(format!("{count} is no argument"))?)
            }
            _ if way.starts_with("lent[") => {
                let count = way[5..].strip_suffix(']').ok_or("no end")?;
                Way::Lent(place(count).ok_or(format!("{count} is no argument"))?)
            }
            "scalar" => {
                let of = |rest: &str, ways| {
                    let kind = rest.strip_prefix("of ")?;
                    Some(place(kind).map(|kind| Way::Typed(kind, ways)))
                };
                let typed = of(rest, [true, false]);
                let typed = typed.or_else(|| of(rest.strip_prefix("out ")?, [false, true]));
                if let Some(typed) = typed {
                    return typed.ok_or(format!("{rest} is no argument"));
                }
                let (ways, rest) = match rest.split_once(' ') {
                    None => ([true, false], rest),
                    Some(("out", rest)) => ([false, true], rest),
                    Some(("io", rest)) => ([true, true], rest),
                    Some((other, _)) => return Err(format!("{other} is not known")),
                };
                let (kind, count) = match rest.strip_suffix(']').and_then(|r| r.split_once('[')) {
                    None => (rest, 1),
                    Some((kind, count)) => (kind, count.parse().map_err(|_| "no number")?),
                };
                Way::Scalar(self.kind(kind)?, count, ways)
            }
            "drop" if self.handles.contains_key(rest) => Way::Drop(rest.into()),
            "in" | "out" | "io" => {
                let (kind, count) = match rest.strip_suffix(']').and_then(|r| r.split_once('[')) {
                    None => (rest, Count::One),
                    Some((kind, count)) => {
                        let (name, pointed) = match count.strip_prefix('*') {
                            Some(name) => (name, true),
                            None => (count, false),
                        };
                        let (name, fewer) = match name.split_once('-') {
                            Some((name, fewer)) => (name, fewer.parse().map_err(|_| "no number")?),
                            None => (name, 0),
                        };
                        let at = place(name).ok_or(format!("{name} is no argument"))?;
                        let count = if pointed {
                            Count::Pointed(at)
                        } else {
                            Count::Argument(at, fewer)
                        };
                        (kind, count)
                    }
                };
                let kind = self.kind(kind)?;
                if word == "in" {
                    Way::In(kind, count)
                } else {
                    Way::Out(kind, count, word == "io")
                }
            }
            _ => Way::Value(self.kind(way)?),
        })
    }

    fn kind(&self, name: &str) -> Result<Type, String> {
        if self.handles.contains_key(name) {
            Ok(Type::Handle(name.into()))
        } else if let Some(number) = self.values.get(name) {
            Ok(Type::Value(number.clone()))
        } else if let Some(told) = self.structs.get(name) {
            Ok(Type::Struct {
                name: name.into(),
                size: told.size,
                checked: told.checked,
                sized: told.sized,
                words: told.words.clone(),
            })
        } else if NUMBERS.contains(&name) {
            Ok(Type::Value(name.into()))
        } else {
            Err(format!("{name} is no type"))
        }
    }

    /// Whether the definition says anything of a function.
    pub fn knows(&self, name: &str) -> bool {
        self.absent.contains(name) || self.functions.iter().any(|f| f.name == name)
    }

    /// Whether the guest's library exports it.
    pub fn exports(&self, name: &str) -> bool {
        self.absent.contains(name)
            || (self.functions.iter()).any(|f| f.name == name && f.whose.is_exported())
    }

    /// What tells one definition from another.
    pub fn hash(&self) -> u64 {
        self.hash
    }

    fn numbered(&self) -> impl Iterator<Item = (u32, &Function)> {
        let from = self.joined.map_or(0, |(_, from)| from);
        (from + FIRST..).zip(self.functions.iter().filter(|f| f.whose.has_number()))
    }

    fn constants(&self, out: &mut String) {
        let _ = writeln!(out, "pub const HASH: u64 = {:#x};", self.hash);
        for (name, value) in &self.errors {
            let _ = writeln!(out, "pub const {}: i32 = {value};", name.to_uppercase());
        }
    }

    /// The guest's side: the exported functions, `wire` with a function for each number, and
    /// `EXPORTS`, their names, addresses and numbers, which is 0 for one the host has no part in.
    /// The code around it has `LINES` (the lines to the host), `Export`,
    /// `Bytes`, `told` and `own`.
    pub fn guest(&self) -> String {
        self.guest_by(&BTreeMap::new())
    }

    /// [`Table::guest`] for programs made with CUDA 13.
    pub fn guest_in13(&self) -> String {
        self.guest_by(&self.in13)
    }

    /// The guest's side with these other names. A function whose own name is another's now has none.
    fn guest_by(&self, names: &BTreeMap<String, String>) -> String {
        let named = |name: &str| names.get(name).cloned().unwrap_or(name.to_owned());
        let taken: BTreeSet<&str> = names.values().map(String::as_str).collect();
        // One that is only for CUDA 13 says so in its name here.
        let kept = |name: &str| {
            names.contains_key(name) || !(taken.contains(name) || name.ends_with("_in13"))
        };
        let exported = || {
            let exported = self.functions.iter().filter(|f| f.whose.is_exported());
            exported.filter(|f| kept(&f.name))
        };
        let absent = || {
            self.absent
                .iter()
                .filter(|name| !taken.contains(name.as_str()))
        };
        let mut out = String::from("// Made from the definition of the calls.\n");
        self.constants(&mut out);
        for function in exported() {
            let module = match function.whose {
                Whose::Guest | Whose::Bent => "own",
                _ => "wire",
            };
            let _ = writeln!(
                out,
                "#[export_name = \"{there}\"]\npub unsafe extern \"C\" fn {name}({typed}) -> \
                 {returned} {{ {module}::{inner}({given}) }}",
                there = named(&function.name),
                name = function.name,
                // This library's own code has one function for both default streams.
                inner = match (module, function.own_stream) {
                    ("own", Some(true)) => &function.name[..function.name.len() - "_ptsz".len()],
                    _ => &function.name,
                },
                typed = function.typed(),
                returned = function.returns,
                given = match (module, function.own_stream) {
                    ("own", Some(own)) => format!("{}, {own}", function.given()),
                    _ => function.given(),
                },
            );
        }
        for name in absent() {
            let _ = writeln!(
                out,
                "#[no_mangle]\npub extern \"C\" fn {name}() -> i32 {{ \
                 LINES.unsupported(\"{name}\") }}"
            );
        }
        out.push_str("pub static EXPORTS: &[(&str, Export, u32)] = &[\n");
        let numbers: BTreeMap<_, _> = self
            .numbered()
            .map(|(number, function)| (function.name.as_str(), number))
            .collect();
        let functions = exported().map(|f| f.name.as_str());
        for name in functions.chain(absent().map(String::as_str)) {
            let number = numbers.get(name).unwrap_or(&0);
            let _ = writeln!(
                out,
                "(\"{}\", Export({name} as *const ()), {number}),",
                named(name)
            );
        }
        out.push_str("];\npub mod wire {\nuse super::*;\n");
        for (number, function) in self.numbered() {
            // For the guest's own code, which has to know some of them from the others.
            if function.whose == Whose::Host {
                let name = function.name.to_uppercase();
                let _ = writeln!(out, "pub const {name}: u32 = {number};");
            }
            function.guest(number, &mut out);
        }
        out.push_str("}\n");
        out
    }

    /// The host's side: `Kind` of handles, `Api` with the library's functions, and `run`, which
    /// does one call. The code around it has `State`, `Bytes`, `word_at`, `own` and `checks`.
    /// A `State` says which handles there are (`has`, `made` with what they belong to, `dropped`),
    /// which addresses are the device's or lent, and hears of what the library gave (`gave`).
    pub fn host(&self) -> String {
        let mut out = String::from("// Made from the definition of the calls.\n");
        self.constants(&mut out);
        // A library that stands on the driver's has the driver's kinds.
        if self.joined.is_none() {
            out.push_str("#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\npub enum Kind {\n");
            for name in self.handles.keys() {
                let _ = writeln!(out, "{name},");
            }
            out.push_str("}\nimpl Kind {\npub fn always(self) -> &'static [u64] {\nmatch self {\n");
            for (name, always) in &self.handles {
                let _ = writeln!(out, "Self::{name} => &{always:?},");
            }
            out.push_str("}\n}\n}\n");
        }
        out.push_str("#[derive(Default)]\npub struct Api {\n");
        let library = |f: &&Function| f.whose != Whose::Host;
        let calls = || self.functions.iter().filter(library);
        for function in calls() {
            let types: Vec<_> = function.arguments.iter().map(|(_, w)| w.rust()).collect();
            let _ = writeln!(
                out,
                "pub {}: Option<unsafe extern \"C\" fn({}) -> {}>,",
                function.name,
                types.join(", "),
                function.returns
            );
        }
        out.push_str(
            "}\nimpl Api {\n/// # Safety\n///\n/// `find` gives the library's function of that \
             name, or null.\npub unsafe fn load(find: &mut dyn FnMut(&'static str) -> *const ()) \
             -> Self {\nSelf {\n",
        );
        for function in calls() {
            let name = &function.name;
            let _ = writeln!(out, "{name}: std::mem::transmute(find(\"{name}\")),");
        }
        out.push_str("}\n}\npub fn has(&self, name: &str) -> bool {\nmatch name {\n");
        for function in calls() {
            let name = &function.name;
            let _ = writeln!(out, "\"{name}\" => self.{name}.is_some(),");
        }
        out.push_str(
            "_ => false,\n}\n}\n}\npub fn name(call: u32) -> &'static str {\nmatch call {\n",
        );
        for (number, function) in self.numbered() {
            let _ = writeln!(out, "{number} => \"{}\",", function.name);
        }
        out.push_str(
            "_ => \"\",\n}\n}\n/// The name of a function in the library of CUDA 13.\npub fn \
             in13(name: &'static str) -> &'static str {\nmatch name {\n",
        );
        for (here, there) in &self.in13 {
            let _ = writeln!(out, "\"{here}\" => \"{there}\",");
        }
        out.push_str("_ => name,\n}\n}\n");
        out.push_str(
            "/// # Safety\n///\n/// What `state` was told of the library's \
             functions is true.\npub unsafe fn run(state: &mut State, call: u32, from: &mut \
             Reader<'_>, to: &mut Writer) -> Result<i32, Malformed> {\nmatch call {\n",
        );
        let library = match self.joined {
            Some((name, _)) => format!("{name}()"),
            None => "api".to_owned(),
        };
        for (number, function) in self.numbered() {
            function.host(number, &library, &mut out);
        }
        out.push_str("_ => Err(Malformed),\n}\n}\n");
        out
    }
}

impl Function {
    fn typed(&self) -> String {
        let typed = (self.arguments.iter()).map(|(name, way)| format!("{name}: {}", way.rust()));
        typed.collect::<Vec<_>>().join(", ")
    }

    fn given(&self) -> String {
        let names = self.arguments.iter().map(|(name, _)| name.as_str());
        names.collect::<Vec<_>>().join(", ")
    }

    fn has_scalars(&self) -> bool {
        let scalar = |(_, way): &(String, Way)| matches!(way, Way::Scalar(..) | Way::Typed(..));
        self.arguments.iter().any(scalar)
    }

    /// How many elements, as the guest's code says it.
    fn count(&self, count: &Count) -> String {
        match count {
            Count::One => "1".into(),
            Count::Argument(at, fewer) => {
                format!(
                    "({} as usize).saturating_sub({fewer})",
                    self.arguments[*at].0
                )
            }
            Count::Pointed(at) => {
                let (name, way) = &self.arguments[*at];
                let kind = match way {
                    Way::Out(kind, ..) | Way::In(kind, _) => kind.rust(),
                    _ => "u64".into(),
                };
                format!("told({name}.cast::<{kind}>()) as usize")
            }
        }
    }

    fn guest(&self, number: u32, out: &mut String) {
        let _ = writeln!(
            out,
            "pub unsafe fn {}({}) -> i32 {{",
            self.name,
            self.typed()
        );
        // The counts are read before the call may change them.
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            if let Way::Out(_, count, _) | Way::In(_, count) = way {
                let _ = writeln!(out, "let count{at} = {};", self.count(count));
            }
        }
        if self.has_scalars() {
            let first = &self.arguments[0].0;
            let _ = writeln!(out, "let there = on_device({first});");
        }
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            if let Way::Typed(kind, _) = way {
                // One that the device has goes over as its address, whatever its kind.
                let _ = writeln!(
                    out,
                    "let size{at} = match dsl_cuda_calls::sizes::of_data({kind} as u32) {{\n\
                     Some(size) => size,\nNone if there => 0,\n\
                     None => return LINES.unsupported(\"a kind of numbers in {name}\"),\n}};",
                    kind = self.arguments[*kind].0,
                    name = self.name,
                );
            }
        }
        let _ = writeln!(
            out,
            "LINES.call({number}, {}, {}, &mut |to_host: &mut Writer| {{",
            self.waits, self.forget
        );
        for (at, (name, way)) in self.arguments.iter().enumerate() {
            let _ = match way {
                Way::Value(Type::Value(number)) if number.starts_with('f') => {
                    writeln!(out, "to_host.word({name}.to_bits() as u64);")
                }
                Way::Value(Type::Struct { size, .. }) if *size != 8 => {
                    writeln!(out, "to_host.put(&{name}.0);")
                }
                Way::Value(_) | Way::Drop(_) | Way::Address | Way::Device | Way::Lent(_) => {
                    writeln!(out, "to_host.word({name} as u64);")
                }
                Way::Out(kind, ..) | Way::In(kind, _) => {
                    writeln!(out, "to_host.pointed({name}, count{at}, {});", kind.size())
                }
                Way::Text => writeln!(out, "to_host.text({name});"),
                Way::Typed(..) => writeln!(out, "to_host.typed({name}, there, size{at});"),
                Way::Beside(_) => {
                    // Whether the program gave any, as the function would see it.
                    writeln!(out, "to_host.word(u64::from(!{name}.is_null()));")
                }
                Way::Number => writeln!(out, "to_host.number({name});"),
                Way::Described => writeln!(out, "to_host.sized(&described({name}));"),
                Way::Scalar(kind, count, _) => {
                    writeln!(
                        out,
                        "to_host.scalar({name}, there, {});",
                        kind.size() * count
                    )
                }
            };
        }
        out.push_str("let _ = to_host;\n}, &mut |from_host: &mut Reader<'_>| {\n");
        for (at, (name, way)) in self.arguments.iter().enumerate() {
            let _ = match way {
                Way::Out(kind, ..) => {
                    writeln!(out, "from_host.give({name}, count{at}, {})?;", kind.size())
                }
                Way::Typed(_, [_, true]) => {
                    writeln!(out, "if !there {{ from_host.give({name}, 1, size{at})?; }}")
                }
                Way::Scalar(kind, count, [_, true]) => {
                    let size = kind.size() * count;
                    writeln!(out, "if !there {{ from_host.give({name}, 1, {size})?; }}")
                }
                _ => Ok(()),
            };
        }
        out.push_str("let _ = from_host;\nOk(())\n})\n}\n");
    }

    fn host(&self, number: u32, library: &str, out: &mut String) {
        let name = &self.name;
        let _ = writeln!(out, "// {name}\n{number} => {{");
        let argument = |at: usize| format!("a{at}");
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            let a = argument(at);
            let _ = match way {
                Way::Value(Type::Value(number)) if number == "f32" => {
                    writeln!(out, "let {a} = f32::from_bits(from.word()? as u32);")
                }
                Way::Value(Type::Value(number)) if number == "f64" => {
                    writeln!(out, "let {a} = f64::from_bits(from.word()?);")
                }
                Way::Value(Type::Value(number)) => {
                    writeln!(out, "let {a} = from.word()? as {number};")
                }
                Way::Value(Type::Struct { size, .. }) if *size != 8 => {
                    writeln!(out, "let {a} = Bytes::<{size}>::new(from.take({size})?);")
                }
                Way::Value(_) | Way::Drop(_) | Way::Address | Way::Device | Way::Lent(_) => {
                    writeln!(out, "let {a} = from.word()?;")
                }
                Way::Out(kind, ..) | Way::In(kind, _) => {
                    writeln!(out, "let mut {a} = from.pointed({})?;", kind.size())
                }
                Way::Text => writeln!(out, "let mut {a} = from.text()?;"),
                Way::Typed(..) => writeln!(out, "let mut {a} = from.typed()?;"),
                Way::Beside(_) => writeln!(out, "let {a} = from.word()? != 0;"),
                Way::Number => writeln!(out, "let mut {a} = from.number()?;"),
                Way::Described => writeln!(
                    out,
                    "let {a} = match state.{}_made(from.sized()?)? {{ Ok(made) => made, \
                     Err(error) => return Ok(error) }};",
                    library.trim_end_matches("()")
                ),
                Way::Scalar(kind, count, _) => {
                    writeln!(out, "let mut {a} = from.scalar({})?;", kind.size() * count)
                }
            };
        }
        // Whether what came holds together, and room that is only here.
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            let a = argument(at);
            let _ = match way {
                Way::Typed(kind, _) => writeln!(
                    out,
                    "{a}.holds(dsl_cuda_calls::sizes::of_data({} as u32))?;",
                    argument(*kind)
                ),
                Way::Beside(count) => writeln!(
                    out,
                    "let Some(mut {a}) = Beside::new({a}, {} as usize) else {{ return Ok(LOST); }};",
                    argument(*count)
                ),
                _ => Ok(()),
            };
        }
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            if let Way::Out(_, count, _) | Way::In(_, count) = way {
                let count = match count {
                    Count::One => "1".to_owned(),
                    Count::Argument(at, fewer) => {
                        format!("({} as usize).saturating_sub({fewer})", argument(*at))
                    }
                    Count::Pointed(at) => format!("{}.number()", argument(*at)),
                };
                let _ = writeln!(out, "{}.holds({count})?;", argument(at));
            }
        }
        // Whether the library may be given it.
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            let a = argument(at);
            let _ = match way {
                Way::Value(Type::Handle(kind)) | Way::Drop(kind) => writeln!(
                    out,
                    "if !state.has(Kind::{kind}, {a}) {{ return Ok(HANDLE); }}"
                ),
                Way::In(Type::Handle(kind), _) => writeln!(
                    out,
                    "if !{a}.words().all(|word| state.has(Kind::{kind}, word)) \
                     {{ return Ok(HANDLE); }}"
                ),
                Way::Device => writeln!(out, "if !state.device({a}) {{ return Ok(INVALID); }}"),
                Way::Lent(count) => writeln!(
                    out,
                    "if !state.lent({a}, {} as u64) {{ return Ok(INVALID); }}",
                    argument(*count)
                ),
                Way::In(kind @ Type::Struct { .. }, _)
                | Way::Out(kind, _, true)
                | Way::Out(kind @ Type::Struct { sized: true, .. }, ..) => {
                    kind.checks(&a, out);
                    Ok(())
                }
                _ => Ok(()),
            };
        }
        let given: Vec<_> = (self.arguments.iter().enumerate())
            .map(|(at, (_, way))| match way {
                Way::Out(..)
                | Way::In(..)
                | Way::Text
                | Way::Scalar(..)
                | Way::Typed(..)
                | Way::Beside(_)
                | Way::Number => {
                    format!("{}.as_ptr()", argument(at))
                }
                Way::Described => format!("{}.handle()", argument(at)),
                _ => argument(at),
            })
            .collect();
        if self.whose == Whose::Host {
            let given: Vec<_> = (self.arguments.iter().enumerate())
                .map(|(at, (_, way))| match way {
                    Way::Out(..) | Way::In(..) | Way::Text => format!("&mut {}", argument(at)),
                    Way::Described => format!("{}.handle()", argument(at)),
                    _ => argument(at),
                })
                .collect();
            let _ = writeln!(
                out,
                "let result = own::{name}(state, {});",
                given.join(", ")
            );
        } else {
            let _ = writeln!(
                out,
                "let Some(function) = state.{library}.{name} else {{\n\
                 state.unsupported(\"{name}\");\nreturn Ok(UNSUPPORTED);\n}};"
            );
            let _ = writeln!(out, "let result = function({});", given.join(", "));
        }
        // What a new handle may belong to: it goes when that does.
        let parents = (self.arguments.iter().enumerate()).filter_map(|(at, (_, way))| match way {
            Way::Value(Type::Handle(kind)) => Some(format!("(Kind::{kind}, {})", argument(at))),
            _ => None,
        });
        let parents = parents.collect::<Vec<_>>().join(", ");
        let mut done = String::new();
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            let a = argument(at);
            let _ = match way {
                Way::Drop(kind) => {
                    writeln!(done, "state.dropped(Kind::{kind}, {a});")
                }
                Way::Out(Type::Handle(kind), Count::Pointed(count), _) => writeln!(
                    done,
                    "for word in {a}.words().take({}.number()) \
                     {{ state.made(Kind::{kind}, word, &[{parents}]); }}",
                    argument(*count)
                ),
                Way::Out(Type::Handle(kind), ..) => writeln!(
                    done,
                    "for word in {a}.words() {{ state.made(Kind::{kind}, word, &[{parents}]); }}"
                ),
                Way::Out(
                    Type::Struct {
                        name,
                        size,
                        checked: true,
                        ..
                    },
                    _,
                    false,
                ) => writeln!(
                    done,
                    "for one in {a}.bytes().unwrap_or_default().chunks_exact({size}) {{ \
                     state.gave(\"{name}\", one); }}"
                ),
                Way::Out(Type::Struct { size, words, .. }, ..)
                    if words.iter().any(|w| !w.0.is_empty()) =>
                {
                    let _ = writeln!(
                        done,
                        "for one in {a}.bytes().unwrap_or_default().chunks_exact({size}) {{"
                    );
                    for (kind, at) in words.iter().filter(|(kind, _)| !kind.is_empty()) {
                        let _ = writeln!(
                            done,
                            "state.made(Kind::{kind}, word_at(one, {at}), &[{parents}]);"
                        );
                    }
                    writeln!(done, "}}")
                }
                _ => Ok(()),
            };
        }
        if !done.is_empty() {
            let _ = writeln!(out, "if result == 0 {{\n{done}}}");
        }
        for (at, (_, way)) in self.arguments.iter().enumerate() {
            if matches!(
                way,
                Way::Out(..) | Way::Scalar(_, _, [_, true]) | Way::Typed(_, [_, true])
            ) {
                let _ = writeln!(out, "{}.give(to);", argument(at));
            }
        }
        out.push_str("Ok(result)\n}\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &str = "
# A comment.
errors unsupported=801 handle=400
handle Stream 1 2
struct Desc 144 Stream@8 0@16 checked
call query+ptsz sync (s: Stream)
call nodes sync (s: Stream, list: out Stream[*n], n: out usize)
call launch async (s: Stream, d: in Desc)
guest table (id: ptr)
bent copy+ptds sync (to: device, from: lent[n], n: usize)
host lend sync (address: u64)
absent gone
";

    #[test]
    fn lfr8_both_sides_come_from_the_one_definition() {
        let table = Table::parse(SMALL).unwrap();
        let (guest, host) = (table.guest(), table.host());
        for name in ["query", "query_ptsz", "nodes", "launch"] {
            assert!(guest.contains(&format!("extern \"C\" fn {name}(")));
            assert!(host.contains(&format!("state.api.{name}")));
        }
        assert!(guest.contains("own::table(id)") && !host.contains("// table"));
        assert!(host.contains("own::lend(state, a0)"));
        assert!(guest.contains("own::copy(to, from, n, false)"));
        assert!(guest.contains("own::copy(to, from, n, true)"));
        assert!(guest.contains("wire") && host.contains("state.api.copy_ptds"));
        assert!(
            host.contains("if !state.device(a0)") && host.contains("state.lent(a1, a2 as u64)")
        );
        assert!(host.contains("state.has(Kind::Stream, word_at(one, 8))"));
        assert!(guest.contains("unsupported(\"gone\")"));
        assert!(!guest.contains("extern \"C\" fn lend("));
        assert!(host.contains("checks::Desc(state, one)"));
        assert!(table.knows("gone") && !table.exports("lend") && !table.knows("other"));
    }

    #[test]
    fn lfr8_what_is_described_is_made_for_the_call_and_a_number_goes_along() {
        let text = "errors unsupported=3000\n\
                    call norm sync (s: Stream, t: described, alpha: number)\n\
                    guest version () -> size";
        let small = Table::parse(SMALL).unwrap();
        let table = small.joined("dnn", 3, text).unwrap();
        let (guest, host) = (table.guest(), table.host());
        assert!(guest.contains("to_host.sized(&described(t));"));
        assert!(guest.contains("to_host.number(alpha);"));
        assert!(guest.contains("extern \"C\" fn version() -> usize"));
        assert!(host.contains("let a1 = match state.dnn_made(from.sized()?)?"));
        assert!(host.contains("function(a0, a1.handle(), a2.as_ptr())"));
        assert!(small.joined("dnn", 3, "guest version () -> word").is_err());
    }

    #[test]
    fn lfr8_a_number_is_of_the_kind_the_call_says_and_room_of_the_hosts_is_made_there() {
        let text = "errors unsupported=9 lost=7\n\
                    call mv sync (s: Stream, alpha: scalar of kind, kind: u32)\n\
                    call dot sync (s: Stream, to: scalar out of kind, kind: u32)\n\
                    call solve sync (s: Stream, work: beside[size], size: usize)";
        let table = Table::parse(SMALL).unwrap().joined("solver", 6, text);
        let table = table.unwrap();
        let (guest, host) = (table.guest(), table.host());
        assert!(guest.contains("to_host.typed(alpha, there, size1);"));
        assert!(guest.contains("if !there { from_host.give(to, 1, size1)?; }"));
        assert!(host.contains("a1.holds(dsl_cuda_calls::sizes::of_data(a2 as u32))?;"));
        assert!(host.contains("Beside::new(a1, a2 as usize)"));
        assert!(Table::parse("call a sync (b: scalar of c)").is_err());
    }

    #[test]
    fn lfr8_a_function_that_has_another_name_in_cuda_13_is_that_one_there() {
        let text = "call advise sync (id: ptr)\ncall advise_v2 sync (id: ptr, more: u32)\n\
                    call same sync ()\nabsent info\ncall info_v3 sync ()\n\
                    call told_in13 sync ()\nin13 advise=advise_v2 info=info_v3 told=told_in13";
        let table = Table::parse(text).unwrap();
        let (old, new) = (table.guest(), table.guest_in13());
        assert!(old.contains("#[export_name = \"advise\"]\npub unsafe extern \"C\" fn advise("));
        assert!(old.contains("export_name = \"advise_v2\"") && old.contains("fn info()"));
        assert!(
            !old.contains("extern \"C\" fn told_in13(") && new.contains("export_name = \"told\"")
        );
        // There is one of each name.
        assert!(new.contains("#[export_name = \"advise\"]\npub unsafe extern \"C\" fn advise_v2("));
        assert!(!new.contains("fn advise(id: u64) -> i32 { wire") && !new.contains("fn info()"));
        assert!(
            new.contains("export_name = \"same\"") && new.contains("(\"info\", Export(info_v3")
        );
        assert!(table.host().contains("\"advise_v2\" => \"advise\","));
        assert!(Table::parse("in13 a=b").is_err());
    }

    #[test]
    fn lfr8_another_definition_has_another_hash_and_a_comment_does_not_count() {
        let hash = Table::parse(SMALL).unwrap().hash();
        let commented = format!("{SMALL}# more\n");
        assert_eq!(Table::parse(&commented).unwrap().hash(), hash);
        let more = format!("{SMALL}absent another\n");
        assert_ne!(Table::parse(&more).unwrap().hash(), hash);
    }

    #[test]
    fn lfr8_a_library_on_the_drivers_has_its_types_and_numbers_of_its_own() {
        let driver = Table::parse(SMALL).unwrap();
        let scaled = "call scale sync (s: Stream, by: scalar f32, sum: scalar out f64[5])";
        let more = format!(
            "{scaled}\n{}",
            "call wait sync (s: Stream, d: in Desc)\nlibrary found (id: ptr) -> text"
        );
        let table = driver.joined("runtime", 1, &more).unwrap();
        let (guest, host) = (table.guest(), table.host());
        assert!(guest.contains("LINES.call(65540,") && host.contains("65540 =>"));
        assert!(host.contains("state.runtime().wait") && !host.contains("state.api"));
        assert!(host.contains("Kind::Stream") && !host.contains("enum Kind"));
        assert!(table.knows("wait") && !table.knows("query") && !table.exports("found"));
        assert!(!guest.contains("found") && host.contains("pub found: Option<"));
        assert_ne!(table.hash(), driver.hash());
        // Numbers that the device may have in the program's place.
        assert!(guest.contains("let there = on_device(s)"));
        assert!(guest.contains("to_host.scalar(by, there, 4)"));
        assert!(guest.contains("if !there { from_host.give(sum, 1, 40)?; }"));
        assert!(host.contains("from.scalar(40)?") && !host.contains("a1.give(to)"));
    }

    #[test]
    fn lfr8_a_wrong_definition_says_where() {
        let wrong = |text: &str| Table::parse(text).err().unwrap();
        assert!(wrong("call a sync (b: Nothing)").contains("Nothing is no type"));
        assert!(wrong("call a (b: u32)").contains("sync or async"));
        assert!(wrong("call a async (b: out u32)").contains("gives nothing back"));
        assert!(wrong("\ncall a sync (b: out u32[c])").starts_with("line 2: c is no argument"));
        assert!(wrong("absent a\ncall a sync ()").contains("already"));
    }
}
