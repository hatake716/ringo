//! Resolve a hexadecimal PCI GPU address (`dddd:bb:dd.f`) to its Vulkan device UUID.
//! Replaces the standalone `steam-gpu-uuid` C binary using `dlopen("libvulkan.so.1")`
//! inside an isolated `fork()` child so driver/loader environment overrides never affect
//! the parent launcher or leak ICD state into the launched game.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::mem::{align_of, size_of, zeroed};
use std::process::Command;
use std::ptr::{null, null_mut};

const RTLD_NOW: c_int = 0x2;
const RTLD_LOCAL: c_int = 0x0;
const O_CLOEXEC: c_int = 0x80000;
const EINTR_ERRNO: c_int = 4;

const VK_SUCCESS: i32 = 0;
const VK_INCOMPLETE: i32 = 5;
const VK_API_VERSION_1_1: u32 = 0x0040_1000;
const VK_UUID_SIZE: usize = 16;
const VK_MAX_EXTENSION_NAME_SIZE: usize = 256;

const VK_STRUCTURE_TYPE_APPLICATION_INFO: i32 = 0;
const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: i32 = 1;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2: i32 = 1_000_059_001;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES: i32 = 1_000_071_004;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT: i32 = 1_000_212_000;

const VK_EXT_PCI_BUS_INFO_EXTENSION_NAME: &[u8] = b"VK_EXT_pci_bus_info";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciAddress {
    pub domain: u32,
    pub bus: u32,
    pub device: u32,
    pub function: u32,
}

fn parse_hex(text: &str) -> Option<u32> {
    let mut parsed: u32 = 0;
    for b in text.bytes() {
        let nibble = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            b'a'..=b'f' => (b - b'a') as u32 + 10,
            b'A'..=b'F' => (b - b'A') as u32 + 10,
            _ => return None,
        };
        parsed = parsed.checked_mul(16)?.checked_add(nibble)?;
    }
    Some(parsed)
}

pub fn parse_pci_strict(text: &str) -> Option<PciAddress> {
    let bytes = text.as_bytes();
    if bytes.len() != 12 || bytes[4] != b':' || bytes[7] != b':' || bytes[10] != b'.' {
        return None;
    }
    let domain = parse_hex(&text[0..4])?;
    let bus = parse_hex(&text[5..7])?;
    let device = parse_hex(&text[8..10])?;
    let function = parse_hex(&text[11..12])?;
    if device > 0x1f || function > 7 {
        return None;
    }
    Some(PciAddress {
        domain,
        bus,
        device,
        function,
    })
}

type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;
type PfnVkVoidFunction = Option<unsafe extern "C" fn()>;

#[repr(C)]
struct VkApplicationInfo {
    s_type: i32,
    p_next: *const c_void,
    p_application_name: *const c_char,
    application_version: u32,
    p_engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct VkInstanceCreateInfo {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    p_application_info: *const VkApplicationInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkExtensionProperties {
    extension_name: [u8; VK_MAX_EXTENSION_NAME_SIZE],
    spec_version: u32,
}

#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct VkPhysicalDeviceProperties {
    api_version: u32,
    _rest: [u8; 820],
}

#[repr(C)]
struct VkPhysicalDeviceProperties2 {
    s_type: i32,
    p_next: *mut c_void,
    properties: VkPhysicalDeviceProperties,
}

#[repr(C)]
struct VkPhysicalDeviceIDProperties {
    s_type: i32,
    p_next: *mut c_void,
    device_uuid: [u8; VK_UUID_SIZE],
    driver_uuid: [u8; VK_UUID_SIZE],
    device_luid: [u8; 8],
    device_node_mask: u32,
    device_luid_valid: u32,
}

#[repr(C)]
struct VkPhysicalDevicePCIBusInfoPropertiesEXT {
    s_type: i32,
    p_next: *mut c_void,
    pci_domain: u32,
    pci_bus: u32,
    pci_device: u32,
    pci_function: u32,
}

const _: () = {
    assert!(size_of::<VkExtensionProperties>() == 260);
    assert!(align_of::<VkExtensionProperties>() == 4);
    assert!(size_of::<VkPhysicalDeviceProperties>() == 824);
    assert!(align_of::<VkPhysicalDeviceProperties>() == 8);
    assert!(size_of::<VkPhysicalDeviceProperties2>() == 840);
    assert!(align_of::<VkPhysicalDeviceProperties2>() == 8);
    assert!(size_of::<VkPhysicalDeviceIDProperties>() == 64);
    assert!(align_of::<VkPhysicalDeviceIDProperties>() == 8);
    assert!(size_of::<VkPhysicalDevicePCIBusInfoPropertiesEXT>() == 32);
    assert!(align_of::<VkPhysicalDevicePCIBusInfoPropertiesEXT>() == 8);
};

type PfnVkGetInstanceProcAddr =
    unsafe extern "C" fn(instance: VkInstance, p_name: *const c_char) -> PfnVkVoidFunction;
type PfnVkCreateInstance = unsafe extern "C" fn(
    p_create_info: *const VkInstanceCreateInfo,
    p_allocator: *const c_void,
    p_instance: *mut VkInstance,
) -> i32;
type PfnVkDestroyInstance =
    unsafe extern "C" fn(instance: VkInstance, p_allocator: *const c_void);
type PfnVkEnumeratePhysicalDevices = unsafe extern "C" fn(
    instance: VkInstance,
    p_physical_device_count: *mut u32,
    p_physical_devices: *mut VkPhysicalDevice,
) -> i32;
type PfnVkGetPhysicalDeviceProperties = unsafe extern "C" fn(
    physical_device: VkPhysicalDevice,
    p_properties: *mut VkPhysicalDeviceProperties,
);
type PfnVkEnumerateDeviceExtensionProperties = unsafe extern "C" fn(
    physical_device: VkPhysicalDevice,
    p_layer_name: *const c_char,
    p_property_count: *mut u32,
    p_properties: *mut VkExtensionProperties,
) -> i32;
type PfnVkGetPhysicalDeviceProperties2 = unsafe extern "C" fn(
    physical_device: VkPhysicalDevice,
    p_properties: *mut VkPhysicalDeviceProperties2,
);

#[link(name = "dl")]
extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

extern "C" {
    fn unsetenv(name: *const c_char) -> c_int;
    fn setenv(name: *const c_char, value: *const c_char, overwrite: c_int) -> c_int;
    fn fork() -> i32;
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
    fn waitpid(pid: i32, status: *mut c_int, options: c_int) -> i32;
}

struct DlGuard(*mut c_void);

impl Drop for DlGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                dlclose(self.0);
            }
        }
    }
}

struct InstanceGuard {
    instance: VkInstance,
    destroy: PfnVkDestroyInstance,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.instance.is_null() {
            unsafe {
                (self.destroy)(self.instance, null());
            }
        }
    }
}

struct FdGuard(c_int);

impl FdGuard {
    fn take(&mut self) -> c_int {
        let fd = self.0;
        self.0 = -1;
        fd
    }
}

impl Drop for FdGuard {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe {
                close(self.0);
            }
        }
    }
}

/// Keep discovery independent of layers and DRI_PRIME's optional GPU hiding.
/// Driver/ICD overrides remain intact so discovery uses the game's driver.
fn prepare_environment() -> Result<(), String> {
    let unset_names = [
        c"DRI_PRIME",
        c"VK_INSTANCE_LAYERS",
        c"VK_LOADER_LAYERS_ENABLE",
        c"VK_LOADER_LAYERS_ALLOW",
    ];
    for name in unset_names {
        if unsafe { unsetenv(name.as_ptr()) } != 0 {
            return Err(format!(
                "steam-gpu-uuid: unsetenv({}): {}",
                name.to_string_lossy(),
                std::io::Error::last_os_error()
            ));
        }
    }
    let set_pairs = [
        (c"VK_LOADER_LAYERS_DISABLE", c"~all~"),
        (c"DISABLE_LSFG", c"1"),
        (c"DISABLE_LSFGVK", c"1"),
        (c"DISABLE_LSFGVK_DUAL_GPU", c"1"),
    ];
    for (name, val) in set_pairs {
        if unsafe { setenv(name.as_ptr(), val.as_ptr(), 1) } != 0 {
            return Err(format!(
                "steam-gpu-uuid: setenv({}): {}",
                name.to_string_lossy(),
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

fn open_vulkan_loader() -> Result<DlGuard, String> {
    let mut candidates: Vec<CString> = Vec::new();
    candidates.push(CString::new("libvulkan.so.1").unwrap());
    if let Some(lib_dir) = option_env!("STEAM_DUAL_GPU_VULKAN_LIB_DIR") {
        if !lib_dir.is_empty() {
            if let Ok(path) = CString::new(format!("{lib_dir}/libvulkan.so.1")) {
                candidates.push(path);
            }
        }
    }

    let mut last_err = String::from("unknown dlopen error");
    for candidate in &candidates {
        let handle = unsafe { dlopen(candidate.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if !handle.is_null() {
            return Ok(DlGuard(handle));
        }
        let err_ptr = unsafe { dlerror() };
        if !err_ptr.is_null() {
            last_err = unsafe { CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned();
        }
    }
    Err(format!(
        "steam-gpu-uuid: failed to load libvulkan.so.1: {last_err}"
    ))
}

unsafe fn load_instance_proc<T: Copy>(
    get_proc: PfnVkGetInstanceProcAddr,
    instance: VkInstance,
    name: &CStr,
) -> Result<T, String> {
    assert!(size_of::<T>() == size_of::<*const c_void>());
    let f = get_proc(instance, name.as_ptr()).ok_or_else(|| {
        format!(
            "steam-gpu-uuid: missing Vulkan symbol {}",
            name.to_string_lossy()
        )
    })?;
    Ok(std::mem::transmute_copy(&f))
}

unsafe fn enumerate_devices(
    enum_fn: PfnVkEnumeratePhysicalDevices,
    instance: VkInstance,
) -> Result<Vec<VkPhysicalDevice>, String> {
    loop {
        let mut count: u32 = 0;
        let res = enum_fn(instance, &mut count, null_mut());
        if res != VK_SUCCESS {
            return Err(format!("steam-gpu-uuid: device enumeration failed ({res})"));
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut devices = vec![null_mut(); count as usize];
        let res = enum_fn(instance, &mut count, devices.as_mut_ptr());
        if res == VK_SUCCESS {
            devices.truncate(count as usize);
            return Ok(devices);
        }
        if res != VK_INCOMPLETE {
            return Err(format!("steam-gpu-uuid: device enumeration failed ({res})"));
        }
    }
}

unsafe fn supports_pci_properties(
    enum_ext_fn: PfnVkEnumerateDeviceExtensionProperties,
    device: VkPhysicalDevice,
) -> Result<bool, String> {
    loop {
        let mut count: u32 = 0;
        let res = enum_ext_fn(device, null(), &mut count, null_mut());
        if res != VK_SUCCESS {
            return Err(format!(
                "steam-gpu-uuid: extension enumeration failed ({res})"
            ));
        }
        if count == 0 {
            return Ok(false);
        }
        let zeroed_ext: VkExtensionProperties = zeroed();
        let mut extensions = vec![zeroed_ext; count as usize];
        let res = enum_ext_fn(device, null(), &mut count, extensions.as_mut_ptr());
        if res == VK_SUCCESS {
            extensions.truncate(count as usize);
            let supported = extensions.iter().any(|ext| {
                let nul = ext
                    .extension_name
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(ext.extension_name.len());
                &ext.extension_name[..nul] == VK_EXT_PCI_BUS_INFO_EXTENSION_NAME
            });
            return Ok(supported);
        }
        if res != VK_INCOMPLETE {
            return Err(format!(
                "steam-gpu-uuid: extension enumeration failed ({res})"
            ));
        }
    }
}

pub fn query_vulkan_uuid_in_process(
    pci_text: &str,
    requested: &PciAddress,
) -> Result<[u8; VK_UUID_SIZE], String> {
    prepare_environment()?;
    let dl = open_vulkan_loader()?;

    unsafe {
        let sym = dlsym(dl.0, c"vkGetInstanceProcAddr".as_ptr());
        if sym.is_null() {
            return Err("steam-gpu-uuid: missing vkGetInstanceProcAddr".to_string());
        }
        let get_proc: PfnVkGetInstanceProcAddr = std::mem::transmute(sym);
        let create_instance: PfnVkCreateInstance =
            load_instance_proc(get_proc, null_mut(), c"vkCreateInstance")?;

        let app = VkApplicationInfo {
            s_type: VK_STRUCTURE_TYPE_APPLICATION_INFO,
            p_next: null(),
            p_application_name: c"steam-gpu-uuid".as_ptr(),
            application_version: 0,
            p_engine_name: null(),
            engine_version: 0,
            api_version: VK_API_VERSION_1_1,
        };
        let create = VkInstanceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            p_next: null(),
            flags: 0,
            p_application_info: &app,
            enabled_layer_count: 0,
            pp_enabled_layer_names: null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: null(),
        };

        let mut instance: VkInstance = null_mut();
        let res = create_instance(&create, null(), &mut instance);
        if res != VK_SUCCESS {
            return Err(format!(
                "steam-gpu-uuid: Vulkan 1.1 instance creation failed ({res})"
            ));
        }

        let destroy_instance: PfnVkDestroyInstance =
            load_instance_proc(get_proc, instance, c"vkDestroyInstance")?;
        let _instance_guard = InstanceGuard {
            instance,
            destroy: destroy_instance,
        };

        let enumerate_devices_fn: PfnVkEnumeratePhysicalDevices =
            load_instance_proc(get_proc, instance, c"vkEnumeratePhysicalDevices")?;
        let get_props_fn: PfnVkGetPhysicalDeviceProperties =
            load_instance_proc(get_proc, instance, c"vkGetPhysicalDeviceProperties")?;
        let enum_ext_fn: PfnVkEnumerateDeviceExtensionProperties =
            load_instance_proc(get_proc, instance, c"vkEnumerateDeviceExtensionProperties")?;
        let get_props2_fn: PfnVkGetPhysicalDeviceProperties2 =
            load_instance_proc(get_proc, instance, c"vkGetPhysicalDeviceProperties2")?;

        let devices = enumerate_devices(enumerate_devices_fn, instance)?;
        let mut found = false;
        let mut uuid = [0u8; VK_UUID_SIZE];
        let zero_uuid = [0u8; VK_UUID_SIZE];

        for dev in devices {
            let mut basic: VkPhysicalDeviceProperties = zeroed();
            get_props_fn(dev, &mut basic);
            if basic.api_version < VK_API_VERSION_1_1 {
                continue;
            }
            if !supports_pci_properties(enum_ext_fn, dev)? {
                continue;
            }

            let mut pci = VkPhysicalDevicePCIBusInfoPropertiesEXT {
                s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT,
                p_next: null_mut(),
                pci_domain: 0,
                pci_bus: 0,
                pci_device: 0,
                pci_function: 0,
            };
            let mut id = VkPhysicalDeviceIDProperties {
                s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
                p_next: (&mut pci as *mut VkPhysicalDevicePCIBusInfoPropertiesEXT).cast(),
                device_uuid: [0; VK_UUID_SIZE],
                driver_uuid: [0; VK_UUID_SIZE],
                device_luid: [0; 8],
                device_node_mask: 0,
                device_luid_valid: 0,
            };
            let mut props = VkPhysicalDeviceProperties2 {
                s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                p_next: (&mut id as *mut VkPhysicalDeviceIDProperties).cast(),
                properties: zeroed(),
            };
            get_props2_fn(dev, &mut props);

            if pci.pci_domain != requested.domain
                || pci.pci_bus != requested.bus
                || pci.pci_device != requested.device
                || pci.pci_function != requested.function
            {
                continue;
            }
            if id.device_uuid == zero_uuid {
                return Err(format!(
                    "steam-gpu-uuid: GPU {pci_text} returned an empty device UUID"
                ));
            }
            if found && uuid != id.device_uuid {
                return Err(format!(
                    "steam-gpu-uuid: GPU {pci_text} has ambiguous UUIDs across Vulkan drivers"
                ));
            }
            uuid = id.device_uuid;
            found = true;
        }

        if !found {
            return Err(format!(
                "steam-gpu-uuid: no Vulkan 1.1 GPU with PCI bus properties matches {pci_text}"
            ));
        }
        Ok(uuid)
    }
}

pub fn format_uuid_hex(uuid: &[u8; VK_UUID_SIZE]) -> String {
    let mut out = String::with_capacity(VK_UUID_SIZE * 2);
    for byte in uuid {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn write_all_fd(fd: c_int, mut buf: &[u8]) {
    while !buf.is_empty() {
        let written = unsafe { write(fd, buf.as_ptr().cast(), buf.len()) };
        if written < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(EINTR_ERRNO) {
                continue;
            }
            break;
        }
        if written == 0 {
            break;
        }
        buf = &buf[written as usize..];
    }
}

fn query_vulkan_uuid_forked(pci_text: &str, requested: &PciAddress) -> Result<String, String> {
    let mut fds = [-1 as c_int; 2];
    if unsafe { pipe2(fds.as_mut_ptr(), O_CLOEXEC) } != 0 {
        return Err(format!(
            "steam-gpu-uuid: pipe2 failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let read_guard = FdGuard(fds[0]);
    let mut write_guard = FdGuard(fds[1]);

    let pid = unsafe { fork() };
    if pid < 0 {
        return Err(format!(
            "steam-gpu-uuid: fork failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if pid == 0 {
        drop(read_guard);
        let write_fd = write_guard.take();
        match query_vulkan_uuid_in_process(pci_text, requested) {
            Ok(uuid) => {
                let mut payload = [0u8; 1 + VK_UUID_SIZE];
                payload[0] = 0;
                payload[1..].copy_from_slice(&uuid);
                write_all_fd(write_fd, &payload);
                unsafe {
                    close(write_fd);
                    _exit(0);
                }
            }
            Err(msg) => {
                let mut payload = Vec::with_capacity(1 + msg.len());
                payload.push(1);
                payload.extend_from_slice(msg.as_bytes());
                write_all_fd(write_fd, &payload);
                unsafe {
                    close(write_fd);
                    _exit(1);
                }
            }
        }
    }

    drop(write_guard);
    let read_fd = read_guard.0;
    let mut response = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = unsafe { read(read_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(EINTR_ERRNO) {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        response.extend_from_slice(&chunk[..n as usize]);
        if response.len() > 4096 {
            break;
        }
    }
    drop(read_guard);

    let mut status: c_int = 0;
    loop {
        let waited = unsafe { waitpid(pid, &mut status, 0) };
        if waited < 0 && std::io::Error::last_os_error().raw_os_error() == Some(EINTR_ERRNO) {
            continue;
        }
        break;
    }

    if response.first() == Some(&0) && response.len() == 1 + VK_UUID_SIZE {
        let mut uuid = [0u8; VK_UUID_SIZE];
        uuid.copy_from_slice(&response[1..]);
        return Ok(format_uuid_hex(&uuid));
    }
    if response.first() == Some(&1) {
        return Err(String::from_utf8_lossy(&response[1..]).into_owned());
    }
    Err(format!(
        "steam-gpu-uuid: Vulkan probe process exited abnormally (status={status})"
    ))
}

pub fn resolve_render_gpu_uuid(pci_text: &str) -> Result<String, String> {
    if let Some(helper) = std::env::var_os("STEAM_DUAL_GPU_UUID_HELPER") {
        if !helper.is_empty() {
            let output = Command::new(&helper)
                .arg(pci_text)
                .env("DISABLE_LSFG", "1")
                .env("DISABLE_LSFGVK", "1")
                .env("DISABLE_LSFGVK_DUAL_GPU", "1")
                .output()
                .map_err(|err| format!("steam-gpu-uuid: failed to run helper: {err}"))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(if stderr.is_empty() {
                    format!("steam-gpu-uuid: helper exited with {}", output.status)
                } else {
                    stderr
                });
            }
            let uuid = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if uuid.is_empty() {
                return Err("steam-gpu-uuid: helper returned an empty UUID".to_string());
            }
            return Ok(uuid);
        }
    }

    let requested = parse_pci_strict(pci_text).ok_or_else(|| {
        format!("steam-gpu-uuid: invalid PCI address for UUID query: {pci_text}")
    })?;
    query_vulkan_uuid_forked(pci_text, &requested)
}

pub fn run_gpu_uuid_cli(arg: Option<&str>) -> i32 {
    let Some(pci_text) = arg else {
        eprintln!("Usage: steam-dual-gpu --gpu-uuid dddd:bb:dd.f (hexadecimal PCI address)");
        return 2;
    };
    let Some(requested) = parse_pci_strict(pci_text) else {
        eprintln!("Usage: steam-dual-gpu --gpu-uuid dddd:bb:dd.f (hexadecimal PCI address)");
        return 2;
    };
    match query_vulkan_uuid_in_process(pci_text, &requested) {
        Ok(uuid) => {
            println!("{}", format_uuid_hex(&uuid));
            0
        }
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_pci_addresses() {
        assert_eq!(
            parse_pci_strict("0000:0b:00.0"),
            Some(PciAddress {
                domain: 0,
                bus: 0x0b,
                device: 0,
                function: 0,
            })
        );
        assert_eq!(
            parse_pci_strict("0000:1F:1f.7"),
            Some(PciAddress {
                domain: 0,
                bus: 0x1f,
                device: 0x1f,
                function: 7,
            })
        );
        assert_eq!(parse_pci_strict("0000:0b:20.0"), None);
        assert_eq!(parse_pci_strict("0000:0b:00.8"), None);
        assert_eq!(parse_pci_strict("0000:0b:00"), None);
        assert_eq!(parse_pci_strict("0000:zz:00.0"), None);
    }

    #[test]
    fn formats_uuid_as_lowercase_hex() {
        let uuid = [
            0x00, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ];
        assert_eq!(format_uuid_hex(&uuid), "000000000b0000000000000000000000");
    }
}
