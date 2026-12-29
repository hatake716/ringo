//! Spotify Soloist 常駐プロセス管理、全二重 RFC 6455 WebSocket クライアント、
//! PipeWire (`pw-dump` / `pactl`) オーディオ出力ルーティング。

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rand::RngCore;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use crate::config::AppPaths;
use crate::protocol::AudioDevice;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const SOLOIST_DEVICE_NAME: &str = "ミュージック";
const MAX_WS_FRAME: usize = 1024 * 1024;
const MAX_STDERR_BYTES: usize = 2048;
const DEFAULT_STOP_IDLE_SECS: u64 = 45;
const DEFAULT_PAUSE_IDLE_SECS: u64 = 180;

fn playable_uri_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^spotify:(track|episode):[A-Za-z0-9]+$").unwrap())
}

// ---------------------------------------------------------------------------
// PipeWire / pactl デバイス一覧・ルーティング

#[derive(Debug, Deserialize)]
struct PwObject {
    id: Option<u64>,
    #[serde(rename = "type")]
    obj_type: Option<String>,
    info: Option<PwInfo>,
}

#[derive(Debug, Deserialize)]
struct PwInfo {
    props: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Deserialize)]
struct SinkInput {
    index: Option<i64>,
    properties: Option<BTreeMap<String, Value>>,
}

fn json_val_as_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn pw_dump_node_serials(graph_json: &[u8], pid: u32) -> Result<HashSet<String>, String> {
    let objs: Vec<PwObject> =
        serde_json::from_slice(graph_json).map_err(|e| format!("pw-dump JSON 解析失敗: {e}"))?;
    let pid_str = pid.to_string();
    let mut client_ids = HashSet::new();

    for obj in &objs {
        if obj.obj_type.as_deref() != Some("PipeWire:Interface:Client") {
            continue;
        }
        let Some(props) = obj.info.as_ref().and_then(|i| i.props.as_ref()) else {
            continue;
        };
        let sec_pid = props
            .get("pipewire.sec.pid")
            .and_then(json_val_as_str)
            .unwrap_or_default();
        let app_pid = props
            .get("application.process.id")
            .and_then(json_val_as_str)
            .unwrap_or_default();
        if sec_pid == pid_str || app_pid == pid_str {
            if let Some(id) = obj.id {
                client_ids.insert(id.to_string());
            }
        }
    }

    let mut serials = HashSet::new();
    for obj in &objs {
        if obj.obj_type.as_deref() != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(props) = obj.info.as_ref().and_then(|i| i.props.as_ref()) else {
            continue;
        };
        let media = props
            .get("media.class")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if media != "Stream/Output/Audio" {
            continue;
        }
        let cid = props
            .get("client.id")
            .and_then(json_val_as_str)
            .unwrap_or_default();
        let node_pid = props
            .get("application.process.id")
            .and_then(json_val_as_str)
            .unwrap_or_default();
        if !client_ids.contains(&cid) && node_pid != pid_str {
            continue;
        }
        if let Some(serial) = props.get("object.serial").and_then(json_val_as_str) {
            if !serial.is_empty() {
                serials.insert(serial);
            }
        }
    }
    Ok(serials)
}

pub fn list_audio_devices(selected_name: &str) -> Result<Vec<AudioDevice>, String> {
    let default_sink = Command::new("pactl")
        .arg("get-default-sink")
        .env("LC_ALL", "C")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let out = Command::new("pactl")
        .args(["list", "sinks"])
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("pactl 実行失敗: {e}"))?;
    if !out.status.success() {
        return Err("pactl list sinks が失敗しました".to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut devices = Vec::new();
    let mut cur_name = String::new();
    let mut cur_desc = String::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if line.starts_with("Sink #") {
            if !cur_name.is_empty() {
                devices.push(AudioDevice {
                    active: (!selected_name.is_empty() && cur_name == selected_name)
                        || (selected_name.is_empty() && cur_name == default_sink),
                    name: std::mem::take(&mut cur_name),
                    description: if cur_desc.is_empty() {
                        String::new()
                    } else {
                        std::mem::take(&mut cur_desc)
                    },
                });
            }
            cur_name.clear();
            cur_desc.clear();
        } else if let Some(rest) = trimmed.strip_prefix("Name:") {
            cur_name = rest.trim().to_string();
        } else if let Some(rest) = trimmed.strip_prefix("Description:") {
            cur_desc = rest.trim().to_string();
        }
    }
    if !cur_name.is_empty() {
        devices.push(AudioDevice {
            active: (!selected_name.is_empty() && cur_name == selected_name)
                || (selected_name.is_empty() && cur_name == default_sink),
            name: cur_name,
            description: cur_desc,
        });
    }
    for d in &mut devices {
        if d.description.is_empty() {
            d.description = d.name.clone();
        }
    }
    Ok(devices)
}

pub fn move_pid_streams_to_sink(pid: u32, sink_name: &str) -> Result<(), String> {
    if sink_name.trim().is_empty() {
        return Ok(());
    }
    let mut serials = HashSet::new();
    if let Ok(pw_out) = Command::new("pw-dump").output() {
        if pw_out.status.success() {
            if let Ok(found) = pw_dump_node_serials(&pw_out.stdout, pid) {
                serials = found;
            }
        }
    }
    let si_out = Command::new("pactl")
        .args(["--format=json", "list", "sink-inputs"])
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("pactl list sink-inputs 失敗: {e}"))?;
    if !si_out.status.success() {
        return Err("pactl list sink-inputs が失敗しました".to_string());
    }
    let inputs: Vec<SinkInput> = serde_json::from_slice(&si_out.stdout)
        .map_err(|e| format!("sink-inputs JSON 解析失敗: {e}"))?;

    for item in inputs {
        let Some(idx) = item.index else {
            continue;
        };
        let Some(props) = item.properties.as_ref() else {
            continue;
        };
        let app_pid = props
            .get("application.process.id")
            .and_then(json_val_as_str)
            .unwrap_or_default();
        let serial = props
            .get("object.serial")
            .and_then(json_val_as_str)
            .unwrap_or_default();
        let matched =
            app_pid == pid.to_string() || (!serial.is_empty() && serials.contains(&serial));
        if matched {
            let status = Command::new("pactl")
                .args(["move-sink-input", &idx.to_string(), sink_name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if let Ok(s) = status {
                if !s.success() {
                    return Err(format!("sink-input {idx} の移動に失敗しました"));
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// RFC 6455 全二重 Loopback WebSocket クライアント

#[derive(Debug, PartialEq, Eq)]
pub enum WsPoll {
    Text(String),
    Ping(Vec<u8>),
    Closed,
    Timeout,
}

pub struct LoopbackWs;

pub struct LoopbackWsReader {
    reader: BufReader<TcpStream>,
    text_buf: Option<Vec<u8>>,
}

pub struct LoopbackWsWriter {
    stream: TcpStream,
}

impl LoopbackWs {
    pub fn connect(addr: &str, timeout: Duration) -> Result<(LoopbackWsReader, LoopbackWsWriter), String> {
        let addr_clean = addr.strip_prefix("ws://").unwrap_or(addr);
        let sock_addr: std::net::SocketAddr = addr_clean
            .parse()
            .map_err(|e| format!("WS アドレス解析失敗 ({addr_clean}): {e}"))?;
        let mut stream = TcpStream::connect_timeout(&sock_addr, timeout)
            .map_err(|e| format!("WS 接続失敗: {e}"))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let mut nonce = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut nonce);
        let key = base64::engine::general_purpose::STANDARD.encode(nonce);

        let mut sha = Sha1::new();
        sha.update(key.as_bytes());
        sha.update(WS_GUID.as_bytes());
        let expected_accept = base64::engine::general_purpose::STANDARD.encode(sha.finalize());

        let req = format!(
            "GET / HTTP/1.1\r\n\
             Host: {addr_clean}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("WS ハンドシェイク送信失敗: {e}"))?;

        let reader_stream = stream
            .try_clone()
            .map_err(|e| format!("WS ストリーム複製失敗: {e}"))?;
        let mut reader = BufReader::new(reader_stream);

        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| format!("WS 応答読み取り失敗: {e}"))?;
        if !status_line.contains("101") {
            return Err(format!("WS 応答ステータス異常: {}", status_line.trim()));
        }

        let mut accept_ok = false;
        loop {
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .map_err(|e| format!("WS ヘッダー読み取り失敗: {e}"))?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, val)) = trimmed.split_once(':') {
                if name.trim().eq_ignore_ascii_case("sec-websocket-accept")
                    && val.trim() == expected_accept
                {
                    accept_ok = true;
                }
            }
        }
        if !accept_ok {
            return Err("WS Sec-WebSocket-Accept 不一致".to_string());
        }

        Ok((
            LoopbackWsReader {
                reader,
                text_buf: None,
            },
            LoopbackWsWriter { stream },
        ))
    }
}

impl LoopbackWsWriter {
    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.write_frame(0x81, text.as_bytes())
    }

    pub fn send_pong(&mut self, payload: &[u8]) -> Result<(), String> {
        self.write_frame(0x8a, payload)
    }

    pub fn shutdown_now(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    fn write_frame(&mut self, first_byte: u8, payload: &[u8]) -> Result<(), String> {
        let mut header = Vec::with_capacity(14 + payload.len());
        header.push(first_byte);
        let len = payload.len();
        if len < 126 {
            header.push(0x80 | (len as u8));
        } else if len <= 65535 {
            header.push(0x80 | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mut mask = [0u8; 4];
        rand::thread_rng().fill_bytes(&mut mask);
        header.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            header.push(b ^ mask[i % 4]);
        }
        self.stream
            .write_all(&header)
            .map_err(|e| format!("WS フレーム送信失敗: {e}"))?;
        let _ = self.stream.flush();
        Ok(())
    }
}

impl LoopbackWsReader {
    /// タイムアウト発生時は先頭バイト未消費のまま `WsPoll::Timeout` を返し、フレーミングを壊さない。
    pub fn poll_frame(&mut self, idle_timeout: Duration) -> Result<WsPoll, String> {
        loop {
            let mut h = [0u8; 2];
            if self.text_buf.is_none() {
                let _ = self.reader.get_ref().set_read_timeout(Some(idle_timeout));
                loop {
                    match self.reader.read(&mut h[..1]) {
                        Ok(0) => return Ok(WsPoll::Closed),
                        Ok(_) => break,
                        Err(ref e)
                            if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                        {
                            return Ok(WsPoll::Timeout);
                        }
                        Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => return Err(format!("WS ヘッダー受信失敗: {e}")),
                    }
                }
                let _ = self
                    .reader
                    .get_ref()
                    .set_read_timeout(Some(Duration::from_secs(5)));
                self.reader
                    .read_exact(&mut h[1..2])
                    .map_err(|e| format!("WS ヘッダー受信失敗: {e}"))?;
            } else {
                let _ = self
                    .reader
                    .get_ref()
                    .set_read_timeout(Some(Duration::from_secs(5)));
                self.reader
                    .read_exact(&mut h)
                    .map_err(|e| format!("WS 継続ヘッダー受信失敗: {e}"))?;
            }

            let fin = (h[0] & 0x80) != 0;
            let opcode = h[0] & 0x0f;
            let masked = (h[1] & 0x80) != 0;
            let mut len = (h[1] & 0x7f) as usize;
            if len == 126 {
                let mut b = [0u8; 2];
                self.reader
                    .read_exact(&mut b)
                    .map_err(|e| format!("WS 長さ16受信失敗: {e}"))?;
                len = u16::from_be_bytes(b) as usize;
            } else if len == 127 {
                let mut b = [0u8; 8];
                self.reader
                    .read_exact(&mut b)
                    .map_err(|e| format!("WS 長さ64受信失敗: {e}"))?;
                len = u64::from_be_bytes(b) as usize;
            }
            if len > MAX_WS_FRAME {
                return Err("WS フレームサイズ超過".to_string());
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.reader
                    .read_exact(&mut m)
                    .map_err(|e| format!("WS マスク受信失敗: {e}"))?;
                Some(m)
            } else {
                None
            };
            let mut data = vec![0u8; len];
            if len > 0 {
                self.reader
                    .read_exact(&mut data)
                    .map_err(|e| format!("WS 本文受信失敗: {e}"))?;
                if let Some(m) = mask {
                    for (i, b) in data.iter_mut().enumerate() {
                        *b ^= m[i % 4];
                    }
                }
            }

            match opcode {
                0x8 => return Ok(WsPoll::Closed),
                0x9 => return Ok(WsPoll::Ping(data)),
                0xa => continue,
                0x1 => {
                    if fin {
                        let s = String::from_utf8(data)
                            .map_err(|e| format!("WS UTF-8 デコード失敗: {e}"))?;
                        return Ok(WsPoll::Text(s));
                    }
                    self.text_buf = Some(data);
                }
                0x0 => {
                    if let Some(ref mut buf) = self.text_buf {
                        if buf.len().saturating_add(data.len()) > MAX_WS_FRAME {
                            return Err("WS 分割フレームサイズ超過".to_string());
                        }
                        buf.extend_from_slice(&data);
                        if fin {
                            let full = self.text_buf.take().unwrap_or_default();
                            let s = String::from_utf8(full)
                                .map_err(|e| format!("WS UTF-8 デコード失敗: {e}"))?;
                            return Ok(WsPoll::Text(s));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// パス検査

pub fn check_soloist_paths(paths: &AppPaths) -> Result<(PathBuf, PathBuf), String> {
    let installed_bin = paths.data_dir.join("soloist").join("soloist");
    if !is_exec(&installed_bin) {
        return Err(
            "Spotify Soloist がインストールされていません。ミュージックで Spotify 再生を設定してください"
                .to_string(),
        );
    }
    let launcher = resolve_soloist_command();
    if !is_exec(&launcher) {
        return Err(
            "Spotify Soloist がまだ入っていません。ミュージックの設定からセットアップしてください"
                .to_string(),
        );
    }
    let dir = paths.soloist_session_dir();
    if !dir.join("paired").is_file() {
        return Err(
            "Spotify Soloist が未接続です。ミュージックで Spotify 再生を設定してください"
                .to_string(),
        );
    }
    Ok((launcher, dir))
}

fn resolve_soloist_command() -> PathBuf {
    if let Ok(override_path) = env::var("SOLOIST_BIN_OVERRIDE") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() && is_exec(Path::new(trimmed)) {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(p) = exe.parent() {
            let sib = p.join("cliamp-music-soloist");
            if is_exec(&sib) {
                return sib;
            }
        }
    }
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join("cliamp-music-soloist");
            if is_exec(&cand) {
                return cand;
            }
        }
    }
    let data = env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(h).join(".local/share")
        });
    data.join("cliamp-music/soloist/soloist")
}

fn is_exec(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn read_endpoint(directory: &Path, pid: u32) -> Option<String> {
    let pid_text = fs::read_to_string(directory.join("soloist.pid")).ok()?;
    if pid_text.trim() != pid.to_string() {
        return None;
    }
    let port_text = fs::read_to_string(directory.join("ws.port")).ok()?;
    let port: u16 = port_text.trim().parse().ok()?;
    if port == 0 {
        return None;
    }
    Some(format!("ws://127.0.0.1:{port}"))
}

fn validate_audio_device(candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("list") {
        return None;
    }
    match list_audio_devices("") {
        Ok(devs) => {
            if devs.iter().any(|d| d.name == trimmed) {
                Some(trimmed.to_string())
            } else {
                eprintln!(
                    "cliamp-daemon: 保存されたオーディオ出力 '{trimmed}' が見つからないため既定の出力を使います"
                );
                None
            }
        }
        Err(_) => Some(trimmed.to_string()),
    }
}

fn spawn_stderr_drain(stderr: Option<std::process::ChildStderr>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let Some(mut pipe) = stderr else {
            return String::new();
        };
        let mut collected = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let take = n.min(MAX_STDERR_BYTES.saturating_sub(collected.len()));
                    if take > 0 {
                        collected.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&collected).trim().to_string()
    })
}

fn timestamp_to_anchor(timestamp_ms: i64, now: Instant) -> Option<Instant> {
    if timestamp_ms <= 0 {
        return Some(now);
    }
    let sys_now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let age_ms = (sys_now_ms - timestamp_ms).max(0) as u64;
    now.checked_sub(Duration::from_millis(age_ms)).or(Some(now))
}

fn notify_ready_pair(pair: &Arc<(Mutex<bool>, Condvar)>) {
    let (lk, cv) = &**pair;
    let mut flag = lk.lock().unwrap();
    *flag = true;
    cv.notify_all();
}

// ---------------------------------------------------------------------------
// スナップショット・WebSocket イベント型

#[derive(Clone, Debug, Default)]
pub struct SoloistSnapshot {
    pub position_sec: f64,
    pub duration_sec: f64,
    pub paused: bool,
    pub ended: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PauseAction {
    Done,
    WakeFromHibernation { offset_sec: f64 },
}

#[derive(Debug, Deserialize)]
struct SoloistEvent {
    #[serde(rename = "type", default)]
    ev_type: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default)]
    message: String,
    #[serde(default)]
    #[allow(dead_code)]
    code: String,
    #[serde(default)]
    logged_in: Option<bool>,
    #[serde(default)]
    is_active: Option<bool>,
    #[serde(default)]
    item: Option<SoloistItem>,
    #[serde(default)]
    position: Option<SoloistPosition>,
}

#[derive(Debug, Deserialize)]
struct SoloistItem {
    #[serde(default)]
    uri: String,
    #[serde(default)]
    decorations: SoloistDecorations,
}

#[derive(Debug, Default, Deserialize)]
struct SoloistDecorations {
    #[serde(default)]
    playback: SoloistItemPlayback,
}

#[derive(Debug, Default, Deserialize)]
struct SoloistItemPlayback {
    #[serde(default)]
    duration_ms: i64,
}

#[derive(Debug, Deserialize)]
struct SoloistPosition {
    #[serde(default)]
    position_ms: i64,
    #[serde(default)]
    timestamp_ms: i64,
    #[serde(default)]
    speed: f64,
}

// ---------------------------------------------------------------------------
// 常駐 SoloistDaemon (シングル WS・トラック間再利用)

struct ActiveTrackState {
    track_gen: u64,
    uri: String,
    started: bool,
    awaiting_play_ack: bool,
    position_sec: f64,
    max_pos_sec: f64,
    duration_sec: f64,
    speed: f64,
    anchor: Option<Instant>,
    interrupted_at: Option<Instant>,
    user_paused: bool,
    paused_since: Option<Instant>,
    paused: bool,
    ended: bool,
    error: Option<String>,
}

impl ActiveTrackState {
    fn new(track_gen: u64, uri: String, duration_sec: f64, awaiting_play_ack: bool) -> Self {
        Self {
            track_gen,
            uri,
            started: false,
            awaiting_play_ack,
            position_sec: 0.0,
            max_pos_sec: 0.0,
            duration_sec: duration_sec.max(0.0),
            speed: 0.0,
            anchor: None,
            interrupted_at: None,
            user_paused: false,
            paused_since: None,
            paused: false,
            ended: false,
            error: None,
        }
    }

    fn current_pos(
        &self,
        daemon_status: &str,
        inactive: bool,
        observed_uri: &str,
        now: Instant,
    ) -> f64 {
        let mut pos = self.position_sec;
        if !inactive
            && observed_uri == self.uri
            && daemon_status == "playing"
            && self.speed > 0.0
            && !self.ended
            && self.error.is_none()
        {
            if let Some(anc) = self.anchor {
                pos += now.saturating_duration_since(anc).as_secs_f64() * self.speed;
            }
        }
        if self.duration_sec > 0.0 {
            pos = pos.min(self.duration_sec);
        }
        pos.max(0.0)
    }

    fn near_end(&self) -> bool {
        if self.duration_sec > 5.0 {
            self.max_pos_sec >= (self.duration_sec - 5.0).max(self.duration_sec * 0.85)
        } else if self.duration_sec > 0.0 {
            self.max_pos_sec >= (self.duration_sec * 0.75).max(0.25)
        } else {
            self.max_pos_sec >= 1.0
        }
    }

    fn snapshot_with(
        &self,
        daemon_status: &str,
        inactive: bool,
        observed_uri: &str,
        closed: bool,
        now: Instant,
    ) -> SoloistSnapshot {
        let pos = if closed {
            self.position_sec.max(0.0)
        } else {
            self.current_pos(daemon_status, inactive, observed_uri, now)
        };
        let mut err = self.error.clone();
        if !self.ended && err.is_none() {
            if let Some(int_at) = self.interrupted_at {
                if now.saturating_duration_since(int_at) >= Duration::from_secs(3) {
                    err = Some(
                        "Spotify Soloist での再生が停止しました。Spotify の再生先を確認してください"
                            .to_string(),
                    );
                }
            }
        }
        SoloistSnapshot {
            position_sec: pos,
            duration_sec: self.duration_sec.max(0.0),
            paused: self.paused,
            ended: self.ended,
            error: err,
        }
    }
}

#[derive(Default)]
struct DaemonState {
    endpoint: String,
    logged_in: Option<bool>,
    inactive: bool,
    observed_uri: String,
    daemon_status: String,
    closed: bool,
    fatal_error: Option<String>,
    autoplay_pause_needed: Option<Instant>,
    active_track: Option<ActiveTrackState>,
    ready_waiter: Option<Arc<(Mutex<bool>, Condvar)>>,
}

struct PendingCmd {
    name: String,
    outcome: Option<Result<(), String>>,
}

struct SoloistDaemon {
    pid: u32,
    directory: PathBuf,
    spawned_at: Instant,
    modes_configured: AtomicBool,
    last_volume_pct: Mutex<Option<i32>>,
    routed_device: Mutex<Option<String>>,
    state: Mutex<DaemonState>,
    ws_writer: Mutex<Option<LoopbackWsWriter>>,
    cmd_io_lock: Mutex<()>,
    cmd_reply: Arc<(Mutex<Option<PendingCmd>>, Condvar)>,
    done: Arc<AtomicBool>,
    done_pair: Arc<(Mutex<bool>, Condvar)>,
    monitor_handle: Mutex<Option<thread::JoinHandle<()>>>,
}

impl SoloistDaemon {
    fn spawn(
        bin: &Path,
        dir: &Path,
        initial_volume_pct: i32,
        audio_device: Option<&str>,
    ) -> Result<Arc<Self>, String> {
        let clamped_vol = initial_volume_pct.clamp(0, 100);
        let mut args = vec![
            "--device-name".to_string(),
            SOLOIST_DEVICE_NAME.to_string(),
            "--data-dir".to_string(),
            dir.to_string_lossy().into_owned(),
            "--ws".to_string(),
            "127.0.0.1:0".to_string(),
            "--initial-volume".to_string(),
            clamped_vol.to_string(),
        ];
        if let Some(dev) = audio_device.filter(|s| !s.trim().is_empty()) {
            args.push("--audio-device".to_string());
            args.push(dev.trim().to_string());
        }

        let state = Mutex::new(DaemonState::default());
        let ws_writer = Mutex::new(None);
        let cmd_reply = Arc::new((Mutex::new(None), Condvar::new()));
        let done = Arc::new(AtomicBool::new(false));
        let done_pair = Arc::new((Mutex::new(false), Condvar::new()));

        let (pid_tx, pid_rx) = mpsc::sync_channel::<Result<u32, String>>(1);
        let bin_owned = bin.to_path_buf();

        // PR_SET_PDEATHSIG は子プロセスを生成した OS スレッドに紐付くため、
        // 一時的なスレッドではなく専用の常駐監視スレッドで spawn + wait する。
        let (daemon_tx, daemon_rx) = mpsc::sync_channel::<Arc<SoloistDaemon>>(1);

        thread::Builder::new()
            .name("soloist-supervisor".to_string())
            .spawn(move || {
                let mut cmd = Command::new(&bin_owned);
                cmd.args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                unsafe {
                    cmd.pre_exec(|| {
                        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                        Ok(())
                    });
                }
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = pid_tx.send(Err(format!("Spotify Soloist を起動できません: {e}")));
                        return;
                    }
                };
                let pid = child.id();
                let stderr_handle = spawn_stderr_drain(child.stderr.take());
                let _ = pid_tx.send(Ok(pid));

                let wait_res = child.wait();
                let stderr_tail = stderr_handle.join().unwrap_or_default();

                if let Ok(daemon) = daemon_rx.recv() {
                    let waiter_to_notify = {
                        let mut ds = daemon.state.lock().unwrap();
                        let now = Instant::now();
                        let prev_status = ds.daemon_status.clone();
                        let prev_inactive = ds.inactive;
                        let prev_obs = ds.observed_uri.clone();
                        let closed = ds.closed;
                        if !closed {
                            let err_msg = match &wait_res {
                                Ok(status) if status.code() == Some(10) => Some(
                                    "Spotify Soloist の有効期限が切れました。ミュージックで Spotify Soloist を更新してください".to_string(),
                                ),
                                Ok(status) if !status.success() => {
                                    if !stderr_tail.is_empty() {
                                        eprintln!("cliamp-daemon: soloist exited ({status}): {stderr_tail}");
                                    } else {
                                        eprintln!("cliamp-daemon: soloist exited ({status})");
                                    }
                                    Some(
                                        "Spotify Soloist で再生できません。アカウントの接続と曲の利用状況を確認してください".to_string(),
                                    )
                                }
                                Err(e) => {
                                    eprintln!("cliamp-daemon: soloist wait failed: {e}");
                                    Some("Spotify Soloist の待機に失敗しました".to_string())
                                }
                                Ok(_) => None,
                            };

                            if let Some(ref e) = err_msg {
                                ds.fatal_error = Some(e.clone());
                            } else if ds.fatal_error.is_none() {
                                ds.fatal_error = Some("Spotify Soloist は終了しました".to_string());
                            }

                            if let Some(ref mut at) = ds.active_track {
                                at.position_sec =
                                    at.current_pos(&prev_status, prev_inactive, &prev_obs, now);
                                at.speed = 0.0;
                                at.anchor = Some(now);
                                if let Some(e) = err_msg {
                                    at.error = Some(e);
                                } else if !at.started {
                                    if !stderr_tail.is_empty() {
                                        eprintln!(
                                            "cliamp-daemon: soloist exited before playback: {stderr_tail}"
                                        );
                                    }
                                    at.error = Some(
                                        "Spotify Soloist は曲の再生を開始できませんでした"
                                            .to_string(),
                                    );
                                } else if !at.ended {
                                    if at.near_end() {
                                        at.ended = true;
                                    } else {
                                        at.error = Some(
                                            "Spotify Soloist が再生中に終了しました".to_string(),
                                        );
                                    }
                                }
                            }
                        }
                        ds.ready_waiter.clone()
                    };

                    if let Some(w) = daemon.ws_writer.lock().unwrap().take() {
                        w.shutdown_now();
                    }
                    daemon.fail_pending_command("Spotify Soloist が終了しました");
                    daemon.done.store(true, Ordering::SeqCst);
                    {
                        let (dlk, dcv) = &*daemon.done_pair;
                        let mut d = dlk.lock().unwrap();
                        *d = true;
                        dcv.notify_all();
                    }
                    if let Some(rp) = waiter_to_notify {
                        notify_ready_pair(&rp);
                    }
                }
            })
            .map_err(|e| format!("Soloist 監視スレッドを起動できません: {e}"))?;

        let pid = pid_rx
            .recv()
            .map_err(|_| "Soloist 起動通知が中断されました".to_string())??;

        let daemon = Arc::new(Self {
            pid,
            directory: dir.to_path_buf(),
            spawned_at: Instant::now(),
            modes_configured: AtomicBool::new(false),
            last_volume_pct: Mutex::new(Some(clamped_vol)),
            routed_device: Mutex::new(None),
            state,
            ws_writer,
            cmd_io_lock: Mutex::new(()),
            cmd_reply,
            done,
            done_pair,
            monitor_handle: Mutex::new(None),
        });
        let _ = daemon_tx.send(Arc::clone(&daemon));

        let mon_clone = Arc::clone(&daemon);
        let mon_handle = thread::Builder::new()
            .name("soloist-ws-reader".to_string())
            .spawn(move || {
                mon_clone.monitor_loop();
            })
            .map_err(|e| format!("Soloist WS リーダー起動失敗: {e}"))?;
        *daemon.monitor_handle.lock().unwrap() = Some(mon_handle);

        Ok(daemon)
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    fn fail_pending_command(&self, msg: &str) {
        let (lk, cv) = &*self.cmd_reply;
        let mut slot = lk.lock().unwrap();
        if let Some(ref mut pending) = *slot {
            if pending.outcome.is_none() {
                pending.outcome = Some(Err(msg.to_string()));
                cv.notify_all();
            }
        }
    }

    fn complete_pending_command(&self, cmd_name: &str, res: Result<(), String>) {
        let (lk, cv) = &*self.cmd_reply;
        let mut slot = lk.lock().unwrap();
        if let Some(ref mut pending) = *slot {
            if pending.outcome.is_none() && (cmd_name.is_empty() || pending.name == cmd_name) {
                pending.outcome = Some(res);
                cv.notify_all();
            }
        }
    }

    fn monitor_loop(&self) {
        while !self.is_done() {
            if self.state.lock().unwrap().closed {
                return;
            }
            if let Some(ep) = read_endpoint(&self.directory, self.pid) {
                if let Ok((mut ws_reader, ws_writer)) = LoopbackWs::connect(&ep, Duration::from_secs(2)) {
                    *self.ws_writer.lock().unwrap() = Some(ws_writer);
                    let waiter = {
                        let mut ds = self.state.lock().unwrap();
                        if ds.closed {
                            drop(ds);
                            if let Some(w) = self.ws_writer.lock().unwrap().take() {
                                w.shutdown_now();
                            }
                            return;
                        }
                        ds.endpoint = ep;
                        ds.ready_waiter.clone()
                    };
                    if let Some(rp) = waiter {
                        notify_ready_pair(&rp);
                    }

                    loop {
                        if self.is_done() || self.state.lock().unwrap().closed {
                            if let Some(w) = self.ws_writer.lock().unwrap().take() {
                                w.shutdown_now();
                            }
                            return;
                        }
                        match ws_reader.poll_frame(Duration::from_millis(250)) {
                            Ok(WsPoll::Ping(payload)) => {
                                if let Some(ref mut w) = *self.ws_writer.lock().unwrap() {
                                    let _ = w.send_pong(&payload);
                                }
                            }
                            Ok(WsPoll::Text(raw)) => {
                                if let Ok(ev) = serde_json::from_str::<SoloistEvent>(&raw) {
                                    match ev.ev_type.as_str() {
                                        "command_result" => {
                                            if ev.ok == Some(false) {
                                                let msg = if ev.message.trim().is_empty() {
                                                    format!(
                                                        "Spotify Soloist が操作を受け付けませんでした ({})",
                                                        ev.command
                                                    )
                                                } else {
                                                    ev.message.clone()
                                                };
                                                self.complete_pending_command(&ev.command, Err(msg));
                                            } else {
                                                self.complete_pending_command(&ev.command, Ok(()));
                                            }
                                        }
                                        "error" => {
                                            let msg = if ev.message.trim().is_empty() {
                                                format!(
                                                    "Spotify Soloist が操作を受け付けませんでした ({})",
                                                    ev.command
                                                )
                                            } else {
                                                ev.message.clone()
                                            };
                                            self.complete_pending_command(&ev.command, Err(msg));
                                        }
                                        "auth_state"
                                        | "playback_state"
                                        | "playback_changed"
                                        | "position_sync"
                                        | "track_changed"
                                        | "device_changed" => {
                                            self.apply_event(ev);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            Ok(WsPoll::Timeout) => {}
                            Ok(WsPoll::Closed) | Err(_) => {
                                *self.ws_writer.lock().unwrap() = None;
                                self.fail_pending_command("Soloist WS が切断されました");
                                break;
                            }
                        }

                        self.maybe_pause_autoplay();
                    }
                }
            }
            thread::sleep(Duration::from_millis(80));
        }
    }

    fn maybe_pause_autoplay(&self) {
        let should_pause = {
            let mut ds = self.state.lock().unwrap();
            let now = Instant::now();
            if let Some(since) = ds.autoplay_pause_needed {
                if ds.active_track.as_ref().is_none_or(|at| at.ended)
                    && now.saturating_duration_since(since) >= Duration::from_millis(100)
                {
                    ds.autoplay_pause_needed = None;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if should_pause {
            if let Ok(_io) = self.cmd_io_lock.try_lock() {
                if let Some(ref mut w) = *self.ws_writer.lock().unwrap() {
                    let _ = w.send_text(r#"{"type":"command","command":"pause"}"#);
                }
            }
        }
    }

    fn apply_event(&self, ev: SoloistEvent) {
        let now = Instant::now();
        let waiter = {
            let mut ds = self.state.lock().unwrap();
            if ds.closed {
                return;
            }
            let prev_status = ds.daemon_status.clone();
            let prev_inactive = ds.inactive;
            let prev_observed = ds.observed_uri.clone();

            if let Some(li) = ev.logged_in {
                ds.logged_in = Some(li);
            }
            if let Some(active) = ev.is_active {
                ds.inactive = !active;
            }
            if let Some(ref item) = ev.item {
                ds.observed_uri = item.uri.clone();
            }
            if !ev.status.is_empty() {
                ds.daemon_status = ev.status.clone();
            }

            let cur_inactive = ds.inactive;
            let cur_observed = ds.observed_uri.clone();
            let cur_status = ds.daemon_status.clone();
            let mut trigger_autoplay_pause = false;

            if let Some(ref mut at) = ds.active_track {
                if !at.ended && at.error.is_none() {
                    let prev_pos = if at.started {
                        let p = at.current_pos(&prev_status, prev_inactive, &prev_observed, now);
                        at.max_pos_sec = at.max_pos_sec.max(p);
                        p
                    } else {
                        at.position_sec
                    };

                    if cur_observed == at.uri {
                        if let Some(ref item) = ev.item {
                            if item.decorations.playback.duration_ms > 0 {
                                at.duration_sec =
                                    item.decorations.playback.duration_ms as f64 / 1000.0;
                            }
                        }
                        if !ev.status.is_empty() {
                            at.paused = ev.status == "paused";
                            at.speed = if ev.status == "playing" { 1.0 } else { 0.0 };
                            if ev.status == "playing" {
                                at.user_paused = false;
                                at.paused_since = None;
                            }
                        }
                        if let Some(ref pos) = ev.position {
                            at.position_sec = (pos.position_ms.max(0) as f64) / 1000.0;
                            at.speed = pos.speed;
                            at.anchor = timestamp_to_anchor(pos.timestamp_ms, now);
                        } else if at.started {
                            at.position_sec = prev_pos;
                            at.anchor = Some(now);
                        }
                        if at.started {
                            at.max_pos_sec = at.max_pos_sec.max(at.position_sec);
                        }
                    }

                    if !at.started
                        && !at.awaiting_play_ack
                        && !cur_inactive
                        && cur_observed == at.uri
                        && cur_status == "playing"
                    {
                        at.started = true;
                        at.paused = false;
                        at.interrupted_at = None;
                        if at.anchor.is_none() {
                            at.anchor = Some(now);
                        }
                        if at.speed <= 0.0 {
                            at.speed = 1.0;
                        }
                    }

                    if at.started {
                        let near_end = at.near_end();
                        if !cur_inactive
                            && ((cur_observed == at.uri
                                && matches!(cur_status.as_str(), "idle" | "stopped")
                                && near_end)
                                || (cur_observed == at.uri
                                    && cur_status == "paused"
                                    && !at.user_paused
                                    && near_end
                                    && at.position_sec < 1.0)
                                || (!cur_observed.is_empty()
                                    && cur_observed != at.uri
                                    && near_end))
                        {
                            at.ended = true;
                            at.speed = 0.0;
                            at.paused = false;
                            at.interrupted_at = None;
                            if !cur_observed.is_empty() && cur_observed != at.uri {
                                trigger_autoplay_pause = true;
                            }
                        } else if cur_inactive
                            || (!cur_observed.is_empty() && cur_observed != at.uri)
                            || matches!(cur_status.as_str(), "idle" | "stopped")
                        {
                            if at.interrupted_at.is_none() {
                                at.interrupted_at = Some(now);
                            }
                        } else {
                            at.interrupted_at = None;
                        }
                    }
                }
            }

            if trigger_autoplay_pause {
                ds.autoplay_pause_needed = Some(now);
            }
            ds.ready_waiter.clone()
        };

        if let Some(rp) = waiter {
            notify_ready_pair(&rp);
        }
    }

    fn has_ws(&self) -> bool {
        self.ws_writer.lock().unwrap().is_some()
    }

    fn send_command(&self, name: &str, extra: Option<Value>) -> Result<(), String> {
        let _io = self.cmd_io_lock.lock().unwrap();
        if self.is_done() || self.state.lock().unwrap().closed {
            return Err("Spotify Soloist は停止しています".to_string());
        }

        let mut obj = match extra {
            Some(Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        obj.insert("type".into(), Value::String("command".into()));
        obj.insert("command".into(), Value::String(name.into()));
        let text = Value::Object(obj).to_string();

        {
            let (lk, _) = &*self.cmd_reply;
            let mut slot = lk.lock().unwrap();
            *slot = Some(PendingCmd {
                name: name.to_string(),
                outcome: None,
            });
        }

        let send_res = {
            let mut guard = self.ws_writer.lock().unwrap();
            match guard.as_mut() {
                Some(w) => w.send_text(&text),
                None => Err("Soloist WS が未接続です".to_string()),
            }
        };
        if let Err(e) = send_res {
            let (lk, _) = &*self.cmd_reply;
            *lk.lock().unwrap() = None;
            return Err(e);
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        let (lk, cv) = &*self.cmd_reply;
        let mut slot = lk.lock().unwrap();
        loop {
            if let Some(ref pending) = *slot {
                if let Some(ref res) = pending.outcome {
                    let out = res.clone();
                    *slot = None;
                    return out;
                }
            } else {
                return Err("Soloist コマンド状態が失われました".to_string());
            }
            if self.is_done() {
                *slot = None;
                return Err("Spotify Soloist は停止しています".to_string());
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                *slot = None;
                return Err(format!("Spotify Soloist の応答がタイムアウトしました ({name})"));
            }
            let (g, _) = cv.wait_timeout(slot, rem).unwrap();
            slot = g;
        }
    }

    fn close(&self) {
        let already_closed = {
            let mut ds = self.state.lock().unwrap();
            let was = ds.closed;
            ds.closed = true;
            was
        };
        if !already_closed {
            if let Some(w) = self.ws_writer.lock().unwrap().take() {
                w.shutdown_now();
            }
            self.fail_pending_command("Spotify Soloist を停止しています");
            unsafe {
                libc::kill(self.pid as libc::pid_t, libc::SIGINT);
            }
        }
        let wait_until = |dur: Duration| {
            let deadline = Instant::now() + dur;
            let (dlk, dcv) = &*self.done_pair;
            let mut finished = dlk.lock().unwrap();
            while !*finished && !self.is_done() {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (g, _) = dcv.wait_timeout(finished, rem).unwrap();
                finished = g;
            }
        };
        wait_until(Duration::from_secs(1));
        if !self.is_done() {
            unsafe {
                libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
            }
            // SIGKILL 後にカーネル回収が終わって soloist-session/.lock が確実に解放されるまで待つ。
            wait_until(Duration::from_secs(1));
        }
        self.done.store(true, Ordering::SeqCst);
        let waiter = self.state.lock().unwrap().ready_waiter.take();
        if let Some(rp) = waiter {
            notify_ready_pair(&rp);
        }
        if let Some(h) = self.monitor_handle.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

impl Drop for SoloistDaemon {
    fn drop(&mut self) {
        self.close();
    }
}

// ---------------------------------------------------------------------------
// SoloistManager (オンデマンド常駐 + Stop 45s 解放 + Pause 180s 休止)

struct HibernatedTrack {
    track_gen: u64,
    #[allow(dead_code)]
    uri: String,
    position_sec: f64,
    duration_sec: f64,
}

#[derive(Default)]
struct ManagerInner {
    daemon: Option<Arc<SoloistDaemon>>,
    next_track_gen: u64,
    active_track_gen: Option<u64>,
    stopped_since: Option<Instant>,
    hibernated: Option<HibernatedTrack>,
    shutting_down: bool,
    active_waiter: Option<Arc<(Mutex<bool>, Condvar)>>,
}

pub struct SoloistManager {
    paths: AppPaths,
    bin_override: Option<PathBuf>,
    stop_idle_timeout: Duration,
    pause_idle_timeout: Duration,
    lifecycle_lock: Mutex<()>,
    inner: Arc<Mutex<ManagerInner>>,
    housekeeper_stop: Arc<AtomicBool>,
    housekeeper_wake: Arc<(Mutex<bool>, Condvar)>,
    housekeeper_handle: Mutex<Option<thread::JoinHandle<()>>>,
}

fn env_timeout_secs(name: &str, default_secs: u64) -> Duration {
    env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_secs(default_secs))
}

impl SoloistManager {
    pub fn new(paths: AppPaths) -> Arc<Self> {
        Self::with_config(
            paths,
            None,
            env_timeout_secs("CLIAMP_SOLOIST_STOP_IDLE_SECS", DEFAULT_STOP_IDLE_SECS),
            env_timeout_secs("CLIAMP_SOLOIST_PAUSE_IDLE_SECS", DEFAULT_PAUSE_IDLE_SECS),
        )
    }

    pub fn with_config(
        paths: AppPaths,
        bin_override: Option<PathBuf>,
        stop_idle_timeout: Duration,
        pause_idle_timeout: Duration,
    ) -> Arc<Self> {
        let mgr = Arc::new(Self {
            paths,
            bin_override,
            stop_idle_timeout,
            pause_idle_timeout,
            lifecycle_lock: Mutex::new(()),
            inner: Arc::new(Mutex::new(ManagerInner::default())),
            housekeeper_stop: Arc::new(AtomicBool::new(false)),
            housekeeper_wake: Arc::new((Mutex::new(false), Condvar::new())),
            housekeeper_handle: Mutex::new(None),
        });

        let weak = Arc::downgrade(&mgr);
        let stop_flag = Arc::clone(&mgr.housekeeper_stop);
        let wake_pair = Arc::clone(&mgr.housekeeper_wake);
        let step = stop_idle_timeout
            .min(pause_idle_timeout)
            .min(Duration::from_millis(250))
            .max(Duration::from_millis(20));

        let handle = thread::Builder::new()
            .name("soloist-housekeeper".to_string())
            .spawn(move || {
                while !stop_flag.load(Ordering::SeqCst) {
                    if let Some(m) = weak.upgrade() {
                        m.housekeeper_tick();
                    } else {
                        break;
                    }
                    let (lk, cv) = &*wake_pair;
                    let mut woke = lk.lock().unwrap();
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let (g, _) = cv.wait_timeout(woke, step).unwrap();
                    woke = g;
                    *woke = false;
                }
            })
            .expect("failed to spawn soloist-housekeeper thread");
        *mgr.housekeeper_handle.lock().unwrap() = Some(handle);
        mgr
    }

    fn resolve_paths(&self) -> Result<(PathBuf, PathBuf), String> {
        if let Some(ref bin) = self.bin_override {
            return Ok((bin.clone(), self.paths.soloist_session_dir()));
        }
        check_soloist_paths(&self.paths)
    }

    fn is_shutting_down(&self) -> bool {
        self.inner.lock().unwrap().shutting_down
    }

    fn housekeeper_tick(&self) {
        {
            let inner = self.inner.lock().unwrap();
            if inner.shutting_down || inner.daemon.is_none() {
                return;
            }
        }
        let Ok(_life) = self.lifecycle_lock.try_lock() else {
            return;
        };

        let victim_to_close: Option<Arc<SoloistDaemon>> = {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutting_down {
                return;
            }
            let Some(d) = inner.daemon.clone() else {
                return;
            };
            let now = Instant::now();

            if d.is_done() {
                if inner.active_track_gen.is_none() || inner.stopped_since.is_some() {
                    inner.stopped_since = None;
                    inner.daemon.take()
                } else {
                    None
                }
            } else if inner.active_track_gen.is_none() {
                if let Some(since) = inner.stopped_since {
                    if now.saturating_duration_since(since) >= self.stop_idle_timeout {
                        inner.stopped_since = None;
                        inner.daemon.take()
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                let mut hib_info = None;
                {
                    let mut ds = d.state.lock().unwrap();
                    let cur_status = ds.daemon_status.clone();
                    let cur_inactive = ds.inactive;
                    let cur_obs = ds.observed_uri.clone();
                    let closed = ds.closed;
                    if let Some(ref at) = ds.active_track {
                        if at.started && at.user_paused && !at.ended && at.error.is_none() {
                            if let Some(psince) = at.paused_since {
                                if now.saturating_duration_since(psince) >= self.pause_idle_timeout {
                                    let snap = at.snapshot_with(
                                        &cur_status,
                                        cur_inactive,
                                        &cur_obs,
                                        closed,
                                        now,
                                    );
                                    hib_info = Some(HibernatedTrack {
                                        track_gen: at.track_gen,
                                        uri: at.uri.clone(),
                                        position_sec: snap.position_sec,
                                        duration_sec: snap.duration_sec,
                                    });
                                }
                            }
                        }
                    }
                    if hib_info.is_some() {
                        ds.active_track = None;
                    }
                }
                if let Some(hib) = hib_info {
                    inner.hibernated = Some(hib);
                    inner.stopped_since = None;
                    inner.daemon.take()
                } else {
                    None
                }
            }
        };

        if let Some(victim) = victim_to_close {
            victim.close();
        }
    }

    fn ensure_daemon(
        &self,
        bin: &Path,
        dir: &Path,
        initial_volume_pct: i32,
        audio_device: Option<&str>,
        cancel: &Arc<AtomicBool>,
        ready_pair: &Arc<(Mutex<bool>, Condvar)>,
    ) -> Result<Arc<SoloistDaemon>, String> {
        let _life = self.lifecycle_lock.lock().unwrap();
        let old_to_close = {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutting_down || cancel.load(Ordering::SeqCst) {
                return Err("cancelled".to_string());
            }
            if let Some(d) = inner.daemon.as_ref().filter(|d| !d.is_done()).cloned() {
                inner.stopped_since = None;
                inner.hibernated = None;
                inner.active_waiter = Some(Arc::clone(ready_pair));
                return Ok(d);
            }
            inner.stopped_since = None;
            inner.hibernated = None;
            inner.daemon.take()
        };

        if let Some(old) = old_to_close {
            old.close();
        }
        if cancel.load(Ordering::SeqCst) || self.is_shutting_down() {
            return Err("cancelled".to_string());
        }

        let new_daemon = SoloistDaemon::spawn(bin, dir, initial_volume_pct, audio_device)?;
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutting_down {
                drop(inner);
                new_daemon.close();
                return Err("cancelled".to_string());
            }
            inner.daemon = Some(Arc::clone(&new_daemon));
            inner.stopped_since = None;
            inner.hibernated = None;
            inner.active_waiter = Some(Arc::clone(ready_pair));
        }
        Ok(new_daemon)
    }

    fn invalidate_daemon(&self, target: &Arc<SoloistDaemon>) {
        let _life = self.lifecycle_lock.lock().unwrap();
        let to_close = {
            let mut inner = self.inner.lock().unwrap();
            if inner
                .daemon
                .as_ref()
                .is_some_and(|d| Arc::ptr_eq(d, target))
            {
                inner.stopped_since = None;
                inner.daemon.take()
            } else {
                None
            }
        };
        if let Some(d) = to_close {
            d.close();
        } else {
            target.close();
        }
    }

    fn wait_step(
        &self,
        ready_pair: &Arc<(Mutex<bool>, Condvar)>,
        cancel: &Arc<AtomicBool>,
        max_wait: Duration,
    ) {
        let (lk, cv) = &**ready_pair;
        let mut flag = lk.lock().unwrap();
        if cancel.load(Ordering::SeqCst) || self.is_shutting_down() {
            return;
        }
        if !*flag {
            let (g, _) = cv.wait_timeout(flag, max_wait).unwrap();
            flag = g;
        }
        *flag = false;
    }

    fn cleanup_cancelled_start(&self, daemon: &Arc<SoloistDaemon>, track_gen: u64) {
        {
            let mut ds = daemon.state.lock().unwrap();
            if ds
                .active_track
                .as_ref()
                .is_some_and(|at| at.track_gen == track_gen)
            {
                ds.active_track = None;
            }
            ds.ready_waiter = None;
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.active_track_gen == Some(track_gen) {
            inner.active_track_gen = None;
            if inner
                .daemon
                .as_ref()
                .is_some_and(|d| Arc::ptr_eq(d, daemon))
                && !daemon.is_done()
            {
                inner.stopped_since = Some(Instant::now());
            }
        }
        inner.active_waiter = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn play_track(
        &self,
        uri: &str,
        duration_sec: f64,
        offset_sec: f64,
        initial_volume_pct: i32,
        audio_device: &str,
        cancel: Arc<AtomicBool>,
        ready_pair: Arc<(Mutex<bool>, Condvar)>,
    ) -> Result<u64, String> {
        if !playable_uri_regex().is_match(uri) {
            return Err("invalid Spotify track or episode URI".to_string());
        }
        let (bin, dir) = self.resolve_paths()?;
        let validated_dev = validate_audio_device(audio_device);

        if cancel.load(Ordering::SeqCst) || self.is_shutting_down() {
            return Err("cancelled".to_string());
        }

        let daemon = self.ensure_daemon(
            &bin,
            &dir,
            initial_volume_pct,
            validated_dev.as_deref(),
            &cancel,
            &ready_pair,
        )?;

        let track_gen = {
            let mut inner = self.inner.lock().unwrap();
            inner.next_track_gen += 1;
            let tg = inner.next_track_gen;
            inner.active_track_gen = Some(tg);
            inner.stopped_since = None;
            inner.hibernated = None;
            tg
        };

        let was_same_uri_playing = {
            let mut ds = daemon.state.lock().unwrap();
            let same = !ds.inactive && ds.observed_uri == uri && ds.daemon_status == "playing";
            ds.autoplay_pause_needed = None;
            ds.ready_waiter = Some(Arc::clone(&ready_pair));
            ds.active_track = Some(ActiveTrackState::new(
                track_gen,
                uri.to_string(),
                duration_sec,
                same,
            ));
            same
        };

        // 1) WebSocket 接続完了を待つ (既存常駐時は即時)
        let ws_deadline = Instant::now() + Duration::from_secs(15);
        while !daemon.has_ws() {
            if cancel.load(Ordering::SeqCst) || self.is_shutting_down() {
                self.cleanup_cancelled_start(&daemon, track_gen);
                return Err("cancelled".to_string());
            }
            if daemon.is_done() {
                let err = daemon
                    .state
                    .lock()
                    .unwrap()
                    .active_track
                    .as_ref()
                    .and_then(|at| at.error.clone())
                    .unwrap_or_else(|| "Spotify Soloist は再生開始前に終了しました".to_string());
                self.cleanup_cancelled_start(&daemon, track_gen);
                self.invalidate_daemon(&daemon);
                return Err(err);
            }
            let rem = ws_deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                self.cleanup_cancelled_start(&daemon, track_gen);
                self.invalidate_daemon(&daemon);
                return Err(
                    "Spotify Soloist の WebSocket 接続を確認できません。Spotify の接続とペアリングを確認してください"
                        .to_string(),
                );
            }
            self.wait_step(&ready_pair, &cancel, rem.min(Duration::from_millis(80)));
        }

        // 2) 音量同期 (変化時のみ送信)
        let vol_pct = initial_volume_pct.clamp(0, 100);
        let need_vol = *daemon.last_volume_pct.lock().unwrap() != Some(vol_pct);
        if need_vol
            && daemon
                .send_command("set_volume", Some(json!({ "volume": vol_pct })))
                .is_ok()
        {
            *daemon.last_volume_pct.lock().unwrap() = Some(vol_pct);
        }

        // 3) play コマンド送信 (コールド起動直後のログイン完了待ちではリトライ)
        let play_deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if cancel.load(Ordering::SeqCst) || self.is_shutting_down() {
                self.cleanup_cancelled_start(&daemon, track_gen);
                return Err("cancelled".to_string());
            }
            if daemon.is_done() {
                let err = daemon
                    .state
                    .lock()
                    .unwrap()
                    .active_track
                    .as_ref()
                    .and_then(|at| at.error.clone())
                    .unwrap_or_else(|| "Spotify Soloist は再生開始前に終了しました".to_string());
                self.cleanup_cancelled_start(&daemon, track_gen);
                self.invalidate_daemon(&daemon);
                return Err(err);
            }

            let (logged_in, inactive) = {
                let ds = daemon.state.lock().unwrap();
                (ds.logged_in, ds.inactive)
            };
            if logged_in == Some(false) && daemon.spawned_at.elapsed() < Duration::from_secs(20) {
                let rem = play_deadline.saturating_duration_since(Instant::now());
                if !rem.is_zero() {
                    self.wait_step(&ready_pair, &cancel, rem.min(Duration::from_millis(120)));
                    continue;
                }
            }

            if inactive {
                let _ = daemon.send_command("activate", None);
            }
            match daemon.send_command("play", Some(json!({ "uri": uri }))) {
                Ok(()) => break,
                Err(e) => {
                    if cancel.load(Ordering::SeqCst) || self.is_shutting_down() {
                        self.cleanup_cancelled_start(&daemon, track_gen);
                        return Err("cancelled".to_string());
                    }
                    let rem = play_deadline.saturating_duration_since(Instant::now());
                    if daemon.spawned_at.elapsed() < Duration::from_secs(20)
                        && !daemon.is_done()
                        && !rem.is_zero()
                    {
                        self.wait_step(&ready_pair, &cancel, rem.min(Duration::from_millis(150)));
                        continue;
                    }
                    self.cleanup_cancelled_start(&daemon, track_gen);
                    if daemon.is_done() {
                        self.invalidate_daemon(&daemon);
                    }
                    return Err(e);
                }
            }
        }

        if was_same_uri_playing
            && offset_sec <= 0.5
            && daemon
                .send_command("seek", Some(json!({ "position_ms": 0 })))
                .is_ok()
        {
            let mut ds = daemon.state.lock().unwrap();
            if let Some(ref mut at) = ds.active_track {
                if at.track_gen == track_gen {
                    at.position_sec = 0.0;
                    at.max_pos_sec = 0.0;
                    at.anchor = Some(Instant::now());
                }
            }
        }

        // play コマンド応答前にすでに再生イベントが到着済みだった場合の確定判定
        {
            let mut ds = daemon.state.lock().unwrap();
            let cur_inactive = ds.inactive;
            let cur_obs = ds.observed_uri.clone();
            let cur_status = ds.daemon_status.clone();
            if let Some(ref mut at) = ds.active_track {
                if at.track_gen == track_gen {
                    at.awaiting_play_ack = false;
                    if !at.started
                        && !cur_inactive
                        && cur_obs == at.uri
                        && cur_status == "playing"
                    {
                        at.started = true;
                        at.paused = false;
                        at.interrupted_at = None;
                        if at.anchor.is_none() {
                            at.anchor = Some(Instant::now());
                        }
                        if at.speed <= 0.0 {
                            at.speed = 1.0;
                        }
                    }
                }
            }
        }

        // 4) 実際の再生開始を最大 30 秒待機
        let start_deadline = Instant::now() + Duration::from_secs(30);
        let init_err: Option<String> = loop {
            if cancel.load(Ordering::SeqCst) || self.is_shutting_down() {
                self.cleanup_cancelled_start(&daemon, track_gen);
                return Err("cancelled".to_string());
            }
            {
                let ds = daemon.state.lock().unwrap();
                if let Some(ref at) = ds.active_track {
                    if at.track_gen == track_gen {
                        if let Some(ref e) = at.error {
                            break Some(e.clone());
                        }
                        if at.started {
                            break None;
                        }
                    }
                }
                if daemon.is_done() {
                    break Some("Spotify Soloist は再生開始前に終了しました".to_string());
                }
            }
            let rem = start_deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break Some(
                    "Spotify Soloist の再生開始を確認できません。Spotify の接続とペアリングを確認してください"
                        .to_string(),
                );
            }
            self.wait_step(&ready_pair, &cancel, rem.min(Duration::from_millis(100)));
        };

        {
            daemon.state.lock().unwrap().ready_waiter = None;
            self.inner.lock().unwrap().active_waiter = None;
        }

        if let Some(err) = init_err {
            self.cleanup_cancelled_start(&daemon, track_gen);
            self.invalidate_daemon(&daemon);
            return Err(err);
        }

        // Soloist 内部のリピート・シャッフルをセッション初回のみ無効化 (キュー管理は cliamp-daemon が担当)
        if !daemon.modes_configured.load(Ordering::SeqCst) {
            let ok = daemon
                .send_command("set_shuffle", Some(json!({ "enabled": false })))
                .is_ok()
                && daemon
                    .send_command("set_repeat_context", Some(json!({ "enabled": false })))
                    .is_ok()
                && daemon
                    .send_command("set_repeat_track", Some(json!({ "enabled": false })))
                    .is_ok();
            if ok {
                daemon.modes_configured.store(true, Ordering::SeqCst);
            }
        }

        if offset_sec > 0.5 {
            let ms = (offset_sec * 1000.0) as u64;
            if daemon
                .send_command("seek", Some(json!({ "position_ms": ms })))
                .is_ok()
            {
                let mut ds = daemon.state.lock().unwrap();
                if let Some(ref mut at) = ds.active_track {
                    if at.track_gen == track_gen {
                        at.position_sec = offset_sec;
                        at.max_pos_sec = at.max_pos_sec.max(offset_sec);
                        at.anchor = Some(Instant::now());
                    }
                }
            }
        }

        if let Some(dev) = validated_dev.as_deref().filter(|s| !s.trim().is_empty()) {
            let already_routed = daemon
                .routed_device
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|cur| cur == dev);
            if !already_routed && move_pid_streams_to_sink(daemon.pid, dev).is_ok() {
                *daemon.routed_device.lock().unwrap() = Some(dev.to_string());
            }
        }

        Ok(track_gen)
    }

    pub fn snapshot(&self, track_gen: u64) -> SoloistSnapshot {
        let inner = self.inner.lock().unwrap();
        if let Some(ref hib) = inner.hibernated {
            if hib.track_gen == track_gen {
                return SoloistSnapshot {
                    position_sec: hib.position_sec,
                    duration_sec: hib.duration_sec,
                    paused: true,
                    ended: false,
                    error: None,
                };
            }
        }
        let Some(ref d) = inner.daemon else {
            return SoloistSnapshot::default();
        };
        let ds = d.state.lock().unwrap();
        let Some(ref at) = ds.active_track else {
            return SoloistSnapshot::default();
        };
        if at.track_gen != track_gen {
            return SoloistSnapshot::default();
        }
        at.snapshot_with(
            &ds.daemon_status,
            ds.inactive,
            &ds.observed_uri,
            ds.closed,
            Instant::now(),
        )
    }

    pub fn pause(&self, track_gen: u64, paused: bool) -> Result<PauseAction, String> {
        let daemon = {
            let inner = self.inner.lock().unwrap();
            if let Some(ref hib) = inner.hibernated {
                if hib.track_gen == track_gen {
                    if paused {
                        return Ok(PauseAction::Done);
                    }
                    return Ok(PauseAction::WakeFromHibernation {
                        offset_sec: hib.position_sec,
                    });
                }
            }
            let Some(ref d) = inner.daemon else {
                return Err("Spotify Soloist は停止しています".to_string());
            };
            Arc::clone(d)
        };

        {
            let ds = daemon.state.lock().unwrap();
            let valid = ds
                .active_track
                .as_ref()
                .is_some_and(|at| at.track_gen == track_gen)
                && !ds.closed
                && !ds.inactive
                && !matches!(ds.daemon_status.as_str(), "idle" | "stopped");
            if !valid {
                return Err("Spotify Soloist は停止しています".to_string());
            }
        }

        daemon.send_command(if paused { "pause" } else { "play" }, None)?;

        {
            let mut ds = daemon.state.lock().unwrap();
            let now = Instant::now();
            let cur_status = ds.daemon_status.clone();
            let cur_inactive = ds.inactive;
            let cur_obs = ds.observed_uri.clone();
            if let Some(ref mut at) = ds.active_track {
                if at.track_gen == track_gen {
                    let pos = at.current_pos(&cur_status, cur_inactive, &cur_obs, now);
                    at.position_sec = pos;
                    at.anchor = Some(now);
                    at.paused = paused;
                    at.user_paused = paused;
                    at.paused_since = if paused { Some(now) } else { None };
                    at.speed = if paused { 0.0 } else { 1.0 };
                }
            }
        }

        Ok(PauseAction::Done)
    }

    pub fn seek_to(&self, track_gen: u64, pos: Duration) -> Result<(), String> {
        let daemon = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(ref mut hib) = inner.hibernated {
                if hib.track_gen == track_gen {
                    let mut sec = pos.as_secs_f64().max(0.0);
                    if hib.duration_sec > 0.0 {
                        sec = sec.min(hib.duration_sec);
                    }
                    hib.position_sec = sec;
                    return Ok(());
                }
            }
            let Some(ref d) = inner.daemon else {
                return Err("Spotify Soloist は停止しています".to_string());
            };
            Arc::clone(d)
        };

        {
            let ds = daemon.state.lock().unwrap();
            let valid = ds
                .active_track
                .as_ref()
                .is_some_and(|at| at.track_gen == track_gen && at.started && !at.ended)
                && !ds.closed
                && !ds.inactive
                && !matches!(ds.daemon_status.as_str(), "idle" | "stopped");
            if !valid {
                return Err("Spotify Soloist は停止しています".to_string());
            }
        }

        let ms = pos.as_millis() as u64;
        daemon.send_command("seek", Some(json!({ "position_ms": ms })))?;
        {
            let mut ds = daemon.state.lock().unwrap();
            if let Some(ref mut at) = ds.active_track {
                if at.track_gen == track_gen {
                    let mut sec = pos.as_secs_f64().max(0.0);
                    if at.duration_sec > 0.0 {
                        sec = sec.min(at.duration_sec);
                    }
                    at.position_sec = sec;
                    at.max_pos_sec = at.max_pos_sec.max(sec);
                    at.anchor = Some(Instant::now());
                }
            }
        }
        Ok(())
    }

    pub fn set_volume(&self, percent: i32) -> Result<(), String> {
        let daemon = {
            let inner = self.inner.lock().unwrap();
            inner.daemon.clone()
        };
        let Some(d) = daemon else {
            return Ok(());
        };
        let clamped = percent.clamp(0, 100);
        let active = {
            let ds = d.state.lock().unwrap();
            ds.active_track.is_some()
                && !ds.closed
                && !ds.inactive
                && !matches!(ds.daemon_status.as_str(), "idle" | "stopped")
        };
        if active {
            d.send_command("set_volume", Some(json!({ "volume": clamped })))?;
            *d.last_volume_pct.lock().unwrap() = Some(clamped);
        }
        Ok(())
    }

    pub fn set_device(&self, dev: &str) -> Result<(), String> {
        let daemon = {
            let inner = self.inner.lock().unwrap();
            inner.daemon.clone()
        };
        let Some(d) = daemon else {
            return Ok(());
        };
        if d.is_done() {
            return Ok(());
        }
        move_pid_streams_to_sink(d.pid, dev)?;
        *d.routed_device.lock().unwrap() = Some(dev.trim().to_string());
        Ok(())
    }

    pub fn stop_playback(&self) {
        let daemon = {
            let mut inner = self.inner.lock().unwrap();
            inner.active_track_gen = None;
            inner.hibernated = None;
            if inner.daemon.is_some() {
                inner.stopped_since = Some(Instant::now());
            } else {
                inner.stopped_since = None;
            }
            inner.daemon.clone()
        };
        if let Some(d) = daemon {
            let waiter = {
                let mut ds = d.state.lock().unwrap();
                ds.active_track = None;
                ds.autoplay_pause_needed = None;
                ds.ready_waiter.clone()
            };
            if let Some(rp) = waiter {
                notify_ready_pair(&rp);
            }
            if !d.is_done() && d.has_ws() {
                let _ = d.send_command("pause", None);
            }
        }
    }

    pub fn stop_playback_if_gen(&self, track_gen: u64) {
        let should_stop = {
            let inner = self.inner.lock().unwrap();
            inner.active_track_gen == Some(track_gen)
        };
        if should_stop {
            self.stop_playback();
        }
    }

    /// 実行中の Soloist セッションを終了して `soloist-session/.lock` を解放する（再起動可能）。
    pub fn release_session(&self) {
        let waiter = {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutting_down {
                return;
            }
            inner.active_track_gen = None;
            inner.hibernated = None;
            inner.stopped_since = None;
            inner.active_waiter.take()
        };
        if let Some(rp) = waiter {
            notify_ready_pair(&rp);
        }

        let daemon = {
            let _life = self.lifecycle_lock.lock().unwrap();
            let mut inner = self.inner.lock().unwrap();
            inner.daemon.take()
        };
        if let Some(d) = daemon {
            d.close();
        }
    }

    pub fn shutdown_now(&self) {
        self.housekeeper_stop.store(true, Ordering::SeqCst);
        {
            let (lk, cv) = &*self.housekeeper_wake;
            let mut w = lk.lock().unwrap();
            *w = true;
            cv.notify_all();
        }

        let waiter = {
            let mut inner = self.inner.lock().unwrap();
            inner.shutting_down = true;
            inner.active_track_gen = None;
            inner.hibernated = None;
            inner.stopped_since = None;
            inner.active_waiter.take()
        };
        if let Some(rp) = waiter {
            notify_ready_pair(&rp);
        }

        let daemon = {
            let _life = self.lifecycle_lock.lock().unwrap();
            let mut inner = self.inner.lock().unwrap();
            inner.daemon.take()
        };
        if let Some(d) = daemon {
            d.close();
        }

        if let Some(h) = self.housekeeper_handle.lock().unwrap().take() {
            let _ = h.join();
        }
    }

    #[cfg(test)]
    pub fn daemon_pid(&self) -> Option<u32> {
        let inner = self.inner.lock().unwrap();
        inner
            .daemon
            .as_ref()
            .filter(|d| !d.is_done())
            .map(|d| d.pid)
    }
}

impl Drop for SoloistManager {
    fn drop(&mut self) {
        self.shutdown_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn pw_dump_filters_only_matching_audio_output_streams() {
        let pid = std::process::id();
        let graph = serde_json::json!([
            {
                "id": 4,
                "type": "PipeWire:Interface:Client",
                "info": { "props": { "application.process.id": pid.to_string() } }
            },
            {
                "id": 6,
                "type": "PipeWire:Interface:Node",
                "info": { "props": { "client.id": 4, "media.class": "Stream/Input/Audio", "object.serial": 11 } }
            },
            {
                "id": 7,
                "type": "PipeWire:Interface:Node",
                "info": { "props": { "client.id": 4, "media.class": "Stream/Output/Audio", "object.serial": 12 } }
            },
            {
                "id": 9,
                "type": "PipeWire:Interface:Node",
                "info": { "props": { "client.id": 999, "media.class": "Stream/Output/Audio", "object.serial": 99 } }
            }
        ]);
        let serials = pw_dump_node_serials(graph.to_string().as_bytes(), pid).unwrap();
        assert_eq!(serials.len(), 1);
        assert!(serials.contains("12"));
    }

    fn ws_server_handshake(conn: &mut TcpStream) -> BufReader<TcpStream> {
        let mut reader = BufReader::new(conn.try_clone().unwrap());
        let mut ws_key = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.trim().split_once(':') {
                if k.eq_ignore_ascii_case("sec-websocket-key") {
                    ws_key = v.trim().to_string();
                }
            }
        }
        let mut sha = Sha1::new();
        sha.update(ws_key.as_bytes());
        sha.update(WS_GUID.as_bytes());
        let accept = base64::engine::general_purpose::STANDARD.encode(sha.finalize());
        write!(
            conn,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .unwrap();
        reader
    }

    fn ws_server_send_text(conn: &mut TcpStream, text: &str) {
        let b = text.as_bytes();
        let mut hdr = Vec::new();
        hdr.push(0x81);
        if b.len() < 126 {
            hdr.push(b.len() as u8);
        } else {
            hdr.push(126);
            hdr.extend_from_slice(&(b.len() as u16).to_be_bytes());
        }
        conn.write_all(&hdr).unwrap();
        conn.write_all(b).unwrap();
    }

    fn ws_server_read_frame(reader: &mut BufReader<TcpStream>) -> Option<(u8, String)> {
        let mut hdr = [0u8; 2];
        if reader.read_exact(&mut hdr).is_err() {
            return None;
        }
        let opcode = hdr[0] & 0x0f;
        let masked = (hdr[1] & 0x80) != 0;
        let mut len = (hdr[1] & 0x7f) as usize;
        if len == 126 {
            let mut b = [0u8; 2];
            reader.read_exact(&mut b).ok()?;
            len = u16::from_be_bytes(b) as usize;
        }
        let mask = if masked {
            let mut m = [0u8; 4];
            reader.read_exact(&mut m).ok()?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut payload).ok()?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
        }
        Some((opcode, String::from_utf8_lossy(&payload).into_owned()))
    }

    #[test]
    fn loopback_ws_client_completes_handshake_and_roundtrips_json() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut reader = ws_server_handshake(&mut conn);

            // Wait longer than client's poll_frame timeout so Timeout occurs with no frame corruption.
            thread::sleep(Duration::from_millis(80));

            // Send Ping first.
            conn.write_all(&[0x89, 2, b'h', b'i']).unwrap();
            let (pong_op, pong_body) = ws_server_read_frame(&mut reader).unwrap();
            assert_eq!(pong_op, 0x0a);
            assert_eq!(pong_body, "hi");

            // Send fragmented server->client unmasked text frames.
            let part1 = br#"{"type":"command_"#;
            let part2 = br#"result","command":"pause"}"#;
            conn.write_all(&[0x01, part1.len() as u8]).unwrap();
            conn.write_all(part1).unwrap();
            conn.write_all(&[0x80, part2.len() as u8]).unwrap();
            conn.write_all(part2).unwrap();

            let (op, client_sent) = ws_server_read_frame(&mut reader).unwrap();
            assert_eq!(op, 0x01);
            client_sent
        });

        let (mut ws_r, mut ws_w) =
            LoopbackWs::connect(&format!("ws://{addr}"), Duration::from_secs(2)).unwrap();
        assert_eq!(ws_r.poll_frame(Duration::from_millis(25)).unwrap(), WsPoll::Timeout);

        let ping = ws_r.poll_frame(Duration::from_secs(2)).unwrap();
        assert_eq!(ping, WsPoll::Ping(b"hi".to_vec()));
        ws_w.send_pong(b"hi").unwrap();

        let text = ws_r.poll_frame(Duration::from_secs(2)).unwrap();
        assert_eq!(
            text,
            WsPoll::Text(r#"{"type":"command_result","command":"pause"}"#.to_string())
        );

        ws_w.send_text(r#"{"type":"command","command":"pause"}"#)
            .unwrap();
        drop(ws_w);
        drop(ws_r);
        let client_sent = srv.join().unwrap();
        assert_eq!(client_sent, r#"{"type":"command","command":"pause"}"#);
    }

    fn make_test_paths(tmp: &tempfile::TempDir) -> (AppPaths, PathBuf) {
        let data_dir = tmp.path().join("data");
        let dir = data_dir.join("soloist-session");
        fs::create_dir_all(&dir).unwrap();
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            data_dir,
            state_dir: tmp.path().join("state"),
        };
        (paths, dir)
    }

    fn write_fake_soloist_script(tmp: &tempfile::TempDir, dir: &Path, port: u16, spawn_counter: &Path) -> PathBuf {
        let script = tmp.path().join("fake-soloist.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho x >> '{}'\necho $$ > '{}/soloist.pid'\necho {port} > '{}/ws.port'\ntrap 'exit 0' INT TERM\nwhile true; do sleep 0.05; done\n",
                spawn_counter.display(),
                dir.display(),
                dir.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        script
    }

    #[test]
    fn soloist_daemon_reuses_single_process_across_track_switches_and_survives_caller_thread_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, dir) = make_test_paths(&tmp);
        let counter_path = tmp.path().join("spawns.log");
        let uri1 = "spotify:track:7ARdIf5FN6O98lHSuOgtYI";
        let uri2 = "spotify:track:0ZnvQc8Ql8foFq4aprS3ke";

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir_srv = dir.clone();
        let ws_conns = Arc::new(AtomicUsize::new(0));
        let ws_conns_srv = Arc::clone(&ws_conns);

        let _srv = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            ws_conns_srv.fetch_add(1, Ordering::SeqCst);
            let mut reader = ws_server_handshake(&mut conn);
            ws_server_send_text(&mut conn, r#"{"type":"auth_state","logged_in":true}"#);

            while dir_srv.exists() {
                let Some((_, raw)) = ws_server_read_frame(&mut reader) else {
                    break;
                };
                let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let cmd = val["command"].as_str().unwrap_or("");
                ws_server_send_text(
                    &mut conn,
                    &json!({"type": "command_result", "command": cmd}).to_string(),
                );
                if cmd == "play" {
                    if let Some(uri) = val["uri"].as_str() {
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_millis();
                        let ev = json!({
                            "type": "playback_state",
                            "status": "playing",
                            "is_active": true,
                            "item": {
                                "uri": uri,
                                "decorations": { "playback": { "duration_ms": 200000 } }
                            },
                            "position": { "position_ms": 0, "timestamp_ms": now_ms, "speed": 1.0 }
                        });
                        ws_server_send_text(&mut conn, &ev.to_string());
                    }
                }
            }
        });

        let script = write_fake_soloist_script(&tmp, &dir, port, &counter_path);
        let mgr = SoloistManager::with_config(
            paths,
            Some(script),
            Duration::from_secs(30),
            Duration::from_secs(30),
        );

        // 一時スレッドから Track 1 を起動し、スレッド終了後も子プロセスが生存し続けることを検証する。
        let mgr_t1 = Arc::clone(&mgr);
        let tg1 = thread::spawn(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let ready = Arc::new((Mutex::new(false), Condvar::new()));
            mgr_t1
                .play_track(uri1, 200.0, 0.0, 46, "", cancel, ready)
                .unwrap()
        })
        .join()
        .unwrap();

        let pid1 = mgr.daemon_pid().unwrap();
        thread::sleep(Duration::from_millis(800));
        let snap1 = mgr.snapshot(tg1);
        assert!(snap1.error.is_none());
        assert!(!snap1.ended);
        assert!(snap1.position_sec > 0.3);

        // Track 2 へ切り替え、同一 PID・同一 WS 接続が再利用されることを検証する。
        let cancel2 = Arc::new(AtomicBool::new(false));
        let ready2 = Arc::new((Mutex::new(false), Condvar::new()));
        let tg2 = mgr
            .play_track(uri2, 200.0, 0.0, 46, "", cancel2, ready2)
            .unwrap();
        let pid2 = mgr.daemon_pid().unwrap();
        assert_eq!(pid1, pid2);
        assert_eq!(ws_conns.load(Ordering::SeqCst), 1);
        assert_eq!(
            fs::read_to_string(&counter_path).unwrap().lines().count(),
            1
        );
        let snap2 = mgr.snapshot(tg2);
        assert!(snap2.error.is_none());
        assert!(!snap2.ended);

        mgr.shutdown_now();
    }

    #[test]
    fn soloist_daemon_detects_natural_end_and_autoplay_transition() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, dir) = make_test_paths(&tmp);
        let counter_path = tmp.path().join("spawns.log");
        let uri1 = "spotify:track:1111111111111111111111";
        let uri2 = "spotify:track:2222222222222222222222";
        let uri3 = "spotify:track:3333333333333333333334";
        let uri_auto = "spotify:track:9999999999999999999999";

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let pause_seen = Arc::new(AtomicBool::new(false));
        let pause_seen_srv = Arc::clone(&pause_seen);
        let (step_tx, step_rx) = mpsc::channel::<&'static str>();

        let _srv = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut reader = ws_server_handshake(&mut conn);
            let conn_w = Arc::new(Mutex::new(conn));
            {
                let mut w = conn_w.lock().unwrap();
                ws_server_send_text(&mut w, r#"{"type":"auth_state","logged_in":true}"#);
            }

            let conn_ev = Arc::clone(&conn_w);
            let _ev_sender = thread::spawn(move || {
                while let Ok(action) = step_rx.recv() {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_millis();
                    let ev = match action {
                        "emit_idle" => json!({
                            "type": "playback_changed",
                            "status": "idle",
                            "is_active": true,
                            "item": { "uri": uri1 }
                        }),
                        "emit_autoplay" => json!({
                            "type": "track_changed",
                            "status": "playing",
                            "is_active": true,
                            "item": {
                                "uri": uri_auto,
                                "decorations": { "playback": { "duration_ms": 180000 } }
                            },
                            "position": { "position_ms": 0, "timestamp_ms": now_ms, "speed": 1.0 }
                        }),
                        "emit_transfer" => json!({
                            "type": "device_changed",
                            "is_active": false
                        }),
                        _ => break,
                    };
                    let mut w = conn_ev.lock().unwrap();
                    ws_server_send_text(&mut w, &ev.to_string());
                }
            });

            loop {
                let Some((_, raw)) = ws_server_read_frame(&mut reader) else {
                    break;
                };
                let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let cmd = val["command"].as_str().unwrap_or("");
                let mut w = conn_w.lock().unwrap();
                ws_server_send_text(
                    &mut w,
                    &json!({"type": "command_result", "command": cmd}).to_string(),
                );
                if cmd == "pause" {
                    pause_seen_srv.store(true, Ordering::SeqCst);
                } else if cmd == "play" {
                    if let Some(uri) = val["uri"].as_str() {
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_millis();
                        let (dur_ms, pos_ms) = if uri == uri3 {
                            (100000, 10000)
                        } else {
                            (10000, 9500)
                        };
                        let ev = json!({
                            "type": "playback_state",
                            "status": "playing",
                            "is_active": true,
                            "item": {
                                "uri": uri,
                                "decorations": { "playback": { "duration_ms": dur_ms } }
                            },
                            "position": { "position_ms": pos_ms, "timestamp_ms": now_ms, "speed": 1.0 }
                        });
                        ws_server_send_text(&mut w, &ev.to_string());
                    }
                }
            }
        });

        let script = write_fake_soloist_script(&tmp, &dir, port, &counter_path);
        let mgr = SoloistManager::with_config(
            paths,
            Some(script),
            Duration::from_secs(30),
            Duration::from_secs(30),
        );

        let tg1 = mgr
            .play_track(
                uri1,
                10.0,
                0.0,
                46,
                "",
                Arc::new(AtomicBool::new(false)),
                Arc::new((Mutex::new(false), Condvar::new())),
            )
            .unwrap();
        step_tx.send("emit_idle").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !mgr.snapshot(tg1).ended && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let s1 = mgr.snapshot(tg1);
        assert!(s1.ended);
        assert!(s1.error.is_none());

        // Autoplay で別 URI へ遷移した場合も ended=true となり自動 pause が送られる。
        let tg2 = mgr
            .play_track(
                uri2,
                10.0,
                0.0,
                46,
                "",
                Arc::new(AtomicBool::new(false)),
                Arc::new((Mutex::new(false), Condvar::new())),
            )
            .unwrap();
        step_tx.send("emit_autoplay").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while (!mgr.snapshot(tg2).ended || !pause_seen.load(Ordering::SeqCst))
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        let s2 = mgr.snapshot(tg2);
        assert!(s2.ended);
        assert!(s2.error.is_none());
        assert!(pause_seen.load(Ordering::SeqCst));

        // 曲途中で外部デバイスへ切り替わった場合は ended=false のまま 3 秒後にエラーになる。
        let tg3 = mgr
            .play_track(
                uri3,
                100.0,
                0.0,
                46,
                "",
                Arc::new(AtomicBool::new(false)),
                Arc::new((Mutex::new(false), Condvar::new())),
            )
            .unwrap();
        step_tx.send("emit_transfer").unwrap();
        thread::sleep(Duration::from_millis(3150));
        let s3 = mgr.snapshot(tg3);
        assert!(!s3.ended);
        assert!(s3.error.is_some());

        mgr.shutdown_now();
    }

    #[test]
    fn soloist_manager_idle_reap_and_pause_hibernation_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, dir) = make_test_paths(&tmp);
        let counter_path = tmp.path().join("spawns.log");
        let uri1 = "spotify:track:3333333333333333333333";

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir_srv = dir.clone();
        let seen_cmds: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cmds_srv = Arc::clone(&seen_cmds);

        let _srv = thread::spawn(move || {
            while dir_srv.exists() {
                let Ok((mut conn, _)) = listener.accept() else {
                    break;
                };
                let mut reader = ws_server_handshake(&mut conn);
                ws_server_send_text(&mut conn, r#"{"type":"auth_state","logged_in":true}"#);
                while dir_srv.exists() {
                    let Some((_, raw)) = ws_server_read_frame(&mut reader) else {
                        break;
                    };
                    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                        continue;
                    };
                    let cmd = val["command"].as_str().unwrap_or("").to_string();
                    seen_cmds_srv.lock().unwrap().push(raw);
                    ws_server_send_text(
                        &mut conn,
                        &json!({"type": "command_result", "command": cmd}).to_string(),
                    );
                    if cmd == "play" {
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_millis();
                        let ev = json!({
                            "type": "playback_state",
                            "status": "playing",
                            "is_active": true,
                            "item": {
                                "uri": uri1,
                                "decorations": { "playback": { "duration_ms": 180000 } }
                            },
                            "position": { "position_ms": 12000, "timestamp_ms": now_ms, "speed": 1.0 }
                        });
                        ws_server_send_text(&mut conn, &ev.to_string());
                    } else if cmd == "pause" {
                        ws_server_send_text(
                            &mut conn,
                            &json!({
                                "type": "playback_changed",
                                "status": "paused",
                                "is_active": true,
                                "item": { "uri": uri1 }
                            })
                            .to_string(),
                        );
                    }
                }
            }
        });

        let script = write_fake_soloist_script(&tmp, &dir, port, &counter_path);
        let mgr = SoloistManager::with_config(
            paths,
            Some(script),
            Duration::from_millis(150),
            Duration::from_millis(150),
        );

        let tg1 = mgr
            .play_track(
                uri1,
                180.0,
                0.0,
                46,
                "",
                Arc::new(AtomicBool::new(false)),
                Arc::new((Mutex::new(false), Condvar::new())),
            )
            .unwrap();
        let pid1 = mgr.daemon_pid().unwrap();

        // 一時停止 → 150ms 経過で自動休止（プロセス終了 + 位置維持）
        assert_eq!(mgr.pause(tg1, true).unwrap(), PauseAction::Done);
        let deadline = Instant::now() + Duration::from_secs(2);
        while mgr.daemon_pid().is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(mgr.daemon_pid().is_none());

        let hib_snap = mgr.snapshot(tg1);
        assert!(hib_snap.paused);
        assert!(!hib_snap.ended);
        assert!(hib_snap.error.is_none());
        assert!(hib_snap.position_sec >= 11.9);

        // 休止中のシーク & 再開で WakeFromHibernation が返り、保存位置から復帰する
        mgr.seek_to(tg1, Duration::from_secs(33)).unwrap();
        assert_eq!(mgr.snapshot(tg1).position_sec, 33.0);
        assert_eq!(
            mgr.pause(tg1, false).unwrap(),
            PauseAction::WakeFromHibernation { offset_sec: 33.0 }
        );

        let tg2 = mgr
            .play_track(
                uri1,
                180.0,
                33.0,
                46,
                "",
                Arc::new(AtomicBool::new(false)),
                Arc::new((Mutex::new(false), Condvar::new())),
            )
            .unwrap();
        let pid2 = mgr.daemon_pid().unwrap();
        assert_ne!(pid1, pid2);
        assert!(mgr.snapshot(tg2).position_sec >= 32.9);

        // stop_playback() 後も 150ms で自動解放される
        mgr.stop_playback();
        let deadline = Instant::now() + Duration::from_secs(2);
        while mgr.daemon_pid().is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(mgr.daemon_pid().is_none());
        assert!(seen_cmds
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("\"position_ms\":33000")));

        mgr.shutdown_now();
    }
}
