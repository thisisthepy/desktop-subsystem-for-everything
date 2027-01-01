//! The file of symbols of the guest's kernel, for whoever names none. The kernel cannot be started without it,
//! and nobody but its maker may hand it on. So it is got from the server its maker has for everybody, on the
//! user's own computer, once for each build of the kernel, and kept with what DSW keeps for the user.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use dsw_nt::linked::Files;
use dsw_nt::pe::{Image, SymbolsOf};
use dsw_nt::start::KERNEL_FILE;
use dsw_nt::symbols::Symbols;
use dsx_api::web::{Policy, Web};

/// Where the maker gives them, by their name and key.
const SERVER: &str = "https://msdl.microsoft.com/download/symbols";
/// The longest one that is taken: many times the kernel's.
const LONGEST: u64 = 256 << 20;

/// What the kernel of `files` says of its symbols.
pub fn wanted(files: &dyn Files) -> Result<SymbolsOf, String> {
    let kernel = files.file(KERNEL_FILE);
    let kernel = kernel.ok_or_else(|| format!("the installed system has no {KERNEL_FILE}"))?;
    let image = Image::read(&kernel)?;
    let symbols = image.symbols(&image.laid_out());
    symbols.ok_or_else(|| "the kernel names no file of symbols".to_owned())
}

/// The file of symbols of the kernel of `files`, which is got when it is not there yet.
pub fn symbols(files: &dyn Files) -> Result<PathBuf, String> {
    let web = Web::new(format!("DSW/{}", env!("CARGO_PKG_VERSION")));
    let policy = Policy {
        https_only: true,
        limit: Some(LONGEST),
        ..Policy::DOWNLOAD
    };
    let folder = dsw_system::kept::folder()?.join("symbols");
    kept(&folder, &wanted(files)?, |url, into| {
        println!("getting the symbols of the guest's kernel from its maker: {url}");
        web.get(url, &policy, into).map(drop)
    })
}

/// The file `wanted` below `folder`, which `get` writes when it is not there: from an address, into a file.
fn kept(
    folder: &Path,
    wanted: &SymbolsOf,
    get: impl FnOnce(&str, &mut dyn Write) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let name = &wanted.name;
    // It is a part of an address and of a path, and comes out of a file.
    let is_plain = |letter: char| letter.is_ascii_alphanumeric() || "._-".contains(letter);
    if name.is_empty() || name.starts_with('.') || !name.chars().all(is_plain) {
        return Err(format!(
            "the kernel's file of symbols has the name {name:?}"
        ));
    }
    let key = wanted.key();
    let folder = folder.join(&key);
    let file = folder.join(name);
    if file.is_file() {
        return Ok(file);
    }
    // Beside it first, so that no half of one is ever taken for it. Two that start at once have one each.
    let fresh = folder.join(format!("{name}.{}", std::process::id()));
    let failed = |why: std::io::Error| format!("{}: {why}", fresh.display());
    fs::create_dir_all(&folder).map_err(failed)?;
    let got = File::create(&fresh).map_err(failed).and_then(|mut into| {
        get(&format!("{SERVER}/{name}/{key}/{name}"), &mut into)
            .map_err(|why| format!("getting the symbols of the guest's kernel: {why}"))
    });
    let checked = got.and_then(|()| {
        let is_ours = Symbols::read(&fs::read(&fresh).map_err(failed)?)?.id == wanted.id;
        match is_ours {
            true => fs::rename(&fresh, &file).map_err(failed),
            false => Err(format!("{SERVER} gave another file than {name} {key}")),
        }
    });
    if checked.is_err() {
        let _ = fs::remove_file(&fresh);
    }
    checked.map(|()| file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(name: &str) -> SymbolsOf {
        SymbolsOf {
            id: [7; 16],
            age: 1,
            name: name.to_owned(),
        }
    }

    /// A folder of this test's own.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let folder = std::env::temp_dir().join(format!("dsw-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            Folder(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn w_fr1_symbols_that_are_there_are_not_got_again() {
        let folder = Folder::new("symbols-there");
        let key = wanted("k.pdb").key();
        assert_eq!(key, "070707070707070707070707070707071");
        fs::create_dir_all(folder.0.join(&key)).unwrap();
        fs::write(folder.0.join(&key).join("k.pdb"), "it").unwrap();
        let file = kept(&folder.0, &wanted("k.pdb"), |_, _| unreachable!()).unwrap();
        assert_eq!(file, folder.0.join(&key).join("k.pdb"));
    }

    #[test]
    fn w_fr1_what_is_no_file_of_symbols_is_not_kept() {
        let folder = Folder::new("symbols-wrong");
        let mut asked = String::new();
        let why = kept(&folder.0, &wanted("k.pdb"), |url, into| {
            asked = url.to_owned();
            into.write_all(b"<html>").map_err(|why| why.to_string())
        });
        assert!(why.is_err());
        let key = wanted("k.pdb").key();
        assert_eq!(asked, format!("{SERVER}/k.pdb/{key}/k.pdb"));
        let left = fs::read_dir(folder.0.join(&key)).unwrap().count();
        assert_eq!(left, 0);
        let why = kept(&folder.0, &wanted("k.pdb"), |_, _| Err("no way".to_owned()));
        assert!(why.unwrap_err().ends_with("no way"));
    }

    #[test]
    fn w_fr1_a_name_that_leads_elsewhere_is_refused() {
        let folder = Folder::new("symbols-name");
        for name in ["", "..", "../k.pdb", r"c:\k.pdb", "a b.pdb", "k.pdb?x"] {
            assert!(kept(&folder.0, &wanted(name), |_, _| unreachable!()).is_err());
        }
        assert!(!folder.0.exists());
    }
}
