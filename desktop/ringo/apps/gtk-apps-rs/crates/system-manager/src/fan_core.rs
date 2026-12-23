//! Fan Studio curve validation, presets & profile persistence.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use crate::fan_hw::hardware_snapshot;

pub const PRESET_NAMES: &[&str] = &["標準", "静音", "冷却優先"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurveConfig {
    #[serde(rename = "type")]
    pub kind: String,
    pub sources: Vec<String>,
    pub mix: String,
    pub points: Vec<[f64; 2]>,
    pub hysteresis: f64,
    pub rise_delay: f64,
    pub fall_delay: f64,
    pub step_up: f64,
    pub step_down: f64,
    pub max_percent: f64,
}

impl CurveConfig {
    pub fn to_value(&self) -> Value {
        json!({
            "type": self.kind,
            "sources": self.sources,
            "mix": self.mix,
            "points": self.points,
            "max_percent": self.max_percent,
            "hysteresis": self.hysteresis,
            "rise_delay": self.rise_delay,
            "fall_delay": self.fall_delay,
            "step_up": self.step_up,
            "step_down": self.step_down,
        })
    }
}

pub fn preset_config(name: &str) -> Option<CurveConfig> {
    match name {
        "静音" => Some(CurveConfig {
            kind: "graph".into(),
            sources: vec!["cpu".into()],
            mix: "max".into(),
            points: vec![[30.0, 50.0], [55.0, 50.0], [65.0, 65.0], [75.0, 100.0]],
            hysteresis: 3.0,
            rise_delay: 2.0,
            fall_delay: 8.0,
            step_up: 25.0,
            step_down: 4.0,
            max_percent: 100.0,
        }),
        "標準" => Some(CurveConfig {
            kind: "graph".into(),
            sources: vec!["cpu".into()],
            mix: "max".into(),
            points: vec![[30.0, 50.0], [50.0, 55.0], [65.0, 75.0], [75.0, 100.0]],
            hysteresis: 2.0,
            rise_delay: 2.0,
            fall_delay: 5.0,
            step_up: 25.0,
            step_down: 8.0,
            max_percent: 100.0,
        }),
        "冷却優先" => Some(CurveConfig {
            kind: "graph".into(),
            sources: vec!["cpu".into()],
            mix: "max".into(),
            points: vec![[30.0, 60.0], [45.0, 70.0], [60.0, 85.0], [70.0, 100.0]],
            hysteresis: 1.0,
            rise_delay: 0.0,
            fall_delay: 3.0,
            step_up: 50.0,
            step_down: 12.0,
            max_percent: 100.0,
        }),
        _ => None,
    }
}

fn check_finite_num(val: &Value, err_msg: &str) -> Result<f64, String> {
    if val.is_boolean() {
        return Err(err_msg.into());
    }
    let Some(f) = val.as_f64() else {
        return Err(err_msg.into());
    };
    if !f.is_finite() {
        return Err(err_msg.into());
    }
    Ok(f)
}

pub fn validate_config(cfg: &Value, minimum_percent: i64) -> Result<CurveConfig, String> {
    if !(30..=100).contains(&minimum_percent) {
        return Err("invalid minimum percent".into());
    }
    let Some(obj) = cfg.as_object() else {
        return Err("config must be dict".into());
    };
    for req in ["type", "sources", "points"] {
        if !obj.contains_key(req) {
            return Err("missing required keys".into());
        }
    }
    for k in obj.keys() {
        if !matches!(
            k.as_str(),
            "type"
                | "sources"
                | "mix"
                | "points"
                | "hysteresis"
                | "rise_delay"
                | "fall_delay"
                | "step_up"
                | "step_down"
                | "max_percent"
        ) {
            return Err("unknown key".into());
        }
    }

    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| matches!(*t, "linear" | "graph"))
        .ok_or_else(|| "type must be linear|graph".to_string())?
        .to_string();

    let sources_arr = obj
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| "sources list 1..8".to_string())?;
    if !(1..=8).contains(&sources_arr.len()) {
        return Err("sources list 1..8".into());
    }
    let mut seen = HashSet::new();
    let mut sources = Vec::with_capacity(sources_arr.len());
    for s in sources_arr {
        let Some(ss) = s.as_str() else {
            return Err("source string invalid".into());
        };
        if ss.trim().is_empty() || ss.len() > 128 || !seen.insert(ss) {
            return Err("source invalid".into());
        }
        sources.push(ss.to_string());
    }

    let max_percent = match obj.get("max_percent") {
        Some(v) => check_finite_num(v, "max_percent")?,
        None => 100.0,
    };
    if !((minimum_percent as f64)..=100.0).contains(&max_percent) {
        return Err(format!("Maximum output must be {minimum_percent}..100%"));
    }

    let points_arr = obj
        .get("points")
        .and_then(Value::as_array)
        .ok_or_else(|| "points list".to_string())?;
    if kind == "linear" && points_arr.len() != 2 {
        return Err("linear needs 2 points".into());
    }
    if kind == "graph" && !(2..=16).contains(&points_arr.len()) {
        return Err("graph needs 2..16 points".into());
    }

    let mut prev_t = -1.0f64;
    let mut prev_d = -1.0f64;
    let mut points = Vec::with_capacity(points_arr.len());
    for p in points_arr {
        let Some(pair) = p.as_array() else {
            return Err("point pair".into());
        };
        if pair.len() != 2 || pair[0].is_boolean() || pair[1].is_boolean() {
            return Err("point pair".into());
        }
        let tc = pair[0].as_f64().ok_or_else(|| "numeric".to_string())?;
        let dc = pair[1].as_f64().ok_or_else(|| "numeric".to_string())?;
        if !tc.is_finite() || !dc.is_finite() || !(0.0..=125.0).contains(&tc) {
            return Err("point range".into());
        }
        if !((minimum_percent as f64)..=max_percent).contains(&dc) {
            return Err(format!("Curve output must be {minimum_percent}..{max_percent}%"));
        }
        if tc <= prev_t || dc < prev_d {
            return Err("curve not monotonic".into());
        }
        prev_t = tc;
        prev_d = dc;
        points.push([tc, dc]);
    }
    if (points[0][1].ceil() as i64) > (max_percent.floor() as i64) {
        return Err("infeasible curve bounds".into());
    }

    let mix = match obj.get("mix") {
        Some(v) => v
            .as_str()
            .filter(|m| matches!(*m, "max" | "min" | "avg"))
            .ok_or_else(|| "mix".to_string())?
            .to_string(),
        None => "max".into(),
    };
    let hysteresis = match obj.get("hysteresis") {
        Some(v) => check_finite_num(v, "hysteresis")?,
        None => 2.0,
    };
    if !(0.0..=10.0).contains(&hysteresis) {
        return Err("hysteresis range".into());
    }
    let rise_delay = match obj.get("rise_delay") {
        Some(v) => check_finite_num(v, "rise_delay")?,
        None => 2.0,
    };
    if !(0.0..=30.0).contains(&rise_delay) {
        return Err("rise_delay range".into());
    }
    let fall_delay = match obj.get("fall_delay") {
        Some(v) => check_finite_num(v, "fall_delay")?,
        None => 5.0,
    };
    if !(0.0..=30.0).contains(&fall_delay) {
        return Err("fall_delay range".into());
    }
    let step_up = match obj.get("step_up") {
        Some(v) => check_finite_num(v, "step_up")?,
        None => 25.0,
    };
    if !(0.1..=100.0).contains(&step_up) {
        return Err("step_up range".into());
    }
    let step_down = match obj.get("step_down") {
        Some(v) => check_finite_num(v, "step_down")?,
        None => 8.0,
    };
    if !(0.1..=100.0).contains(&step_down) {
        return Err("step_down range".into());
    }

    Ok(CurveConfig {
        kind,
        sources,
        mix,
        points,
        hysteresis,
        rise_delay,
        fall_delay,
        step_up,
        step_down,
        max_percent,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub mode: String,
    pub percent: i64,
    pub config: Value,
}

impl Draft {
    pub fn default_with_preset(preset_name: &str) -> Self {
        let cfg = preset_config(preset_name)
            .or_else(|| preset_config("標準"))
            .unwrap()
            .to_value();
        Self {
            mode: "original".into(),
            percent: 60,
            config: cfg,
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "mode": self.mode,
            "percent": self.percent,
            "config": self.config,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlMetadata {
    pub alias: String,
    pub pairing: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileFileData {
    pub version: i64,
    pub profiles: BTreeMap<String, BTreeMap<String, Draft>>,
    pub metadata: BTreeMap<String, ControlMetadata>,
}

impl Default for ProfileFileData {
    fn default() -> Self {
        Self {
            version: 1,
            profiles: BTreeMap::new(),
            metadata: BTreeMap::new(),
        }
    }
}

fn check_no_control_chars(s: &str, what: &str) -> Result<(), String> {
    if s.chars().any(|c| (c as u32) < 32 || (c as u32) == 127) {
        return Err(format!("{what} contains control chars"));
    }
    Ok(())
}

fn validate_draft_value(v: &Value) -> Result<Draft, String> {
    let Some(obj) = v.as_object() else {
        return Err("draft must be dict".into());
    };
    if obj.len() != 3 || !obj.contains_key("mode") || !obj.contains_key("percent") || !obj.contains_key("config") {
        return Err("draft keys must be mode, percent, config".into());
    }
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "original" | "fixed" | "curve"))
        .ok_or_else(|| "mode must be original, fixed, curve".to_string())?
        .to_string();
    let p_val = obj.get("percent").unwrap();
    if p_val.is_boolean() {
        return Err("percent must be int".into());
    }
    let Some(percent) = p_val.as_i64() else {
        return Err("percent must be int".into());
    };
    if !(30..=100).contains(&percent) {
        return Err("percent must be 30..100".into());
    }
    let canonical = validate_config(obj.get("config").unwrap(), 30)?;
    Ok(Draft {
        mode,
        percent,
        config: canonical.to_value(),
    })
}

fn validate_profile_value(v: &Value) -> Result<BTreeMap<String, Draft>, String> {
    let Some(obj) = v.as_object() else {
        return Err("profile must be a dict".into());
    };
    if obj.len() != 1 || !obj.contains_key("assignments") {
        return Err("profile must have exact key 'assignments'".into());
    }
    let Some(assigns) = obj.get("assignments").and_then(Value::as_object) else {
        return Err("assignments must be a dict".into());
    };
    if assigns.len() > 64 {
        return Err("assignments max 64".into());
    }
    let mut out = BTreeMap::new();
    for (cid, d_val) in assigns {
        if cid.is_empty() || cid.len() > 200 {
            return Err("cid length 1..200".into());
        }
        check_no_control_chars(cid, "cid")?;
        out.insert(cid.clone(), validate_draft_value(d_val)?);
    }
    Ok(out)
}

pub fn validate_profile_data(v: &Value) -> Result<ProfileFileData, String> {
    let Some(obj) = v.as_object() else {
        return Err("data must be a dict".into());
    };
    if obj.len() != 3 || !obj.contains_key("version") || !obj.contains_key("profiles") || !obj.contains_key("metadata") {
        return Err("data must have exact keys version, profiles, metadata".into());
    }
    let ver = obj.get("version").unwrap();
    if ver.is_boolean() || ver.as_i64() != Some(1) {
        return Err("version must be int 1".into());
    }
    let Some(profs_obj) = obj.get("profiles").and_then(Value::as_object) else {
        return Err("profiles must be a dict".into());
    };
    if profs_obj.len() > 40 {
        return Err("profiles len <= 40".into());
    }
    let mut profiles = BTreeMap::new();
    for (name, p_val) in profs_obj {
        if name.is_empty() || name.len() > 40 {
            return Err("name length 1..40".into());
        }
        check_no_control_chars(name, "name")?;
        profiles.insert(name.clone(), validate_profile_value(p_val)?);
    }

    let Some(meta_obj) = obj.get("metadata").and_then(Value::as_object) else {
        return Err("metadata must be dict".into());
    };
    if meta_obj.len() > 64 {
        return Err("metadata max 64".into());
    }
    let mut metadata = BTreeMap::new();
    for (cid, m_val) in meta_obj {
        if cid.is_empty() || cid.len() > 200 {
            return Err("controlID must be str 1..200".into());
        }
        check_no_control_chars(cid, "controlID")?;
        let Some(entry) = m_val.as_object() else {
            return Err("metadata entry must be dict".into());
        };
        if entry.len() != 2 || !entry.contains_key("alias") || !entry.contains_key("pairing") {
            return Err("metadata entry keys must be alias, pairing".into());
        }
        let Some(alias) = entry.get("alias").and_then(Value::as_str) else {
            return Err("alias must be str".into());
        };
        if alias.len() > 80 {
            return Err("alias str <=80".into());
        }
        check_no_control_chars(alias, "alias")?;
        let p_val = entry.get("pairing").unwrap();
        let pairing = if p_val.is_null() {
            None
        } else {
            let Some(ps) = p_val.as_str() else {
                return Err("pairing must be str or null".into());
            };
            if ps.is_empty() || ps.len() > 200 {
                return Err("pairing str 1..200".into());
            }
            check_no_control_chars(ps, "pairing")?;
            Some(ps.to_string())
        };
        metadata.insert(
            cid.clone(),
            ControlMetadata {
                alias: alias.to_string(),
                pairing,
            },
        );
    }

    Ok(ProfileFileData {
        version: 1,
        profiles,
        metadata,
    })
}

impl ProfileFileData {
    pub fn to_value(&self) -> Value {
        let mut profs = serde_json::Map::new();
        for (name, assigns) in &self.profiles {
            let mut a_map = serde_json::Map::new();
            for (cid, d) in assigns {
                a_map.insert(cid.clone(), d.to_value());
            }
            profs.insert(name.clone(), json!({ "assignments": a_map }));
        }
        let mut meta = serde_json::Map::new();
        for (cid, m) in &self.metadata {
            meta.insert(cid.clone(), json!({ "alias": m.alias, "pairing": m.pairing }));
        }
        json!({
            "version": 1,
            "profiles": profs,
            "metadata": meta,
        })
    }
}

pub struct ProfileStore {
    pub path: PathBuf,
    pub error: Option<String>,
    blocked: bool,
}

impl ProfileStore {
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| glib::home_dir().join(".config"));
        base.join("fan-studio").join("profiles.json")
    }

    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path: path.unwrap_or_else(Self::default_path),
            error: None,
            blocked: false,
        }
    }

    pub fn load(&mut self) -> ProfileFileData {
        let raw = match fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.blocked = false;
                self.error = None;
                return ProfileFileData::default();
            }
            Err(e) => {
                self.blocked = true;
                self.error = Some(e.to_string());
                return ProfileFileData::default();
            }
        };
        if raw.len() > 262_144 {
            self.blocked = true;
            self.error = Some("file oversize".into());
            return ProfileFileData::default();
        }
        let Ok(text) = std::str::from_utf8(&raw) else {
            self.blocked = true;
            self.error = Some("invalid utf-8".into());
            return ProfileFileData::default();
        };
        let parsed: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                self.blocked = true;
                self.error = Some(e.to_string());
                return ProfileFileData::default();
            }
        };
        match validate_profile_data(&parsed) {
            Ok(data) => {
                self.blocked = false;
                self.error = None;
                data
            }
            Err(e) => {
                self.blocked = true;
                self.error = Some(e);
                ProfileFileData::default()
            }
        }
    }

    pub fn save(&mut self, data: &ProfileFileData) -> Result<(), String> {
        self.save_with_replace(data, &|from, to| fs::rename(from, to))
    }

    pub fn save_with_replace(
        &mut self,
        data: &ProfileFileData,
        replace_fn: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> Result<(), String> {
        if self.blocked {
            return Err("設定ファイルを修復してから再読み込みしてください".into());
        }
        let val = data.to_value();
        let validated = validate_profile_data(&val)?;
        let raw = serde_json::to_vec_pretty(&validated.to_value()).map_err(|e| e.to_string())?;
        if raw.len() > 262_144 {
            return Err("data oversize".into());
        }
        let Some(parent) = self.path.parent() else {
            return Err("invalid path".into());
        };
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| e.to_string())?;
        let tmp = parent.join(format!(".profiles-tmp-{}", std::process::id()));
        {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| e.to_string())?;
            f.write_all(&raw).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        if let Err(e) = replace_fn(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            self.error = Some(e.to_string());
            return Err(e.to_string());
        }
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        self.error = None;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct StartupProfile {
    pub name: Option<String>,
    assignments: Option<BTreeMap<String, Draft>>,
    consumed: bool,
}

impl StartupProfile {
    pub fn from_data(
        data: &ProfileFileData,
        name: Option<&str>,
        smoke_test: bool,
    ) -> Result<Self, String> {
        if smoke_test || name.is_none() {
            return Ok(Self {
                name: None,
                assignments: None,
                consumed: false,
            });
        }
        let pname = name.unwrap();
        let assigns = data
            .profiles
            .get(pname)
            .ok_or_else(|| "profile name not found".to_string())?;
        if assigns.is_empty() {
            return Err("empty profile assignments".into());
        }
        Ok(Self {
            name: Some(pname.to_string()),
            assignments: Some(assigns.clone()),
            consumed: false,
        })
    }

    pub fn consume(&mut self, connected: bool, controls: &[Value]) -> Option<BTreeMap<String, Draft>> {
        if self.consumed || !connected {
            return None;
        }
        let assigns = self.assignments.as_ref()?;
        let ids: HashSet<&str> = controls
            .iter()
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .collect();
        if assigns.keys().any(|cid| !ids.contains(cid.as_str())) {
            return None;
        }
        self.consumed = true;
        Some(assigns.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("fan-prof-{}-{n}", std::process::id()));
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

    fn sample_data() -> ProfileFileData {
        let mut data = ProfileFileData::default();
        let mut assigns = BTreeMap::new();
        assigns.insert("pwm-1".into(), Draft::default_with_preset("標準"));
        assigns.get_mut("pwm-1").unwrap().mode = "curve".into();
        data.profiles.insert("日常".into(), assigns);
        data.metadata.insert(
            "pwm-1".into(),
            ControlMetadata {
                alias: "ケース".into(),
                pairing: Some("fan-3".into()),
            },
        );
        data
    }

    #[test]
    fn roundtrip_and_permissions() {
        let tmp = TempDir::new();
        let path = tmp.0.join("config/profiles.json");
        let mut store = ProfileStore::new(Some(path.clone()));
        assert_eq!(store.load(), ProfileFileData::default());
        assert!(!path.exists());

        let s = sample_data();
        store.save(&s).unwrap();
        let loaded = ProfileStore::new(Some(path.clone())).load();
        assert_eq!(loaded, s);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn invalid_corrupt_and_write_failure_preserve_file() {
        let tmp = TempDir::new();
        let path = tmp.0.join("profiles.json");
        let mut store = ProfileStore::new(Some(path.clone()));
        let mut s = sample_data();
        store.save(&s).unwrap();
        let orig = fs::read(&path).unwrap();

        s.metadata.get_mut("pwm-1").unwrap().alias = "a".repeat(81);
        assert!(store.save(&s).is_err());
        assert_eq!(fs::read(&path).unwrap(), orig);

        let err = store
            .save_with_replace(&sample_data(), &|_, _| Err(std::io::Error::other("disk unavailable")))
            .unwrap_err();
        assert!(err.contains("disk unavailable"));
        assert_eq!(fs::read(&path).unwrap(), orig);

        fs::write(&path, b"{ broken profile").unwrap();
        let mut corrupt_store = ProfileStore::new(Some(path.clone()));
        assert_eq!(corrupt_store.load(), ProfileFileData::default());
        assert!(corrupt_store.error.is_some());
        assert!(corrupt_store.save(&sample_data()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{ broken profile");
    }
}
