use std::collections::{BTreeMap, HashSet};

use serde_json::{json, Map, Value};

use crate::core::{Controller, FanError, FanResult, Snapshot};

#[derive(Debug, Clone, PartialEq)]
pub struct CurveConfig {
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
    pub fn to_json(&self) -> Value {
        let pts: Vec<Value> = self
            .points
            .iter()
            .map(|p| json!([p[0], p[1]]))
            .collect();
        json!({
            "fall_delay": self.fall_delay,
            "hysteresis": self.hysteresis,
            "max_percent": self.max_percent,
            "mix": self.mix,
            "points": pts,
            "rise_delay": self.rise_delay,
            "sources": self.sources,
            "step_down": self.step_down,
            "step_up": self.step_up,
            "type": self.kind,
        })
    }
}

fn check_finite_num(val: &Value, err_msg: &str) -> FanResult<f64> {
    if val.is_boolean() {
        return Err(FanError(err_msg.into()));
    }
    let Some(f) = val.as_f64() else {
        return Err(FanError(err_msg.into()));
    };
    if !f.is_finite() {
        return Err(FanError(err_msg.into()));
    }
    Ok(f)
}

pub fn validate_config(cfg: &Value, minimum_percent: i64) -> FanResult<CurveConfig> {
    if !(30..=100).contains(&minimum_percent) {
        return Err(FanError("invalid minimum percent".into()));
    }
    let Some(obj) = cfg.as_object() else {
        return Err(FanError("config must be dict".into()));
    };

    for req in ["type", "sources", "points"] {
        if !obj.contains_key(req) {
            return Err(FanError("missing required keys".into()));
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
            return Err(FanError("unknown key".into()));
        }
    }

    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| matches!(*t, "linear" | "graph"))
        .ok_or_else(|| FanError("type must be linear|graph".into()))?
        .to_string();

    let sources_arr = obj
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| FanError("sources list 1..8".into()))?;
    if !(1..=8).contains(&sources_arr.len()) {
        return Err(FanError("sources list 1..8".into()));
    }
    let mut seen = HashSet::new();
    let mut sources = Vec::with_capacity(sources_arr.len());
    for s in sources_arr {
        let Some(ss) = s.as_str() else {
            return Err(FanError("source string invalid".into()));
        };
        if ss.trim().is_empty() || ss.len() > 128 {
            return Err(FanError("source string invalid".into()));
        }
        if !seen.insert(ss) {
            return Err(FanError("duplicate source".into()));
        }
        sources.push(ss.to_string());
    }

    let max_percent = match obj.get("max_percent") {
        Some(v) => check_finite_num(v, "max_percent")?,
        None => 100.0,
    };
    if !((minimum_percent as f64)..=100.0).contains(&max_percent) {
        return Err(FanError(format!(
            "Maximum output must be {minimum_percent}..100%"
        )));
    }

    let points_arr = obj
        .get("points")
        .and_then(Value::as_array)
        .ok_or_else(|| FanError("points list".into()))?;
    if kind == "linear" && points_arr.len() != 2 {
        return Err(FanError("linear needs 2 points".into()));
    }
    if kind == "graph" && !(2..=16).contains(&points_arr.len()) {
        return Err(FanError("graph needs 2..16 points".into()));
    }

    let mut prev_t = -1.0f64;
    let mut prev_d = -1.0f64;
    let mut points = Vec::with_capacity(points_arr.len());
    for p in points_arr {
        let Some(pair) = p.as_array() else {
            return Err(FanError("point pair".into()));
        };
        if pair.len() != 2 {
            return Err(FanError("point pair".into()));
        }
        if pair[0].is_boolean() || pair[1].is_boolean() {
            return Err(FanError("bool numeric".into()));
        }
        let tc = pair[0]
            .as_f64()
            .ok_or_else(|| FanError("numeric".into()))?;
        let dc = pair[1]
            .as_f64()
            .ok_or_else(|| FanError("numeric".into()))?;
        if !tc.is_finite() {
            return Err(FanError("finite temp".into()));
        }
        if !dc.is_finite() {
            return Err(FanError("finite duty".into()));
        }
        if !(0.0..=125.0).contains(&tc) {
            return Err(FanError("temp range".into()));
        }
        if !((minimum_percent as f64)..=max_percent).contains(&dc) {
            return Err(FanError(format!(
                "Curve output must be {minimum_percent}..{max_percent}%"
            )));
        }
        if tc <= prev_t {
            return Err(FanError("temp increasing".into()));
        }
        if dc < prev_d {
            return Err(FanError("duty nondecreasing".into()));
        }
        prev_t = tc;
        prev_d = dc;
        points.push([tc, dc]);
    }

    let floor_cmd = points[0][1].ceil() as i64;
    let cap_cmd = max_percent.floor() as i64;
    if floor_cmd > cap_cmd {
        return Err(FanError("infeasible curve bounds".into()));
    }

    let mix = match obj.get("mix") {
        Some(v) => v
            .as_str()
            .filter(|m| matches!(*m, "max" | "min" | "avg"))
            .ok_or_else(|| FanError("mix".into()))?
            .to_string(),
        None => "max".into(),
    };

    let hysteresis = match obj.get("hysteresis") {
        Some(v) => check_finite_num(v, "hysteresis")?,
        None => 2.0,
    };
    if !(0.0..=10.0).contains(&hysteresis) {
        return Err(FanError("hysteresis range".into()));
    }

    let rise_delay = match obj.get("rise_delay") {
        Some(v) => check_finite_num(v, "rise_delay")?,
        None => 2.0,
    };
    if !(0.0..=30.0).contains(&rise_delay) {
        return Err(FanError("rise_delay range".into()));
    }

    let fall_delay = match obj.get("fall_delay") {
        Some(v) => check_finite_num(v, "fall_delay")?,
        None => 5.0,
    };
    if !(0.0..=30.0).contains(&fall_delay) {
        return Err(FanError("fall_delay range".into()));
    }

    let step_up = match obj.get("step_up") {
        Some(v) => check_finite_num(v, "step_up")?,
        None => 25.0,
    };
    if !(0.1..=100.0).contains(&step_up) {
        return Err(FanError("step_up range".into()));
    }

    let step_down = match obj.get("step_down") {
        Some(v) => check_finite_num(v, "step_down")?,
        None => 8.0,
    };
    if !(0.1..=100.0).contains(&step_down) {
        return Err(FanError("step_down range".into()));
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
}

#[derive(Debug, Clone)]
pub struct Binding {
    pub config: CurveConfig,
    pub accepted_temp: f64,
    pub input_c: Option<f64>,
    candidate_direction: Option<Direction>,
    candidate_since: Option<f64>,
    pub output_float: f64,
    last_time: f64,
    pub target_percent: f64,
    pub state: String,
    pub error: Option<String>,
    last_sent: Option<i64>,
}

pub struct CurveEngine {
    pub bindings: BTreeMap<String, Binding>,
}

impl CurveEngine {
    pub fn new() -> Self {
        Self {
            bindings: BTreeMap::new(),
        }
    }

    fn extract_temps(snapshot: &Snapshot, sources: &[String]) -> Option<Vec<f64>> {
        let mut vals = Vec::with_capacity(sources.len());
        for s in sources {
            let t = snapshot.temperatures.iter().find(|t| &t.id == s)?;
            if !t.c.is_finite() || !(0.0..=150.0).contains(&t.c) {
                return None;
            }
            vals.push(t.c);
        }
        Some(vals)
    }

    fn mix_temps(vals: &[f64], mix: &str) -> f64 {
        match mix {
            "max" => vals.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            "min" => vals.iter().copied().fold(f64::INFINITY, f64::min),
            _ => vals.iter().sum::<f64>() / (vals.len() as f64),
        }
    }

    pub fn interpolate(points: &[[f64; 2]], temp: f64) -> f64 {
        if temp <= points[0][0] {
            return points[0][1];
        }
        let last = points[points.len() - 1];
        if temp >= last[0] {
            return last[1];
        }
        for w in points.windows(2) {
            let [t0, d0] = w[0];
            let [t1, d1] = w[1];
            if t0 <= temp && temp <= t1 {
                if t1 == t0 {
                    return d0;
                }
                let frac = (temp - t0) / (t1 - t0);
                return d0 + frac * (d1 - d0);
            }
        }
        last[1]
    }

    pub fn configure(
        &mut self,
        controller: &mut Controller,
        id: &str,
        canonical: CurveConfig,
        now: f64,
    ) -> FanResult<()> {
        if !now.is_finite() {
            return Err(FanError("invalid now".into()));
        }

        let snapshot = controller.status_snapshot();
        if snapshot.unsafe_state {
            return Err(FanError("controller unsafe".into()));
        }

        let temps = Self::extract_temps(&snapshot, &canonical.sources)
            .ok_or_else(|| FanError("sources unavailable".into()))?;
        let mixed = Self::mix_temps(&temps, &canonical.mix);

        let control = snapshot
            .controls
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| FanError("target control not found".into()))?;

        let floor_cmd = canonical.points[0][1].ceil() as i64;
        let cap_cmd = canonical.max_percent.floor() as i64;

        let initial_percent = if let Some(duty) = control.duty {
            if !(0..=255).contains(&duty) {
                return Err(FanError("duty out of range".into()));
            }
            let p = ((duty as f64) * 100.0 / 255.0).round() as i64;
            p.clamp(floor_cmd, cap_cmd)
        } else if let Some(percent) = control.percent {
            if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
                return Err(FanError("percent out of range".into()));
            }
            let p = percent.round() as i64;
            p.clamp(floor_cmd, cap_cmd)
        } else {
            return Err(FanError("duty/percent missing".into()));
        };

        let target = Self::interpolate(&canonical.points, mixed);

        if let Err(e) = controller.set_manual(id, initial_percent) {
            self.bindings.remove(id);
            return Err(e);
        }

        self.bindings.insert(
            id.to_string(),
            Binding {
                config: canonical,
                accepted_temp: mixed,
                input_c: Some(mixed),
                candidate_direction: None,
                candidate_since: None,
                output_float: initial_percent as f64,
                last_time: now,
                target_percent: target,
                state: "active".into(),
                error: None,
                last_sent: Some(initial_percent),
            },
        );
        Ok(())
    }

    pub fn tick(&mut self, controller: &mut Controller, now: f64) {
        let snapshot = controller.tick();
        if !now.is_finite() {
            return;
        }

        let ids: Vec<String> = self.bindings.keys().cloned().collect();
        for id in ids {
            if !controller.managed.contains_key(&id) || controller.pending_release.contains(&id) {
                self.bindings.remove(&id);
                continue;
            }

            let binding = self.bindings.get_mut(&id).unwrap();
            let temps = Self::extract_temps(&snapshot, &binding.config.sources);
            binding.input_c = temps.map(|v| Self::mix_temps(&v, &binding.config.mix));

            let dt = (now - binding.last_time).clamp(0.0, 2.0);
            binding.last_time = now;

            if snapshot.unsafe_state {
                binding.output_float = 100.0;
                binding.state = "fault".into();
                binding.error = Some(if snapshot.reason.is_empty() {
                    "unsafe".into()
                } else {
                    snapshot.reason.clone()
                });
                binding.last_sent = None;
                continue;
            }

            let Some(mixed) = binding.input_c else {
                let actual_duty = snapshot
                    .controls
                    .iter()
                    .find(|c| c.id == id)
                    .and_then(|c| c.duty);

                if !(actual_duty == Some(255) && binding.last_sent == Some(100)) {
                    match controller.set_manual(&id, 100) {
                        Ok(()) => {
                            binding.last_sent = Some(100);
                            binding.output_float = 100.0;
                            binding.state = "fault".into();
                            binding.error = Some("sensor unavailable".into());
                        }
                        Err(err) => {
                            binding.state = "fault".into();
                            binding.error = Some(err.0);
                            if !controller.managed.contains_key(&id)
                                || controller.pending_release.contains(&id)
                            {
                                self.bindings.remove(&id);
                            }
                        }
                    }
                } else {
                    binding.output_float = 100.0;
                    binding.state = "fault".into();
                    binding.error = Some("sensor unavailable".into());
                }
                continue;
            };

            binding.state = "active".into();
            binding.error = None;

            let accepted = binding.accepted_temp;
            let h = binding.config.hysteresis;

            let direction = if mixed > accepted && mixed >= accepted + h {
                Some(Direction::Up)
            } else if mixed < accepted && mixed <= accepted - h {
                Some(Direction::Down)
            } else {
                None
            };

            match direction {
                None => {
                    binding.candidate_direction = None;
                    binding.candidate_since = None;
                }
                Some(dir) => {
                    if binding.candidate_direction != Some(dir) {
                        binding.candidate_direction = Some(dir);
                        binding.candidate_since = Some(now);
                    }
                    let since = binding.candidate_since.unwrap_or(now);
                    let elapsed = now - since;
                    let delay = match dir {
                        Direction::Up => binding.config.rise_delay,
                        Direction::Down => binding.config.fall_delay,
                    };
                    if elapsed >= delay {
                        binding.accepted_temp = mixed;
                        binding.candidate_direction = None;
                        binding.candidate_since = None;
                    }
                }
            }

            let target = Self::interpolate(&binding.config.points, binding.accepted_temp);
            binding.target_percent = target;

            let mut out = binding.output_float;
            if out < target {
                out = target.min(out + binding.config.step_up * dt);
            } else if out > target {
                out = target.max(out - binding.config.step_down * dt);
            }
            let floor_cmd = binding.config.points[0][1].ceil() as i64;
            let cap_cmd = binding.config.max_percent.floor() as i64;
            binding.output_float = out.clamp(floor_cmd as f64, cap_cmd as f64);

            let cmd = (binding.output_float.round() as i64).clamp(floor_cmd, cap_cmd);
            if Some(cmd) != binding.last_sent {
                match controller.set_manual(&id, cmd) {
                    Ok(()) => {
                        binding.last_sent = Some(cmd);
                    }
                    Err(err) => {
                        binding.state = "fault".into();
                        binding.error = Some(err.0);
                        if !controller.managed.contains_key(&id)
                            || controller.pending_release.contains(&id)
                        {
                            self.bindings.remove(&id);
                        }
                    }
                }
            }
        }
    }

    pub fn clear(&mut self, id: Option<&str>) {
        match id {
            None => self.bindings.clear(),
            Some(k) => {
                self.bindings.remove(k);
            }
        }
    }

    pub fn status_json(&self) -> Value {
        let mut map = Map::new();
        for (id, b) in &self.bindings {
            map.insert(
                id.clone(),
                json!({
                    "config": b.config.to_json(),
                    "error": b.error,
                    "input_c": b.input_c,
                    "output_percent": b.output_float,
                    "state": b.state,
                    "target_percent": b.target_percent,
                }),
            );
        }
        Value::Object(map)
    }
}
