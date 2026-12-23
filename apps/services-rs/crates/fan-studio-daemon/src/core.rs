use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::sha256::sha256_short;

#[derive(Debug, Clone)]
pub struct FanError(pub String);

impl std::fmt::Display for FanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub type FanResult<T> = Result<T, FanError>;

pub fn validate_minimums(val: &Value) -> FanResult<HashMap<String, i64>> {
    let Some(obj) = val.as_object() else {
        return Err(FanError("Invalid control minimums".into()));
    };
    if obj.len() > 64 {
        return Err(FanError("Invalid control minimums".into()));
    }
    let mut result = HashMap::new();
    for (cid, v) in obj {
        if cid.is_empty()
            || cid.len() > 256
            || cid.chars().any(|c| (c as u32) < 32 || (c as u32) == 127)
        {
            return Err(FanError("Invalid minimum control ID".into()));
        }
        if v.is_boolean() {
            return Err(FanError(
                "Control minimum must be an integer from 30 to 100".into(),
            ));
        }
        let Some(p) = v.as_i64() else {
            return Err(FanError(
                "Control minimum must be an integer from 30 to 100".into(),
            ));
        };
        if !(30..=100).contains(&p) {
            return Err(FanError(
                "Control minimum must be an integer from 30 to 100".into(),
            ));
        }
        result.insert(cid.clone(), p);
    }
    Ok(result)
}

fn is_nuvoton_chip(name: &str) -> bool {
    matches!(
        name,
        "nct6106"
            | "nct6775"
            | "nct6776"
            | "nct6779"
            | "nct6791"
            | "nct6792"
            | "nct6793"
            | "nct6795"
            | "nct6796"
            | "nct6797"
            | "nct6798"
            | "nct6799"
    )
}

fn is_gpu_driver(name: &str) -> bool {
    matches!(
        name,
        "amdgpu" | "radeon" | "nouveau" | "i915" | "xe" | "nvidia"
    )
}

fn is_dedicated_cpu_driver(name: &str) -> bool {
    matches!(
        name,
        "k10temp"
            | "zenpower"
            | "zenpower3"
            | "zenpower5"
            | "k8temp"
            | "fam15h_power"
            | "coretemp"
            | "x86_pkg_temp"
            | "cpu_thermal"
            | "soc_thermal"
            | "armada_thermal"
            | "bcm2835_thermal"
            | "qcom_tsens"
            | "sun8i_thermal"
            | "scmi_sensors"
    )
}

fn mode_name_for_chip(chip_name: &str, mode: Option<i64>) -> String {
    match mode {
        Some(0) => "全速".into(),
        Some(1) => "手動".into(),
        Some(2) if is_nuvoton_chip(chip_name) => "Thermal Cruise".into(),
        Some(3) if is_nuvoton_chip(chip_name) => "Fan Speed Cruise".into(),
        Some(4) if is_nuvoton_chip(chip_name) => "Smart Fan III".into(),
        Some(5) if is_nuvoton_chip(chip_name) => "Smart Fan IV".into(),
        Some(2) => "自動制御".into(),
        Some(m) if m >= 3 => format!("自動制御 ({m})"),
        _ => "不明".into(),
    }
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn is_owner_writable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o200) != 0)
        .unwrap_or(false)
}

fn temp_channels(dir: &Path) -> Vec<(u32, PathBuf, String, Option<f64>)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(rest) = fname.strip_prefix("temp").and_then(|s| s.strip_suffix("_input")) else {
            continue;
        };
        let Ok(n) = rest.parse::<u32>() else {
            continue;
        };
        let lbl = read_text(&dir.join(format!("temp{n}_label")));
        let crit = safe_read_float(&dir.join(format!("temp{n}_crit")), 50.0, 140.0);
        out.push((n, p, lbl, crit));
    }
    out.sort_by_key(|(n, _, _, _)| *n);
    out
}

fn read_labeled_temp_and_crit(
    channels: &[(u32, PathBuf, String, Option<f64>)],
    wanted: &[&str],
    min_c: f64,
    max_c: f64,
) -> Option<(f64, Option<f64>)> {
    for w in wanted {
        let wl = w.to_ascii_lowercase();
        for (_, p, lbl, crit) in channels {
            if lbl.to_ascii_lowercase() == wl {
                if let Some(c) = safe_read_float(p, min_c, max_c) {
                    return Some((c, *crit));
                }
            }
        }
    }
    None
}

fn read_prefixed_max_temp_and_crit(
    channels: &[(u32, PathBuf, String, Option<f64>)],
    prefixes: &[&str],
    min_c: f64,
    max_c: f64,
) -> Option<(f64, Option<f64>)> {
    for pref in prefixes {
        let pl = pref.to_ascii_lowercase();
        let mut best: Option<(f64, Option<f64>)> = None;
        for (_, p, lbl, crit) in channels {
            if lbl.to_ascii_lowercase().starts_with(&pl) {
                if let Some(c) = safe_read_float(p, min_c, max_c) {
                    if best.is_none_or(|(b, _)| c > b) {
                        best = Some((c, *crit));
                    }
                }
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

fn read_first_temp_and_crit(
    channels: &[(u32, PathBuf, String, Option<f64>)],
    min_c: f64,
    max_c: f64,
) -> Option<(f64, Option<f64>)> {
    for (_, p, _, crit) in channels {
        if let Some(c) = safe_read_float(p, min_c, max_c) {
            return Some((c, *crit));
        }
    }
    None
}

fn is_safe_board_temp_label(label: &str) -> bool {
    let low = label.trim().to_ascii_lowercase();
    if low.is_empty() || low.starts_with("auxtin") || low.starts_with("pch_") {
        return false;
    }
    matches!(
        low.as_str(),
        "systin"
            | "motherboard"
            | "mb"
            | "system"
            | "chipset"
            | "vrm"
            | "vrm mos"
            | "mos"
            | "water"
            | "water_in"
            | "water_out"
            | "coolant"
            | "liquid"
            | "t_sensor"
            | "t_sensor 1"
            | "ambient"
            | "chassis"
            | "sodimm"
            | "dimm"
    )
}

fn thermal_zone_cpu_temp(sysfs: &Path) -> Option<(f64, String)> {
    let sys_root = if sysfs.file_name().and_then(|s| s.to_str()) == Some("hwmon")
        && sysfs
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            == Some("class")
    {
        sysfs.parent()?.parent()?
    } else {
        return None;
    };
    let thermal_dir = sys_root.join("class/thermal");
    let Ok(rd) = fs::read_dir(&thermal_dir) else {
        return None;
    };
    let mut zones: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("thermal_zone"))
        })
        .collect();
    zones.sort();

    let mut pkg: Option<(f64, String)> = None;
    let mut cpu_zone: Option<(f64, String)> = None;
    let mut acpi: Option<(f64, String)> = None;
    for z in zones {
        let ztype = read_text(&z.join("type"));
        let zlow = ztype.to_ascii_lowercase();
        let Some(c) = safe_read_float(&z.join("temp"), 1.0, 125.0) else {
            continue;
        };
        if zlow == "x86_pkg_temp" {
            if pkg.as_ref().is_none_or(|(p, _)| c > *p) {
                pkg = Some((c, "CPU Package".to_string()));
            }
        } else if zlow.contains("cpu")
            || zlow.contains("tcpu")
            || zlow.contains("soc_thermal")
            || zlow.contains("k10temp")
            || zlow.contains("coretemp")
        {
            if cpu_zone.is_none() {
                cpu_zone = Some((c, format!("CPU ({ztype})")));
            }
        } else if zlow == "acpitz" && acpi.is_none() {
            acpi = Some((c, "CPU (ACPI)".to_string()));
        }
    }
    pkg.or(cpu_zone).or(acpi)
}

fn safe_read_int(path: &Path, min_val: i64, max_val: i64) -> Option<i64> {
    let text = fs::read_to_string(path).ok()?;
    let val: i64 = text.trim().parse().ok()?;
    if (min_val..=max_val).contains(&val) {
        Some(val)
    } else {
        None
    }
}

fn safe_read_float(path: &Path, min_val: f64, max_val: f64) -> Option<f64> {
    let text = fs::read_to_string(path).ok()?;
    let raw: f64 = text.trim().parse().ok()?;
    let val = raw / 1000.0;
    if val.is_finite() && (min_val..=max_val).contains(&val) {
        Some(val)
    } else {
        None
    }
}

fn is_hwmon_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("hwmon") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone)]
pub struct ChipInfo {
    pub id: String,
    pub name: String,
    pub device: String,
}

#[derive(Debug, Clone)]
pub struct FanInfo {
    pub id: String,
    pub chip: String,
    pub channel: u32,
    pub name: String,
    pub rpm: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ControlInfo {
    pub id: String,
    pub chip: String,
    pub channel: u32,
    pub name: String,
    pub duty: Option<i64>,
    pub percent: Option<f64>,
    pub mode: Option<i64>,
    pub mode_name: String,
    pub min_percent: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct TempInfo {
    pub id: String,
    pub name: String,
    pub c: f64,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub chips: Vec<ChipInfo>,
    pub fans: Vec<FanInfo>,
    pub controls: Vec<ControlInfo>,
    pub temperatures: Vec<TempInfo>,
    pub cpu_c: Option<f64>,
    pub unsafe_state: bool,
    pub reason: String,
}

impl Snapshot {
    pub fn to_json(&self) -> Value {
        let chips: Vec<Value> = self
            .chips
            .iter()
            .map(|c| json!({ "device": c.device, "id": c.id, "name": c.name }))
            .collect();
        let fans: Vec<Value> = self
            .fans
            .iter()
            .map(|f| {
                json!({
                    "channel": f.channel,
                    "chip": f.chip,
                    "id": f.id,
                    "name": f.name,
                    "rpm": f.rpm,
                })
            })
            .collect();
        let controls: Vec<Value> = self
            .controls
            .iter()
            .map(|c| {
                let mut m = serde_json::Map::new();
                m.insert("channel".into(), json!(c.channel));
                m.insert("chip".into(), json!(c.chip));
                m.insert("duty".into(), json!(c.duty));
                m.insert("id".into(), json!(c.id));
                if let Some(mp) = c.min_percent {
                    m.insert("min_percent".into(), json!(mp));
                }
                m.insert("mode".into(), json!(c.mode));
                m.insert("mode_name".into(), json!(c.mode_name));
                m.insert("name".into(), json!(c.name));
                m.insert("percent".into(), json!(c.percent));
                Value::Object(m)
            })
            .collect();
        let temperatures: Vec<Value> = self
            .temperatures
            .iter()
            .map(|t| json!({ "c": t.c, "id": t.id, "name": t.name }))
            .collect();
        json!({
            "chips": chips,
            "controls": controls,
            "cpu_c": self.cpu_c,
            "fans": fans,
            "reason": self.reason,
            "temperatures": temperatures,
            "unsafe": self.unsafe_state,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SavedControl {
    pub id: String,
    pub duty: i64,
    pub mode: i64,
}

pub struct Hardware {
    sysfs: PathBuf,
}

impl Hardware {
    pub fn new(sysfs: PathBuf) -> Self {
        Self { sysfs }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut chips = Vec::new();
        let mut fans = Vec::new();
        let mut controls = Vec::new();
        let mut temperatures = Vec::new();
        let mut cpu_c: Option<f64> = None;
        let mut cpu_name: Option<String> = None;
        let mut cpu_crit: Option<f64> = None;
        let mut gpu_hot = false;

        let mut resolved_hwmons: Vec<(String, PathBuf)> = Vec::new();
        if let Ok(read_dir) = fs::read_dir(&self.sysfs) {
            let mut entries: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
            entries.sort();

            for entry in entries {
                let Some(name_str) = entry.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !is_hwmon_name(name_str) {
                    continue;
                }
                let Ok(resolved) = fs::canonicalize(&entry) else {
                    continue;
                };
                let Ok(chip_name_raw) = fs::read_to_string(resolved.join("name")) else {
                    continue;
                };
                let chip_name = chip_name_raw.trim().to_string();
                if !chip_name.is_empty() {
                    resolved_hwmons.push((chip_name, resolved));
                }
            }
        }

        // Pass 1: CPU temperature (AMD -> Intel -> SoC -> Board/EC -> thermal_zone)
        for (chip_name, resolved) in &resolved_hwmons {
            if chip_name == "k10temp" {
                let chans = temp_channels(resolved);
                if let Some((t, crit)) = read_labeled_temp_and_crit(&chans, &["Tctl", "Tdie", "Tccd1"], 0.0, 125.0)
                    .or_else(|| read_first_temp_and_crit(&chans, 0.0, 125.0))
                {
                    cpu_c = Some(t);
                    cpu_name = Some("CPU Tctl".into());
                    cpu_crit = crit;
                    break;
                }
            }
        }
        if cpu_c.is_none() {
            for (chip_name, resolved) in &resolved_hwmons {
                if matches!(
                    chip_name.as_str(),
                    "zenpower" | "zenpower3" | "zenpower5" | "k8temp" | "fam15h_power"
                ) {
                    let chans = temp_channels(resolved);
                    if let Some((t, crit)) = read_labeled_temp_and_crit(&chans, &["Tdie", "Tctl", "Tccd1"], 0.0, 125.0)
                        .or_else(|| read_first_temp_and_crit(&chans, 0.0, 125.0))
                    {
                        cpu_c = Some(t);
                        cpu_name = Some(format!("CPU ({chip_name})"));
                        cpu_crit = crit;
                        break;
                    }
                }
            }
        }
        if cpu_c.is_none() {
            let mut best_pkg: Option<(f64, Option<f64>)> = None;
            let mut best_core: Option<(f64, Option<f64>)> = None;
            let mut first_val: Option<(f64, Option<f64>)> = None;
            for (chip_name, resolved) in &resolved_hwmons {
                if chip_name == "coretemp" {
                    let chans = temp_channels(resolved);
                    if let Some((t, crit)) = read_prefixed_max_temp_and_crit(&chans, &["package id"], 0.0, 125.0) {
                        if best_pkg.is_none_or(|(b, _)| t > b) {
                            best_pkg = Some((t, crit));
                        }
                    }
                    if let Some((t, crit)) = read_prefixed_max_temp_and_crit(&chans, &["core "], 0.0, 125.0) {
                        if best_core.is_none_or(|(b, _)| t > b) {
                            best_core = Some((t, crit));
                        }
                    }
                    if first_val.is_none() {
                        first_val = read_first_temp_and_crit(&chans, 0.0, 125.0);
                    }
                }
            }
            if let Some((t, crit)) = best_pkg.or(best_core).or(first_val) {
                cpu_c = Some(t);
                cpu_name = Some("CPU Package".into());
                cpu_crit = crit;
            }
        }
        if cpu_c.is_none() {
            for (chip_name, resolved) in &resolved_hwmons {
                if is_dedicated_cpu_driver(chip_name) {
                    let chans = temp_channels(resolved);
                    if let Some((t, crit)) = read_first_temp_and_crit(&chans, 0.0, 125.0) {
                        cpu_c = Some(t);
                        cpu_name = Some(format!("CPU ({chip_name})"));
                        cpu_crit = crit;
                        break;
                    }
                }
            }
        }
        if cpu_c.is_none() {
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
            for (chip_name, resolved) in &resolved_hwmons {
                if is_gpu_driver(chip_name) || chip_name == "nvme" {
                    continue;
                }
                let chans = temp_channels(resolved);
                if let Some((t, crit)) = read_labeled_temp_and_crit(&chans, CPU_LABELS, 1.0, 125.0) {
                    cpu_c = Some(t);
                    cpu_name = Some(format!("CPU ({chip_name})"));
                    cpu_crit = crit;
                    break;
                }
            }
        }
        if cpu_c.is_none() {
            if let Some((t, name)) = thermal_zone_cpu_temp(&self.sysfs) {
                cpu_c = Some(t);
                cpu_name = Some(name);
            }
        }

        // Pass 2: GPU temps, NVMe temps, and generic fan/PWM controllers
        let mut cpu_emitted = false;
        for (chip_name, resolved) in &resolved_hwmons {
            let parent_str = resolved
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let short_hash = sha256_short(&parent_str);
            let dev_name = resolved
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("unknown");

            if chip_name == "k10temp" && !cpu_emitted {
                if let Some(t) = cpu_c {
                    temperatures.push(TempInfo {
                        id: "cpu".into(),
                        name: cpu_name.clone().unwrap_or_else(|| "CPU Tctl".into()),
                        c: t,
                    });
                    cpu_emitted = true;
                }
            } else if chip_name == "amdgpu" {
                let chans = temp_channels(resolved);
                let edge_val = read_labeled_temp_and_crit(&chans, &["edge"], 0.0, 150.0)
                    .map(|(v, _)| v)
                    .or_else(|| safe_read_float(&resolved.join("temp1_input"), 0.0, 150.0));
                let junction_val = read_labeled_temp_and_crit(&chans, &["junction", "hotspot"], 0.0, 150.0)
                    .map(|(v, _)| v)
                    .or_else(|| safe_read_float(&resolved.join("temp2_input"), 0.0, 150.0));

                if let Some(v) = edge_val {
                    temperatures.push(TempInfo {
                        id: format!("gpu-{short_hash}-edge"),
                        name: format!("GPU {dev_name} edge"),
                        c: v,
                    });
                    if v >= 85.0 {
                        gpu_hot = true;
                    }
                }
                if let Some(v) = junction_val {
                    temperatures.push(TempInfo {
                        id: format!("gpu-{short_hash}-junction"),
                        name: format!("GPU {dev_name} junction"),
                        c: v,
                    });
                    if v >= 100.0 {
                        gpu_hot = true;
                    }
                }
            } else if matches!(chip_name.as_str(), "radeon" | "nouveau" | "i915" | "xe") {
                let chans = temp_channels(resolved);
                if let Some((v, _)) = read_labeled_temp_and_crit(&chans, &["edge", "pkg", "gpu", "gt", "core"], 0.0, 150.0)
                    .or_else(|| read_first_temp_and_crit(&chans, 0.0, 150.0))
                {
                    temperatures.push(TempInfo {
                        id: format!("gpu-{short_hash}-edge"),
                        name: format!("GPU {dev_name} ({chip_name})"),
                        c: v,
                    });
                    if v >= 85.0 {
                        gpu_hot = true;
                    }
                }
            } else if chip_name == "nvme" {
                if let Some(v) = safe_read_float(&resolved.join("temp1_input"), 1.0, 125.0) {
                    let nvme_dev = resolved
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|s| s.to_str())
                        .unwrap_or(dev_name);
                    temperatures.push(TempInfo {
                        id: format!("nvme-{short_hash}-temp1"),
                        name: format!("NVMe {nvme_dev}"),
                        c: v,
                    });
                }
            }

            if is_gpu_driver(chip_name) {
                continue;
            }
            if self.sysfs == Path::new("/sys/class/hwmon") && !resolved.starts_with("/sys/devices/") {
                continue;
            }

            let chip_id = format!("{chip_name}-{short_hash}");
            let mut fan_nums: Vec<u32> = Vec::new();
            let mut pwm_nums: Vec<u32> = Vec::new();
            if let Ok(rd) = fs::read_dir(resolved) {
                for e in rd.flatten() {
                    let Some(fname) = e.file_name().to_str().map(String::from) else {
                        continue;
                    };
                    if let Some(rest) = fname.strip_prefix("fan").and_then(|s| s.strip_suffix("_input")) {
                        if let Ok(n) = rest.parse::<u32>() {
                            fan_nums.push(n);
                        }
                    } else if let Some(rest) = fname.strip_prefix("pwm") {
                        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                            if let Ok(n) = rest.parse::<u32>() {
                                pwm_nums.push(n);
                            }
                        }
                    }
                }
            }
            fan_nums.sort_unstable();
            fan_nums.dedup();
            pwm_nums.sort_unstable();
            pwm_nums.dedup();

            let mut chip_controls = Vec::new();
            for n in pwm_nums {
                let pwm_path = resolved.join(format!("pwm{n}"));
                let enable_path = resolved.join(format!("pwm{n}_enable"));
                if !enable_path.exists() || !is_owner_writable(&pwm_path) || !is_owner_writable(&enable_path) {
                    continue;
                }
                let duty = safe_read_int(&pwm_path, 0, 255);
                let mode = safe_read_int(&enable_path, 0, 99);
                let percent = duty.map(|d| ((d as f64 / 255.0 * 1000.0).round()) / 10.0);
                let lbl = read_text(&resolved.join(format!("pwm{n}_label")));
                let cname = if lbl.is_empty() {
                    format!("制御出力 pwm{n}")
                } else {
                    format!("制御出力 pwm{n} ({lbl})")
                };
                chip_controls.push(ControlInfo {
                    id: format!("{chip_id}-pwm{n}"),
                    chip: chip_id.clone(),
                    channel: n,
                    name: cname,
                    duty,
                    percent,
                    mode,
                    mode_name: mode_name_for_chip(chip_name, mode),
                    min_percent: None,
                });
            }

            let has_chip_controls = !chip_controls.is_empty();
            if has_chip_controls {
                chips.push(ChipInfo {
                    id: chip_id.clone(),
                    name: chip_name.clone(),
                    device: resolved.to_string_lossy().into_owned(),
                });
                controls.extend(chip_controls);
            }

            for n in &fan_nums {
                let fan_input = resolved.join(format!("fan{n}_input"));
                let rpm = safe_read_int(&fan_input, 0, 100_000);
                let lbl = read_text(&resolved.join(format!("fan{n}_label")));
                let fname = if lbl.is_empty() {
                    format!("回転数入力 fan{n}")
                } else {
                    format!("回転数入力 fan{n} ({lbl})")
                };
                fans.push(FanInfo {
                    id: format!("{chip_id}-fan{n}"),
                    chip: chip_id.clone(),
                    channel: *n,
                    name: fname,
                    rpm,
                });
            }

            if has_chip_controls || !fan_nums.is_empty() {
                for (n, p, lbl, _) in temp_channels(resolved) {
                    if !is_safe_board_temp_label(&lbl) {
                        continue;
                    }
                    if let Some(v) = safe_read_float(&p, 5.0, 105.0) {
                        temperatures.push(TempInfo {
                            id: format!("{chip_id}-temp{n}"),
                            name: format!("{chip_name} {lbl}"),
                            c: v,
                        });
                    }
                }
            }
        }

        if !cpu_emitted {
            if let Some(t) = cpu_c {
                temperatures.push(TempInfo {
                    id: "cpu".into(),
                    name: cpu_name.unwrap_or_else(|| "CPU".into()),
                    c: t,
                });
            }
        }

        let cpu_limit = cpu_crit
            .filter(|&c| (85.0..=115.0).contains(&c))
            .map(|c| (c - 10.0).clamp(80.0, 95.0))
            .unwrap_or(80.0);

        let (unsafe_state, reason) = match cpu_c {
            None => (true, "CPU温度を取得できません".into()),
            Some(c) if c >= cpu_limit => (true, format!("CPUが{cpu_limit:.0}°C以上です")),
            _ if gpu_hot => (true, "GPUが高温です".into()),
            _ => (false, String::new()),
        };

        Snapshot {
            chips,
            fans,
            controls,
            temperatures,
            cpu_c,
            unsafe_state,
            reason,
        }
    }

    pub fn read_control(&self, id: &str) -> FanResult<SavedControl> {
        let snap = self.snapshot();
        let control = snap
            .controls
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| FanError(format!("Control ID {id} not found")))?;
        let chip = snap
            .chips
            .iter()
            .find(|c| c.id == control.chip)
            .ok_or_else(|| FanError(format!("Chip {} not found", control.chip)))?;

        let resolved = PathBuf::from(&chip.device);
        let current_name = fs::read_to_string(resolved.join("name"))
            .map_err(|_| FanError(format!("Cannot read chip name for {}", chip.id)))?;
        if current_name.trim() != chip.name {
            return Err(FanError(format!(
                "Chip name changed: {} != {}",
                current_name.trim(),
                chip.name
            )));
        }

        let pwm_path = resolved.join(format!("pwm{}", control.channel));
        let enable_path = resolved.join(format!("pwm{}_enable", control.channel));
        let duty = safe_read_int(&pwm_path, 0, 255)
            .ok_or_else(|| FanError(format!("Cannot read duty for {id}")))?;
        let mode = safe_read_int(&enable_path, 0, 99)
            .ok_or_else(|| FanError(format!("Cannot read mode for {id}")))?;

        Ok(SavedControl {
            id: id.to_string(),
            duty,
            mode,
        })
    }

    pub fn write_control(&self, id: &str, duty: i64, mode: i64) -> FanResult<()> {
        if !(0..=255).contains(&duty) {
            return Err(FanError("Duty out of range 0..255".into()));
        }
        if !(0..=99).contains(&mode) {
            return Err(FanError("Mode out of range 0..99".into()));
        }

        let snap = self.snapshot();
        let control = snap
            .controls
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| FanError(format!("Control ID {id} not found")))?;
        let chip = snap
            .chips
            .iter()
            .find(|c| c.id == control.chip)
            .ok_or_else(|| FanError(format!("Chip {} not found", control.chip)))?;

        let resolved = PathBuf::from(&chip.device);
        let current_name = fs::read_to_string(resolved.join("name"))
            .map_err(|_| FanError("Cannot read chip name".into()))?;
        if current_name.trim() != chip.name {
            return Err(FanError("Chip name changed".into()));
        }

        let pwm_path = resolved.join(format!("pwm{}", control.channel));
        let enable_path = resolved.join(format!("pwm{}_enable", control.channel));

        let res = (|| -> std::io::Result<()> {
            if mode == 1 {
                let current_mode = safe_read_int(&enable_path, 0, 99).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Unable to read current fan mode",
                    )
                })?;
                if current_mode == 1 {
                    fs::write(&pwm_path, duty.to_string())?;
                } else {
                    fs::write(&enable_path, "1")?;
                    let _ = fs::write(&pwm_path, "255");
                    fs::write(&pwm_path, duty.to_string())?;
                }
            } else if mode >= 2 {
                fs::write(&enable_path, mode.to_string())?;
            } else if mode == 0 {
                fs::write(&enable_path, "0")?;
            }
            Ok(())
        })();

        res.map_err(|e| FanError(format!("Write failed: {e}")))
    }
}

pub struct Controller {
    pub hardware: Hardware,
    pub state_dir: PathBuf,
    pub minimums: HashMap<String, i64>,
    pub managed: BTreeMap<String, SavedControl>,
    pub pending_release: HashSet<String>,
    pub recovery_pending: bool,
    pub journal_error: Option<String>,
    pub last_error: Option<String>,
    current_boot_id: String,
}

impl Controller {
    pub fn new(
        hardware: Hardware,
        state_dir: PathBuf,
        boot_id: Option<String>,
        minimums: HashMap<String, i64>,
    ) -> Self {
        let current_boot_id = match boot_id {
            Some(bid) => bid,
            None => fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
        };

        let _ = fs::create_dir_all(&state_dir);
        let _ = fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700));

        let mut ctrl = Self {
            hardware,
            state_dir,
            minimums,
            managed: BTreeMap::new(),
            pending_release: HashSet::new(),
            recovery_pending: false,
            journal_error: None,
            last_error: None,
            current_boot_id,
        };

        let journal_path = ctrl.state_dir.join("recovery.json");
        if !journal_path.exists() {
            return ctrl;
        }

        match Self::parse_journal(&journal_path) {
            Err(e) => {
                ctrl.journal_error = Some(e.0);
                ctrl.recovery_pending = true;
            }
            Ok((journal_boot_id, saved)) => {
                if ctrl.current_boot_id.is_empty() {
                    ctrl.journal_error = Some("Missing current boot_id".into());
                    ctrl.recovery_pending = true;
                    return ctrl;
                }
                if journal_boot_id != ctrl.current_boot_id {
                    ctrl.recovery_pending = false;
                    return ctrl;
                }
                for entry in saved {
                    ctrl.pending_release.insert(entry.id.clone());
                    ctrl.managed.insert(entry.id.clone(), entry);
                }
                ctrl.release_all();
            }
        }

        ctrl
    }

    fn parse_journal(path: &Path) -> FanResult<(String, Vec<SavedControl>)> {
        let meta = fs::metadata(path).map_err(|e| FanError(e.to_string()))?;
        if meta.len() > 65536 {
            return Err(FanError("Journal too large".into()));
        }
        let content = fs::read_to_string(path).map_err(|e| FanError(e.to_string()))?;
        if content.len() > 65536 {
            return Err(FanError("Journal too large".into()));
        }
        let data: Value =
            serde_json::from_str(&content).map_err(|e| FanError(e.to_string()))?;
        let obj = data
            .as_object()
            .ok_or_else(|| FanError("Invalid journal format".into()))?;
        match obj.get("version") {
            Some(v) if !v.is_boolean() && v.as_i64() == Some(1) => {}
            _ => return Err(FanError("Invalid journal version".into())),
        }
        let bid = obj
            .get("boot_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| FanError("Invalid journal boot_id".into()))?
            .to_string();
        let saved_arr = obj
            .get("saved")
            .and_then(Value::as_array)
            .ok_or_else(|| FanError("Invalid journal saved".into()))?;

        let mut seen = HashSet::new();
        let mut saved = Vec::with_capacity(saved_arr.len());
        for entry in saved_arr {
            let eobj = entry
                .as_object()
                .ok_or_else(|| FanError("Invalid journal entry".into()))?;
            let eid = eobj
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| FanError("Invalid journal entry id".into()))?
                .to_string();
            if !seen.insert(eid.clone()) {
                return Err(FanError("Duplicate journal entry id".into()));
            }
            let duty = match eobj.get("duty") {
                Some(v) if !v.is_boolean() => v
                    .as_i64()
                    .filter(|d| (0..=255).contains(d))
                    .ok_or_else(|| FanError("Invalid journal entry duty".into()))?,
                _ => return Err(FanError("Invalid journal entry duty".into())),
            };
            let mode = match eobj.get("mode") {
                Some(v) if !v.is_boolean() => v
                    .as_i64()
                    .filter(|m| (0..=99).contains(m))
                    .ok_or_else(|| FanError("Invalid journal entry mode".into()))?,
                _ => return Err(FanError("Invalid journal entry mode".into())),
            };
            saved.push(SavedControl { id: eid, duty, mode });
        }
        Ok((bid, saved))
    }

    fn save_journal(&self, proposed: &[SavedControl]) -> FanResult<()> {
        let saved_json: Vec<Value> = proposed
            .iter()
            .map(|e| json!({ "duty": e.duty, "id": e.id, "mode": e.mode }))
            .collect();
        let data = json!({
            "boot_id": self.current_boot_id,
            "saved": saved_json,
            "version": 1,
        });

        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path = self.state_dir.join(format!(".recovery-{pid}-{nanos}.tmp"));

        let res = (|| -> std::io::Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)?;
            let rendered = serde_json::to_string(&data)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            f.write_all(rendered.as_bytes())?;
            f.flush()?;
            f.sync_all()?;
            fs::rename(&tmp_path, self.state_dir.join("recovery.json"))?;
            if let Ok(dir_f) = File::open(&self.state_dir) {
                let _ = dir_f.sync_all();
            }
            Ok(())
        })();

        if let Err(e) = res {
            let _ = fs::remove_file(&tmp_path);
            return Err(FanError(e.to_string()));
        }
        Ok(())
    }

    pub fn minimum_percent(&self, id: &str) -> i64 {
        self.minimums.get(id).copied().unwrap_or(30)
    }

    pub fn validate_manual(&self, id: &str, percent: i64) -> FanResult<()> {
        let minimum = self.minimum_percent(id);
        if !(minimum..=100).contains(&percent) {
            return Err(FanError(format!("Output must be {minimum}..100%")));
        }
        Ok(())
    }

    pub fn minimum_duty(&self, id: &str) -> i64 {
        match self.minimums.get(id) {
            Some(&m) => (m * 255 + 99) / 100,
            None => 0,
        }
    }

    pub fn manual_duty(&self, id: &str, percent: i64) -> i64 {
        let raw = ((percent as f64) * 255.0 / 100.0).round() as i64;
        raw.max(self.minimum_duty(id))
    }

    pub fn status_snapshot(&mut self) -> Snapshot {
        let mut snap = self.hardware.snapshot();
        for c in &mut snap.controls {
            c.min_percent = Some(self.minimum_percent(&c.id));
        }
        self.recovery_pending = !self.pending_release.is_empty() || self.journal_error.is_some();
        snap
    }

    pub fn status_json(&mut self) -> Value {
        let snap = self.status_snapshot();
        let mut val = snap.to_json();
        let obj = val.as_object_mut().unwrap();
        let managed_keys: Vec<String> = self.managed.keys().cloned().collect();
        obj.insert("managed".into(), json!(managed_keys));
        obj.insert("recovery_pending".into(), json!(self.recovery_pending));
        let err = self
            .journal_error
            .as_ref()
            .or(self.last_error.as_ref())
            .cloned();
        obj.insert("error".into(), json!(err));
        val
    }

    pub fn set_manual(&mut self, id: &str, percent: i64) -> FanResult<()> {
        if self.journal_error.is_some() {
            return Err(FanError("Persistent journal error".into()));
        }
        if self.current_boot_id.is_empty() {
            return Err(FanError("Missing current boot_id".into()));
        }
        self.validate_manual(id, percent)?;

        let snap = self.hardware.snapshot();
        let unsafe_state = snap.unsafe_state;

        if self.managed.contains_key(id) {
            let hw_ctrl = self.hardware.read_control(id)?;
            if hw_ctrl.id != id {
                return Err(FanError("Hardware ID mismatch".into()));
            }
            if unsafe_state {
                if let Err(e) = self.hardware.write_control(id, 255, 1) {
                    self.last_error = Some(e.0.clone());
                    return Err(e);
                }
                return Err(FanError("Unsafe state: manual setting denied".into()));
            }
            let duty = self.manual_duty(id, percent);
            if let Err(e) = self.hardware.write_control(id, duty, 1) {
                self.pending_release.insert(id.to_string());
                self.attempt_release(id);
                return Err(e);
            }
            self.pending_release.remove(id);
        } else {
            if unsafe_state {
                return Err(FanError("Unsafe state: new manual denied".into()));
            }
            let orig = self.hardware.read_control(id)?;
            if orig.id != id {
                return Err(FanError("Hardware ID mismatch".into()));
            }
            let mut proposed: Vec<SavedControl> = self.managed.values().cloned().collect();
            proposed.push(orig.clone());
            self.save_journal(&proposed)
                .map_err(|_| FanError("Journal save failed".into()))?;

            self.managed.insert(id.to_string(), orig);
            let duty = self.manual_duty(id, percent);
            if let Err(e) = self.hardware.write_control(id, duty, 1) {
                self.pending_release.insert(id.to_string());
                self.attempt_release(id);
                return Err(e);
            }
            self.pending_release.remove(id);
        }

        self.recovery_pending = !self.pending_release.is_empty() || self.journal_error.is_some();
        Ok(())
    }

    pub fn release(&mut self, id: &str) {
        if !self.managed.contains_key(id) {
            return;
        }
        self.pending_release.insert(id.to_string());
        self.attempt_release(id);
    }

    pub fn release_all(&mut self) {
        for id in self.managed.keys() {
            self.pending_release.insert(id.clone());
        }
        let ids: Vec<String> = self.pending_release.iter().cloned().collect();
        for id in ids {
            self.attempt_release(&id);
        }
        self.recovery_pending = !self.pending_release.is_empty() || self.journal_error.is_some();
    }

    fn attempt_release(&mut self, id: &str) {
        let Some(orig) = self.managed.get(id).cloned() else {
            self.pending_release.remove(id);
            self.recovery_pending = !self.pending_release.is_empty() || self.journal_error.is_some();
            return;
        };

        let snap = self.hardware.snapshot();
        if snap.unsafe_state {
            if orig.mode == 1 {
                if let Err(e) = self.hardware.write_control(id, 255, 1) {
                    self.last_error = Some(e.0);
                }
                self.recovery_pending =
                    !self.pending_release.is_empty() || self.journal_error.is_some();
                return;
            } else if orig.mode == 0 {
                if let Err(e) = self.hardware.write_control(id, orig.duty, 0) {
                    self.last_error = Some(e.0);
                    self.recovery_pending =
                        !self.pending_release.is_empty() || self.journal_error.is_some();
                    return;
                }
            } else if let Err(e) = self.hardware.write_control(id, orig.duty, orig.mode) {
                self.last_error = Some(e.0);
                self.recovery_pending =
                    !self.pending_release.is_empty() || self.journal_error.is_some();
                return;
            }
        } else {
            let duty = if orig.mode == 1 {
                orig.duty.max(self.minimum_duty(id))
            } else {
                orig.duty
            };
            if let Err(e) = self.hardware.write_control(id, duty, orig.mode) {
                self.last_error = Some(e.0);
                self.recovery_pending =
                    !self.pending_release.is_empty() || self.journal_error.is_some();
                return;
            }
        }

        let proposed: Vec<SavedControl> = self
            .managed
            .values()
            .filter(|v| v.id != id)
            .cloned()
            .collect();
        if self.save_journal(&proposed).is_err() {
            self.last_error = Some("Journal save failed during release".into());
            self.recovery_pending =
                !self.pending_release.is_empty() || self.journal_error.is_some();
            return;
        }

        self.managed.remove(id);
        self.pending_release.remove(id);
        if self.pending_release.is_empty() {
            self.last_error = None;
        }
        self.recovery_pending = !self.pending_release.is_empty() || self.journal_error.is_some();
    }

    pub fn tick(&mut self) -> Snapshot {
        let mut snap = self.hardware.snapshot();
        let mut changed = false;
        if snap.unsafe_state {
            let managed_ids: Vec<String> = self.managed.keys().cloned().collect();
            for id in managed_ids {
                if let Err(e) = self.hardware.write_control(&id, 255, 1) {
                    self.last_error = Some(e.0);
                } else {
                    changed = true;
                }
            }
        }

        let pending_ids: Vec<String> = self.pending_release.iter().cloned().collect();
        if !pending_ids.is_empty() {
            for id in pending_ids {
                self.attempt_release(&id);
            }
            changed = true;
        }
        if changed {
            snap = self.hardware.snapshot();
        }
        for c in &mut snap.controls {
            c.min_percent = Some(self.minimum_percent(&c.id));
        }
        self.recovery_pending = !self.pending_release.is_empty() || self.journal_error.is_some();
        snap
    }
}
