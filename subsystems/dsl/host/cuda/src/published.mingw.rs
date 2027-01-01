//! NVIDIA's libraries of CUDA for Windows, which no driver brings: where they are on this computer,
//! and getting them there.
//!
//! None of them comes with this subsystem. Someone who installed the CUDA Toolkit has them. For
//! everybody else NVIDIA publishes the same packages for Windows that a program's Linux packages
//! are, under the same version, and the computer of the person fetches them once from there, when
//! a program first needs them. NVIDIA's terms lie beside them, as they are in the package.

use dsl_cuda_calls::{Package, PACKAGES};
use dsx_api::web::{Policy, Web};
use dsx_files::lock::Lock;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// The folder in which packages are until all of them is there.
const COMING: &str = "coming";

/// Where NVIDIA has its terms, which are in each package too.
const TERMS: &str = "https://docs.nvidia.com/cuda/eula/";
const LICENSE: &str = "License.txt";

/// What the names of the files for this Windows end with.
const OURS: &str = if cfg!(target_arch = "aarch64") {
    "-win_arm64.whl"
} else {
    "-win_amd64.whl"
};

/// A package's file, as the place where it is published says.
struct Published {
    version: String,
    url: String,
    size: u64,
    sha256: String,
}

/// Whether `version` is one, and so also a folder's name and no way out of one.
fn is_version(version: &str) -> bool {
    let plain = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    version.split('.').count() >= 2 && version.split('.').all(plain)
}

/// Where the CUDA Toolkit of `version` has its libraries, by its first two numbers. Those of CUDA 13
/// have a folder for each processor.
fn of_toolkit(programs: &Path, version: &str) -> [PathBuf; 2] {
    let numbers: Vec<_> = version.split('.').take(2).collect();
    let folder = programs
        .join(r"NVIDIA GPU Computing Toolkit\CUDA")
        .join(format!("v{}", numbers.join(".")))
        .join("bin");
    [folder.join("x64"), folder]
}

fn folder(store: &Path, package: &Package, version: &str) -> PathBuf {
    store.join(package.name).join(version)
}

/// The file that says which version is here in place of `version`, which NVIDIA has not published for
/// Windows.
fn instead(store: &Path, package: &Package, version: &str) -> PathBuf {
    store.join(package.name).join(format!("{version}.is"))
}

/// The folder on this computer that has all of the package's files.
pub fn find(store: &Path, package: &Package, version: &str) -> Option<PathBuf> {
    if !is_version(version) {
        return None;
    }
    let toolkit = package.is_of_toolkit.then(|| {
        let programs = std::env::var_os("ProgramFiles").map(PathBuf::from);
        programs.map(|programs| of_toolkit(&programs, version))
    });
    let another = fs::read_to_string(instead(store, package, version)).ok();
    let another = another.filter(|another| is_version(another));
    let fetched = [Some(version), another.as_deref()].into_iter().flatten();
    let fetched = fetched.map(|version| folder(store, package, version));
    let mut places = toolkit.flatten().into_iter().flatten().chain(fetched);
    places.find(|place| has(place, package))
}

/// The files of a package in `folder`: those that every version has, and then the others.
pub fn files(folder: &Path, package: &Package) -> Vec<PathBuf> {
    let known = package.files.iter().map(|&file| file.to_owned());
    let mut names: Vec<String> = known.collect();
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let others = entries.map(|entry| entry.file_name().to_string_lossy().into_owned());
    let mut others: Vec<String> = others
        .filter(|name| !package.rest.is_empty() && name.starts_with(package.rest))
        .filter(|name| name.ends_with(".dll") && !package.files.contains(&name.as_str()))
        .collect();
    others.sort();
    names.append(&mut others);
    names.into_iter().map(|name| folder.join(name)).collect()
}

fn has(folder: &Path, package: &Package) -> bool {
    package.files.iter().all(|file| folder.join(file).is_file())
}

/// What PyPI says of the files of `version` in `files`: the one for this Windows.
fn ours(version: &str, files: &serde_json::Value) -> Option<Published> {
    files.as_array()?.iter().find_map(|file| {
        let url = file["url"].as_str()?;
        let ours = file["filename"].as_str()?.ends_with(OURS)
            && url.starts_with("https://files.pythonhosted.org/");
        ours.then_some(())?;
        Some(Published {
            version: version.to_owned(),
            url: url.to_owned(),
            size: file["size"].as_u64()?,
            sha256: file["digests"]["sha256"].as_str()?.to_owned(),
        })
    })
}

fn numbers(version: &str) -> Vec<u64> {
    let numbers = version.split('.').map(|part| part.parse());
    numbers.map(|number| number.unwrap_or(u64::MAX)).collect()
}

/// The version that is nearest to `version` of those that have a file for this Windows, in `json`, PyPI's
/// word on a package. NVIDIA publishes some for Linux alone. Versions with the same first number work for
/// each other: the newest with the same two numbers is the nearest, then the next one after it, then the
/// last before it.
fn nearest(version: &str, json: &[u8]) -> Option<Published> {
    let about: serde_json::Value = serde_json::from_slice(json).ok()?;
    let wanted = numbers(version);
    let releases = about["releases"].as_object()?;
    let known = releases.iter().filter(|(known, _)| is_version(known));
    let mut known: Vec<(Vec<u64>, Published)> = known
        .filter(|(known, _)| numbers(known)[0] == wanted[0])
        .filter_map(|(known, files)| Some((numbers(known), ours(known, files)?)))
        .collect();
    known.sort_by(|one, other| one.0.cmp(&other.0));
    let place = (known
        .iter()
        .rposition(|(known, _)| known[..2] == wanted[..2]))
    .or_else(|| known.iter().position(|(known, _)| *known > wanted))
    .or_else(|| known.len().checked_sub(1))?;
    Some(known.swap_remove(place).1)
}

fn web() -> Web {
    Web::new(format!("DSL/{}", env!("CARGO_PKG_VERSION")))
}

fn look_up(package: &Package, version: &str) -> Result<Published, String> {
    if !is_version(version) {
        return Err(format!("{version} is no version"));
    }
    let ask = |what: &str| {
        let url = format!("https://pypi.org/pypi/{}{what}/json", package.name);
        let mut json = Vec::new();
        web().get(&url, &Policy::document(16 << 20), &mut json)?;
        Ok::<_, String>(json)
    };
    // Without an answer to the first question there is one to the second, or its reason why not.
    let about = ask(&format!("/{version}")).ok();
    let about = about.and_then(|json| serde_json::from_slice::<serde_json::Value>(&json).ok());
    if let Some(file) = about.and_then(|about| ours(version, &about["urls"])) {
        return Ok(file);
    }
    nearest(version, &ask("")?).ok_or_else(|| {
        format!(
            "NVIDIA has published no {} like {version} for Windows",
            package.name
        )
    })
}

/// Megabytes, as a person reads them.
fn size(bytes: u64) -> String {
    let tenths = bytes.div_ceil(100_000).max(1);
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

/// What the person hears before a package is fetched.
pub fn offer(store: &Path, package: &Package, version: &str) -> Result<String, String> {
    let file = look_up(package, version)?;
    let which = if file.version == version {
        String::new()
    } else {
        format!(
            " NVIDIA has not published that one for Windows, and {} works in its place.",
            file.version
        )
    };
    Ok(format!(
        "this program needs NVIDIA's {} {version}.{which} NVIDIA's own for Windows, {}, is fetched \
         once from PyPI, where NVIDIA publishes it, to {}. NVIDIA's terms apply to it: {TERMS}",
        package.what,
        size(file.size),
        folder(store, package, &file.version).display(),
    ))
}

fn sum(file: &Path) -> io::Result<String> {
    let (mut file, mut sum) = (fs::File::open(file)?, Sha256::new());
    let mut some = vec![0; 1 << 20];
    loop {
        match file.read(&mut some)? {
            0 => break,
            count => sum.update(&some[..count]),
        }
    }
    let sum = sum.finalize();
    Ok(sum.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Fetches a package, and gives its folder. `progress` hears how many bytes are there, and of how many.
/// One that was begun before goes on where it ended.
fn fetch(
    store: &Path,
    package: &Package,
    version: &str,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let file = look_up(package, version)?;
    let (asked, version) = (version, file.version.as_str());
    let to = folder(store, package, version);
    let work = store.join(COMING);
    let at = |place: &Path, why: io::Error| format!("{}: {why}", place.display());
    let mut fetch = || {
        fs::create_dir_all(&work).map_err(|why| at(&work, why))?;
        // Two programs may want it at once: one fetches it, and the other then finds it there.
        let lock = work.join("lock");
        let _held = Lock::wait(&lock).map_err(|why| at(&lock, why))?;
        let remember = || {
            if asked == version {
                return Ok(());
            }
            let note = instead(store, package, asked);
            fs::write(&note, version).map_err(|why| at(&note, why))
        };
        if has(&to, package) {
            return remember().map(|()| to.clone());
        }
        let wheel = work.join(format!("{}-{version}.whl", package.name));
        web().resume(&file.url, &wheel, file.size, &mut |have| {
            progress(have, file.size);
        })?;
        if sum(&wheel).map_err(|why| at(&wheel, why))? != file.sha256 {
            // What there is of it is no beginning of the right one.
            let _ = fs::remove_file(&wheel);
            return Err("what came is not what NVIDIA published".to_owned());
        }
        let made = work.join(version);
        let _ = fs::remove_dir_all(&made);
        unpack(&wheel, &made)?;
        if !has(&made, package) {
            return Err(format!(
                "the package has no {}",
                package.files.join(" and ")
            ));
        }
        let parent = store.join(package.name);
        fs::create_dir_all(&parent).map_err(|why| at(&parent, why))?;
        fs::rename(&made, &to).map_err(|why| at(&to, why))?;
        let _ = fs::remove_file(&wheel);
        remember().map(|()| to.clone())
    };
    fetch().map_err(|why| format!("NVIDIA's {} {version} did not come: {why}", package.what))
}

/// How far a package is that somebody waits for.
#[derive(Default)]
struct Way {
    percent: u64,
    done: Option<Result<PathBuf, String>>,
}

/// A package on its way, which a thread of its own fetches.
#[derive(Default)]
pub struct Fetching {
    way: Mutex<Way>,
    moved: Condvar,
}

/// What came of waiting for one.
pub enum Came {
    Percent(u64),
    Done(Result<PathBuf, String>),
}

impl Fetching {
    pub fn begin(store: &Path, package: &'static Package, version: &str) -> Arc<Self> {
        let this = Arc::new(Self::default());
        let (store, version, that) = (store.to_owned(), version.to_owned(), Arc::clone(&this));
        let begun = std::thread::Builder::new()
            .name("package".into())
            .spawn(move || {
                let mut progress = |have: u64, all: u64| {
                    that.further(have.saturating_mul(100) / all.max(1));
                };
                let done = fetch(&store, package, &version, &mut progress);
                that.end(done);
            });
        if let Err(why) = begun {
            this.end(Err(why.to_string()));
        }
        this
    }

    fn way(&self) -> MutexGuard<'_, Way> {
        self.way.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn further(&self, percent: u64) {
        let mut way = self.way();
        if way.percent != percent {
            way.percent = percent;
            self.moved.notify_all();
        }
    }

    fn end(&self, done: Result<PathBuf, String>) {
        self.way().done = Some(done);
        self.moved.notify_all();
    }

    /// Waits until it is further than `told`, or done.
    pub fn wait(&self, told: u64) -> Came {
        let still = |way: &mut Way| way.done.is_none() && way.percent <= told;
        let way =
            (self.moved.wait_while(self.way(), still)).unwrap_or_else(|held| held.into_inner());
        match &way.done {
            // It stays for whoever else waits.
            Some(done) => Came::Done(done.clone()),
            None => Came::Percent(way.percent),
        }
    }
}

/// A package that was fetched to this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// Its name and version, as [`remove`] takes them.
    pub name: String,
    pub version: String,
    /// What it is to the person.
    pub what: String,
    pub bytes: u64,
    pub folder: PathBuf,
}

fn bytes_in(folder: &Path) -> u64 {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let bytes = entries.map(|entry| match entry.metadata() {
        Ok(about) if about.is_dir() => bytes_in(&entry.path()),
        Ok(about) => about.len(),
        Err(_) => 0,
    });
    bytes.sum()
}

/// What was fetched, by name and version.
pub fn fetched(store: &Path) -> Vec<Fetched> {
    let mut all = Vec::new();
    for package in &PACKAGES {
        let folders = fs::read_dir(store.join(package.name));
        for folder in folders.into_iter().flatten().flatten() {
            let version = folder.file_name().to_string_lossy().into_owned();
            if is_version(&version) {
                all.push(Fetched {
                    name: package.name.to_owned(),
                    version,
                    what: package.what.to_owned(),
                    bytes: bytes_in(&folder.path()),
                    folder: folder.path(),
                });
            }
        }
    }
    all.sort_by(|one, other| (&one.name, &one.version).cmp(&(&other.name, &other.version)));
    all
}

/// Removes a package that was fetched. The next program that needs it has it fetched again. One that a
/// program uses right now stays as it is.
pub fn remove(store: &Path, name: &str, version: &str) -> Result<(), String> {
    let known = fetched(store);
    let mut known = known.iter();
    let one = known.find(|one| one.name == name && one.version == version);
    let one = one.ok_or_else(|| format!("no {name} {version} was fetched"))?;
    // The host does not move the folder of a file that is open, and so nothing of it is lost.
    let away = store.join(format!("{name}-{version}.removed"));
    let _ = fs::remove_dir_all(&away);
    fs::rename(&one.folder, &away).map_err(|why| {
        format!("{name} {version} stays, for a program of a distribution may use it: {why}")
    })?;
    fs::remove_dir_all(&away).map_err(|why| format!("{}: {why}", away.display()))
}

/// How many bytes a fetch that was cut off left.
pub fn unfinished(store: &Path) -> u64 {
    bytes_in(&store.join(COMING))
}

/// Removes those.
pub fn remove_unfinished(store: &Path) -> Result<(), String> {
    match fs::remove_dir_all(store.join(COMING)) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => {
            Err(format!("a package is being fetched right now: {why}"))
        }
        _ => Ok(()),
    }
}

/// Takes the libraries and the terms out of a package, all into one folder, by the host's own
/// program for archives.
fn unpack(wheel: &Path, to: &Path) -> Result<(), String> {
    let system = crate::service::system_folder().ok_or("this computer has no system folder")?;
    let flat = to.join("whole");
    fs::create_dir_all(&flat).map_err(|why| format!("{}: {why}", flat.display()))?;
    let ended = Command::new(system.join("tar.exe"))
        .arg("-xf")
        .arg(wheel)
        .arg("-C")
        .arg(&flat)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|why| format!("tar.exe: {why}"))?;
    if !ended.status.success() {
        let why = String::from_utf8_lossy(&ended.stderr);
        return Err(format!("tar.exe: {}", why.trim()));
    }
    let mut folders = vec![flat.clone()];
    while let Some(folder) = folders.pop() {
        let entries = fs::read_dir(&folder).map_err(|why| why.to_string())?;
        for entry in entries.flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|end| end == "dll") || name == LICENSE {
                fs::rename(&path, to.join(&name)).map_err(|why| why.to_string())?;
            }
        }
    }
    fs::remove_dir_all(&flat).map_err(|why| why.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsl_cuda_calls::{Family, OF_BLAS, OF_DNN};

    /// PyPI's word on files, by the ends of their names.
    fn json(names: &[&str]) -> serde_json::Value {
        let files = names.iter().map(|name| {
            serde_json::json!({
                "filename": format!("n-1-py3-none{name}"),
                "url": format!("https://files.pythonhosted.org/{name}"),
                "size": 7,
                "digests": {"sha256": "ab"},
            })
        });
        files.collect()
    }

    const LINUX: &str = "-manylinux2014_x86_64.whl";

    #[test]
    fn lfr8_only_nvidias_package_for_windows_is_taken() {
        let files = json(&[LINUX, OURS]);
        let file = ours("12.6.77", &files).unwrap();
        assert_eq!(file.url, format!("https://files.pythonhosted.org/{OURS}"));
        assert_eq!(
            (file.size, file.sha256.as_str(), file.version.as_str()),
            (7, "ab", "12.6.77")
        );
        let elsewhere = files.to_string().replace("files.pythonhosted.org", "x.org");
        assert!(ours("12.6.77", &serde_json::from_str(&elsewhere).unwrap()).is_none());
        assert!(ours("12.6.77", &json(&[LINUX])).is_none());
        for version in ["", "12", "12..6", "../12.6", "12.6.77/..", "12.6a"] {
            assert!(!is_version(version), "{version}");
            assert!(find(Path::new("none"), &PACKAGES[0], version).is_none());
        }
    }

    #[test]
    fn lfr8_a_version_that_is_for_linux_alone_has_the_nearest_for_windows() {
        let known = [
            ("12.9.2.10", OURS),
            ("13.4.0.1", OURS),
            ("13.4.1.3", OURS),
            ("13.4.3.11", LINUX),
            ("13.8.1.7", LINUX),
            ("13.10.0.20", OURS),
            ("13.7.0.10rc1", OURS),
            ("14.0.0.1", OURS),
        ];
        let releases: serde_json::Map<_, _> = (known.iter())
            .map(|(version, name)| ((*version).to_owned(), json(&[name])))
            .collect();
        let about = serde_json::json!({ "releases": releases }).to_string();
        let of = |version: &str| nearest(version, about.as_bytes()).map(|file| file.version);
        for (version, near) in [
            ("13.4.3.11", "13.4.1.3"),
            ("13.8.1.7", "13.10.0.20"),
            ("13.12.0.1", "13.10.0.20"),
            ("12.0.1.1", "12.9.2.10"),
        ] {
            assert_eq!(of(version).as_deref(), Some(near), "{version}");
        }
        assert_eq!(of("11.0.1"), None);
    }

    #[test]
    fn lfr8_what_is_here_in_the_place_of_a_version_is_found_by_that() {
        let store = std::env::temp_dir().join(format!("dsl-instead-{}", std::process::id()));
        let blas = &PACKAGES[Family::Cuda13.package(OF_BLAS) as usize];
        let place = folder(&store, blas, "13.4.1.3");
        fs::create_dir_all(&place).unwrap();
        for file in blas.files.iter().chain(&["other.dll"]) {
            fs::write(place.join(file), "").unwrap();
        }
        assert_eq!(find(&store, blas, "13.4.3.11"), None);
        fs::write(instead(&store, blas, "13.4.3.11"), "13.4.1.3").unwrap();
        assert_eq!(find(&store, blas, "13.4.3.11"), Some(place.clone()));
        assert_eq!(fetched(&store).len(), 1);
        fs::write(instead(&store, blas, "13.4.3.11"), "../..").unwrap();
        assert_eq!(find(&store, blas, "13.4.3.11"), None);
        // Only what the package may have more of is taken with it.
        assert_eq!(files(&place, blas).len(), blas.files.len());
        let dnn = &PACKAGES[OF_DNN as usize];
        fs::write(place.join("cudnn_ext64_9.dll"), "").unwrap();
        let all = files(&place, dnn);
        assert_eq!(all.last(), Some(&place.join("cudnn_ext64_9.dll")));
        assert_eq!(all.len(), dnn.files.len() + 1);
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn lfr8_a_library_that_is_there_is_not_fetched_again_and_goes_when_asked() {
        let store = std::env::temp_dir().join(format!("dsl-published-{}", std::process::id()));
        let [runtime, blas] = [&PACKAGES[0], &PACKAGES[1]];
        // A version no toolkit has.
        let version = "12.99.1";
        assert_eq!(find(&store, runtime, version), None);
        let place = folder(&store, runtime, version);
        fs::create_dir_all(&place).unwrap();
        fs::write(place.join(runtime.files[0]), "library").unwrap();
        assert_eq!(find(&store, runtime, version), Some(place.clone()));
        let known = fetched(&store);
        assert_eq!((known.len(), known[0].version.as_str()), (1, version));
        assert_eq!(known[0].bytes, 7);
        assert!(remove(&store, "../x", version).is_err());
        // A program has it open.
        let open = fs::File::open(place.join(runtime.files[0])).unwrap();
        assert!(remove(&store, runtime.name, version).is_err());
        assert_eq!(find(&store, runtime, version), Some(place.clone()));
        drop(open);
        remove(&store, runtime.name, version).unwrap();
        assert_eq!((fetched(&store), place.exists()), (Vec::new(), false));
        // Half of the files is not the package.
        let half = folder(&store, blas, version);
        fs::create_dir_all(&half).unwrap();
        fs::write(half.join(blas.files[0]), "").unwrap();
        assert_eq!(find(&store, blas, version), None);
        fs::remove_dir_all(store).unwrap();
        let toolkit = of_toolkit(Path::new("p"), "12.6.77");
        assert!(toolkit[1].ends_with(r"CUDA\v12.6\bin"));
        assert!(toolkit[0].ends_with(r"CUDA\v12.6\bin\x64"));
    }

    #[test]
    fn lfr8_who_waits_for_a_package_hears_each_percent_and_the_end() {
        let fetching = Arc::new(Fetching::default());
        let that = Arc::clone(&fetching);
        that.further(3);
        assert!(matches!(fetching.wait(0), Came::Percent(3)));
        // Nobody looks on a timer: the wait ends with the news.
        let waits = std::thread::spawn(move || match that.wait(3) {
            Came::Percent(percent) => percent,
            Came::Done(_) => 0,
        });
        fetching.further(3);
        fetching.further(4);
        assert_eq!(waits.join().unwrap(), 4);
        fetching.end(Err("no way".into()));
        assert!(matches!(fetching.wait(4), Came::Done(Err(why)) if why == "no way"));
    }

    #[test]
    fn lfr8_a_size_is_said_as_a_person_reads_it() {
        assert_eq!(size(1), "0.1 MB");
        assert_eq!(size(414_000_000), "414.0 MB");
    }
}
