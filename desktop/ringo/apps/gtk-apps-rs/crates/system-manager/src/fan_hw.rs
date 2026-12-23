//! Read-only hwmon snapshot matching `fan-studio/core.py` & `fan-studio-daemon`.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::sha256::sha256_hex_prefix;

fn sha256_short(s: &str) -> String {
    sha256_hex_prefix(s, 8)
}

fn is_board_name(name: &str) -> bool {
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

fn mode_name(mode: Option<i64>) -> &'static str {
    match mode {
        Some(0) => "全速",
        Some(1) => "手動",
        Some(2) => "Thermal Cruise",
        Some(3) => "Fan Speed Cruise",
        Some(4) => "Smart Fan III",
        Some(5) => "Smart Fan IV",
        _ => "不明",
    }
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

fn is_hwmon_name(name: &str) -> bool {
    name.strip_prefix("hwmon")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

pub fn hardware_snapshot(sysfs: &Path) -> Value {
    let mut chips = Vec::new();
    let mut fans = Vec::new();
    let mut controls = Vec::new();
    let mut temperatures = Vec::new();
    let mut cpu_c: Option<f64> = None;
    let mut gpu_hot = false;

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

            if chip_name == "k10temp" {
                if let Some(t) = safe_read_float(&resolved.join("temp1_input"), 0.0, 125.0) {
                    if cpu_c.is_none() {
                        cpu_c = Some(t);
                    }
                    temperatures.push(json!({"id": "cpu", "name": "CPU Tctl", "c": t}));
                }
            } else if chip_name == "amdgpu" {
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
                if let Some(v) = safe_read_float(&resolved.join("temp1_input"), 0.0, 150.0) {
                    temperatures.push(json!({
                        "id": format!("gpu-{short_hash}-edge"),
                        "name": format!("GPU {dev_name} edge"),
                        "c": v,
                    }));
                    if v >= 85.0 {
                        gpu_hot = true;
                    }
                }
                if let Some(v) = safe_read_float(&resolved.join("temp2_input"), 0.0, 150.0) {
                    temperatures.push(json!({
                        "id": format!("gpu-{short_hash}-junction"),
                        "name": format!("GPU {dev_name} junction"),
                        "c": v,
                    }));
                    if v >= 100.0 {
                        gpu_hot = true;
                    }
                }
            }

            if is_board_name(&chip_name) {
                if sysfs == Path::new("/sys/class/hwmon")
                    && !resolved.starts_with("/sys/devices/platform")
                {
                    continue;
                }
                let parent_str = resolved
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let chip_id = format!("{chip_name}-{}", sha256_short(&parent_str));
                chips.push(json!({
                    "id": chip_id,
                    "name": chip_name,
                    "device": resolved.to_string_lossy().into_owned(),
                }));
                for n in 1u32..=7 {
                    let fan_input = resolved.join(format!("fan{n}_input"));
                    if fan_input.exists() {
                        let rpm = safe_read_int(&fan_input, 0, 100_000);
                        fans.push(json!({
                            "id": format!("{chip_id}-fan{n}"),
                            "chip": chip_id,
                            "channel": n,
                            "name": format!("回転数入力 fan{n}"),
                            "rpm": rpm,
                        }));
                    }
                }
                for n in 1u32..=7 {
                    let pwm_path = resolved.join(format!("pwm{n}"));
                    let enable_path = resolved.join(format!("pwm{n}_enable"));
                    if pwm_path.exists() && enable_path.exists() {
                        let duty = safe_read_int(&pwm_path, 0, 255);
                        let mode = safe_read_int(&enable_path, 0, 5);
                        let percent = duty.map(|d| ((d as f64 / 255.0 * 1000.0).round()) / 10.0);
                        controls.push(json!({
                            "id": format!("{chip_id}-pwm{n}"),
                            "chip": chip_id,
                            "channel": n,
                            "name": format!("制御出力 pwm{n}"),
                            "duty": duty,
                            "percent": percent,
                            "mode": mode,
                            "mode_name": mode_name(mode),
                        }));
                    }
                }
            }
        }
    }

    let (unsafe_state, reason) = match cpu_c {
        None => (true, "CPU温度を取得できません"),
        Some(c) if c >= 80.0 => (true, "CPUが80°C以上です"),
        _ if gpu_hot => (true, "GPUが高温です"),
        _ => (false, ""),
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
