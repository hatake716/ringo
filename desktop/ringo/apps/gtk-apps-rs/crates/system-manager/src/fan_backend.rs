//! Fan Studio UNIX socket client & background worker matching `daemon.py` + `backend.py`.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::fan_core::{hardware_snapshot, validate_config, Draft};

pub const SOCKET_PATH: &str = "/run/fan-studio/control.sock";

#[derive(Debug, Clone)]
pub struct BackendEvent {
    pub data: Option<Value>,
    pub connected: bool,
    pub error: Option<String>,
    pub op: String,
}

pub struct Client {
    socket_path: String,
    timeout: Duration,
    stream: Option<UnixStream>,
}

impl Client {
    pub fn new(socket_path: impl Into<String>) -> Self {
        Self {
            socket_path: socket_path.into(),
            timeout: Duration::from_secs(2),
            stream: None,
        }
    }

    fn connect(&mut self) -> Result<(), String> {
        if self.stream.is_some() {
            return Ok(());
        }
        let s = UnixStream::connect(&self.socket_path).map_err(|e| e.to_string())?;
        let _ = s.set_read_timeout(Some(self.timeout));
        let _ = s.set_write_timeout(Some(self.timeout));
        self.stream = Some(s);
        Ok(())
    }

    pub fn request(&mut self, op: &str, kwargs: Map<String, Value>) -> Result<Value, String> {
        self.connect()?;
        let mut req = Map::new();
        req.insert("op".into(), json!(op));
        for (k, v) in kwargs {
            req.insert(k, v);
        }
        let payload = format!("{}\n", Value::Object(req));
        let res: Result<Value, String> = (|| {
            let s = self.stream.as_mut().unwrap();
            s.write_all(payload.as_bytes())
                .and_then(|_| s.flush())
                .map_err(|e| e.to_string())?;

            let mut reader = BufReader::new(s);
            let mut line = Vec::new();
            loop {
                let avail = reader.fill_buf().map_err(|e| e.to_string())?;
                if avail.is_empty() {
                    break;
                }
                if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                    if line.len() + pos + 1 > 1024 * 1024 {
                        return Err("Response too large".into());
                    }
                    line.extend_from_slice(&avail[..pos]);
                    reader.consume(pos + 1);
                    let parsed: Value = serde_json::from_slice(&line)
                        .map_err(|_| "Invalid JSON response".to_string())?;
                    let Some(obj) = parsed.as_object() else {
                        return Err("Response not dict".into());
                    };
                    if !obj.get("ok").is_some_and(Value::is_boolean)
                        || !obj.contains_key("data")
                        || !obj.contains_key("error")
                    {
                        return Err("Invalid response shape".into());
                    }
                    return Ok(parsed);
                }
                let n = avail.len();
                if line.len() + n > 1024 * 1024 {
                    return Err("Response too large".into());
                }
                line.extend_from_slice(avail);
                reader.consume(n);
            }
            Err("No newline in response".into())
        })();
        if res.is_err() {
            self.close();
        }
        res
    }

    pub fn close(&mut self) {
        self.stream = None;
    }
}

pub enum WorkMsg {
    Op(String, Map<String, Value>),
    Batch(BTreeMap<String, Draft>),
    Close,
}

pub struct BackendWorker {
    tx: Option<Sender<WorkMsg>>,
    handle: Option<JoinHandle<()>>,
}

impl BackendWorker {
    pub fn start(callback: Box<dyn Fn(BackendEvent) + Send + Sync + 'static>) -> Self {
        let (tx, rx) = mpsc::channel::<WorkMsg>();
        let _ = tx.send(WorkMsg::Op("status".into(), Map::new()));
        let handle = thread::Builder::new()
            .name("fan-backend".into())
            .spawn(move || run_worker(rx, callback))
            .ok();
        Self {
            tx: Some(tx),
            handle,
        }
    }

    pub fn submit(&self, op: &str, kwargs: Map<String, Value>) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(WorkMsg::Op(op.to_string(), kwargs));
        }
    }

    pub fn submit_batch(&self, assignments: BTreeMap<String, Draft>) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(WorkMsg::Batch(assignments));
        }
    }

    pub fn close(&self) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(WorkMsg::Close);
        }
    }

    pub fn join(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn emit(cb: &dyn Fn(BackendEvent), data: Option<Value>, connected: bool, error: Option<String>, op: &str) {
    cb(BackendEvent {
        data,
        connected,
        error,
        op: op.to_string(),
    });
}

fn cleanup(client: &mut Option<Client>, owned: &mut HashSet<String>) {
    if let Some(mut c) = client.take() {
        if !owned.is_empty() {
            let _ = c.request("release_all", Map::new());
        }
        c.close();
    }
    owned.clear();
}

fn rollback(client: &mut Client, owned: &mut HashSet<String>) -> Option<String> {
    if owned.is_empty() {
        return None;
    }
    match client.request("release_all", Map::new()) {
        Ok(resp) => {
            if !resp.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                return Some(
                    resp.get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("Rollback failed")
                        .to_string(),
                );
            }
            let managed: HashSet<String> = resp
                .get("data")
                .and_then(|d| d.get("session_overrides").or_else(|| d.get("managed")))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            owned.retain(|id| managed.contains(id));
            None
        }
        Err(e) => Some(e),
    }
}

fn extract_managed(resp_data: Option<&Value>) -> HashSet<String> {
    resp_data
        .and_then(|d| d.get("session_overrides").or_else(|| d.get("managed")))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn handle_batch(
    client: &mut Client,
    owned: &mut HashSet<String>,
    assignments: &BTreeMap<String, Draft>,
    cb: &dyn Fn(BackendEvent),
) -> Result<(), String> {
    if assignments.len() > 64 {
        emit(cb, None, true, Some("Too many unique control IDs".into()), "batch");
        return Ok(());
    }
    let status_resp = client.request("status", Map::new())?;
    if !status_resp.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let err = status_resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Application error")
            .to_string();
        emit(cb, None, true, Some(err), "batch");
        return Ok(());
    }
    let data = status_resp.get("data").cloned().unwrap_or(Value::Null);
    let controls = data.get("controls").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut managed_set = extract_managed(Some(&data));
    let temps_arr = data.get("temperatures").and_then(Value::as_array).cloned().unwrap_or_default();

    let mut minimums: BTreeMap<String, i64> = BTreeMap::new();
    let mut control_ids: HashSet<String> = HashSet::new();
    for c in &controls {
        if let Some(cid) = c.get("id").and_then(Value::as_str) {
            control_ids.insert(cid.to_string());
            let min_p = c.get("min_percent").and_then(Value::as_i64).unwrap_or(30);
            minimums.insert(cid.to_string(), min_p);
        }
    }
    let mut temps: BTreeMap<String, f64> = BTreeMap::new();
    for t in &temps_arr {
        if let (Some(id), Some(c)) = (t.get("id").and_then(Value::as_str), t.get("c").and_then(Value::as_f64)) {
            temps.insert(id.to_string(), c);
        }
    }
    let is_unsafe = data.get("unsafe").and_then(Value::as_bool).unwrap_or(false);

    struct Row {
        cid: String,
        mode: String,
        percent: i64,
        config: Value,
    }
    let mut rows = Vec::new();
    for (cid, draft) in assignments {
        if cid.is_empty() || cid.len() > 200 {
            emit(cb, None, true, Some("Invalid control ID".into()), "batch");
            return Ok(());
        }
        let minimum = minimums.get(cid).copied().unwrap_or(30);
        let mut norm_cfg = draft.config.clone();
        if draft.mode == "fixed" || draft.mode == "curve" {
            if !control_ids.contains(cid) {
                emit(cb, None, true, Some(format!("Control {cid} not found")), "batch");
                return Ok(());
            }
            if is_unsafe {
                emit(cb, None, true, Some("Unsafe mode denies fixed/curve".into()), "batch");
                return Ok(());
            }
            if draft.mode == "fixed" && draft.percent < minimum {
                emit(cb, None, true, Some(format!("最低出力は {minimum}% です: {cid}")), "batch");
                return Ok(());
            }
            if draft.mode == "curve" {
                let canonical = match validate_config(&draft.config, minimum) {
                    Ok(c) => c,
                    Err(e) => {
                        emit(cb, None, true, Some(e), "batch");
                        return Ok(());
                    }
                };
                for src in &canonical.sources {
                    let Some(&c_val) = temps.get(src) else {
                        emit(cb, None, true, Some(format!("Temperature source {src} not found")), "batch");
                        return Ok(());
                    };
                    if !c_val.is_finite() || !(0.0..=150.0).contains(&c_val) {
                        emit(cb, None, true, Some(format!("Temperature out of range for {src}")), "batch");
                        return Ok(());
                    }
                }
                norm_cfg = canonical.to_value();
            }
        } else if draft.mode == "original" {
            if !control_ids.contains(cid) && !managed_set.contains(cid) {
                emit(cb, None, true, Some(format!("Control {cid} not found")), "batch");
                return Ok(());
            }
        } else {
            emit(cb, None, true, Some("Invalid mode".into()), "batch");
            return Ok(());
        }
        rows.push(Row {
            cid: cid.clone(),
            mode: draft.mode.clone(),
            percent: draft.percent,
            config: norm_cfg,
        });
    }

    for row in rows {
        let resp = match row.mode.as_str() {
            "original" => {
                if managed_set.contains(&row.cid) {
                    let mut m = Map::new();
                    m.insert("id".into(), json!(row.cid));
                    client.request("release", m)?
                } else {
                    continue;
                }
            }
            "fixed" => {
                let mut m = Map::new();
                m.insert("id".into(), json!(row.cid));
                m.insert("percent".into(), json!(row.percent));
                client.request("set", m)?
            }
            "curve" => {
                let mut m = Map::new();
                m.insert("id".into(), json!(row.cid));
                m.insert("config".into(), row.config);
                client.request("configure", m)?
            }
            _ => continue,
        };
        if !resp.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            let rb = rollback(client, owned);
            let st = client.request("status", Map::new()).ok();
            let final_data = st
                .filter(|s| s.get("ok").and_then(Value::as_bool).unwrap_or(false))
                .and_then(|s| s.get("data").cloned());
            let mut err_msg = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Error")
                .to_string();
            if let Some(rbe) = rb {
                err_msg.push_str(&format!("; Rollback failed: {rbe}"));
            }
            emit(cb, final_data, true, Some(err_msg), "batch");
            return Ok(());
        }
        let rm = extract_managed(resp.get("data"));
        if row.mode == "original" {
            if !rm.contains(&row.cid) {
                owned.remove(&row.cid);
            }
        } else {
            owned.insert(row.cid);
        }
        managed_set = rm;
    }

    let final_st = client.request("status", Map::new())?;
    let ok = final_st.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let final_data = ok.then(|| final_st.get("data").cloned()).flatten();
    let final_err = (!ok).then(|| final_st.get("error").and_then(Value::as_str).unwrap_or("Error").to_string());
    emit(cb, final_data, true, final_err, "batch");
    Ok(())
}

fn run_worker(rx: Receiver<WorkMsg>, cb: Box<dyn Fn(BackendEvent) + Send + Sync + 'static>) {
    let mut client: Option<Client> = None;
    let mut owned: HashSet<String> = HashSet::new();

    loop {
        let msg = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => WorkMsg::Op("status".into(), Map::new()),
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match msg {
            WorkMsg::Close => break,
            WorkMsg::Batch(assigns) => {
                if client.is_none() {
                    client = Some(Client::new(SOCKET_PATH));
                }
                let res = handle_batch(client.as_mut().unwrap(), &mut owned, &assigns, &*cb);
                if let Err(e) = res {
                    cleanup(&mut client, &mut owned);
                    let snap = hardware_snapshot(Path::new("/sys/class/hwmon"));
                    emit(&*cb, Some(snap), false, Some(e), "batch");
                }
            }
            WorkMsg::Op(op, kwargs) => {
                if !matches!(op.as_str(), "status" | "set" | "configure" | "release" | "release_all") {
                    emit(&*cb, None, true, Some(format!("Unknown op {op}")), &op);
                    continue;
                }
                if client.is_none() {
                    client = Some(Client::new(SOCKET_PATH));
                }
                let cid_arg = kwargs.get("id").and_then(Value::as_str).map(String::from);
                let c = client.as_mut().unwrap();
                match c.request(&op, kwargs) {
                    Ok(resp) => {
                        if !resp.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                            emit(
                                &*cb,
                                resp.get("data").cloned(),
                                true,
                                resp.get("error").and_then(Value::as_str).map(String::from),
                                &op,
                            );
                            continue;
                        }
                        let rm = extract_managed(resp.get("data"));
                        match op.as_str() {
                            "set" | "configure" => {
                                if let Some(cid) = cid_arg {
                                    owned.insert(cid);
                                }
                            }
                            "release" => {
                                if let Some(cid) = cid_arg {
                                    if !rm.contains(&cid) {
                                        owned.remove(&cid);
                                    }
                                }
                            }
                            "release_all" => owned.retain(|id| rm.contains(id)),
                            _ => {}
                        }
                        emit(&*cb, resp.get("data").cloned(), true, None, &op);
                        if op != "status" {
                            if let Ok(st) = c.request("status", Map::new()) {
                                let ok = st.get("ok").and_then(Value::as_bool).unwrap_or(false);
                                emit(
                                    &*cb,
                                    ok.then(|| st.get("data").cloned()).flatten(),
                                    true,
                                    (!ok).then(|| st.get("error").and_then(Value::as_str).unwrap_or("Error").to_string()),
                                    "status",
                                );
                            }
                        }
                    }
                    Err(e) => {
                        cleanup(&mut client, &mut owned);
                        let snap = hardware_snapshot(Path::new("/sys/class/hwmon"));
                        emit(&*cb, Some(snap), false, Some(e), &op);
                    }
                }
            }
        }
    }

    cleanup(&mut client, &mut owned);
    emit(&*cb, None, false, None, "closed");
}
