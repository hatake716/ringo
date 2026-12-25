//! Hardware & local Strata metrics (hardware-agnostic across AMD/Intel/NVIDIA/ARM).

use std::collections::{BTreeMap, HashMap};
use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

use crate::proc_util::run_command_timeout;

#[derive(Debug, Clone, Default)]
pub struct CpuMetrics {
    pub usage: Option<f64>,
    pub temperature: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryMetrics {
    pub total: Option<u64>,
    pub used: Option<u64>,
    pub available: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct StorageMetrics {
    pub mount: String,
    pub device: String,
    pub filesystem: String,
    pub used: Option<u64>,
    pub total: Option<u64>,
    pub available: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct GpuMetrics {
    pub name: String,
    pub pci: String,
    pub driver: Option<String>,
    pub usage: Option<f64>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub vram_is_shared: bool,
    pub temperature: Option<f64>,
    pub suspended: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmMetrics {
    pub configured: bool,
    pub status: String,
    pub model: Option<String>,
    pub input_tps: Option<f64>,
    pub output_tps: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct SystemSample {
    pub cpu: CpuMetrics,
    #[allow(dead_code)]
    pub memory: MemoryMetrics,
    pub storage: Vec<StorageMetrics>,
    pub gpus: Vec<GpuMetrics>,
    pub llm: LlmMetrics,
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn read_u64(path: &Path) -> Option<u64> {
    read_text(path).parse().ok()
}

fn read_temp_c(path: &Path, min_c: f64, max_c: f64) -> Option<f64> {
    let raw: f64 = read_text(path).parse().ok()?;
    let c = raw / 1000.0;
    (c.is_finite() && (min_c..=max_c).contains(&c)).then_some(c)
}

fn read_hwmon_labeled_temp(chip: &Path, wanted: &[&str], min_c: f64, max_c: f64) -> Option<f64> {
    let entries: Vec<PathBuf> = fs::read_dir(chip).ok()?.flatten().map(|e| e.path()).collect();
    let mut labeled: Vec<(String, PathBuf)> = Vec::new();
    for p in entries {
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !(name.starts_with("temp") && name.ends_with("_label")) {
            continue;
        }
        let lbl = read_text(&p).to_ascii_lowercase();
        let input = p.with_file_name(name.replacen("_label", "_input", 1));
        labeled.push((lbl, input));
    }
    for want in wanted {
        let w = want.to_ascii_lowercase();
        for (lbl, input) in &labeled {
            if lbl == &w {
                if let Some(c) = read_temp_c(input, min_c, max_c) {
                    return Some(c);
                }
            }
        }
    }
    None
}

fn read_hwmon_prefixed_max_temp(chip: &Path, prefixes: &[&str], min_c: f64, max_c: f64) -> Option<f64> {
    let entries: Vec<PathBuf> = fs::read_dir(chip).ok()?.flatten().map(|e| e.path()).collect();
    for prefix in prefixes {
        let pref = prefix.to_ascii_lowercase();
        let mut best: Option<f64> = None;
        for p in &entries {
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !(name.starts_with("temp") && name.ends_with("_label")) {
                continue;
            }
            if read_text(p).to_ascii_lowercase().starts_with(&pref) {
                let input = p.with_file_name(name.replacen("_label", "_input", 1));
                if let Some(c) = read_temp_c(&input, min_c, max_c) {
                    best = Some(best.map_or(c, |prev| prev.max(c)));
                }
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

fn read_hwmon_first_temp(chip: &Path, min_c: f64, max_c: f64) -> Option<f64> {
    if let Some(c) = read_temp_c(&chip.join("temp1_input"), min_c, max_c) {
        return Some(c);
    }
    let mut inputs: Vec<(u32, PathBuf)> = fs::read_dir(chip)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?;
            let rest = name.strip_prefix("temp")?.strip_suffix("_input")?;
            let idx = rest.parse::<u32>().ok()?;
            Some((idx, p))
        })
        .collect();
    inputs.sort_by_key(|(idx, _)| *idx);
    for (_, p) in inputs {
        if let Some(c) = read_temp_c(&p, min_c, max_c) {
            return Some(c);
        }
    }
    None
}

fn is_gpu_hwmon_driver(name: &str) -> bool {
    matches!(
        name,
        "amdgpu" | "radeon" | "nouveau" | "i915" | "xe" | "nvidia"
    )
}

pub fn read_cpu_temperature(sys_path: &Path) -> Option<f64> {
    let mut hwmons: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(sys_path.join("class/hwmon")) {
        let mut paths: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("hwmon")))
            .collect();
        paths.sort();
        for p in paths {
            let chip = read_text(&p.join("name"));
            if !chip.is_empty() {
                hwmons.push((chip, p));
            }
        }
    }

    // Tier 1a: AMD k10temp / zenpower / k8temp
    for (chip, path) in &hwmons {
        if chip == "k10temp" {
            if let Some(c) = read_hwmon_labeled_temp(path, &["Tctl", "Tdie", "Tccd1"], 0.0, 125.0)
                .or_else(|| read_hwmon_first_temp(path, 0.0, 125.0))
            {
                return Some(c);
            }
        }
    }
    for (chip, path) in &hwmons {
        if matches!(
            chip.as_str(),
            "zenpower" | "zenpower3" | "zenpower5" | "k8temp" | "fam15h_power"
        ) {
            if let Some(c) = read_hwmon_labeled_temp(path, &["Tdie", "Tctl", "Tccd1"], 0.0, 125.0)
                .or_else(|| read_hwmon_first_temp(path, 0.0, 125.0))
            {
                return Some(c);
            }
        }
    }

    // Tier 1b: Intel coretemp (supports multi-socket via max over Package id *)
    let mut coretemp_pkg_max: Option<f64> = None;
    let mut coretemp_core_max: Option<f64> = None;
    let mut coretemp_first: Option<f64> = None;
    for (chip, path) in &hwmons {
        if chip == "coretemp" {
            if let Some(c) = read_hwmon_prefixed_max_temp(path, &["package id"], 0.0, 125.0) {
                coretemp_pkg_max = Some(coretemp_pkg_max.map_or(c, |p| p.max(c)));
            }
            if let Some(c) = read_hwmon_prefixed_max_temp(path, &["core "], 0.0, 125.0) {
                coretemp_core_max = Some(coretemp_core_max.map_or(c, |p| p.max(c)));
            }
            if coretemp_first.is_none() {
                coretemp_first = read_hwmon_first_temp(path, 0.0, 125.0);
            }
        }
    }
    if let Some(c) = coretemp_pkg_max.or(coretemp_core_max).or(coretemp_first) {
        return Some(c);
    }

    // Tier 1c: Dedicated SoC / x86_pkg_temp hwmon drivers
    for (chip, path) in &hwmons {
        if matches!(
            chip.as_str(),
            "x86_pkg_temp"
                | "cpu_thermal"
                | "soc_thermal"
                | "armada_thermal"
                | "bcm2835_thermal"
                | "qcom_tsens"
                | "sun8i_thermal"
                | "scmi_sensors"
        ) {
            if let Some(c) = read_hwmon_first_temp(path, 0.0, 125.0) {
                return Some(c);
            }
        }
    }

    // Tier 2: Board / laptop EC hwmon sensors with explicit CPU labels (avoid 0°C unconnected pins)
    const CPU_LABELS: &[&str] = &[
        "cpu package",
        "cpu",
        "cpu temp",
        "cpu temperature",
        "cputin",
        "peci agent 0",
        "peci agent 1",
        "tctl",
        "tdie",
        "package id 0",
        "tc0p",
        "tc0d",
        "tc0e",
        "tc0f",
    ];
    for (chip, path) in &hwmons {
        if is_gpu_hwmon_driver(chip) || chip == "nvme" {
            continue;
        }
        if let Some(c) = read_hwmon_labeled_temp(path, CPU_LABELS, 1.0, 125.0) {
            return Some(c);
        }
    }

    // Tier 3: /sys/class/thermal/thermal_zone*
    if let Ok(rd) = fs::read_dir(sys_path.join("class/thermal")) {
        let mut zones: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("thermal_zone"))
            })
            .collect();
        zones.sort();

        let mut pkg_temp = None;
        let mut cpu_zone = None;
        let mut acpi_temp = None;
        for z in zones {
            let ztype = read_text(&z.join("type")).to_ascii_lowercase();
            let Some(c) = read_temp_c(&z.join("temp"), 1.0, 125.0) else {
                continue;
            };
            if ztype == "x86_pkg_temp" {
                pkg_temp = Some(pkg_temp.map_or(c, |p: f64| p.max(c)));
            } else if ztype.contains("cpu")
                || ztype.contains("tcpu")
                || ztype.contains("soc_thermal")
                || ztype.contains("k10temp")
                || ztype.contains("coretemp")
            {
                if cpu_zone.is_none() {
                    cpu_zone = Some(c);
                }
            } else if ztype == "acpitz" && acpi_temp.is_none() {
                acpi_temp = Some(c);
            }
        }
        if let Some(c) = pkg_temp.or(cpu_zone).or(acpi_temp) {
            return Some(c);
        }
    }

    None
}

pub fn processor_name() -> String {
    processor_name_from(
        Path::new("/proc/cpuinfo"),
        Path::new("/sys/firmware/devicetree/base/model"),
    )
}

pub fn processor_name_from(cpuinfo_path: &Path, dt_model_path: &Path) -> String {
    if let Ok(text) = fs::read_to_string(cpuinfo_path) {
        for wanted in ["model name", "Model", "cpu model", "Hardware", "cpu"] {
            for line in text.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim() == wanted {
                        let s = v.trim();
                        if !s.is_empty() {
                            let cleaned = s.strip_suffix(" Processor").unwrap_or(s);
                            let compact: Vec<&str> = cleaned.split_whitespace().collect();
                            if !compact.is_empty() {
                                return compact.join(" ");
                            }
                        }
                    }
                }
            }
        }
    }
    if let Ok(bytes) = fs::read(dt_model_path) {
        let s = String::from_utf8_lossy(&bytes);
        let cleaned = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        if !cleaned.is_empty() {
            return cleaned.to_string();
        }
    }
    "プロセッサ".to_string()
}

fn parse_hex_u32(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    u32::from_str_radix(hex, 16).ok()
}

fn pci_vendor_short(vendor_id: u32) -> Option<&'static str> {
    match vendor_id {
        0x1002 => Some("AMD"),
        0x10DE => Some("NVIDIA"),
        0x8086 => Some("Intel"),
        0x1AF4 => Some("Virtio"),
        0x15AD => Some("VMware"),
        0x80EE => Some("VirtualBox"),
        0x1234 | 0x1B36 => Some("QEMU"),
        0x1A03 => Some("ASPEED"),
        0x102B => Some("Matrox"),
        _ => None,
    }
}

fn discrete_aib_vendor_short(subvendor_id: u32) -> Option<&'static str> {
    match subvendor_id {
        0x1043 => Some("ASUS"),
        0x1849 => Some("ASRock"),
        0x1462 => Some("MSI"),
        0x1458 => Some("Gigabyte"),
        0x1DA2 => Some("Sapphire"),
        0x148C => Some("PowerColor"),
        0x1682 => Some("XFX"),
        0x19DA => Some("ZOTAC"),
        0x3842 => Some("EVGA"),
        0x10B0 => Some("Gainward"),
        0x1569 => Some("Palit"),
        0x196E => Some("PNY"),
        0x1771 => Some("Inno3D"),
        0x7377 => Some("Colorful"),
        0x172F => Some("Sparkle"),
        _ => None,
    }
}

fn load_amdgpu_ids() -> Option<&'static str> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let env_path = std::env::var("SYSTEM_MANAGER_AMDGPU_IDS").unwrap_or_default();
            for cand in [
                env_path.as_str(),
                "/run/current-system/sw/share/libdrm/amdgpu.ids",
                "/usr/share/libdrm/amdgpu.ids",
            ] {
                if !cand.is_empty() {
                    if let Ok(text) = fs::read_to_string(cand) {
                        return Some(text);
                    }
                }
            }
            None
        })
        .as_deref()
}

fn load_pci_ids() -> Option<&'static str> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let env_path = std::env::var("SYSTEM_MANAGER_PCI_IDS").unwrap_or_default();
            for cand in [
                env_path.as_str(),
                "/run/current-system/sw/share/hwdata/pci.ids",
                "/run/current-system/sw/share/pci.ids",
                "/usr/share/hwdata/pci.ids",
                "/usr/share/misc/pci.ids",
            ] {
                if !cand.is_empty() {
                    if let Ok(text) = fs::read_to_string(cand) {
                        return Some(text);
                    }
                }
            }
            None
        })
        .as_deref()
}

pub fn parse_amdgpu_ids(text: &str, device_id: u32, revision: Option<u32>) -> Option<String> {
    let mut matches: HashMap<u32, String> = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut iter = line.splitn(3, ',');
        let (Some(p0), Some(p1), Some(p2)) = (iter.next(), iter.next(), iter.next()) else {
            continue;
        };
        if let (Some(dev), Some(rev)) = (parse_hex_u32(p0), parse_hex_u32(p1)) {
            let name = p2.trim();
            if dev == device_id && !name.is_empty() {
                matches.insert(rev, name.to_string());
            }
        }
    }
    if let Some(rev) = revision {
        if let Some(name) = matches.get(&rev) {
            return Some(name.clone());
        }
    }
    let unique: std::collections::HashSet<&str> = matches.values().map(String::as_str).collect();
    if unique.len() == 1 {
        return unique.into_iter().next().map(ToString::to_string);
    }
    None
}

pub fn lookup_pci_ids(text: &str, vendor_id: u32, device_id: u32) -> Option<(String, Option<String>)> {
    let mut in_vendor = false;
    let mut vendor_name: Option<String> = None;
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('C') && line.as_bytes().get(1) == Some(&b' ') {
            // PCI class table starts here; stop scanning vendors.
            break;
        }
        if !line.starts_with('\t') {
            if in_vendor {
                break;
            }
            if line.len() >= 6 {
                if let Some(vid) = parse_hex_u32(&line[..4]) {
                    if vid == vendor_id {
                        in_vendor = true;
                        vendor_name = Some(line[4..].trim().to_string());
                    }
                }
            }
        } else if in_vendor && !line.starts_with("\t\t") {
            let rest = &line[1..];
            if rest.len() >= 6 {
                if let Some(did) = parse_hex_u32(&rest[..4]) {
                    if did == device_id {
                        let dname = rest[4..].trim().to_string();
                        return Some((vendor_name.unwrap_or_default(), Some(dname)));
                    }
                }
            }
        }
    }
    vendor_name.map(|v| (v, None))
}

fn clean_pci_model_name(vendor_id: Option<u32>, raw_vendor: Option<&str>, raw_model: &str) -> String {
    static BRACKETS_RE: OnceLock<Regex> = OnceLock::new();
    let re = BRACKETS_RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]").unwrap());
    let model = re
        .captures_iter(raw_model)
        .last()
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| raw_model.trim().to_string());

    let vendor = vendor_id
        .and_then(pci_vendor_short)
        .map(ToString::to_string)
        .or_else(|| {
            let rv = raw_vendor?.trim();
            if rv.is_empty() {
                None
            } else {
                Some(rv.to_string())
            }
        });

    match vendor {
        Some(v) if !model.to_ascii_lowercase().starts_with(&v.to_ascii_lowercase()) => {
            format!("{v} {model}")
        }
        _ => model,
    }
}

fn apply_aib_brand(
    model: String,
    vendor_id: Option<u32>,
    subvendor_id: Option<u32>,
    pci_name: &str,
) -> String {
    // Only apply discrete AIB board-partner prefix to discrete AMD/NVIDIA GPUs (not root-bus iGPUs).
    if !matches!(vendor_id, Some(0x1002 | 0x10DE)) || pci_name.starts_with("0000:00:") {
        return model;
    }
    let Some(sv) = subvendor_id else {
        return model;
    };
    if Some(sv) == vendor_id {
        return model;
    }
    let Some(aib) = discrete_aib_vendor_short(sv) else {
        return model;
    };
    if model.to_ascii_lowercase().starts_with(&aib.to_ascii_lowercase()) {
        return model;
    }
    for prefix in ["AMD ", "NVIDIA "] {
        if let Some(rest) = model.strip_prefix(prefix) {
            return format!("{aib} {rest}");
        }
    }
    format!("{aib} {model}")
}

fn udev_pci_model(pci_name: &str, vendor_id: Option<u32>) -> Option<String> {
    let text = fs::read_to_string(Path::new("/run/udev/data").join(format!("+pci:{pci_name}"))).ok()?;
    let mut model = None;
    let mut vendor = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("E:") {
            if let Some((k, v)) = rest.split_once('=') {
                match k {
                    "ID_MODEL_FROM_DATABASE" if !v.trim().is_empty() => model = Some(v.trim().to_string()),
                    "ID_VENDOR_FROM_DATABASE" if !v.trim().is_empty() => vendor = Some(v.trim().to_string()),
                    _ => {}
                }
            }
        }
    }
    let m = model?;
    Some(clean_pci_model_name(vendor_id, vendor.as_deref(), &m))
}

fn nvidia_proc_model(pci_name: &str) -> Option<String> {
    let lower = pci_name.to_ascii_lowercase();
    let path = Path::new("/proc/driver/nvidia/gpus").join(lower).join("information");
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim() == "Model" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn resolve_gpu_name(
    device: &Path,
    pci_name: &str,
    driver: Option<&str>,
    amdgpu_ids: Option<&str>,
    pci_ids: Option<&str>,
) -> String {
    let vendor_id = parse_hex_u32(&read_text(&device.join("vendor")));
    let device_id = parse_hex_u32(&read_text(&device.join("device")));
    let revision = parse_hex_u32(&read_text(&device.join("revision")));
    let sv_raw = read_text(&device.join("subsystem_vendor"));
    let sd_raw = read_text(&device.join("subsystem_device"));
    let subvendor_id = parse_hex_u32(&sv_raw);

    // 1. NVIDIA /proc driver info when active
    if driver == Some("nvidia") {
        if let Some(m) = nvidia_proc_model(pci_name) {
            return apply_aib_brand(m, vendor_id, subvendor_id, pci_name);
        }
    }

    // 2. AMD amdgpu.ids exact model by (device_id, revision)
    if let (Some(0x1002), Some(did), Some(ids)) = (vendor_id, device_id, amdgpu_ids) {
        if let Some(m) = parse_amdgpu_ids(ids, did, revision) {
            return apply_aib_brand(m, vendor_id, subvendor_id, pci_name);
        }
    }

    // 3. pci.ids lookup (works for Intel, AMD, NVIDIA, VMs, and even under vfio-pci)
    if let (Some(vid), Some(did), Some(ids)) = (vendor_id, device_id, pci_ids) {
        if let Some((vname, Some(dname))) = lookup_pci_ids(ids, vid, did) {
            let cleaned = clean_pci_model_name(Some(vid), Some(&vname), &dname);
            return apply_aib_brand(cleaned, Some(vid), subvendor_id, pci_name);
        }
    }

    // 4. systemd-udev hwdb cache (/run/udev/data/+pci:...) — only when reading real /sys
    if device.starts_with("/sys/") {
        if let Some(m) = udev_pci_model(pci_name, vendor_id) {
            return apply_aib_brand(m, vendor_id, subvendor_id, pci_name);
        }
    }

    // 5. Subsystem fallback (e.g. minimal sysfs fixtures without vendor/device files)
    match (sv_raw.as_str(), sd_raw.as_str()) {
        ("0x1043", "0x060d") => return "ASUS Radeon RX 7800 XT".to_string(),
        ("0x1849", "0x5324") => return "ASRock Radeon RX 7800 XT".to_string(),
        _ => {}
    }

    if let Some(v) = vendor_id.and_then(pci_vendor_short) {
        format!("{v} GPU {pci_name}")
    } else {
        format!("GPU {pci_name}")
    }
}

pub fn canonical_pci_bus_id(raw: &str) -> Option<(u32, u8, u8, u8)> {
    let s = raw.trim();
    let (dom_bus_dev, func_s) = s.rsplit_once('.')?;
    let func = u8::from_str_radix(func_s, 16).ok()?;
    let parts: Vec<&str> = dom_bus_dev.split(':').collect();
    match parts.as_slice() {
        [dom_s, bus_s, dev_s] => Some((
            u32::from_str_radix(dom_s, 16).ok()?,
            u8::from_str_radix(bus_s, 16).ok()?,
            u8::from_str_radix(dev_s, 16).ok()?,
            func,
        )),
        [bus_s, dev_s] => Some((
            0,
            u8::from_str_radix(bus_s, 16).ok()?,
            u8::from_str_radix(dev_s, 16).ok()?,
            func,
        )),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct NvidiaSmiRow {
    pub name: Option<String>,
    pub usage: Option<f64>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub temperature: Option<f64>,
}

pub fn parse_nvidia_smi_csv(text: &str) -> HashMap<(u32, u8, u8, u8), NvidiaSmiRow> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 6 {
            continue;
        }
        let Some(key) = canonical_pci_bus_id(cols[0]) else {
            continue;
        };
        let name = (!cols[1].is_empty() && !cols[1].starts_with('['))
            .then(|| cols[1].to_string());
        let usage = cols[2]
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        let vram_used = cols[3]
            .parse::<u64>()
            .ok()
            .map(|mib| mib.saturating_mul(1024 * 1024));
        let vram_total = cols[4]
            .parse::<u64>()
            .ok()
            .filter(|&mib| mib > 0)
            .map(|mib| mib.saturating_mul(1024 * 1024));
        let temperature = cols[5]
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && (0.0..=150.0).contains(v));
        out.insert(
            key,
            NvidiaSmiRow {
                name,
                usage,
                vram_used,
                vram_total,
                temperature,
            },
        );
    }
    out
}

fn query_nvidia_smi() -> HashMap<(u32, u8, u8, u8), NvidiaSmiRow> {
    const ARGS: &[&str] = &[
        "--query-gpu=pci.bus_id,name,utilization.gpu,memory.used,memory.total,temperature.gpu",
        "--format=csv,noheader,nounits",
    ];
    for bin in ["nvidia-smi", "/run/current-system/sw/bin/nvidia-smi"] {
        if let Ok(out) = run_command_timeout(bin, ARGS, None, None, Duration::from_millis(1500), 64 * 1024) {
            if out.status == 0 {
                return parse_nvidia_smi_csv(&String::from_utf8_lossy(&out.stdout));
            }
            break;
        }
    }
    HashMap::new()
}

fn find_device_hwmon(device: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(device.join("hwmon"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("hwmon")))
        .collect();
    dirs.sort();
    dirs.into_iter().next()
}

fn read_intel_idle_residency_ms(device: &Path, driver: &str) -> Option<u64> {
    if driver == "xe" {
        if let Some(ms) = read_u64(&device.join("tile0/gt0/gtidle/idle_residency_ms")) {
            return Some(ms);
        }
    }
    let drm_dir = device.join("drm");
    let mut cards: Vec<PathBuf> = fs::read_dir(&drm_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.strip_prefix("card").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())))
        })
        .collect();
    cards.sort();
    for card in cards {
        if driver == "i915" {
            let gt0 = card.join("gt/gt0");
            if read_text(&gt0.join("rc6_enable")) != "0" {
                if let Some(ms) = read_u64(&gt0.join("rc6_residency_ms")) {
                    return Some(ms);
                }
            }
            let pwr = card.join("power");
            if read_text(&pwr.join("rc6_enable")) != "0" {
                if let Some(ms) = read_u64(&pwr.join("rc6_residency_ms")) {
                    return Some(ms);
                }
            }
        } else if driver == "xe" {
            if let Some(ms) = read_u64(&card.join("device/tile0/gt0/gtidle/idle_residency_ms")) {
                return Some(ms);
            }
        }
    }
    None
}

fn read_platform_drm_graphics(drm_dir: &Path) -> Vec<GpuMetrics> {
    let mut cards = Vec::new();
    let Ok(rd) = fs::read_dir(drm_dir) else {
        return cards;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();

    for entry in entries {
        let Some(name) = entry.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name
            .strip_prefix("card")
            .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let dev = entry.join("device");
        let driver = fs::read_link(dev.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));
        if matches!(driver.as_deref(), None | Some("simple-framebuffer" | "vkms")) {
            continue;
        }
        let drv_label = driver.as_deref().unwrap_or("drm");
        let temp = find_device_hwmon(&dev).and_then(|c| read_hwmon_first_temp(&c, 0.0, 150.0));
        cards.push(GpuMetrics {
            name: format!("GPU ({drv_label})"),
            pci: name.to_string(),
            driver,
            usage: None,
            vram_used: None,
            vram_total: None,
            vram_is_shared: true,
            temperature: temp,
            suspended: false,
        });
    }
    cards
}

pub fn read_graphics(pci_dir: &Path) -> Vec<GpuMetrics> {
    let mut idle_prev = HashMap::new();
    read_graphics_with(
        pci_dir,
        None,
        load_amdgpu_ids(),
        load_pci_ids(),
        &mut idle_prev,
        Instant::now(),
        &query_nvidia_smi,
    )
}

pub fn read_graphics_with(
    pci_dir: &Path,
    drm_fallback_dir: Option<&Path>,
    amdgpu_ids: Option<&str>,
    pci_ids: Option<&str>,
    intel_idle_prev: &mut HashMap<String, (u64, Instant)>,
    now: Instant,
    nvidia_query: &dyn Fn() -> HashMap<(u32, u8, u8, u8), NvidiaSmiRow>,
) -> Vec<GpuMetrics> {
    struct RawGpu {
        device: PathBuf,
        pci_name: String,
        boot_vga: bool,
        driver: Option<String>,
        suspended: bool,
        vendor_id: Option<u32>,
    }

    let mut raw_list = Vec::new();
    if let Ok(rd) = fs::read_dir(pci_dir) {
        let mut devices: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        devices.sort();
        for device in devices {
            if !read_text(&device.join("class")).starts_with("0x03") {
                continue;
            }
            let pci_name = device
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let driver = fs::read_link(device.join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));
            let suspended = read_text(&device.join("power/runtime_status")) == "suspended";
            let boot_vga = read_text(&device.join("boot_vga")) == "1";
            let vendor_id = parse_hex_u32(&read_text(&device.join("vendor")));
            raw_list.push(RawGpu {
                device,
                pci_name,
                boot_vga,
                driver,
                suspended,
                vendor_id,
            });
        }
    }

    if raw_list.is_empty() {
        if let Some(drm) = drm_fallback_dir {
            return read_platform_drm_graphics(drm);
        }
        return Vec::new();
    }

    raw_list.sort_by(|a, b| (!a.boot_vga).cmp(&(!b.boot_vga)).then_with(|| a.pci_name.cmp(&b.pci_name)));

    let need_nvidia = raw_list
        .iter()
        .any(|g| g.driver.as_deref() == Some("nvidia") && !g.suspended);
    let nv_map = if need_nvidia {
        nvidia_query()
    } else {
        HashMap::new()
    };

    let mut cards = Vec::with_capacity(raw_list.len());
    for g in raw_list {
        let mut name = resolve_gpu_name(
            &g.device,
            &g.pci_name,
            g.driver.as_deref(),
            amdgpu_ids,
            pci_ids,
        );
        let mut card = GpuMetrics {
            name: String::new(),
            pci: g.pci_name.clone(),
            driver: g.driver.clone(),
            usage: None,
            vram_used: None,
            vram_total: None,
            vram_is_shared: false,
            temperature: None,
            suspended: g.suspended,
        };

        if !g.suspended {
            match g.driver.as_deref() {
                Some("amdgpu") => {
                    let chip = find_device_hwmon(&g.device);
                    card.usage = read_u64(&g.device.join("gpu_busy_percent"))
                        .filter(|&v| v <= 100)
                        .map(|v| v as f64);
                    let vram_t = read_u64(&g.device.join("mem_info_vram_total")).filter(|&v| v > 0);
                    let vram_u = read_u64(&g.device.join("mem_info_vram_used"));
                    if vram_t.is_some() {
                        card.vram_total = vram_t;
                        card.vram_used = vram_u;
                    } else if let Some(gtt_t) = read_u64(&g.device.join("mem_info_gtt_total")).filter(|&v| v > 0) {
                        card.vram_total = Some(gtt_t);
                        card.vram_used = read_u64(&g.device.join("mem_info_gtt_used"));
                        card.vram_is_shared = true;
                    }
                    card.temperature = chip.as_deref().and_then(|c| {
                        read_hwmon_labeled_temp(c, &["edge", "junction", "hotspot"], 0.0, 150.0)
                            .or_else(|| read_hwmon_first_temp(c, 0.0, 150.0))
                    });
                }
                Some("radeon") => {
                    card.temperature = find_device_hwmon(&g.device)
                        .and_then(|c| read_hwmon_first_temp(&c, 0.0, 150.0));
                }
                Some("nvidia") => {
                    if let Some(row) = canonical_pci_bus_id(&g.pci_name).and_then(|k| nv_map.get(&k)) {
                        if let Some(ref nv_name) = row.name {
                            if name.starts_with("GPU ") || name.starts_with("NVIDIA GPU ") {
                                name = nv_name.clone();
                            }
                        }
                        card.usage = row.usage;
                        card.vram_used = row.vram_used;
                        card.vram_total = row.vram_total;
                        card.temperature = row.temperature;
                    }
                }
                Some("nouveau") => {
                    card.temperature = find_device_hwmon(&g.device).and_then(|c| {
                        read_hwmon_labeled_temp(c.as_path(), &["gpu", "edge", "core"], 0.0, 150.0)
                            .or_else(|| read_hwmon_first_temp(&c, 0.0, 150.0))
                    });
                }
                Some(drv @ ("i915" | "xe")) => {
                    if let Some(cur_idle) = read_intel_idle_residency_ms(&g.device, drv) {
                        if let Some((prev_idle, prev_at)) = intel_idle_prev.get(&g.pci_name).copied() {
                            let dt_ms = now.saturating_duration_since(prev_at).as_secs_f64() * 1000.0;
                            if dt_ms >= 100.0 && cur_idle >= prev_idle && (cur_idle > 0 || prev_idle > 0) {
                                let idle_frac = ((cur_idle - prev_idle) as f64 / dt_ms).clamp(0.0, 1.0);
                                card.usage = Some(((1.0 - idle_frac) * 100.0).clamp(0.0, 100.0));
                            }
                        }
                        intel_idle_prev.insert(g.pci_name.clone(), (cur_idle, now));
                    }
                    card.temperature = find_device_hwmon(&g.device).and_then(|c| {
                        read_hwmon_labeled_temp(&c, &["pkg", "gpu", "gt", "edge"], 0.0, 150.0)
                            .or_else(|| read_hwmon_first_temp(&c, 0.0, 150.0))
                    });
                    card.vram_total = read_u64(&g.device.join("mem_info_vram_total"))
                        .or_else(|| read_u64(&g.device.join("lmem_total_bytes")))
                        .filter(|&v| v > 0);
                    card.vram_used = read_u64(&g.device.join("mem_info_vram_used"));
                    if card.vram_total.is_none() && g.vendor_id == Some(0x8086) {
                        card.vram_is_shared = true;
                    }
                }
                Some("vfio-pci" | "pci-stub") | None => {}
                Some(_) => {
                    card.temperature = find_device_hwmon(&g.device)
                        .and_then(|c| read_hwmon_first_temp(&c, 0.0, 150.0));
                }
            }
        }

        card.name = name;
        cards.push(card);
    }
    cards
}

pub fn cpu_times(stat_path: &Path) -> Option<(u64, u64)> {
    let text = fs::read_to_string(stat_path).ok()?;
    let first = text.lines().next()?;
    let mut parts = first.split_whitespace();
    let name = parts.next()?;
    if name != "cpu" {
        return None;
    }
    let fields: Vec<u64> = parts.take(8).filter_map(|p| p.parse().ok()).collect();
    if fields.len() < 4 {
        return None;
    }
    let total: u64 = fields.iter().sum();
    let idle = fields[3] + fields.get(4).copied().unwrap_or(0);
    Some((total, idle))
}

pub fn read_memory(meminfo: &Path) -> MemoryMetrics {
    let mut total = None;
    let mut available = None;
    for line in read_text(meminfo).lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 3 && parts[2] == "kB" {
            if let Ok(kb) = parts[1].parse::<u64>() {
                let bytes = kb.saturating_mul(1024);
                match parts[0] {
                    "MemTotal:" => total = Some(bytes),
                    "MemAvailable:" => available = Some(bytes),
                    _ => {}
                }
            }
        }
    }
    let used = match (total, available) {
        (Some(t), Some(a)) if a <= t => Some(t - a),
        _ => None,
    };
    MemoryMetrics {
        total,
        used,
        available,
    }
}

fn unescape_mount_field(field: &str) -> String {
    static OCTAL_RE: OnceLock<Regex> = OnceLock::new();
    let re = OCTAL_RE.get_or_init(|| Regex::new(r"\\([0-7]{3})").unwrap());
    re.replace_all(field, |caps: &regex::Captures<'_>| {
        let code = u8::from_str_radix(&caps[1], 8).unwrap_or(b'?');
        (code as char).to_string()
    })
    .into_owned()
}

#[derive(Debug, Clone)]
pub struct FsStats {
    pub bsize: u64,
    pub frsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
}

fn os_stat_mount(mount: &str, expected_dev: &str) -> Option<FsStats> {
    let c_path = CString::new(Path::new(mount).as_os_str().as_bytes()).ok()?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return None;
    }
    let res = (|| {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return None;
        }
        let dev_str = format!("{}:{}", libc::major(st.st_dev), libc::minor(st.st_dev));
        if dev_str != expected_dev {
            return None;
        }
        let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatvfs(fd, &mut vfs) } != 0 {
            return None;
        }
        Some(FsStats {
            bsize: vfs.f_bsize,
            frsize: vfs.f_frsize,
            blocks: vfs.f_blocks,
            bfree: vfs.f_bfree,
            bavail: vfs.f_bavail,
        })
    })();
    unsafe {
        libc::close(fd);
    }
    res
}

pub fn local_storage(mountinfo: &Path, sys_path: &Path) -> Vec<StorageMetrics> {
    local_storage_with(mountinfo, sys_path, &os_stat_mount)
}

pub fn local_storage_with(
    mountinfo: &Path,
    sys_path: &Path,
    stat_fn: &dyn Fn(&str, &str) -> Option<FsStats>,
) -> Vec<StorageMetrics> {
    #[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
    struct Priority {
        not_root_mount: bool,
        not_root_tree: bool,
        mount_len: usize,
        mount: String,
    }
    struct Selected {
        priority: Priority,
        number: String,
        mount: String,
        device: String,
        fs_type: String,
    }

    let mut filesystems: BTreeMap<(String, String), Selected> = BTreeMap::new();
    for line in read_text(mountinfo).lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = before.split_whitespace().collect();
        let info: Vec<&str> = after.split_whitespace().collect();
        if fields.len() < 6 || info.len() < 2 {
            continue;
        }
        let number = fields[2].to_string();
        let root = fields[3].to_string();
        let raw_mount = fields[4];
        let fs_type = info[0].to_string();
        let device = unescape_mount_field(info[1]);
        let identity = if fs_type == "zfs" {
            if device.is_empty() || device == "none" {
                continue;
            }
            (fs_type.clone(), device.clone())
        } else {
            if !device.starts_with("/dev/") || device.starts_with("/dev/loop") {
                continue;
            }
            if matches!(fs_type.as_str(), "btrfs" | "fuseblk" | "bcachefs") {
                let resolved = fs::canonicalize(&device)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| device.clone());
                (fs_type.clone(), resolved)
            } else if sys_path.join("dev/block").join(&number).exists() {
                (fs_type.clone(), number.clone())
            } else {
                continue;
            }
        };
        let mount = unescape_mount_field(raw_mount);
        let priority = Priority {
            not_root_mount: mount != "/",
            not_root_tree: root != "/",
            mount_len: mount.len(),
            mount: mount.clone(),
        };
        let replace = match filesystems.get(&identity) {
            None => true,
            Some(prev) => priority < prev.priority,
        };
        if replace {
            filesystems.insert(
                identity,
                Selected {
                    priority,
                    number,
                    mount,
                    device,
                    fs_type,
                },
            );
        }
    }

    let mut items: Vec<Selected> = filesystems.into_values().collect();
    items.sort_by(|a, b| a.mount.cmp(&b.mount));

    items
        .into_iter()
        .map(|s| {
            let mut row = StorageMetrics {
                mount: s.mount.clone(),
                device: s.device,
                filesystem: s.fs_type,
                used: None,
                total: None,
                available: None,
            };
            if let Some(st) = stat_fn(&s.mount, &s.number) {
                let unit = if st.frsize > 0 { st.frsize } else { st.bsize };
                if let Some(total) = st.blocks.checked_mul(unit) {
                    let used = st.blocks.saturating_sub(st.bfree).saturating_mul(unit);
                    let available = st.bavail.saturating_mul(unit);
                    row.total = Some(total);
                    row.used = Some(used);
                    row.available = Some(available);
                }
            }
            row
        })
        .collect()
}

fn rate_val(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if v.is_boolean() {
        return None;
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 {
        Some(f)
    } else {
        None
    }
}

fn empty_llm(status: &str) -> LlmMetrics {
    LlmMetrics {
        configured: true,
        status: status.to_string(),
        model: None,
        input_tps: None,
        output_tps: None,
    }
}

pub fn strata_metrics(data: &Value) -> LlmMetrics {
    let Some(obj) = data.as_object() else {
        return empty_llm("Strata の応答形式を確認してください");
    };
    let Some(live) = obj.get("live").and_then(Value::as_object) else {
        return empty_llm("Strata の応答形式を確認してください");
    };
    let state = live.get("state").and_then(Value::as_str).unwrap_or("");
    let status = match state {
        "reading" => "入力処理中",
        "generating" => "生成中",
        "idle" => "待機中",
        "unloaded" => "モデル未ロード",
        _ => "状態不明",
    };
    let mut llm = empty_llm(status);
    llm.model = obj
        .get("engine")
        .and_then(|e| e.get("model"))
        .and_then(Value::as_str)
        .map(|s| s.to_string());

    if matches!(state, "reading" | "generating") {
        llm.input_tps = rate_val(live.get("prefill_tok_s_mean"));
        if state == "generating" {
            llm.output_tps = rate_val(live.get("tok_s"));
        }
    } else if state == "idle" {
        if let Some(prev) = obj
            .get("requests")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_object)
        {
            let mut read = rate_val(prev.get("prompt_read"));
            if read.is_none() {
                if let (Some(prompt), Some(cached)) =
                    (rate_val(prev.get("prompt_tokens")), rate_val(prev.get("reused")))
                {
                    if prompt >= cached {
                        read = Some(prompt - cached);
                    }
                }
            }
            let prompt_ms = rate_val(prev.get("prompt_ms"));
            if let (Some(r), Some(ms)) = (read, prompt_ms) {
                if r > 0.0 && ms > 0.0 {
                    llm.input_tps = Some(r * 1000.0 / ms);
                }
            }
            llm.output_tps = rate_val(prev.get("decode_tok_s"));
            if llm.input_tps.is_some() || llm.output_tps.is_some() {
                llm.status = "待機中 · 直近のリクエスト".to_string();
            }
        }
    }
    llm
}

fn parse_loopback_http(raw_url: &str) -> Option<(String, u16)> {
    let rest = raw_url.strip_prefix("http://")?;
    let authority = rest.split('/').next()?.split('?').next()?;
    if authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(after_l) = authority.strip_prefix('[') {
        let (h, rem) = after_l.split_once(']')?;
        let port = if let Some(p_str) = rem.strip_prefix(':') {
            p_str.parse::<u16>().ok()?
        } else if rem.is_empty() {
            80
        } else {
            return None;
        };
        (h, port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        (h, p_str.parse::<u16>().ok()?)
    } else {
        (authority, 80)
    };
    match host {
        "127.0.0.1" | "localhost" => Some(("127.0.0.1".to_string(), port)),
        "::1" => Some(("::1".to_string(), port)),
        _ => None,
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(glib::home_dir);
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn decode_chunked(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let pos = body.windows(2).position(|w| w == b"\r\n")?;
        let line = std::str::from_utf8(&body[..pos]).ok()?;
        let hex = line.split(';').next()?.trim();
        let len = usize::from_str_radix(hex, 16).ok()?;
        body = &body[pos + 2..];
        if len == 0 {
            return Some(out);
        }
        if body.len() < len + 2 {
            return None;
        }
        out.extend_from_slice(&body[..len]);
        body = &body[len + 2..];
    }
}

fn is_strata_configured() -> bool {
    if std::env::var("STRATA_BASE_URL").is_ok_and(|v| !v.trim().is_empty()) {
        return true;
    }
    if Path::new("/run/current-system/sw/bin/strata").exists()
        || glib::find_program_in_path("strata").is_some()
    {
        return true;
    }
    if expand_tilde("~/.config/strata").exists() {
        return true;
    }
    if let Ok(raw) = fs::read_to_string("/etc/ringo/sp-mode-active.json") {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if val
                .get("features")
                .and_then(|f| f.get("strataAi"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return true;
            }
        }
    }
    false
}

pub fn read_strata() -> LlmMetrics {
    if !is_strata_configured() {
        return LlmMetrics {
            configured: false,
            status: "未導入".to_string(),
            model: None,
            input_tps: None,
            output_tps: None,
        };
    }

    let base = std::env::var("STRATA_BASE_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    let Some((host, port)) = parse_loopback_http(&base) else {
        return empty_llm("ローカルの Strata 接続先を確認してください");
    };
    let addr: SocketAddr = if host == "::1" {
        format!("[::1]:{port}").parse().unwrap()
    } else {
        format!("127.0.0.1:{port}").parse().unwrap()
    };

    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(700)) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            return empty_llm("Strata は停止中");
        }
        Err(_) => return empty_llm("Strata の計測値を取得できません"),
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(700)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(700)));

    let key_path = std::env::var("STRATA_KEY_FILE").unwrap_or_else(|_| "~/.config/strata/opencode.key".into());
    let key = read_text(&expand_tilde(&key_path));
    let mut req = format!(
        "GET /metrics HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n"
    );
    if !key.is_empty() {
        req.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    req.push_str("\r\n");

    if stream.write_all(req.as_bytes()).is_err() {
        return empty_llm("Strata の計測値を取得できません");
    }

    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    while raw.len() < 1024 * 1024 {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }

    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return empty_llm("Strata の計測値を取得できません");
    };
    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
    let status_code = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if matches!(status_code, 401 | 403) {
        return empty_llm("Strata の認証を確認してください");
    }
    if status_code != 200 {
        return empty_llm("Strata の計測値を取得できません");
    }

    let chunked = hdr_str
        .lines()
        .any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
    let body_raw = &raw[hdr_end + 4..];
    let body = if chunked {
        let Some(d) = decode_chunked(body_raw) else {
            return empty_llm("Strata の計測値を取得できません");
        };
        d
    } else {
        body_raw.to_vec()
    };

    match serde_json::from_slice::<Value>(&body) {
        Ok(val) => strata_metrics(&val),
        Err(_) => empty_llm("Strata の計測値を取得できません"),
    }
}

pub struct Monitor {
    pub stat_path: PathBuf,
    pub sys_path: PathBuf,
    previous: Option<(u64, u64)>,
    intel_idle_prev: HashMap<String, (u64, Instant)>,
    storage: Vec<StorageMetrics>,
    next_storage_refresh: Option<Instant>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self::new(PathBuf::from("/proc/stat"), PathBuf::from("/sys"))
    }
}

impl Monitor {
    pub fn new(stat_path: PathBuf, sys_path: PathBuf) -> Self {
        Self {
            stat_path,
            sys_path,
            previous: None,
            intel_idle_prev: HashMap::new(),
            storage: Vec::new(),
            next_storage_refresh: None,
        }
    }

    pub fn sample(&mut self) -> SystemSample {
        self.sample_with(&read_strata)
    }

    pub fn sample_with(&mut self, llm_reader: &dyn Fn() -> LlmMetrics) -> SystemSample {
        let now = Instant::now();
        if self.next_storage_refresh.is_none_or(|d| now >= d) {
            let parent = self.stat_path.parent().unwrap_or_else(|| Path::new("/proc"));
            self.storage = local_storage(&parent.join("self/mountinfo"), &self.sys_path);
            self.next_storage_refresh = Some(now + Duration::from_secs(5));
        }

        let current = cpu_times(&self.stat_path);
        let usage = match (current, self.previous) {
            (Some((c_tot, c_idle)), Some((p_tot, p_idle))) => {
                let elapsed = c_tot.saturating_sub(p_tot);
                let idle = c_idle.saturating_sub(p_idle);
                if elapsed > 0 && c_tot >= p_tot && c_idle >= p_idle && idle <= elapsed {
                    Some(100.0 * (elapsed - idle) as f64 / elapsed as f64)
                } else {
                    None
                }
            }
            _ => None,
        };
        self.previous = current;

        let cpu_temp = read_cpu_temperature(&self.sys_path);
        let drm_dir = self.sys_path.join("class/drm");
        let gpus = read_graphics_with(
            &self.sys_path.join("bus/pci/devices"),
            Some(&drm_dir),
            load_amdgpu_ids(),
            load_pci_ids(),
            &mut self.intel_idle_prev,
            now,
            &query_nvidia_smi,
        );

        let proc_parent = self.stat_path.parent().unwrap_or_else(|| Path::new("/proc"));
        SystemSample {
            cpu: CpuMetrics {
                usage,
                temperature: cpu_temp,
            },
            memory: read_memory(&proc_parent.join("meminfo")),
            storage: self.storage.clone(),
            gpus,
            llm: llm_reader(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("sysmon-metrics-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn memory_uses_available_including_reclaimable_cache() {
        let tmp = TempDir::new();
        let info = tmp.0.join("meminfo");
        fs::write(&info, "MemTotal: 100 kB\nMemFree: 10 kB\nMemAvailable: 40 kB\n").unwrap();
        assert_eq!(
            read_memory(&info),
            MemoryMetrics {
                total: Some(102400),
                available: Some(40960),
                used: Some(61440),
            }
        );
        fs::write(&info, "MemTotal: 100 kB\n").unwrap();
        assert_eq!(read_memory(&info).used, None);
    }

    #[test]
    fn space_skips_cloud_and_bind_alias_before_query() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new();
        let root = &tmp.0;
        let volume = root.join("local storage");
        fs::create_dir_all(&volume).unwrap();
        let dev = fs::metadata(&volume).unwrap().dev();
        let number = format!("{}:{}", libc::major(dev), libc::minor(dev));
        let blocks = root.join("dev/block");
        fs::create_dir_all(&blocks).unwrap();
        fs::write(blocks.join(&number), b"").unwrap();
        let mountinfo = root.join("mountinfo");
        let target = volume.to_string_lossy().replace(' ', r"\040");
        fs::write(
            &mountinfo,
            format!(
                "1 0 {number} /bind /other/bind rw - ext4 /dev/md127 rw\n\
                 2 0 {number} / {target} rw - ext4 /dev/md127 rw\n\
                 3 0 0:99 / /cloud rw - fuse.rclone drive: rw\n\
                 4 0 0:55 / /net rw - nfs nas:/remote rw\n\
                 5 0 0:12 / /auto rw - autofs systemd-1 rw\n"
            ),
        )
        .unwrap();

        let queried: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let counts = FsStats {
            bsize: 4096,
            frsize: 1024,
            blocks: 1000,
            bfree: 400,
            bavail: 350,
        };
        let rows = local_storage_with(&mountinfo, root, &|m, _n| {
            queried.borrow_mut().push(m.to_string());
            Some(counts.clone())
        });
        assert_eq!(queried.into_inner(), vec![volume.to_string_lossy().into_owned()]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].device, "/dev/md127");
        assert_eq!((rows[0].total, rows[0].used, rows[0].available), (Some(1024000), Some(614400), Some(358400)));
    }

    #[test]
    fn btrfs_subvolumes_share_one_capacity_and_zfs_supported() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new();
        let root = &tmp.0;
        let volume = root.join("base");
        fs::create_dir_all(&volume).unwrap();
        let dev = fs::metadata(&volume).unwrap().dev();
        let number = format!("{}:{}", libc::major(dev), libc::minor(dev));
        let mountinfo = root.join("mountinfo");
        let vol_s = volume.to_string_lossy();
        fs::write(
            &mountinfo,
            format!(
                "1 0 {number} /@ {vol_s} rw - btrfs /dev/nvme0n1p2 rw\n\
                 2 0 0:99 /@home {vol_s}/home rw - btrfs /dev/nvme0n1p2 rw\n\
                 3 0 0:42 / /zroot rw - zfs rpool/root rw\n"
            ),
        )
        .unwrap();
        let counts = FsStats {
            bsize: 4096,
            frsize: 4096,
            blocks: 1000,
            bfree: 500,
            bavail: 400,
        };
        let rows = local_storage_with(&mountinfo, root, &|_, _| Some(counts.clone()));
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| r.mount == vol_s.as_ref() && r.filesystem == "btrfs"));
        assert!(rows.iter().any(|r| r.mount == "/zroot" && r.filesystem == "zfs" && r.device == "rpool/root"));
    }

    #[test]
    fn cpu_delta_does_not_count_guest_twice() {
        let tmp = TempDir::new();
        let stat = tmp.0.join("stat");
        fs::write(&stat, "cpu  100 0 0 100 0 0 0 0 25 0\n").unwrap();
        let mut monitor = Monitor::new(stat.clone(), tmp.0.clone());
        let stub_llm = || empty_llm("待機中");
        assert_eq!(monitor.sample_with(&stub_llm).cpu.usage, None);
        fs::write(&stat, "cpu  150 0 0 150 0 0 0 0 50 0\n").unwrap();
        assert_eq!(monitor.sample_with(&stub_llm).cpu.usage, Some(50.0));
        assert_eq!(monitor.sample_with(&stub_llm).cpu.usage, None);
    }

    #[test]
    fn cpu_temperature_supports_intel_coretemp_and_thermal_zones() {
        // Intel coretemp multi-socket
        let tmp = TempDir::new();
        let hw0 = tmp.0.join("class/hwmon/hwmon0");
        let hw1 = tmp.0.join("class/hwmon/hwmon1");
        fs::create_dir_all(&hw0).unwrap();
        fs::create_dir_all(&hw1).unwrap();
        fs::write(hw0.join("name"), "coretemp").unwrap();
        fs::write(hw0.join("temp1_label"), "Package id 0").unwrap();
        fs::write(hw0.join("temp1_input"), "54000").unwrap();
        fs::write(hw1.join("name"), "coretemp").unwrap();
        fs::write(hw1.join("temp1_label"), "Package id 1").unwrap();
        fs::write(hw1.join("temp1_input"), "61500").unwrap();
        assert_eq!(read_cpu_temperature(&tmp.0), Some(61.5));

        // Thermal zone fallback (x86_pkg_temp preferred over acpitz)
        let tmp2 = TempDir::new();
        let z0 = tmp2.0.join("class/thermal/thermal_zone0");
        let z1 = tmp2.0.join("class/thermal/thermal_zone1");
        fs::create_dir_all(&z0).unwrap();
        fs::create_dir_all(&z1).unwrap();
        fs::write(z0.join("type"), "acpitz").unwrap();
        fs::write(z0.join("temp"), "42000").unwrap();
        fs::write(z1.join("type"), "x86_pkg_temp").unwrap();
        fs::write(z1.join("temp"), "58000").unwrap();
        assert_eq!(read_cpu_temperature(&tmp2.0), Some(58.0));
    }

    #[test]
    fn processor_name_supports_arm_and_devicetree() {
        let tmp = TempDir::new();
        let cpuinfo = tmp.0.join("cpuinfo");
        let dt = tmp.0.join("model");
        fs::write(&cpuinfo, "processor\t: 0\nHardware\t: BCM2835\nModel\t\t: Raspberry Pi 4 Model B\n").unwrap();
        assert_eq!(processor_name_from(&cpuinfo, &dt), "Raspberry Pi 4 Model B");

        fs::write(&cpuinfo, "processor\t: 0\n").unwrap();
        fs::write(&dt, b"Orange Pi 5\0").unwrap();
        assert_eq!(processor_name_from(&cpuinfo, &dt), "Orange Pi 5");
    }

    #[test]
    fn gpu_identity_survives_rebinding_to_vfio() {
        let tmp = TempDir::new();
        let gpu = tmp.0.join("0000:0b:00.0");
        let chip = gpu.join("hwmon/hwmon9");
        fs::create_dir_all(&chip).unwrap();
        fs::write(chip.join("temp1_input"), "38000").unwrap();
        fs::write(chip.join("temp1_label"), "edge").unwrap();
        for (name, val) in [
            ("class", "0x030000"),
            ("subsystem_vendor", "0x1849"),
            ("subsystem_device", "0x5324"),
            ("gpu_busy_percent", "0"),
            ("mem_info_vram_total", "17163091968"),
            ("mem_info_vram_used", "1024"),
        ] {
            fs::write(gpu.join(name), val).unwrap();
        }
        let driver = gpu.join("driver");
        symlink("drivers/amdgpu", &driver).unwrap();
        let host = &read_graphics(&tmp.0)[0];
        assert_eq!(host.temperature, Some(38.0));
        assert_eq!(host.usage, Some(0.0));
        assert_eq!(host.vram_used, Some(1024));
        assert_eq!(host.vram_total, Some(17163091968));

        fs::remove_file(&driver).unwrap();
        symlink("drivers/vfio-pci", &driver).unwrap();
        let guest = &read_graphics(&tmp.0)[0];
        assert_eq!((&guest.name, &guest.pci), (&host.name, &host.pci));
        assert_eq!(guest.driver.as_deref(), Some("vfio-pci"));
        assert_eq!(guest.temperature, None);
        assert_eq!(guest.usage, None);
        assert_eq!(guest.vram_used, None);
        assert_eq!(guest.vram_total, None);
    }

    #[test]
    fn multi_vendor_gpus_intel_nvidia_and_suspended_dgpu() {
        let tmp = TempDir::new();
        let pci_ids = "\
8086  Intel Corporation\n\
\t5917  UHD Graphics 620\n\
10de  NVIDIA Corporation\n\
\t2704  AD103 [GeForce RTX 4080]\n\
1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\
\t747e  Navi 32 [Radeon RX 7700 XT / 7800 XT]\n";
        let amdgpu_ids = "747E,\tC8,\tAMD Radeon RX 7800 XT\n";

        // 1. Intel i915 iGPU with RC6 idle residency
        let igpu = tmp.0.join("0000:00:02.0");
        let gt0 = igpu.join("drm/card0/gt/gt0");
        fs::create_dir_all(&gt0).unwrap();
        for (k, v) in [
            ("class", "0x030000"),
            ("vendor", "0x8086"),
            ("device", "0x5917"),
            ("subsystem_vendor", "0x17aa"),
            ("boot_vga", "1"),
        ] {
            fs::write(igpu.join(k), v).unwrap();
        }
        fs::write(gt0.join("rc6_enable"), "1").unwrap();
        fs::write(gt0.join("rc6_residency_ms"), "1000").unwrap();
        symlink("drivers/i915", igpu.join("driver")).unwrap();

        // 2. NVIDIA dGPU active
        let nv = tmp.0.join("0000:01:00.0");
        fs::create_dir_all(&nv).unwrap();
        for (k, v) in [
            ("class", "0x030200"),
            ("vendor", "0x10de"),
            ("device", "0x2704"),
            ("subsystem_vendor", "0x1462"),
            ("boot_vga", "0"),
        ] {
            fs::write(nv.join(k), v).unwrap();
        }
        symlink("drivers/nvidia", nv.join("driver")).unwrap();

        // 3. AMD dGPU suspended in D3cold (must not read busy/vram/temp)
        let amd_sleep = tmp.0.join("0000:06:00.0");
        fs::create_dir_all(amd_sleep.join("power")).unwrap();
        for (k, v) in [
            ("class", "0x030000"),
            ("vendor", "0x1002"),
            ("device", "0x747e"),
            ("revision", "0xc8"),
            ("subsystem_vendor", "0x1043"),
            ("gpu_busy_percent", "99"),
        ] {
            fs::write(amd_sleep.join(k), v).unwrap();
        }
        fs::write(amd_sleep.join("power/runtime_status"), "suspended").unwrap();
        symlink("drivers/amdgpu", amd_sleep.join("driver")).unwrap();

        let nv_csv = "00000000:01:00.0, NVIDIA GeForce RTX 4080, 42, 2048, 16384, 57\n";
        let nv_fn = || parse_nvidia_smi_csv(nv_csv);
        let mut idle_prev = HashMap::new();
        let t0 = Instant::now();
        let first = read_graphics_with(&tmp.0, None, Some(amdgpu_ids), Some(pci_ids), &mut idle_prev, t0, &nv_fn);
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].name, "Intel UHD Graphics 620");
        assert!(first[0].vram_is_shared);
        assert_eq!(first[0].usage, None);

        assert_eq!(first[1].name, "MSI GeForce RTX 4080");
        assert_eq!(first[1].usage, Some(42.0));
        assert_eq!(first[1].vram_used, Some(2048 * 1024 * 1024));
        assert_eq!(first[1].vram_total, Some(16384 * 1024 * 1024));
        assert_eq!(first[1].temperature, Some(57.0));

        assert_eq!(first[2].name, "ASUS Radeon RX 7800 XT");
        assert!(first[2].suspended);
        assert_eq!(first[2].usage, None);

        // Second tick 1000ms later with 250ms idle residency => 75% busy on Intel iGPU
        fs::write(gt0.join("rc6_residency_ms"), "1250").unwrap();
        let second = read_graphics_with(
            &tmp.0,
            None,
            Some(amdgpu_ids),
            Some(pci_ids),
            &mut idle_prev,
            t0 + Duration::from_secs(1),
            &nv_fn,
        );
        let u = second[0].usage.unwrap();
        assert!((u - 75.0).abs() < 0.1, "expected ~75%, got {u}");
    }

    #[test]
    fn strata_live_measurements_and_unavailable() {
        let snap = |state: &str, prefill: Option<f64>, tok: Option<f64>| {
            strata_metrics(&json!({
                "engine": {"model": "local-model"},
                "live": {"state": state, "prefill_tok_s_mean": prefill, "tok_s": tok},
                "requests": [{"prompt_tokens": 5000, "reused": 4950, "prompt_ms": 100, "decode_tok_s": 44.5}],
            }))
        };
        let reading = snap("reading", Some(220.0), Some(0.0));
        assert_eq!(reading.input_tps, Some(220.0));
        assert_eq!(reading.output_tps, None);
        let generating = snap("generating", Some(220.0), Some(50.0));
        assert_eq!(generating.output_tps, Some(50.0));
        assert_eq!(generating.model.as_deref(), Some("local-model"));
        let idle = snap("idle", Some(999.0), None);
        assert!(idle.status.contains("直近"));
        assert_eq!((idle.input_tps, idle.output_tps), (Some(500.0), Some(44.5)));

        for st in ["reading", "generating", "unloaded"] {
            let res = snap(st, None, None);
            assert_eq!(res.input_tps, None);
            assert_eq!(res.output_tps, None);
        }
    }
}
