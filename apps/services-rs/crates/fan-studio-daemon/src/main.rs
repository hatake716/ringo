mod boot_profile;
mod core;
mod engine;
mod sha256;

use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::boot_profile::{load_boot_profile_from_file, BootProfile, BootProfileManager};
use crate::core::{validate_minimums, Controller, FanError, FanResult, Hardware};
use crate::engine::{validate_config, CurveEngine};

static STOP_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    STOP_FLAG.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
        // Ignore SIGPIPE so closed client sockets don't terminate the daemon
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// Detect duplicate keys in a flat top-level JSON object (for limits.json).
fn has_duplicate_top_level_keys(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let skip_ws = |idx: &mut usize| {
        while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
            *idx += 1;
        }
    };
    let parse_str = |idx: &mut usize| -> Option<String> {
        if *idx >= bytes.len() || bytes[*idx] != b'"' {
            return None;
        }
        let start = *idx;
        *idx += 1;
        while *idx < bytes.len() {
            let b = bytes[*idx];
            *idx += 1;
            if b == b'\\' {
                if *idx < bytes.len() {
                    *idx += 1;
                }
            } else if b == b'"' {
                return serde_json::from_str::<String>(&text[start..*idx]).ok();
            }
        }
        None
    };

    skip_ws(&mut i);
    if i >= bytes.len() || bytes[i] != b'{' {
        return false;
    }
    i += 1;
    let mut seen = HashSet::new();
    loop {
        skip_ws(&mut i);
        if i >= bytes.len() || bytes[i] == b'}' {
            return false;
        }
        let Some(key) = parse_str(&mut i) else {
            return false;
        };
        if !seen.insert(key) {
            return true;
        }
        skip_ws(&mut i);
        if i >= bytes.len() || bytes[i] != b':' {
            return false;
        }
        i += 1;
        // Skip value until top-level ',' or '}'
        let mut depth = 0usize;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => {
                    if parse_str(&mut i).is_none() {
                        return false;
                    }
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                b',' if depth == 0 => {
                    i += 1;
                    break;
                }
                _ => {}
            }
            i += 1;
        }
    }
}

fn load_minimums(path: &Path) -> FanResult<HashMap<String, i64>> {
    let raw = fs::read(path).map_err(|e| FanError(format!("Cannot load control minimums: {e}")))?;
    if raw.len() > 65536 {
        return Err(FanError("Control minimums file too large".into()));
    }
    let content = String::from_utf8(raw)
        .map_err(|e| FanError(format!("Cannot load control minimums: {e}")))?;
    if has_duplicate_top_level_keys(&content) {
        return Err(FanError("Duplicate control minimum ID".into()));
    }
    let val: Value = serde_json::from_str(&content)
        .map_err(|e| FanError(format!("Cannot load control minimums: {e}")))?;
    validate_minimums(&val)
}

fn notify_ready() -> bool {
    let Ok(sock_path) = env::var("NOTIFY_SOCKET") else {
        return true;
    };
    if sock_path.is_empty() {
        return true;
    }

    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return false;
        }
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;

        let path_bytes = sock_path.as_bytes();
        let max_len = addr.sun_path.len();
        let addr_len = if let Some(rest) = path_bytes.strip_prefix(b"@") {
            if 1 + rest.len() > max_len {
                libc::close(fd);
                return false;
            }
            addr.sun_path[0] = 0;
            for (i, &b) in rest.iter().enumerate() {
                addr.sun_path[1 + i] = b as libc::c_char;
            }
            std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + rest.len()
        } else {
            if path_bytes.len() >= max_len {
                libc::close(fd);
                return false;
            }
            for (i, &b) in path_bytes.iter().enumerate() {
                addr.sun_path[i] = b as libc::c_char;
            }
            addr.sun_path[path_bytes.len()] = 0;
            std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1
        };

        let payload = b"READY=1";
        let sent = libc::sendto(
            fd,
            payload.as_ptr() as *const libc::c_void,
            payload.len(),
            0,
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            addr_len as libc::socklen_t,
        );
        libc::close(fd);
        sent == payload.len() as isize
    }
}

fn peer_uid(stream: &UnixStream) -> Option<u32> {
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        );
        if rc == 0 {
            Some(cred.uid)
        } else {
            None
        }
    }
}

fn lookup_uid(username: &str) -> Option<u32> {
    let c_name = CString::new(username).ok()?;
    unsafe {
        let pw = libc::getpwnam(c_name.as_ptr());
        if pw.is_null() {
            None
        } else {
            Some((*pw).pw_uid)
        }
    }
}

fn lookup_gid(groupname: &str) -> Option<u32> {
    let c_name = CString::new(groupname).ok()?;
    unsafe {
        let gr = libc::getgrnam(c_name.as_ptr());
        if gr.is_null() {
            None
        } else {
            Some((*gr).gr_gid)
        }
    }
}

fn uid_in_group(uid: u32, groupname: &str) -> bool {
    let Ok(c_group) = CString::new(groupname) else {
        return false;
    };
    unsafe {
        let gr = libc::getgrnam(c_group.as_ptr());
        if gr.is_null() {
            return false;
        }
        let target_gid = (*gr).gr_gid;
        let mut members: Vec<String> = Vec::new();
        let mut mem_ptr = (*gr).gr_mem;
        if !mem_ptr.is_null() {
            while !(*mem_ptr).is_null() {
                let s = std::ffi::CStr::from_ptr(*mem_ptr)
                    .to_string_lossy()
                    .into_owned();
                members.push(s);
                mem_ptr = mem_ptr.add(1);
            }
        }
        let pw = libc::getpwuid(uid);
        if pw.is_null() {
            return false;
        }
        if (*pw).pw_gid == target_gid {
            return true;
        }
        if !(*pw).pw_name.is_null() {
            let uname = std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy();
            if members.iter().any(|m| m == uname.as_ref()) {
                return true;
            }
        }
        false
    }
}

fn is_authorized_uid(uid: u32, extra_allowed_uids: &HashSet<u32>) -> bool {
    uid == 0 || extra_allowed_uids.contains(&uid) || uid_in_group(uid, "wheel")
}

struct ServerState {
    controller: Controller,
    engine: CurveEngine,
    boot_manager: Option<BootProfileManager>,
    owner: Option<u64>,
    owner_last: f64,
    active_clients: usize,
    session_overrides: HashSet<String>,
    last_error: Option<String>,
    stopping: bool,
    notified: bool,
    notify_retry_at: f64,
    start_instant: Instant,
}

impl ServerState {
    fn monotonic_now(&self) -> f64 {
        self.start_instant.elapsed().as_secs_f64()
    }

    fn end_session(&mut self, now: f64) {
        self.owner = None;
        self.owner_last = 0.0;
        self.session_overrides.clear();
        if let Some(ref mut bm) = self.boot_manager {
            if !self.stopping && !STOP_FLAG.load(Ordering::SeqCst) {
                let empty = HashSet::new();
                bm.restore(&mut self.controller, &mut self.engine, None, &empty, now);
            }
        } else {
            self.engine.clear(None);
            self.controller.release_all();
        }
    }

    fn maybe_notify_ready(&mut self, now: f64) {
        if self.stopping || STOP_FLAG.load(Ordering::SeqCst) || self.notified {
            return;
        }
        if now < self.notify_retry_at {
            return;
        }
        if let Some(ref bm) = self.boot_manager {
            if !bm.ready(&mut self.controller, &self.engine, &self.session_overrides) {
                return;
            }
        }
        if notify_ready() {
            self.notified = true;
        } else {
            self.notify_retry_at = now + 1.0;
        }
    }

    fn snapshot_json(&mut self) -> Value {
        let mut s = self.controller.status_json();
        if let Some(obj) = s.as_object_mut() {
            obj.insert("curve_bindings".into(), self.engine.status_json());
            if let Some(ref err) = self.last_error {
                obj.insert("error".into(), json!(err));
            }
            if let Some(ref bm) = self.boot_manager {
                let sp = bm.status_json(&mut self.controller, &self.engine, &self.session_overrides);
                obj.insert("system_profile".into(), sp);
                let mut overrides: Vec<String> = self.session_overrides.iter().cloned().collect();
                overrides.sort();
                obj.insert("session_overrides".into(), json!(overrides));
            }
        }
        s
    }

    fn handle_request(&mut self, conn_id: u64, line: &[u8]) -> Value {
        let Ok(text) = std::str::from_utf8(line) else {
            return json!({ "data": null, "error": "Invalid JSON", "ok": false });
        };
        let Ok(req) = serde_json::from_str::<Value>(text) else {
            return json!({ "data": null, "error": "Invalid JSON", "ok": false });
        };
        let Some(obj) = req.as_object() else {
            return json!({ "data": null, "error": "Not a dict", "ok": false });
        };
        let Some(op) = obj.get("op").and_then(Value::as_str) else {
            return json!({ "data": null, "error": "op must be string", "ok": false });
        };

        let expected_keys: &[&str] = match op {
            "status" => &["op"],
            "set" => &["op", "id", "percent"],
            "release" => &["op", "id"],
            "release_all" => &["op"],
            "configure" => &["op", "id", "config"],
            _ => return json!({ "data": null, "error": "Unknown op", "ok": false }),
        };
        if obj.len() != expected_keys.len() || !expected_keys.iter().all(|k| obj.contains_key(*k)) {
            return json!({ "data": null, "error": "Invalid keys", "ok": false });
        }

        if STOP_FLAG.load(Ordering::SeqCst) || self.stopping {
            return json!({ "data": null, "error": "Server shutting down", "ok": false });
        }

        let now = self.monotonic_now();

        if op == "status" {
            let snapshot = self.snapshot_json();
            if self.owner == Some(conn_id) {
                self.owner_last = now;
            }
            return json!({ "data": snapshot, "error": null, "ok": true });
        }

        if self.boot_manager.is_some() {
            return self.handle_boot_request(conn_id, op, obj, now);
        }

        match op {
            "set" => {
                if self.owner.is_some() && self.owner != Some(conn_id) {
                    return json!({ "data": null, "error": "Not owner", "ok": false });
                }
                if self.owner.is_none() && self.controller.recovery_pending {
                    return json!({ "data": null, "error": "Recovery pending", "ok": false });
                }
                let Some(fan_id) = obj.get("id").and_then(Value::as_str) else {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                };
                if fan_id.is_empty() || fan_id.len() > 256 {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                }
                let pval = obj.get("percent").unwrap();
                if pval.is_boolean() {
                    return json!({ "data": null, "error": "Invalid percent", "ok": false });
                }
                let Some(percent) = pval.as_i64() else {
                    return json!({ "data": null, "error": "Invalid percent", "ok": false });
                };
                if let Err(e) = self.controller.validate_manual(fan_id, percent) {
                    return json!({ "data": null, "error": e.0, "ok": false });
                }
                if let Err(e) = self.controller.set_manual(fan_id, percent) {
                    if self.owner.is_none() {
                        self.engine.clear(None);
                        self.controller.release_all();
                        self.owner = None;
                        self.owner_last = 0.0;
                    }
                    return json!({ "data": null, "error": e.0, "ok": false });
                }
                self.engine.clear(Some(fan_id));
                self.owner = Some(conn_id);
                self.owner_last = now;
                let snapshot = self.snapshot_json();
                json!({ "data": snapshot, "error": null, "ok": true })
            }
            "configure" => {
                if self.owner.is_some() && self.owner != Some(conn_id) {
                    return json!({ "data": null, "error": "Not owner", "ok": false });
                }
                if self.owner.is_none() && self.controller.recovery_pending {
                    return json!({ "data": null, "error": "Recovery pending", "ok": false });
                }
                let Some(fan_id) = obj.get("id").and_then(Value::as_str) else {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                };
                if fan_id.is_empty() || fan_id.len() > 256 {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                }
                let cfg_val = obj.get("config").unwrap();
                if !cfg_val.is_object() {
                    return json!({ "data": null, "error": "Invalid config", "ok": false });
                }
                let min_p = self.controller.minimum_percent(fan_id);
                let canonical = match validate_config(cfg_val, min_p) {
                    Ok(c) => c,
                    Err(e) => return json!({ "data": null, "error": e.0, "ok": false }),
                };
                if let Err(e) = self
                    .engine
                    .configure(&mut self.controller, fan_id, canonical, now)
                {
                    if self.owner.is_none() {
                        self.engine.clear(None);
                        self.controller.release_all();
                        self.owner = None;
                        self.owner_last = 0.0;
                    }
                    return json!({ "data": null, "error": e.0, "ok": false });
                }
                self.owner = Some(conn_id);
                self.owner_last = now;
                let snapshot = self.snapshot_json();
                json!({ "data": snapshot, "error": null, "ok": true })
            }
            "release" => {
                if self.owner != Some(conn_id) {
                    return json!({ "data": null, "error": "Not owner", "ok": false });
                }
                let Some(fan_id) = obj.get("id").and_then(Value::as_str) else {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                };
                if fan_id.is_empty() || fan_id.len() > 256 {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                }
                self.engine.clear(Some(fan_id));
                self.controller.release(fan_id);
                let snapshot = self.snapshot_json();
                if self.controller.managed.is_empty() {
                    self.owner = None;
                    self.owner_last = 0.0;
                } else {
                    self.owner_last = now;
                }
                json!({ "data": snapshot, "error": null, "ok": true })
            }
            "release_all" => {
                if self.owner != Some(conn_id) {
                    return json!({ "data": null, "error": "Not owner", "ok": false });
                }
                self.engine.clear(None);
                self.controller.release_all();
                let snapshot = self.snapshot_json();
                if self.controller.managed.is_empty() {
                    self.owner = None;
                    self.owner_last = 0.0;
                } else {
                    self.owner_last = now;
                }
                json!({ "data": snapshot, "error": null, "ok": true })
            }
            _ => json!({ "data": null, "error": "Unknown op", "ok": false }),
        }
    }

    fn handle_boot_request(
        &mut self,
        conn_id: u64,
        op: &str,
        obj: &serde_json::Map<String, Value>,
        now: f64,
    ) -> Value {
        match op {
            "set" | "configure" => {
                if self.owner.is_some() && self.owner != Some(conn_id) {
                    return json!({ "data": null, "error": "Not owner", "ok": false });
                }
                if self.owner.is_none() && self.controller.recovery_pending {
                    return json!({ "data": null, "error": "Recovery pending", "ok": false });
                }
                let Some(fan_id) = obj.get("id").and_then(Value::as_str) else {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                };
                if fan_id.is_empty() || fan_id.len() > 256 {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                }

                let snap = self.controller.status_snapshot();
                if !snap.controls.iter().any(|c| c.id == fan_id) {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                }
                if snap.unsafe_state {
                    return json!({ "data": null, "error": "Unsafe", "ok": false });
                }

                if op == "set" {
                    let pval = obj.get("percent").unwrap();
                    if pval.is_boolean() {
                        return json!({ "data": null, "error": "Invalid percent", "ok": false });
                    }
                    let Some(percent) = pval.as_i64() else {
                        return json!({ "data": null, "error": "Invalid percent", "ok": false });
                    };
                    if let Err(e) = self.controller.validate_manual(fan_id, percent) {
                        return json!({ "data": null, "error": e.0, "ok": false });
                    }
                    if let Err(e) = self.controller.set_manual(fan_id, percent) {
                        if self.owner.is_none() {
                            if let Some(ref mut bm) = self.boot_manager {
                                let mut set = HashSet::new();
                                set.insert(fan_id.to_string());
                                let empty = HashSet::new();
                                bm.restore(
                                    &mut self.controller,
                                    &mut self.engine,
                                    Some(&set),
                                    &empty,
                                    now,
                                );
                            }
                            self.owner = None;
                            self.owner_last = 0.0;
                            self.session_overrides.clear();
                        }
                        return json!({ "data": null, "error": e.0, "ok": false });
                    }
                    self.engine.clear(Some(fan_id));
                    self.session_overrides.insert(fan_id.to_string());
                    self.owner = Some(conn_id);
                    self.owner_last = now;
                    let snapshot = self.snapshot_json();
                    json!({ "data": snapshot, "error": null, "ok": true })
                } else {
                    let cfg_val = obj.get("config").unwrap();
                    if !cfg_val.is_object() {
                        return json!({ "data": null, "error": "Invalid config", "ok": false });
                    }
                    let min_p = self.controller.minimum_percent(fan_id);
                    let canonical = match validate_config(cfg_val, min_p) {
                        Ok(c) => c,
                        Err(e) => return json!({ "data": null, "error": e.0, "ok": false }),
                    };
                    for s in &canonical.sources {
                        let Some(t) = snap.temperatures.iter().find(|t| &t.id == s) else {
                            return json!({ "data": null, "error": "Invalid source", "ok": false });
                        };
                        if !t.c.is_finite() || !(0.0..=150.0).contains(&t.c) {
                            return json!({ "data": null, "error": "Invalid source", "ok": false });
                        }
                    }
                    if let Err(e) =
                        self.engine
                            .configure(&mut self.controller, fan_id, canonical, now)
                    {
                        if self.owner.is_none() {
                            if let Some(ref mut bm) = self.boot_manager {
                                let mut set = HashSet::new();
                                set.insert(fan_id.to_string());
                                let empty = HashSet::new();
                                bm.restore(
                                    &mut self.controller,
                                    &mut self.engine,
                                    Some(&set),
                                    &empty,
                                    now,
                                );
                            }
                            self.owner = None;
                            self.owner_last = 0.0;
                            self.session_overrides.clear();
                        }
                        return json!({ "data": null, "error": e.0, "ok": false });
                    }
                    self.session_overrides.insert(fan_id.to_string());
                    self.owner = Some(conn_id);
                    self.owner_last = now;
                    let snapshot = self.snapshot_json();
                    json!({ "data": snapshot, "error": null, "ok": true })
                }
            }
            "release" => {
                if self.owner != Some(conn_id) {
                    return json!({ "data": null, "error": "Not owner", "ok": false });
                }
                let Some(fan_id) = obj.get("id").and_then(Value::as_str) else {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                };
                if fan_id.is_empty() || fan_id.len() > 256 {
                    return json!({ "data": null, "error": "Invalid id", "ok": false });
                }
                let mut remaining_overrides = self.session_overrides.clone();
                remaining_overrides.remove(fan_id);
                if let Some(ref mut bm) = self.boot_manager {
                    let mut set = HashSet::new();
                    set.insert(fan_id.to_string());
                    bm.restore(
                        &mut self.controller,
                        &mut self.engine,
                        Some(&set),
                        &remaining_overrides,
                        now,
                    );
                }
                self.session_overrides.remove(fan_id);
                if !self.session_overrides.is_empty() {
                    self.owner_last = now;
                } else {
                    self.owner = None;
                    self.owner_last = 0.0;
                }
                let snapshot = self.snapshot_json();
                json!({ "data": snapshot, "error": null, "ok": true })
            }
            "release_all" => {
                if self.owner != Some(conn_id) {
                    return json!({ "data": null, "error": "Not owner", "ok": false });
                }
                self.end_session(now);
                let snapshot = self.snapshot_json();
                json!({ "data": snapshot, "error": null, "ok": true })
            }
            _ => json!({ "data": null, "error": "Unknown op", "ok": false }),
        }
    }
}

fn send_response(stream: &mut UnixStream, resp: &Value) -> bool {
    let Ok(mut text) = serde_json::to_string(resp) else {
        return false;
    };
    text.push('\n');
    let bytes = text.as_bytes();
    if bytes.len() > 1024 * 1024 {
        return false;
    }
    stream.write_all(bytes).is_ok()
}

fn client_worker(mut stream: UnixStream, conn_id: u64, state: Arc<Mutex<ServerState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];

    while !STOP_FLAG.load(Ordering::SeqCst) {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);
                while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buffer.drain(..pos).collect();
                    buffer.remove(0); // remove '\n'

                    if line.len() > 4096 {
                        let _ = send_response(
                            &mut stream,
                            &json!({ "data": null, "error": "Line too long", "ok": false }),
                        );
                        cleanup_client(conn_id, &state);
                        return;
                    }
                    if STOP_FLAG.load(Ordering::SeqCst) {
                        break;
                    }
                    let resp = {
                        let mut guard = state.lock().unwrap();
                        guard.handle_request(conn_id, &line)
                    };
                    if !send_response(&mut stream, &resp) {
                        cleanup_client(conn_id, &state);
                        return;
                    }
                }
                if buffer.len() > 4096 {
                    let _ = send_response(
                        &mut stream,
                        &json!({ "data": null, "error": "Buffer overflow", "ok": false }),
                    );
                    break;
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    cleanup_client(conn_id, &state);
}

fn cleanup_client(conn_id: u64, state: &Arc<Mutex<ServerState>>) {
    let mut guard = state.lock().unwrap();
    if guard.owner == Some(conn_id) {
        let now = guard.monotonic_now();
        guard.end_session(now);
    }
    guard.active_clients = guard.active_clients.saturating_sub(1);
}

fn serve(
    controller: Controller,
    socket_path: &Path,
    allowed_uids: HashSet<u32>,
    boot_profile: Option<BootProfile>,
) -> FanResult<()> {
    let _ = fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path).map_err(|e| FanError(e.to_string()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o660))
        .map_err(|e| FanError(e.to_string()))?;

    if unsafe { libc::geteuid() } == 0 {
        if let Some(wheel_gid) = lookup_gid("wheel") {
            if let Ok(c_path) = CString::new(socket_path.to_string_lossy().as_bytes()) {
                unsafe {
                    libc::chown(c_path.as_ptr(), 0, wheel_gid);
                }
            }
        }
    }

    listener
        .set_nonblocking(true)
        .map_err(|e| FanError(e.to_string()))?;

    let state = Arc::new(Mutex::new(ServerState {
        controller,
        engine: CurveEngine::new(),
        boot_manager: boot_profile.map(BootProfileManager::new),
        owner: None,
        owner_last: 0.0,
        active_clients: 0,
        session_overrides: HashSet::new(),
        last_error: None,
        stopping: false,
        notified: false,
        notify_retry_at: 0.0,
        start_instant: Instant::now(),
    }));

    {
        let mut guard = state.lock().unwrap();
        if guard.boot_manager.is_none() {
            let now = guard.monotonic_now();
            guard.maybe_notify_ready(now);
        }
    }

    let next_conn_id = AtomicU64::new(1);
    let mut last_tick = -1.0f64;
    let mut last_lease_check = -1.0f64;

    let mut pfd = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };

    while !STOP_FLAG.load(Ordering::SeqCst) {
        let now = {
            let guard = state.lock().unwrap();
            guard.monotonic_now()
        };

        if now - last_tick >= 0.5 {
            last_tick = now;
            let mut guard = state.lock().unwrap();
            let ServerState {
                ref mut controller,
                ref mut engine,
                ref mut boot_manager,
                ref session_overrides,
                ..
            } = *guard;
            engine.tick(controller, now);
            if let Some(ref mut bm) = boot_manager {
                bm.tick(controller, engine, session_overrides, now);
            }
            guard.maybe_notify_ready(now);
        }

        if now - last_lease_check >= 0.5 {
            last_lease_check = now;
            let mut guard = state.lock().unwrap();
            if guard.owner.is_some() && (now - guard.owner_last) > 6.0 {
                guard.end_session(now);
            }
        }

        // Wait until next scheduled tick (clamped to 50..=500ms) instead of waking mid-interval.
        let wait_ms = ((0.5 - (now - last_tick)).clamp(0.05, 0.5) * 1000.0).ceil() as libc::c_int;
        pfd.revents = 0;
        let ready = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if ready <= 0 {
            continue;
        }

        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    let Some(uid) = peer_uid(&stream) else {
                        continue;
                    };
                    if !is_authorized_uid(uid, &allowed_uids) {
                        continue;
                    }
                    let accepted = {
                        let mut guard = state.lock().unwrap();
                        if guard.active_clients >= 8 {
                            false
                        } else {
                            guard.active_clients += 1;
                            true
                        }
                    };
                    if !accepted {
                        continue;
                    }
                    let conn_id = next_conn_id.fetch_add(1, Ordering::Relaxed);
                    let st = Arc::clone(&state);
                    thread::spawn(move || client_worker(stream, conn_id, st));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    // Shutdown
    drop(listener);
    {
        let mut guard = state.lock().unwrap();
        guard.stopping = true;
        guard.engine.clear(None);
        guard.controller.release_all();
    }
    thread::sleep(Duration::from_millis(200));
    let _ = fs::remove_file(socket_path);
    Ok(())
}

struct DaemonLock {
    file: File,
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() == 1 && args[0] == "--check" {
        let snap = Hardware::new(PathBuf::from("/sys/class/hwmon")).snapshot();
        println!("{}", snap.to_json());
        return;
    }

    let mut profile_file: Option<PathBuf> = None;
    let mut profile_name: Option<String> = None;
    let mut limits_file: Option<PathBuf> = None;
    let mut allowed_users: Vec<String> = Vec::new();
    let mut recover = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limits-file" => {
                if i + 1 >= args.len() || limits_file.is_some() {
                    eprintln!("Missing or duplicate limits file");
                    std::process::exit(1);
                }
                limits_file = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--profile-file" => {
                if i + 1 >= args.len() {
                    eprintln!("Missing profile file");
                    std::process::exit(1);
                }
                profile_file = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--profile" => {
                if i + 1 >= args.len() {
                    eprintln!("Missing profile name");
                    std::process::exit(1);
                }
                profile_name = Some(args[i + 1].clone());
                i += 2;
            }
            "--allowed-user" => {
                if i + 1 >= args.len() {
                    eprintln!("Missing allowed user");
                    std::process::exit(1);
                }
                allowed_users.push(args[i + 1].clone());
                i += 2;
            }
            "--recover" => {
                recover = true;
                i += 1;
            }
            _ => {
                eprintln!("Unknown args");
                std::process::exit(1);
            }
        }
    }

    if !recover && (profile_file.is_some() != profile_name.is_some()) {
        eprintln!("Unknown args");
        std::process::exit(1);
    }

    if unsafe { libc::geteuid() } != 0 {
        eprintln!("Root required");
        std::process::exit(1);
    }

    let minimums = match limits_file {
        Some(ref path) => match load_minimums(path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        },
        None => HashMap::new(),
    };

    let boot_profile = if !recover {
        if let (Some(ref pfile), Some(ref pname)) = (&profile_file, &profile_name) {
            match load_boot_profile_from_file(pfile, pname) {
                Ok(bp) => Some(bp),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        } else {
            None
        }
    } else {
        None
    };

    let lock_file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open("/run/fan-studio/daemon.lock")
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        eprintln!("Daemon already running");
        std::process::exit(1);
    }
    let _lock = DaemonLock { file: lock_file };

    let mut ctrl = Controller::new(
        Hardware::new(PathBuf::from("/sys/class/hwmon")),
        PathBuf::from("/var/lib/fan-studio"),
        None,
        minimums,
    );

    if recover {
        ctrl.release_all();
        let failed =
            !ctrl.managed.is_empty() || ctrl.recovery_pending || ctrl.journal_error.is_some();
        std::process::exit(if failed { 1 } else { 0 });
    }

    let mut allowed_uids = HashSet::new();
    allowed_uids.insert(0);
    for user in &allowed_users {
        if let Some(uid) = lookup_uid(user) {
            allowed_uids.insert(uid);
        } else {
            eprintln!("Warning: allowed user '{user}' not found; wheel group members remain authorized");
        }
    }

    install_signal_handlers();

    if let Err(e) = serve(
        ctrl,
        Path::new("/run/fan-studio/control.sock"),
        allowed_uids,
        boot_profile,
    ) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_duplicate_key_detection() {
        assert!(!has_duplicate_top_level_keys(r#"{"a": 50, "b": 60}"#));
        assert!(has_duplicate_top_level_keys(r#"{"a": 50, "a": 60}"#));
    }

    #[test]
    fn test_load_real_profiles_json() {
        let path = Path::new("/etc/nixos/restore/fan-studio/profiles.json");
        if path.is_file() {
            let bp = load_boot_profile_from_file(path, "CPU・吸気 静音・性能両立").unwrap();
            assert_eq!(bp.assignments.len(), 3);
        }
    }

    #[test]
    fn test_curve_validation_and_interpolation() {
        let cfg = json!({
            "type": "graph",
            "sources": ["cpu"],
            "mix": "max",
            "points": [[30, 50], [50, 55], [75, 100]],
            "hysteresis": 2.0,
            "rise_delay": 2.0,
            "fall_delay": 5.0,
            "step_up": 25.0,
            "step_down": 8.0,
            "max_percent": 100.0
        });
        let c = validate_config(&cfg, 30).unwrap();
        assert_eq!(CurveEngine::interpolate(&c.points, 25.0), 50.0);
        assert_eq!(CurveEngine::interpolate(&c.points, 40.0), 52.5);
        assert_eq!(CurveEngine::interpolate(&c.points, 80.0), 100.0);
        // Reject below minimum
        assert!(validate_config(&cfg, 60).is_err());
    }

    #[test]
    fn test_generic_hwmon_intel_it87_and_wheel_auth() {
        let base = std::env::temp_dir().join(format!("fan-daemon-hw-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let hwmon_dir = base.join("class/hwmon");
        let coretemp = hwmon_dir.join("hwmon0");
        let it87 = hwmon_dir.join("hwmon1");
        let gpu = hwmon_dir.join("hwmon2");
        fs::create_dir_all(&coretemp).unwrap();
        fs::create_dir_all(&it87).unwrap();
        fs::create_dir_all(&gpu).unwrap();

        fs::write(coretemp.join("name"), "coretemp").unwrap();
        fs::write(coretemp.join("temp1_label"), "Package id 0").unwrap();
        fs::write(coretemp.join("temp1_input"), "56000").unwrap();
        fs::write(coretemp.join("temp1_crit"), "100000").unwrap();

        fs::write(it87.join("name"), "it8688").unwrap();
        fs::write(it87.join("fan1_input"), "1100").unwrap();
        fs::write(it87.join("fan8_input"), "800").unwrap();
        fs::write(it87.join("pwm1"), "128").unwrap();
        fs::write(it87.join("pwm1_enable"), "2").unwrap();
        fs::write(it87.join("pwm8"), "190").unwrap();
        fs::write(it87.join("pwm8_enable"), "1").unwrap();

        fs::write(gpu.join("name"), "i915").unwrap();
        fs::write(gpu.join("temp1_label"), "pkg").unwrap();
        fs::write(gpu.join("temp1_input"), "48000").unwrap();
        fs::write(gpu.join("pwm1"), "128").unwrap();
        fs::write(gpu.join("pwm1_enable"), "2").unwrap();

        let snap = Hardware::new(hwmon_dir).snapshot();
        assert_eq!(snap.cpu_c, Some(56.0));
        assert!(!snap.unsafe_state);
        assert_eq!(snap.chips.len(), 1);
        assert_eq!(snap.chips[0].name, "it8688");
        assert_eq!(snap.controls.len(), 2);
        assert_eq!(snap.controls[1].channel, 8);
        assert_eq!(snap.fans.len(), 2);
        assert!(snap.temperatures.iter().any(|t| t.id == "cpu"));
        assert!(snap.temperatures.iter().any(|t| t.id.ends_with("-edge")));

        // UID 0 is always authorized even without any --allowed-user
        assert!(is_authorized_uid(0, &HashSet::new()));
        let _ = fs::remove_dir_all(&base);
    }
}
