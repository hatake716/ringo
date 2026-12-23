use std::collections::{HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

const RETENTION_DAYS: i64 = 30;
const ALERT_COOLDOWN_SECONDS: f64 = 86400.0;

fn is_well_known_port(port: u16) -> bool {
    matches!(
        port,
        443 | 80 | 53 | 5228 | 5229 | 5223 | 3478 | 5349 | 22 | 1716
    )
}

fn utc_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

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

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + (doe as i64) - 719468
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

fn utc_iso(epoch: f64) -> String {
    let (y, mo, d, h, mi, s, us) = split_epoch(epoch, 0);
    if us == 0 {
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+00:00")
    } else {
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{us:06}+00:00")
    }
}

fn utc_date_str(epoch: f64) -> String {
    let (y, mo, d, _, _, _, _) = split_epoch(epoch, 0);
    format!("{y:04}-{mo:02}-{d:02}")
}

fn jst_time_string(epoch: f64) -> String {
    let (y, mo, d, h, mi, s, _) = split_epoch(epoch, 9 * 3600);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} JST")
}

fn parse_yyyy_mm_dd(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: u32 = parts[1].parse().ok()?;
    let d: u32 = parts[2].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // Validate roundtrip to reject dates like 2026-02-31
    if civil_from_days(days) != (y, m, d) {
        return None;
    }
    Some((days * 86400) as f64)
}

fn is_loopback(ip: &str) -> bool {
    IpAddr::from_str(ip).map(|a| a.is_loopback()).unwrap_or(false)
}

fn is_v4_private_or_special(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_documentation()
        // 192.0.0.0/24 (IETF protocol assignments)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        // 198.18.0.0/15 (benchmarking)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        // 240.0.0.0/4 (reserved)
        || o[0] >= 240
}

fn is_v6_private_or_special(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_v4_private_or_special(v4);
    }
    let segs = v6.segments();
    v6.is_loopback()
        || v6.is_multicast()
        || v6.is_unspecified()
        // fc00::/7 (unique local)
        || (segs[0] & 0xfe00) == 0xfc00
        // fe80::/10 (link-local)
        || (segs[0] & 0xffc0) == 0xfe80
        // 2001:db8::/32 (documentation)
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        // 100::/64 (discard-only)
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0)
}

fn is_private(ip: &str) -> bool {
    match IpAddr::from_str(ip) {
        Ok(IpAddr::V4(v4)) => is_v4_private_or_special(v4),
        Ok(IpAddr::V6(v6)) => is_v6_private_or_special(v6),
        Err(_) => true,
    }
}

fn is_cgnat(ip: &str) -> bool {
    match IpAddr::from_str(ip) {
        Ok(IpAddr::V4(v4)) => {
            let o = v4.octets();
            o[0] == 100 && (o[1] & 0xc0) == 64
        }
        _ => false,
    }
}

fn parse_ss_output(text: &str) -> Vec<(String, u16)> {
    let mut connections = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("Recv-Q") {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let peer_raw = parts[3];
        let (ip, port_str) = if let Some(rest) = peer_raw.strip_prefix('[') {
            let Some(bracket_end) = rest.find(']') else {
                continue;
            };
            let ip = &rest[..bracket_end];
            let port_part = &rest[bracket_end + 1..];
            let port_str = port_part.strip_prefix(':').unwrap_or(port_part);
            (ip, port_str)
        } else {
            let Some((ip, port_str)) = peer_raw.rsplit_once(':') else {
                continue;
            };
            (ip, port_str)
        };
        let Ok(port) = port_str.parse::<u16>() else {
            continue;
        };
        if is_loopback(ip) {
            continue;
        }
        connections.push((ip.to_string(), port));
    }
    connections
}

fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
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

fn run_ss(ss_cmd: &Path) -> Vec<(String, u16)> {
    let mut connections = Vec::new();
    for state in ["established", "syn-sent"] {
        let mut cmd = Command::new(ss_cmd);
        cmd.args(["-tn", "state", state]);
        if let Ok((0, stdout, _)) = run_command_with_timeout(cmd, Duration::from_secs(10)) {
            connections.extend(parse_ss_output(&stdout));
        }
    }
    connections
}

struct LockGuard {
    file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

enum LockError {
    WouldBlock,
    Io(std::io::Error),
}

fn acquire_state_lock(directory: &Path) -> Result<LockGuard, LockError> {
    fs::create_dir_all(directory).map_err(LockError::Io)?;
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
    Ok(LockGuard { file })
}

fn load_baseline(state_dir: &Path) -> Value {
    let path = state_dir.join("baseline.json");
    let mut data = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| if v.is_object() { Some(v) } else { None })
        .unwrap_or_else(|| Value::Object(Map::new()));

    let obj = data.as_object_mut().unwrap();
    if !obj.get("destinations").map(Value::is_object).unwrap_or(false) {
        obj.insert("destinations".into(), Value::Object(Map::new()));
    }
    if !obj.contains_key("first_run") {
        obj.insert("first_run".into(), Value::Bool(true));
    }
    data
}

fn save_json(path: &Path, data: &Value) -> Result<(), std::io::Error> {
    let dir_path = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent"))?;
    fs::create_dir_all(dir_path)?;
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = dir_path.join(format!(".tmp_{pid}_{nanos}.json"));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        let rendered = serde_json::to_string(data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        f.write_all(rendered.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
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

fn write_daily_log(
    state_dir: &Path,
    now: f64,
    connections: &[(String, u16)],
    suspicious: &[(String, u16)],
) -> Result<PathBuf, std::io::Error> {
    let log_dir = state_dir.join("logs");
    fs::create_dir_all(&log_dir)?;
    let today = utc_date_str(now);
    let log_path = log_dir.join(format!("{today}.jsonl"));

    let suspicious_entries: Vec<Value> = suspicious
        .iter()
        .map(|(ip, port)| json!({ "ip": ip, "port": port }))
        .collect();
    let all_connections: Vec<Value> = connections
        .iter()
        .take(128)
        .map(|(ip, port)| json!({ "ip": ip, "port": port }))
        .collect();
    let entry = json!({
        "all_connections": all_connections,
        "checked_at": utc_iso(now),
        "connections": connections.len(),
        "suspicious": suspicious.len(),
        "suspicious_entries": suspicious_entries,
    });

    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    writeln!(f, "{entry}")?;
    f.flush()?;
    f.sync_all()?;
    Ok(log_path)
}

fn prune_logs(state_dir: &Path, now: f64) -> usize {
    let log_dir = state_dir.join("logs");
    let Ok(entries) = fs::read_dir(&log_dir) else {
        return 0;
    };
    let cutoff = now - (RETENTION_DAYS * 86400) as f64;
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(file_time) = parse_yyyy_mm_dd(stem) {
            if file_time < cutoff && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn is_suspicious(ip: &str, port: u16, destinations: &Map<String, Value>) -> bool {
    if is_private(ip) || is_cgnat(ip) {
        return false;
    }
    let key = format!("{ip}:{port}");
    if !destinations.contains_key(&key) {
        return true;
    }
    if !is_well_known_port(port) {
        let prefix = format!("{ip}:");
        let new_port = !destinations
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .any(|k| k == &key);
        if new_port {
            return true;
        }
    }
    false
}

fn should_alert(ip: &str, destinations: &Map<String, Value>, now: f64) -> bool {
    let key = format!("{ip}:alert");
    let last_alert = destinations
        .get(&key)
        .and_then(|v| v.get("last_alert_epoch"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    (now - last_alert) > ALERT_COOLDOWN_SECONDS
}

fn update_baseline(destinations: &mut Map<String, Value>, connections: &[(String, u16)], now: f64) {
    let iso = utc_iso(now);
    for (ip, port) in connections {
        if is_private(ip) || is_cgnat(ip) {
            continue;
        }
        let key = format!("{ip}:{port}");
        destinations
            .entry(key)
            .or_insert_with(|| json!({ "first_seen": iso }));
    }
}

fn notify(notify_send: &Path, new_destinations: &[(String, u16)], now: f64) -> Value {
    let uid = unsafe { libc::getuid() };
    let bus = PathBuf::from(format!("/run/user/{uid}/bus"));
    let is_sock = fs::metadata(&bus)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false);
    if !is_sock {
        return json!({ "state": "no_session_bus" });
    }

    let title = "アウトバウンド監視：新しい宛先を検知";
    let mut lines: Vec<String> = new_destinations
        .iter()
        .take(5)
        .map(|(ip, port)| format!("  {ip}:{port}"))
        .collect();
    if new_destinations.len() > 5 {
        lines.push(format!("  ほか {} 件", new_destinations.len() - 5));
    }
    let mut body = lines.join("\n");
    body.push_str(&format!("\n検知時刻：{}", jst_time_string(now)));
    body.push_str("\n未知の外部宛先への送信です。確認してください。");

    let mut cmd = Command::new(notify_send);
    cmd.args([
        "--app-name=Outbound Monitor",
        "--urgency=normal",
        "--expire-time=30000",
        title,
        &body,
    ]);
    cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", bus.display()));
    if let Some(parent) = bus.parent() {
        cmd.env("XDG_RUNTIME_DIR", parent);
    }

    match run_command_with_timeout(cmd, Duration::from_secs(10)) {
        Err(e) => {
            let detail: String = e.chars().take(200).collect();
            json!({ "detail": detail, "state": "failed" })
        }
        Ok((code, _, stderr)) if code != 0 => {
            let detail: String = stderr.chars().take(200).collect();
            json!({ "detail": detail, "state": "failed" })
        }
        Ok(_) => json!({ "count": new_destinations.len(), "state": "sent" }),
    }
}

struct Args {
    state_dir: PathBuf,
    ss: PathBuf,
    notify_send: PathBuf,
    no_notify: bool,
    test_notification: bool,
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(env::args().skip(1))
}

fn parse_args_from<I, S>(iter: I) -> Result<Args, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut state_dir = PathBuf::from("/var/lib/outbound-monitor");
    let mut ss = PathBuf::from("/run/current-system/sw/bin/ss");
    let mut notify_send = PathBuf::from("/run/current-system/sw/bin/notify-send");
    let mut no_notify = false;
    let mut test_notification = false;

    let mut it = iter.into_iter().map(Into::into);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--state-dir" => {
                let v = it.next().ok_or("--state-dir requires a value")?;
                state_dir = PathBuf::from(v);
            }
            "--ss" => {
                let v = it.next().ok_or("--ss requires a value")?;
                ss = PathBuf::from(v);
            }
            "--notify-send" => {
                let v = it.next().ok_or("--notify-send requires a value")?;
                notify_send = PathBuf::from(v);
            }
            "--no-notify" => {
                no_notify = true;
            }
            "--test-notification" => {
                test_notification = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: outbound-monitor [--state-dir PATH] [--ss PATH] [--notify-send PATH] [--no-notify] [--test-notification]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unrecognized argument: {other}")),
        }
    }

    for (name, path) in [
        ("--ss", &ss),
        ("--notify-send", &notify_send),
        ("--state-dir", &state_dir),
    ] {
        if !path.is_absolute() {
            return Err(format!("{name} must be an absolute path"));
        }
    }

    Ok(Args {
        state_dir,
        ss,
        notify_send,
        no_notify,
        test_notification,
    })
}

fn run_monitor(args: &Args, now: f64) -> i32 {
    let state_dir = &args.state_dir;
    let _lock = match acquire_state_lock(state_dir) {
        Ok(guard) => guard,
        Err(LockError::WouldBlock) => return 0,
        Err(LockError::Io(err)) => {
            eprintln!("outbound-monitor: lock error: {err}");
            return 1;
        }
    };

    let mut baseline = load_baseline(state_dir);
    let connections = run_ss(&args.ss);

    let first_run = baseline
        .get("first_run")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if first_run {
        {
            let dests = baseline
                .get_mut("destinations")
                .and_then(Value::as_object_mut)
                .unwrap();
            update_baseline(dests, &connections, now);
        }
        baseline
            .as_object_mut()
            .unwrap()
            .insert("first_run".into(), Value::Bool(false));
        if let Err(e) = save_json(&state_dir.join("baseline.json"), &baseline) {
            eprintln!("outbound-monitor: failed to save baseline: {e}");
            return 1;
        }
        let _ = write_daily_log(state_dir, now, &connections, &[]);
        prune_logs(state_dir, now);
        println!(
            "{}",
            json!({
                "checked_at": utc_iso(now),
                "connections_captured": connections.len(),
                "event": "baseline_seeded",
            })
        );
        return 0;
    }

    let mut seen_in_scan: HashSet<(String, u16)> = HashSet::new();
    let mut suspicious: Vec<(String, u16)> = Vec::new();
    {
        let dests = baseline
            .get("destinations")
            .and_then(Value::as_object)
            .unwrap();
        for (ip, port) in &connections {
            if is_suspicious(ip, *port, dests) {
                if !should_alert(ip, dests, now) {
                    continue;
                }
                let key = (ip.clone(), *port);
                if seen_in_scan.insert(key.clone()) {
                    suspicious.push(key);
                }
            }
        }
    }

    if let Err(e) = write_daily_log(state_dir, now, &connections, &suspicious) {
        eprintln!("outbound-monitor: failed to write daily log: {e}");
        return 1;
    }

    let mut delivery = json!({ "state": "idle" });
    if !suspicious.is_empty() {
        delivery = if args.no_notify {
            json!({ "state": "disabled" })
        } else {
            notify(&args.notify_send, &suspicious, now)
        };
        let iso = utc_iso(now);
        let dests = baseline
            .get_mut("destinations")
            .and_then(Value::as_object_mut)
            .unwrap();
        for (ip, port) in &suspicious {
            let key = format!("{ip}:{port}");
            dests
                .entry(key)
                .or_insert_with(|| json!({ "first_seen": iso }));
            let alert_key = format!("{ip}:alert");
            dests.insert(alert_key, json!({ "last_alert_epoch": now }));
        }
    }

    {
        let dests = baseline
            .get_mut("destinations")
            .and_then(Value::as_object_mut)
            .unwrap();
        update_baseline(dests, &connections, now);
    }
    if let Err(e) = save_json(&state_dir.join("baseline.json"), &baseline) {
        eprintln!("outbound-monitor: failed to save baseline: {e}");
        return 1;
    }

    let pruned = prune_logs(state_dir, now);

    if !suspicious.is_empty() {
        let susp_json: Vec<Value> = suspicious
            .iter()
            .take(32)
            .map(|(ip, port)| json!({ "ip": ip, "port": port }))
            .collect();
        println!(
            "{}",
            json!({
                "checked_at": utc_iso(now),
                "delivery": delivery,
                "event": "new_outbound_destinations",
                "suspicious": susp_json,
                "suspicious_count": suspicious.len(),
            })
        );
    } else if pruned > 0 {
        println!(
            "{}",
            json!({
                "checked_at": utc_iso(now),
                "event": "log_pruned",
                "removed_files": pruned,
            })
        );
    }

    0
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("outbound-monitor: error: {e}");
            std::process::exit(2);
        }
    };

    if args.test_notification {
        let dests = vec![("10.99.99.99".to_string(), 443)];
        let result = notify(&args.notify_send, &dests, utc_now());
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

    std::process::exit(run_monitor(&args, utc_now()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_ss_output() {
        let sample = "\
Recv-Q Send-Q Local Address:Port Peer Address:Port
0      0      192.168.0.2:50000  1.1.1.1:443
0      0      127.0.0.1:50001    127.0.0.1:8080
0      0      [2001:db8::1]:4000 [2606:4700:4700::1111]:443
";
        let conns = parse_ss_output(sample);
        assert_eq!(
            conns,
            vec![
                ("1.1.1.1".to_string(), 443),
                ("2606:4700:4700::1111".to_string(), 443),
            ]
        );
    }

    #[test]
    fn test_ip_classification() {
        assert!(is_private("192.168.1.1"));
        assert!(is_private("10.0.0.1"));
        assert!(is_private("172.16.5.1"));
        assert!(is_private("fe80::1"));
        assert!(is_private("fd12::1"));
        assert!(!is_private("1.1.1.1"));
        assert!(is_cgnat("100.64.0.1"));
        assert!(is_cgnat("100.127.255.254"));
        assert!(!is_cgnat("100.20.11.224"));
    }

    #[test]
    fn test_date_parsing_for_pruning() {
        assert_eq!(parse_yyyy_mm_dd("1970-01-01"), Some(0.0));
        assert_eq!(parse_yyyy_mm_dd("2026-02-31"), None);
        assert_eq!(parse_yyyy_mm_dd("invalid"), None);
    }

    #[test]
    fn test_parse_args_no_notify() {
        let default_args = parse_args_from(Vec::<String>::new()).unwrap();
        assert!(!default_args.no_notify);

        let disabled_args = parse_args_from(["--no-notify"]).unwrap();
        assert!(disabled_args.no_notify);
    }

    #[test]
    fn test_run_monitor_no_notify_skips_notify_and_records_logs() {
        use std::os::unix::fs::PermissionsExt;

        let base_dir = std::env::temp_dir()
            .join(format!("outbound-monitor-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        let state_dir = base_dir.join("state");
        fs::create_dir_all(&state_dir).unwrap();

        save_json(
            &state_dir.join("baseline.json"),
            &json!({
                "destinations": {},
                "first_run": false
            }),
        )
        .unwrap();

        let fake_ss = base_dir.join("ss");
        {
            let mut f = File::create(&fake_ss).unwrap();
            writeln!(f, "#!/bin/sh").unwrap();
            writeln!(
                f,
                "echo 'Recv-Q Send-Q Local Address:Port Peer Address:Port'"
            )
            .unwrap();
            writeln!(f, "echo '0 0 192.168.0.2:50000 1.1.1.1:443'").unwrap();
        }
        fs::set_permissions(&fake_ss, fs::Permissions::from_mode(0o755)).unwrap();

        let marker = base_dir.join("notified");
        let fake_notify = base_dir.join("notify-send");
        {
            let mut f = File::create(&fake_notify).unwrap();
            writeln!(f, "#!/bin/sh").unwrap();
            writeln!(f, "touch \"{}\"", marker.display()).unwrap();
        }
        fs::set_permissions(&fake_notify, fs::Permissions::from_mode(0o755)).unwrap();

        let args = Args {
            state_dir: state_dir.clone(),
            ss: fake_ss,
            notify_send: fake_notify,
            no_notify: true,
            test_notification: false,
        };

        let now = 1_765_800_000.0;
        let code = run_monitor(&args, now);
        assert_eq!(code, 0);
        assert!(!marker.exists(), "notify-send should not be invoked when --no-notify is set");

        let log_path = state_dir
            .join("logs")
            .join(format!("{}.jsonl", utc_date_str(now)));
        let log_content = fs::read_to_string(&log_path).unwrap();
        let log_entry: Value = serde_json::from_str(log_content.trim()).unwrap();
        assert_eq!(log_entry["suspicious"], 1);
        assert_eq!(log_entry["suspicious_entries"][0]["ip"], "1.1.1.1");
        assert_eq!(log_entry["suspicious_entries"][0]["port"], 443);

        let baseline_content = fs::read_to_string(state_dir.join("baseline.json")).unwrap();
        let baseline: Value = serde_json::from_str(&baseline_content).unwrap();
        assert!(baseline["destinations"].get("1.1.1.1:443").is_some());
        assert!(baseline["destinations"].get("1.1.1.1:alert").is_some());

        let _ = fs::remove_dir_all(&base_dir);
    }
}
