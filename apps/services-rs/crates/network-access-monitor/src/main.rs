use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

const WINDOW_SECONDS: f64 = 300.0;
const RECORD_THRESHOLD: usize = 10;
const PORT_THRESHOLD: usize = 3;
const COOLDOWN_SECONDS: f64 = 900.0;
const PENDING_TTL_SECONDS: f64 = 86400.0;
const MAX_SOURCES: usize = 1024;
const MAX_JOURNAL_RECORDS: usize = 10000;
const MAX_PORTS_PER_ALERT: usize = 64;
const PREFIX: &str = "refused packet: ";

#[derive(Debug)]
struct MonitorError(String);

impl std::fmt::Display for MonitorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<std::io::Error> for MonitorError {
    fn from(e: std::io::Error) -> Self {
        MonitorError(e.to_string())
    }
}

fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Howard Hinnant's civil-from-days algorithm (UTC).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn split_epoch(epoch: f64, offset_secs: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let total_micros = (epoch * 1_000_000.0).round() as i64 + offset_secs * 1_000_000;
    let total_secs = total_micros.div_euclid(1_000_000);
    let micros = total_micros.rem_euclid(1_000_000) as u32;
    let days = total_secs.div_euclid(86400);
    let secs_of_day = total_secs.rem_euclid(86400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    (year, month, day, hour, minute, second, micros)
}

fn utc_time(epoch: f64) -> String {
    let (y, mo, d, h, mi, s, us) = split_epoch(epoch, 0);
    if us == 0 {
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+00:00")
    } else {
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{us:06}+00:00")
    }
}

fn jst_time_string(epoch: f64) -> String {
    let (y, mo, d, h, mi, s, _) = split_epoch(epoch, 9 * 3600);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} JST")
}

fn unicast_address(value: &str) -> Result<String, String> {
    if value.contains('%') {
        return Err("invalid IP address".to_string());
    }
    let addr = IpAddr::from_str(value).map_err(|_| "invalid IP address".to_string())?;
    let effective = match addr {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    };
    let is_broadcast = effective == IpAddr::V4(Ipv4Addr::BROADCAST);
    if effective.is_multicast()
        || effective.is_loopback()
        || effective.is_unspecified()
        || is_broadcast
    {
        return Err("not an ordinary unicast address".to_string());
    }
    Ok(addr.to_string())
}

fn validate_mac_address(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    if bytes.len() != 17 {
        return Err("expected a six-byte MAC address".to_string());
    }
    for (i, &b) in bytes.iter().enumerate() {
        if i % 3 == 2 {
            if b != b':' {
                return Err("expected a six-byte MAC address".to_string());
            }
        } else if !b.is_ascii_hexdigit() {
            return Err("expected a six-byte MAC address".to_string());
        }
    }
    Ok(value.to_ascii_lowercase())
}

fn source_mac(header: &str) -> Option<String> {
    // iptables logs the Ethernet header: 14 bytes (dest 6, src 6, ethertype 2) = 41 chars
    let bytes = header.as_bytes();
    if bytes.len() != 41 {
        return None;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if i % 3 == 2 {
            if b != b':' {
                return None;
            }
        } else if !b.is_ascii_hexdigit() {
            return None;
        }
    }
    // Bytes 6..12 correspond to chars 18..35
    Some(header[18..35].to_ascii_lowercase())
}

fn is_valid_protocol(proto: &str) -> bool {
    !proto.is_empty() && proto.len() <= 16 && proto.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_port_protocol(proto: &str) -> bool {
    matches!(proto, "TCP" | "UDP" | "UDPLITE" | "SCTP" | "DCCP")
}

#[derive(Debug, Clone)]
struct ParsedRecord {
    source: String,
    port: Option<(String, u16)>,
    time: f64,
    source_mac: Option<String>,
}

fn parse_record(raw: &str, now: f64) -> Option<ParsedRecord> {
    let record: Value = serde_json::from_str(raw).ok()?;
    let obj = record.as_object()?;
    if obj.get("_TRANSPORT").and_then(Value::as_str) != Some("kernel") {
        return None;
    }
    let message = obj.get("MESSAGE").and_then(Value::as_str)?;
    let rest = message.strip_prefix(PREFIX)?;
    let timestamp = obj.get("__REALTIME_TIMESTAMP").and_then(Value::as_str)?;
    if timestamp.is_empty()
        || timestamp.len() > 20
        || !timestamp.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let ts_u128: u128 = timestamp.parse().ok()?;
    let epoch = (ts_u128 as f64) / 1_000_000.0;
    if !(now - WINDOW_SECONDS <= epoch && epoch <= now) {
        return None;
    }

    let mut fields: HashMap<&str, &str> = HashMap::new();
    for token in rest.split_whitespace() {
        if let Some((key, val)) = token.split_once('=') {
            if matches!(key, "IN" | "OUT" | "MAC" | "SRC" | "DST" | "PROTO" | "DPT") {
                if fields.insert(key, val).is_some() {
                    return None;
                }
            }
        }
    }

    let in_iface = fields.get("IN").copied().unwrap_or("");
    if in_iface.is_empty() || fields.get("OUT").copied() != Some("") {
        return None;
    }
    let source = unicast_address(fields.get("SRC").copied()?).ok()?;
    let _destination = unicast_address(fields.get("DST").copied()?).ok()?;
    let protocol = fields.get("PROTO").copied().unwrap_or("");
    if !is_valid_protocol(protocol) {
        return None;
    }
    let port = if is_port_protocol(protocol) {
        let raw_port = fields.get("DPT").copied().unwrap_or("");
        if raw_port.is_empty()
            || raw_port.len() > 5
            || !raw_port.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let port_num: u32 = raw_port.parse().ok()?;
        if port_num > 65535 {
            return None;
        }
        Some((protocol.to_string(), port_num as u16))
    } else {
        None
    };

    let mac = source_mac(fields.get("MAC").copied().unwrap_or(""));
    Some(ParsedRecord {
        source,
        port,
        time: epoch,
        source_mac: mac,
    })
}

fn run_command_with_timeout(mut cmd: Command, timeout: Duration) -> Result<(i32, String, String), String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stdout_handle = child.stdout.take();
    let mut stderr_handle = child.stderr.take();

    let t_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stdout_handle {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let t_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stderr_handle {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = t_out.join();
                    let _ = t_err.join();
                    return Err("command timed out".to_string());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        }
    };

    let stdout = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).into_owned();
    Ok((status.code().unwrap_or(-1), stdout, stderr))
}

fn read_journal(journalctl: &Path, now: f64) -> Result<Vec<String>, MonitorError> {
    let mut cmd = Command::new(journalctl);
    cmd.args([
        "_TRANSPORT=kernel",
        "--since",
        &format!("@{:.6}", now - WINDOW_SECONDS),
        "--until",
        &format!("@{:.6}", now),
        "--grep",
        "^refused packet: ",
        "--output=json",
        "--output-fields=MESSAGE,_TRANSPORT,__REALTIME_TIMESTAMP",
        "--no-pager",
        "--quiet",
        &format!("--lines={}", MAX_JOURNAL_RECORDS + 1),
    ]);
    let (code, stdout, stderr) = run_command_with_timeout(cmd, Duration::from_secs(10))
        .map_err(|e| MonitorError(format!("cannot read kernel journal: {e}")))?;
    if code != 0 && !(code == 1 && stdout.trim().is_empty() && stderr.trim().is_empty()) {
        let snippet: String = stderr.trim().chars().take(500).collect();
        return Err(MonitorError(format!(
            "journalctl failed ({code}): {snippet}"
        )));
    }
    Ok(stdout.lines().map(String::from).collect())
}

#[derive(Debug, Clone)]
struct SourceState {
    last_alert: f64,
}

#[derive(Debug, Clone)]
struct PendingAlert {
    source: String,
    detected_at: f64,
    records: usize,
    distinct_protocol_ports: usize,
    ports: Vec<String>,
    ports_omitted: usize,
}

impl PendingAlert {
    fn to_json(&self) -> Value {
        json!({
            "detected_at": self.detected_at,
            "distinct_protocol_ports": self.distinct_protocol_ports,
            "ports": self.ports,
            "ports_omitted": self.ports_omitted,
            "records": self.records,
            "source": self.source,
        })
    }
}

#[derive(Debug, Clone)]
struct State {
    sources: BTreeMap<String, SourceState>,
    pending: BTreeMap<String, PendingAlert>,
}

impl State {
    fn empty() -> Self {
        Self {
            sources: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }

    fn to_json(&self) -> Value {
        let mut sources_map = Map::new();
        for (k, v) in &self.sources {
            sources_map.insert(k.clone(), json!({ "last_alert": v.last_alert }));
        }
        let mut pending_map = Map::new();
        for (k, v) in &self.pending {
            pending_map.insert(k.clone(), v.to_json());
        }
        json!({
            "pending": Value::Object(pending_map),
            "sources": Value::Object(sources_map),
            "version": 1,
        })
    }
}

fn valid_epoch(val: &Value) -> Option<f64> {
    if val.is_boolean() {
        return None;
    }
    let f = val.as_f64()?;
    if f.is_finite() && (0.0..1e12).contains(&f) {
        Some(f)
    } else {
        None
    }
}

fn validate_pending_port(port: &str) -> bool {
    let Some((proto, num_str)) = port.split_once('/') else {
        return false;
    };
    if !is_port_protocol(proto) {
        return false;
    }
    if num_str.is_empty() || num_str.len() > 5 || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    num_str.parse::<u32>().map(|n| n <= 65535).unwrap_or(false)
}

fn validate_state(val: &Value) -> Result<State, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "unsupported or missing state version".to_string())?;
    if obj.get("version").and_then(Value::as_i64) != Some(1) {
        return Err("unsupported or missing state version".to_string());
    }

    let sources_obj = obj
        .get("sources")
        .and_then(Value::as_object)
        .ok_or_else(|| "invalid sources collection".to_string())?;
    if sources_obj.len() > MAX_SOURCES {
        return Err("invalid sources collection".to_string());
    }
    let mut sources = BTreeMap::new();
    for (source, entry) in sources_obj {
        if unicast_address(source).ok().as_deref() != Some(source.as_str()) {
            return Err("invalid sources source".to_string());
        }
        let eobj = entry
            .as_object()
            .ok_or_else(|| "invalid sources source".to_string())?;
        let last_alert = eobj
            .get("last_alert")
            .and_then(valid_epoch)
            .ok_or_else(|| "invalid sources timestamp".to_string())?;
        sources.insert(source.clone(), SourceState { last_alert });
    }

    let pending_obj = obj
        .get("pending")
        .and_then(Value::as_object)
        .ok_or_else(|| "invalid pending collection".to_string())?;
    if pending_obj.len() > MAX_SOURCES {
        return Err("invalid pending collection".to_string());
    }
    let mut pending = BTreeMap::new();
    for (source, entry) in pending_obj {
        if unicast_address(source).ok().as_deref() != Some(source.as_str()) {
            return Err("invalid pending source".to_string());
        }
        let eobj = entry
            .as_object()
            .ok_or_else(|| "invalid pending source".to_string())?;
        let detected_at = eobj
            .get("detected_at")
            .and_then(valid_epoch)
            .ok_or_else(|| "invalid pending timestamp".to_string())?;
        let records = match eobj.get("records") {
            Some(v) if !v.is_boolean() => v
                .as_u64()
                .filter(|&r| (1..=(MAX_JOURNAL_RECORDS as u64)).contains(&r))
                .map(|r| r as usize)
                .ok_or_else(|| "invalid pending record count".to_string())?,
            _ => return Err("invalid pending record count".to_string()),
        };
        let ports_arr = eobj
            .get("ports")
            .and_then(Value::as_array)
            .ok_or_else(|| "invalid pending ports".to_string())?;
        if ports_arr.len() > MAX_PORTS_PER_ALERT {
            return Err("invalid pending ports".to_string());
        }
        let distinct_ports = match eobj.get("distinct_protocol_ports") {
            Some(v) if !v.is_boolean() => v
                .as_u64()
                .map(|d| d as usize)
                .filter(|&d| ports_arr.len() <= d && d <= MAX_JOURNAL_RECORDS)
                .ok_or_else(|| "invalid pending port count".to_string())?,
            _ => return Err("invalid pending port count".to_string()),
        };
        let mut ports = Vec::with_capacity(ports_arr.len());
        for p in ports_arr {
            let ps = p
                .as_str()
                .ok_or_else(|| "invalid pending port".to_string())?;
            if !validate_pending_port(ps) {
                return Err("invalid pending port".to_string());
            }
            ports.push(ps.to_string());
        }
        let ports_omitted = eobj
            .get("ports_omitted")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or_else(|| distinct_ports.saturating_sub(ports.len()));
        pending.insert(
            source.clone(),
            PendingAlert {
                source: source.clone(),
                detected_at,
                records,
                distinct_protocol_ports: distinct_ports,
                ports,
                ports_omitted,
            },
        );
    }

    Ok(State { sources, pending })
}

fn load_state(path: &Path) -> Result<State, MonitorError> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::empty()),
        Err(e) => {
            return Err(MonitorError(format!(
                "state cannot be read safely; retained for inspection: {e}"
            )))
        }
    };
    if meta.len() > 8_000_000 {
        return Err(MonitorError(
            "state cannot be read safely; retained for inspection: state exceeds size limit"
                .to_string(),
        ));
    }
    let text = fs::read_to_string(path).map_err(|e| {
        MonitorError(format!(
            "state cannot be read safely; retained for inspection: {e}"
        ))
    })?;
    let val: Value = serde_json::from_str(&text).map_err(|e| {
        MonitorError(format!(
            "state cannot be read safely; retained for inspection: {e}"
        ))
    })?;
    validate_state(&val).map_err(|e| {
        MonitorError(format!(
            "state cannot be read safely; retained for inspection: {e}"
        ))
    })
}

fn atomic_json(path: &Path, value: &Value) -> Result<(), std::io::Error> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent dir"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".{name}.{pid}.{nanos}.tmp"));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        let mut rendered = serde_json::to_string_pretty(value)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        rendered.push('\n');
        file.write_all(rendered.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

struct LockGuard {
    _file: File,
}

enum LockError {
    WouldBlock,
    Io(std::io::Error),
}

fn acquire_state_lock(directory: &Path) -> Result<LockGuard, LockError> {
    fs::create_dir_all(directory).map_err(LockError::Io)?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).map_err(LockError::Io)?;
    let lock_path = directory.join(".lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(LockError::Io)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK)
            || err.raw_os_error() == Some(libc::EAGAIN)
        {
            return Err(LockError::WouldBlock);
        }
        return Err(LockError::Io(err));
    }
    Ok(LockGuard { _file: file })
}

struct Observation {
    records: usize,
    ports: BTreeSet<(String, u16)>,
    last_seen: f64,
}

fn evaluate(
    state: &mut State,
    lines: &[String],
    now: f64,
    muted_source_macs: &[String],
) -> (Vec<PendingAlert>, Map<String, Value>) {
    let mut observations: HashMap<String, Observation> = HashMap::new();
    let mut muted: BTreeMap<String, usize> = BTreeMap::new();
    let muted_set: HashSet<&str> = muted_source_macs.iter().map(String::as_str).collect();
    let mut ignored = 0usize;
    let dropped_lines = lines.len().saturating_sub(MAX_JOURNAL_RECORDS);
    let slice = &lines[dropped_lines..];

    for raw in slice {
        let Some(record) = parse_record(raw, now) else {
            ignored += 1;
            continue;
        };
        if let Some(ref mac) = record.source_mac {
            if muted_set.contains(mac.as_str()) {
                *muted.entry(record.source).or_insert(0) += 1;
                continue;
            }
        }
        let obs = observations.entry(record.source).or_insert_with(|| Observation {
            records: 0,
            ports: BTreeSet::new(),
            last_seen: 0.0,
        });
        obs.records += 1;
        if record.time > obs.last_seen {
            obs.last_seen = record.time;
        }
        if let Some(p) = record.port {
            obs.ports.insert(p);
        }
    }

    let mut expired = Vec::new();
    let pending_keys: Vec<String> = state.pending.keys().cloned().collect();
    for source in pending_keys {
        if let Some(p) = state.pending.get(&source) {
            if now - p.detected_at >= PENDING_TTL_SECONDS {
                expired.push(source.clone());
                state.pending.remove(&source);
            }
        }
    }

    state.sources.retain(|source, previous| {
        (now - previous.last_alert) < COOLDOWN_SECONDS || state.pending.contains_key(source)
    });

    let mut ordered: Vec<(String, Observation)> = observations.into_iter().collect();
    ordered.sort_by(|a, b| b.1.records.cmp(&a.1.records).then_with(|| a.0.cmp(&b.0)));

    let mut detected = Vec::new();
    let mut overflow = 0usize;
    for (source, obs) in &ordered {
        if obs.records < RECORD_THRESHOLD && obs.ports.len() < PORT_THRESHOLD {
            continue;
        }
        if state.pending.contains_key(source) {
            continue;
        }
        if let Some(prev) = state.sources.get(source) {
            if now - prev.last_alert < COOLDOWN_SECONDS {
                continue;
            }
        }
        if state.pending.len() >= MAX_SOURCES || state.sources.len() >= MAX_SOURCES {
            overflow += 1;
            continue;
        }
        let ports: Vec<String> = obs
            .ports
            .iter()
            .take(MAX_PORTS_PER_ALERT)
            .map(|(proto, port)| format!("{proto}/{port}"))
            .collect();
        let alert = PendingAlert {
            source: source.clone(),
            detected_at: now,
            records: obs.records,
            distinct_protocol_ports: obs.ports.len(),
            ports,
            ports_omitted: obs.ports.len().saturating_sub(MAX_PORTS_PER_ALERT),
        };
        state
            .sources
            .insert(source.clone(), SourceState { last_alert: now });
        state.pending.insert(source.clone(), alert.clone());
        detected.push(alert);
    }

    let sources_json: Vec<Value> = ordered
        .iter()
        .take(MAX_SOURCES)
        .map(|(src, obs)| {
            json!({
                "distinct_protocol_ports": obs.ports.len(),
                "last_seen": obs.last_seen,
                "records": obs.records,
                "source": src,
            })
        })
        .collect();

    let obs_total: usize = ordered.iter().map(|(_, o)| o.records).sum();
    let muted_total: usize = muted.values().sum();
    let mut sorted_muted_macs: Vec<String> = muted_set.into_iter().map(String::from).collect();
    sorted_muted_macs.sort();

    let muted_sources_json: Vec<Value> = muted
        .iter()
        .take(MAX_SOURCES)
        .map(|(src, &count)| json!({ "records": count, "source": src }))
        .collect();

    let mut status = Map::new();
    status.insert("checked_at".into(), json!(utc_time(now)));
    status.insert("checked_epoch".into(), json!(now));
    status.insert("cooldown_seconds".into(), json!(COOLDOWN_SECONDS as u64));
    status.insert("counts_are_sampled_log_records".into(), json!(true));
    status.insert("detections_not_queued_capacity".into(), json!(overflow));
    status.insert("expired_pending_count".into(), json!(expired.len()));
    status.insert("expired_pending_sources".into(), json!(expired));
    status.insert("ignored_records".into(), json!(ignored));
    status.insert(
        "journal_limit_reached".into(),
        json!(lines.len() > MAX_JOURNAL_RECORDS),
    );
    status.insert("journal_records_read".into(), json!(lines.len()));
    status.insert("muted_records_in_window".into(), json!(muted_total));
    status.insert("muted_source_count".into(), json!(muted.len()));
    status.insert("muted_source_macs".into(), json!(sorted_muted_macs));
    status.insert("muted_sources".into(), Value::Array(muted_sources_json));
    status.insert(
        "muted_sources_omitted".into(),
        json!(muted.len().saturating_sub(MAX_SOURCES)),
    );
    status.insert("new_detections".into(), json!(detected.len()));
    status.insert("oldest_records_omitted".into(), json!(dropped_lines));
    status.insert(
        "pending_ttl_seconds".into(),
        json!(PENDING_TTL_SECONDS as u64),
    );
    status.insert("port_threshold".into(), json!(PORT_THRESHOLD));
    status.insert("record_threshold".into(), json!(RECORD_THRESHOLD));
    status.insert(
        "refused_records_in_window".into(),
        json!(obs_total + muted_total),
    );
    status.insert("source_count".into(), json!(ordered.len()));
    status.insert("sources".into(), Value::Array(sources_json));
    status.insert(
        "sources_omitted".into(),
        json!(ordered.len().saturating_sub(MAX_SOURCES)),
    );
    status.insert("window_seconds".into(), json!(WINDOW_SECONDS as u64));

    (detected, status)
}

fn session_bus() -> Option<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let path = PathBuf::from(format!("/run/user/{uid}/bus"));
    let meta = fs::metadata(&path).ok()?;
    if meta.file_type().is_socket() {
        Some(path)
    } else {
        None
    }
}

fn notify(notify_send: &Path, pending: &BTreeMap<String, PendingAlert>, test: bool) -> Value {
    let Some(bus) = session_bus() else {
        return json!({
            "detail": "desktop session bus is unavailable",
            "state": "pending_no_session",
        });
    };

    let (title, body) = if test {
        (
            "ネットワーク監視：動作確認".to_string(),
            "拒否ログ監視の通知テストです。実際のアクセス検知ではありません。".to_string(),
        )
    } else {
        let mut displayed: Vec<&PendingAlert> = pending.values().collect();
        displayed.sort_by(|a, b| b.records.cmp(&a.records).then_with(|| a.source.cmp(&b.source)));
        let mut lines: Vec<String> = displayed
            .iter()
            .take(5)
            .map(|item| {
                format!(
                    "{}：5分間に {} ログ記録、{} 種類の宛先ポート",
                    item.source, item.records, item.distinct_protocol_ports
                )
            })
            .collect();
        if displayed.len() > 5 {
            lines.push(format!("ほか {} 送信元", displayed.len() - 5));
        }
        let oldest = displayed
            .iter()
            .map(|item| item.detected_at)
            .fold(f64::INFINITY, f64::min);
        lines.push(format!(
            "検知時刻（最古・日本時間）：{}",
            jst_time_string(oldest)
        ));
        lines.push("拒否された通信の記録です。侵入成功を意味しません。".to_string());
        (
            "ファイアウォールが繰り返しの通信を拒否しました".to_string(),
            lines.join("\n"),
        )
    };

    let mut cmd = Command::new(notify_send);
    cmd.args([
        "--app-name=Network Access Monitor",
        "--urgency=normal",
        "--expire-time=15000",
        &title,
        &body,
    ]);
    cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", bus.display()));
    if let Some(parent) = bus.parent() {
        cmd.env("XDG_RUNTIME_DIR", parent);
    }

    match run_command_with_timeout(cmd, Duration::from_secs(10)) {
        Err(e) => {
            let detail: String = e.chars().take(500).collect();
            json!({ "detail": detail, "state": "pending_notification_failed" })
        }
        Ok((code, _, stderr)) if code != 0 => {
            let detail: String = stderr.trim().chars().take(500).collect();
            json!({ "detail": detail, "state": "pending_notification_failed" })
        }
        Ok(_) => json!({ "source_count": pending.len(), "state": "sent" }),
    }
}

struct Args {
    state_dir: PathBuf,
    journalctl: PathBuf,
    notify_send: PathBuf,
    mute_source_mac: Vec<String>,
    test_notification: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut state_dir = PathBuf::from("/var/lib/network-access-monitor");
    let mut journalctl = PathBuf::from("/run/current-system/sw/bin/journalctl");
    let mut notify_send = PathBuf::from("/run/current-system/sw/bin/notify-send");
    let mut mute_source_mac = Vec::new();
    let mut test_notification = false;

    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--state-dir" => {
                let v = it.next().ok_or("--state-dir requires a value")?;
                state_dir = PathBuf::from(v);
            }
            "--journalctl" => {
                let v = it.next().ok_or("--journalctl requires a value")?;
                journalctl = PathBuf::from(v);
            }
            "--notify-send" => {
                let v = it.next().ok_or("--notify-send requires a value")?;
                notify_send = PathBuf::from(v);
            }
            "--mute-source-mac" => {
                let v = it.next().ok_or("--mute-source-mac requires a value")?;
                mute_source_mac.push(validate_mac_address(&v)?);
            }
            "--test-notification" => {
                test_notification = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: network-access-monitor [--state-dir PATH] [--journalctl PATH] [--notify-send PATH] [--mute-source-mac MAC] [--test-notification]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unrecognized argument: {other}")),
        }
    }

    for (name, path) in [
        ("--journalctl", &journalctl),
        ("--notify-send", &notify_send),
        ("--state-dir", &state_dir),
    ] {
        if !path.is_absolute() {
            return Err(format!("{name} must be an absolute path"));
        }
    }

    Ok(Args {
        state_dir,
        journalctl,
        notify_send,
        mute_source_mac,
        test_notification,
    })
}

fn run_monitor(args: &Args, now: f64) -> i32 {
    let directory = &args.state_dir;
    let _lock = match acquire_state_lock(directory) {
        Ok(guard) => guard,
        Err(LockError::WouldBlock) => return 0,
        Err(LockError::Io(err)) => {
            let desc = err.to_string();
            eprintln!("network-access-monitor: {desc}");
            let _ = atomic_json(
                &directory.join("status.json"),
                &json!({
                    "checked_at": utc_time(now),
                    "checked_epoch": now,
                    "delivery": { "state": "unknown_due_to_error" },
                    "error": desc,
                }),
            );
            return 1;
        }
    };

    let result = (|| -> Result<(), MonitorError> {
        let state_path = directory.join("state.json");
        let mut state = load_state(&state_path)?;
        let lines = read_journal(&args.journalctl, now)?;
        let (detected, mut status) = evaluate(&mut state, &lines, now, &args.mute_source_mac);

        // Persist detection before external notification, allowing offline retry.
        atomic_json(&state_path, &state.to_json())?;

        let mut delivery = json!({ "state": "idle" });
        if !state.pending.is_empty() {
            delivery = notify(&args.notify_send, &state.pending, false);
            if delivery.get("state").and_then(Value::as_str) == Some("sent") {
                for source in state.pending.keys() {
                    state
                        .sources
                        .insert(source.clone(), SourceState { last_alert: now });
                }
                state.pending.clear();
                atomic_json(&state_path, &state.to_json())?;
            }
        }

        let pending_sources: Vec<String> = state.pending.keys().cloned().collect();
        let oldest_pending: Value = state
            .pending
            .values()
            .map(|item| item.detected_at)
            .reduce(f64::min)
            .map(Value::from)
            .unwrap_or(Value::Null);

        status.insert("delivery".into(), delivery.clone());
        status.insert("oldest_pending_epoch".into(), oldest_pending);
        status.insert("pending_count".into(), json!(state.pending.len()));
        status.insert("pending_sources".into(), json!(pending_sources));
        atomic_json(&directory.join("status.json"), &Value::Object(status.clone()))?;

        if !detected.is_empty() {
            let sources_val: Vec<Value> = detected.iter().take(64).map(PendingAlert::to_json).collect();
            let event = json!({
                "checked_at": status.get("checked_at").cloned().unwrap_or(Value::Null),
                "counts_are_sampled_log_records": true,
                "delivery": delivery,
                "event": "repeated_firewall_refusals",
                "source_count": detected.len(),
                "sources": sources_val,
                "sources_omitted": detected.len().saturating_sub(64),
            });
            println!("{event}");
        }
        Ok(())
    })();

    match result {
        Ok(()) => 0,
        Err(err) => {
            let desc = err.to_string();
            eprintln!("network-access-monitor: {desc}");
            let _ = atomic_json(
                &directory.join("status.json"),
                &json!({
                    "checked_at": utc_time(now),
                    "checked_epoch": now,
                    "delivery": { "state": "unknown_due_to_error" },
                    "error": desc,
                }),
            );
            1
        }
    }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("network-access-monitor: error: {e}");
            std::process::exit(2);
        }
    };

    if args.test_notification {
        let result = notify(&args.notify_send, &BTreeMap::new(), true);
        println!(
            "{}",
            json!({
                "delivery": result,
                "event": "notification_test",
            })
        );
        let ok = result.get("state").and_then(Value::as_str) == Some("sent");
        std::process::exit(if ok { 0 } else { 1 });
    }

    std::process::exit(run_monitor(&args, now_epoch()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_record(ts_sec: u64, msg: &str) -> String {
        json!({
            "_TRANSPORT": "kernel",
            "MESSAGE": msg,
            "__REALTIME_TIMESTAMP": (ts_sec * 1_000_000).to_string(),
        })
        .to_string()
    }

    #[test]
    fn test_unicast_and_mac_validation() {
        assert_eq!(unicast_address("192.168.0.56").unwrap(), "192.168.0.56");
        assert!(unicast_address("127.0.0.1").is_err());
        assert!(unicast_address("224.0.0.1").is_err());
        assert!(unicast_address("255.255.255.255").is_err());
        assert!(unicast_address("::ffff:127.0.0.1").is_err());
        assert!(unicast_address("fe80::1%eth0").is_err());
        assert_eq!(
            validate_mac_address("02:AA:BB:CC:DD:EE").unwrap(),
            "02:aa:bb:cc:dd:ee"
        );
        assert!(validate_mac_address("48:b4:23:7d:d3").is_err());
        assert_eq!(
            source_mac("aa:bb:cc:dd:ee:ff:02:aa:bb:cc:dd:ee:08:00").as_deref(),
            Some("02:aa:bb:cc:dd:ee")
        );
        assert_eq!(source_mac("aa:bb"), None);
    }

    #[test]
    fn test_parse_and_evaluate_threshold_and_mute() {
        let now = 1_700_000_500.0;
        let mut lines = Vec::new();
        for p in [22, 80, 443] {
            lines.push(make_record(
                1_700_000_400,
                &format!(
                    "refused packet: IN=enp8s0 OUT= MAC=aa:bb:cc:dd:ee:ff:11:22:33:44:55:66:08:00 SRC=203.0.113.10 DST=192.168.0.2 PROTO=TCP DPT={p}"
                ),
            ));
        }
        for _ in 0..12 {
            lines.push(make_record(
                1_700_000_410,
                "refused packet: IN=enp8s0 OUT= MAC=aa:bb:cc:dd:ee:ff:02:aa:bb:cc:dd:ee:08:00 SRC=192.168.0.56 DST=192.168.0.2 PROTO=UDP DPT=5353",
            ));
        }

        let mut state = State::empty();
        let (detected, status) = evaluate(
            &mut state,
            &lines,
            now,
            &["02:aa:bb:cc:dd:ee".to_string()],
        );
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].source, "203.0.113.10");
        assert_eq!(detected[0].distinct_protocol_ports, 3);
        assert_eq!(status.get("muted_records_in_window").and_then(Value::as_u64), Some(12));
        assert_eq!(status.get("refused_records_in_window").and_then(Value::as_u64), Some(15));
    }

    #[test]
    fn test_time_formatting() {
        assert_eq!(utc_time(0.0), "1970-01-01T00:00:00+00:00");
        assert_eq!(jst_time_string(0.0), "1970-01-01 09:00:00 JST");
    }
}
