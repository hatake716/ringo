//! Hardware discovery, disk safety filtering, network helpers, and NixOS install execution.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::model::{
    BIOS_GRUB_BYTES, BootMode, DiskInfo, DiskLayout, ESP_START_MIB, FreeSpaceRegion, GIB,
    InstallAnswers, InstallTargetMode, KeyboardLayout, Language, MIB, MIN_ROOT_BYTES,
    NEW_ESP_BYTES, NEW_ESP_END_MIB, PartitionInfo, PartitionTable, PartitionTarget,
};
use crate::term::InstallProgress;
use crate::sp_presets::{
    render_host_flake_nix, render_initial_flatpak_apps_json, render_initial_local_nix,
    render_install_json, render_standard_sp_overrides_json,
};

const GPT_ESP_GUID: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const GPT_BIOS_GRUB_GUID: &str = "21686148-6449-6e6f-744e-656564454649";
const GPT_MSFT_RES_GUID: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
const GPT_MSFT_RECOVERY_GUID: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";

pub fn detect_boot_mode() -> BootMode {
    if Path::new("/sys/firmware/efi").exists() {
        BootMode::Uefi
    } else {
        BootMode::Bios
    }
}

const REQUIRED_WIN11_X86_64_V3_FLAGS: &[&str] = &[
    "pni", "ssse3", "sse4_1", "sse4_2", "popcnt", "cx16", "lahf_lm", "movbe",
    "xsave", "avx", "f16c", "fma", "abm", "bmi1", "avx2", "bmi2",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuCheckResult {
    pub supported: bool,
    pub is_hypervisor: bool,
    pub vendor: String,
    pub model_name: String,
    pub family: u32,
    pub model: u32,
    pub stepping: u32,
    pub missing_flags: Vec<&'static str>,
    pub reason_ja: String,
    pub reason_en: String,
}

impl CpuCheckResult {
    pub fn summary_label(&self, ja: bool) -> String {
        let name = if !self.model_name.is_empty() {
            self.model_name.as_str()
        } else if !self.vendor.is_empty() {
            self.vendor.as_str()
        } else {
            "x86_64 CPU"
        };
        if self.supported {
            if self.is_hypervisor {
                if ja {
                    format!("{name} [VM] (✓ Windows 11 / x86-64-v3 対応)")
                } else {
                    format!("{name} [VM] (✓ Windows 11 / x86-64-v3 supported)")
                }
            } else if ja {
                format!("{name} (✓ Windows 11 / x86-64-v3 対応)")
            } else {
                format!("{name} (✓ Windows 11 / x86-64-v3 supported)")
            }
        } else if ja {
            format!("{name} (⚠ {})", self.reason_ja)
        } else {
            format!("{name} (⚠ {})", self.reason_en)
        }
    }
}

fn is_win11_cpu_model(vendor: &str, family: u32, model: u32, stepping: u32) -> bool {
    match vendor {
        "AuthenticAMD" => {
            if family >= 0x19 {
                true
            } else {
                family == 0x17 && model >= 0x08 && model != 0x11
            }
        }
        "GenuineIntel" => {
            if family > 6 {
                return true;
            }
            if family != 6 {
                return false;
            }
            match model {
                0x8E | 0x9E => stepping >= 0x0A,
                0x55 => stepping >= 0x04,
                0x66 | 0x6A | 0x6C | 0x7D | 0x7E | 0x8C | 0x8D | 0x8F | 0x97 | 0x9A => true,
                _ => model >= 0xA0,
            }
        }
        _ => false,
    }
}

/// Evaluates whether parsed `/proc/cpuinfo` satisfies `linux-ringo` (Win11 x86-64-v3 baseline).
pub fn parse_cpuinfo_text(text: &str) -> CpuCheckResult {
    let mut vendor = String::new();
    let mut model_name = String::new();
    let mut family: u32 = 0;
    let mut model: u32 = 0;
    let mut stepping: u32 = 0;
    let mut flags: BTreeSet<String> = BTreeSet::new();
    let mut saw_fields = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if saw_fields {
                break;
            }
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key == "processor" && saw_fields {
            break;
        }
        saw_fields = true;
        match key {
            "vendor_id" => vendor = val.to_string(),
            "model name" => model_name = val.to_string(),
            "cpu family" => family = val.parse::<u32>().unwrap_or(0),
            "model" => model = val.parse::<u32>().unwrap_or(0),
            "stepping" => stepping = val.parse::<u32>().unwrap_or(0),
            "flags" => {
                for tok in val.split_whitespace() {
                    flags.insert(tok.to_string());
                }
            }
            _ => {}
        }
    }

    let is_hypervisor = flags.contains("hypervisor");
    let missing_flags: Vec<&'static str> = REQUIRED_WIN11_X86_64_V3_FLAGS
        .iter()
        .copied()
        .filter(|f| !flags.contains(*f))
        .collect();

    if vendor != "GenuineIntel" && vendor != "AuthenticAMD" {
        let shown = if vendor.is_empty() { "unknown" } else { vendor.as_str() };
        return CpuCheckResult {
            supported: false,
            is_hypervisor,
            vendor: vendor.clone(),
            model_name,
            family,
            model,
            stepping,
            missing_flags,
            reason_ja: format!("未対応 CPU ベンダー ({shown}: Intel/AMD の Win11 対応 CPU が必須)"),
            reason_en: format!("unsupported CPU vendor ({shown}: Win11 Intel/AMD required)"),
        };
    }

    if !missing_flags.is_empty() {
        let joined = missing_flags.join(", ");
        return CpuCheckResult {
            supported: false,
            is_hypervisor,
            vendor,
            model_name,
            family,
            model,
            stepping,
            missing_flags,
            reason_ja: format!("x86-64-v3 命令拡張不足 ({joined})"),
            reason_en: format!("missing required x86-64-v3 flags ({joined})"),
        };
    }

    if !is_hypervisor && !is_win11_cpu_model(&vendor, family, model, stepping) {
        return CpuCheckResult {
            supported: false,
            is_hypervisor,
            vendor: vendor.clone(),
            model_name,
            family,
            model,
            stepping,
            missing_flags,
            reason_ja: format!(
                "Win11 非対応の旧世代 CPU (family=0x{family:x}, model=0x{model:x}, stepping=0x{stepping:x})"
            ),
            reason_en: format!(
                "pre-Win11 CPU unsupported (family=0x{family:x}, model=0x{model:x}, stepping=0x{stepping:x})"
            ),
        };
    }

    CpuCheckResult {
        supported: true,
        is_hypervisor,
        vendor,
        model_name,
        family,
        model,
        stepping,
        missing_flags,
        reason_ja: "Windows 11 対応 x86-64-v3 CPU を確認済み".to_string(),
        reason_en: "verified Windows 11-compatible x86-64-v3 CPU".to_string(),
    }
}

/// Checks `/proc/cpuinfo` against `linux-ringo`'s Windows 11 x86-64-v3 requirements.
pub fn check_host_cpu() -> CpuCheckResult {
    match fs::read_to_string("/proc/cpuinfo") {
        Ok(text) => parse_cpuinfo_text(&text),
        Err(err) => CpuCheckResult {
            supported: false,
            is_hypervisor: false,
            vendor: String::new(),
            model_name: String::new(),
            family: 0,
            model: 0,
            stepping: 0,
            missing_flags: Vec::new(),
            reason_ja: format!("/proc/cpuinfo 読み取り失敗: {err}"),
            reason_en: format!("failed to read /proc/cpuinfo: {err}"),
        },
    }
}

/// Detects the primary PCI display controller vendor (kept available for diagnostics).
#[allow(dead_code)]
pub fn detect_gpu_hint() -> Option<String> {
    let entries = fs::read_dir("/sys/bus/pci/devices").ok()?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let class = fs::read_to_string(p.join("class")).unwrap_or_default();
        if !class.trim().starts_with("0x03") {
            continue;
        }
        let vendor = fs::read_to_string(p.join("vendor")).unwrap_or_default();
        let label = match vendor.trim() {
            "0x10de" => "NVIDIA",
            "0x1002" => "AMD Radeon",
            "0x8086" => "Intel Graphics",
            _ => continue,
        };
        if !found.contains(&label) {
            found.push(label);
        }
    }
    if found.is_empty() {
        None
    } else {
        Some(found.join(" + "))
    }
}

/// Lists all valid IANA timezones from `/etc/zoneinfo` or `/usr/share/zoneinfo`.
pub fn list_all_timezones() -> Vec<String> {
    let roots = [
        Path::new("/etc/zoneinfo"),
        Path::new("/usr/share/zoneinfo"),
    ];
    let root = match roots.iter().find(|p| p.is_dir()) {
        Some(p) => *p,
        None => return vec!["Asia/Tokyo".into(), "UTC".into(), "America/New_York".into()],
    };
    let mut out = Vec::new();
    collect_zones(root, root, &mut out);
    out.sort();
    out.dedup();
    out
}

fn collect_zones(base: &Path, cur: &Path, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            "posix" | "right" | "Etc" | "posixrules" | "leap-seconds.list" | "leapseconds"
        ) || name_str.ends_with(".tab")
            || name_str.ends_with(".zi")
        {
            continue;
        }
        if path.is_dir() {
            collect_zones(base, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(base) {
                let s = rel.to_string_lossy().to_string();
                if s.contains('/') || s == "UTC" {
                    out.push(s);
                }
            }
        }
    }
}

/// Applies console keymap immediately when running on a Linux VT.
pub fn apply_console_keymap(kb: KeyboardLayout) {
    let _ = Command::new("loadkeys")
        .arg(kb.console_keymap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Returns true only for live installation media volume labels (never installed `RINGO_ROOT` / `RINGO_EFI`).
fn is_live_media_label(label: &str) -> bool {
    let upper = label.to_ascii_uppercase();
    upper == "RINGO_INSTALLER"
        || upper.starts_with("RINGO_INSTALLER_")
        || upper.starts_with("RINGO_ISO")
        || upper.starts_with("NIXOS_ISO")
        || upper.starts_with("NIXOS_MINIMAL")
        || upper.starts_with("NIXOS_GRAPHICAL")
        || upper.starts_with("NIXOS_LIVE")
}

/// Resolves the block device name(s) backing the live ISO media so they are never offered as install targets.
fn detect_boot_medium_disks() -> BTreeSet<String> {
    let mut protected = BTreeSet::new();
    for mp in ["/iso", "/nix/.ro-store", "/mnt-root", "/run/archiso/bootmnt"] {
        if let Ok(out) = Command::new("findmnt")
            .args(["-no", "SOURCE", mp])
            .output()
        {
            if out.status.success() {
                let src = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if src.starts_with("/dev/") {
                    protected.insert(src.clone());
                    if let Ok(pk) = Command::new("lsblk")
                        .args(["-no", "PKNAME", &src])
                        .output()
                    {
                        for line in String::from_utf8_lossy(&pk.stdout).lines() {
                            let l = line.trim();
                            if !l.is_empty() {
                                protected.insert(format!("/dev/{l}"));
                            }
                        }
                    }
                }
            }
        }
    }
    if let Ok(rd) = fs::read_dir("/dev/disk/by-label") {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if is_live_media_label(&name) {
                if let Ok(target) = fs::canonicalize(entry.path()) {
                    let s = target.to_string_lossy().to_string();
                    protected.insert(s.clone());
                    if let Ok(pk) = Command::new("lsblk").args(["-no", "PKNAME", &s]).output() {
                        for line in String::from_utf8_lossy(&pk.stdout).lines() {
                            let l = line.trim();
                            if !l.is_empty() {
                                protected.insert(format!("/dev/{l}"));
                            }
                        }
                    }
                }
            }
        }
    }
    protected
}

/// Parses a single `lsblk -P` line of `KEY="VAL"` tokens safely without external crates.
fn parse_lsblk_line(line: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut rest = line.trim();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else {
            break;
        };
        let key = rest[..eq].trim().to_string();
        rest = &rest[eq + 1..];
        let val = if let Some(after_q) = rest.strip_prefix('"') {
            let mut v = String::new();
            let mut chars = after_q.chars();
            let mut consumed = 1;
            while let Some(c) = chars.next() {
                consumed += c.len_utf8();
                if c == '\\' {
                    if let Some(esc) = chars.next() {
                        consumed += esc.len_utf8();
                        v.push(esc);
                    }
                } else if c == '"' {
                    break;
                } else {
                    v.push(c);
                }
            }
            rest = rest[consumed..].trim_start();
            v
        } else {
            let end = rest.find(' ').unwrap_or(rest.len());
            let v = rest[..end].to_string();
            rest = rest[end..].trim_start();
            v
        };
        pairs.push((key, val));
    }
    pairs
}

/// Parses `lsblk -P -b -d -o NAME,SIZE,MODEL,TRAN,TYPE,RM,RO` safely without external JSON crates.
pub fn parse_lsblk_pairs(output: &str, protected: &BTreeSet<String>) -> Vec<DiskInfo> {
    let mut disks = Vec::new();
    for line in output.lines() {
        let mut name = String::new();
        let mut size_bytes = 0u64;
        let mut model = String::new();
        let mut transport = String::new();
        let mut dev_type = String::new();
        let mut removable = false;
        let mut read_only = false;

        for (key, val) in parse_lsblk_line(line) {
            match key.as_str() {
                "NAME" => name = val,
                "SIZE" => size_bytes = val.parse::<u64>().unwrap_or(0),
                "MODEL" => model = val.trim().to_string(),
                "TRAN" => transport = val.trim().to_string(),
                "TYPE" => dev_type = val,
                "RM" => removable = val == "1" || val.eq_ignore_ascii_case("true"),
                "RO" => read_only = val == "1" || val.eq_ignore_ascii_case("true"),
                _ => {}
            }
        }

        if dev_type != "disk" || read_only || size_bytes < 4 * 1024 * 1024 * 1024 {
            continue;
        }
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("zram")
            || name.starts_with("sr")
            || name.starts_with("fd")
        {
            continue;
        }
        let path = format!("/dev/{name}");
        if protected.contains(&path) {
            continue;
        }
        disks.push(DiskInfo {
            path,
            size_bytes,
            model,
            transport,
            removable,
        });
    }
    disks
}

#[derive(Debug, Clone)]
struct PartedRow {
    number: u32,
    start_bytes: u64,
    end_bytes: u64,
    size_bytes: u64,
    fs_hint: String,
    name: String,
    flags: String,
}

#[derive(Debug, Clone)]
struct LsblkPartRow {
    path: String,
    disk_path: String,
    size_bytes: u64,
    fstype: String,
    label: String,
    partlabel: String,
    parttype: String,
    mountpoint: String,
}

fn parse_bytes_field(s: &str) -> Option<u64> {
    s.trim().trim_end_matches('B').parse::<u64>().ok()
}

fn has_parted_flag(flags: &str, needle: &str) -> bool {
    flags
        .split(',')
        .any(|f| f.trim().eq_ignore_ascii_case(needle))
}

fn parse_part_number_from_path(part_path: &str, disk_path: &str) -> Option<u32> {
    let suffix = part_path.strip_prefix(disk_path)?;
    let digits = suffix.strip_prefix('p').unwrap_or(suffix);
    digits.parse::<u32>().ok()
}

fn parse_pttype(raw: &str) -> PartitionTable {
    match raw.trim().to_ascii_lowercase().as_str() {
        "gpt" => PartitionTable::Gpt,
        "msdos" | "dos" | "mbr" => PartitionTable::Mbr,
        "" | "unknown" => PartitionTable::None,
        _ => PartitionTable::Other,
    }
}

/// Parses `parted -m -s <disk> unit B print free`.
fn parse_parted_free(
    output: &str,
    disk_path: &str,
) -> (PartitionTable, Vec<PartedRow>, Vec<FreeSpaceRegion>) {
    let mut table = PartitionTable::None;
    let mut rows = Vec::new();
    let mut raw_free = Vec::new();
    let mut seen_header = false;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "BYT;" {
            continue;
        }
        let trimmed = line.trim_end_matches(';');
        let cols: Vec<&str> = trimmed.split(':').collect();
        if !seen_header && cols.len() >= 6 && cols[0].starts_with("/dev/") {
            table = parse_pttype(cols[5]);
            seen_header = true;
            continue;
        }
        if cols.len() >= 5 && cols[4].trim().eq_ignore_ascii_case("free") {
            if let (Some(start), Some(end), Some(size)) = (
                parse_bytes_field(cols[1]),
                parse_bytes_field(cols[2]),
                parse_bytes_field(cols[3]),
            ) {
                raw_free.push((start, end, size));
            }
            continue;
        }
        if cols.len() >= 7 {
            if let (Ok(number), Some(start), Some(end), Some(size)) = (
                cols[0].trim().parse::<u32>(),
                parse_bytes_field(cols[1]),
                parse_bytes_field(cols[2]),
                parse_bytes_field(cols[3]),
            ) {
                rows.push(PartedRow {
                    number,
                    start_bytes: start,
                    end_bytes: end,
                    size_bytes: size,
                    fs_hint: cols[4].trim().to_ascii_lowercase(),
                    name: cols[5].trim().to_string(),
                    flags: cols[6].trim().to_ascii_lowercase(),
                });
            }
        }
    }

    let extended_bounds: Vec<(u64, u64)> = rows
        .iter()
        .filter(|r| {
            table == PartitionTable::Mbr
                && (r.fs_hint == "extended" || has_parted_flag(&r.flags, "extended"))
        })
        .map(|r| (r.start_bytes, r.end_bytes))
        .collect();

    let free_regions = raw_free
        .into_iter()
        .map(|(start_bytes, end_bytes, size_bytes)| {
            let inside_extended = extended_bounds
                .iter()
                .any(|&(es, ee)| start_bytes >= es && end_bytes <= ee);
            FreeSpaceRegion {
                disk_path: disk_path.to_string(),
                start_bytes,
                end_bytes,
                size_bytes,
                inside_extended,
            }
        })
        .collect();

    (table, rows, free_regions)
}

/// Parses `lsblk -P -b -o NAME,PATH,SIZE,TYPE,FSTYPE,LABEL,PARTLABEL,PARTTYPE,PTTYPE,MOUNTPOINT,PKNAME`.
fn parse_lsblk_block_rows(output: &str) -> (String, String, Vec<LsblkPartRow>) {
    let mut disk_pttype = String::new();
    let mut disk_fstype = String::new();
    let mut parts = Vec::new();

    for line in output.lines() {
        let mut name = String::new();
        let mut path = String::new();
        let mut size_bytes = 0u64;
        let mut dev_type = String::new();
        let mut fstype = String::new();
        let mut label = String::new();
        let mut partlabel = String::new();
        let mut parttype = String::new();
        let mut pttype = String::new();
        let mut mountpoint = String::new();
        let mut pkname = String::new();

        for (key, val) in parse_lsblk_line(line) {
            match key.as_str() {
                "NAME" => name = val,
                "PATH" => path = val,
                "SIZE" => size_bytes = val.parse::<u64>().unwrap_or(0),
                "TYPE" => dev_type = val,
                "FSTYPE" => fstype = val.trim().to_string(),
                "LABEL" => label = val.trim().to_string(),
                "PARTLABEL" => partlabel = val.trim().to_string(),
                "PARTTYPE" => parttype = val.trim().to_ascii_lowercase(),
                "PTTYPE" => pttype = val.trim().to_ascii_lowercase(),
                "MOUNTPOINT" => mountpoint = val.trim().to_string(),
                "PKNAME" => pkname = val.trim().to_string(),
                _ => {}
            }
        }

        if path.is_empty() && !name.is_empty() {
            path = format!("/dev/{name}");
        }
        if dev_type == "disk" {
            if disk_pttype.is_empty() {
                disk_pttype = pttype;
            }
            if disk_fstype.is_empty() {
                disk_fstype = fstype;
            }
        } else if dev_type == "part" {
            let disk_path = if !pkname.is_empty() {
                format!("/dev/{pkname}")
            } else {
                String::new()
            };
            parts.push(LsblkPartRow {
                path,
                disk_path,
                size_bytes,
                fstype,
                label,
                partlabel,
                parttype,
                mountpoint,
            });
        }
    }

    (disk_pttype, disk_fstype, parts)
}

fn is_esp_type(parttype: &str, flags: &str) -> bool {
    let pt = parttype.to_ascii_lowercase();
    pt == GPT_ESP_GUID || pt == "0xef" || pt == "ef" || has_parted_flag(flags, "esp")
}

fn is_vfat_fs(fstype: &str) -> bool {
    matches!(
        fstype.to_ascii_lowercase().as_str(),
        "vfat" | "fat32" | "fat16" | "fat" | "msdos"
    )
}

/// Combines `lsblk` metadata and `parted -m unit B print free` geometry into a complete `DiskLayout`.
pub fn build_disk_layout(disk: DiskInfo, lsblk_out: &str, parted_out: &str) -> DiskLayout {
    let (lsblk_pt, whole_disk_fstype, lsblk_parts) = parse_lsblk_block_rows(lsblk_out);
    let (parted_pt, parted_rows, free_regions) = parse_parted_free(parted_out, &disk.path);

    let table = if parted_pt != PartitionTable::None {
        parted_pt
    } else {
        parse_pttype(&lsblk_pt)
    };

    let mut partitions = Vec::new();
    let mut matched_paths = BTreeSet::new();

    for prow in &parted_rows {
        let ppath = partition_path(&disk.path, prow.number);
        let lrow = lsblk_parts.iter().find(|lp| lp.path == ppath);
        if let Some(lp) = lrow {
            matched_paths.insert(lp.path.clone());
        }

        let fstype = lrow
            .map(|lp| lp.fstype.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if prow.fs_hint == "extended" {
                    String::new()
                } else {
                    prow.fs_hint.clone()
                }
            });
        let label = lrow.map(|lp| lp.label.clone()).unwrap_or_default();
        let partlabel = lrow
            .map(|lp| lp.partlabel.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| prow.name.clone());
        let parttype = lrow.map(|lp| lp.parttype.clone()).unwrap_or_default();
        let mountpoint = lrow.map(|lp| lp.mountpoint.clone()).unwrap_or_default();
        let size_bytes = lrow
            .map(|lp| lp.size_bytes)
            .filter(|&s| s > 0)
            .unwrap_or(prow.size_bytes);

        let is_esp = is_esp_type(&parttype, &prow.flags);
        let is_bios_grub =
            parttype == GPT_BIOS_GRUB_GUID || has_parted_flag(&prow.flags, "bios_grub");
        let is_msft_reserved =
            parttype == GPT_MSFT_RES_GUID || has_parted_flag(&prow.flags, "msftres");
        let is_extended = table == PartitionTable::Mbr
            && (matches!(parttype.as_str(), "0x5" | "0x05" | "0xf" | "0x0f" | "0x85")
                || prow.fs_hint == "extended"
                || has_parted_flag(&prow.flags, "extended"));
        let is_logical = table == PartitionTable::Mbr && prow.number >= 5;
        let is_recovery =
            parttype == GPT_MSFT_RECOVERY_GUID || has_parted_flag(&prow.flags, "diag");

        partitions.push(PartitionInfo {
            path: ppath,
            disk_path: disk.path.clone(),
            number: prow.number,
            start_bytes: prow.start_bytes,
            end_bytes: prow.end_bytes,
            size_bytes,
            fstype,
            label,
            partlabel,
            parttype,
            mountpoint,
            is_esp,
            is_bios_grub,
            is_msft_reserved,
            is_extended,
            is_logical,
            is_recovery,
        });
    }

    // Include any lsblk partition missed by parted (e.g. if parted exited early).
    for lp in lsblk_parts {
        if matched_paths.contains(&lp.path) {
            continue;
        }
        let number = parse_part_number_from_path(&lp.path, &disk.path).unwrap_or(0);
        let is_esp = is_esp_type(&lp.parttype, "");
        let is_bios_grub = lp.parttype == GPT_BIOS_GRUB_GUID;
        let is_msft_reserved = lp.parttype == GPT_MSFT_RES_GUID;
        let is_extended = table == PartitionTable::Mbr
            && matches!(lp.parttype.as_str(), "0x5" | "0x05" | "0xf" | "0x0f" | "0x85");
        let is_logical = table == PartitionTable::Mbr && number >= 5;
        let is_recovery = lp.parttype == GPT_MSFT_RECOVERY_GUID;
        partitions.push(PartitionInfo {
            path: lp.path,
            disk_path: disk.path.clone(),
            number,
            start_bytes: 0,
            end_bytes: 0,
            size_bytes: lp.size_bytes,
            fstype: lp.fstype,
            label: lp.label,
            partlabel: lp.partlabel,
            parttype: lp.parttype,
            mountpoint: lp.mountpoint,
            is_esp,
            is_bios_grub,
            is_msft_reserved,
            is_extended,
            is_logical,
            is_recovery,
        });
    }

    partitions.sort_by_key(|p| p.number);

    let has_existing_data = !partitions.is_empty() || !whole_disk_fstype.is_empty();
    let mbr_primary_count = if table == PartitionTable::Mbr {
        partitions
            .iter()
            .filter(|p| p.number >= 1 && p.number <= 4)
            .count()
    } else {
        0
    };
    let has_mbr_extended = partitions.iter().any(|p| p.is_extended);

    DiskLayout {
        disk,
        table,
        whole_disk_fstype,
        partitions,
        free_regions,
        has_existing_data,
        mbr_primary_count,
        has_mbr_extended,
    }
}

fn dry_run_disk_layout(disk: &DiskInfo) -> DiskLayout {
    if disk.path == "/dev/nvme0n1" {
        let p1 = PartitionInfo {
            path: "/dev/nvme0n1p1".into(),
            disk_path: disk.path.clone(),
            number: 1,
            start_bytes: MIB,
            end_bytes: 101 * MIB - 1,
            size_bytes: 100 * MIB,
            fstype: "vfat".into(),
            label: "SYSTEM".into(),
            partlabel: "EFI system partition".into(),
            parttype: GPT_ESP_GUID.into(),
            mountpoint: String::new(),
            is_esp: true,
            is_bios_grub: false,
            is_msft_reserved: false,
            is_extended: false,
            is_logical: false,
            is_recovery: false,
        };
        let p2 = PartitionInfo {
            path: "/dev/nvme0n1p2".into(),
            disk_path: disk.path.clone(),
            number: 2,
            start_bytes: 101 * MIB,
            end_bytes: 117 * MIB - 1,
            size_bytes: 16 * MIB,
            fstype: String::new(),
            label: String::new(),
            partlabel: "Microsoft reserved partition".into(),
            parttype: GPT_MSFT_RES_GUID.into(),
            mountpoint: String::new(),
            is_esp: false,
            is_bios_grub: false,
            is_msft_reserved: true,
            is_extended: false,
            is_logical: false,
            is_recovery: false,
        };
        let p3 = PartitionInfo {
            path: "/dev/nvme0n1p3".into(),
            disk_path: disk.path.clone(),
            number: 3,
            start_bytes: 117 * MIB,
            end_bytes: 117 * MIB + 250 * GIB - 1,
            size_bytes: 250 * GIB,
            fstype: "ntfs".into(),
            label: "Windows".into(),
            partlabel: "Basic data partition".into(),
            parttype: "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7".into(),
            mountpoint: String::new(),
            is_esp: false,
            is_bios_grub: false,
            is_msft_reserved: false,
            is_extended: false,
            is_logical: false,
            is_recovery: false,
        };
        let p4 = PartitionInfo {
            path: "/dev/nvme0n1p4".into(),
            disk_path: disk.path.clone(),
            number: 4,
            start_bytes: 117 * MIB + 250 * GIB,
            end_bytes: 117 * MIB + 330 * GIB - 1,
            size_bytes: 80 * GIB,
            fstype: String::new(),
            label: String::new(),
            partlabel: "Empty partition".into(),
            parttype: "0fc63daf-8483-4772-8e79-3d69d8477de4".into(),
            mountpoint: String::new(),
            is_esp: false,
            is_bios_grub: false,
            is_msft_reserved: false,
            is_extended: false,
            is_logical: false,
            is_recovery: false,
        };
        let free = FreeSpaceRegion {
            disk_path: disk.path.clone(),
            start_bytes: 117 * MIB + 330 * GIB,
            end_bytes: 511 * GIB - 1,
            size_bytes: 511 * GIB - (117 * MIB + 330 * GIB),
            inside_extended: false,
        };
        return DiskLayout {
            disk: disk.clone(),
            table: PartitionTable::Gpt,
            whole_disk_fstype: String::new(),
            partitions: vec![p1, p2, p3, p4],
            free_regions: vec![free],
            has_existing_data: true,
            mbr_primary_count: 0,
            has_mbr_extended: false,
        };
    }

    DiskLayout {
        disk: disk.clone(),
        table: PartitionTable::None,
        whole_disk_fstype: String::new(),
        partitions: Vec::new(),
        free_regions: Vec::new(),
        has_existing_data: false,
        mbr_primary_count: 0,
        has_mbr_extended: false,
    }
}

pub fn inspect_disk_layout(disk: &DiskInfo, dry_run: bool) -> DiskLayout {
    if dry_run {
        return dry_run_disk_layout(disk);
    }
    let lsblk_out = Command::new("lsblk")
        .args([
            "-P",
            "-b",
            "-o",
            "NAME,PATH,SIZE,TYPE,FSTYPE,LABEL,PARTLABEL,PARTTYPE,PTTYPE,MOUNTPOINT,PKNAME",
            &disk.path,
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let parted_out = Command::new("parted")
        .args(["-m", "-s", &disk.path, "unit", "B", "print", "free"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    build_disk_layout(disk.clone(), &lsblk_out, &parted_out)
}

/// Parses formatted FAT EFI System Partitions from a full `lsblk -P` dump, excluding live boot media.
pub fn parse_all_esps_from_lsblk(
    lsblk_out: &str,
    protected: &BTreeSet<String>,
) -> Vec<PartitionInfo> {
    let (_, _, parts) = parse_lsblk_block_rows(lsblk_out);
    let mut esps = Vec::new();
    for lp in parts {
        if protected.contains(&lp.path)
            || (!lp.disk_path.is_empty() && protected.contains(&lp.disk_path))
        {
            continue;
        }
        if is_esp_type(&lp.parttype, "") && is_vfat_fs(&lp.fstype) {
            let number = parse_part_number_from_path(&lp.path, &lp.disk_path).unwrap_or(0);
            esps.push(PartitionInfo {
                path: lp.path,
                disk_path: lp.disk_path,
                number,
                start_bytes: 0,
                end_bytes: 0,
                size_bytes: lp.size_bytes,
                fstype: lp.fstype,
                label: lp.label,
                partlabel: lp.partlabel,
                parttype: lp.parttype,
                mountpoint: lp.mountpoint,
                is_esp: true,
                is_bios_grub: false,
                is_msft_reserved: false,
                is_extended: false,
                is_logical: false,
                is_recovery: false,
            });
        }
    }
    esps
}

/// Discovers all formatted EFI System Partitions across non-live-media disks, preferring `preferred_disk`.
pub fn discover_all_esps(preferred_disk: &str, dry_run: bool) -> Vec<PartitionInfo> {
    let mut esps = if dry_run {
        let nvme = DiskInfo {
            path: "/dev/nvme0n1".into(),
            size_bytes: 512 * GIB,
            model: "DryRun NVMe SSD 512GB".into(),
            transport: "nvme".into(),
            removable: false,
        };
        dry_run_disk_layout(&nvme)
            .partitions
            .into_iter()
            .filter(|p| p.is_esp)
            .collect()
    } else {
        let protected = detect_boot_medium_disks();
        let lsblk_out = Command::new("lsblk")
            .args([
                "-P",
                "-b",
                "-o",
                "NAME,PATH,SIZE,TYPE,FSTYPE,LABEL,PARTLABEL,PARTTYPE,PTTYPE,MOUNTPOINT,PKNAME",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        parse_all_esps_from_lsblk(&lsblk_out, &protected)
    };

    esps.sort_by_key(|e| {
        let on_pref = if e.disk_path == preferred_disk { 0 } else { 1 };
        (on_pref, e.path.clone())
    });
    esps
}

/// Returns candidate free/unallocated installation targets on `layout`, ordered from safest/recommended first.
pub fn eligible_free_targets(
    layout: &DiskLayout,
    boot_mode: BootMode,
    has_existing_esp: bool,
) -> Vec<PartitionTarget> {
    let mut out = Vec::new();

    let need_new_esp_in_gap = boot_mode == BootMode::Uefi && !has_existing_esp;
    let need_bios_grub_in_gap = boot_mode == BootMode::Bios
        && layout.table == PartitionTable::Gpt
        && !layout.partitions.iter().any(|p| p.is_bios_grub);

    let required_gap_bytes = MIN_ROOT_BYTES
        + if need_new_esp_in_gap { NEW_ESP_BYTES } else { 0 }
        + if need_bios_grub_in_gap {
            BIOS_GRUB_BYTES
        } else {
            0
        };

    // 1. Unallocated free-space gaps (safest: never touches any existing partition)
    let mut free_candidates: Vec<&FreeSpaceRegion> = layout
        .free_regions
        .iter()
        .filter(|r| {
            if !layout.can_create_partition_in(r) || r.usable_bytes() < required_gap_bytes {
                return false;
            }
            if need_new_esp_in_gap && layout.table != PartitionTable::Gpt {
                return false;
            }
            true
        })
        .collect();
    free_candidates.sort_by(|a, b| b.usable_bytes().cmp(&a.usable_bytes()));
    for r in free_candidates {
        out.push(PartitionTarget::UnallocatedSpace(r.clone()));
    }

    // Existing partitions require either an existing ESP (UEFI) or non-GPT/existing bios_grub (BIOS).
    let existing_part_bootable = match boot_mode {
        BootMode::Uefi => has_existing_esp,
        BootMode::Bios => {
            layout.table != PartitionTable::Gpt || layout.partitions.iter().any(|p| p.is_bios_grub)
        }
    };

    if existing_part_bootable {
        // 2. Unformatted / empty partitions
        let mut unformatted: Vec<&PartitionInfo> = layout
            .partitions
            .iter()
            .filter(|p| {
                p.is_empty_unformatted()
                    && p.mountpoint.is_empty()
                    && p.size_bytes >= MIN_ROOT_BYTES
            })
            .collect();
        unformatted.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
        for p in unformatted {
            out.push(PartitionTarget::ExistingPartition(p.clone()));
        }

        // 3. Existing Ringo root partitions (clean reinstall in-place)
        let mut ringo_parts: Vec<&PartitionInfo> = layout
            .partitions
            .iter()
            .filter(|p| {
                p.is_ringo_root()
                    && !p.is_empty_unformatted()
                    && !p.is_system_reserved()
                    && p.mountpoint.is_empty()
                    && p.size_bytes >= MIN_ROOT_BYTES
            })
            .collect();
        ringo_parts.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
        for p in ringo_parts {
            out.push(PartitionTarget::ExistingPartition(p.clone()));
        }

        // 4. Other non-system, non-recovery partitions >= MIN_ROOT_BYTES
        //    (e.g. a user-prepared blank NTFS/exFAT/ext4 partition to format for Ringo)
        let mut others: Vec<&PartitionInfo> = layout
            .partitions
            .iter()
            .filter(|p| {
                !p.is_system_reserved()
                    && !p.is_recovery
                    && !p.is_empty_unformatted()
                    && !p.is_ringo_root()
                    && p.mountpoint.is_empty()
                    && p.size_bytes >= MIN_ROOT_BYTES
            })
            .collect();
        others.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
        for p in others {
            out.push(PartitionTarget::ExistingPartition(p.clone()));
        }
    }

    out
}

pub fn discover_disks(dry_run: bool) -> Vec<DiskInfo> {
    if dry_run {
        return vec![
            DiskInfo {
                path: "/dev/nvme0n1".into(),
                size_bytes: 512 * 1024 * 1024 * 1024,
                model: "DryRun NVMe SSD 512GB".into(),
                transport: "nvme".into(),
                removable: false,
            },
            DiskInfo {
                path: "/dev/sda".into(),
                size_bytes: 256 * 1024 * 1024 * 1024,
                model: "DryRun SATA SSD 256GB".into(),
                transport: "sata".into(),
                removable: false,
            },
        ];
    }
    let protected = detect_boot_medium_disks();
    let Ok(out) = Command::new("lsblk")
        .args(["-P", "-b", "-d", "-o", "NAME,SIZE,MODEL,TRAN,TYPE,RM,RO"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_lsblk_pairs(&String::from_utf8_lossy(&out.stdout), &protected)
}

pub const CACHE_NIXOS_INFO_URL: &str = "https://cache.nixos.org/nix-cache-info";
pub const RINGO_CACHE_URL: &str = "https://github.com/hatake716/ringo/releases/download/nix-cache";
pub const RINGO_CACHE_INFO_URL: &str =
    "https://github.com/hatake716/ringo/releases/download/nix-cache/nix-cache-info";
pub const CACHE_NIXOS_PUBKEY: &str =
    "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";
pub const RINGO_CACHE_PUBKEY: &str =
    "ringo-cache-1:TxVMv+0+vwiJc53NRkX8wsuT8vz7XOYOiZPqjZD3FUo=";

fn probe_url_reachable(url: &str) -> bool {
    Command::new("curl")
        .args([
            "--head",
            "--location",
            "--silent",
            "--fail",
            "--connect-timeout",
            "4",
            "--max-time",
            "8",
            url,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn check_internet() -> bool {
    probe_url_reachable(CACHE_NIXOS_INFO_URL) && probe_url_reachable(RINGO_CACHE_INFO_URL)
}

/// Ensures NTP time synchronization is active and waits briefly if the system clock looks pre-2025.
pub fn sync_ntp_clock() {
    let _ = Command::new("timedatectl")
        .args(["set-ntp", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    const MIN_VALID_UNIX_SECS: u64 = 1_735_689_600; // 2025-01-01T00:00:00Z
    for _ in 0..10 {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let synced = Command::new("timedatectl")
            .args(["show", "-p", "NTPSynchronized", "--value"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
            .unwrap_or(false);
        if synced || now_secs >= MIN_VALID_UNIX_SECS {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Parses `nmcli -t -f SSID,SIGNAL,SECURITY device wifi list`, deduplicates by keeping
/// the highest-signal BSSID per SSID, and sorts descending by signal strength.
pub fn parse_wifi_list_output(output: &str) -> Vec<(String, String)> {
    let mut best: BTreeMap<String, (u8, String)> = BTreeMap::new();
    for line in output.lines() {
        let Some((left, security)) = line.rsplit_once(':') else {
            continue;
        };
        let Some((raw_ssid, raw_signal)) = left.rsplit_once(':') else {
            continue;
        };
        let ssid = raw_ssid.replace("\\:", ":").trim().to_string();
        if ssid.is_empty() {
            continue;
        }
        let signal = raw_signal.trim().parse::<u8>().unwrap_or(0).min(100);
        let sec_label = if security.trim().is_empty() {
            "Open".to_string()
        } else {
            security.trim().to_string()
        };
        match best.get_mut(&ssid) {
            Some((cur_sig, cur_sec)) => {
                let better = signal > *cur_sig
                    || (signal == *cur_sig && *cur_sec == "Open" && sec_label != "Open");
                if better {
                    *cur_sig = signal;
                    *cur_sec = sec_label;
                }
            }
            None => {
                best.insert(ssid, (signal, sec_label));
            }
        }
    }
    let mut rows: Vec<(String, u8, String)> = best
        .into_iter()
        .map(|(ssid, (sig, sec))| (ssid, sig, sec))
        .collect();
    rows.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()))
            .then_with(|| a.0.cmp(&b.0))
    });
    rows.into_iter()
        .map(|(ssid, sig, sec)| (ssid, format!("Signal {sig:>3}%  {sec}")))
        .collect()
}

pub fn scan_wifi_ssids() -> Vec<(String, String)> {
    let _ = Command::new("nmcli")
        .args(["device", "wifi", "rescan"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "SSID,SIGNAL,SECURITY", "device", "wifi", "list"])
        .output()
    else {
        return Vec::new();
    };
    parse_wifi_list_output(&String::from_utf8_lossy(&out.stdout))
}

fn connect_wifi_impl(ssid: &str, password: &str, hidden: bool) -> Result<(), String> {
    let mut cmd = Command::new("nmcli");
    cmd.args(["device", "wifi", "connect", ssid]);
    if !password.is_empty() {
        cmd.args(["password", password]);
    }
    if hidden {
        cmd.args(["hidden", "yes"]);
    }
    let out = cmd.output().map_err(|e| format!("nmcli error: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Err(if !stderr.is_empty() { stderr } else { stdout })
    }
}

pub fn connect_wifi(ssid: &str, password: &str) -> Result<(), String> {
    connect_wifi_impl(ssid, password, false)
}

pub fn connect_hidden_wifi(ssid: &str, password: &str) -> Result<(), String> {
    connect_wifi_impl(ssid, password, true)
}

pub fn open_nmtui() {
    let _ = Command::new("nmtui").status();
}

fn partition_path(disk: &str, num: u32) -> String {
    if disk
        .chars()
        .last()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        format!("{disk}p{num}")
    } else {
        format!("{disk}{num}")
    }
}

fn erase_disk_uefi_esp_bounds() -> (String, String) {
    (format!("{ESP_START_MIB}MiB"), format!("{NEW_ESP_END_MIB}MiB"))
}

fn run_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("Failed to execute {program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "Command `{program} {}` failed with status {status}",
            args.join(" ")
        ))
    }
}

fn hash_password(password: &str) -> Result<String, String> {
    let mut child = Command::new("mkpasswd")
        .args(["-m", "yescrypt", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to launch mkpasswd: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(password.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .map_err(|e| format!("Failed to pipe password to mkpasswd: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("mkpasswd failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "mkpasswd error: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Copies live-session NetworkManager profiles (e.g. Wi-Fi connected during install)
/// into `/mnt/etc/NetworkManager/system-connections` with strict `0600` permissions.
fn copy_live_nm_connections() {
    use std::os::unix::fs::PermissionsExt;

    let src_dir = Path::new("/etc/NetworkManager/system-connections");
    let Ok(entries) = fs::read_dir(src_dir) else {
        return;
    };
    let dst_dir = Path::new("/mnt/etc/NetworkManager/system-connections");
    let mut created_dir = false;
    for entry in entries.flatten() {
        let src_path = entry.path();
        if !src_path.is_file() {
            continue;
        }
        let Some(name) = src_path.file_name() else {
            continue;
        };
        if !created_dir {
            if fs::create_dir_all(dst_dir).is_err() {
                return;
            }
            let _ = fs::set_permissions(dst_dir, fs::Permissions::from_mode(0o755));
            created_dir = true;
        }
        let dst_path = dst_dir.join(name);
        if fs::copy(&src_path, &dst_path).is_ok() {
            let _ = fs::set_permissions(&dst_path, fs::Permissions::from_mode(0o600));
        }
    }
}

fn set_target_password(user: &str, password: &str) -> Result<(), String> {
    let hash = hash_password(password)?;
    let mut child = Command::new("nixos-enter")
        .args(["--root", "/mnt", "--", "chpasswd", "-e"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to run nixos-enter chpasswd: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{user}:{hash}")
            .map_err(|e| format!("Failed to feed chpasswd: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("chpasswd failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "chpasswd failed for {user}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Always installs the unified offline-ready `#ringo` configuration (standard base with
/// Chromium + Codex / Claude Code / Antigravity CLI & Desktop apps preinstalled).
fn select_install_config_name() -> &'static str {
    "ringo"
}

/// RAII guard for temporary bind mounts into `/mnt` during `nixos-install` (e.g. `/run/udev` for `os-prober`).
struct BindMountGuard {
    target: Option<PathBuf>,
}

impl BindMountGuard {
    fn mount_if_exists(src: &Path, dst: &Path) -> Self {
        if src.exists() && fs::create_dir_all(dst).is_ok() {
            let ok = Command::new("mount")
                .args(["--bind", &src.to_string_lossy(), &dst.to_string_lossy()])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                return Self {
                    target: Some(dst.to_path_buf()),
                };
            }
        }
        Self { target: None }
    }
}

impl Drop for BindMountGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.target {
            let _ = Command::new("umount").arg(p).status();
        }
    }
}

/// RAII guard for temporary SSD staging directory `/mnt/.ringo-install-tmp` during netinstall.
struct TempDirGuard {
    path: Option<PathBuf>,
}

impl TempDirGuard {
    fn create(dir: PathBuf) -> Result<Self, String> {
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        Ok(Self { path: Some(dir) })
    }

    fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new("/tmp"))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = fs::remove_dir_all(p);
        }
    }
}

fn list_parted_numbers(disk_path: &str) -> Result<BTreeSet<u32>, String> {
    let out = Command::new("parted")
        .args(["-m", "-s", disk_path, "unit", "B", "print"])
        .output()
        .map_err(|e| format!("Failed to run parted on {disk_path}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "parted print failed on {disk_path}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let (_, rows, _) = parse_parted_free(&String::from_utf8_lossy(&out.stdout), disk_path);
    Ok(rows.into_iter().map(|r| r.number).collect())
}

fn wait_for_block_device(dev_path: &str) -> Result<(), String> {
    let _ = Command::new("udevadm").arg("settle").status();
    for _ in 0..10 {
        if Path::new(dev_path).exists() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    Err(format!("Block device did not appear: {dev_path}"))
}

#[derive(Clone, Copy)]
enum NewPartKind {
    Esp,
    BiosGrub,
    RootExt4,
}

fn create_partition_in_range(
    disk_path: &str,
    table: PartitionTable,
    kind: NewPartKind,
    start_bytes: u64,
    end_bytes: u64,
    inside_extended: bool,
) -> Result<(u32, String), String> {
    let before = list_parted_numbers(disk_path)?;
    let start_arg = format!("{start_bytes}B");
    let end_arg = format!("{end_bytes}B");

    match (table, kind) {
        (PartitionTable::Gpt, NewPartKind::Esp) => {
            run_cmd("parted", &["-s", disk_path, "mkpart", "ESP", "fat32", &start_arg, &end_arg])?;
        }
        (PartitionTable::Gpt, NewPartKind::BiosGrub) => {
            run_cmd("parted", &["-s", disk_path, "mkpart", "bios_grub", &start_arg, &end_arg])?;
        }
        (PartitionTable::Gpt, NewPartKind::RootExt4) => {
            run_cmd(
                "parted",
                &["-s", disk_path, "mkpart", "RINGO_ROOT", "ext4", &start_arg, &end_arg],
            )?;
        }
        (PartitionTable::Mbr, NewPartKind::RootExt4) => {
            let part_kind = if inside_extended { "logical" } else { "primary" };
            run_cmd(
                "parted",
                &["-s", disk_path, "mkpart", part_kind, "ext4", &start_arg, &end_arg],
            )?;
        }
        _ => {
            return Err(format!(
                "Unsupported partition table ({:?}) for creating partition in unallocated space",
                table
            ));
        }
    }

    let _ = Command::new("partprobe").arg(disk_path).status();
    let _ = Command::new("udevadm").arg("settle").status();

    let after = list_parted_numbers(disk_path)?;
    let added: Vec<u32> = after.difference(&before).copied().collect();
    if added.len() != 1 {
        return Err(format!(
            "Expected exactly 1 newly created partition on {disk_path}, found {:?}",
            added
        ));
    }
    let new_num = added[0];
    let num_str = new_num.to_string();
    match kind {
        NewPartKind::Esp => {
            run_cmd("parted", &["-s", disk_path, "set", &num_str, "esp", "on"])?;
        }
        NewPartKind::BiosGrub => {
            run_cmd("parted", &["-s", disk_path, "set", &num_str, "bios_grub", "on"])?;
        }
        NewPartKind::RootExt4 => {}
    }

    let _ = Command::new("partprobe").arg(disk_path).status();
    let dev_path = partition_path(disk_path, new_num);
    wait_for_block_device(&dev_path)?;
    Ok((new_num, dev_path))
}

/// Maps a logical store path returned by `nix build --store local?root=/mnt`
/// (`/nix/store/...`) to its physical path under the mounted target root (`/mnt/nix/store/...`).
pub fn target_store_physical_path(root: &Path, logical_store_path: &str) -> PathBuf {
    root.join(logical_store_path.trim().trim_start_matches('/'))
}

pub fn build_flake_lock_args(ringo_override: Option<&Path>) -> Vec<String> {
    let mut args = vec!["flake".to_string(), "lock".to_string()];
    if let Some(p) = ringo_override {
        args.push("--override-input".to_string());
        args.push("ringo".to_string());
        args.push(format!("path:{}", p.display()));
    }
    args
}

pub fn build_netinstall_nix_args(target_attr: &str) -> Vec<String> {
    let substituters = format!("https://cache.nixos.org {RINGO_CACHE_URL}");
    let trusted_keys = format!("{CACHE_NIXOS_PUBKEY} {RINGO_CACHE_PUBKEY}");
    vec![
        "build".to_string(),
        "--store".to_string(),
        "local?root=/mnt".to_string(),
        "--no-link".to_string(),
        "--no-update-lock-file".to_string(),
        "--print-out-paths".to_string(),
        "--option".to_string(),
        "substituters".to_string(),
        substituters,
        "--option".to_string(),
        "trusted-public-keys".to_string(),
        trusted_keys,
        "--option".to_string(),
        "fallback".to_string(),
        "true".to_string(),
        "--option".to_string(),
        "max-jobs".to_string(),
        "1".to_string(),
        "--option".to_string(),
        "cores".to_string(),
        "4".to_string(),
        "--option".to_string(),
        "http-connections".to_string(),
        "10".to_string(),
        target_attr.to_string(),
    ]
}

pub fn strip_nix_store_hash(entry_name: &str) -> &str {
    let bytes = entry_name.as_bytes();
    if bytes.len() > 33
        && bytes[32] == b'-'
        && bytes[..32].iter().all(|b| b.is_ascii_alphanumeric())
    {
        &entry_name[33..]
    } else {
        entry_name
    }
}

pub fn estimate_netinstall_progress(
    installed_paths: usize,
    used_bytes: u64,
    eval_elapsed_secs: u64,
) -> u8 {
    if installed_paths == 0 {
        let eval_bump = (eval_elapsed_secs / 6).min(4) as u8;
        return 18 + eval_bump;
    }
    let path_frac = (installed_paths as f64 / 1950.0).min(0.98);
    let size_frac = (used_bytes as f64 / (20.0 * GIB as f64)).min(0.98);
    let frac = (0.5 * path_frac + 0.5 * size_frac)
        .max(path_frac * 0.85)
        .clamp(0.0, 0.98);
    (22.0 + frac * 62.0).round().clamp(22.0, 84.0) as u8
}

fn query_mnt_used_bytes() -> u64 {
    let Ok(out) = Command::new("df")
        .args(["-B1", "--output=used", "/mnt"])
        .output()
    else {
        return 0;
    };
    if !out.status.success() {
        return 0;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)
        .and_then(|l| l.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn probe_mnt_netinstall_status(eval_started: std::time::Instant, ja: bool) -> (u8, String, String) {
    let mut installed_paths = 0usize;
    let mut newest: Option<(std::time::SystemTime, String)> = None;
    if let Ok(rd) = fs::read_dir("/mnt/nix/store") {
        for entry in rd.flatten() {
            let name_os = entry.file_name();
            let name = name_os.to_string_lossy();
            if name.starts_with('.') || name.ends_with(".drv") {
                continue;
            }
            installed_paths += 1;
            if let Ok(meta) = entry.metadata() {
                if let Ok(mtime) = meta.modified() {
                    if newest.as_ref().is_none_or(|(t, _)| mtime > *t) {
                        newest = Some((mtime, strip_nix_store_hash(&name).to_string()));
                    }
                }
            }
        }
    }
    let used_bytes = query_mnt_used_bytes();
    let pct = estimate_netinstall_progress(
        installed_paths,
        used_bytes,
        eval_started.elapsed().as_secs(),
    );
    if installed_paths == 0 {
        let act = if ja {
            "Ringo OS 構成の評価・ダウンロード計画を作成中 (nix build)..."
        } else {
            "Evaluating Ringo OS configuration & planning downloads (nix build)..."
        }
        .to_string();
        let det = if ja {
            "依存関係とバイナリキャッシュを照会中..."
        } else {
            "Resolving derivations and querying binary caches..."
        }
        .to_string();
        return (pct, act, det);
    }

    let used_gib = used_bytes as f64 / GIB as f64;
    let latest_pkg = newest.map(|(_, s)| s).unwrap_or_default();
    let act = if ja {
        "Ringo OS パッケージを取得・導入先 SSD へ展開中 (nix build)..."
    } else {
        "Downloading & unpacking Ringo OS packages to SSD (nix build)..."
    }
    .to_string();
    let det = if ja {
        if latest_pkg.is_empty() {
            format!("{installed_paths} 件 / {used_gib:.1} GiB 展開済み")
        } else {
            format!("{installed_paths} 件 / {used_gib:.1} GiB — {latest_pkg}")
        }
    } else if latest_pkg.is_empty() {
        format!("{installed_paths} paths / {used_gib:.1} GiB unpacked")
    } else {
        format!("{installed_paths} paths / {used_gib:.1} GiB — {latest_pkg}")
    };
    (pct, act, det)
}

fn run_command_streaming(
    mut cmd: Command,
    cmd_label: &str,
    progress: &InstallProgress,
    capture_stdout: bool,
) -> Result<String, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start {cmd_label}: {e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let (captured_stdout, last_err_line) = std::thread::scope(|s| {
        let out_handle = s.spawn(|| -> String {
            let Some(mut pipe) = stdout_pipe else {
                return String::new();
            };
            if capture_stdout {
                let mut buf = String::new();
                let _ = pipe.read_to_string(&mut buf);
                buf
            } else {
                let reader = BufReader::new(pipe);
                for line in reader.lines().map_while(Result::ok) {
                    let clean = line.trim_end_matches('\r');
                    if !clean.is_empty() {
                        progress.log_line(&format!("    {clean}"));
                    }
                }
                String::new()
            }
        });
        let err_handle = s.spawn(|| -> String {
            let Some(pipe) = stderr_pipe else {
                return String::new();
            };
            let mut last = String::new();
            let reader = BufReader::new(pipe);
            for line in reader.lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r');
                if !clean.is_empty() {
                    last = clean.to_string();
                    progress.log_line(&format!("    {clean}"));
                }
            }
            last
        });
        (
            out_handle.join().unwrap_or_default(),
            err_handle.join().unwrap_or_default(),
        )
    });

    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for {cmd_label}: {e}"))?;
    if status.success() {
        Ok(captured_stdout)
    } else if last_err_line.is_empty() {
        Err(format!("{cmd_label} failed with status {status}"))
    } else {
        Err(format!("{cmd_label} failed with status {status}: {last_err_line}"))
    }
}

fn run_cmd_progress(
    program: &str,
    args: &[&str],
    progress: &InstallProgress,
) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    let label = format!("{program} {}", args.join(" "));
    let _ = run_command_streaming(cmd, &label, progress, false)?;
    Ok(())
}

/// Executes installation (or stages generated thin host configs in `/tmp/ringo-installer-dry-run` on dry run).
pub fn execute_install(
    answers: &InstallAnswers,
    ringo_override: Option<&Path>,
    dry_run: bool,
    progress: &InstallProgress,
) -> Result<PathBuf, String> {
    let total_steps = 7;
    let ja = answers.language == Language::Japanese;
    let disk = answers
        .target_disk
        .as_ref()
        .ok_or_else(|| "No target disk selected".to_string())?;

    let host_flake_nix = render_host_flake_nix("stable");
    let local_nix = render_initial_local_nix();
    let flatpak_json = render_initial_flatpak_apps_json();
    let install_json = render_install_json(answers);
    let sp_json = render_standard_sp_overrides_json();

    if dry_run {
        let stage = PathBuf::from("/tmp/ringo-installer-dry-run");
        fs::create_dir_all(&stage).map_err(|e| format!("create dry-run dir: {e}"))?;
        let _ = fs::remove_file(stage.join(".ringo-upstream.json"));
        progress.set_stage(
            15,
            1,
            total_steps,
            if ja {
                "Dry-run: flake.nix / local.nix / flatpak-apps.json を生成中..."
            } else {
                "Dry-run: writing flake.nix / local.nix / flatpak-apps.json"
            },
            &stage.display().to_string(),
        );
        fs::write(stage.join("flake.nix"), &host_flake_nix)
            .map_err(|e| format!("write flake.nix: {e}"))?;
        fs::write(stage.join("local.nix"), &local_nix)
            .map_err(|e| format!("write local.nix: {e}"))?;
        fs::write(stage.join("flatpak-apps.json"), &flatpak_json)
            .map_err(|e| format!("write flatpak-apps.json: {e}"))?;
        fs::write(stage.join("ringo-install.json"), &install_json)
            .map_err(|e| format!("write ringo-install.json: {e}"))?;
        progress.set_stage(
            55,
            2,
            total_steps,
            if ja {
                "Dry-run: sp-mode-overrides.json を生成中..."
            } else {
                "Dry-run: writing sp-mode-overrides.json"
            },
            &stage.display().to_string(),
        );
        fs::write(stage.join("sp-mode-overrides.json"), &sp_json)
            .map_err(|e| format!("write sp-mode-overrides.json: {e}"))?;
        progress.set_stage(
            100,
            7,
            total_steps,
            if ja {
                "Dry-run 完了（ディスクは変更していません）"
            } else {
                "Dry-run complete (no disks modified)"
            },
            &stage.display().to_string(),
        );
        return Ok(stage);
    }

    // Step 1: Prepare partitions (either full-disk erase OR safe dual-boot partition/unallocated install)
    let _ = Command::new("umount")
        .args(["-R", "/mnt"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let (efi_part, format_efi, root_part) = match &answers.install_mode {
        InstallTargetMode::EraseDisk => {
            progress.set_stage(
                4,
                1,
                total_steps,
                &if ja {
                    format!("ディスク {} のパーティションを作成中（全消去）...", disk.path)
                } else {
                    format!("Partitioning {} (full erase)...", disk.path)
                },
                &disk.path,
            );
            let _ = Command::new("swapoff").arg("-a").status();
            let _ = Command::new("wipefs").args(["-af", &disk.path]).status();

            let (efi, root) = match answers.boot_mode {
                BootMode::Uefi => {
                    let (esp_start, esp_end) = erase_disk_uefi_esp_bounds();
                    run_cmd_progress("parted", &["-s", &disk.path, "mklabel", "gpt"], progress)?;
                    run_cmd_progress(
                        "parted",
                        &[
                            "-s",
                            &disk.path,
                            "mkpart",
                            "ESP",
                            "fat32",
                            &esp_start,
                            &esp_end,
                        ],
                        progress,
                    )?;
                    run_cmd_progress("parted", &["-s", &disk.path, "set", "1", "esp", "on"], progress)?;
                    run_cmd_progress(
                        "parted",
                        &[
                            "-s",
                            &disk.path,
                            "mkpart",
                            "RINGO_ROOT",
                            "ext4",
                            &esp_end,
                            "100%",
                        ],
                        progress,
                    )?;
                    (Some(partition_path(&disk.path, 1)), partition_path(&disk.path, 2))
                }
                BootMode::Bios => {
                    run_cmd_progress("parted", &["-s", &disk.path, "mklabel", "msdos"], progress)?;
                    run_cmd_progress(
                        "parted",
                        &["-s", &disk.path, "mkpart", "primary", "ext4", "1MiB", "100%"],
                        progress,
                    )?;
                    run_cmd_progress("parted", &["-s", &disk.path, "set", "1", "boot", "on"], progress)?;
                    (None, partition_path(&disk.path, 1))
                }
            };
            let _ = Command::new("partprobe").arg(&disk.path).status();
            let _ = Command::new("udevadm").arg("settle").status();
            (efi, true, root)
        }
        InstallTargetMode::FreePartition {
            target,
            shared_esp,
            create_new_esp,
            create_bios_grub,
        } => {
            match target {
                PartitionTarget::ExistingPartition(p) => {
                    if p.is_system_reserved() {
                        return Err(format!(
                            "Refusing to format reserved system partition {}",
                            p.path
                        ));
                    }
                    progress.set_stage(
                        4,
                        1,
                        total_steps,
                        &if ja {
                            format!("パーティション {} を準備中（他 OS・データ保持）...", p.path)
                        } else {
                            format!("Preparing existing partition {} (preserving all other partitions)...", p.path)
                        },
                        &p.path,
                    );
                    let _ = Command::new("umount").arg(&p.path).status();
                    let _ = Command::new("swapoff").arg(&p.path).status();
                    let efi = match answers.boot_mode {
                        BootMode::Uefi => Some(
                            shared_esp
                                .as_ref()
                                .map(|e| e.path.clone())
                                .ok_or_else(|| {
                                    "UEFI dual-boot requires an EFI System Partition".to_string()
                                })?,
                        ),
                        BootMode::Bios => None,
                    };
                    (efi, false, p.path.clone())
                }
                PartitionTarget::UnallocatedSpace(region) => {
                    progress.set_stage(
                        4,
                        1,
                        total_steps,
                        &if ja {
                            format!("{} の未割り当て領域へ Ringo パーティションを作成中...", disk.path)
                        } else {
                            format!("Creating Ringo partition in unallocated space on {}...", disk.path)
                        },
                        &disk.path,
                    );
                    let live_layout = inspect_disk_layout(disk, false);
                    let (mut cur_start, end_bytes) = region.aligned_bounds().ok_or_else(|| {
                        "Selected unallocated space is too small after 1 MiB alignment".to_string()
                    })?;

                    let mut efi_opt = shared_esp.as_ref().map(|e| e.path.clone());
                    let mut should_fmt_efi = false;

                    if *create_new_esp {
                        let esp_end = cur_start
                            .checked_add(NEW_ESP_BYTES)
                            .and_then(|v| v.checked_sub(1))
                            .ok_or_else(|| "ESP range overflow".to_string())?;
                        if esp_end >= end_bytes {
                            return Err("Unallocated space too small for new ESP + root".into());
                        }
                        let (_, esp_dev) = create_partition_in_range(
                            &disk.path,
                            live_layout.table,
                            NewPartKind::Esp,
                            cur_start,
                            esp_end,
                            false,
                        )?;
                        efi_opt = Some(esp_dev);
                        should_fmt_efi = true;
                        cur_start = esp_end + 1;
                    } else if *create_bios_grub {
                        let bg_end = cur_start
                            .checked_add(BIOS_GRUB_BYTES)
                            .and_then(|v| v.checked_sub(1))
                            .ok_or_else(|| "bios_grub range overflow".to_string())?;
                        if bg_end >= end_bytes {
                            return Err(
                                "Unallocated space too small for BIOS boot + root".into(),
                            );
                        }
                        let _ = create_partition_in_range(
                            &disk.path,
                            live_layout.table,
                            NewPartKind::BiosGrub,
                            cur_start,
                            bg_end,
                            false,
                        )?;
                        cur_start = bg_end + 1;
                    }

                    if end_bytes.saturating_sub(cur_start).saturating_add(1) < MIN_ROOT_BYTES {
                        return Err(
                            "Remaining unallocated space for root is smaller than 16 GiB".into(),
                        );
                    }

                    let (_, root_dev) = create_partition_in_range(
                        &disk.path,
                        live_layout.table,
                        NewPartKind::RootExt4,
                        cur_start,
                        end_bytes,
                        region.inside_extended,
                    )?;

                    let efi = match answers.boot_mode {
                        BootMode::Uefi => Some(efi_opt.ok_or_else(|| {
                            "UEFI dual-boot requires an EFI System Partition".to_string()
                        })?),
                        BootMode::Bios => None,
                    };
                    (efi, should_fmt_efi, root_dev)
                }
            }
        }
    };

    // Step 2: Format target root (and only newly created ESP) & mount filesystems
    progress.set_stage(
        8,
        2,
        total_steps,
        if ja {
            "ファイルシステムを初期化・マウント中 (mkfs.ext4 / mkfs.fat)..."
        } else {
            "Formatting & mounting filesystems (mkfs.ext4 / mkfs.fat)..."
        },
        &root_part,
    );
    if format_efi {
        if let Some(ref efi) = efi_part {
            run_cmd_progress("mkfs.fat", &["-F", "32", "-n", "RINGO_EFI", efi], progress)?;
        }
    }
    run_cmd_progress("mkfs.ext4", &["-F", "-L", "RINGO_ROOT", &root_part], progress)?;
    let _ = Command::new("udevadm").arg("settle").status();
    let _ = Command::new("modprobe").arg("ext4").status();
    let _ = Command::new("modprobe").arg("vfat").status();
    let _ = Command::new("modprobe").arg("ntfs3").status();
    fs::create_dir_all("/mnt").map_err(|e| format!("mkdir /mnt: {e}"))?;
    if run_cmd_progress("mount", &["-t", "ext4", &root_part, "/mnt"], progress).is_err() {
        std::thread::sleep(std::time::Duration::from_secs(2));
        run_cmd_progress("mount", &["-t", "ext4", &root_part, "/mnt"], progress)?;
    }
    if let (Some(efi), Some(efi_mp)) = (&efi_part, answers.efi_mount_point()) {
        let target_efi_dir = format!("/mnt{efi_mp}");
        fs::create_dir_all(&target_efi_dir).map_err(|e| format!("mkdir {target_efi_dir}: {e}"))?;
        run_cmd_progress("mount", &["-t", "vfat", "-o", "umask=0077", efi, &target_efi_dir], progress)?;
    }

    // Step 3: Write thin host flake & initial host config files into /mnt/etc/nixos
    progress.set_stage(
        10,
        3,
        total_steps,
        if ja {
            "薄いホスト Flake 設定を /mnt/etc/nixos へ生成中..."
        } else {
            "Writing thin Ringo host configuration to /mnt/etc/nixos..."
        },
        "flake.nix / local.nix / flatpak-apps.json",
    );
    let target_nixos = Path::new("/mnt/etc/nixos");
    fs::create_dir_all(target_nixos).map_err(|e| format!("mkdir /mnt/etc/nixos: {e}"))?;
    fs::write(target_nixos.join("flake.nix"), &host_flake_nix)
        .map_err(|e| format!("write flake.nix: {e}"))?;
    fs::write(target_nixos.join("local.nix"), &local_nix)
        .map_err(|e| format!("write local.nix: {e}"))?;
    fs::write(target_nixos.join("flatpak-apps.json"), &flatpak_json)
        .map_err(|e| format!("write flatpak-apps.json: {e}"))?;

    // Step 4: Generate hardware-configuration.nix and write installer configs
    progress.set_stage(
        14,
        4,
        total_steps,
        if ja {
            "ハードウェア設定を検出しインストール回答を反映中 (nixos-generate-config)..."
        } else {
            "Generating hardware-configuration.nix & applying answers..."
        },
        "/mnt/etc/nixos/hardware-configuration.nix",
    );
    let hw_out = Command::new("nixos-generate-config")
        .args(["--root", "/mnt", "--show-hardware-config"])
        .output()
        .map_err(|e| format!("nixos-generate-config failed: {e}"))?;
    if !hw_out.status.success() {
        return Err(format!(
            "nixos-generate-config failed: {}",
            String::from_utf8_lossy(&hw_out.stderr)
        ));
    }
    fs::write(target_nixos.join("hardware-configuration.nix"), &hw_out.stdout)
        .map_err(|e| format!("write hardware-configuration.nix: {e}"))?;
    fs::write(target_nixos.join("ringo-install.json"), &install_json)
        .map_err(|e| format!("write ringo-install.json: {e}"))?;
    fs::write(target_nixos.join("sp-mode-overrides.json"), &sp_json)
        .map_err(|e| format!("write sp-mode-overrides.json: {e}"))?;

    // Step 5: Lock thin host flake online and build directly into /mnt/nix/store (SSD TMPDIR).
    // Always installs `#ringo` (unified AI-ready base closure with clean `/etc/nixos/sp-mode-overrides.json`).
    let config_name = select_install_config_name();
    let target_attr = format!("/mnt/etc/nixos#nixosConfigurations.{config_name}.config.system.build.toplevel");
    progress.set_stage(
        16,
        5,
        total_steps,
        if ja {
            "ネットワーク確認・Flake 依存を固定中 (nix flake lock)..."
        } else {
            "Verifying network & locking flake inputs (nix flake lock)..."
        },
        "github:hatake716/ringo/stable",
    );

    if ringo_override.is_none() && !check_internet() {
        return Err(
            "Internet connection (cache.nixos.org / Ringo binary cache) is required for network installation"
                .to_string(),
        );
    }
    sync_ntp_clock();

    let ssd_tmp_guard = TempDirGuard::create(PathBuf::from("/mnt/.ringo-install-tmp"))?;
    let ssd_cache_dir = ssd_tmp_guard.path().join("cache");
    fs::create_dir_all(&ssd_cache_dir)
        .map_err(|e| format!("mkdir {}: {e}", ssd_cache_dir.display()))?;

    let install_locale = if ja { "ja_JP.UTF-8" } else { "en_US.UTF-8" };
    let lock_args = build_flake_lock_args(ringo_override);
    let mut lock_cmd = Command::new("nix");
    lock_cmd
        .current_dir(target_nixos)
        .args(&lock_args)
        .env("TMPDIR", ssd_tmp_guard.path())
        .env("XDG_CACHE_HOME", &ssd_cache_dir)
        .env("LANG", install_locale)
        .env("LC_ALL", install_locale);
    let _ = run_command_streaming(lock_cmd, "nix flake lock", progress, false)?;

    progress.update_status(
        18,
        if ja {
            "Ringo OS 構成の評価・ダウンロード計画を作成中 (nix build)..."
        } else {
            "Evaluating Ringo OS configuration & planning downloads (nix build)..."
        },
        "cache.nixos.org + hatake716/ringo@nix-cache -> /mnt/nix/store",
    );

    let eval_started = std::time::Instant::now();
    progress.set_live_probe(Some(Box::new(move || {
        Some(probe_mnt_netinstall_status(eval_started, ja))
    })));

    let build_args = build_netinstall_nix_args(&target_attr);
    let mut build_cmd = Command::new("nix");
    build_cmd
        .args(&build_args)
        .env("TMPDIR", ssd_tmp_guard.path())
        .env("XDG_CACHE_HOME", &ssd_cache_dir)
        .env("LANG", install_locale)
        .env("LC_ALL", install_locale);
    let build_stdout = run_command_streaming(build_cmd, "nix build", progress, true);
    progress.set_live_probe(None);
    let build_stdout = build_stdout?;

    let built_system = build_stdout
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_string();
    let physical_system = target_store_physical_path(Path::new("/mnt"), &built_system);
    if built_system.is_empty() || !physical_system.exists() {
        return Err(format!(
            "Built system path not found in target store: '{built_system}' (checked {})",
            physical_system.display()
        ));
    }

    // In dual-boot mode, bind-mount `/run/udev` into `/mnt/run/udev` during `nixos-install` so
    // `os-prober` (`05efi`) can query udev partition type GUIDs and immediately detect Windows/Linux.
    let _udev_guard = if answers.is_dual_boot() {
        let _ = fs::create_dir_all("/mnt/var/lib/os-prober");
        Some(BindMountGuard::mount_if_exists(
            Path::new("/run/udev"),
            Path::new("/mnt/run/udev"),
        ))
    } else {
        None
    };

    progress.update_status(
        86,
        if ja {
            "システムプロファイルとブートローダーを導入中 (nixos-install)..."
        } else {
            "Installing bootloader & system profile (nixos-install)..."
        },
        "systemd-boot / GRUB -> /mnt",
    );
    let boot_started = std::time::Instant::now();
    progress.set_live_probe(Some(Box::new(move || {
        let pct = (86 + (boot_started.elapsed().as_secs() / 6).min(6)) as u8;
        let act = if ja {
            "システムプロファイルとブートローダーを導入中 (nixos-install)..."
        } else {
            "Installing bootloader & system profile (nixos-install)..."
        }
        .to_string();
        let det = if ja {
            "カーネル・initrd・起動メニューを構成中..."
        } else {
            "Configuring kernel, initrd & boot menu..."
        }
        .to_string();
        Some((pct, act, det))
    })));

    let mut install_cmd = Command::new("nixos-install");
    install_cmd
        .args([
            "--root",
            "/mnt",
            "--no-root-passwd",
            "--no-channel-copy",
            "--system",
            &built_system,
        ])
        .env("TMPDIR", ssd_tmp_guard.path())
        .env("XDG_CACHE_HOME", &ssd_cache_dir)
        .env("LANG", install_locale)
        .env("LC_ALL", install_locale);
    let install_res = run_command_streaming(install_cmd, "nixos-install", progress, false);
    progress.set_live_probe(None);
    drop(_udev_guard);
    let _ = install_res?;

    // Step 6: Set user and administrator passwords securely into target /etc/shadow
    progress.set_stage(
        95,
        6,
        total_steps,
        if ja {
            "ユーザーパスワードとネットワーク接続設定を反映中..."
        } else {
            "Setting account passwords & network profiles..."
        },
        &answers.user_name,
    );
    copy_live_nm_connections();
    if answers.user_is_admin {
        set_target_password(&answers.user_name, &answers.admin_password)?;
    } else {
        set_target_password(&answers.user_name, &answers.user_password)?;
        let admin = answers.effective_admin_name();
        set_target_password(admin, &answers.admin_password)?;
    }

    // Remove temporary SSD build/cache directory before syncing & unmounting `/mnt`.
    drop(ssd_tmp_guard);

    // Step 7: Sync and unmount cleanly
    progress.set_stage(
        98,
        7,
        total_steps,
        if ja {
            "ディスク書き込みを同期し /mnt をアンマウント中..."
        } else {
            "Syncing disks and unmounting /mnt..."
        },
        "sync && umount -R /mnt",
    );
    let _ = Command::new("sync").status();
    let _ = Command::new("umount")
        .args(["-R", "/mnt"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    progress.update_status(
        100,
        if ja {
            "インストール処理が完了しました！"
        } else {
            "Installation complete!"
        },
        "",
    );

    Ok(PathBuf::from("/mnt/etc/nixos"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsblk_parser_filters_protected_and_loop_devices() {
        let sample = r#"
NAME="loop0" SIZE="4294967296" MODEL="" TRAN="" TYPE="loop" RM="0" RO="1"
NAME="sda" SIZE="15931539456" MODEL="USB Flash Drive" TRAN="usb" TYPE="disk" RM="1" RO="0"
NAME="nvme0n1" SIZE="512110190592" MODEL="Samsung SSD 980" TRAN="nvme" TYPE="disk" RM="0" RO="0"
NAME="vda" SIZE="68719476736" MODEL="QEMU HARDDISK" TRAN="virtio" TYPE="disk" RM="0" RO="0"
"#;
        let mut protected = BTreeSet::new();
        protected.insert("/dev/sda".to_string());
        let disks = parse_lsblk_pairs(sample, &protected);
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].path, "/dev/nvme0n1");
        assert_eq!(disks[0].model, "Samsung SSD 980");
        assert_eq!(disks[1].path, "/dev/vda");
    }

    #[test]
    fn partition_path_handles_nvme_and_sata() {
        assert_eq!(partition_path("/dev/nvme0n1", 1), "/dev/nvme0n1p1");
        assert_eq!(partition_path("/dev/mmcblk0", 2), "/dev/mmcblk0p2");
        assert_eq!(partition_path("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition_path("/dev/vda", 2), "/dev/vda2");
    }

    #[test]
    fn live_media_label_excludes_installed_ringo_partitions() {
        assert!(is_live_media_label("RINGO_INSTALLER"));
        assert!(is_live_media_label("ringo_installer"));
        assert!(is_live_media_label("NIXOS_ISO"));
        assert!(is_live_media_label("NIXOS_MINIMAL_27.05"));
        // Previously installed Ringo partitions must remain selectable for reinstallation
        assert!(!is_live_media_label("RINGO_ROOT"));
        assert!(!is_live_media_label("RINGO_EFI"));
        assert!(!is_live_media_label("nixos"));
    }

    #[test]
    fn install_config_target_uses_unified_ringo_base() {
        assert_eq!(select_install_config_name(), "ringo");
        let flake = render_host_flake_nix("stable");
        assert!(flake.contains("github:hatake716/ringo/stable"));
        assert!(flake.contains("ringo.lib.mkHost"));
    }

    #[test]
    fn gpt_windows_dual_boot_layout_and_candidates_parse_accurately() {
        let disk = DiskInfo {
            path: "/dev/nvme0n1".into(),
            size_bytes: 512 * GIB,
            model: "Samsung SSD".into(),
            transport: "nvme".into(),
            removable: false,
        };
        let lsblk_out = r#"
NAME="nvme0n1" PATH="/dev/nvme0n1" SIZE="549755813888" TYPE="disk" FSTYPE="" LABEL="" PARTLABEL="" PARTTYPE="" PTTYPE="gpt" MOUNTPOINT="" PKNAME=""
NAME="nvme0n1p1" PATH="/dev/nvme0n1p1" SIZE="104857600" TYPE="part" FSTYPE="vfat" LABEL="SYSTEM" PARTLABEL="EFI system partition" PARTTYPE="c12a7328-f81f-11d2-ba4b-00a0c93ec93b" PTTYPE="gpt" MOUNTPOINT="" PKNAME="nvme0n1"
NAME="nvme0n1p2" PATH="/dev/nvme0n1p2" SIZE="16777216" TYPE="part" FSTYPE="" LABEL="" PARTLABEL="Microsoft reserved partition" PARTTYPE="e3c9e316-0b5c-4db8-817d-f92df00215ae" PTTYPE="gpt" MOUNTPOINT="" PKNAME="nvme0n1"
NAME="nvme0n1p3" PATH="/dev/nvme0n1p3" SIZE="268435456000" TYPE="part" FSTYPE="ntfs" LABEL="Windows" PARTLABEL="Basic data partition" PARTTYPE="ebd0a0a2-b9e5-4433-87c0-68b6b72699c7" PTTYPE="gpt" MOUNTPOINT="" PKNAME="nvme0n1"
NAME="nvme0n1p4" PATH="/dev/nvme0n1p4" SIZE="85899345920" TYPE="part" FSTYPE="" LABEL="" PARTLABEL="Empty" PARTTYPE="0fc63daf-8483-4772-8e79-3d69d8477de4" PTTYPE="gpt" MOUNTPOINT="" PKNAME="nvme0n1"
NAME="nvme0n1p5" PATH="/dev/nvme0n1p5" SIZE="1073741824" TYPE="part" FSTYPE="ntfs" LABEL="Recovery" PARTLABEL="Basic data partition" PARTTYPE="de94bba4-06d1-4d40-a16a-bfd50179d6ac" PTTYPE="gpt" MOUNTPOINT="" PKNAME="nvme0n1"
"#;
        let parted_out = r#"BYT;
/dev/nvme0n1:549755813888B:nvme:512:512:gpt:Samsung SSD:;
1:1048576B:105906175B:104857600B:fat32:EFI system partition:boot, esp;
2:105906176B:122683391B:16777216B::Microsoft reserved partition:msftres;
3:122683392B:268558139391B:268435456000B:ntfs:Basic data partition:msftdata;
4:268558139392B:354457485311B:85899345920B::Empty:;
5:354457485312B:355531227135B:1073741824B:ntfs:Basic data partition:hidden, diag;
1:355531227136B:549755796991B:194224569856B:free;
"#;

        let layout = build_disk_layout(disk, lsblk_out, parted_out);
        assert!(layout.has_existing_data);
        assert_eq!(layout.table, PartitionTable::Gpt);
        assert_eq!(layout.partitions.len(), 5);
        assert!(layout.partitions[0].is_esp);
        assert!(layout.partitions[1].is_msft_reserved);
        assert!(layout.partitions[3].is_empty_unformatted());
        assert!(layout.partitions[4].is_recovery);
        assert_eq!(layout.free_regions.len(), 1);
        assert!(layout.free_regions[0].usable_bytes() > 180 * GIB);

        let esps = parse_all_esps_from_lsblk(lsblk_out, &BTreeSet::new());
        assert_eq!(esps.len(), 1);
        assert_eq!(esps[0].path, "/dev/nvme0n1p1");

        let candidates = eligible_free_targets(&layout, BootMode::Uefi, true);
        // Should order: 1) unallocated space, 2) unformatted p4, 3) Windows p3
        // Must NEVER include p1 (ESP), p2 (MSR), or p5 (Recovery)
        assert_eq!(candidates.len(), 3);
        assert!(matches!(candidates[0], PartitionTarget::UnallocatedSpace(_)));
        assert!(
            matches!(&candidates[1], PartitionTarget::ExistingPartition(p) if p.path == "/dev/nvme0n1p4")
        );
        assert!(
            matches!(&candidates[2], PartitionTarget::ExistingPartition(p) if p.path == "/dev/nvme0n1p3")
        );
    }

    #[test]
    fn mbr_primary_limit_and_extended_logical_free_gap_work() {
        let disk = DiskInfo {
            path: "/dev/sda".into(),
            size_bytes: 256 * GIB,
            model: "Legacy HDD".into(),
            transport: "sata".into(),
            removable: false,
        };
        let parted_full_mbr = r#"BYT;
/dev/sda:274877906944B:scsi:512:512:msdos:Legacy HDD:;
1:1048576B:53791948799B:53790900224B:ntfs::boot;
2:53791948800B:107583897599B:53791948800B:ntfs::;
3:107583897600B:161375846399B:53791948800B:ext4::;
4:161375846400B:215167795199B:53791948800B:ext4::;
1:215167795200B:274877906943B:59710111744B:free;
"#;
        let layout_full = build_disk_layout(disk.clone(), "", parted_full_mbr);
        assert_eq!(layout_full.table, PartitionTable::Mbr);
        assert_eq!(layout_full.mbr_primary_count, 4);
        assert!(!layout_full.can_create_partition_in(&layout_full.free_regions[0]));

        let parted_ext = r#"BYT;
/dev/sda:274877906944B:scsi:512:512:msdos:Legacy HDD:;
1:1048576B:107375230975B:107374182400B:ntfs::boot;
2:107375230976B:274877906943B:167502675968B:extended::lba;
5:107376279552B:161062322175B:53686042624B:ext4::;
1:161062322176B:274877906943B:113815584768B:free;
"#;
        let layout_ext = build_disk_layout(disk, "", parted_ext);
        assert!(layout_ext.has_mbr_extended);
        assert_eq!(layout_ext.free_regions.len(), 1);
        assert!(layout_ext.free_regions[0].inside_extended);
        assert!(layout_ext.can_create_partition_in(&layout_ext.free_regions[0]));
    }

    #[test]
    fn empty_disk_reports_no_existing_data() {
        let disk = DiskInfo {
            path: "/dev/vdb".into(),
            size_bytes: 64 * GIB,
            model: "Blank Disk".into(),
            transport: "virtio".into(),
            removable: false,
        };
        let lsblk_empty = r#"NAME="vdb" PATH="/dev/vdb" SIZE="68719476736" TYPE="disk" FSTYPE="" LABEL="" PARTLABEL="" PARTTYPE="" PTTYPE="" MOUNTPOINT="" PKNAME="""#;
        let layout = build_disk_layout(disk, lsblk_empty, "");
        assert!(!layout.has_existing_data);
        assert_eq!(layout.table, PartitionTable::None);
        assert!(layout.partitions.is_empty());
    }

    #[test]
    fn win11_x86_64_v3_cpu_verification_matches_kernel_policy() {
        let v3_flags = "fpu sse sse2 pni ssse3 sse4_1 sse4_2 popcnt cx16 lahf_lm movbe xsave avx f16c fma abm bmi1 avx2 bmi2";

        // 1. AMD Ryzen 7 5700X3D (Zen 3, family 0x19) -> supported
        let amd_zen3 = format!(
            "processor\t: 0\nvendor_id\t: AuthenticAMD\ncpu family\t: 25\nmodel\t\t: 33\nmodel name\t: AMD Ryzen 7 5700X3D 8-Core Processor\nstepping\t: 2\nflags\t\t: {v3_flags}\n"
        );
        let res_amd = parse_cpuinfo_text(&amd_zen3);
        assert!(res_amd.supported, "{res_amd:?}");
        assert!(!res_amd.is_hypervisor);

        // 2. Intel 8th Gen Coffee Lake (model 0x9E, stepping 10) -> supported
        let intel_cfl = format!(
            "processor\t: 0\nvendor_id\t: GenuineIntel\ncpu family\t: 6\nmodel\t\t: 158\nmodel name\t: Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz\nstepping\t: 10\nflags\t\t: {v3_flags}\n"
        );
        assert!(parse_cpuinfo_text(&intel_cfl).supported);

        // 3. Intel 6th Gen Skylake (model 0x5E, pre-Win11 bare metal despite v3 flags) -> rejected
        let intel_skl = format!(
            "processor\t: 0\nvendor_id\t: GenuineIntel\ncpu family\t: 6\nmodel\t\t: 94\nmodel name\t: Intel(R) Core(TM) i7-6700K\nstepping\t: 3\nflags\t\t: {v3_flags}\n"
        );
        let res_skl = parse_cpuinfo_text(&intel_skl);
        assert!(!res_skl.supported);
        assert!(res_skl.missing_flags.is_empty());

        // 4. AMD Zen 1 (family 0x17, model 1) -> rejected on bare metal
        let amd_zen1 = format!(
            "processor\t: 0\nvendor_id\t: AuthenticAMD\ncpu family\t: 23\nmodel\t\t: 1\nmodel name\t: AMD Ryzen 7 1700\nstepping\t: 1\nflags\t\t: {v3_flags}\n"
        );
        assert!(!parse_cpuinfo_text(&amd_zen1).supported);

        // 5. KVM guest with x86-64-v3 + hypervisor flag -> supported regardless of model ID
        let kvm_v3 = format!(
            "processor\t: 0\nvendor_id\t: GenuineIntel\ncpu family\t: 6\nmodel\t\t: 60\nmodel name\t: QEMU Virtual CPU\nstepping\t: 1\nflags\t\t: {v3_flags} hypervisor\n"
        );
        let res_kvm = parse_cpuinfo_text(&kvm_v3);
        assert!(res_kvm.supported);
        assert!(res_kvm.is_hypervisor);

        // 6. Missing avx2/bmi2 -> rejected
        let missing_avx2 = "processor\t: 0\nvendor_id\t: GenuineIntel\ncpu family\t: 6\nmodel\t\t: 158\nstepping\t: 10\nflags\t\t: fpu sse sse2 pni ssse3 sse4_1 sse4_2 popcnt cx16 lahf_lm movbe xsave avx f16c fma abm bmi1\n";
        let res_miss = parse_cpuinfo_text(missing_avx2);
        assert!(!res_miss.supported);
        assert_eq!(res_miss.missing_flags, vec!["avx2", "bmi2"]);

        // 7. Unsupported vendor -> rejected
        let other_vendor = format!(
            "processor\t: 0\nvendor_id\t: CentaurHauls\ncpu family\t: 7\nmodel\t\t: 59\nstepping\t: 0\nflags\t\t: {v3_flags}\n"
        );
        assert!(!parse_cpuinfo_text(&other_vendor).supported);
    }

    #[test]
    fn target_store_physical_path_maps_logical_to_mounted_root() {
        assert_eq!(
            target_store_physical_path(
                Path::new("/mnt"),
                "/nix/store/00000000000000000000000000000000-nixos-system-ringo"
            ),
            PathBuf::from("/mnt/nix/store/00000000000000000000000000000000-nixos-system-ringo")
        );
    }

    #[test]
    fn netinstall_nix_args_target_mnt_store_and_ringo_cache() {
        let args = build_netinstall_nix_args(
            "/mnt/etc/nixos#nixosConfigurations.ringo.config.system.build.toplevel",
        );
        assert!(args.windows(2).any(|w| w == ["--store", "local?root=/mnt"]));
        assert!(args.contains(&"--no-update-lock-file".to_string()));
        assert!(args.contains(&"--print-out-paths".to_string()));
        let joined = args.join(" ");
        assert!(joined.contains("https://cache.nixos.org"));
        assert!(joined.contains(RINGO_CACHE_URL));
        assert!(joined.contains(CACHE_NIXOS_PUBKEY));
        assert!(joined.contains(RINGO_CACHE_PUBKEY));
        assert!(args.windows(3).any(|w| w == ["--option", "http-connections", "10"]));
        assert!(!args.contains(&"--offline".to_string()));
    }

    #[test]
    fn flake_lock_args_supports_optional_ringo_override() {
        assert_eq!(build_flake_lock_args(None), vec!["flake", "lock"]);
        assert_eq!(
            build_flake_lock_args(Some(Path::new("/tmp/ringo-src"))),
            vec![
                "flake",
                "lock",
                "--override-input",
                "ringo",
                "path:/tmp/ringo-src"
            ]
        );
    }

    #[test]
    fn erase_disk_uefi_esp_bounds_uses_1024_mib_partition() {
        assert_eq!(
            erase_disk_uefi_esp_bounds(),
            ("1MiB".to_string(), "1025MiB".to_string())
        );
    }

    #[test]
    fn unallocated_uefi_without_esp_requires_17_gib() {
        let disk = DiskInfo {
            path: "/dev/nvme0n1".into(),
            size_bytes: 256 * GIB,
            model: "Test NVMe".into(),
            transport: "nvme".into(),
            removable: false,
        };
        let make_layout = |gap_bytes: u64| DiskLayout {
            disk: disk.clone(),
            table: PartitionTable::Gpt,
            whole_disk_fstype: String::new(),
            partitions: Vec::new(),
            free_regions: vec![FreeSpaceRegion {
                disk_path: disk.path.clone(),
                start_bytes: MIB,
                end_bytes: MIB + gap_bytes - 1,
                size_bytes: gap_bytes,
                inside_extended: false,
            }],
            has_existing_data: true,
            mbr_primary_count: 0,
            has_mbr_extended: false,
        };

        let too_small = make_layout(16 * GIB + 512 * MIB);
        assert!(eligible_free_targets(&too_small, BootMode::Uefi, false).is_empty());

        let exact_ok = make_layout(17 * GIB);
        let candidates = eligible_free_targets(&exact_ok, BootMode::Uefi, false);
        assert_eq!(candidates.len(), 1);
        assert!(matches!(candidates[0], PartitionTarget::UnallocatedSpace(_)));
    }

    #[test]
    fn wifi_list_sorts_by_strongest_signal_and_dedups_strongest_bssid() {
        let sample = "\
NeighborLow:25:WPA2
HomeMesh:42:WPA2
Escaped\\:Net:68:WPA3
:90:WPA2
HomeMesh:88:WPA2
OpenCafe:88:
FreeSpot:88:WPA2
Alpha:100:WPA2
";
        let parsed = parse_wifi_list_output(sample);
        let ssids: Vec<&str> = parsed.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(
            ssids,
            vec!["Alpha", "FreeSpot", "HomeMesh", "OpenCafe", "Escaped:Net", "NeighborLow"]
        );
        // Tie-break kept highest-signal HomeMesh (88%, not 42%)
        assert!(parsed[2].1.contains("88%"));
        // 88% WPA2 (FreeSpot) or alphabetical ties handled cleanly; same-SSID Open vs WPA2 test:
        let dup_sec = parse_wifi_list_output("SameNet:70:\nSameNet:70:WPA2\n");
        assert_eq!(dup_sec.len(), 1);
        assert!(dup_sec[0].1.contains("WPA2"));
    }

    #[test]
    fn strip_hash_and_netinstall_progress_estimate_behave_monotonically() {
        assert_eq!(
            strip_nix_store_hash("0123456789abcdef0123456789abcdef-chromium-140.0"),
            "chromium-140.0"
        );
        assert_eq!(strip_nix_store_hash("short-name"), "short-name");
        assert_eq!(estimate_netinstall_progress(0, 0, 0), 18);
        assert_eq!(estimate_netinstall_progress(0, 0, 30), 22);
        let mid = estimate_netinstall_progress(975, 10 * GIB, 120);
        assert!((45..=65).contains(&mid), "unexpected mid={mid}");
        assert_eq!(estimate_netinstall_progress(5000, 30 * GIB, 500), 83);
    }
}
