//! Android ミラーリングの GTK/GLib 非依存コア論理 (`core.py` 互換)。

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::OnceLock;

use qrcode::{Color, EcLevel, QrCode};
use regex::Regex;

pub const APP_ID: &str = "org.nixos.AndroidMirroring";
pub const APP_NAME: &str = "Android ミラーリング";
pub const WINDOW_TITLE: &str = APP_NAME;

pub const TURN_SCREEN_OFF: bool = true;
pub const POWER_OFF_ON_CLOSE: bool = true;
pub const KEEP_ACTIVE: bool = true;
pub const BORDERLESS: bool = true;
pub const FREE_ASPECT: bool = true;
pub const KEYBOARD_MODE: &str = "uhid";

pub const CAMERA_CARD_LABEL: &str = "Android Camera";
pub const CAMERA_FACINGS: [&str; 2] = ["back", "front"];
pub const CAMERA_ASPECT: &str = "16:9";
pub const CAMERA_MAX_SIZE: u32 = 1920;

pub const PAIRING_SERVICE: &str = "_adb-tls-pairing._tcp";
pub const CONNECT_SERVICE: &str = "_adb-tls-connect._tcp";
pub const PAIRING_NAME_PREFIX: &str = "nixos-";

pub const DEVICE_NAME_ARGS: [&str; 4] = ["settings", "get", "global", "device_name"];
pub const MODEL_PROPERTY: &str = "ro.product.model";
pub const KEYGUARD_ARGS: [&str; 4] = ["dumpsys", "window", "|", "grep", ]; // 5 args below

pub fn keyguard_cmd_args() -> [&'static str; 5] {
    ["dumpsys", "window", "|", "grep", "isKeyguardShowing"]
}

pub const HOST_ERROR: &str = "IP アドレスまたは端末名を入力してください。";

pub const SCRCPY_EXIT_SUCCESS: i32 = 0;
pub const SCRCPY_EXIT_FAILURE: i32 = 1;
pub const SCRCPY_EXIT_DISCONNECTED: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub properties: BTreeMap<String, String>,
}

impl AdbDevice {
    pub fn transport(&self) -> &'static str {
        static HOST_PORT: OnceLock<Regex> = OnceLock::new();
        let hp = HOST_PORT.get_or_init(|| {
            Regex::new(r"^(\[[0-9A-Fa-f:.%]+\]|[A-Za-z0-9.-]+):\d+$").unwrap()
        });
        if self.properties.contains_key("usb") {
            return "usb";
        }
        if self.serial.contains(&format!(".{CONNECT_SERVICE}"))
            || self.serial.contains("._adb._tcp")
            || hp.is_match(&self.serial)
        {
            return "wireless";
        }
        if self.serial.starts_with("emulator-") {
            return "emulator";
        }
        "usb"
    }

    pub fn ready(&self) -> bool {
        self.state == "device"
    }

    pub fn model(&self) -> String {
        self.properties
            .get("model")
            .map(|m| m.replace('_', " "))
            .unwrap_or_default()
    }
}

fn transport_priority(transport: &str) -> usize {
    match transport {
        "usb" => 0,
        "wireless" => 1,
        "emulator" => 2,
        _ => 9,
    }
}

pub fn parse_device_name(text: &str) -> String {
    let name = text.trim();
    if name.is_empty() || name == "null" {
        String::new()
    } else {
        name.to_string()
    }
}

pub fn parse_adb_devices(text: &str) -> Vec<AdbDevice> {
    static PROP_RE: OnceLock<Regex> = OnceLock::new();
    let prop_re = PROP_RE.get_or_init(|| Regex::new(r"^([a-z_]+):(\S*)$").unwrap());
    let mut devices = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('*')
            || line.starts_with("List of devices")
            || line.starts_with("adb server")
            || line.starts_with("adb: ")
        {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 2 {
            continue;
        }
        let serial = tokens[0].to_string();
        let mut state_tokens = Vec::new();
        let mut properties = BTreeMap::new();
        for token in &tokens[1..] {
            if let Some(cap) = prop_re.captures(token) {
                if !state_tokens.is_empty() {
                    properties.insert(cap[1].to_string(), cap[2].to_string());
                    continue;
                }
            }
            if properties.is_empty() {
                state_tokens.push(*token);
            }
        }
        let mut state = state_tokens.join(" ");
        if state.starts_with("no permissions") {
            state = "no permissions".to_string();
        }
        devices.push(AdbDevice {
            serial,
            state,
            properties,
        });
    }
    devices
}

pub fn choose_device<'a>(
    devices: &'a [AdbDevice],
    preferred_serial: Option<&str>,
) -> Option<&'a AdbDevice> {
    let ready: Vec<&AdbDevice> = devices.iter().filter(|d| d.ready()).collect();
    if let Some(pref) = preferred_serial.filter(|s| !s.is_empty()) {
        if let Some(found) = ready.iter().find(|d| d.serial == pref) {
            return Some(*found);
        }
    }
    ready
        .into_iter()
        .enumerate()
        .min_by_key(|(idx, d)| (transport_priority(d.transport()), *idx))
        .map(|(_, d)| d)
}

pub fn device_problem(devices: &[AdbDevice]) -> Option<String> {
    if devices.iter().any(|d| d.ready()) {
        return None;
    }
    let states: Vec<&str> = devices.iter().map(|d| d.state.as_str()).collect();
    if states.contains(&"unauthorized") {
        return Some(
            "スマートフォンに表示されている「USB デバッグを許可しますか?」で「許可」をタップしてください。"
                .into(),
        );
    }
    if states.contains(&"no permissions") {
        return Some(
            "USB の端末を開く権限がありません。udev の規則 (adbusers グループ) を確認してください。"
                .into(),
        );
    }
    if states.contains(&"authorizing") || states.contains(&"connecting") {
        return Some("スマートフォンとの接続を確立しています…".into());
    }
    if states.contains(&"offline") {
        return Some(
            "スマートフォンが応答していません。ケーブルを挿し直すか、USB デバッグをいったんオフにしてからオンにしてください。"
                .into(),
        );
    }
    if !states.is_empty() {
        let mut sorted = states;
        sorted.sort_unstable();
        return Some(format!(
            "スマートフォンの状態が「{}」のため使えません。",
            sorted[0]
        ));
    }
    None
}

pub fn split_track_frames(buffer: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
    let mut frames = Vec::new();
    let mut offset = 0usize;
    while buffer.len() - offset >= 4 {
        let Ok(hdr) = std::str::from_utf8(&buffer[offset..offset + 4]) else {
            return (frames, Vec::new());
        };
        let Ok(len) = usize::from_str_radix(hdr, 16) else {
            return (frames, Vec::new());
        };
        if buffer.len() - offset - 4 < len {
            break;
        }
        frames.push(buffer[offset + 4..offset + 4 + len].to_vec());
        offset += 4 + len;
    }
    (frames, buffer[offset..].to_vec())
}

// --- mDNS / pair / connect --------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsService {
    pub instance: String,
    pub service_type: String,
    pub address: String,
}

impl MdnsService {
    pub fn host(&self) -> String {
        split_host(&self.address)
    }
}

pub fn split_host(address: &str) -> String {
    let host = match address.rsplit_once(':') {
        Some((h, _)) => h,
        None => address,
    };
    host.trim_matches(['[', ']']).to_string()
}

fn normalize_service_type(value: &str) -> String {
    let v = value.trim().trim_end_matches('.');
    v.strip_suffix(".local").unwrap_or(v).to_string()
}

pub fn parse_mdns_services(text: &str) -> Vec<MdnsService> {
    let mut services = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("List of discovered") || line.starts_with('*') {
            continue;
        }
        let mut parts: Vec<&str> = line.split('\t').filter(|p| !p.is_empty()).collect();
        if parts.len() < 3 {
            parts = line.rsplitn(3, char::is_whitespace).collect();
            parts.reverse();
        }
        if parts.len() < 3 {
            continue;
        }
        let instance = parts[0].trim().to_string();
        let service_type = normalize_service_type(parts[1]);
        let address = parts[parts.len() - 1].trim().to_string();
        if !service_type.starts_with("_adb") {
            continue;
        }
        services.push(MdnsService {
            instance,
            service_type,
            address,
        });
    }
    services
}

pub fn find_pairing_service<'a>(services: &'a [MdnsService], name: &str) -> Option<&'a MdnsService> {
    services
        .iter()
        .find(|s| s.service_type == PAIRING_SERVICE && s.instance == name)
}

pub fn connect_services(services: &[MdnsService]) -> Vec<MdnsService> {
    services
        .iter()
        .filter(|s| s.service_type == CONNECT_SERVICE)
        .cloned()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairResult {
    pub ok: bool,
    pub address: String,
    pub guid: String,
    pub message: String,
}

pub fn parse_pair_output(text: &str) -> PairResult {
    static PAIR_OK: OnceLock<Regex> = OnceLock::new();
    let re = PAIR_OK
        .get_or_init(|| Regex::new(r"Successfully paired to (\S+)(?:\s+\[guid=([^\]]+)\])?").unwrap());
    if let Some(cap) = re.captures(text) {
        return PairResult {
            ok: true,
            address: cap[1].to_string(),
            guid: cap.get(2).map(|m| m.as_str()).unwrap_or("").to_string(),
            message: String::new(),
        };
    }
    let last = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .next_back()
        .unwrap_or("adb pair が失敗しました");
    let mut msg = last.to_string();
    for prefix in ["Failed:", "error:", "adb: error:"] {
        if let Some(rest) = msg.strip_prefix(prefix) {
            msg = rest.trim().to_string();
            break;
        }
    }
    PairResult {
        ok: false,
        address: String::new(),
        guid: String::new(),
        message: msg,
    }
}

pub fn parse_connect_output(text: &str) -> bool {
    static FAIL_RE: OnceLock<Regex> = OnceLock::new();
    static OK_RE: OnceLock<Regex> = OnceLock::new();
    let fail = FAIL_RE.get_or_init(|| Regex::new(r"(?i)\b(failed|cannot|unable)\b").unwrap());
    let ok = OK_RE.get_or_init(|| Regex::new(r"(?i)\b(already )?connected to\b").unwrap());
    let lower = text.to_lowercase();
    !fail.is_match(&lower) && ok.is_match(&lower)
}

pub fn match_connect_service<'a>(
    services: &'a [MdnsService],
    guid: &str,
    host: &str,
) -> Option<&'a MdnsService> {
    if !guid.is_empty() {
        if let Some(s) = services
            .iter()
            .find(|s| s.service_type == CONNECT_SERVICE && s.instance == guid)
        {
            return Some(s);
        }
    }
    if !host.is_empty() {
        if let Some(s) = services
            .iter()
            .find(|s| s.service_type == CONNECT_SERVICE && s.host() == host)
        {
            return Some(s);
        }
    }
    None
}

pub fn match_paired_device<'a>(
    devices: &'a [AdbDevice],
    guid: &str,
    host: &str,
) -> Option<&'a AdbDevice> {
    for d in devices {
        if !d.ready() {
            continue;
        }
        if !guid.is_empty() && d.serial.starts_with(guid) {
            return Some(d);
        }
        if !host.is_empty() && d.transport() == "wireless" && split_host(&d.serial) == host {
            return Some(d);
        }
    }
    None
}

// --- Manual / Tailscale Endpoint --------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualEndpoint {
    pub host: String,
    pub port: u16,
    pub pair_port: Option<u16>,
    pub pairing_code: String,
}

impl ManualEndpoint {
    pub fn endpoint(&self) -> String {
        format_endpoint(&self.host, self.port)
    }

    pub fn pair_endpoint(&self) -> Option<String> {
        self.pair_port.map(|pp| format_endpoint(&self.host, pp))
    }
}

pub fn format_endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn split_endpoint(text: &str) -> (String, String) {
    if let Some(rest) = text.strip_prefix('[') {
        if let Some((h, p)) = rest.split_once("]:") {
            if !h.is_empty() && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                return (h.to_string(), p.to_string());
            }
        }
        return (String::new(), String::new());
    }
    if let Some((h, p)) = text.rsplit_once(':') {
        if !h.is_empty() && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && !h.contains(':') {
            return (h.to_string(), p.to_string());
        }
    }
    (String::new(), String::new())
}

fn clean_ip(text: &str) -> Option<String> {
    static DOTTED: OnceLock<Regex> = OnceLock::new();
    let dotted = DOTTED.get_or_init(|| Regex::new(r"^[0-9.]+$").unwrap());
    let addr: IpAddr = if text.contains(':') {
        IpAddr::V6(text.parse::<Ipv6Addr>().ok()?)
    } else if dotted.is_match(text) {
        IpAddr::V4(text.parse::<Ipv4Addr>().ok()?)
    } else {
        return None;
    };
    if addr.is_multicast() || addr.is_unspecified() {
        return None;
    }
    Some(addr.to_string())
}

fn clean_host(text: &str) -> Result<String, &'static str> {
    static LABEL_RE: OnceLock<Regex> = OnceLock::new();
    static DOTTED: OnceLock<Regex> = OnceLock::new();
    let label_re = LABEL_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$").unwrap());
    let dotted = DOTTED.get_or_init(|| Regex::new(r"^[0-9.]+$").unwrap());

    let host = text.trim();
    if host.is_empty() {
        return Err("スマートフォンの IP アドレスまたは端末名を入力してください。");
    }
    if host.chars().any(|c| (c as u32) <= 0x20 || (c as u32) == 0x7F) {
        return Err("IP アドレス・端末名に空白や入力できない文字が含まれています。");
    }
    if host.starts_with('-') {
        return Err("IP アドレス・端末名を「-」で始めることはできません。");
    }
    if host.contains('@') {
        return Err("IP アドレス・端末名にアカウント名やパスワードは使えません。");
    }
    if host.contains('/') || host.contains('\\') {
        return Err("http:// やパスを含めず、IP アドレスまたは端末名を入力してください。");
    }
    if host.starts_with('[') {
        if !host.ends_with(']') {
            return Err("IPv6 の IP アドレスは [fd7a:115c:a1e0::5] のように角括弧で囲んで入力してください。");
        }
        if host.contains("]:") {
            return Err("ポートは右側の「接続用ポート」に入力してください (ここには付けません)。");
        }
        let inner = &host[1..host.len() - 1];
        if inner.contains('%') {
            return Err("IPv6 の IP アドレスにスコープ ID は含めません。");
        }
        let Ok(v6) = inner.parse::<Ipv6Addr>() else {
            return Err("IPv6 の IP アドレスは [fd7a:115c:a1e0::5] のように角括弧で囲んで入力してください。");
        };
        if v6.is_multicast() || v6.is_unspecified() {
            return Err("IPv6 の IP アドレスとして不正な値です。");
        }
        return Ok(v6.to_string());
    }
    if host.contains(':') {
        if let Some(ip) = clean_ip(host) {
            return Ok(ip);
        }
        return Err("ポートは右側の「接続用ポート」に入力してください (ここには付けません)。");
    }
    if let Some(ip) = clean_ip(host) {
        return Ok(ip);
    }
    let name = host.trim_end_matches('.');
    if dotted.is_match(name) {
        return Err(HOST_ERROR);
    }
    if name.len() > 253 || !name.split('.').all(|lbl| label_re.is_match(lbl)) {
        return Err(HOST_ERROR);
    }
    Ok(host.to_string())
}

fn clean_port(text: &str, label: &str) -> Result<u16, String> {
    let raw = text.trim();
    if raw.is_empty() {
        return Err(format!(
            "{label}を入力してください。「ワイヤレス デバッグ」画面に表示されている番号です。"
        ));
    }
    if raw.len() > 5 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{label}は半角数字 1〜5 桁で入力してください。"));
    }
    let val: u32 = raw.parse().unwrap_or(0);
    if !(1..=65535).contains(&val) {
        return Err(format!("{label}は 1〜65535 の範囲で入力してください。"));
    }
    Ok(val as u16)
}

pub fn parse_manual_connection(
    host: &str,
    port: &str,
    pair_port: &str,
    pairing_code: &str,
) -> Result<ManualEndpoint, String> {
    let ch = clean_host(host)?;
    let pv = clean_port(port, "接続用ポート")?;
    let pt = pair_port.trim();
    let code = pairing_code.trim();
    if pt.is_empty() != code.is_empty() {
        return Err(
            "ペア設定用ポートと 6 桁のコードは両方入力するか、どちらも空にしてください (ペア設定済みの端末は接続用ポートだけで繋がります)。"
                .into(),
        );
    }
    let pair_value = if pt.is_empty() {
        None
    } else {
        let pp = clean_port(pt, "ペア設定用ポート")?;
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err("ペア設定用コードはスマートフォンの画面に出る 6 桁の数字です。".into());
        }
        Some(pp)
    };
    Ok(ManualEndpoint {
        host: ch,
        port: pv,
        pair_port: pair_value,
        pairing_code: code.to_string(),
    })
}

pub fn parse_connect_address(text: &str) -> String {
    static CONN_RE: OnceLock<Regex> = OnceLock::new();
    let re = CONN_RE.get_or_init(|| Regex::new(r"(?i)(?:already )?connected to (\S+)").unwrap());
    re.captures(text).map(|c| c[1].to_string()).unwrap_or_default()
}

pub fn connect_resolved_host(text: &str, port: u16) -> String {
    let addr = parse_connect_address(text);
    if addr.is_empty() {
        return String::new();
    }
    let host = split_host(&addr);
    let Ok(addr_port) = addr.rsplit_once(':').map(|(_, p)| p).unwrap_or("").parse::<u16>() else {
        return String::new();
    };
    if addr_port != port {
        return String::new();
    }
    clean_ip(&host).unwrap_or_default()
}

fn canonical_host(value: &str) -> String {
    let stripped = value.trim_matches(['[', ']']);
    clean_ip(stripped).unwrap_or_else(|| stripped.to_lowercase())
}

pub fn match_endpoint_device<'a>(
    devices: &'a [AdbDevice],
    host: &str,
    port: u16,
    connected_host: &str,
) -> Option<&'a AdbDevice> {
    static HP: OnceLock<Regex> = OnceLock::new();
    let hp = HP.get_or_init(|| Regex::new(r"^(\[[0-9A-Fa-f:.%]+\]|[A-Za-z0-9.-]+):\d+$").unwrap());
    let wanted = canonical_host(host);
    let resolved = if connected_host.is_empty() {
        String::new()
    } else {
        canonical_host(connected_host)
    };
    for d in devices {
        if !d.ready() || !hp.is_match(&d.serial) {
            continue;
        }
        let d_host = canonical_host(&split_host(&d.serial));
        let Ok(d_port) = d.serial.rsplit_once(':').map(|(_, p)| p).unwrap_or("").parse::<u16>() else {
            continue;
        };
        if d_port != port {
            continue;
        }
        if d_host == wanted || (!resolved.is_empty() && d_host == resolved) {
            return Some(d);
        }
    }
    None
}

// --- QR Code ----------------------------------------------------------------

const NAME_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
const PASS_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

fn urandom_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    buf
}

pub fn make_pairing_credentials() -> (String, String) {
    let rnd = urandom_bytes(22);
    let suffix: String = rnd[..10]
        .iter()
        .map(|b| NAME_ALPHABET[(*b as usize) % NAME_ALPHABET.len()] as char)
        .collect();
    let pass: String = rnd[10..]
        .iter()
        .map(|b| PASS_ALPHABET[(*b as usize) % PASS_ALPHABET.len()] as char)
        .collect();
    (format!("{PAIRING_NAME_PREFIX}{suffix}"), pass)
}

fn escape_wifi(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub fn pairing_qr_text(name: &str, password: &str) -> String {
    format!(
        "WIFI:T:ADB;S:{};P:{};;",
        escape_wifi(name),
        escape_wifi(password)
    )
}

pub fn qr_matrix(text: &str) -> Vec<Vec<bool>> {
    let Ok(code) = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M) else {
        return Vec::new();
    };
    let w = code.width();
    let colors = code.to_colors();
    let mut out = Vec::with_capacity(w);
    for y in 0..w {
        let row: Vec<bool> = (0..w).map(|x| colors[y * w + x] == Color::Dark).collect();
        out.push(row);
    }
    out
}

// --- v4l2loopback -----------------------------------------------------------

pub fn find_v4l2_device(label: &str, sysfs_root: &Path, dev_root: &Path) -> Option<String> {
    static V_RE: OnceLock<Regex> = OnceLock::new();
    let vre = V_RE.get_or_init(|| Regex::new(r"^video(\d+)$").unwrap());
    let rd = fs::read_dir(sysfs_root).ok()?;
    let mut candidates: Vec<(u64, String)> = Vec::new();
    for entry in rd.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if let Some(cap) = vre.captures(&fname) {
            if let Ok(idx) = cap[1].parse::<u64>() {
                candidates.push((idx, fname));
            }
        }
    }
    candidates.sort_by_key(|(i, _)| *i);
    for (_, fname) in candidates {
        if let Ok(raw) = fs::read(sysfs_root.join(&fname).join("name")) {
            let name = String::from_utf8_lossy(&raw).trim().to_string();
            if name == label {
                return Some(dev_root.join(fname).to_string_lossy().into_owned());
            }
        }
    }
    None
}

// --- scrcpy / open-app / keyguard -------------------------------------------

pub fn valid_package_name(name: &str) -> bool {
    static PKG_RE: OnceLock<Regex> = OnceLock::new();
    let re = PKG_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+$").unwrap());
    !name.contains('\n') && re.is_match(name)
}

pub fn open_app_args(package: &str, display_id: Option<i32>) -> Result<Vec<String>, String> {
    if !valid_package_name(package) {
        return Err(format!("not an Android package name: {package:?}"));
    }
    Ok(match display_id {
        None => vec![
            "monkey".into(),
            "-p".into(),
            package.into(),
            "-c".into(),
            "android.intent.category.LAUNCHER".into(),
            "1".into(),
        ],
        Some(id) => vec![
            "am".into(),
            "start".into(),
            "--display".into(),
            id.to_string(),
            "-a".into(),
            "android.intent.action.MAIN".into(),
            "-c".into(),
            "android.intent.category.LAUNCHER".into(),
            "--activity-reset-task-if-needed".into(),
            package.into(),
        ],
    })
}

pub fn mirror_args(
    serial: &str,
    flex: bool,
    start_app: Option<&str>,
    turn_screen_off: bool,
    keep_active: bool,
    borderless: bool,
    free_aspect: bool,
    title: &str,
    keyboard: &str,
) -> Result<Vec<String>, String> {
    if keyboard != "sdk" && keyboard != "uhid" {
        return Err(format!("keyboard must be 'sdk' or 'uhid': {keyboard:?}"));
    }
    let mut args = vec![
        "-s".into(),
        serial.into(),
        "--window-title".into(),
        title.into(),
    ];
    if let Some(pkg) = start_app {
        if !valid_package_name(pkg) {
            return Err(format!("not an Android package name: {pkg:?}"));
        }
        args.push(format!("--start-app={pkg}"));
    }
    if borderless {
        args.push("--window-borderless".into());
    }
    if free_aspect {
        args.push("--no-window-aspect-ratio-lock".into());
    }
    if turn_screen_off {
        args.push("--turn-screen-off".into());
    }
    if keep_active {
        args.push("--keep-active".into());
    }
    args.push(format!("--keyboard={keyboard}"));
    if flex {
        args.push("--new-display".into());
        args.push("--flex-display".into());
    }
    Ok(args)
}

pub fn camera_args(serial: &str, facing: &str, sink: &str) -> Result<Vec<String>, String> {
    if !CAMERA_FACINGS.contains(&facing) {
        return Err(format!("camera facing must be back or front: {facing:?}"));
    }
    Ok(vec![
        "-s".into(),
        serial.into(),
        "--video-source=camera".into(),
        format!("--camera-facing={facing}"),
        format!("--camera-ar={CAMERA_ASPECT}"),
        format!("--max-size={CAMERA_MAX_SIZE}"),
        "--no-audio".into(),
        "--no-window".into(),
        "--no-control".into(),
        "--no-playback".into(),
        format!("--v4l2-sink={sink}"),
    ])
}

pub fn scrcpy_environment(activation_token: Option<&str>) -> HashMap<&'static str, Option<String>> {
    let mut env = HashMap::new();
    env.insert("SDL_APP_ID", Some(APP_ID.to_string()));
    env.insert(
        "XDG_ACTIVATION_TOKEN",
        activation_token.filter(|s| !s.is_empty()).map(str::to_string),
    );
    env.insert("DESKTOP_STARTUP_ID", None);
    env
}

pub fn scrcpy_ready(line: &str, kind: &str) -> bool {
    if kind == "camera" {
        line.contains("v4l2 sink started")
    } else {
        line.contains("Texture:")
    }
}

pub fn parse_new_display_id(line: &str) -> Option<i32> {
    static DISP_RE: OnceLock<Regex> = OnceLock::new();
    let re = DISP_RE.get_or_init(|| Regex::new(r"New display: .*\(id=(\d+)\)").unwrap());
    re.captures(line)?.get(1)?.as_str().parse().ok()
}

pub fn classify_exit(status: i32, stopped_by_us: bool) -> &'static str {
    if stopped_by_us || status == SCRCPY_EXIT_SUCCESS {
        "normal"
    } else if status == SCRCPY_EXIT_DISCONNECTED {
        "disconnected"
    } else {
        "failed"
    }
}

pub fn failure_summary(lines: &[String]) -> String {
    for line in lines.iter().rev() {
        let t = line.trim();
        for prefix in ["[server] ERROR:", "ERROR:"] {
            if let Some(rest) = t.strip_prefix(prefix) {
                return rest.trim().to_string();
            }
        }
    }
    for line in lines.iter().rev() {
        let t = line.trim();
        if t.starts_with("WARN:") || t.starts_with("[server] WARN:") {
            if let Some((_, rest)) = t.split_once(':') {
                return rest.trim().to_string();
            }
        }
    }
    String::new()
}

pub fn sleep_args() -> Vec<String> {
    vec!["input".into(), "keyevent".into(), "KEYCODE_SLEEP".into()]
}

pub fn parse_keyguard_showing(text: &str) -> Option<bool> {
    for tok in text.split_whitespace() {
        if let Some(val) = tok.strip_prefix("isKeyguardShowing=") {
            if val == "true" {
                return Some(true);
            }
            if val == "false" {
                return Some(false);
            }
        }
    }
    None
}

pub fn keyboard_settings_args() -> Vec<String> {
    vec![
        "am".into(),
        "start".into(),
        "-a".into(),
        "android.settings.HARD_KEYBOARD_SETTINGS".into(),
    ]
}

pub fn keyevent_args(keycode: &str, display_id: Option<i32>) -> Vec<String> {
    let mut args = vec!["input".into()];
    if let Some(id) = display_id {
        args.push("-d".into());
        args.push(id.to_string());
    }
    args.push("keyevent".into());
    args.push(keycode.into());
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const DEVICES_USB: &str = "List of devices attached\n62251JEA315065         device usb:2-1 product:stallion model:Pixel_10a device:stallion transport_id:1\n\n";
    const DEVICES_MIXED: &str = "List of devices attached\nadb-62251JEA315065-1GAcWj._adb-tls-connect._tcp device product:stallion model:Pixel_10a device:stallion transport_id:4\n192.168.0.50:5555      device product:oriole model:Pixel_6 device:oriole transport_id:5\n62251JEA315065         device usb:2-1 product:stallion model:Pixel_10a device:stallion transport_id:1\n";

    #[test]
    fn devices_and_selection_match_core_py() {
        let usb = parse_adb_devices(DEVICES_USB);
        assert_eq!(usb.len(), 1);
        assert_eq!(usb[0].model(), "Pixel 10a");
        assert_eq!(usb[0].transport(), "usb");

        let mixed = parse_adb_devices(DEVICES_MIXED);
        assert_eq!(choose_device(&mixed, None).unwrap().serial, "62251JEA315065");
        assert_eq!(
            choose_device(&mixed, Some("192.168.0.50:5555")).unwrap().serial,
            "192.168.0.50:5555"
        );
    }

    #[test]
    fn track_frames_and_mdns_parsing() {
        let payload = b"62251JEA315065 device\n";
        let frame = format!("{:04x}{}", payload.len(), std::str::from_utf8(payload).unwrap());
        let (frames, rest) = split_track_frames(frame.as_bytes());
        assert_eq!(frames.len(), 1);
        assert!(rest.is_empty());

        let mdns = "List of discovered mdns services\nnixos-abc\t_adb-tls-pairing._tcp.\t192.168.0.2:37123\n";
        let svcs = parse_mdns_services(mdns);
        assert_eq!(find_pairing_service(&svcs, "nixos-abc").unwrap().host(), "192.168.0.2");
    }

    #[test]
    fn manual_endpoints_and_validation() {
        for host in ["100.64.0.5", "phone.tailnet.ts.net", "[fd7a:115c:a1e0::5]"] {
            let t = parse_manual_connection(host, "45123", "", "").unwrap();
            let (h2, p2) = split_endpoint(&t.endpoint());
            assert_eq!(parse_manual_connection(&h2, &p2, "", "").unwrap(), t);
        }
        for bad in ["", "http://phone", "-phone", "999.1.1.1", "[fd7a::1%eth0]", "0.0.0.0"] {
            assert!(parse_manual_connection(bad, "45123", "", "").is_err(), "{bad}");
        }
        for bad_port in ["", "0", "65536", "-1", "²", "１２３４", "1.5"] {
            assert!(parse_manual_connection("phone", bad_port, "", "").is_err());
        }
    }

    #[test]
    fn qr_v4l2_and_scrcpy_args() {
        assert_eq!(
            pairing_qr_text("a;b", "p:\""),
            r#"WIFI:T:ADB;S:a\;b;P:p\:\";;"#
        );
        let mat = qr_matrix(&pairing_qr_text("nixos-abcdefghij", "Abcdef123456"));
        assert!(mat.len() >= 21);
        assert_eq!((mat.len() - 17) % 4, 0);
        assert!(mat[0][..7].iter().all(|&b| b));

        let tmp: TempDir = tempfile::tempdir().unwrap();
        let sysfs = tmp.path().join("sys/class/video4linux");
        fs::create_dir_all(sysfs.join("video10")).unwrap();
        fs::create_dir_all(sysfs.join("video2")).unwrap();
        fs::write(sysfs.join("video10/name"), "Android Camera\n").unwrap();
        fs::write(sysfs.join("video2/name"), "Android Camera\n").unwrap();
        assert_eq!(
            find_v4l2_device(CAMERA_CARD_LABEL, &sysfs, Path::new("/dev")),
            Some("/dev/video2".into())
        );

        assert!(valid_package_name("jp.naver.line.android"));
        assert!(!valid_package_name("com.example\n"));
        assert!(mirror_args("S", true, None, true, true, true, true, APP_NAME, "uhid")
            .unwrap()
            .contains(&"--flex-display".to_string()));
    }
}
