//! The calls that cross between DSL's libraries in the guest (`libcuda.so.1`,
//! `libnvidia-ml.so.1`) and the host's own driver libraries.
//!
//! - [`described`]: what a program tells cuDNN of its tensors and layers.
//! - [`generate`]: reads a definition (`cuda.calls`, `nvml.calls`) and writes both sides of it:
//!   the functions the guest's library exports, and what calls the host's library with what
//!   came. Each side's build script runs it, so neither is written by hand and they cannot
//!   differ. [`Table::hash`](generate::Table::hash) is what both sides compare when they meet.
//! - [`ring`]: the memory both sides have, which a call goes through without leaving the
//!   guest's compartment.
//! - [`sizes`]: how long numbers are whose kind a call says.
//! - [`wire`]: how a call's arguments and what it gives back lie there.
//!
//! The functions' names, arguments and constants are those of NVIDIA's public API documentation.
//! Nothing here is copied from NVIDIA's headers.

pub mod described;
pub mod generate;
pub mod ring;
pub mod sizes;
pub mod wire;

/// The CUDA driver API.
pub const CUDA: &str = include_str!("../cuda.calls");
/// Which function `cuGetProcAddress` gives for a name, by the version asked for.
pub const CUDA_ADDRESSES: &str = include_str!("../cuda.addresses");
/// The CUDA runtime, which stands on the driver API.
pub const RUNTIME: &str = include_str!("../runtime.calls");
/// cuBLAS and cuBLASLt, which stand on the driver API too.
pub const BLAS: &str = include_str!("../blas.calls");
/// cuDNN, which stands on it as well.
pub const DNN: &str = include_str!("../dnn.calls");
/// cuFFT, cuSPARSE and the dense part of cuSOLVER.
pub const FFT: &str = include_str!("../fft.calls");
pub const SPARSE: &str = include_str!("../sparse.calls");
pub const SOLVER: &str = include_str!("../solver.calls");
/// The management library.
pub const NVML: &str = include_str!("../nvml.calls");

/// The definition of the runtime's calls, which have numbers of their own beside the driver's.
pub fn runtime() -> Result<generate::Table, String> {
    generate::Table::parse(CUDA)?.joined("runtime", 1, RUNTIME)
}

/// The definition of the calls of cuBLAS and cuBLASLt.
pub fn blas() -> Result<generate::Table, String> {
    generate::Table::parse(CUDA)?.joined("blas", 2, BLAS)
}

/// The definition of cuDNN's calls.
pub fn dnn() -> Result<generate::Table, String> {
    generate::Table::parse(CUDA)?.joined("dnn", 3, DNN)
}

/// The definitions of the calls of cuFFT, cuSPARSE and cuSOLVER.
pub fn fft() -> Result<generate::Table, String> {
    generate::Table::parse(CUDA)?.joined("fft", 4, FFT)
}

pub fn sparse() -> Result<generate::Table, String> {
    generate::Table::parse(CUDA)?.joined("sparse", 5, SPARSE)
}

pub fn solver() -> Result<generate::Table, String> {
    generate::Table::parse(CUDA)?.joined("solver", 6, SOLVER)
}

/// What both sides compare when they meet: the definitions of all that goes over one connection.
pub fn hash(library: Library) -> Result<u64, String> {
    Ok(match library {
        Library::Cuda => {
            let own = [runtime()?, blas()?, dnn()?, fft()?, sparse()?, solver()?];
            let own = own.map(|table| table.hash());
            own.iter().fold(0, |all, hash| all.rotate_left(1) ^ hash)
        }
        Library::Nvml => generate::Table::parse(NVML)?.hash(),
    })
}

/// Which library a connection is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Library {
    Cuda = 0,
    Nvml = 1,
}

/// What a connection to the host says first, before anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    pub library: Library,
    /// What the connection is.
    pub line: LineKind,
    /// The definition the guest's library was made from.
    pub hash: u64,
    /// What the guest's process is known by to the host: two words of chance, which are also
    /// the key of the memory it lends.
    pub key: [u64; 2],
}

/// What a connection carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// It lasts as long as the guest's process uses the library, and the host's side of the
    /// process ends with it. The host asks over it for the guest's functions to be run
    /// ([`Ask`]).
    Process = 0,
    /// One thread's calls. Its ring is the memory the guest lends right after, at this address.
    Thread = 1,
    /// Memory of the GPU as a file. The [`HANDLE`] bytes of a [`Shared::Allocation`] follow. The
    /// host sends them back, after [`TAKEN`], for everyone who gets the file to read and leave
    /// there, and has the memory for as long as anyone has the file.
    Shared = 2,
    /// What the host's `nvidia-smi` says, for a container, which cannot start it. Its arguments follow,
    /// each with a zero after it, [`ARGUMENTS`] bytes at most. The host sends [`TAKEN`] and then
    /// [`Said`]s, the last of which is an [`Said::END`].
    Manager = 3,
}

/// Which of NVIDIA's CUDA a program was made with. A program has its libraries of one of them, and those
/// of the other have other names and versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Cuda12 = 0,
    Cuda13 = 1,
}

impl Family {
    pub const ALL: [Self; 2] = [Self::Cuda12, Self::Cuda13];

    /// The families by the libraries that only one of them has under that name.
    const NAMES: [(&'static str, Self); 10] = [
        ("libcudart.so.12", Self::Cuda12),
        ("libcudart.so.13", Self::Cuda13),
        ("libcublas.so.12", Self::Cuda12),
        ("libcublas.so.13", Self::Cuda13),
        ("libcublasLt.so.12", Self::Cuda12),
        ("libcublasLt.so.13", Self::Cuda13),
        ("libcufft.so.11", Self::Cuda12),
        ("libcufft.so.12", Self::Cuda13),
        ("libcusolver.so.11", Self::Cuda12),
        ("libcusolver.so.12", Self::Cuda13),
    ];

    /// The family of a program that has a library of this name, for one that says it.
    pub fn of_library(name: &str) -> Option<Self> {
        let known = Self::NAMES.iter().find(|(known, _)| *known == name)?;
        Some(known.1)
    }

    /// The place of a library's package in [`PACKAGES`].
    pub fn package(self, library: u32) -> u32 {
        self as u32 * LIBRARIES as u32 + library
    }

    /// The family and the library of a package, by its place.
    pub fn of_package(place: u32) -> Option<(Self, u32)> {
        let family = Self::ALL.get(place as usize / LIBRARIES)?;
        Some((*family, place % LIBRARIES as u32))
    }
}

/// A package of NVIDIA's libraries, which a program for Linux and this subsystem's host each have for
/// their own system, under the same name and version.
#[derive(Debug, PartialEq, Eq)]
pub struct Package {
    /// As PyPI has it.
    pub name: &'static str,
    /// What it is to the person.
    pub what: &'static str,
    /// The files for Windows that every version has.
    pub files: &'static [&'static str],
    /// What the names of its other files begin with, which not every version has, or nothing.
    pub rest: &'static str,
    /// The version for a program that says none: the last for Windows that works as every one of
    /// its first number before it.
    pub newest: &'static str,
    /// The libraries that it looks for: they are opened before it.
    pub needs: &'static [u32],
    /// Whether its first two numbers are those of the CUDA Toolkit that it is in.
    pub is_of_toolkit: bool,
}

/// How many libraries a family has, and the places of their packages in it.
pub const LIBRARIES: usize = 7;
pub const OF_RUNTIME: u32 = 0;
pub const OF_BLAS: u32 = 1;
pub const OF_DNN: u32 = 2;
pub const OF_FFT: u32 = 3;
pub const OF_SPARSE: u32 = 4;
pub const OF_SOLVER: u32 = 5;
/// The linker of device code, which only others of these call here.
pub const OF_LINKER: u32 = 6;

/// The packages of every family, in the order above ([`Family::package`]).
pub static PACKAGES: [Package; 2 * LIBRARIES] = [
    Package {
        name: "nvidia-cuda-runtime-cu12",
        what: "CUDA runtime",
        files: &["cudart64_12.dll"],
        rest: "",
        newest: "12.9.79",
        needs: &[],
        is_of_toolkit: true,
    },
    Package {
        name: "nvidia-cublas-cu12",
        what: "cuBLAS",
        files: &["cublas64_12.dll", "cublasLt64_12.dll"],
        rest: "",
        newest: "12.9.2.10",
        needs: &[],
        is_of_toolkit: true,
    },
    // The first has every function, and looks for the others when one of them is called: it finds those
    // that are open.
    Package {
        name: "nvidia-cudnn-cu12",
        what: "cuDNN",
        files: &[
            "cudnn64_9.dll",
            "cudnn_graph64_9.dll",
            "cudnn_ops64_9.dll",
            "cudnn_cnn64_9.dll",
            "cudnn_adv64_9.dll",
            "cudnn_heuristic64_9.dll",
            "cudnn_engines_precompiled64_9.dll",
            "cudnn_engines_runtime_compiled64_9.dll",
        ],
        rest: "cudnn_",
        newest: "9.29.0.40",
        needs: &[OF_BLAS],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cufft-cu12",
        what: "cuFFT",
        files: &["cufft64_11.dll"],
        rest: "",
        newest: "11.4.1.4",
        needs: &[],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cusparse-cu12",
        what: "cuSPARSE",
        files: &["cusparse64_12.dll"],
        rest: "",
        newest: "12.5.10.65",
        needs: &[OF_LINKER],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cusolver-cu12",
        what: "cuSOLVER",
        files: &["cusolver64_11.dll"],
        rest: "",
        newest: "11.7.5.82",
        needs: &[OF_BLAS, OF_SPARSE],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-nvjitlink-cu12",
        what: "nvJitLink",
        files: &["nvJitLink_120_0.dll"],
        rest: "",
        newest: "12.9.86",
        needs: &[],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cuda-runtime",
        what: "CUDA runtime",
        files: &["cudart64_13.dll"],
        rest: "",
        newest: "13.5.76",
        needs: &[],
        is_of_toolkit: true,
    },
    Package {
        name: "nvidia-cublas",
        what: "cuBLAS",
        files: &["cublas64_13.dll", "cublasLt64_13.dll"],
        rest: "",
        newest: "13.11.0.59",
        needs: &[],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cudnn-cu13",
        what: "cuDNN",
        files: &[
            "cudnn64_9.dll",
            "cudnn_graph64_9.dll",
            "cudnn_ops64_9.dll",
            "cudnn_cnn64_9.dll",
            "cudnn_adv64_9.dll",
            "cudnn_heuristic64_9.dll",
            "cudnn_engines_precompiled64_9.dll",
            "cudnn_engines_runtime_compiled64_9.dll",
        ],
        rest: "cudnn_",
        newest: "9.29.0.40",
        needs: &[OF_BLAS],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cufft",
        what: "cuFFT",
        files: &["cufft64_12.dll"],
        rest: "",
        newest: "12.5.0.65",
        needs: &[],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cusparse",
        what: "cuSPARSE",
        files: &["cusparse64_12.dll"],
        rest: "",
        newest: "12.9.8.2",
        needs: &[OF_LINKER],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-cusolver",
        what: "cuSOLVER",
        files: &["cusolver64_12.dll"],
        rest: "",
        newest: "12.4.2.4",
        needs: &[OF_BLAS, OF_SPARSE],
        is_of_toolkit: false,
    },
    Package {
        name: "nvidia-nvjitlink",
        what: "nvJitLink",
        files: &["nvJitLink_130_0.dll"],
        rest: "",
        newest: "13.5.79",
        needs: &[],
        is_of_toolkit: false,
    },
];

/// What the guest asks when it needs a package: whether it is there, and to go on with fetching it.
pub const LOOK: u32 = 0;
pub const GO_ON: u32 = 1;

/// What it hears beside 0: the package has to be fetched first, is coming and as far as the number
/// of percent that is said, or cannot be had. What there is to say to the person comes with it.
pub const LATER: i32 = -1;
pub const NONE: i32 = -2;
pub const COMING: i32 = -3;

/// How many bytes a program gives another for it to open memory or an event of the GPU.
pub const HANDLE: usize = 64;

/// What such bytes lead to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shared {
    /// Memory, by its address (`cuIpcGetMemHandle`).
    Memory = 0,
    /// An event (`cuIpcGetEventHandle`).
    Event = 1,
    /// Memory that no address has yet (`cuMemExportToShareableHandle`).
    Allocation = 2,
}

impl Shared {
    pub fn from_word(word: u64) -> Option<Self> {
        Some(match word {
            0 => Self::Memory,
            1 => Self::Event,
            2 => Self::Allocation,
            _ => return None,
        })
    }
}

/// `DSLcuda1` as bytes: what every [`Hello`] begins with.
const MAGIC: u64 = u64::from_le_bytes(*b"DSLcuda1");

impl Hello {
    pub const LEN: usize = 48;

    /// As it is sent. `more` is where a thread's ring is in the guest, and for a process's line
    /// how many bytes of [`environment`] follow.
    pub fn to_bytes(&self, more: u64) -> [u8; Self::LEN] {
        let words = [
            MAGIC,
            (self.library as u64) | (self.line as u64) << 8,
            self.hash,
            self.key[0],
            self.key[1],
            more,
        ];
        let mut bytes = [0; Self::LEN];
        for (at, word) in words.into_iter().enumerate() {
            bytes[at * 8..at * 8 + 8].copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    /// What was sent and the word after it, or `None` for what is no hello.
    pub fn from_bytes(bytes: &[u8; Self::LEN]) -> Option<(Self, u64)> {
        let word = |at: usize| {
            let mut word = [0; 8];
            word.copy_from_slice(&bytes[at * 8..at * 8 + 8]);
            u64::from_le_bytes(word)
        };
        let library = match word(1) & 0xff {
            0 => Library::Cuda,
            1 => Library::Nvml,
            _ => return None,
        };
        let line = match word(1) >> 8 {
            0 => LineKind::Process,
            1 => LineKind::Thread,
            2 => LineKind::Shared,
            3 => LineKind::Manager,
            _ => return None,
        };
        (word(0) == MAGIC).then_some((
            Self {
                library,
                line,
                hash: word(2),
                key: [word(3), word(4)],
            },
            word(5),
        ))
    }
}

/// The variables a program's environment has for the driver, which takes them at its start. Those
/// that name files are not among them: the driver would look for the files on the host.
const VARIABLES: [&str; 19] = [
    "CUDA_AUTO_BOOST",
    "CUDA_BINARY_LOADER_THREAD_COUNT",
    "CUDA_CACHE_DISABLE",
    "CUDA_CACHE_MAXSIZE",
    "CUDA_DEVICE_DEFAULT_PERSISTENT_AFFINITY_PERCENTAGE_LIMIT",
    "CUDA_DEVICE_MAX_CONNECTIONS",
    "CUDA_DEVICE_ORDER",
    "CUDA_DISABLE_JIT",
    "CUDA_DISABLE_PERF_BOOST",
    "CUDA_DISABLE_PTX_JIT",
    "CUDA_FORCE_JIT",
    "CUDA_FORCE_PTX_JIT",
    "CUDA_GRAPHS_USE_NODE_PRIORITY",
    "CUDA_LAUNCH_BLOCKING",
    "CUDA_MANAGED_FORCE_DEVICE_ALLOC",
    "CUDA_MODULE_DATA_LOADING",
    "CUDA_MODULE_LOADING",
    "CUDA_SCALE_LAUNCH_QUEUES",
    "CUDA_VISIBLE_DEVICES",
];

/// The most bytes [`environment`] gives.
pub const LONGEST_ENVIRONMENT: usize = 64 << 10;

/// What a program's environment, which `find` looks into, has for the driver: each variable's
/// name, `=`, its value and a zero.
pub fn environment(find: impl Fn(&str) -> Option<String>) -> Vec<u8> {
    let mut all = Vec::new();
    for name in VARIABLES {
        if let Some(value) = find(name) {
            let one = format!("{name}={value}\0");
            if all.len() + one.len() <= LONGEST_ENVIRONMENT {
                all.extend_from_slice(one.as_bytes());
            }
        }
    }
    all
}

/// Each variable a driver looks for, with the value the program has, from what [`environment`]
/// gave. A name nobody asks for is not given on, whatever came.
pub fn variables(environment: &[u8]) -> impl Iterator<Item = (&'static str, Option<String>)> + '_ {
    VARIABLES.into_iter().map(|name| {
        let value = environment.split(|&byte| byte == 0).find_map(|one| {
            let value = one.strip_prefix(name.as_bytes())?.strip_prefix(b"=")?;
            Some(String::from_utf8_lossy(value).into_owned())
        });
        (name, value)
    })
}

/// The byte the host answers a [`Hello`] with when it takes the connection. One it does not take
/// just ends.
pub const TAKEN: u8 = 1;

/// The most bytes of arguments a [`LineKind::Manager`] has.
pub const ARGUMENTS: usize = 4096;

/// What the host sends of a program it runs for the guest: a kind, how many bytes follow, and these.
pub struct Said;

impl Said {
    pub const HEAD: usize = 5;
    pub const OUTPUT: u8 = 0;
    pub const ERRORS: u8 = 1;
    /// The program has ended. Four bytes follow: with what.
    pub const END: u8 = 2;

    pub fn to_bytes(kind: u8, bytes: &[u8]) -> Vec<u8> {
        let mut all = vec![kind];
        all.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        all.extend_from_slice(bytes);
        all
    }

    /// The kind and how many bytes follow.
    pub fn from_head(head: [u8; Self::HEAD]) -> (u8, usize) {
        let [kind, len @ ..] = head;
        (kind, u32::from_le_bytes(len) as usize)
    }
}

/// The host asks the guest's process to run a function of its own, over the process's line, and
/// waits for the answer: one word, which the function returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ask {
    /// What the guest knows the function by.
    pub id: u64,
    /// What the function is given: two words, each what its kind of function takes.
    pub given: [u64; 2],
}

impl Ask {
    pub const LEN: usize = 24;

    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        for (at, word) in [self.id, self.given[0], self.given[1]]
            .into_iter()
            .enumerate()
        {
            bytes[at * 8..at * 8 + 8].copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8; Self::LEN]) -> Self {
        let word = |at: usize| {
            let mut word = [0; 8];
            word.copy_from_slice(&bytes[at * 8..at * 8 + 8]);
            u64::from_le_bytes(word)
        };
        Self {
            id: word(0),
            given: [word(1), word(2)],
        }
    }
}

/// Which function `cuGetProcAddress` gives: the export's name, `Err(true)` when the name is known
/// and the version asked for is older than it, `Err(false)` when it is not known.
///
/// `per_thread` is whether the caller's default stream is its thread's own.
pub fn address(name: &str, version: i32, per_thread: bool) -> Result<&'static str, bool> {
    let line = CUDA_ADDRESSES
        .lines()
        .filter(|line| !line.starts_with('#'))
        .find(|line| line.split(' ').next() == Some(name))
        .ok_or(false)?;
    // The line is the name, what it is by version, and after a bar what it is for a caller
    // whose default stream is its thread's own when that differs.
    let rest = line[name.len()..].trim_start();
    let (common, own) = rest.split_once(" | ").unwrap_or((rest, rest));
    let versions = if per_thread { own } else { common };
    versions
        .split(' ')
        .filter_map(|entry| entry.split_once(':'))
        .find(|(since, _)| since.parse().is_ok_and(|since: i32| version >= since))
        .map(|(_, export)| export)
        .ok_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_a_hello_says_what_was_said() {
        let hello = Hello {
            library: Library::Nvml,
            line: LineKind::Thread,
            hash: 7,
            key: [1, u64::MAX],
        };
        let bytes = hello.to_bytes(0x6000_0000_0000);
        assert_eq!(Hello::from_bytes(&bytes), Some((hello, 0x6000_0000_0000)));
        assert_eq!(Hello::from_bytes(&[0; Hello::LEN]), None);
        let manager = Hello {
            line: LineKind::Manager,
            ..hello
        };
        assert_eq!(Hello::from_bytes(&manager.to_bytes(3)), Some((manager, 3)));
    }

    #[test]
    fn lfr8_what_a_program_of_the_host_said_comes_whole() {
        let said = Said::to_bytes(Said::ERRORS, b"no");
        let (head, rest) = said.split_at(Said::HEAD);
        assert_eq!(Said::from_head(head.try_into().unwrap()), (Said::ERRORS, 2));
        assert_eq!(rest, b"no");
    }

    #[test]
    fn lfr8_the_driver_gets_the_variables_of_the_program_and_no_others() {
        let given = environment(|name| match name {
            "CUDA_VISIBLE_DEVICES" => Some(String::new()),
            "CUDA_LAUNCH_BLOCKING" => Some("1".into()),
            _ => None,
        });
        let mut with_more = b"PATH=x\0".to_vec();
        with_more.extend_from_slice(&given);
        let got: Vec<_> = variables(&with_more)
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        assert_eq!(
            got,
            [
                ("CUDA_LAUNCH_BLOCKING", "1".to_owned()),
                ("CUDA_VISIBLE_DEVICES", String::new()),
            ]
        );
    }

    #[test]
    fn lfr8_the_version_asked_for_chooses_the_versioned_function() {
        assert_eq!(address("cuMemAlloc", 12000, false), Ok("cuMemAlloc_v2"));
        assert_eq!(address("cuMemAlloc", 2000, false), Ok("cuMemAlloc"));
        assert_eq!(address("cuMemAlloc", 1000, false), Err(true));
        assert_eq!(address("cuNoSuchCall", 12000, false), Err(false));
        let captured = |version| address("cuStreamGetCaptureInfo", version, true);
        assert_eq!(captured(12030), Ok("cuStreamGetCaptureInfo_v3_ptsz"));
        assert_eq!(captured(12000), Ok("cuStreamGetCaptureInfo_v2_ptsz"));
        assert_eq!(address("cuMemcpy", 12000, true), Ok("cuMemcpy_ptds"));
        assert_eq!(address("cuMemcpy", 12000, false), Ok("cuMemcpy"));
    }

    #[test]
    fn lfr8_every_function_pytorch_calls_of_cublas_has_what_its_name_says() {
        let table = blas().unwrap();
        for name in [
            "cublasSgemm_v2",
            "cublasGemmStridedBatchedEx",
            "cublasLtMatmul",
        ] {
            assert!(table.exports(name), "{name}");
        }
        let calls = |line: &&str| {
            ["call ", "bent ", "guest "]
                .iter()
                .any(|w| line.starts_with(w))
        };
        assert_eq!(BLAS.lines().filter(calls).count(), 164 + 11 + 26);
        // A number of the program's is as long as the letter says: its own kind, or the real one.
        for line in BLAS.lines().filter(|line| line.contains("alpha: scalar")) {
            let name = line.split(' ').nth(1).unwrap();
            let kind = line.split("alpha: scalar ").nth(1).unwrap();
            let kind = kind.split(',').next().unwrap();
            let letter = name.as_bytes()["cublas".len()];
            let whole = match letter {
                b'S' => "f32",
                b'D' => "f64",
                b'C' => "cuComplex",
                _ => "cuDoubleComplex",
            };
            let half = match letter {
                b'C' => "f32",
                _ => "f64",
            };
            let real = [
                "cublasCherk_v2",
                "cublasZherk_v2",
                "cublasCher_v2",
                "cublasZher_v2",
            ];
            let real = real.contains(&name) || name.contains("sscal") || name.contains("dscal_v2");
            let real = real && name != "cublasDscal_v2";
            assert_eq!(kind, if real { half } else { whole }, "{name}");
        }
    }

    #[test]
    fn lfr8_every_function_pytorch_calls_of_cudnn_is_there_and_the_others_say_no() {
        let table = dnn().unwrap();
        let there = |line: &&str| {
            let mut ways = ["call ", "bent ", "guest "].iter();
            ways.any(|way| line.starts_with(way))
        };
        // PyTorch's, and the one that ends a handle.
        assert_eq!(DNN.lines().filter(there).count(), 84 + 1 + 20);
        for name in [
            "cudnnBackendExecute",
            "cudnnRNNForward",
            "cudnnFusedOpsExecute",
        ] {
            assert!(table.exports(name), "{name}");
        }
        assert!(!table.exports("execute"));
    }

    #[test]
    fn lfr8_a_library_of_a_program_says_which_cuda_it_was_made_with() {
        let of = Family::of_library;
        assert_eq!(of("libcudart.so.13"), Some(Family::Cuda13));
        assert_eq!(of("libcufft.so.11"), Some(Family::Cuda12));
        // Both have these under one name, and one of neither says nothing.
        for name in ["libcudnn.so.9", "libcusparse.so.12", "libcudart.so.14"] {
            assert_eq!(of(name), None, "{name}");
        }
        for family in Family::ALL {
            for library in 0..LIBRARIES as u32 {
                let place = family.package(library);
                assert_eq!(Family::of_package(place), Some((family, library)));
                // What it needs is there before it.
                let mut needs = PACKAGES[place as usize].needs.iter();
                assert!(needs.all(|&need| need != library && need < LIBRARIES as u32));
            }
        }
        assert_eq!(
            PACKAGES[Family::Cuda13.package(OF_DNN) as usize].name,
            "nvidia-cudnn-cu13"
        );
        assert_eq!(Family::of_package(PACKAGES.len() as u32), None);
    }

    #[test]
    fn lfr8_every_function_an_address_names_is_defined_or_said_to_be_absent() {
        let table = generate::Table::parse(CUDA).unwrap();
        for line in CUDA_ADDRESSES.lines().filter(|line| !line.starts_with('#')) {
            for export in line.split([' ', '|']).filter_map(|e| e.split_once(':')) {
                assert!(table.knows(export.1), "{} is nowhere", export.1);
            }
        }
    }
}
