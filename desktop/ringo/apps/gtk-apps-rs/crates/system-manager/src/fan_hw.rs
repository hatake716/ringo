//! Read-only hwmon snapshot matching `fan-studio-daemon` across diverse hardware.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::sha256::sha256_hex_prefix;

fn sha256_short(s: &str) -> String {
    sha256_hex_prefix(s, 8)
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
        Some(0) => "全速".to_string(),
        Some(1) => "手動".to_string(),
        Some(2) if is_nuvoton_chip(chip_name) => "Thermal Cruise".to_string(),
        Some(3) if is_nuvoton_chip(chip_name) => "Fan Speed Cruise".to_string(),
        Some(4) if is_nuvoton_chip(chip_name) => "Smart Fan III".to_string(),
        Some(5) if is_nuvoton_chip(chip_name) => "Smart Fan IV".to_string(),
        Some(2) => "自動制御".to_string(),
        Some(m) if m >= 3 => format!("自動制御 ({m})"),
        _ => "不明".to_string(),
    }
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn safe_read_int(path: &Path, min_val: i64, max_val: i64) -> Option<i64> {
    let text = fs::read_to_string(path).ok()?;
    let val: i64 = text.trim().parse().ok()?;
    (min_val..=max_val).contains(&val).then_some(val)
}

fn safe_read_float(path: &Path, min_val: f64, max_val: f64) -> Option<f64> {
    let text = fs::read_to_string(path).ok()?;
    let raw: f64 = text.trim().parse().ok()?;
    let val = raw / 1000.0;
    (val.is_finite() && (min_val..=max_val).contains(&val)).then_some(val)
}

fn is_owner_writable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o200) != 0)
        .unwrap_or(false)
}

fn is_hwmon_name(name: &str) -> bool {
    name.strip_prefix("hwmon")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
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

pub fn hardware_snapshot(sysfs: &Path) -> Value {
    let mut chips = Vec::new();
    let mut fans = Vec::new();
    let mut controls = Vec::new();
    let mut temperatures = Vec::new();
    let mut cpu_c: Option<f64> = None;
    let mut cpu_name: Option<String> = None;
    let mut cpu_crit: Option<f64> = None;
    let mut gpu_hot = false;

    let mut resolved_hwmons: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(read_dir) = fs::read_dir(sysfs) {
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
            let Ok(chip_raw) = fs::read_to_string(resolved.join("name")) else {
                continue;
            };
            let chip_name = chip_raw.trim().to_string();
            if !chip_name.is_empty() {
                resolved_hwmons.push((chip_name, resolved));
            }
        }
    }

    // Pass 1: CPU temperature (Tier 1a AMD -> Tier 1b Intel -> Tier 1c SoC -> Tier 2 Board/EC -> Tier 3 thermal_zone)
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
        if let Some((t, name)) = thermal_zone_cpu_temp(sysfs) {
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
                temperatures.push(json!({
                    "id": "cpu",
                    "name": cpu_name.as_deref().unwrap_or("CPU Tctl"),
                    "c": t,
                }));
                cpu_emitted = true;
            }
        } else if chip_name == "amdgpu" {
            let chans = temp_channels(resolved);
            let edge = read_labeled_temp_and_crit(&chans, &["edge"], 0.0, 150.0)
                .or_else(|| safe_read_float(&resolved.join("temp1_input"), 0.0, 150.0).map(|v| (v, None)));
            let junction = read_labeled_temp_and_crit(&chans, &["junction", "hotspot"], 0.0, 150.0)
                .or_else(|| safe_read_float(&resolved.join("temp2_input"), 0.0, 150.0).map(|v| (v, None)));
            if let Some((v, _)) = edge {
                temperatures.push(json!({
                    "id": format!("gpu-{short_hash}-edge"),
                    "name": format!("GPU {dev_name} edge"),
                    "c": v,
                }));
                if v >= 85.0 {
                    gpu_hot = true;
                }
            }
            if let Some((v, _)) = junction {
                temperatures.push(json!({
                    "id": format!("gpu-{short_hash}-junction"),
                    "name": format!("GPU {dev_name} junction"),
                    "c": v,
                }));
                if v >= 100.0 {
                    gpu_hot = true;
                }
            }
        } else if matches!(chip_name.as_str(), "radeon" | "nouveau" | "i915" | "xe") {
            let chans = temp_channels(resolved);
            if let Some((v, _)) = read_labeled_temp_and_crit(&chans, &["edge", "pkg", "gpu", "gt", "core"], 0.0, 150.0)
                .or_else(|| read_first_temp_and_crit(&chans, 0.0, 150.0))
            {
                temperatures.push(json!({
                    "id": format!("gpu-{short_hash}-edge"),
                    "name": format!("GPU {dev_name} ({chip_name})"),
                    "c": v,
                }));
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
                temperatures.push(json!({
                    "id": format!("nvme-{short_hash}-temp1"),
                    "name": format!("NVMe {nvme_dev}"),
                    "c": v,
                }));
            }
        }

        if is_gpu_driver(chip_name) {
            continue;
        }
        if sysfs == Path::new("/sys/class/hwmon") && !resolved.starts_with("/sys/devices/") {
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
            chip_controls.push(json!({
                "id": format!("{chip_id}-pwm{n}"),
                "chip": chip_id,
                "channel": n,
                "name": cname,
                "duty": duty,
                "percent": percent,
                "mode": mode,
                "mode_name": mode_name_for_chip(chip_name, mode),
            }));
        }

        if !chip_controls.is_empty() {
            chips.push(json!({
                "id": chip_id,
                "name": chip_name,
                "device": resolved.to_string_lossy().into_owned(),
            }));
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
            fans.push(json!({
                "id": format!("{chip_id}-fan{n}"),
                "chip": chip_id,
                "channel": n,
                "name": fname,
                "rpm": rpm,
            }));
        }

        // Expose safe labeled motherboard/cooling temperatures (non-CPU, non-GPU, non-NVMe)
        if !fan_nums.is_empty() || chips.iter().any(|c| c["id"].as_str() == Some(chip_id.as_str())) {
            for (n, p, lbl, _) in temp_channels(resolved) {
                if !is_safe_board_temp_label(&lbl) {
                    continue;
                }
                if let Some(v) = safe_read_float(&p, 5.0, 105.0) {
                    temperatures.push(json!({
                        "id": format!("{chip_id}-temp{n}"),
                        "name": format!("{chip_name} {lbl}"),
                        "c": v,
                    }));
                }
            }
        }
    }

    if !cpu_emitted {
        if let Some(t) = cpu_c {
            temperatures.push(json!({
                "id": "cpu",
                "name": cpu_name.as_deref().unwrap_or("CPU"),
                "c": t,
            }));
        }
    }

    let cpu_limit = cpu_crit
        .filter(|&c| (85.0..=115.0).contains(&c))
        .map(|c| (c - 10.0).clamp(80.0, 95.0))
        .unwrap_or(80.0);

    let (unsafe_state, reason) = match cpu_c {
        None => (true, "CPU温度を取得できません".to_string()),
        Some(c) if c >= cpu_limit => (true, format!("CPUが{cpu_limit:.0}°C以上です")),
        _ if gpu_hot => (true, "GPUが高温です".to_string()),
        _ => (false, String::new()),
    };

    json!({
        "chips": chips,
        "fans": fans,
        "controls": controls,
        "temperatures": temperatures,
        "cpu_c": cpu_c,
        "unsafe": unsafe_state,
        "reason": reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("fan-hw-{}-{n}", std::process::id()));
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
    fn supports_intel_coretemp_and_non_nuvoton_it87_controllers() {
        let tmp = TempDir::new();
        let hwmon_dir = tmp.0.join("class/hwmon");
        let coretemp = hwmon_dir.join("hwmon0");
        let it87 = hwmon_dir.join("hwmon1");
        fs::create_dir_all(&coretemp).unwrap();
        fs::create_dir_all(&it87).unwrap();

        fs::write(coretemp.join("name"), "coretemp").unwrap();
        fs::write(coretemp.join("temp1_label"), "Package id 0").unwrap();
        fs::write(coretemp.join("temp1_input"), "52000").unwrap();
        fs::write(coretemp.join("temp1_crit"), "100000").unwrap();

        fs::write(it87.join("name"), "it8688").unwrap();
        fs::write(it87.join("fan1_input"), "1200").unwrap();
        fs::write(it87.join("fan9_input"), "900").unwrap();
        fs::write(it87.join("pwm1"), "128").unwrap();
        fs::write(it87.join("pwm1_enable"), "2").unwrap();
        fs::write(it87.join("pwm9"), "200").unwrap();
        fs::write(it87.join("pwm9_enable"), "1").unwrap();

        let snap = hardware_snapshot(&hwmon_dir);
        assert_eq!(snap["cpu_c"].as_f64(), Some(52.0));
        assert_eq!(snap["unsafe"].as_bool(), Some(false));
        assert_eq!(snap["chips"].as_array().unwrap().len(), 1);
        assert_eq!(snap["chips"][0]["name"].as_str(), Some("it8688"));
        assert_eq!(snap["controls"].as_array().unwrap().len(), 2);
        assert_eq!(snap["controls"][0]["mode_name"].as_str(), Some("自動制御"));
        assert_eq!(snap["controls"][1]["channel"].as_u64(), Some(9));
        assert_eq!(snap["fans"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn skips_readonly_pwm_and_gpu_pwm_while_keeping_fan_rpm() {
        let tmp = TempDir::new();
        let hwmon_dir = tmp.0.join("class/hwmon");
        let laptop = hwmon_dir.join("hwmon0");
        let gpu = hwmon_dir.join("hwmon1");
        let tz = tmp.0.join("class/thermal/thermal_zone0");
        fs::create_dir_all(&laptop).unwrap();
        fs::create_dir_all(&gpu).unwrap();
        fs::create_dir_all(&tz).unwrap();

        fs::write(tz.join("type"), "x86_pkg_temp").unwrap();
        fs::write(tz.join("temp"), "45000").unwrap();

        fs::write(laptop.join("name"), "dell_smm").unwrap();
        fs::write(laptop.join("fan1_input"), "2400").unwrap();
        let pwm = laptop.join("pwm1");
        let en = laptop.join("pwm1_enable");
        fs::write(&pwm, "100").unwrap();
        fs::write(&en, "2").unwrap();
        fs::set_permissions(&pwm, fs::Permissions::from_mode(0o444)).unwrap();

        fs::write(gpu.join("name"), "amdgpu").unwrap();
        fs::write(gpu.join("temp1_input"), "40000").unwrap();
        fs::write(gpu.join("pwm1"), "120").unwrap();
        fs::write(gpu.join("pwm1_enable"), "2").unwrap();

        let snap = hardware_snapshot(&hwmon_dir);
        assert_eq!(snap["cpu_c"].as_f64(), Some(45.0));
        assert_eq!(snap["unsafe"].as_bool(), Some(false));
        assert_eq!(snap["chips"].as_array().unwrap().len(), 0);
        assert_eq!(snap["controls"].as_array().unwrap().len(), 0);
        assert_eq!(snap["fans"].as_array().unwrap().len(), 1);
        assert_eq!(snap["fans"][0]["rpm"].as_i64(), Some(2400));
    }
}
