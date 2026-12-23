use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::core::{Controller, FanError, FanResult};
use crate::engine::{validate_config, CurveConfig, CurveEngine};

#[derive(Debug, Clone)]
pub enum Assignment {
    Fixed { percent: i64 },
    Curve { config: CurveConfig },
}

#[derive(Debug, Clone)]
pub struct BootProfile {
    pub name: String,
    pub assignments: BTreeMap<String, Assignment>,
}

fn has_ctrl_chars(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 32 || (c as u32) == 127)
}

fn validate_metadata(val: &Value) -> FanResult<()> {
    let obj = val
        .as_object()
        .ok_or_else(|| FanError("metadata must be dict".into()))?;
    if obj.len() > 64 {
        return Err(FanError("metadata max 64".into()));
    }
    for (cid, entry) in obj {
        if cid.is_empty() || cid.len() > 200 || has_ctrl_chars(cid) {
            return Err(FanError("controlID must be str 1..200".into()));
        }
        let eobj = entry
            .as_object()
            .ok_or_else(|| FanError("metadata entry must be dict".into()))?;
        if eobj.len() != 2 || !eobj.contains_key("alias") || !eobj.contains_key("pairing") {
            return Err(FanError("metadata entry keys must be alias, pairing".into()));
        }
        let alias = eobj
            .get("alias")
            .and_then(Value::as_str)
            .ok_or_else(|| FanError("alias str <=80".into()))?;
        if alias.chars().count() > 80 || has_ctrl_chars(alias) {
            return Err(FanError("alias str <=80".into()));
        }
        let pairing = eobj.get("pairing").unwrap();
        if !pairing.is_null() {
            let ps = pairing
                .as_str()
                .ok_or_else(|| FanError("pairing str 1..200".into()))?;
            if ps.is_empty() || ps.len() > 200 || has_ctrl_chars(ps) {
                return Err(FanError("pairing str 1..200".into()));
            }
        }
    }
    Ok(())
}

fn validate_draft(draft: &Value) -> FanResult<(String, i64, CurveConfig)> {
    let obj = draft
        .as_object()
        .ok_or_else(|| FanError("draft must be dict".into()))?;
    if obj.len() != 3
        || !obj.contains_key("mode")
        || !obj.contains_key("percent")
        || !obj.contains_key("config")
    {
        return Err(FanError("draft keys must be mode, percent, config".into()));
    }
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "original" | "fixed" | "curve"))
        .ok_or_else(|| FanError("mode must be original, fixed, curve".into()))?
        .to_string();
    let pval = obj.get("percent").unwrap();
    if pval.is_boolean() {
        return Err(FanError("percent must be int".into()));
    }
    let percent = pval
        .as_i64()
        .ok_or_else(|| FanError("percent must be int".into()))?;
    if !(30..=100).contains(&percent) {
        return Err(FanError("percent must be 30..100".into()));
    }
    let cfg = validate_config(obj.get("config").unwrap(), 30)?;
    Ok((mode, percent, cfg))
}

fn validate_profile(profile: &Value) -> FanResult<BTreeMap<String, (String, i64, CurveConfig)>> {
    let obj = profile
        .as_object()
        .ok_or_else(|| FanError("profile must be a dict".into()))?;
    if obj.len() != 1 || !obj.contains_key("assignments") {
        return Err(FanError("profile must have exact key 'assignments'".into()));
    }
    let assigns = obj
        .get("assignments")
        .and_then(Value::as_object)
        .ok_or_else(|| FanError("assignments must be a dict".into()))?;
    if assigns.len() > 64 {
        return Err(FanError("assignments max 64".into()));
    }
    let mut out = BTreeMap::new();
    for (cid, draft) in assigns {
        if cid.is_empty() || cid.len() > 200 || has_ctrl_chars(cid) {
            return Err(FanError("cid length 1..200".into()));
        }
        let validated = validate_draft(draft)?;
        out.insert(cid.clone(), validated);
    }
    Ok(out)
}

pub fn load_boot_profile_from_file(path: &Path, name: &str) -> FanResult<BootProfile> {
    let raw = fs::read(path).map_err(|e| FanError(e.to_string()))?;
    if raw.len() > 262_144 {
        return Err(FanError("file oversize".into()));
    }
    let text = String::from_utf8(raw).map_err(|e| FanError(e.to_string()))?;
    let data: Value = serde_json::from_str(&text).map_err(|e| FanError(e.to_string()))?;
    load_boot_profile(&data, name)
}

pub fn load_boot_profile(data: &Value, name: &str) -> FanResult<BootProfile> {
    let obj = data
        .as_object()
        .ok_or_else(|| FanError("data must be a dict".into()))?;
    if obj.len() != 3
        || !obj.contains_key("version")
        || !obj.contains_key("profiles")
        || !obj.contains_key("metadata")
    {
        return Err(FanError(
            "data must have exact keys version, profiles, metadata".into(),
        ));
    }
    match obj.get("version") {
        Some(v) if !v.is_boolean() && v.as_i64() == Some(1) => {}
        _ => return Err(FanError("version must be int 1".into())),
    }
    validate_metadata(obj.get("metadata").unwrap())?;

    let profiles = obj
        .get("profiles")
        .and_then(Value::as_object)
        .ok_or_else(|| FanError("profiles must be a dict".into()))?;
    if profiles.len() > 40 {
        return Err(FanError("profiles len <= 40".into()));
    }

    // Validate all profiles in file just like ProfileStore.load()
    for (pname, prof) in profiles {
        let len = pname.chars().count();
        if !(1..=40).contains(&len) || has_ctrl_chars(pname) {
            return Err(FanError("name length 1..40".into()));
        }
        validate_profile(prof)?;
    }

    let name_len = name.chars().count();
    if !(1..=40).contains(&name_len) {
        return Err(FanError("Invalid name length".into()));
    }
    if has_ctrl_chars(name) {
        return Err(FanError("Invalid name chars".into()));
    }
    let target = profiles
        .get(name)
        .ok_or_else(|| FanError("Profile not found".into()))?;
    let validated = validate_profile(target)?;
    if validated.is_empty() {
        return Err(FanError("Empty assignments".into()));
    }

    let mut assignments = BTreeMap::new();
    for (cid, (mode, percent, config)) in validated {
        match mode.as_str() {
            "original" => return Err(FanError("Original mode not allowed".into())),
            "fixed" => {
                assignments.insert(cid, Assignment::Fixed { percent });
            }
            "curve" => {
                assignments.insert(cid, Assignment::Curve { config });
            }
            _ => return Err(FanError("Invalid mode".into())),
        }
    }

    Ok(BootProfile {
        name: name.to_string(),
        assignments,
    })
}

pub struct BootProfileManager {
    pub profile: BootProfile,
    pub pending: HashSet<String>,
    pub initialized: bool,
    pub error: Option<String>,
    pub retry_at: f64,
}

impl BootProfileManager {
    pub fn new(profile: BootProfile) -> Self {
        let pending = profile.assignments.keys().cloned().collect();
        Self {
            profile,
            pending,
            initialized: false,
            error: None,
            retry_at: 0.0,
        }
    }

    fn force_safe(&self, controller: &mut Controller, engine: &mut CurveEngine, ids: &HashSet<String>) {
        for cid in ids {
            if controller.managed.contains_key(cid) {
                engine.clear(Some(cid));
                let _ = controller.set_manual(cid, 100);
            }
        }
    }

    fn preflight(&self, controller: &mut Controller, target_ids: &HashSet<String>) -> Result<(), String> {
        let snap = controller.status_snapshot();
        if snap.unsafe_state {
            return Err("Unsafe".into());
        }
        if controller.recovery_pending {
            return Err("Recovery pending".into());
        }
        if controller.journal_error.is_some() {
            return Err("Journal error".into());
        }
        let control_ids: HashSet<&str> = snap.controls.iter().map(|c| c.id.as_str()).collect();
        for cid in target_ids {
            if !control_ids.contains(cid.as_str()) {
                return Err(format!("Missing control {cid}"));
            }
            let assignment = &self.profile.assignments[cid];
            match assignment {
                Assignment::Fixed { percent } => {
                    if let Err(e) = controller.validate_manual(cid, *percent) {
                        return Err(format!("{cid}: {e}"));
                    }
                }
                Assignment::Curve { config } => {
                    let min_p = controller.minimum_percent(cid);
                    if let Err(e) = validate_config(&config.to_json(), min_p) {
                        return Err(format!("{cid}: {e}"));
                    }
                    for s in &config.sources {
                        let Some(t) = snap.temperatures.iter().find(|t| &t.id == s) else {
                            return Err(format!("Missing source {s}"));
                        };
                        if !t.c.is_finite() || !(0.0..=150.0).contains(&t.c) {
                            return Err(format!("Invalid source {s}"));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn tick(
        &mut self,
        controller: &mut Controller,
        engine: &mut CurveEngine,
        overrides: &HashSet<String>,
        now: f64,
    ) {
        if self.pending.is_empty() {
            return;
        }
        if now < self.retry_at {
            return;
        }
        if !self.initialized && !overrides.is_empty() {
            self.retry_at = now + 1.0;
            return;
        }
        let targets: HashSet<String> = self
            .pending
            .iter()
            .filter(|id| !overrides.contains(*id))
            .cloned()
            .collect();
        if targets.is_empty() {
            self.retry_at = now + 1.0;
            return;
        }

        if let Err(err) = self.preflight(controller, &targets) {
            self.error = Some(err);
            self.retry_at = now + 1.0;
            if self.initialized {
                self.force_safe(controller, engine, &targets);
            }
            return;
        }

        let managed_before: HashSet<String> = controller.managed.keys().cloned().collect();
        let mut applied = Vec::new();
        let apply_res: FanResult<()> = (|| {
            for cid in &targets {
                match &self.profile.assignments[cid] {
                    Assignment::Fixed { percent } => {
                        controller.set_manual(cid, *percent)?;
                        engine.clear(Some(cid));
                    }
                    Assignment::Curve { config } => {
                        engine.configure(controller, cid, config.clone(), now)?;
                    }
                }
                applied.push(cid.clone());
            }
            Ok(())
        })();

        match apply_res {
            Ok(()) => {
                for cid in applied {
                    self.pending.remove(&cid);
                }
                if self.pending.is_empty() {
                    self.initialized = true;
                    self.error = None;
                }
                self.retry_at = now + 1.0;
            }
            Err(e) => {
                self.error = Some(e.0);
                self.retry_at = now + 1.0;
                for cid in &targets {
                    engine.clear(Some(cid));
                }
                if !self.initialized {
                    let new_managed: Vec<String> = controller
                        .managed
                        .keys()
                        .filter(|k| !managed_before.contains(*k))
                        .cloned()
                        .collect();
                    for cid in new_managed {
                        controller.release(&cid);
                    }
                } else {
                    self.force_safe(controller, engine, &targets);
                }
            }
        }
    }

    pub fn restore(
        &mut self,
        controller: &mut Controller,
        engine: &mut CurveEngine,
        ids: Option<&HashSet<String>>,
        overrides: &HashSet<String>,
        now: f64,
    ) {
        let target_ids: HashSet<String> = match ids {
            Some(set) => set.clone(),
            None => {
                let mut s: HashSet<String> = self.profile.assignments.keys().cloned().collect();
                for cid in controller.managed.keys() {
                    if !self.profile.assignments.contains_key(cid) {
                        s.insert(cid.clone());
                    }
                }
                s
            }
        };

        for cid in target_ids {
            if self.profile.assignments.contains_key(&cid) {
                engine.clear(Some(&cid));
                self.pending.insert(cid);
            } else {
                engine.clear(Some(&cid));
                controller.release(&cid);
            }
        }
        self.retry_at = 0.0;
        self.tick(controller, engine, overrides, now);
    }

    pub fn ready(
        &self,
        controller: &mut Controller,
        engine: &CurveEngine,
        overrides: &HashSet<String>,
    ) -> bool {
        if !self.initialized || !self.pending.is_empty() || !overrides.is_empty() {
            return false;
        }
        let snap = controller.status_snapshot();
        if snap.unsafe_state || controller.recovery_pending || controller.journal_error.is_some() {
            return false;
        }
        for (cid, assignment) in &self.profile.assignments {
            let Some(ctrl_info) = snap.controls.iter().find(|c| &c.id == cid) else {
                return false;
            };
            if !controller.managed.contains_key(cid) {
                return false;
            }
            match assignment {
                Assignment::Fixed { percent } => {
                    let expected_duty = controller.manual_duty(cid, *percent);
                    if *percent == 100 {
                        if !matches!(ctrl_info.mode, Some(0) | Some(1)) || ctrl_info.duty != Some(255) {
                            return false;
                        }
                    } else if ctrl_info.mode != Some(1) || ctrl_info.duty != Some(expected_duty) {
                        return false;
                    }
                }
                Assignment::Curve { config } => {
                    for s in &config.sources {
                        let Some(t) = snap.temperatures.iter().find(|t| &t.id == s) else {
                            return false;
                        };
                        if !t.c.is_finite() || !(0.0..=150.0).contains(&t.c) {
                            return false;
                        }
                    }
                    let Some(binding) = engine.bindings.get(cid) else {
                        return false;
                    };
                    if binding.state != "active" || binding.config != *config {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub fn status_json(
        &self,
        controller: &mut Controller,
        engine: &CurveEngine,
        overrides: &HashSet<String>,
    ) -> Value {
        let state = if !self.pending.is_empty() || !self.initialized {
            "pending"
        } else if !overrides.is_empty() {
            "overridden"
        } else {
            let snap = controller.status_snapshot();
            if snap.unsafe_state {
                "fault"
            } else {
                let mut fault = false;
                for (cid, assignment) in &self.profile.assignments {
                    if !controller.managed.contains_key(cid) {
                        fault = true;
                        break;
                    }
                    if let Assignment::Curve { config } = assignment {
                        let Some(b) = engine.bindings.get(cid) else {
                            fault = true;
                            break;
                        };
                        if b.state != "active" || b.config != *config {
                            fault = true;
                            break;
                        }
                    }
                }
                if fault {
                    "fault"
                } else {
                    "active"
                }
            }
        };

        json!({
            "error": self.error,
            "name": self.profile.name,
            "state": state,
        })
    }
}
