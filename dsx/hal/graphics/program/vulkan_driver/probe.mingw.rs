//! Listing the Vulkan devices through the Vulkan loader, and finding the pack.

use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::{
    drivers_select, find_pack_manifest, narrowed_look_serves, pack_loader, Found, PackIcd,
    VulkanDevice, VulkanDriverSetting, DRIVERS_SELECT, IMPLICIT_LAYERS, LAYERS_DISABLE,
    PACK_FAMILY,
};
use dsx_hal::render_gpu::request::{GpuRequest, Luid};

type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;
type VkResult = i32;
type PfnVoid = Option<unsafe extern "system" fn()>;
type GetInstanceProcAddr = unsafe extern "system" fn(VkInstance, *const c_char) -> PfnVoid;
type EnumerateInstanceVersion = unsafe extern "system" fn(*mut u32) -> VkResult;
type CreateInstance = unsafe extern "system" fn(
    *const InstanceCreateInfo,
    *const c_void,
    *mut VkInstance,
) -> VkResult;
type DestroyInstance = unsafe extern "system" fn(VkInstance, *const c_void);
type EnumeratePhysicalDevices =
    unsafe extern "system" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
type GetPhysicalDeviceProperties = unsafe extern "system" fn(VkPhysicalDevice, *mut c_void);
type GetPhysicalDeviceProperties2 = unsafe extern "system" fn(VkPhysicalDevice, *mut c_void);
type EnumerateDeviceExtensionProperties = unsafe extern "system" fn(
    VkPhysicalDevice,
    *const c_char,
    *mut u32,
    *mut ExtensionProperties,
) -> VkResult;

const STRUCTURE_TYPE_APPLICATION_INFO: i32 = 0;
const STRUCTURE_TYPE_INSTANCE_CREATE_INFO: i32 = 1;
const STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2: i32 = 1_000_059_001;
const STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES: i32 = 1_000_071_004;
const STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES: i32 = 1_000_196_000;
const STRUCTURE_TYPE_PHYSICAL_DEVICE_LAYERED_DRIVER_PROPERTIES_MSFT: i32 = 1_000_530_000;
const LAYERED_DRIVER_UNDERLYING_API_D3D12_MSFT: i32 = 1;
const fn make_version(major: u32, minor: u32) -> u32 {
    (major << 22) | (minor << 12)
}

#[repr(C)]
struct ApplicationInfo {
    s_type: i32,
    p_next: *const c_void,
    application_name: *const c_char,
    application_version: u32,
    engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct InstanceCreateInfo {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    application_info: *const ApplicationInfo,
    enabled_layer_count: u32,
    enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    enabled_extension_names: *const *const c_char,
}

#[repr(C)]
struct ExtensionProperties {
    name: [c_char; 256],
    spec_version: u32,
}

#[repr(C)]
struct IdProperties {
    s_type: i32,
    p_next: *mut c_void,
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    device_luid: [u8; 8],
    device_node_mask: u32,
    device_luid_valid: u32,
}

#[repr(C)]
struct DriverProperties {
    s_type: i32,
    p_next: *mut c_void,
    driver_id: i32,
    driver_name: [c_char; 256],
    driver_info: [c_char; 256],
    conformance_version: [u8; 4],
}

#[repr(C)]
struct LayeredDriverProperties {
    s_type: i32,
    p_next: *mut c_void,
    underlying_api: i32,
}

/// `VkPhysicalDeviceProperties2` with room to spare: only its head is read (the sType,
/// pNext, then `VkPhysicalDeviceProperties`'s apiVersion, driverVersion, vendorID,
/// deviceID, deviceType and deviceName), so the limits that follow need no description.
#[repr(C, align(8))]
struct Properties2 {
    bytes: [u8; 4096],
}

/// Where `VkPhysicalDeviceProperties` starts in `VkPhysicalDeviceProperties2`.
const PROPERTIES_AT: usize = 16;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn c_text(bytes: &[c_char]) -> String {
    let bytes: Vec<u8> = bytes
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: a module this probe loaded, freed once.
        unsafe { FreeLibrary(self.0) };
    }
}

/// A Vulkan instance a look made, with the drivers it loaded: they stay loaded until this is
/// dropped. A driver starts once for a process and serves every instance after that from
/// what it read: Intel's reads and unpacks its whole shader cache for the program then
/// (23 MiB and 0.35 s on one computer), and would do so again for an instance made after
/// the last one is gone.
pub struct KeptDrivers {
    instance: VkInstance,
    destroy: Option<DestroyInstance>,
    /// Freed after the instance, whose commands are in it.
    _library: Library,
}

impl Drop for KeptDrivers {
    fn drop(&mut self) {
        if let Some(destroy) = self.destroy {
            // SAFETY: the instance a look made, destroyed once, with its loader loaded.
            unsafe { destroy(self.instance, std::ptr::null()) };
        }
    }
}

/// Lists the devices the Vulkan loader at `loader` (`vulkan-1.dll` on the system's search
/// when `None`) sees, with the process environment as it is, and gives the drivers it
/// loaded for that (`None` when there is no driver at all).
fn list(loader: Option<&Path>) -> Result<(Vec<VulkanDevice>, Option<KeptDrivers>), String> {
    let name = loader
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "vulkan-1.dll".to_string());
    let path = wide(&name);
    // SAFETY: a NUL-terminated UTF-16 path.
    let module = unsafe { LoadLibraryW(path.as_ptr()) };
    if module.is_null() {
        return Err(format!(
            "no Vulkan loader ({name}) could be loaded: {}",
            std::io::Error::last_os_error()
        ));
    }
    let library = Library(module);
    // SAFETY: the loader's exported entry point, with its declared signature.
    let gipa: GetInstanceProcAddr = unsafe {
        match GetProcAddress(library.0, c"vkGetInstanceProcAddr".as_ptr().cast()) {
            Some(f) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, GetInstanceProcAddr>(f)
            }
            None => return Err(format!("{name} has no vkGetInstanceProcAddr")),
        }
    };
    macro_rules! proc {
        ($instance:expr, $name:literal, $ty:ty) => {{
            // SAFETY: a Vulkan command looked up by its name, cast to its signature.
            unsafe {
                gipa($instance, $name.as_ptr())
                    .map(|f| std::mem::transmute::<unsafe extern "system" fn(), $ty>(f))
            }
        }};
    }
    let mut api = make_version(1, 0);
    if let Some(version) = proc!(
        std::ptr::null_mut(),
        c"vkEnumerateInstanceVersion",
        EnumerateInstanceVersion
    ) {
        let mut found = 0u32;
        // SAFETY: writes one u32.
        if unsafe { version(&mut found) } == 0 && found >= make_version(1, 1) {
            api = make_version(1, 1);
        }
    }
    let create = proc!(std::ptr::null_mut(), c"vkCreateInstance", CreateInstance)
        .ok_or_else(|| format!("{name} has no vkCreateInstance"))?;
    let app = ApplicationInfo {
        s_type: STRUCTURE_TYPE_APPLICATION_INFO,
        p_next: std::ptr::null(),
        application_name: c"dsx-gfx".as_ptr(),
        application_version: 0,
        engine_name: c"dsx-gfx".as_ptr(),
        engine_version: 0,
        api_version: api,
    };
    let info = InstanceCreateInfo {
        s_type: STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        p_next: std::ptr::null(),
        flags: 0,
        application_info: &app,
        enabled_layer_count: 0,
        enabled_layer_names: std::ptr::null(),
        enabled_extension_count: 0,
        enabled_extension_names: std::ptr::null(),
    };
    let mut instance: VkInstance = std::ptr::null_mut();
    // SAFETY: valid create info, and a handle to write.
    let result = unsafe { create(&info, std::ptr::null(), &mut instance) };
    if result != 0 || instance.is_null() {
        // VK_ERROR_INCOMPATIBLE_DRIVER (-9): the loader found no driver at all.
        return if result == -9 {
            Ok((Vec::new(), None))
        } else {
            Err(format!(
                "the Vulkan loader could not start (VkResult {result})"
            ))
        };
    }
    let drivers = KeptDrivers {
        instance,
        destroy: proc!(instance, c"vkDestroyInstance", DestroyInstance),
        _library: library,
    };
    let devices = (|| {
        let enumerate = proc!(
            instance,
            c"vkEnumeratePhysicalDevices",
            EnumeratePhysicalDevices
        )
        .ok_or("the Vulkan loader has no vkEnumeratePhysicalDevices")?;
        let properties = proc!(
            instance,
            c"vkGetPhysicalDeviceProperties",
            GetPhysicalDeviceProperties
        )
        .ok_or("the Vulkan loader has no vkGetPhysicalDeviceProperties")?;
        let properties2 = if api >= make_version(1, 1) {
            proc!(
                instance,
                c"vkGetPhysicalDeviceProperties2",
                GetPhysicalDeviceProperties2
            )
        } else {
            None
        };
        let extensions = proc!(
            instance,
            c"vkEnumerateDeviceExtensionProperties",
            EnumerateDeviceExtensionProperties
        );
        let mut count = 0u32;
        // SAFETY: asks for the count only.
        unsafe { enumerate(instance, &mut count, std::ptr::null_mut()) };
        let mut handles = vec![std::ptr::null_mut(); count as usize];
        // SAFETY: room for `count` handles.
        unsafe { enumerate(instance, &mut count, handles.as_mut_ptr()) };
        handles.truncate(count as usize);
        let mut devices = Vec::new();
        for handle in handles {
            let names = extensions
                .map(|extensions| {
                    let mut count = 0u32;
                    // SAFETY: the count, then that many records.
                    unsafe {
                        extensions(handle, std::ptr::null(), &mut count, std::ptr::null_mut())
                    };
                    let mut list: Vec<ExtensionProperties> = (0..count)
                        .map(|_| ExtensionProperties {
                            name: [0; 256],
                            spec_version: 0,
                        })
                        .collect();
                    // SAFETY: room for `count` records.
                    unsafe { extensions(handle, std::ptr::null(), &mut count, list.as_mut_ptr()) };
                    list.truncate(count as usize);
                    list.iter().map(|e| c_text(&e.name)).collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let has = |wanted: &str| names.iter().any(|name| name == wanted);
            let mut head = Properties2 { bytes: [0; 4096] };
            // SAFETY: room for VkPhysicalDeviceProperties, whose head is read.
            unsafe { properties(handle, head.bytes[PROPERTIES_AT..].as_mut_ptr().cast()) };
            let at = |offset: usize| {
                u32::from_le_bytes(
                    head.bytes[PROPERTIES_AT + offset..PROPERTIES_AT + offset + 4]
                        .try_into()
                        .unwrap_or([0; 4]),
                )
            };
            let device_api = at(0);
            let device_type = at(16);
            let name_bytes: Vec<c_char> = head.bytes[PROPERTIES_AT + 20..PROPERTIES_AT + 276]
                .iter()
                .map(|&b| b as c_char)
                .collect();
            let mut device = VulkanDevice {
                name: c_text(&name_bytes),
                device_type,
                external_memory_host: has("VK_EXT_external_memory_host"),
                ..VulkanDevice::default()
            };
            if let (Some(properties2), true) = (properties2, device_api >= make_version(1, 1)) {
                let mut layered = LayeredDriverProperties {
                    s_type: STRUCTURE_TYPE_PHYSICAL_DEVICE_LAYERED_DRIVER_PROPERTIES_MSFT,
                    p_next: std::ptr::null_mut(),
                    underlying_api: 0,
                };
                let mut driver = DriverProperties {
                    s_type: STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES,
                    p_next: std::ptr::null_mut(),
                    driver_id: 0,
                    driver_name: [0; 256],
                    driver_info: [0; 256],
                    conformance_version: [0; 4],
                };
                let mut id = IdProperties {
                    s_type: STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
                    p_next: std::ptr::null_mut(),
                    device_uuid: [0; 16],
                    driver_uuid: [0; 16],
                    device_luid: [0; 8],
                    device_node_mask: 0,
                    device_luid_valid: 0,
                };
                // Only structures the device knows go in the chain.
                let wants_driver =
                    device_api >= make_version(1, 2) || has("VK_KHR_driver_properties");
                let wants_layered = has("VK_MSFT_layered_driver");
                let mut next: *mut c_void = std::ptr::null_mut();
                if wants_layered {
                    layered.p_next = next;
                    next = (&mut layered as *mut LayeredDriverProperties).cast();
                }
                if wants_driver {
                    driver.p_next = next;
                    next = (&mut driver as *mut DriverProperties).cast();
                }
                id.p_next = next;
                let mut head2 = Properties2 { bytes: [0; 4096] };
                head2.bytes[..4]
                    .copy_from_slice(&STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2.to_le_bytes());
                let chain = (&mut id as *mut IdProperties).cast::<c_void>() as usize;
                head2.bytes[8..16].copy_from_slice(&(chain as u64).to_le_bytes());
                // SAFETY: a VkPhysicalDeviceProperties2 with a chain of structures that
                // live until the call returns.
                unsafe { properties2(handle, head2.bytes.as_mut_ptr().cast()) };
                if id.device_luid_valid != 0 {
                    device.luid = Some(Luid(id.device_luid));
                }
                if wants_driver && driver.driver_id != 0 {
                    device.driver_id = Some(driver.driver_id as u32);
                }
                device.layered_on_d3d12 = wants_layered
                    && layered.underlying_api == LAYERED_DRIVER_UNDERLYING_API_D3D12_MSFT;
            }
            devices.push(device);
        }
        Ok::<_, String>(devices)
    })()?;
    Ok((devices, Some(drivers)))
}

/// Runs `f` with `name` set to `value` in this process, then puts it back.
fn with_variable<T>(name: &str, value: &str, f: impl FnOnce() -> T) -> T {
    let before = std::env::var_os(name);
    std::env::set_var(name, value);
    let result = f();
    match before {
        Some(before) => std::env::set_var(name, before),
        None => std::env::remove_var(name),
    }
    result
}

/// Whether every manifest in `drivers` (separated by `;`) is an enabled driver under
/// `HKLM\SOFTWARE\Khronos\Vulkan\Drivers`: a DWORD named by the manifest's path, 0 when
/// enabled. The loader reads that key even when the process runs elevated.
fn registered_with_windows(drivers: &str) -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
    };
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let key = wide(r"SOFTWARE\Khronos\Vulkan\Drivers");
    let paths: Vec<&str> = drivers
        .split(';')
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .collect();
    !paths.is_empty()
        && paths.iter().all(|path| {
            let name = wide(path);
            let mut value = 1u32;
            let mut size = 4u32;
            // SAFETY: NUL-terminated names and a DWORD of the size given.
            let code = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    key.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    (&mut value as *mut u32).cast(),
                    &mut size,
                )
            };
            code == ERROR_SUCCESS && value == 0
        })
}

/// Whether this process runs elevated as the Vulkan loader judges it: its token's
/// integrity level is high (an administrator's elevated program) or above (SYSTEM). The
/// Khronos loader checks exactly this (`TokenIntegrityLevel` against
/// `SECURITY_MANDATORY_HIGH_RID`) before it reads a variable that names files to load,
/// and ignores the variable when it holds. False when the token cannot be read, as the
/// loader also takes it.
pub fn runs_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    /// `SECURITY_MANDATORY_HIGH_RID`.
    const HIGH_INTEGRITY: u32 = 0x3000;
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own token, opened for query and closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    // A TOKEN_MANDATORY_LABEL and the SID it points at: a SID is at most 68 bytes.
    let mut buffer = [0u64; 16];
    let mut needed = 0u32;
    // SAFETY: a buffer of the size given, aligned for the label's pointer.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(&buffer) as u32,
            &mut needed,
        )
    };
    let level = (read != 0).then(|| {
        // SAFETY: Windows wrote a TOKEN_MANDATORY_LABEL whose SID lies in the buffer.
        unsafe {
            let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let sid = label.Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                0
            } else {
                *GetSidSubAuthority(sid, u32::from(count) - 1)
            }
        }
    });
    // SAFETY: the token opened above, closed once.
    unsafe { CloseHandle(token) };
    level.is_some_and(|level| level >= HIGH_INTEGRITY)
}

/// The install folder of the Compatibility Pack for this user, when it is installed.
fn pack_root() -> Option<PathBuf> {
    type GetPackagesByPackageFamily =
        unsafe extern "system" fn(*const u16, *mut u32, *mut *mut u16, *mut u32, *mut u16) -> i32;
    type GetPackagePathByFullName =
        unsafe extern "system" fn(*const u16, *mut u32, *mut u16) -> i32;
    const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
    let kernel = wide("kernel32.dll");
    // SAFETY: kernel32 is in every process; the functions exist from Windows 8 and are
    // looked up so an older system only finds no pack.
    unsafe {
        let module = LoadLibraryW(kernel.as_ptr());
        if module.is_null() {
            return None;
        }
        let library = Library(module);
        let by_family: GetPackagesByPackageFamily = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            GetPackagesByPackageFamily,
        >(GetProcAddress(
            library.0,
            c"GetPackagesByPackageFamily".as_ptr().cast(),
        )?);
        let path_of: GetPackagePathByFullName =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, GetPackagePathByFullName>(
                GetProcAddress(library.0, c"GetPackagePathByFullName".as_ptr().cast())?,
            );
        let family = wide(PACK_FAMILY);
        let (mut count, mut length) = (0u32, 0u32);
        let first = by_family(
            family.as_ptr(),
            &mut count,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
        );
        if first != ERROR_INSUFFICIENT_BUFFER || count == 0 || length == 0 {
            return None;
        }
        let mut names = vec![std::ptr::null_mut::<u16>(); count as usize];
        let mut buffer = vec![0u16; length as usize];
        if by_family(
            family.as_ptr(),
            &mut count,
            names.as_mut_ptr(),
            &mut length,
            buffer.as_mut_ptr(),
        ) != 0
        {
            return None;
        }
        // The newest comes first, as the Vulkan loader takes it.
        let name = *names.first()?;
        let mut path_length = 0u32;
        if path_of(name, &mut path_length, std::ptr::null_mut()) != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        let mut path = vec![0u16; path_length as usize];
        if path_of(name, &mut path_length, path.as_mut_ptr()) != 0 {
            return None;
        }
        let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
    }
}

/// The Compatibility Pack's Dozen manifest and the folder it is installed in, when the
/// pack is installed for this user.
pub fn find_compatibility_pack() -> Option<(PathBuf, Option<PackIcd>)> {
    let root = pack_root()?;
    let manifest = find_pack_manifest(&root);
    Some((root, manifest))
}

/// Whether the computer has a Vulkan loader, its own or the pack's. It loads nothing: what the loader
/// lists is not known by it.
pub fn has_loader() -> bool {
    let mut room = [0u16; 512];
    // SAFETY: room of the length given.
    let len = unsafe { GetSystemDirectoryW(room.as_mut_ptr(), room.len() as u32) } as usize;
    let system = room.get(..len).filter(|path| !path.is_empty());
    system.is_some_and(|path| {
        PathBuf::from(String::from_utf16_lossy(path))
            .join("vulkan-1.dll")
            .is_file()
    }) || pack_root().is_some_and(|root| pack_loader(&root).is_some())
}

/// Looks at what this process's Vulkan loader lists, with the pack's Dozen added when the
/// pack is installed and the loader did not find it itself.
pub fn look() -> Found {
    look_with(find_compatibility_pack())
}

/// [`look`] with the pack as found (`None` when it is not installed).
pub fn look_with(pack: Option<(PathBuf, Option<PackIcd>)>) -> Found {
    look_and_keep(pack, true).0
}

/// [`look_with`], and the drivers the loader found itself, still loaded. Without
/// `add_dozen` the pack's Dozen is not added when the loader did not find it: it would
/// make a Direct3D 12 device on every adapter, each with that adapter's own driver, and
/// on Windows' software one.
fn look_and_keep(
    pack: Option<(PathBuf, Option<PackIcd>)>,
    add_dozen: bool,
) -> (Found, Option<KeptDrivers>) {
    let (root, manifest) = match pack {
        Some((root, manifest)) => (Some(root), manifest),
        None => (None, None),
    };
    let mut found = Found {
        pack: manifest.clone(),
        driver_override: ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty())),
        elevated: runs_elevated(),
        ..Found::default()
    };
    found.override_registered = found
        .driver_override
        .as_deref()
        .is_some_and(registered_with_windows);
    // Drivers the environment names already are all the loader lists; nothing is added.
    // An elevated process's loader ignores VK_ADD_DRIVER_FILES too, so the pack's Dozen
    // cannot be added for the look either: the loader lists only what it finds itself.
    let manifest = if !add_dozen || found.driver_override.is_some() || found.elevated {
        None
    } else {
        manifest
    };
    let mut loader: Option<PathBuf> = None;
    let mut system = list(None);
    if system.is_err() {
        if let Some(in_pack) = root.as_deref().and_then(pack_loader) {
            system = list(Some(&in_pack));
            loader = Some(in_pack);
        }
    }
    let kept = match system {
        Ok((devices, kept)) => {
            found.system_lists_dozen = devices.iter().any(VulkanDevice::is_dozen);
            found.devices = devices;
            kept
        }
        Err(why) => {
            found.failure = Some(why);
            return (found, None);
        }
    };
    if !found.system_lists_dozen {
        if let Some(manifest) = &manifest {
            let path = manifest.manifest.display().to_string();
            if let Ok((with_pack, _)) =
                with_variable("VK_ADD_DRIVER_FILES", &path, || list(loader.as_deref()))
            {
                found
                    .devices
                    .extend(with_pack.into_iter().filter(VulkanDevice::is_dozen));
            }
        }
    }
    found.loader = loader;
    (found, kept)
}

/// The Vulkan driver manifests the display driver of the adapter `luid` registers for
/// itself (the `VulkanDriverName` value of the adapter's registry key), read as the Vulkan
/// loader reads them: through D3DKMT, by the adapter. Empty when the adapter registers none
/// (a driver registered under `HKLM\SOFTWARE\Khronos\Vulkan\Drivers` instead) or cannot be
/// asked; the renderer then looks at every driver, as before.
pub fn adapter_driver_manifests(luid: Luid) -> Vec<String> {
    /// `D3DKMT_OPENADAPTERFROMLUID`.
    #[repr(C)]
    struct OpenAdapterFromLuid {
        luid_low: u32,
        luid_high: i32,
        adapter: u32,
    }
    /// `D3DKMT_QUERYADAPTERINFO`.
    #[repr(C)]
    struct QueryAdapterInfo {
        adapter: u32,
        kind: i32,
        data: *mut c_void,
        size: u32,
    }
    /// `D3DKMT_CLOSEADAPTER`.
    #[repr(C)]
    struct CloseAdapter {
        adapter: u32,
    }
    type OpenFromLuid = unsafe extern "system" fn(*mut OpenAdapterFromLuid) -> i32;
    type QueryInfo = unsafe extern "system" fn(*const QueryAdapterInfo) -> i32;
    type Close = unsafe extern "system" fn(*const CloseAdapter) -> i32;
    /// `KMTQAITYPE_QUERYREGISTRY`.
    const QUERY_REGISTRY: i32 = 48;
    /// `D3DDDI_QUERYREGISTRY_ADAPTERKEY`.
    const ADAPTER_KEY: u32 = 1;
    /// `D3DDDI_QUERYREGISTRY_FLAGS::TranslatePath`: a DriverStore path as a full path.
    const TRANSLATE_PATH: u32 = 1;
    /// `REG_MULTI_SZ` and `REG_SZ`. A driver registers one manifest or a list of them, and
    /// Windows refuses a question that names the other type.
    const VALUE_TYPES: [u32; 2] = [7, 1];
    /// `D3DDDI_QUERYREGISTRY_STATUS`.
    const STATUS_SUCCESS: u32 = 0;
    const STATUS_BUFFER_OVERFLOW: u32 = 1;
    // `D3DDDI_QUERYREGISTRY_INFO`: QueryType and QueryFlags, ValueName (MAX_PATH UTF-16
    // units), ValueType, PhysicalAdapterIndex, OutputValueSize and Status, then the output
    // (a union with a 64-bit member, so the head is 552 bytes).
    const NAME_AT: usize = 8;
    const VALUE_TYPE_AT: usize = NAME_AT + 260 * 2;
    const OUTPUT_SIZE_AT: usize = VALUE_TYPE_AT + 8;
    const STATUS_AT: usize = OUTPUT_SIZE_AT + 4;
    const OUTPUT_AT: usize = STATUS_AT + 4;
    const HEAD: usize = OUTPUT_AT + 8;
    // The 64-bit loader reads this value; a 32-bit one reads `VulkanDriverNameWow`.
    const VALUE_NAME: &str = if cfg!(target_pointer_width = "64") {
        "VulkanDriverName"
    } else {
        "VulkanDriverNameWow"
    };

    fn put(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn get(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or([0; 4]))
    }
    // The query's buffer is of u64s, so the head's 64-bit output is aligned; these view
    // it as the bytes it is.
    fn bytes_mut(words: &mut [u64]) -> &mut [u8] {
        // SAFETY: u8 has no alignment and no invalid value; the view covers the words.
        unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), words.len() * 8) }
    }
    fn bytes(words: &[u64]) -> &[u8] {
        // SAFETY: as in `bytes_mut`.
        unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 8) }
    }

    let gdi = wide("gdi32.dll");
    // SAFETY: a NUL-terminated UTF-16 name; gdi32 is a system library.
    let module = unsafe { LoadLibraryW(gdi.as_ptr()) };
    if module.is_null() {
        return Vec::new();
    }
    let library = Library(module);
    // SAFETY: D3DKMT entry points gdi32 exports from Windows 8, looked up by name and cast
    // to their declared signatures.
    let (open, query, close) = unsafe {
        let find = |name: &std::ffi::CStr| GetProcAddress(library.0, name.as_ptr().cast());
        match (
            find(c"D3DKMTOpenAdapterFromLuid"),
            find(c"D3DKMTQueryAdapterInfo"),
            find(c"D3DKMTCloseAdapter"),
        ) {
            (Some(open), Some(query), Some(close)) => (
                std::mem::transmute::<unsafe extern "system" fn() -> isize, OpenFromLuid>(open),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryInfo>(query),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Close>(close),
            ),
            _ => return Vec::new(),
        }
    };
    let mut opened = OpenAdapterFromLuid {
        luid_low: u32::from_le_bytes([luid.0[0], luid.0[1], luid.0[2], luid.0[3]]),
        luid_high: i32::from_le_bytes([luid.0[4], luid.0[5], luid.0[6], luid.0[7]]),
        adapter: 0,
    };
    // SAFETY: a structure of the layout the call fills.
    if unsafe { open(&mut opened) } != 0 || opened.adapter == 0 {
        return Vec::new();
    }

    // Asks with the head alone, to learn the value's size, then with room for it.
    let ask = |buffer: &mut [u64]| -> Option<u32> {
        let view = bytes_mut(buffer);
        let info = QueryAdapterInfo {
            adapter: opened.adapter,
            kind: QUERY_REGISTRY,
            data: view.as_mut_ptr().cast(),
            size: view.len() as u32,
        };
        // SAFETY: the query reads and writes only the buffer it is given, of the size given.
        let status = unsafe { query(&info) };
        (status == 0).then(|| get(view, STATUS_AT))
    };
    let mut head = vec![0u64; HEAD / 8];
    {
        let view = bytes_mut(&mut head);
        put(view, 0, ADAPTER_KEY);
        put(view, 4, TRANSLATE_PATH);
        for (i, unit) in VALUE_NAME.encode_utf16().enumerate() {
            view[NAME_AT + i * 2..NAME_AT + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
    }
    let mut manifests = Vec::new();
    for value_type in VALUE_TYPES {
        put(bytes_mut(&mut head), VALUE_TYPE_AT, value_type);
        if ask(&mut head) != Some(STATUS_BUFFER_OVERFLOW) {
            continue;
        }
        let wanted = get(bytes(&head), OUTPUT_SIZE_AT) as usize;
        if wanted == 0 || wanted > 64 * 1024 {
            continue;
        }
        let mut full = head.clone();
        full.resize((HEAD + wanted).div_ceil(8), 0);
        if ask(&mut full) == Some(STATUS_SUCCESS) {
            let view = bytes(&full);
            let units: Vec<u16> = view[OUTPUT_AT..(OUTPUT_AT + wanted).min(view.len())]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            manifests = units
                .split(|&unit| unit == 0)
                .filter(|path| !path.is_empty())
                .map(String::from_utf16_lossy)
                .collect();
            break;
        }
    }
    let closing = CloseAdapter {
        adapter: opened.adapter,
    };
    // SAFETY: the adapter opened above, closed once.
    unsafe { close(&closing) };
    manifests
}

/// [`look`], with the loader kept to the requested GPU's own drivers when that is enough:
/// for a request that names a GPU (the default, the GPU of the main display), the drivers
/// that GPU's display driver registers are found ([`adapter_driver_manifests`]), and when a
/// look with only those finds a native device on that GPU, the look stands, and the filter
/// that made it is returned for gfxstream's loader too ([`super::keep_only`]). Then no
/// other GPU's driver is ever loaded into the renderer, not even for the look, and neither
/// is Dozen, which nothing would use. Otherwise, and for the `dozen` setting, every driver
/// is looked at. An elevated process's loader ignores the filter and loads them all the
/// same ([`super::narrowed_note`] says so).
///
/// The drivers come back still loaded. Whoever makes an instance next keeps them until it
/// has, so that they do not start a second time.
pub fn look_for(
    setting: VulkanDriverSetting,
    request: &GpuRequest,
) -> (Found, Option<String>, Option<KeptDrivers>) {
    let pack = find_compatibility_pack();
    if setting != VulkanDriverSetting::Dozen {
        if let GpuRequest::Luid(luid) = request {
            if let Some(select) = drivers_select(&adapter_driver_manifests(*luid)) {
                let (narrowed, kept) = with_variable(DRIVERS_SELECT, &select, || {
                    with_variable(LAYERS_DISABLE, IMPLICIT_LAYERS, || {
                        look_and_keep(pack.clone(), false)
                    })
                });
                if narrowed_look_serves(&narrowed, *luid) {
                    return (narrowed, Some(select), kept);
                }
            }
        }
    }
    let (found, kept) = look_and_keep(pack, true);
    (found, None, kept)
}
