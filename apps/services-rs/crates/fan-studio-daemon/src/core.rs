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
        let mut gpu_hot = false;

        let Ok(read_dir) = fs::read_dir(&self.sysfs) else {
            return Snapshot {
                chips,
                fans,
                controls,
                temperatures,
                cpu_c: None,
                unsafe_state: true,
                reason: "CPU温度を取得できません".into(),
            };
        };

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

            if chip_name == "k10temp" {
                if let Some(t) = safe_read_float(&resolved.join("temp1_input"), 0.0, 125.0) {
                    if cpu_c.is_none() {
                        cpu_c = Some(t);
                    }
                    temperatures.push(TempInfo {
                        id: "cpu".into(),
                        name: "CPU Tctl".into(),
                        c: t,
                    });
                }
            } else if chip_name == "amdgpu" {
                let edge_val = safe_read_float(&resolved.join("temp1_input"), 0.0, 150.0);
                let junction_val = safe_read_float(&resolved.join("temp2_input"), 0.0, 150.0);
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
            }

            if is_board_name(&chip_name) {
                if self.sysfs == Path::new("/sys/class/hwmon")
                    && !resolved.starts_with("/sys/devices/platform")
                {
                    continue;
                }
                let parent_str = resolved
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let chip_id = format!("{chip_name}-{}", sha256_short(&parent_str));
                chips.push(ChipInfo {
                    id: chip_id.clone(),
                    name: chip_name.clone(),
                    device: resolved.to_string_lossy().into_owned(),
                });

                for n in 1u32..=7 {
                    let fan_input = resolved.join(format!("fan{n}_input"));
                    if fan_input.exists() {
                        let rpm = safe_read_int(&fan_input, 0, 100_000);
                        fans.push(FanInfo {
                            id: format!("{chip_id}-fan{n}"),
                            chip: chip_id.clone(),
                            channel: n,
                            name: format!("回転数入力 fan{n}"),
                            rpm,
                        });
                    }
                }

                for n in 1u32..=7 {
                    let pwm_path = resolved.join(format!("pwm{n}"));
                    let enable_path = resolved.join(format!("pwm{n}_enable"));
                    if pwm_path.exists() && enable_path.exists() {
                        let duty = safe_read_int(&pwm_path, 0, 255);
                        let mode = safe_read_int(&enable_path, 0, 5);
                        let percent = duty.map(|d| ((d as f64 / 255.0 * 1000.0).round()) / 10.0);
                        controls.push(ControlInfo {
                            id: format!("{chip_id}-pwm{n}"),
                            chip: chip_id.clone(),
                            channel: n,
                            name: format!("制御出力 pwm{n}"),
                            duty,
                            percent,
                            mode,
                            mode_name: mode_name(mode).into(),
                            min_percent: None,
                        });
                    }
                }
            }
        }

        let (unsafe_state, reason) = match cpu_c {
            None => (true, "CPU温度を取得できません".into()),
            Some(c) if c >= 80.0 => (true, "CPUが80°C以上です".into()),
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
        let mode = safe_read_int(&enable_path, 0, 5)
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
        if !(0..=5).contains(&mode) {
            return Err(FanError("Mode out of range 0..5".into()));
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
                let current_mode = safe_read_int(&enable_path, 0, 5).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Unable to read current fan mode",
                    )
                })?;
                if current_mode == 1 {
                    fs::write(&pwm_path, duty.to_string())?;
                } else {
                    fs::write(&enable_path, "1")?;
                    fs::write(&pwm_path, "255")?;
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
                    .filter(|m| (0..=5).contains(m))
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
