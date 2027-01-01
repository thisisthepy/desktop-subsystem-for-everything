//! Which Vulkan implementation the graphics renderer runs on.
//!
//! The renderer (gfxstream) runs the guest's Vulkan calls on the host's
//! Vulkan. Most GPUs have a native Windows Vulkan driver. Some have none: Intel's Haswell and
//! Broadwell, older Snapdragons, GPU partitions of virtual machines, computers with no GPU at
//! all. For those the renderer uses Dozen, Mesa's Vulkan on Direct3D 12, from Microsoft's
//! "OpenCL, OpenGL, and Vulkan Compatibility Pack" (the package `Microsoft.D3DMappingLayers`,
//! from the Microsoft Store or winget). The project ships neither Dozen nor the DXIL validator
//! (`dxil.dll`) Dozen needs, which is partly closed source; the pack carries both and Microsoft
//! updates it.
//!
//! The rules ([`plan`]):
//!
//! - `auto` (the default): a native device when there is one, and Dozen only when there is
//!   none. Where one GPU shows both (the Vulkan loader lists the pack's Dozen beside the
//!   native driver), the native one is used, and Dozen is hidden from the renderer.
//! - `native`: never Dozen.
//! - `dozen`: only the pack's Dozen, to test and compare it on a GPU that has a native driver.
//!
//! A GPU without a Direct3D 12 driver (Intel disabled Direct3D 12 on Haswell in driver
//! 15.40.44.5107) leaves Dozen only Windows' software Direct3D 12 device, WARP: the CPU draws
//! everything. The guest then works, and the user is told once that games will be slow.
//!
//! The choice reaches only the renderer's process, through the Vulkan loader's environment
//! variables ([`DriverPlan::env`]); the computer's Vulkan setup is never changed. When nothing
//! is usable, the plan says what to install, and the window manager tells the user and the
//! service, which then says so.

use std::path::{Path, PathBuf};

use dsx_hal::render_gpu::request::{GpuRequest, Luid};

/// `VK_DRIVER_ID_MESA_DOZEN`.
pub const DOZEN_DRIVER_ID: u32 = 23;

/// What Dozen calls each of its devices: "Microsoft Direct3D12 (<the adapter's name>)".
pub const DOZEN_NAME_PREFIX: &str = "Microsoft Direct3D12 (";

/// The package family of Microsoft's OpenCL, OpenGL, and Vulkan Compatibility Pack.
pub const PACK_FAMILY: &str = "Microsoft.D3DMappingLayers_8wekyb3d8bbwe";

/// Where the user gets the pack: the Microsoft Store page, and winget.
pub const PACK_STORE_LINK: &str = "ms-windows-store://pdp/?ProductId=9NQPSL29BFFF";
pub const PACK_WEB_LINK: &str = "https://apps.microsoft.com/detail/9NQPSL29BFFF";
pub const PACK_WINGET_ID: &str = "Microsoft.OpenCLGLVulkanCompatibilityPack";

/// `VkPhysicalDeviceType`.
pub const DEVICE_TYPE_INTEGRATED: u32 = 1;
pub const DEVICE_TYPE_DISCRETE: u32 = 2;
pub const DEVICE_TYPE_CPU: u32 = 4;

/// The gfxstream feature that allocates guest memory from host memory it imports
/// (`VK_EXT_external_memory_host`), off where the device cannot import it.
pub const NO_HOST_MEMORY_IMPORT: &str = "VulkanAllocateHostMemory:disabled";

/// The user's `vulkan_driver` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VulkanDriverSetting {
    #[default]
    Auto,
    Native,
    Dozen,
}

impl VulkanDriverSetting {
    /// Reads the setting as the service keeps it. Anything else reads as `auto`, the default.
    pub fn parse(value: &str) -> VulkanDriverSetting {
        match value.trim().to_ascii_lowercase().as_str() {
            "native" => VulkanDriverSetting::Native,
            "dozen" => VulkanDriverSetting::Dozen,
            _ => VulkanDriverSetting::Auto,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            VulkanDriverSetting::Auto => "auto",
            VulkanDriverSetting::Native => "native",
            VulkanDriverSetting::Dozen => "dozen",
        }
    }
}

/// One Vulkan physical device the loader lists.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VulkanDevice {
    /// `VkPhysicalDeviceProperties::deviceName`.
    pub name: String,
    /// `VkPhysicalDeviceIDProperties::deviceLUID`, when valid.
    pub luid: Option<Luid>,
    /// `VkPhysicalDeviceDriverProperties::driverID`, when the device reports it.
    pub driver_id: Option<u32>,
    /// `VkPhysicalDeviceLayeredDriverPropertiesMSFT::underlyingAPI` is Direct3D 12.
    pub layered_on_d3d12: bool,
    /// `VkPhysicalDeviceType`.
    pub device_type: u32,
    /// Whether the device has `VK_EXT_external_memory_host`.
    pub external_memory_host: bool,
}

impl VulkanDevice {
    /// Whether it is Dozen.
    pub fn is_dozen(&self) -> bool {
        self.driver_id == Some(DOZEN_DRIVER_ID) || self.name.starts_with(DOZEN_NAME_PREFIX)
    }

    /// Whether the CPU draws for it.
    pub fn on_cpu(&self) -> bool {
        self.device_type == DEVICE_TYPE_CPU
    }

    /// Whether it is a native driver of a GPU: not Dozen, not another driver layered on
    /// Direct3D 12, and not a CPU implementation (which cannot take the task windows'
    /// Direct3D 11 textures).
    pub fn is_native(&self) -> bool {
        !self.is_dozen() && !self.layered_on_d3d12 && !self.on_cpu()
    }

    fn describe(&self) -> String {
        match self.luid {
            Some(luid) => format!("{} (LUID {luid})", self.name),
            None => self.name.clone(),
        }
    }
}

/// The pack's Dozen driver manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackIcd {
    /// The ICD JSON that names Dozen's library.
    pub manifest: PathBuf,
}

impl PackIcd {
    /// The manifest's file name, which the loader's driver filters match.
    pub fn file_name(&self) -> String {
        // Split on both separators: the manifest path is a Windows path, whichever system
        // reads it (a host that is not Windows only runs the tests).
        let path = self.manifest.to_string_lossy();
        path.rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_string()
    }
}

/// What the renderer found before it chose.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    /// The devices the loader lists: the system's drivers, and the pack's Dozen when the pack
    /// is installed (whether the loader found it itself or it was added for the look).
    pub devices: Vec<VulkanDevice>,
    /// Whether the loader lists Dozen with the system's drivers alone, without being told of
    /// the pack: then Dozen must be hidden to keep it from the renderer.
    pub system_lists_dozen: bool,
    /// The pack's Dozen manifest, when the pack is installed.
    pub pack: Option<PackIcd>,
    /// A Vulkan loader found outside the system's search (in the pack), when the system has
    /// none.
    pub loader: Option<PathBuf>,
    /// Why the devices could not be listed at all (no Vulkan loader, or it failed).
    pub failure: Option<String>,
    /// The drivers the renderer's own environment already names (`VK_DRIVER_FILES` or
    /// `VK_ICD_FILENAMES`, as a test running the renderer on a software Vulkan sets them):
    /// they are taken as they are, whatever the setting says, unless the process runs
    /// elevated ([`Found::elevated`]), when the loader ignores them.
    pub driver_override: Option<String>,
    /// Whether the process runs elevated (at high integrity or above, as an administrator's
    /// elevated program or SYSTEM does). The Khronos Vulkan loader then ignores the variables
    /// that name driver and layer files (`VK_DRIVER_FILES`, `VK_ICD_FILENAMES`,
    /// `VK_ADD_DRIVER_FILES` and the layer paths), so that an elevated program does not load
    /// a library a normal user's environment points at. It lists only the drivers registered
    /// with Windows: `HKLM\SOFTWARE\Khronos\Vulkan\Drivers`, the display drivers' own entries,
    /// and the Compatibility Pack's package registration.
    pub elevated: bool,
    /// Whether every driver manifest [`Found::driver_override`] names is also an enabled
    /// driver under `HKLM\SOFTWARE\Khronos\Vulkan\Drivers`. An elevated process's loader lists
    /// those drivers itself, so naming them still holds, as on a test machine that runs
    /// elevated and registers its software Vulkan there.
    pub override_registered: bool,
}

/// What an elevated process is told: why the environment does not reach the loader.
fn elevated_note(drivers: &str) -> String {
    format!(
        "this process runs elevated (as an administrator), so the Vulkan loader ignores \
         VK_DRIVER_FILES and VK_ICD_FILENAMES ({drivers}) and lists only the drivers \
         registered with Windows"
    )
}

/// Which Vulkan the renderer runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverOutcome {
    Native,
    Dozen,
    DozenOnCpu,
    /// Nothing usable: the renderer renders nothing.
    None,
}

/// What the renderer does: the environment it starts gfxstream with, the request that replaces
/// the render GPU setting's when one is needed, the gfxstream features it turns off, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverPlan {
    pub outcome: DriverOutcome,
    /// The device the renderer is expected to run on.
    pub device: Option<VulkanDevice>,
    /// Variables set in the renderer's process before gfxstream loads the Vulkan loader.
    pub env: Vec<(String, String)>,
    /// A request that replaces the render GPU setting's, when the devices need one.
    pub request: Option<GpuRequest>,
    /// gfxstream renderer features (`Name:disabled`).
    pub features: Vec<String>,
    /// Why, in a sentence for the log and the user.
    pub reason: String,
}

/// What the user is told to do when nothing is usable.
pub fn install_guidance() -> String {
    format!(
        "install Microsoft's \"OpenCL, OpenGL, and Vulkan Compatibility Pack\" from the \
         Microsoft Store ({PACK_WEB_LINK}) or with `winget install {PACK_WINGET_ID}`, then \
         sign out and in again, or update the GPU driver to one with Vulkan"
    )
}

/// The device `request` would pick among `devices`, as gfxstream's rules pick it: the one the
/// request names when there is one, else gfxstream's ranking (a discrete GPU, then an
/// integrated one, then anything else, the CPU last).
fn expected(devices: &[&VulkanDevice], request: &GpuRequest) -> Option<VulkanDevice> {
    let named = match request {
        GpuRequest::Luid(luid) => devices.iter().find(|d| d.luid == Some(*luid)),
        GpuRequest::Integrated => devices
            .iter()
            .find(|d| d.device_type == DEVICE_TYPE_INTEGRATED),
        GpuRequest::Discrete => devices
            .iter()
            .find(|d| d.device_type == DEVICE_TYPE_DISCRETE),
        GpuRequest::Named(name) => {
            let name = name.to_lowercase();
            devices
                .iter()
                .find(|d| d.name.to_lowercase().contains(&name))
        }
        GpuRequest::Ranking => None,
    };
    let rank = |d: &VulkanDevice| match d.device_type {
        DEVICE_TYPE_DISCRETE => 3,
        DEVICE_TYPE_INTEGRATED => 2,
        DEVICE_TYPE_CPU => 0,
        _ => 1,
    };
    // Of devices that rank the same, the first the loader lists.
    named
        .or_else(|| devices.iter().rev().max_by_key(|d| rank(d)))
        .map(|d| (*d).clone())
}

/// The native device a request that cannot be trusted to skip Dozen is pinned to: the
/// native one it would pick, by its LUID. `None` when the request already names a LUID a
/// native device has (the loader orders a native device before Dozen on the same GPU) or no
/// native device has a LUID.
pub fn native_pin(request: &GpuRequest, devices: &[VulkanDevice]) -> Option<GpuRequest> {
    let natives: Vec<&VulkanDevice> = devices.iter().filter(|d| d.is_native()).collect();
    if let GpuRequest::Luid(luid) = request {
        if natives.iter().any(|d| d.luid == Some(*luid)) {
            return None;
        }
    }
    expected(&natives, request)
        .and_then(|device| device.luid)
        .map(GpuRequest::Luid)
}

/// Chooses the Vulkan implementation for `setting` from what was `found`, for the render GPU
/// `request`.
pub fn plan(setting: VulkanDriverSetting, found: &Found, request: &GpuRequest) -> DriverPlan {
    let mut plan = choose(setting, found, request);
    if found.elevated && !found.override_registered {
        if let Some(drivers) = &found.driver_override {
            plan.reason = format!("{}; {}", elevated_note(drivers), plan.reason);
        }
    }
    plan
}

fn choose(setting: VulkanDriverSetting, found: &Found, request: &GpuRequest) -> DriverPlan {
    let natives: Vec<&VulkanDevice> = found.devices.iter().filter(|d| d.is_native()).collect();
    let dozens: Vec<&VulkanDevice> = found.devices.iter().filter(|d| d.is_dozen()).collect();
    let mut env = Vec::new();
    if let Some(loader) = &found.loader {
        env.push((
            "ANDROID_EMU_VK_LOADER_PATH".to_string(),
            loader.display().to_string(),
        ));
    }
    let none = |reason: String| DriverPlan {
        outcome: DriverOutcome::None,
        device: None,
        env: Vec::new(),
        request: None,
        features: Vec::new(),
        reason,
    };
    let listed = || {
        if found.devices.is_empty() {
            "the Vulkan loader lists no device".to_string()
        } else {
            format!(
                "the Vulkan loader lists {}",
                found
                    .devices
                    .iter()
                    .map(VulkanDevice::describe)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    };

    // An elevated process's loader ignores the drivers the environment names: what it lists
    // is judged like any other list below, unless those drivers are registered with Windows,
    // when the loader lists them all the same.
    if let (Some(drivers), false) = (
        &found.driver_override,
        found.elevated && !found.override_registered,
    ) {
        let all: Vec<&VulkanDevice> = found.devices.iter().collect();
        let Some(device) = expected(&all, request) else {
            return none(format!(
                "the environment names the Vulkan drivers ({drivers}), and {}",
                match &found.failure {
                    Some(failure) => failure.clone(),
                    None => listed(),
                }
            ));
        };
        return DriverPlan {
            outcome: match (device.is_dozen(), device.on_cpu()) {
                (true, true) => DriverOutcome::DozenOnCpu,
                (true, false) => DriverOutcome::Dozen,
                _ => DriverOutcome::Native,
            },
            reason: format!(
                "the environment names the Vulkan drivers ({drivers}), so the Vulkan driver \
                 setting {} is not applied: rendering on {}",
                setting.name(),
                device.describe()
            ),
            features: if device.is_dozen() && !device.external_memory_host {
                vec![NO_HOST_MEMORY_IMPORT.to_string()]
            } else {
                Vec::new()
            },
            device: Some(device),
            env,
            request: None,
        };
    }

    let use_native = match setting {
        VulkanDriverSetting::Native => true,
        VulkanDriverSetting::Auto => !natives.is_empty(),
        VulkanDriverSetting::Dozen => false,
    };
    if use_native {
        let Some(device) = expected(&natives, request) else {
            let why = match &found.failure {
                Some(failure) => failure.clone(),
                None => listed(),
            };
            return none(format!(
                "the Vulkan driver setting is native, and no GPU has a native Vulkan driver \
                 ({why}); set it to auto to use Dozen, or update the GPU driver"
            ));
        };
        let mut request_override = None;
        if found.system_lists_dozen {
            // The loader lists the pack's Dozen beside the native drivers: hidden, so that no
            // rule of the render GPU setting picks it. The filter names the manifest's file.
            let filter = found
                .pack
                .as_ref()
                .map(PackIcd::file_name)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "*dzn*".to_string());
            env.push(("VK_LOADER_DRIVERS_DISABLE".to_string(), filter));
            // A loader older than that filter still lists Dozen; pinning the native device's
            // LUID keeps the renderer off it, since the loader orders a native device first.
            request_override = native_pin(request, &found.devices);
        }
        let others = if dozens.is_empty() {
            String::new()
        } else {
            "; Dozen is hidden from the renderer, since the native driver comes first".into()
        };
        return DriverPlan {
            outcome: DriverOutcome::Native,
            reason: format!(
                "Vulkan driver setting {}: rendering on {} through its native Vulkan driver{others}",
                setting.name(),
                device.describe()
            ),
            device: Some(device),
            env,
            request: request_override,
            features: Vec::new(),
        };
    }

    // Dozen: forced, or no native device.
    let Some(device) = expected(&dozens, request) else {
        let what = match setting {
            VulkanDriverSetting::Dozen => "the Vulkan driver setting is dozen, but",
            _ => "no GPU has a Vulkan driver that can be used:",
        };
        if let (true, None, Some(pack)) = (found.elevated, &found.failure, &found.pack) {
            // The pack's Dozen reaches the loader only through VK_ADD_DRIVER_FILES or
            // VK_DRIVER_FILES when the loader does not find it itself, and an elevated
            // process's loader ignores both. Installing the pack again would not help.
            return none(format!(
                "{what} {}; the Compatibility Pack is installed ({}), but this process runs \
                 elevated (as an administrator), so the Vulkan loader ignores \
                 VK_ADD_DRIVER_FILES and VK_DRIVER_FILES, and Dozen cannot be added through \
                 the environment; the loader does not find the pack's Dozen by itself (it is \
                 registered neither under HKLM\\SOFTWARE\\Khronos\\Vulkan\\Drivers nor through \
                 the pack's own package registration); run it without administrator rights",
                listed(),
                pack.manifest.display()
            ));
        }
        let why = match (&found.failure, &found.pack) {
            (Some(failure), _) => failure.clone(),
            (None, None) => format!(
                "{}, and the Compatibility Pack that carries Dozen (Vulkan on Direct3D 12) is \
                 not installed",
                listed()
            ),
            (None, Some(pack)) => format!(
                "{}; the Compatibility Pack is installed ({}), but its Dozen found no \
                 Direct3D 12 device",
                listed(),
                pack.manifest.display()
            ),
        };
        return none(format!("{what} {why}; {}", install_guidance()));
    };
    let mut request_override = None;
    match &found.pack {
        Some(pack) if !found.elevated => {
            // Only the pack's Dozen: every other driver is out of the renderer's sight.
            let manifest = pack.manifest.display().to_string();
            env.push(("VK_DRIVER_FILES".to_string(), manifest.clone()));
            env.push(("VK_ICD_FILENAMES".to_string(), manifest));
        }
        _ if !natives.is_empty() => {
            // A Dozen the system lists beside native drivers, without the pack or in an
            // elevated process (whose loader ignores VK_DRIVER_FILES, so the other drivers
            // cannot be hidden): only its name tells it apart.
            request_override = Some(GpuRequest::Named(match device.luid {
                Some(_) => device.name.clone(),
                None => DOZEN_NAME_PREFIX.to_string(),
            }));
        }
        _ => {}
    }
    let features = if dozens.iter().any(|d| !d.external_memory_host) {
        vec![NO_HOST_MEMORY_IMPORT.to_string()]
    } else {
        Vec::new()
    };
    let (outcome, why) = if device.on_cpu() {
        (
            DriverOutcome::DozenOnCpu,
            "no GPU has a Direct3D 12 driver, so Dozen runs on Windows' software Direct3D 12 \
             device and the CPU draws everything; games will be slow",
        )
    } else if setting == VulkanDriverSetting::Dozen {
        (
            DriverOutcome::Dozen,
            "the Vulkan driver setting asks for Dozen",
        )
    } else {
        (DriverOutcome::Dozen, "no GPU has a native Vulkan driver")
    };
    DriverPlan {
        outcome,
        reason: format!(
            "Vulkan driver setting {}: rendering on {} through Dozen (Vulkan on Direct3D 12): \
             {why}",
            setting.name(),
            device.describe()
        ),
        device: Some(device),
        env,
        request: request_override,
        features,
    }
}

/// The Vulkan loader's filter that keeps only the drivers whose manifest file names it lists
/// (Khronos loader 1.3.234 and later; an older loader ignores it and loads every driver, as
/// before).
pub const DRIVERS_SELECT: &str = "VK_LOADER_DRIVERS_SELECT";

/// The Vulkan loader's filter that leaves out the layers it names (the same loaders as
/// [`DRIVERS_SELECT`]).
pub const LAYERS_DISABLE: &str = "VK_LOADER_LAYERS_DISABLE";

/// The [`LAYERS_DISABLE`] value for the layers no program asked for. A display driver may
/// register such layers beside its Vulkan driver, for every Vulkan program and every GPU, and
/// [`DRIVERS_SELECT`] does not cover them: NVIDIA's are in its OpenGL driver, which they
/// brought into a renderer that draws on another GPU.
pub const IMPLICIT_LAYERS: &str = "~implicit~";

/// The [`DRIVERS_SELECT`] value that keeps only the driver manifests `manifests` (paths or file
/// names): their file names, each once, comma-separated. `None` when there is none.
pub fn drivers_select(manifests: &[String]) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    for manifest in manifests {
        // Split on both separators: a Windows path, whichever system reads it.
        let name = manifest
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .trim();
        // A comma or a glob character would make the filter mean something else.
        if name.is_empty() || name.contains([',', '*']) {
            continue;
        }
        if !names.iter().any(|known| known.eq_ignore_ascii_case(name)) {
            names.push(name.to_string());
        }
    }
    (!names.is_empty()).then(|| names.join(","))
}

/// Whether a look made with the loader kept to the requested adapter's own drivers serves the
/// request for `luid`: it listed a native device on that adapter, which the plan then picks as
/// a look at every driver would. A look that failed, or one whose drivers the environment
/// names, does not.
pub fn narrowed_look_serves(found: &Found, luid: Luid) -> bool {
    found.failure.is_none()
        && found.driver_override.is_none()
        && found
            .devices
            .iter()
            .any(|device| device.is_native() && device.luid == Some(luid))
}

/// What a look with the loader kept to `select` says in the log. An elevated process's loader
/// and one older than the filter list every driver all the same; the devices they list from
/// another driver than that of the GPU `luid` tell.
pub fn narrowed_note(found: &Found, select: &str, luid: Luid) -> String {
    let own = (found.devices.iter())
        .find(|device| device.is_native() && device.luid == Some(luid))
        .and_then(|device| device.driver_id);
    // Another GPU of the same maker comes with the same driver.
    let others: Vec<String> = (found.devices.iter())
        .filter(|device| !device.is_native() || device.driver_id != own)
        .map(VulkanDevice::describe)
        .collect();
    if others.is_empty() && !found.elevated {
        return format!(
            "the renderer loads only the Vulkan driver of the GPU it renders on ({select}); \
             no other GPU's driver is loaded"
        );
    }
    let why = if found.elevated {
        "this process runs elevated (as an administrator), so the Vulkan loader ignores the \
         filter; run it without administrator rights"
    } else {
        "the Vulkan loader does not follow the filter"
    };
    let others = if others.is_empty() {
        String::new()
    } else {
        format!(", and it lists {} besides", others.join(", "))
    };
    format!(
        "the renderer asks for only the Vulkan driver of the GPU it renders on ({select}), but \
         other drivers may be loaded: {why}{others}"
    )
}

/// Keeps gfxstream's loader to the drivers `select` names (the GPU's own, as a narrowed look
/// found it) and to no layer that nothing asked for, so no other GPU's driver is loaded into
/// the renderer: on a computer with two GPUs, the one it does not render on kept its driver's
/// data in the renderer's memory and could be woken. Only a native plan is kept so, and never
/// one whose environment already names the drivers. Returns whether it was.
pub fn keep_only(plan: &mut DriverPlan, select: &str) -> bool {
    if plan.outcome != DriverOutcome::Native
        || select.is_empty()
        || plan
            .env
            .iter()
            .any(|(name, _)| name == "VK_DRIVER_FILES" || name == "VK_ICD_FILENAMES")
    {
        return false;
    }
    plan.env
        .push((DRIVERS_SELECT.to_string(), select.to_string()));
    plan.env
        .push((LAYERS_DISABLE.to_string(), IMPLICIT_LAYERS.to_string()));
    true
}

/// What the renderer runs on once gfxstream has chosen its device (`gpu_name`, `gpu_luid`):
/// the plan's outcome, corrected by the device it actually took.
pub fn outcome_for(
    plan: &DriverPlan,
    found: &Found,
    gpu_name: Option<&str>,
    gpu_luid: Option<Luid>,
) -> DriverOutcome {
    if plan.outcome == DriverOutcome::None {
        return DriverOutcome::None;
    }
    let Some(name) = gpu_name else {
        return plan.outcome;
    };
    let taken = found
        .devices
        .iter()
        .find(|d| d.name == name && (gpu_luid.is_none() || d.luid == gpu_luid))
        .or_else(|| found.devices.iter().find(|d| d.name == name));
    match taken {
        Some(device) if device.is_dozen() && device.on_cpu() => DriverOutcome::DozenOnCpu,
        Some(device) if device.is_dozen() => DriverOutcome::Dozen,
        Some(_) => DriverOutcome::Native,
        None => plan.outcome,
    }
}

/// Finds the pack's Dozen manifest among `files` (each a JSON file's path and text): the
/// driver manifest whose library is Dozen's (`vulkan_dzn.dll`, or any library with `dzn` in
/// its name).
pub fn dozen_manifest_among(files: &[(PathBuf, String)]) -> Option<PackIcd> {
    files.iter().find_map(|(path, text)| {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        let library = value.get("ICD")?.get("library_path")?.as_str()?;
        let file = Path::new(&library.replace('\\', "/"))
            .file_name()?
            .to_string_lossy()
            .to_lowercase();
        file.contains("dzn").then(|| PackIcd {
            manifest: path.clone(),
        })
    })
}

/// The folders of the pack to look in, under its install folder: the folder itself and the
/// one for this computer's architecture.
pub fn pack_folders(root: &Path) -> Vec<PathBuf> {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    vec![
        root.to_path_buf(),
        root.join(arch),
        root.join("vulkan"),
        root.join(arch).join("vulkan"),
    ]
}

/// The pack's Dozen manifest under `root`, its install folder.
pub fn find_pack_manifest(root: &Path) -> Option<PackIcd> {
    let mut files = Vec::new();
    for dir in pack_folders(root) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_json = path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
            if !is_json {
                continue;
            }
            // A driver manifest is small; anything large is not one.
            if entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX) > 64 * 1024 {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                files.push((path, text));
            }
        }
    }
    dozen_manifest_among(&files)
}

/// A Vulkan loader in the pack, for a computer whose system has none.
pub fn pack_loader(root: &Path) -> Option<PathBuf> {
    pack_folders(root)
        .into_iter()
        .map(|dir| dir.join("vulkan-1.dll"))
        .find(|path| path.is_file())
}

#[cfg(windows)]
pub use probe::{
    adapter_driver_manifests, find_compatibility_pack, has_loader, look, look_for, look_with,
    runs_elevated, KeptDrivers,
};

#[cfg(windows)]
#[path = "vulkan_driver/probe.mingw.rs"]
mod probe;

#[cfg(test)]
mod tests {
    use super::*;

    const ARC: Luid = Luid([1, 0, 0, 0, 0, 0, 0, 0]);
    const RTX: Luid = Luid([2, 0, 0, 0, 0, 0, 0, 0]);
    const HD5500: Luid = Luid([3, 0, 0, 0, 0, 0, 0, 0]);
    const WARP: Luid = Luid([9, 0, 0, 0, 0, 0, 0, 0]);

    fn native(name: &str, luid: Luid, device_type: u32) -> VulkanDevice {
        VulkanDevice {
            name: name.into(),
            luid: Some(luid),
            driver_id: Some(1),
            device_type,
            external_memory_host: true,
            ..VulkanDevice::default()
        }
    }

    fn dozen(adapter: &str, luid: Luid, device_type: u32) -> VulkanDevice {
        VulkanDevice {
            name: format!("{DOZEN_NAME_PREFIX}{adapter})"),
            luid: Some(luid),
            driver_id: Some(DOZEN_DRIVER_ID),
            layered_on_d3d12: true,
            device_type,
            external_memory_host: false,
        }
    }

    fn pack() -> PackIcd {
        PackIcd {
            manifest: PathBuf::from(r"C:\Program Files\WindowsApps\Pack\dzn_icd.x86_64.json"),
        }
    }

    fn env_of<'a>(plan: &'a DriverPlan, name: &str) -> Option<&'a str> {
        plan.env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// A GPU whose driver the Vulkan loader finds has registered that driver with Windows. A
    /// computer with no such GPU, as CI's are, has nothing to check.
    #[cfg(windows)]
    #[test]
    fn nfr1_the_display_drivers_of_this_computer_name_their_manifests() {
        for device in look().devices.iter().filter(|device| device.is_native()) {
            let Some(luid) = device.luid else { continue };
            let manifests = adapter_driver_manifests(luid);
            assert!(
                !manifests.is_empty() && manifests.iter().all(|path| path.ends_with(".json")),
                "{} names {manifests:?}",
                device.describe()
            );
        }
    }

    /// Whoever makes the next instance finds the drivers of the look still loaded, so that they
    /// start once. Without a driver there is nothing to keep.
    #[cfg(windows)]
    #[test]
    fn nfr4_a_look_gives_its_drivers_still_loaded() {
        let (found, _, kept) = look_for(VulkanDriverSetting::Auto, &GpuRequest::Ranking);
        if found.devices.iter().any(|device| device.is_native()) {
            assert!(kept.is_some(), "{:?}", found.devices);
        }
        if found.failure.is_some() {
            assert!(kept.is_none());
        }
    }

    #[test]
    fn nfr1_the_loader_filter_names_the_gpus_own_manifests_once() {
        let manifests = vec![
            r"C:\Windows\System32\DriverStore\FileRepository\iigd_dch.inf_amd64_9a6d\igvk64.json"
                .to_string(),
            r"C:\Windows\System32\DriverStore\FileRepository\iigd_dch.inf_amd64_9a6d\IGVK64.json"
                .to_string(),
            "igvk32.json".to_string(),
        ];
        assert_eq!(
            drivers_select(&manifests).as_deref(),
            Some("igvk64.json,igvk32.json")
        );
        assert_eq!(drivers_select(&[]), None);
        // Nothing that would change what the filter means.
        assert_eq!(
            drivers_select(&["".to_string(), "a,b.json".to_string(), "*.json".to_string()]),
            None
        );
    }

    #[test]
    fn nfr1_a_look_kept_to_the_gpus_drivers_stands_only_when_it_found_that_gpu() {
        let arc = native("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED);
        let found = Found {
            devices: vec![arc.clone()],
            ..Found::default()
        };
        assert!(narrowed_look_serves(&found, ARC));
        // Another GPU's device, or only Dozen on that GPU, would not be what the full look picks.
        assert!(!narrowed_look_serves(&found, RTX));
        let only_dozen = Found {
            devices: vec![dozen(
                "Intel(R) Arc(TM) Graphics",
                ARC,
                DEVICE_TYPE_INTEGRATED,
            )],
            ..Found::default()
        };
        assert!(!narrowed_look_serves(&only_dozen, ARC));
        let failed = Found {
            devices: vec![arc.clone()],
            failure: Some("no Vulkan loader".into()),
            ..Found::default()
        };
        assert!(!narrowed_look_serves(&failed, ARC));
        let named = Found {
            devices: vec![arc],
            driver_override: Some(r"C:\lavapipe\lvp_icd.json".into()),
            ..Found::default()
        };
        assert!(!narrowed_look_serves(&named, ARC));
    }

    #[test]
    fn nfr1_only_the_gpus_own_driver_reaches_gfxstreams_loader() {
        // Intel renders; NVIDIA's driver is never loaded into the renderer.
        let found = Found {
            devices: vec![native(
                "Intel(R) Arc(TM) Graphics",
                ARC,
                DEVICE_TYPE_INTEGRATED,
            )],
            ..Found::default()
        };
        let mut native_plan = plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Luid(ARC));
        let reason = native_plan.reason.clone();
        assert!(keep_only(&mut native_plan, "igvk64.json"));
        assert_eq!(env_of(&native_plan, DRIVERS_SELECT), Some("igvk64.json"));
        // Nor the layers another GPU's driver registers for every Vulkan program.
        assert_eq!(env_of(&native_plan, LAYERS_DISABLE), Some("~implicit~"));
        // The reason the user is shown stays as it was.
        assert_eq!(native_plan.reason, reason);
        assert_eq!(native_plan.outcome, DriverOutcome::Native);

        // Dozen, or drivers the environment names, are left as they are.
        let mut dozen_plan = DriverPlan {
            outcome: DriverOutcome::Dozen,
            ..native_plan.clone()
        };
        dozen_plan.env.clear();
        assert!(!keep_only(&mut dozen_plan, "igvk64.json"));
        assert!(dozen_plan.env.is_empty());
        let mut named = native_plan.clone();
        named.env = vec![("VK_DRIVER_FILES".into(), r"C:\Pack\dzn_icd.json".into())];
        assert!(!keep_only(&mut named, "igvk64.json"));
        assert_eq!(env_of(&named, DRIVERS_SELECT), None);
    }

    #[test]
    fn nfr1_the_log_says_no_other_driver_is_loaded_only_when_none_is() {
        let arc = native("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED);
        let kept = Found {
            devices: vec![arc.clone()],
            ..Found::default()
        };
        let note = narrowed_note(&kept, "igvk64.json", ARC);
        assert!(note.contains("no other GPU's driver is loaded"), "{note}");

        // An elevated process: the loader ignores the filter, even when nothing else shows.
        let elevated = Found {
            elevated: true,
            ..kept.clone()
        };
        let note = narrowed_note(&elevated, "igvk64.json", ARC);
        assert!(!note.contains("no other GPU's driver"), "{note}");
        assert!(note.contains("administrator"), "{note}");

        // What a loader that ignores the filter lists besides is named.
        let nvidia = VulkanDevice {
            driver_id: Some(4),
            ..native("NVIDIA GeForce RTX 5070", RTX, 2)
        };
        for other in [
            nvidia,
            dozen("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED),
        ] {
            let name = other.name.clone();
            let ignored = Found {
                devices: vec![arc.clone(), other],
                ..Found::default()
            };
            let note = narrowed_note(&ignored, "igvk64.json", ARC);
            assert!(!note.contains("no other GPU's driver"), "{note}");
            assert!(note.contains(&name), "{note}");
        }
    }

    /// On a computer whose GPU has a native driver, the look the renderer makes lists the
    /// devices of that driver and nothing else.
    #[cfg(windows)]
    #[test]
    fn nfr1_the_renderers_look_lists_only_its_gpu() {
        if runs_elevated() {
            return;
        }
        let gpus = look().devices;
        for gpu in gpus.iter().filter(|device| device.is_native()) {
            let Some(luid) = gpu.luid else { continue };
            let (found, select, _kept) =
                look_for(VulkanDriverSetting::Auto, &GpuRequest::Luid(luid));
            if select.is_none() {
                continue;
            }
            assert!(
                (found.devices.iter())
                    .all(|device| device.is_native() && device.driver_id == gpu.driver_id),
                "{:?}",
                found.devices
            );
        }
    }

    #[test]
    fn pr3_a_native_device_is_used_and_nothing_changes_the_loader() {
        let found = Found {
            devices: vec![native(
                "Intel(R) Arc(TM) Graphics",
                ARC,
                DEVICE_TYPE_INTEGRATED,
            )],
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Luid(ARC));
        assert_eq!(plan.outcome, DriverOutcome::Native);
        assert!(plan.env.is_empty(), "{:?}", plan.env);
        assert_eq!(plan.request, None);
        assert!(plan.features.is_empty());
        assert!(
            plan.reason.contains("native Vulkan driver"),
            "{}",
            plan.reason
        );
    }

    #[test]
    fn pr3_native_comes_first_when_the_same_gpu_shows_dozen_too() {
        let found = Found {
            devices: vec![
                native("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED),
                dozen("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED),
            ],
            system_lists_dozen: true,
            pack: Some(pack()),
            ..Found::default()
        };
        for request in [
            GpuRequest::Luid(ARC),
            GpuRequest::Integrated,
            GpuRequest::Ranking,
        ] {
            let plan = plan(VulkanDriverSetting::Auto, &found, &request);
            assert_eq!(plan.outcome, DriverOutcome::Native);
            assert_eq!(
                plan.device.as_ref().unwrap().name,
                "Intel(R) Arc(TM) Graphics"
            );
            assert_eq!(
                env_of(&plan, "VK_LOADER_DRIVERS_DISABLE"),
                Some("dzn_icd.x86_64.json"),
                "Dozen is hidden from the renderer"
            );
            assert_eq!(env_of(&plan, "VK_DRIVER_FILES"), None);
            // A request that does not name the native LUID is pinned to it, for a loader too
            // old for the filter.
            match request {
                GpuRequest::Luid(_) => assert_eq!(plan.request, None),
                _ => assert_eq!(plan.request, Some(GpuRequest::Luid(ARC))),
            }
            assert!(plan.reason.contains("Dozen is hidden"), "{}", plan.reason);
        }
    }

    #[test]
    fn pr3_dozen_is_used_only_when_no_gpu_has_a_native_driver() {
        let found = Found {
            devices: vec![
                dozen("Intel(R) HD Graphics 5500", HD5500, DEVICE_TYPE_INTEGRATED),
                dozen("Microsoft Basic Render Driver", WARP, DEVICE_TYPE_CPU),
            ],
            pack: Some(pack()),
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Luid(HD5500));
        assert_eq!(plan.outcome, DriverOutcome::Dozen);
        assert!(plan
            .device
            .as_ref()
            .unwrap()
            .name
            .contains("HD Graphics 5500"));
        let manifest = pack().manifest.display().to_string();
        assert_eq!(env_of(&plan, "VK_DRIVER_FILES"), Some(manifest.as_str()));
        assert_eq!(env_of(&plan, "VK_ICD_FILENAMES"), Some(manifest.as_str()));
        assert_eq!(plan.features, vec![NO_HOST_MEMORY_IMPORT.to_string()]);
        assert!(
            plan.reason.contains("no GPU has a native Vulkan driver"),
            "{}",
            plan.reason
        );
        // The hardware device comes before the software one, whatever the request.
        let ranked = super::plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Ranking);
        assert!(!ranked.device.unwrap().on_cpu());
    }

    #[test]
    fn pr3_dozen_on_warp_alone_says_the_cpu_draws() {
        // Haswell: Intel disabled Direct3D 12, so only Windows' software device is left.
        let found = Found {
            devices: vec![dozen(
                "Microsoft Basic Render Driver",
                WARP,
                DEVICE_TYPE_CPU,
            )],
            pack: Some(pack()),
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Luid(HD5500));
        assert_eq!(plan.outcome, DriverOutcome::DozenOnCpu);
        assert!(
            plan.reason.contains("CPU draws everything"),
            "{}",
            plan.reason
        );
        assert!(
            plan.reason.contains("games will be slow"),
            "{}",
            plan.reason
        );
        assert_eq!(
            outcome_for(&plan, &found, Some(&found.devices[0].name), Some(WARP)),
            DriverOutcome::DozenOnCpu
        );
    }

    #[test]
    fn pr3_nothing_usable_says_how_to_install_the_pack() {
        for found in [
            Found::default(),
            Found {
                devices: vec![VulkanDevice {
                    name: "llvmpipe".into(),
                    device_type: DEVICE_TYPE_CPU,
                    ..VulkanDevice::default()
                }],
                ..Found::default()
            },
            Found {
                failure: Some("no Vulkan loader (vulkan-1.dll) could be loaded".into()),
                ..Found::default()
            },
        ] {
            let plan = plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Ranking);
            assert_eq!(plan.outcome, DriverOutcome::None);
            assert!(plan.env.is_empty());
            assert!(plan.reason.contains(PACK_WINGET_ID), "{}", plan.reason);
            assert!(plan.reason.contains(PACK_WEB_LINK), "{}", plan.reason);
        }
        // Installed, but Dozen found no Direct3D 12 device at all.
        let empty_pack = Found {
            pack: Some(pack()),
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &empty_pack, &GpuRequest::Ranking);
        assert_eq!(plan.outcome, DriverOutcome::None);
        assert!(
            plan.reason.contains("found no Direct3D 12 device"),
            "{}",
            plan.reason
        );
    }

    #[test]
    fn pr3_native_never_uses_dozen() {
        let only_dozen = Found {
            devices: vec![dozen(
                "Intel(R) HD Graphics 5500",
                HD5500,
                DEVICE_TYPE_INTEGRATED,
            )],
            pack: Some(pack()),
            ..Found::default()
        };
        let plan = plan(
            VulkanDriverSetting::Native,
            &only_dozen,
            &GpuRequest::Ranking,
        );
        assert_eq!(plan.outcome, DriverOutcome::None);
        assert!(plan.reason.contains("setting is native"), "{}", plan.reason);
    }

    #[test]
    fn pr3_dozen_forced_takes_only_the_packs_dozen() {
        let both = Found {
            devices: vec![
                native(
                    "NVIDIA GeForce RTX 4050 Laptop GPU",
                    RTX,
                    DEVICE_TYPE_DISCRETE,
                ),
                native("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED),
                dozen("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED),
                dozen(
                    "NVIDIA GeForce RTX 4050 Laptop GPU",
                    RTX,
                    DEVICE_TYPE_DISCRETE,
                ),
            ],
            pack: Some(pack()),
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Dozen, &both, &GpuRequest::Luid(ARC));
        assert_eq!(plan.outcome, DriverOutcome::Dozen);
        let device = plan.device.as_ref().unwrap();
        assert!(device.is_dozen() && device.luid == Some(ARC), "{device:?}");
        assert!(env_of(&plan, "VK_DRIVER_FILES").is_some());
        assert!(plan.reason.contains("asks for Dozen"), "{}", plan.reason);
        // Without the pack there is no Dozen to force.
        let natives_only = Found {
            devices: both.devices[..2].to_vec(),
            ..Found::default()
        };
        let refused = super::plan(
            VulkanDriverSetting::Dozen,
            &natives_only,
            &GpuRequest::Luid(ARC),
        );
        assert_eq!(refused.outcome, DriverOutcome::None);
        assert!(
            refused.reason.contains("setting is dozen"),
            "{}",
            refused.reason
        );
        assert!(
            refused.reason.contains("not installed"),
            "{}",
            refused.reason
        );
    }

    #[test]
    fn pr3_drivers_the_environment_names_are_taken_as_they_are() {
        // The graphics test runs the renderer on lavapipe, a CPU Vulkan, by naming it.
        let lavapipe = Found {
            devices: vec![VulkanDevice {
                name: "llvmpipe (LLVM 19.1.0, 256 bits)".into(),
                device_type: DEVICE_TYPE_CPU,
                ..VulkanDevice::default()
            }],
            driver_override: Some(r"C:\lavapipe\lvp_icd.json".into()),
            ..Found::default()
        };
        for setting in [VulkanDriverSetting::Auto, VulkanDriverSetting::Native] {
            let plan = plan(setting, &lavapipe, &GpuRequest::Ranking);
            assert_eq!(plan.outcome, DriverOutcome::Native);
            assert!(plan.env.is_empty());
            assert!(plan.reason.contains("environment names"), "{}", plan.reason);
        }
        let warp = Found {
            devices: vec![dozen(
                "Microsoft Basic Render Driver",
                WARP,
                DEVICE_TYPE_CPU,
            )],
            driver_override: Some(r"C:\mesa\dzn_icd.x86_64.json".into()),
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &warp, &GpuRequest::Ranking);
        assert_eq!(plan.outcome, DriverOutcome::DozenOnCpu);
        assert_eq!(plan.features, vec![NO_HOST_MEMORY_IMPORT.to_string()]);
        assert!(!plan.reason.contains("elevated"), "{}", plan.reason);
    }

    #[test]
    fn pr3_an_elevated_process_ignores_the_drivers_the_environment_names() {
        // An elevated terminal with lavapipe named: the loader ignores the variable and lists
        // the registered native driver, so the setting applies to what it lists.
        let found = Found {
            devices: vec![native(
                "Intel(R) Arc(TM) Graphics",
                ARC,
                DEVICE_TYPE_INTEGRATED,
            )],
            driver_override: Some(r"C:\lavapipe\lvp_icd.json".into()),
            elevated: true,
            ..Found::default()
        };
        for setting in [VulkanDriverSetting::Auto, VulkanDriverSetting::Native] {
            let plan = plan(setting, &found, &GpuRequest::Ranking);
            assert_eq!(plan.outcome, DriverOutcome::Native);
            assert_eq!(
                plan.device.as_ref().unwrap().name,
                "Intel(R) Arc(TM) Graphics"
            );
            assert!(
                !plan
                    .reason
                    .contains("the environment names the Vulkan drivers"),
                "{}",
                plan.reason
            );
            assert!(
                plan.reason.contains("runs elevated")
                    && plan.reason.contains("ignores VK_DRIVER_FILES")
                    && plan.reason.contains(r"C:\lavapipe\lvp_icd.json"),
                "{}",
                plan.reason
            );
            assert!(
                plan.reason.contains("native Vulkan driver"),
                "{}",
                plan.reason
            );
        }
        // The setting is no longer bypassed: dozen, with no Dozen listed, is refused.
        let refused = plan(VulkanDriverSetting::Dozen, &found, &GpuRequest::Ranking);
        assert_eq!(refused.outcome, DriverOutcome::None);
        assert!(
            refused.reason.contains("runs elevated"),
            "{}",
            refused.reason
        );
    }

    #[test]
    fn pr3_an_elevated_process_takes_named_drivers_that_are_registered_with_windows() {
        // The graphics test's elevated runner registers lavapipe under HKLM and names it: the
        // loader lists it, so it is taken as named, with no elevation note.
        let found = Found {
            devices: vec![VulkanDevice {
                name: "llvmpipe (LLVM 19.1.0, 256 bits)".into(),
                device_type: DEVICE_TYPE_CPU,
                ..VulkanDevice::default()
            }],
            driver_override: Some(r"C:\lavapipe\lvp_icd.json".into()),
            elevated: true,
            override_registered: true,
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Ranking);
        assert_eq!(plan.outcome, DriverOutcome::Native);
        assert!(plan.reason.contains("environment names"), "{}", plan.reason);
        assert!(!plan.reason.contains("elevated"), "{}", plan.reason);
    }

    #[test]
    fn pr3_an_elevated_process_cannot_add_the_packs_dozen_through_the_environment() {
        // No native driver, the pack installed but not registered where the loader looks: the
        // loader lists nothing, and VK_ADD_DRIVER_FILES cannot change that when elevated.
        let elevated = Found {
            pack: Some(pack()),
            elevated: true,
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &elevated, &GpuRequest::Ranking);
        assert_eq!(plan.outcome, DriverOutcome::None);
        assert!(plan.env.is_empty(), "{:?}", plan.env);
        assert!(
            plan.reason
                .contains("Dozen cannot be added through the environment")
                && plan.reason.contains("runs elevated")
                && plan
                    .reason
                    .contains(r"HKLM\SOFTWARE\Khronos\Vulkan\Drivers")
                && plan.reason.contains("without administrator rights"),
            "{}",
            plan.reason
        );
        assert!(
            !plan.reason.contains("found no Direct3D 12 device"),
            "{}",
            plan.reason
        );
        // Not elevated, the same look means Dozen was added and found nothing to run on.
        let unelevated = Found {
            elevated: false,
            ..elevated
        };
        let plan = super::plan(VulkanDriverSetting::Auto, &unelevated, &GpuRequest::Ranking);
        assert!(
            plan.reason.contains("found no Direct3D 12 device"),
            "{}",
            plan.reason
        );
        assert!(!plan.reason.contains("elevated"), "{}", plan.reason);
    }

    #[test]
    fn pr3_an_elevated_process_picks_a_registered_dozen_by_its_name() {
        // The loader finds the pack's Dozen itself beside the native driver. VK_DRIVER_FILES
        // would be ignored, so forcing Dozen names its device instead of hiding the others.
        let found = Found {
            devices: vec![
                native("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED),
                dozen("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED),
            ],
            system_lists_dozen: true,
            pack: Some(pack()),
            elevated: true,
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Dozen, &found, &GpuRequest::Luid(ARC));
        assert_eq!(plan.outcome, DriverOutcome::Dozen);
        assert_eq!(env_of(&plan, "VK_DRIVER_FILES"), None);
        assert_eq!(env_of(&plan, "VK_ICD_FILENAMES"), None);
        assert_eq!(
            plan.request,
            Some(GpuRequest::Named(format!(
                "{DOZEN_NAME_PREFIX}Intel(R) Arc(TM) Graphics)"
            )))
        );
        // Not elevated, the pack's manifest is all the renderer sees, as before.
        let unelevated = Found {
            elevated: false,
            ..found
        };
        let plan = super::plan(
            VulkanDriverSetting::Dozen,
            &unelevated,
            &GpuRequest::Luid(ARC),
        );
        assert!(env_of(&plan, "VK_DRIVER_FILES").is_some());
        assert_eq!(plan.request, None);
    }

    #[test]
    fn pr3_a_loader_found_in_the_pack_reaches_gfxstream() {
        let found = Found {
            devices: vec![dozen(
                "Microsoft Basic Render Driver",
                WARP,
                DEVICE_TYPE_CPU,
            )],
            pack: Some(pack()),
            loader: Some(PathBuf::from(r"C:\Pack\vulkan-1.dll")),
            ..Found::default()
        };
        let plan = plan(VulkanDriverSetting::Auto, &found, &GpuRequest::Ranking);
        assert_eq!(
            env_of(&plan, "ANDROID_EMU_VK_LOADER_PATH"),
            Some(r"C:\Pack\vulkan-1.dll")
        );
    }

    #[test]
    fn pr3_a_device_is_told_apart_by_its_driver_and_type() {
        let arc = native("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED);
        assert!(arc.is_native() && !arc.is_dozen());
        let layered = dozen("Intel(R) Arc(TM) Graphics", ARC, DEVICE_TYPE_INTEGRATED);
        assert!(layered.is_dozen() && !layered.is_native());
        // An old Dozen without driver properties is known by its name.
        let unnamed = VulkanDevice {
            name: format!("{DOZEN_NAME_PREFIX}Adreno 680)"),
            ..VulkanDevice::default()
        };
        assert!(unnamed.is_dozen());
        // Another driver layered on Direct3D 12 is not native either.
        let other = VulkanDevice {
            name: "Some layer".into(),
            layered_on_d3d12: true,
            device_type: DEVICE_TYPE_DISCRETE,
            ..VulkanDevice::default()
        };
        assert!(!other.is_native() && !other.is_dozen());
    }

    #[test]
    fn pr3_the_packs_dozen_manifest_is_found_by_its_library() {
        let files = vec![
            (
                PathBuf::from(r"C:\Pack\OpenCLOn12.json"),
                r#"{"file_format_version": "1.0.0", "ICD": {"library_path": "OpenCLOn12.dll"}}"#
                    .to_string(),
            ),
            (PathBuf::from(r"C:\Pack\broken.json"), "{".to_string()),
            (
                PathBuf::from(r"C:\Pack\x64\dzn_icd.json"),
                r#"{"file_format_version": "1.0.1", "ICD": {"library_path": ".\\vulkan_dzn.dll", "api_version": "1.2.0"}}"#
                    .to_string(),
            ),
        ];
        assert_eq!(
            dozen_manifest_among(&files),
            Some(PackIcd {
                manifest: PathBuf::from(r"C:\Pack\x64\dzn_icd.json")
            })
        );
        assert_eq!(dozen_manifest_among(&files[..2]), None);
    }

    #[test]
    fn pr3_the_setting_reads_as_auto_unless_it_says_otherwise() {
        assert_eq!(
            VulkanDriverSetting::parse("native"),
            VulkanDriverSetting::Native
        );
        assert_eq!(
            VulkanDriverSetting::parse(" Dozen "),
            VulkanDriverSetting::Dozen
        );
        assert_eq!(VulkanDriverSetting::parse(""), VulkanDriverSetting::Auto);
        assert_eq!(
            VulkanDriverSetting::parse("bogus"),
            VulkanDriverSetting::Auto
        );
    }
}
