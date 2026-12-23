//! 「このコンピュータについて」に出す値を集める。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

pub fn read_text(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// os-release・machine-info の KEY=VALUE 形式を読む。
/// sh の文法での引用を外し、崩れた引用は両端の引用符だけ落とす。
pub fn parse_key_value(text: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let parsed = match split_shlex(value) {
            Some(parts) => parts.join(" "),
            None => value
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_string(),
        };
        result.insert(key.to_string(), parsed);
    }
    result
}

fn split_shlex(input: &str) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c.is_ascii_whitespace() {
            if in_token {
                parts.push(std::mem::take(&mut current));
                in_token = false;
            }
            continue;
        }
        in_token = true;
        match c {
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(ch) => current.push(ch),
                    None => return None,
                }
            },
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(esc @ ('"' | '\\' | '$' | '`')) => current.push(esc),
                        Some('\n') => {}
                        Some(other) => {
                            current.push('\\');
                            current.push(other);
                        }
                        None => return None,
                    },
                    Some(ch) => current.push(ch),
                    None => return None,
                }
            },
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(ch) => current.push(ch),
                None => return None,
            },
            ch => current.push(ch),
        }
    }
    if in_token {
        parts.push(current);
    }
    Some(parts)
}

/// /run/udev/data/<id> の "E:KEY=VALUE" 行を辞書にする。
pub fn parse_udev_data(text: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("E:") {
            if let Some((key, value)) = rest.split_once('=') {
                result.insert(key.to_string(), value.to_string());
            }
        }
    }
    result
}

/// ディスク容量を 10 進 (1 TB = 10^12 B) で有効数字 3 桁にする。
pub fn format_decimal_size(size: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = size as f64;
    let mut unit = 0usize;
    while value >= 999.5 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        return format!("{} B", value as u64);
    }
    let mut text = if value >= 99.5 {
        format!("{value:.0}")
    } else if value >= 9.95 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    };
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    format!("{text} {}", UNITS[unit])
}

/// メモリ・VRAM を 2 進 (1 GB = 2^30 B) で出す。
pub fn format_gib(size: u64) -> String {
    let gib = size as f64 / (1u64 << 30) as f64;
    if gib >= 1.0 {
        let rounded = gib.round();
        if (gib - rounded).abs() < 0.05 {
            return format!("{} GB", rounded as u64);
        }
        return format!("{gib:.1} GB");
    }
    format!("{} MB", (size as f64 / (1u64 << 20) as f64).round() as u64)
}

pub fn pick_computer_name(machine_info: Option<&str>, hostname: Option<&str>) -> Option<String> {
    if let Some(info) = machine_info {
        if let Some(pretty) = parse_key_value(info).get("PRETTY_HOSTNAME") {
            let trimmed = pretty.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    hostname
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(ToString::to_string)
}

const DMI_PLACEHOLDERS: &[&str] = &[
    "",
    "to be filled by o.e.m.",
    "to be filled by oem",
    "default string",
    "system product name",
    "system manufacturer",
    "system version",
    "system serial number",
    "base board product name",
    "not applicable",
    "not specified",
    "not available",
    "none",
    "oem",
    "o.e.m.",
    "type1productconfigid",
    "type2 - board product name",
    "invalid",
    "unknown",
    "standard",
    "empty",
    "x.x",
    "0123456789",
    "1234567890",
];

fn vendor_short_name(vendor: &str) -> &str {
    match vendor.trim().to_lowercase().as_str() {
        "asustek computer inc." | "asustek computer inc" => "ASUS",
        "micro-star international co., ltd." | "micro-star international co., ltd" => "MSI",
        "gigabyte technology co., ltd." => "Gigabyte",
        "lenovo" => "Lenovo",
        "dell inc." => "Dell",
        "hewlett-packard" | "hp" => "HP",
        "acer" => "Acer",
        "framework" => "Framework",
        "intel corporation" => "Intel",
        "qemu" => "QEMU",
        "innotek gmbh" => "VirtualBox",
        _ => vendor.trim(),
    }
}

pub fn is_dmi_placeholder(value: Option<&str>) -> bool {
    match value {
        None => true,
        Some(v) => {
            let lowered = v.trim().to_lowercase();
            DMI_PLACEHOLDERS.contains(&lowered.as_str())
        }
    }
}

fn join_vendor(vendor: Option<&str>, product: &str) -> String {
    let product = product.trim();
    let Some(vendor) = vendor else {
        return product.to_string();
    };
    let short = vendor_short_name(vendor);
    if product.to_lowercase().starts_with(&short.to_lowercase()) {
        product.to_string()
    } else {
        format!("{short} {product}")
    }
}

pub fn pick_machine_model(dmi: &HashMap<String, Option<String>>) -> Option<String> {
    let ok = |key: &str| -> Option<String> {
        let value = dmi.get(key).and_then(|v| v.as_deref());
        if is_dmi_placeholder(value) {
            None
        } else {
            value.map(|v| v.trim().to_string())
        }
    };

    let sys_vendor = ok("sys_vendor");
    let mut product = ok("product_name");
    if let (Some(sv), Some(prod)) = (sys_vendor.as_deref(), product.as_deref()) {
        let chosen = if sv.eq_ignore_ascii_case("lenovo") {
            ok("product_version").unwrap_or_else(|| prod.to_string())
        } else {
            prod.to_string()
        };
        return Some(join_vendor(Some(sv), &chosen));
    }

    let board_vendor = ok("board_vendor");
    let board = ok("board_name");
    if let (Some(bv), Some(bn)) = (board_vendor.as_deref(), board.as_deref()) {
        return Some(join_vendor(Some(bv), bn));
    }

    product = product.or(board);
    product.map(|prod| join_vendor(sys_vendor.as_deref().or(board_vendor.as_deref()), &prod))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuInfo {
    pub model: String,
    pub cores: Option<usize>,
    pub threads: usize,
}

impl CpuInfo {
    pub fn detail(&self) -> String {
        match self.cores {
            Some(c) if c != self.threads => format!("{c} コア・{} スレッド", self.threads),
            Some(c) => format!("{c} コア"),
            None => format!("{} スレッド", self.threads),
        }
    }
}

pub fn clean_cpu_model(name: &str) -> String {
    let r1 = Regex::new(r"\((?:R|TM|tm|r)\)|[®™]").unwrap();
    let r2 = Regex::new(r"\s+@\s*[\d.]+\s*[GM]Hz\s*$").unwrap();
    let r3 = Regex::new(r"\s+(?:w/|with)\s+Radeon.*$").unwrap();
    let r4 = Regex::new(r"(?i)\s+\d+-Core(?:\s+Processor)?\s*$").unwrap();
    let r5 = Regex::new(r"\s+(?:CPU|Processor)\s*$").unwrap();
    let r6 = Regex::new(r"\s+CPU\s+").unwrap();
    let r7 = Regex::new(r"\s+").unwrap();

    let t = r1.replace_all(name, "");
    let t = r2.replace_all(&t, "");
    let t = r3.replace_all(&t, "");
    let t = r4.replace_all(&t, "");
    let t = r5.replace_all(&t, "");
    let t = r6.replace_all(&t, " ");
    r7.replace_all(&t, " ").trim().to_string()
}

pub fn parse_cpuinfo(text: &str) -> Option<CpuInfo> {
    let mut blocks: Vec<HashMap<String, String>> = Vec::new();
    let mut current: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        current.insert(key.trim().to_string(), value.trim().to_string());
    }
    if !current.is_empty() {
        blocks.push(current);
    }

    let processors: Vec<&HashMap<String, String>> = blocks
        .iter()
        .filter(|b| b.contains_key("processor"))
        .collect();
    let threads = processors.len();
    if threads == 0 {
        return None;
    }

    let mut model: Option<String> = None;
    for key in ["model name", "Model", "cpu model", "Hardware", "cpu"] {
        for block in &blocks {
            if let Some(val) = block.get(key) {
                if !val.is_empty() {
                    model = Some(val.clone());
                    break;
                }
            }
        }
        if model.is_some() {
            break;
        }
    }
    let model = model?;

    let mut pairs: HashSet<(String, String)> = HashSet::new();
    for block in &processors {
        if let Some(core_id) = block.get("core id") {
            let phys = block
                .get("physical id")
                .cloned()
                .unwrap_or_else(|| "0".to_string());
            pairs.insert((phys, core_id.clone()));
        }
    }
    let cores = if !pairs.is_empty() {
        Some(pairs.len())
    } else {
        let mut per_package: HashMap<String, usize> = HashMap::new();
        for block in &processors {
            if let Some(cc) = block.get("cpu cores") {
                if let Ok(n) = cc.parse::<usize>() {
                    let phys = block
                        .get("physical id")
                        .cloned()
                        .unwrap_or_else(|| "0".to_string());
                    per_package.insert(phys, n);
                }
            }
        }
        let sum: usize = per_package.values().sum();
        if sum > 0 {
            Some(sum)
        } else {
            None
        }
    };

    Some(CpuInfo {
        model: clean_cpu_model(&model),
        cores,
        threads,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryInfo {
    pub size: u64,
    pub kind: Option<String>,
    pub speed_mts: Option<u32>,
    pub exact: bool,
}

impl MemoryInfo {
    pub fn value(&self) -> String {
        if self.exact {
            format_gib(self.size)
        } else {
            format_memtotal(self.size)
        }
    }

    pub fn detail(&self) -> Option<String> {
        match (&self.kind, self.speed_mts) {
            (Some(k), Some(s)) => Some(format!("{k}-{s}")),
            (Some(k), None) => Some(k.clone()),
            _ => None,
        }
    }
}

pub fn parse_meminfo(text: &str) -> Option<u64> {
    let re = Regex::new(r"(?m)^MemTotal:\s+(\d+)\s*kB").unwrap();
    let cap = re.captures(text)?;
    cap.get(1)?.as_str().parse::<u64>().ok().map(|kb| kb * 1024)
}

fn common_memory_gib() -> Vec<u64> {
    let mut set: HashSet<u64> = HashSet::new();
    for n in 0..12 {
        set.insert(1u64 << n);
    }
    for n in 0..11 {
        set.insert(3u64 * (1u64 << n));
    }
    set.extend([18, 36, 72]);
    let mut vec: Vec<u64> = set.into_iter().collect();
    vec.sort_unstable();
    vec
}

pub fn format_memtotal(size: u64) -> String {
    let gib = size as f64 / (1u64 << 30) as f64;
    for common in common_memory_gib() {
        let cf = common as f64;
        if cf >= gib {
            if gib >= cf * 0.9 {
                return format!("{common} GB");
            }
            break;
        }
    }
    format!("{gib:.1} GB")
}

pub fn memory_from_udev(props: &HashMap<String, String>) -> Option<MemoryInfo> {
    let re = Regex::new(r"^MEMORY_DEVICE_(\d+)_SIZE$").unwrap();
    let mut sizes: BTreeMap<usize, u64> = BTreeMap::new();
    for (key, value) in props {
        if let Some(cap) = re.captures(key) {
            if let (Ok(idx), Ok(sz)) = (cap[1].parse::<usize>(), value.parse::<u64>()) {
                if sz > 0 {
                    sizes.insert(idx, sz);
                }
            }
        }
    }
    if sizes.is_empty() {
        return None;
    }

    let mut kind: Option<String> = None;
    let mut speed: Option<u32> = None;
    for index in sizes.keys() {
        if let Some(candidate) = props.get(&format!("MEMORY_DEVICE_{index}_TYPE")) {
            let low = candidate.to_lowercase();
            if !candidate.is_empty() && low != "unknown" && low != "other" {
                kind = Some(candidate.clone());
            }
        }
        for key in [
            format!("MEMORY_DEVICE_{index}_CONFIGURED_SPEED_MTS"),
            format!("MEMORY_DEVICE_{index}_SPEED_MTS"),
        ] {
            if let Some(val) = props.get(&key) {
                if let Ok(sp) = val.parse::<u32>() {
                    if sp > 0 {
                        speed = Some(sp);
                        break;
                    }
                }
            }
        }
        if kind.is_some() {
            break;
        }
    }

    Some(MemoryInfo {
        size: sizes.values().sum(),
        kind,
        speed_mts: speed,
        exact: true,
    })
}

fn pci_vendor_short_name(vendor_id: u32) -> Option<&'static str> {
    match vendor_id {
        0x1002 => Some("AMD"),
        0x10DE => Some("NVIDIA"),
        0x8086 => Some("Intel"),
        0x1AF4 => Some("Virtio"),
        0x15AD => Some("VMware"),
        0x80EE => Some("VirtualBox"),
        0x1234 | 0x1B36 => Some("QEMU"),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct GpuDevice {
    pub vendor_id: u32,
    pub device_id: u32,
    pub revision: Option<u32>,
    pub driver: Option<String>,
    pub boot_vga: bool,
    pub vram: Option<u64>,
    pub udev: HashMap<String, String>,
}

pub fn parse_hex(text: Option<&str>) -> Option<u32> {
    let t = text?.trim();
    if t.is_empty() {
        return None;
    }
    let stripped = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    u32::from_str_radix(stripped, 16).ok()
}

pub fn parse_amdgpu_ids(text: &str, device_id: u32, revision: Option<u32>) -> Option<String> {
    let mut matches: HashMap<u32, String> = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut iter = line.splitn(3, ',');
        let Some(p0) = iter.next().map(str::trim) else {
            continue;
        };
        let Some(p1) = iter.next().map(str::trim) else {
            continue;
        };
        let Some(p2) = iter.next().map(str::trim) else {
            continue;
        };
        if let (Some(dev), Some(rev)) = (parse_hex(Some(p0)), parse_hex(Some(p1))) {
            if dev == device_id && !p2.is_empty() {
                matches.insert(rev, p2.to_string());
            }
        }
    }
    if let Some(rev) = revision {
        if let Some(name) = matches.get(&rev) {
            return Some(name.clone());
        }
    }
    let names: HashSet<&str> = matches.values().map(String::as_str).collect();
    if names.len() == 1 {
        return names.into_iter().next().map(ToString::to_string);
    }
    None
}

pub fn gpu_name_from_hwdb(vendor_id: u32, props: &HashMap<String, String>) -> Option<String> {
    let model = props.get("ID_MODEL_FROM_DATABASE")?.trim();
    if model.is_empty() {
        return None;
    }
    let re_brackets = Regex::new(r"\[([^\]]+)\]").unwrap();
    let name = re_brackets
        .captures_iter(model)
        .last()
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .unwrap_or_else(|| model.to_string());

    let vendor = pci_vendor_short_name(vendor_id)
        .map(ToString::to_string)
        .or_else(|| {
            let raw = props.get("ID_VENDOR_FROM_DATABASE")?.trim();
            let r_br = Regex::new(r"\s*\[[^\]]*\]").unwrap();
            let r_suf = Regex::new(r",?\s+(?:Inc\.?|Corporation|Corp\.?|Co\.,? Ltd\.?|Ltd\.?|GmbH)$")
                .unwrap();
            let cleaned = r_br.replace_all(raw, "");
            let cleaned = r_suf.replace_all(&cleaned, "").trim().to_string();
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        });

    match vendor {
        Some(v) if !name.to_lowercase().starts_with(&v.to_lowercase()) => {
            Some(format!("{v} {name}"))
        }
        _ => Some(name),
    }
}

pub fn describe_gpu(gpu: &GpuDevice, amdgpu_ids: Option<&str>) -> (String, Option<String>) {
    let mut name = None;
    if gpu.vendor_id == 0x1002 {
        if let Some(ids) = amdgpu_ids {
            name = parse_amdgpu_ids(ids, gpu.device_id, gpu.revision);
        }
    }
    if name.is_none() {
        name = gpu_name_from_hwdb(gpu.vendor_id, &gpu.udev);
    }
    let final_name = name.unwrap_or_else(|| {
        match (pci_vendor_short_name(gpu.vendor_id), gpu.driver.as_deref()) {
            (Some(v), Some(d)) => format!("{v} ({d})"),
            _ => gpu
                .driver
                .clone()
                .unwrap_or_else(|| format!("{:04x}:{:04x}", gpu.vendor_id, gpu.device_id)),
        }
    });
    let detail = gpu.vram.filter(|&v| v > 0).map(format_gib);
    (final_name, detail)
}

pub fn pick_boot_mount(mounts: Option<&str>) -> String {
    let Some(mounts) = mounts else {
        return "/".to_string();
    };
    let mut fstypes: HashMap<&str, &str> = HashMap::new();
    for line in mounts.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 {
            fstypes.insert(parts[1], parts[2]);
        }
    }
    if matches!(
        fstypes.get("/").copied(),
        Some("tmpfs" | "ramfs" | "rootfs")
    ) && fstypes.contains_key("/nix")
    {
        return "/nix".to_string();
    }
    "/".to_string()
}

pub fn describe_disk(total: u64, available: u64) -> Option<(String, String)> {
    if total == 0 {
        return None;
    }
    Some((
        format_decimal_size(total),
        format!("空き {}", format_decimal_size(available)),
    ))
}

pub fn describe_os(os_release: &str) -> Option<(String, Option<String>)> {
    let fields = parse_key_value(os_release);
    let name = fields
        .get("PRETTY_NAME")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| {
            [fields.get("NAME"), fields.get("VERSION")]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        });
    if name.is_empty() {
        return None;
    }
    let build = fields
        .get("BUILD_ID")
        .or_else(|| fields.get("VERSION"))
        .or_else(|| fields.get("VERSION_ID"))
        .filter(|b| !b.is_empty() && !name.contains(b.as_str()))
        .cloned();
    Some((name, build))
}

pub fn describe_desktop(
    shell_version: Option<&str>,
    current_desktop: Option<&str>,
    session_type: Option<&str>,
) -> Option<(String, Option<String>)> {
    let desktop_name = current_desktop
        .and_then(|d| d.split(':').map(str::trim).find(|s| !s.is_empty()));
    let ver = shell_version.map(str::trim).filter(|v| !v.is_empty());

    let label = match (ver, desktop_name) {
        (Some(v), Some(name)) if v.chars().next().is_some_and(|c| c.is_ascii_digit()) => {
            format!("{name} {v}")
        }
        (Some(v), _) => v.to_string(),
        (None, Some(name)) => name.to_string(),
        (None, None) => return None,
    };

    let session = match session_type.unwrap_or("").trim().to_lowercase().as_str() {
        "wayland" => Some("Wayland".to_string()),
        "x11" => Some("X11".to_string()),
        _ => None,
    };
    Some((label, session))
}

pub fn describe_kernel(sysname: &str, release: &str) -> Option<String> {
    if release.is_empty() {
        return None;
    }
    Some(format!("{sysname} {release}").trim().to_string())
}

pub fn choose_settings_command<F>(find_program: F, override_path: Option<&str>) -> Option<Vec<String>>
where
    F: Fn(&str) -> Option<String>,
{
    let first = override_path.filter(|s| !s.is_empty()).unwrap_or("nixos-system-settings");
    let found = find_program(first)?;
    Some(vec![found, "--panel".to_string(), "system".to_string()])
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub computer_name: Option<String>,
    pub machine_model: Option<String>,
    pub cpu: Option<CpuInfo>,
    pub gpus: Vec<(String, Option<String>)>,
    pub memory: Option<MemoryInfo>,
    pub disk: Option<(String, String)>,
    pub os: Option<(String, Option<String>)>,
    pub kernel: Option<String>,
}

const DMI_DIR: &str = "/sys/devices/virtual/dmi/id";
const DRM_DIR: &str = "/sys/class/drm";
const UDEV_DATA_DIR: &str = "/run/udev/data";

pub fn read_dmi() -> HashMap<String, Option<String>> {
    let keys = [
        "sys_vendor",
        "product_name",
        "product_version",
        "board_vendor",
        "board_name",
    ];
    let mut map = HashMap::new();
    for key in keys {
        let val = read_text(&Path::new(DMI_DIR).join(key))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        map.insert(key.to_string(), val);
    }
    map
}

pub fn read_gpus() -> Vec<GpuDevice> {
    let mut gpus = Vec::new();
    let mut seen = HashSet::new();
    let Ok(entries) = fs::read_dir(DRM_DIR) else {
        return gpus;
    };
    let mut card_paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    card_paths.sort();

    let re_card = Regex::new(r"^card\d+$").unwrap();
    for card in card_paths {
        let Some(name) = card.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !re_card.is_match(name) {
            continue;
        }
        let device = card.join("device");
        let Some(vendor) = parse_hex(read_text(&device.join("vendor")).as_deref()) else {
            continue;
        };
        let Some(product) = parse_hex(read_text(&device.join("device")).as_deref()) else {
            continue;
        };
        let uevent = parse_key_value(read_text(&device.join("uevent")).as_deref().unwrap_or(""));
        let slot = uevent.get("PCI_SLOT_NAME").cloned();
        if let Some(ref s) = slot {
            if !seen.insert(s.clone()) {
                continue;
            }
        }
        let driver = fs::read_link(device.join("driver"))
            .ok()
            .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(ToString::to_string))
            .or_else(|| uevent.get("DRIVER").cloned());
        let vram = read_text(&device.join("mem_info_vram_total"))
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&v| v > 0);
        let udev = slot
            .as_deref()
            .and_then(|s| read_text(&Path::new(UDEV_DATA_DIR).join(format!("+pci:{s}"))))
            .map(|t| parse_udev_data(&t))
            .unwrap_or_default();
        let boot_vga = read_text(&device.join("boot_vga"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);

        gpus.push(GpuDevice {
            vendor_id: vendor,
            device_id: product,
            revision: parse_hex(read_text(&device.join("revision")).as_deref()),
            driver,
            boot_vga,
            vram,
            udev,
        });
    }
    gpus.sort_by_key(|gpu| !gpu.boot_vga);
    gpus
}

pub fn read_amdgpu_ids() -> Option<String> {
    let env_path = std::env::var("NIXOS_ABOUT_AMDGPU_IDS").unwrap_or_default();
    let candidates = [
        env_path.as_str(),
        "/run/current-system/sw/share/libdrm/amdgpu.ids",
        "/usr/share/libdrm/amdgpu.ids",
    ];
    for candidate in candidates {
        if !candidate.is_empty() {
            if let Some(text) = read_text(Path::new(candidate)) {
                return Some(text);
            }
        }
    }
    None
}

pub fn read_memory() -> Option<MemoryInfo> {
    if let Some(text) = read_text(&Path::new(UDEV_DATA_DIR).join("+dmi:id")) {
        if let Some(info) = memory_from_udev(&parse_udev_data(&text)) {
            return Some(info);
        }
    }
    let meminfo = read_text(Path::new("/proc/meminfo"))?;
    let total = parse_meminfo(&meminfo)?;
    Some(MemoryInfo {
        size: total,
        kind: None,
        speed_mts: None,
        exact: false,
    })
}

pub fn read_disk() -> Option<(String, String)> {
    let mount = pick_boot_mount(read_text(Path::new("/proc/self/mounts")).as_deref());
    let c_path = std::ffi::CString::new(mount).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let total = (stat.f_blocks as u64).saturating_mul(stat.f_frsize as u64);
    let avail = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
    describe_disk(total, avail)
}

fn get_hostname() -> Option<String> {
    let mut buf = [0 as libc::c_char; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) };
    if rc == 0 {
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if !s.is_empty() {
            return Some(s);
        }
    }
    read_text(Path::new("/proc/sys/kernel/hostname"))
}

fn get_uname() -> (String, String) {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::uname(&mut uts) };
    if rc != 0 {
        return (String::new(), String::new());
    }
    let sysname = unsafe { CStr::from_ptr(uts.sysname.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let release = unsafe { CStr::from_ptr(uts.release.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    (sysname, release)
}

pub fn collect() -> Summary {
    let mut summary = Summary::default();
    let hostname = get_hostname();
    summary.computer_name = pick_computer_name(
        read_text(Path::new("/etc/machine-info")).as_deref(),
        hostname.as_deref(),
    );
    summary.machine_model = pick_machine_model(&read_dmi());
    summary.cpu = read_text(Path::new("/proc/cpuinfo")).and_then(|t| parse_cpuinfo(&t));

    let gpus = read_gpus();
    let amdgpu_ids = if gpus.iter().any(|g| g.vendor_id == 0x1002) {
        read_amdgpu_ids()
    } else {
        None
    };
    let mut described = Vec::new();
    for gpu in &gpus {
        let entry = describe_gpu(gpu, amdgpu_ids.as_deref());
        if !described.contains(&entry) {
            described.push(entry);
        }
    }
    summary.gpus = described;
    summary.memory = read_memory();
    summary.disk = read_disk();
    summary.os = read_text(Path::new("/etc/os-release"))
        .or_else(|| read_text(Path::new("/usr/lib/os-release")))
        .and_then(|t| describe_os(&t));
    let (sysname, release) = get_uname();
    summary.kernel = describe_kernel(&sysname, &release);
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpuinfo_block(
        processor: usize,
        core: usize,
        model: &str,
        physical: usize,
        cores: usize,
    ) -> String {
        format!(
            "processor\t: {processor}\n\
             vendor_id\t: AuthenticAMD\n\
             model name\t: {model}\n\
             cpu MHz\t\t: 3000.000\n\
             physical id\t: {physical}\n\
             siblings\t: {}\n\
             core id\t\t: {core}\n\
             cpu cores\t: {cores}\n\
             flags\t\t: fpu vme de pse tsc msr\n",
            cores * 2
        )
    }

    const OS_RELEASE: &str = r#"ANSI_COLOR="0;38;2;126;186;228"
BUG_REPORT_URL="https://github.com/NixOS/nixpkgs/issues"
BUILD_ID="26.05.20260921.1e8bc65"
CPE_NAME="cpe:/o:nixos:nixos:26.05"
DEFAULT_HOSTNAME=nixos
HOME_URL="https://nixos.org/"
ID=nixos
ID_LIKE=""
LOGO="nix-snowflake"
NAME=NixOS
PRETTY_NAME="NixOS 26.05 (Yarara)"
VERSION="26.05 (Yarara)"
VERSION_CODENAME=yarara
VERSION_ID="26.05"
"#;

    const AMDGPU_IDS: &str = "# List of AMDGPU IDs\n\
        1.0.0\n\
        7480,\tC0,\tAMD Radeon RX 7600 XT\n\
        747E,\tC8,\tAMD Radeon RX 7800 XT\n\
        747E,\tD8,\tAMD Radeon RX 7800M\n\
        747E,\tFF,\tAMD Radeon RX 7700 XT\n\
        73BF,\tC1,\tAMD Radeon RX 6900 XT\n\
        73BF,\tC3,\tAMD Radeon RX 6900 XT\n";

    #[test]
    fn cpu_ryzen_smt() {
        let text: String = (0..16)
            .map(|n| cpuinfo_block(n, n % 8, "AMD Ryzen 7 5700X3D 8-Core Processor", 0, 8))
            .collect::<Vec<_>>()
            .join("\n");
        let cpu = parse_cpuinfo(&text).unwrap();
        assert_eq!(cpu.model, "AMD Ryzen 7 5700X3D");
        assert_eq!(cpu.cores, Some(8));
        assert_eq!(cpu.threads, 16);
        assert_eq!(cpu.detail(), "8 コア・16 スレッド");
    }

    #[test]
    fn cpu_intel_and_arm() {
        let intel: String = (0..4)
            .map(|n| cpuinfo_block(n, n, "Intel(R) Core(TM) i7-8700 CPU @ 3.20GHz", 0, 4))
            .collect::<Vec<_>>()
            .join("\n");
        let cpu = parse_cpuinfo(&intel).unwrap();
        assert_eq!(cpu.model, "Intel Core i7-8700");
        assert_eq!(cpu.detail(), "4 コア");

        let dual: String = (0..4)
            .map(|n| {
                cpuinfo_block(
                    n,
                    n % 2,
                    "Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz",
                    n / 2,
                    2,
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(parse_cpuinfo(&dual).unwrap().cores, Some(4));

        let rpi = "processor\t: 0\nBogoMIPS\t: 108.00\n\nprocessor\t: 1\n\nHardware\t: BCM2835\nModel\t\t: Raspberry Pi 4 Model B Rev 1.1\n";
        let cpu_rpi = parse_cpuinfo(rpi).unwrap();
        assert_eq!(cpu_rpi.model, "Raspberry Pi 4 Model B Rev 1.1");
        assert_eq!(cpu_rpi.cores, None);
        assert_eq!(cpu_rpi.threads, 2);
        assert_eq!(cpu_rpi.detail(), "2 スレッド");
        assert!(parse_cpuinfo("").is_none());
        assert!(parse_cpuinfo("processor\t: 0\n").is_none());
    }

    #[test]
    fn clean_cpu_models() {
        let cases = [
            ("AMD Ryzen 9 7950X 16-Core Processor", "AMD Ryzen 9 7950X"),
            (
                "AMD Ryzen 7 PRO 7840U w/ Radeon 780M Graphics",
                "AMD Ryzen 7 PRO 7840U",
            ),
            (
                "AMD Ryzen 7 5800H with Radeon Graphics",
                "AMD Ryzen 7 5800H",
            ),
            (
                "12th Gen Intel(R) Core(TM) i7-1260P",
                "12th Gen Intel Core i7-1260P",
            ),
            ("Intel(R) Core(TM) Ultra 7 155H", "Intel Core Ultra 7 155H"),
            ("AMD EPYC 7763 64-Core Processor", "AMD EPYC 7763"),
            ("Intel(R) Celeron(R) N4020 CPU @ 1.10GHz", "Intel Celeron N4020"),
        ];
        for (raw, expected) in cases {
            assert_eq!(clean_cpu_model(raw), expected);
        }
    }

    #[test]
    fn memory_parsing_and_formatting() {
        let meminfo = "MemTotal:       65765680 kB\nMemFree:        12345678 kB\n";
        assert_eq!(parse_meminfo(meminfo), Some(65765680 * 1024));
        assert!(parse_meminfo("MemFree: 1 kB\n").is_none());

        let info = MemoryInfo {
            size: 65765680 * 1024,
            kind: None,
            speed_mts: None,
            exact: false,
        };
        assert_eq!(info.value(), "64 GB");
        assert_eq!(info.detail(), None);

        assert_eq!(
            format_memtotal((13.5 * (1u64 << 30) as f64) as u64),
            "13.5 GB"
        );
        assert_eq!(
            format_memtotal((7.6 * (1u64 << 30) as f64) as u64),
            "8 GB"
        );
        assert_eq!(
            format_memtotal((23.3 * (1u64 << 30) as f64) as u64),
            "24 GB"
        );

        let udev_dmi = "I:8856614\nE:MEMORY_DEVICE_0_PRESENT=0\nE:MEMORY_DEVICE_1_SIZE=34359738368\nE:MEMORY_DEVICE_1_TYPE=DDR4\nE:MEMORY_DEVICE_1_SPEED_MTS=3200\nE:MEMORY_DEVICE_1_CONFIGURED_SPEED_MTS=3200\nE:MEMORY_DEVICE_3_SIZE=34359738368\nE:MEMORY_DEVICE_3_TYPE=DDR4\nE:MEMORY_DEVICE_3_SPEED_MTS=3200\n";
        let mem = memory_from_udev(&parse_udev_data(udev_dmi)).unwrap();
        assert_eq!(mem.size, 64 << 30);
        assert_eq!(mem.value(), "64 GB");
        assert_eq!(mem.detail().as_deref(), Some("DDR4-3200"));
    }

    #[test]
    fn os_and_machine_tests() {
        let fields = parse_key_value(OS_RELEASE);
        assert_eq!(fields["PRETTY_NAME"], "NixOS 26.05 (Yarara)");
        assert_eq!(fields["ID_LIKE"], "");
        assert_eq!(
            describe_os(OS_RELEASE),
            Some((
                "NixOS 26.05 (Yarara)".to_string(),
                Some("26.05.20260921.1e8bc65".to_string())
            ))
        );
        assert_eq!(
            parse_key_value("PRETTY_NAME=\"Broken\n")["PRETTY_NAME"],
            "Broken"
        );

        assert_eq!(
            pick_computer_name(
                Some("PRETTY_HOSTNAME=\"Takeshi の デスクトップ\"\n"),
                Some("nixos")
            )
            .as_deref(),
            Some("Takeshi の デスクトップ")
        );

        let mut dmi = HashMap::new();
        dmi.insert("sys_vendor".into(), Some("To Be Filled By O.E.M.".into()));
        dmi.insert("product_name".into(), Some("B550M Steel Legend".into()));
        dmi.insert("board_vendor".into(), Some("ASRock".into()));
        dmi.insert("board_name".into(), Some("B550M Steel Legend".into()));
        assert_eq!(
            pick_machine_model(&dmi).as_deref(),
            Some("ASRock B550M Steel Legend")
        );

        let mut lenovo = HashMap::new();
        lenovo.insert("sys_vendor".into(), Some("LENOVO".into()));
        lenovo.insert("product_name".into(), Some("20XWCTO1WW".into()));
        lenovo.insert("product_version".into(), Some("ThinkPad X1 Carbon Gen 9".into()));
        assert_eq!(
            pick_machine_model(&lenovo).as_deref(),
            Some("Lenovo ThinkPad X1 Carbon Gen 9")
        );
    }

    #[test]
    fn gpu_and_disk_tests() {
        assert_eq!(
            parse_amdgpu_ids(AMDGPU_IDS, 0x747E, Some(0xC8)).as_deref(),
            Some("AMD Radeon RX 7800 XT")
        );
        assert_eq!(
            parse_amdgpu_ids(AMDGPU_IDS, 0x747E, Some(0xFF)).as_deref(),
            Some("AMD Radeon RX 7700 XT")
        );
        assert_eq!(parse_amdgpu_ids(AMDGPU_IDS, 0x747E, Some(0x01)), None);
        assert_eq!(
            parse_amdgpu_ids(AMDGPU_IDS, 0x73BF, Some(0xCF)).as_deref(),
            Some("AMD Radeon RX 6900 XT")
        );

        let gpu = GpuDevice {
            vendor_id: 0x1002,
            device_id: 0x747E,
            revision: Some(0xC8),
            driver: Some("amdgpu".into()),
            boot_vga: true,
            vram: Some(17163091968),
            udev: parse_udev_data(
                "E:ID_VENDOR_FROM_DATABASE=Advanced Micro Devices, Inc. [AMD/ATI]\nE:ID_MODEL_FROM_DATABASE=Navi 32 [Radeon RX 7700 XT / 7800 XT]\n",
            ),
        };
        assert_eq!(
            describe_gpu(&gpu, Some(AMDGPU_IDS)),
            ("AMD Radeon RX 7800 XT".into(), Some("16 GB".into()))
        );
        assert_eq!(
            describe_gpu(&gpu, None),
            ("AMD Radeon RX 7700 XT / 7800 XT".into(), Some("16 GB".into()))
        );

        assert_eq!(
            describe_disk(1966785490944, 626829316096),
            Some(("1.97 TB".into(), "空き 627 GB".into()))
        );
        assert_eq!(format_decimal_size(512), "512 B");
        assert_eq!(format_decimal_size(1_000_000_000_000), "1 TB");
        assert_eq!(format_decimal_size(12_345_678_901), "12.3 GB");
        assert_eq!(format_gib(512 << 20), "512 MB");
    }

    #[test]
    fn desktop_and_settings_tests() {
        assert_eq!(
            describe_desktop(
                Some("Ringo 1.0 (Rust/Smithay)"),
                Some("Ringo"),
                Some("wayland")
            ),
            Some(("Ringo 1.0 (Rust/Smithay)".into(), Some("Wayland".into())))
        );
        assert_eq!(
            describe_desktop(Some("1.0"), Some("Ringo"), Some("wayland")),
            Some(("Ringo 1.0".into(), Some("Wayland".into())))
        );
        assert_eq!(
            describe_desktop(None, Some("Ringo:Wayland"), Some("wayland")),
            Some(("Ringo".into(), Some("Wayland".into())))
        );
        assert_eq!(describe_desktop(None, None, Some("wayland")), None);
        assert_eq!(
            describe_kernel("Linux", "7.3.6"),
            Some("Linux 7.3.6".into())
        );

        let finder = |name: &str| -> Option<String> {
            match name {
                "nixos-system-settings" => Some("/run/current-system/sw/bin/nixos-system-settings".into()),
                _ => None,
            }
        };
        assert_eq!(
            choose_settings_command(finder, None),
            Some(vec![
                "/run/current-system/sw/bin/nixos-system-settings".into(),
                "--panel".into(),
                "system".into()
            ])
        );
    }
}
