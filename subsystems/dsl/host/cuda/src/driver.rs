//! NVIDIA's own files of a Linux host's driver, which programs of the guest use there.
//!
//! On a Linux host the kernel process gives the requests on `/dev/nvidia*` to the host's driver,
//! which speaks only with a library of its very version. So the guest gets that library from the
//! host, as a container does with NVIDIA's container toolkit: the folders of the host that have
//! the files are seen by the guest, and a link for each file is where its programs look. Nothing
//! of NVIDIA's comes with this subsystem.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The libraries of the driver that computing and asking about the device need, without their
/// version. The names are those of NVIDIA's public container library.
const LIBRARIES: [&str; 14] = [
    "libcuda.so",
    "libcudadebugger.so",
    "libnvcucompat.so",
    "libnvidia-allocator.so",
    "libnvidia-cfg.so",
    "libnvidia-compiler.so",
    "libnvidia-fatbinaryloader.so",
    "libnvidia-gpucomp.so",
    "libnvidia-ml.so",
    "libnvidia-nvvm.so",
    "libnvidia-opencl.so",
    "libnvidia-pkcs11-openssl3.so",
    "libnvidia-pkcs11.so",
    "libnvidia-ptxjitcompiler.so",
];
/// Its programs, which have no version in their names.
const PROGRAMS: [&str; 2] = ["nvidia-debugdump", "nvidia-smi"];

/// Where the host's kernel says the version of the driver that runs.
const VERSION: &str = "sys/module/nvidia/version";
/// Where programs look for libraries when nothing else says so, on the systems the driver is
/// packaged for.
const FOLDERS: [&str; 9] = [
    "usr/lib/x86_64-linux-gnu",
    "usr/lib/aarch64-linux-gnu",
    "usr/lib64",
    "usr/lib",
    "usr/lib/x86_64-linux-gnu/nvidia/current",
    "usr/lib/aarch64-linux-gnu/nvidia/current",
    "usr/lib64/nvidia",
    "usr/local/lib",
    "run/opengl-driver/lib",
];
/// The folder of the libraries for the processor this one is not. A computer that runs programs of
/// both has the other's too, which no program here can load.
const OTHER_PROCESSORS: &str = if cfg!(target_arch = "aarch64") {
    "x86_64-linux-gnu"
} else {
    "aarch64-linux-gnu"
};
const PROGRAM_FOLDERS: [&str; 3] = ["usr/bin", "opt/bin", "run/current-system/sw/bin"];

/// The prefix of the names the guest's kernel has the folders by.
pub const FOLDER: &str = "nvidia-";
/// The word of the guest's kernel command line that says the driver's version and how many
/// folders there are.
pub const WORD: &str = "dsl.nvidia=";

/// The name the guest's kernel has the folder by that DSL's own libraries for the guest are in on
/// a Windows host: `cuda` beside `dsl-hostd`.
pub const OWN_FOLDER: &str = "cuda-libraries";
/// The libraries, by the names programs load them by.
pub const OWN: [&str; 2] = ["libcuda.so.1", "libnvidia-ml.so.1"];

/// Those a program comes with itself, which are this subsystem's in their place, and what has a
/// program's loader take them.
pub const INSTEAD: [&str; 12] = [
    "libcudart.so.12",
    "libcudart.so.13",
    "libcublas.so.12",
    "libcublas.so.13",
    "libcublasLt.so.12",
    "libcublasLt.so.13",
    "libcudnn.so.9",
    "libcufft.so.11",
    "libcufft.so.12",
    "libcusparse.so.12",
    "libcusolver.so.11",
    "libcusolver.so.12",
];
pub const AUDIT: &str = "dsl-audit.so";

/// What only a container is given of that folder: what has a program that is started in it later take
/// them too, and what it finds as [`MANAGER`].
pub const FOR_CONTAINERS: [&str; 2] = ["dsl-again.so", "dsl-gpu"];

/// What finds the services that bring a runtime of their own.
pub const FOR_SERVICES: &str = "dsl-cuda-services";

/// The word of the guest's kernel command line that says how many GPUs a Windows host has.
const GPUS: &str = "dsl.gpus=";

pub fn gpus_word(count: u32) -> String {
    format!("{GPUS}{count}")
}

/// How many the guest was told of, or 0 when it was not told.
pub fn gpus(line: &str) -> u32 {
    let mut words = line.split_whitespace();
    let count = words.find_map(|word| word.strip_prefix(GPUS));
    count.and_then(|count| count.parse().ok()).unwrap_or(0)
}

/// `nvidia-smi`, by which a user sees the device.
pub const MANAGER: &str = PROGRAMS[1];

/// The files of the driver that runs.
#[derive(Debug, PartialEq, Eq)]
pub struct Driver {
    pub version: String,
    /// The folders of the host that have them.
    pub folders: Vec<PathBuf>,
}

/// The files of the driver of the computer whose files begin at `root`. `None` without a driver,
/// or when its library is not there at the version that runs: another would refuse to work.
pub fn find(root: &Path) -> Option<Driver> {
    let version = std::fs::read_to_string(root.join(VERSION)).ok()?;
    let version = version.trim().to_owned();
    let plain = |byte: u8| byte.is_ascii_digit() || byte == b'.';
    if version.is_empty() || !version.bytes().all(plain) {
        return None;
    }
    let mut folders = Vec::new();
    let mut has_cuda = false;
    for library in LIBRARIES {
        let file = format!("{library}.{version}");
        if let Some(folder) = library_folders(root).find(|folder| folder.join(&file).is_file()) {
            has_cuda |= library == LIBRARIES[0];
            keep(&mut folders, folder);
        }
    }
    for program in PROGRAMS {
        let mut places = PROGRAM_FOLDERS.iter().map(|folder| root.join(folder));
        if let Some(folder) = places.find(|folder| folder.join(program).is_file()) {
            keep(&mut folders, folder);
        }
    }
    has_cuda.then_some(Driver { version, folders })
}

fn keep(folders: &mut Vec<PathBuf>, folder: PathBuf) {
    // The same folder has several names on most systems.
    let folder = folder.canonicalize().unwrap_or(folder);
    if !folders.contains(&folder) {
        folders.push(folder);
    }
}

/// Where the host's programs look for libraries: what its loader is told, and the usual places.
fn library_folders(root: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let mut files = vec![root.join("etc/ld.so.conf")];
    if let Ok(more) = std::fs::read_dir(root.join("etc/ld.so.conf.d")) {
        files.extend(more.flatten().map(|entry| entry.path()));
    }
    let told = files
        .into_iter()
        .filter_map(|file| std::fs::read_to_string(file).ok());
    let told = told.flat_map(|text| {
        let folders = text.lines().map(str::trim);
        let folders = folders.filter_map(|line| line.strip_prefix('/'));
        folders.map(str::to_owned).collect::<Vec<_>>()
    });
    let usual = FOLDERS.into_iter().map(str::to_owned);
    told.chain(usual)
        .filter(|folder| !folder.split('/').any(|part| part == OTHER_PROCESSORS))
        .map(|folder| root.join(folder))
}

impl Driver {
    /// The folders as the guest's kernel has them, by name.
    pub fn named(&self) -> Vec<(String, PathBuf)> {
        let folders = self.folders.iter().enumerate();
        folders
            .map(|(at, folder)| (format!("{FOLDER}{at}"), folder.clone()))
            .collect()
    }

    /// What the guest is told of them.
    pub fn word(&self) -> String {
        format!("{WORD}{}:{}", self.version, self.folders.len())
    }
}

/// The nodes the driver's library opens, of the computer whose files begin at `root`: the control
/// node, one for each device, the two of its unified memory module, and those of a divided
/// device's parts. The one of its display module is left out, as nothing that computes opens it.
pub fn nodes(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for (folder, prefix) in [("dev", "nvidia"), ("dev/nvidia-caps", "nvidia-cap")] {
        let entries = std::fs::read_dir(root.join(folder)).into_iter().flatten();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix(prefix) else {
                continue;
            };
            let numbered = !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
            let named = prefix == "nvidia" && ["ctl", "-uvm", "-uvm-tools"].contains(&rest);
            if numbered || named {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    found
}

/// What the guest was told, from its kernel's command line: the version, and how many folders.
pub fn told(line: &str) -> Option<(String, usize)> {
    let word = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix(WORD))?;
    let (version, count) = word.split_once(':')?;
    let plain = |byte: u8| byte.is_ascii_digit() || byte == b'.';
    if version.is_empty() || !version.bytes().all(plain) {
        return None;
    }
    Some((version.to_owned(), count.parse().ok()?))
}

/// The links a distribution gets: where each is, and what in one of `folders`, as the guest sees
/// them, it leads to. `triplet` is the processor's name in the folder of libraries.
pub fn links(version: &str, folders: &[PathBuf], triplet: &str) -> BTreeMap<String, PathBuf> {
    let mut links = BTreeMap::new();
    let find = |file: &str| {
        let files = folders.iter().map(|folder| folder.join(file));
        files.into_iter().find(|file| file.is_file())
    };
    for library in LIBRARIES {
        let Some(file) = find(&format!("{library}.{version}")) else {
            continue;
        };
        for end in [format!(".{version}"), ".1".to_owned()] {
            links.insert(format!("/usr/lib/{triplet}/{library}{end}"), file.clone());
        }
        // Programs load this one by its plain name too.
        if library == LIBRARIES[0] {
            links.insert(format!("/usr/lib/{triplet}/{library}"), file.clone());
        }
        // This one is looked for by another number.
        if library == "libnvidia-nvvm.so" {
            links.insert(format!("/usr/lib/{triplet}/{library}.4"), file.clone());
        }
    }
    for program in PROGRAMS {
        if let Some(file) = find(program) {
            links.insert(format!("/usr/bin/{program}"), file);
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn lfr8_the_guest_is_told_how_many_gpus_there_are() {
        assert_eq!(gpus(&format!("quiet {} x=1", gpus_word(2))), 2);
        assert_eq!(gpus("quiet dsl.gpus="), 0);
        assert_eq!(gpus(""), 0);
    }

    fn host(name: &str, version: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dsl-driver-{}-{name}", std::process::id()));
        for (path, text) in [
            (VERSION, format!("{version}\n")),
            ("etc/ld.so.conf.d/nvidia.conf", "/opt/nvidia/lib\n".into()),
            ("opt/nvidia/lib/libcuda.so.580.95.05", String::new()),
            ("opt/nvidia/lib/libcuda.so.470.10", String::new()),
            ("usr/lib64/libnvidia-ml.so.580.95.05", String::new()),
            ("usr/bin/nvidia-smi", String::new()),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        root
    }

    #[test]
    fn lfr8_the_guest_gets_the_hosts_library_at_the_version_of_its_driver() {
        let root = host("same", "580.95.05");
        let driver = find(&root).unwrap();
        let folders = ["opt/nvidia/lib", "usr/lib64", "usr/bin"]
            .map(|f| root.join(f).canonicalize().unwrap());
        assert_eq!(driver.folders, folders);
        assert_eq!(driver.named()[1].0, "nvidia-1");
        assert_eq!(
            told(&format!("quiet {}", driver.word())),
            Some(("580.95.05".to_owned(), 3))
        );
        let links = links(&driver.version, &driver.folders, "x86_64-linux-gnu");
        assert_eq!(
            links["/usr/lib/x86_64-linux-gnu/libcuda.so.1"],
            folders[0].join("libcuda.so.580.95.05")
        );
        assert_eq!(links["/usr/bin/nvidia-smi"], folders[2].join("nvidia-smi"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lfr8_the_guest_gets_the_nodes_that_computing_needs() {
        let root = std::env::temp_dir().join(format!("dsl-nodes-{}", std::process::id()));
        fs::create_dir_all(root.join("dev/nvidia-caps")).unwrap();
        for node in [
            "nvidiactl",
            "nvidia0",
            "nvidia-uvm",
            "nvidia-modeset",
            "null",
            "nvidia-caps/nvidia-cap1",
        ] {
            fs::write(root.join("dev").join(node), "").unwrap();
        }
        let expected = [
            "nvidia-caps/nvidia-cap1",
            "nvidia-uvm",
            "nvidia0",
            "nvidiactl",
        ]
        .map(|node| root.join("dev").join(node));
        assert_eq!(nodes(&root), expected);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lfr8_a_library_for_another_processor_is_not_the_drivers() {
        let root = host("processor", "580.95.05");
        // The host's loader is told of both processors' folders, the other's first.
        for (path, text) in [
            (
                "etc/ld.so.conf.d/nvidia.conf".to_owned(),
                format!("/usr/lib/{OTHER_PROCESSORS}\n/opt/nvidia/lib\n"),
            ),
            (
                format!("usr/lib/{OTHER_PROCESSORS}/libcuda.so.580.95.05"),
                String::new(),
            ),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let driver = find(&root).unwrap();
        let own = root.join("opt/nvidia/lib").canonicalize().unwrap();
        assert_eq!(driver.folders[0], own);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lfr8_a_library_of_another_version_is_none() {
        let root = host("other", "575.1");
        assert_eq!(find(&root), None);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(find(&root), None);
    }
}
