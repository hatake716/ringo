//! Native Printers settings page backed by `org.opensuse.CupsPkHelper.Mechanism`
//! D-Bus API, CUPS CLI tools (`lpstat`, `lpinfo`, `lpoptions`, `lp`,
//! `cupsenable`, `cupsdisable`), and Avahi (`avahi-browse`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use glib::clone;

use crate::helpers;

const CUPS_PK_DEST: &str = "org.opensuse.CupsPkHelper.Mechanism";
const CUPS_PK_PATH: &str = "/";
const CUPS_PK_IFACE: &str = "org.opensuse.CupsPkHelper.Mechanism";
const CUPS_DEFAULT_SOCKET: &str = "/run/cups/cups.sock";
const CUPS_SOCKET_TIMEOUT: Duration = Duration::from_secs(3);

const DRIVER_LIST_LIMIT: usize = 60;
const D_BUS_DEVICES_TIMEOUT_MS: i32 = 20_000;
const D_BUS_ADMIN_TIMEOUT_MS: i32 = 30_000;
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

const TEST_PAGE_PATHS: &[&str] = &[
    "/etc/cups/path/share/cups/data/default-testpage.pdf",
    "/etc/cups/path/share/cups/data/testprint",
    "/run/current-system/sw/share/cups/data/default-testpage.pdf",
    "/run/current-system/sw/share/cups/data/testprint",
];

const MANUAL_PROTOCOLS: &[(&str, &str)] = &[
    ("ipp", "IPP (インターネット印刷プロトコル)"),
    ("ipps", "IPPS (暗号化 IPP)"),
    ("socket", "AppSocket / HP JetDirect (9100)"),
    ("lpd", "LPD / LPR"),
];

const INITIAL_PAPER_SIZES: &[(&str, &str)] = &[
    ("", "ドライバの既定値"),
    ("A4", "A4 (210 × 297 mm)"),
    ("B5", "B5 (182 × 257 mm)"),
    ("A3", "A3 (297 × 420 mm)"),
    ("Hagaki", "はがき (100 × 148 mm)"),
    ("jpn_hagaki_100x148mm", "はがき IPP (100 × 148 mm)"),
    ("L", "L判 (89 × 127 mm)"),
    ("Letter", "レター (Letter)"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterInfo {
    pub name: String,
    pub state: String,
    pub uri: String,
    pub default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub uri: String,
    pub class: String,
    pub info: String,
    pub make_and_model: String,
    pub device_id: String,
    pub location: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverModel {
    pub ppd_name: String,
    pub description: String,
    pub search_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverChoice {
    PpdName(String),
    PpdFile(String),
}

impl DriverChoice {
    fn display_label(&self, models: Option<&[DriverModel]>) -> String {
        match self {
            DriverChoice::PpdName(ppd) => {
                if ppd == "everywhere" {
                    return "自動設定（IPP Everywhere / ドライバーレス）".to_string();
                }
                if let Some(list) = models {
                    if let Some(m) = list.iter().find(|m| m.ppd_name == *ppd) {
                        return m.description.clone();
                    }
                }
                ppd.clone()
            }
            DriverChoice::PpdFile(path) => {
                let fname = Path::new(path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(path.as_str());
                format!("PPD ファイル: {fname}")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PpdOption {
    pub key: String,
    pub label: String,
    pub choices: Vec<String>,
    pub default: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrinterDetails {
    pub description: String,
    pub location: String,
    pub driver_label: String,
    pub options: Vec<PpdOption>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PrinterView {
    List,
    Add,
    Configure(String),
}

fn state_label(state: &str) -> &str {
    match state {
        "idle" => "待機中",
        "printing" => "印刷中",
        "disabled" | "stopped" => "停止中",
        other => other,
    }
}

fn command_exists(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

fn run_cups(cmd: &str, args: &[&str]) -> Option<String> {
    if !command_exists(cmd) {
        return None;
    }
    let out = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return Some(String::new());
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn run_cmd_result(cmd: &str, args: &[&str]) -> Result<String, String> {
    if !command_exists(cmd) {
        return Err(format!("{cmd} が見つかりません"));
    }
    let out = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("{cmd} の実行に失敗しました: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if detail.is_empty() {
            format!("{cmd} が終了コード {} で失敗しました", out.status)
        } else {
            detail
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn run_async<T, W, F>(work: W, on_done: F)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    F: FnOnce(T) + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    let mut callback = Some(on_done);
    glib::timeout_add_local(Duration::from_millis(16), move || match rx.try_recv() {
        Ok(result) => {
            if let Some(cb) = callback.take() {
                cb(result);
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
    });
}

// ============================================================================
// Pure parsing, recommendation, localization, and validation logic
// ============================================================================

pub fn parse_printers(lpstat_p: &str, lpstat_v: &str, lpstat_d: &str) -> Vec<PrinterInfo> {
    let mut devices: HashMap<String, String> = HashMap::new();
    for line in lpstat_v.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("device for ") {
            if let Some((name, uri)) = rest.split_once(':') {
                devices.insert(name.trim().to_string(), uri.trim().to_string());
            }
        }
    }

    let default_printer = lpstat_d
        .split_once(':')
        .map(|(_, rhs)| rhs.trim().to_string())
        .unwrap_or_default();

    let mut result = Vec::new();
    for line in lpstat_p.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("printer ") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        if parts.next() != Some("is") {
            continue;
        }
        let Some(state_tok) = parts.next() else {
            continue;
        };
        let state: String = state_tok
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if state.is_empty() {
            continue;
        }
        result.push(PrinterInfo {
            name: name.to_string(),
            state,
            uri: devices.get(name).cloned().unwrap_or_default(),
            default: name == default_printer,
        });
    }
    result
}

pub fn parse_devices_map(map: &HashMap<String, String>) -> Vec<DiscoveredDevice> {
    let mut indices: HashSet<usize> = HashSet::new();
    for key in map.keys() {
        if let Some(idx_str) = key.strip_prefix("device-uri:") {
            if let Ok(idx) = idx_str.parse::<usize>() {
                indices.insert(idx);
            }
        }
    }
    let mut sorted_indices: Vec<usize> = indices.into_iter().collect();
    sorted_indices.sort_unstable();

    let mut out = Vec::new();
    for idx in sorted_indices {
        let uri = map
            .get(&format!("device-uri:{idx}"))
            .map(|s| s.trim())
            .unwrap_or_default();
        if !uri.contains("://") {
            continue;
        }
        let get_field = |prefix: &str| {
            map.get(&format!("{prefix}:{idx}"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        out.push(DiscoveredDevice {
            uri: uri.to_string(),
            class: get_field("device-class"),
            info: get_field("device-info"),
            make_and_model: get_field("device-make-and-model"),
            device_id: get_field("device-id"),
            location: get_field("device-location"),
        });
    }
    out
}

pub fn parse_lpinfo_devices(output: &str) -> Vec<DiscoveredDevice> {
    let mut devices = Vec::new();
    let mut current: Option<DiscoveredDevice> = None;

    let flush = |cur: &mut Option<DiscoveredDevice>, out: &mut Vec<DiscoveredDevice>| {
        if let Some(dev) = cur.take() {
            if dev.uri.contains("://") {
                out.push(dev);
            }
        }
    };

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Device:") {
            flush(&mut current, &mut devices);
            let uri = rest
                .trim()
                .strip_prefix("uri =")
                .map(str::trim)
                .unwrap_or_default()
                .to_string();
            current = Some(DiscoveredDevice {
                uri,
                class: String::new(),
                info: String::new(),
                make_and_model: String::new(),
                device_id: String::new(),
                location: String::new(),
            });
            continue;
        }
        let Some(dev) = current.as_mut() else {
            continue;
        };
        if let Some(v) = trimmed.strip_prefix("class =") {
            dev.class = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("info =") {
            dev.info = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("make-and-model =") {
            dev.make_and_model = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("device-id =") {
            dev.device_id = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("location =") {
            dev.location = v.trim().to_string();
        }
    }
    flush(&mut current, &mut devices);
    devices
}

fn unescape_avahi(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let d0 = bytes[i + 1];
            let d1 = bytes[i + 2];
            let d2 = bytes[i + 3];
            if d0.is_ascii_digit() && d1.is_ascii_digit() && d2.is_ascii_digit() {
                let val =
                    ((d0 - b'0') as u16) * 100 + ((d1 - b'0') as u16) * 10 + ((d2 - b'0') as u16);
                if val <= 255 {
                    out.push(val as u8);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn parse_avahi_txt(txt_field: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut rest = txt_field;
    while let Some(start) = rest.find('"') {
        rest = &rest[start + 1..];
        let mut entry = String::new();
        let mut chars = rest.char_indices();
        let mut end_idx = None;
        let mut escaped = false;
        for (idx, ch) in chars.by_ref() {
            if escaped {
                entry.push('\\');
                entry.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                end_idx = Some(idx);
                break;
            } else {
                entry.push(ch);
            }
        }
        let Some(end) = end_idx else {
            break;
        };
        let decoded = unescape_avahi(&entry);
        if let Some((k, v)) = decoded.split_once('=') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
        rest = &rest[end + 1..];
    }
    map
}

pub fn parse_avahi_browse(output: &str) -> Vec<DiscoveredDevice> {
    let mut devices = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("=;") {
            continue;
        }
        // Format: =;iface;proto;name;type;domain;hostname;address;port;txt...
        let fields: Vec<&str> = trimmed.splitn(10, ';').collect();
        if fields.len() < 10 {
            continue;
        }
        let proto = fields[2].trim();
        let name = unescape_avahi(fields[3].trim());
        let svc_type = fields[4].trim();
        let hostname = fields[6].trim();
        let address = fields[7].trim();
        let port = fields[8].trim();
        let txt = parse_avahi_txt(fields[9]);

        let scheme = match svc_type {
            "_ipps._tcp" => "ipps",
            "_ipp._tcp" => "ipp",
            "_printer._tcp" => "lpd",
            _ => continue,
        };

        // Prefer IPv4 address or hostname over link-local IPv6 to avoid zone IDs in URIs.
        let host = if !address.is_empty() && proto == "IPv4" {
            address
        } else if !hostname.is_empty() {
            hostname
        } else if !address.is_empty() {
            if address.contains(':') && !address.starts_with('[') {
                // Skip bare IPv6 link-local when hostname is unavailable
                continue;
            }
            address
        } else {
            continue;
        };

        let rp = txt
            .get("rp")
            .map(|s| s.trim_start_matches('/'))
            .unwrap_or(if scheme == "lpd" { "queue" } else { "ipp/print" });
        let default_port = if scheme == "lpd" { "515" } else { "631" };
        let port_part = if port.is_empty() || port == default_port {
            String::new()
        } else {
            format!(":{port}")
        };
        let uri = if rp.is_empty() {
            format!("{scheme}://{host}{port_part}/")
        } else {
            format!("{scheme}://{host}{port_part}/{rp}")
        };

        let mfg = txt.get("usb_mfg").cloned().unwrap_or_default();
        let mdl = txt.get("usb_mdl").cloned().unwrap_or_default();
        let ty = txt.get("ty").cloned().unwrap_or_default();
        let note = txt.get("note").cloned().unwrap_or_default();

        let make_and_model = if !ty.is_empty() {
            ty
        } else if !mfg.is_empty() || !mdl.is_empty() {
            format!("{mfg} {mdl}").trim().to_string()
        } else {
            name.clone()
        };

        let mut device_id_parts = Vec::new();
        if !mfg.is_empty() {
            device_id_parts.push(format!("MFG:{mfg}"));
        }
        if !mdl.is_empty() {
            device_id_parts.push(format!("MDL:{mdl}"));
        }

        devices.push(DiscoveredDevice {
            uri,
            class: "network".to_string(),
            info: if name.is_empty() {
                make_and_model.clone()
            } else {
                name
            },
            make_and_model,
            device_id: device_id_parts.join(";"),
            location: note,
        });
    }
    devices
}

pub fn parse_lpinfo_models(output: &str) -> Vec<DriverModel> {
    let mut models = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((ppd_name, desc)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let description = if ppd_name == "everywhere" {
            "自動設定（IPP Everywhere / ドライバーレス）".to_string()
        } else {
            desc.trim().to_string()
        };
        let ppd_trimmed = ppd_name.trim().to_string();
        let search_key = helpers::normalize_search(&format!("{description} {ppd_trimmed}"));
        models.push(DriverModel {
            ppd_name: ppd_trimmed,
            description,
            search_key,
        });
    }
    models.sort_by(|a, b| {
        let a_ev = a.ppd_name == "everywhere";
        let b_ev = b.ppd_name == "everywhere";
        b_ev.cmp(&a_ev)
            .then_with(|| a.search_key.cmp(&b.search_key))
            .then_with(|| a.ppd_name.cmp(&b.ppd_name))
    });
    models
}

fn device_id_value(device_id: &str, keys: &[&str]) -> String {
    for part in device_id.split(';') {
        if let Some((k, v)) = part.split_once(':') {
            if keys.iter().any(|cand| k.trim().eq_ignore_ascii_case(cand)) {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

fn tokenize_alnum(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| tok.len() >= 2)
        .map(|tok| tok.to_ascii_lowercase())
        .collect()
}

fn is_ipp_uri(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    lower.starts_with("ipp://")
        || lower.starts_with("ipps://")
        || (lower.starts_with("dnssd://")
            && (lower.contains("_ipp._tcp") || lower.contains("_ipps._tcp")))
}

pub fn recommend_driver(device: &DiscoveredDevice, models: &[DriverModel]) -> Option<String> {
    let has_model = |name: &str| models.iter().any(|m| m.ppd_name == name);

    if is_ipp_uri(&device.uri) {
        if has_model("everywhere") || models.is_empty() {
            return Some("everywhere".to_string());
        }
    }

    let mfg = device_id_value(&device.device_id, &["MFG", "MANUFACTURER"]);
    let mdl = device_id_value(&device.device_id, &["MDL", "MODEL"]);
    let mfg_tokens: HashSet<String> = tokenize_alnum(&mfg).into_iter().collect();
    let mut query_tokens: HashSet<String> = tokenize_alnum(&device.make_and_model)
        .into_iter()
        .collect();
    for t in tokenize_alnum(&mfg) {
        query_tokens.insert(t);
    }
    for t in tokenize_alnum(&mdl) {
        query_tokens.insert(t);
    }
    if query_tokens.is_empty() {
        query_tokens.extend(tokenize_alnum(&device.info));
    }

    if !query_tokens.is_empty() {
        let mut best: Option<(&DriverModel, i32)> = None;
        for model in models {
            if model.ppd_name == "raw" || model.ppd_name == "everywhere" {
                continue;
            }
            let desc_lower = model.description.to_ascii_lowercase();
            let model_tokens: HashSet<String> = tokenize_alnum(&desc_lower).into_iter().collect();
            let mut score: i32 = 0;

            for qt in &query_tokens {
                if model_tokens.contains(qt) {
                    // Numbers / model codes (e.g. "l2350dw", "ep880") carry more weight
                    let has_digit = qt.chars().any(|c| c.is_ascii_digit());
                    if mfg_tokens.contains(qt) {
                        score += 12;
                    } else if has_digit {
                        score += 10;
                    } else {
                        score += 4;
                    }
                } else if qt.len() >= 4 && desc_lower.contains(qt) {
                    score += 5;
                }
            }

            if !mdl.is_empty() && desc_lower.contains(&mdl.to_ascii_lowercase()) {
                score += 25;
            }
            if !device.make_and_model.is_empty()
                && !device.make_and_model.eq_ignore_ascii_case("unknown")
                && desc_lower.contains(&device.make_and_model.to_ascii_lowercase())
            {
                score += 20;
            }

            // Require a meaningful match (at least one model token or strong score)
            if score >= 14 {
                let replace = match best {
                    None => true,
                    Some((_, best_score)) => score > best_score,
                };
                if replace {
                    best = Some((model, score));
                }
            }
        }
        if let Some((model, _)) = best {
            return Some(model.ppd_name.clone());
        }
    }

    if is_ipp_uri(&device.uri) {
        Some("everywhere".to_string())
    } else if has_model("drv:///cupsfilters.drv/pwgrast.ppd") {
        Some("drv:///cupsfilters.drv/pwgrast.ppd".to_string())
    } else if has_model("drv:///sample.drv/generic.ppd") {
        Some("drv:///sample.drv/generic.ppd".to_string())
    } else {
        models.first().map(|m| m.ppd_name.clone())
    }
}

pub fn parse_ppd_options(lpoptions_l: &str) -> Vec<PpdOption> {
    let mut options = Vec::new();
    for line in lpoptions_l.lines() {
        let trimmed = line.trim();
        let Some((lhs, rhs)) = trimmed.split_once(':') else {
            continue;
        };
        let (key, label) = match lhs.split_once('/') {
            Some((k, l)) => (k.trim(), l.trim()),
            None => (lhs.trim(), lhs.trim()),
        };
        if key.is_empty() {
            continue;
        }
        let mut choices = Vec::new();
        let mut default = String::new();
        for tok in rhs.split_whitespace() {
            if let Some(val) = tok.strip_prefix('*') {
                if !val.is_empty() {
                    default = val.to_string();
                    choices.push(val.to_string());
                }
            } else if !tok.is_empty() {
                choices.push(tok.to_string());
            }
        }
        if !choices.is_empty() {
            options.push(PpdOption {
                key: key.to_string(),
                label: if label.is_empty() {
                    key.to_string()
                } else {
                    label.to_string()
                },
                choices,
                default,
            });
        }
    }
    options
}

pub fn is_primary_option(key: &str) -> bool {
    matches!(
        key,
        "PageSize"
            | "media"
            | "Duplex"
            | "sides"
            | "ColorModel"
            | "print-color-mode"
            | "InputSlot"
            | "MediaSource"
            | "MediaType"
            | "Resolution"
            | "cupsPrintQuality"
            | "PrintQuality"
    )
}

pub fn option_title_ja(key: &str, fallback_label: &str) -> String {
    match key {
        "PageSize" | "media" => "用紙サイズ".to_string(),
        "Duplex" | "sides" => "両面印刷".to_string(),
        "ColorModel" | "print-color-mode" => "カラーモード".to_string(),
        "InputSlot" | "MediaSource" => "給紙方法".to_string(),
        "MediaType" => "用紙の種類".to_string(),
        "Resolution" | "cupsPrintQuality" | "PrintQuality" => "印刷品質・解像度".to_string(),
        _ => fallback_label.to_string(),
    }
}

pub fn option_value_ja(key: &str, value: &str) -> String {
    match (key, value) {
        ("Duplex" | "sides", "None" | "one-sided") => "片面".to_string(),
        ("Duplex", "DuplexNoTumble") | ("sides", "two-sided-long-edge") => {
            "両面（長辺とじ）".to_string()
        }
        ("Duplex", "DuplexTumble") | ("sides", "two-sided-short-edge") => {
            "両面（短辺とじ）".to_string()
        }
        ("ColorModel" | "print-color-mode", "Gray" | "Grayscale" | "monochrome" | "KGray") => {
            "グレースケール（白黒）".to_string()
        }
        ("ColorModel" | "print-color-mode", "RGB" | "Color" | "color") => "カラー".to_string(),
        ("ColorModel" | "print-color-mode", "auto") => "自動".to_string(),
        ("ColorModel", "CMYK") => "カラー (CMYK)".to_string(),
        ("PageSize" | "media", "Letter") => "レター (Letter)".to_string(),
        ("PageSize" | "media", "Legal") => "リーガル (Legal)".to_string(),
        ("PageSize" | "media", "Hagaki" | "jpn_hagaki_100x148mm") => {
            "はがき (100 × 148 mm)".to_string()
        }
        ("PageSize" | "media", "Postcard") => "ポストカード".to_string(),
        ("PageSize" | "media", "iso_a4_210x297mm") => "A4 (210 × 297 mm)".to_string(),
        ("PageSize" | "media", "iso_a3_297x420mm") => "A3 (297 × 420 mm)".to_string(),
        ("PageSize" | "media", "jis_b5_182x257mm") => "B5 (182 × 257 mm)".to_string(),
        ("cupsPrintQuality" | "PrintQuality", "Draft") => "下書き（高速）".to_string(),
        ("cupsPrintQuality" | "PrintQuality", "Normal") => "標準".to_string(),
        ("cupsPrintQuality" | "PrintQuality", "High") => "高品質".to_string(),
        _ => value.to_string(),
    }
}

pub fn sanitize_printer_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_underscore = false;
    for ch in raw.trim().chars() {
        let ok = ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.';
        if ok {
            out.push(ch);
            last_underscore = ch == '_';
        } else if !out.is_empty() && !last_underscore {
            out.push('_');
            last_underscore = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches(|c| c == '_' || c == '.' || c == '-');
    if trimmed.is_empty() {
        "Printer".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn validate_printer_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("プリンター名を入力してください");
    }
    if name.len() > 127 {
        return Err("プリンター名は 127 バイト以内にしてください");
    }
    if name
        .chars()
        .any(|c| c.is_whitespace() || c == '/' || c == '#' || c.is_control())
    {
        return Err("プリンター名に空白・/・#・制御文字は使えません");
    }
    Ok(())
}

pub fn normalize_manual_uri(input: &str, scheme: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains("://") {
        return trimmed.to_string();
    }
    let (host, path) = match trimmed.split_once('/') {
        Some((h, p)) => (h.trim(), p.trim()),
        None => (trimmed, ""),
    };
    if host.is_empty() {
        return String::new();
    }
    let has_port = host.rsplit_once(':').is_some_and(|(h, p)| {
        !h.is_empty() && !h.contains('[') && p.chars().all(|c| c.is_ascii_digit())
    }) || host.contains("]:");

    match scheme {
        "ipps" => {
            let p = if path.is_empty() { "ipp/print" } else { path };
            format!("ipps://{host}/{p}")
        }
        "socket" => {
            if has_port {
                format!("socket://{host}")
            } else {
                format!("socket://{host}:9100")
            }
        }
        "lpd" => {
            let p = if path.is_empty() { "queue" } else { path };
            format!("lpd://{host}/{p}")
        }
        _ => {
            let p = if path.is_empty() { "ipp/print" } else { path };
            format!("ipp://{host}/{p}")
        }
    }
}

fn extract_host_from_input(input: &str) -> String {
    let trimmed = input.trim();
    let without_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next().unwrap_or_default();
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    if let Some(stripped) = host_port.strip_prefix('[') {
        return stripped
            .split(']')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    host_port
        .split(':')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn uri_dedup_key(uri: &str) -> String {
    uri.trim().trim_end_matches('/').to_ascii_lowercase()
}

// ============================================================================
// CupsPkHelper D-Bus & CUPS CLI backend
// ============================================================================

fn call_cups_pk(
    method: &str,
    params: Option<&glib::Variant>,
    timeout_ms: i32,
) -> Result<glib::Variant, String> {
    let bus = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE)
        .map_err(|e| format!("システムバスに接続できません: {}", e.message()))?;
    bus.call_sync(
        Some(CUPS_PK_DEST),
        CUPS_PK_PATH,
        CUPS_PK_IFACE,
        method,
        params,
        None,
        gio::DBusCallFlags::NONE,
        timeout_ms,
        gio::Cancellable::NONE,
    )
    .map_err(|e| {
        let (_, msg) = helpers::dbus_error_parts(&e);
        if msg.is_empty() {
            e.message().to_string()
        } else {
            msg
        }
    })
}

fn call_cups_pk_status(method: &str, params: &glib::Variant) -> Result<(), String> {
    let val = call_cups_pk(method, Some(params), D_BUS_ADMIN_TIMEOUT_MS)?;
    let (err_str,) = val
        .get::<(String,)>()
        .ok_or_else(|| format!("{method} の応答形式が不正です"))?;
    if err_str.is_empty() {
        Ok(())
    } else {
        Err(err_str)
    }
}

fn encode_ipp_attr(buf: &mut Vec<u8>, tag: u8, name: &str, val: &[u8]) {
    buf.push(tag);
    buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
    buf.extend_from_slice(name.as_bytes());
    buf.extend_from_slice(&(val.len() as u16).to_be_bytes());
    buf.extend_from_slice(val);
}

pub fn encode_ipp_request(op_id: u16, requested_attrs: &[&str]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(128);
    // IPP 2.0, operation-id, request-id = 1, operation-attributes-tag (0x01)
    buf.extend_from_slice(&[0x02, 0x00]);
    buf.extend_from_slice(&op_id.to_be_bytes());
    buf.extend_from_slice(&1u32.to_be_bytes());
    buf.push(0x01);

    encode_ipp_attr(&mut buf, 0x47, "attributes-charset", b"utf-8");
    encode_ipp_attr(&mut buf, 0x48, "attributes-natural-language", b"en");
    if let Some((first, rest)) = requested_attrs.split_first() {
        encode_ipp_attr(&mut buf, 0x44, "requested-attributes", first.as_bytes());
        for attr in rest {
            encode_ipp_attr(&mut buf, 0x44, "", attr.as_bytes());
        }
    }
    buf.push(0x03); // end-of-attributes-tag
    buf
}

pub fn decode_http_body(raw: &[u8]) -> Option<Vec<u8>> {
    let hdr_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_str = std::str::from_utf8(&raw[..hdr_end]).ok()?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next()?;
    let status_code = status_line.split_whitespace().nth(1)?;
    if status_code != "200" {
        return None;
    }

    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }

    let body = &raw[hdr_end + 4..];
    if !chunked {
        return Some(body.to_vec());
    }

    let mut decoded = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let rel_end = body[pos..].windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&body[pos..pos + rel_end]).ok()?;
        let hex_part = size_line.split(';').next()?.trim();
        let chunk_len = usize::from_str_radix(hex_part, 16).ok()?;
        pos += rel_end + 2;
        if chunk_len == 0 {
            return Some(decoded);
        }
        if pos + chunk_len > body.len() {
            return None;
        }
        decoded.extend_from_slice(&body[pos..pos + chunk_len]);
        pos += chunk_len;
        if body.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    Some(decoded)
}

fn read_ipp_u16(buf: &[u8], pos: &mut usize) -> Option<u16> {
    let end = pos.checked_add(2)?;
    let slice = buf.get(*pos..end)?;
    *pos = end;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

#[derive(Default)]
struct IppPrinterAccum {
    name: String,
    state: String,
    uri: String,
}

fn ipp_state_to_str(val: &[u8]) -> String {
    if val.len() == 4 {
        let code = i32::from_be_bytes([val[0], val[1], val[2], val[3]]);
        match code {
            3 => "idle".to_string(),
            4 => "printing".to_string(),
            5 => "stopped".to_string(),
            _ => "unknown".to_string(),
        }
    } else {
        "unknown".to_string()
    }
}

pub fn parse_ipp_printers(ipp: &[u8], default_name: &str) -> Option<Vec<PrinterInfo>> {
    if ipp.len() < 8 {
        return None;
    }
    let status = u16::from_be_bytes([ipp[2], ipp[3]]);
    if status == 0x0406 {
        // client-error-not-found ("No destinations added.")
        return Some(Vec::new());
    }
    if status >= 0x0400 {
        return None;
    }

    let mut pos = 8usize;
    let mut in_printer_group = false;
    let mut current: Option<IppPrinterAccum> = None;
    let mut last_name = String::new();
    let mut result = Vec::new();

    let flush_current = |cur: &mut Option<IppPrinterAccum>, out: &mut Vec<PrinterInfo>| {
        if let Some(p) = cur.take() {
            if !p.name.is_empty() {
                let state = if p.state.is_empty() {
                    "idle".to_string()
                } else {
                    p.state
                };
                let is_default = !default_name.is_empty() && p.name == default_name;
                out.push(PrinterInfo {
                    name: p.name,
                    state,
                    uri: p.uri,
                    default: is_default,
                });
            }
        }
    };

    while pos < ipp.len() {
        let tag = ipp[pos];
        pos += 1;
        if tag == 0x03 {
            flush_current(&mut current, &mut result);
            break;
        }
        if tag < 0x10 {
            flush_current(&mut current, &mut result);
            in_printer_group = tag == 0x04;
            if in_printer_group {
                current = Some(IppPrinterAccum::default());
            }
            last_name.clear();
            continue;
        }

        let name_len = read_ipp_u16(ipp, &mut pos)? as usize;
        let name_end = pos.checked_add(name_len)?;
        let name_bytes = ipp.get(pos..name_end)?;
        pos = name_end;

        let val_len = read_ipp_u16(ipp, &mut pos)? as usize;
        let val_end = pos.checked_add(val_len)?;
        let val_bytes = ipp.get(pos..val_end)?;
        pos = val_end;

        if name_len > 0 {
            last_name = String::from_utf8_lossy(name_bytes).into_owned();
        }
        if !in_printer_group {
            continue;
        }
        if let Some(ref mut acc) = current {
            match last_name.as_str() {
                "printer-name" if acc.name.is_empty() => {
                    acc.name = String::from_utf8_lossy(val_bytes).into_owned();
                }
                "device-uri" if acc.uri.is_empty() => {
                    acc.uri = String::from_utf8_lossy(val_bytes).into_owned();
                }
                "printer-state" if (tag == 0x21 || tag == 0x23) && acc.state.is_empty() => {
                    acc.state = ipp_state_to_str(val_bytes);
                }
                _ => {}
            }
        }
    }
    flush_current(&mut current, &mut result);
    Some(result)
}

pub fn parse_ipp_default_printer(ipp: &[u8]) -> Option<Option<String>> {
    if ipp.len() < 8 {
        return None;
    }
    let status = u16::from_be_bytes([ipp[2], ipp[3]]);
    if status == 0x0406 {
        return Some(None);
    }
    if status >= 0x0400 {
        return None;
    }

    let mut pos = 8usize;
    let mut in_printer_group = false;
    let mut last_name = String::new();

    while pos < ipp.len() {
        let tag = ipp[pos];
        pos += 1;
        if tag == 0x03 {
            break;
        }
        if tag < 0x10 {
            in_printer_group = tag == 0x04;
            last_name.clear();
            continue;
        }

        let name_len = read_ipp_u16(ipp, &mut pos)? as usize;
        let name_end = pos.checked_add(name_len)?;
        let name_bytes = ipp.get(pos..name_end)?;
        pos = name_end;

        let val_len = read_ipp_u16(ipp, &mut pos)? as usize;
        let val_end = pos.checked_add(val_len)?;
        let val_bytes = ipp.get(pos..val_end)?;
        pos = val_end;

        if name_len > 0 {
            last_name = String::from_utf8_lossy(name_bytes).into_owned();
        }
        if in_printer_group && last_name == "printer-name" {
            let name = String::from_utf8_lossy(val_bytes).into_owned();
            if !name.is_empty() {
                return Some(Some(name));
            }
        }
    }
    Some(None)
}

fn ipp_request_unix_socket(socket_path: &Path, payload: &[u8]) -> Option<Vec<u8>> {
    let mut stream = UnixStream::connect(socket_path).ok()?;
    let _ = stream.set_read_timeout(Some(CUPS_SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CUPS_SOCKET_TIMEOUT));

    let header = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(header.as_bytes()).ok()?;
    stream.write_all(payload).ok()?;
    stream.flush().ok()?;

    let mut resp = Vec::with_capacity(4096);
    stream.read_to_end(&mut resp).ok()?;
    decode_http_body(&resp)
}

fn list_printers_via_ipp() -> Option<Vec<PrinterInfo>> {
    let socket_path = match std::env::var("CUPS_SERVER") {
        Ok(srv) if !srv.trim().is_empty() => {
            let trimmed = srv.trim();
            if !trimmed.starts_with('/') {
                return None;
            }
            Path::new(trimmed).to_path_buf()
        }
        _ => Path::new(CUPS_DEFAULT_SOCKET).to_path_buf(),
    };
    if !socket_path.exists() {
        return None;
    }

    let printers_req = encode_ipp_request(
        0x4002, // CUPS-Get-Printers
        &["printer-name", "printer-state", "device-uri"],
    );
    let printers_resp = ipp_request_unix_socket(&socket_path, &printers_req)?;
    let initial = parse_ipp_printers(&printers_resp, "")?;
    if initial.is_empty() {
        return Some(initial);
    }

    let default_req = encode_ipp_request(0x4001, &["printer-name"]); // CUPS-Get-Default
    let default_name = ipp_request_unix_socket(&socket_path, &default_req)
        .and_then(|resp| parse_ipp_default_printer(&resp))
        .flatten()
        .unwrap_or_default();

    if default_name.is_empty() {
        return Some(initial);
    }
    Some(
        initial
            .into_iter()
            .map(|mut p| {
                p.default = p.name == default_name;
                p
            })
            .collect(),
    )
}

fn list_printers() -> Vec<PrinterInfo> {
    if let Some(items) = list_printers_via_ipp() {
        return items;
    }
    let Some(lpstat_p) = run_cups("lpstat", &["-p"]) else {
        return Vec::new();
    };
    if !lpstat_p.lines().any(|l| l.trim_start().starts_with("printer ")) {
        return Vec::new();
    }
    let lpstat_v = run_cups("lpstat", &["-v"]).unwrap_or_default();
    let lpstat_d = run_cups("lpstat", &["-d"]).unwrap_or_default();
    parse_printers(&lpstat_p, &lpstat_v, &lpstat_d)
}

fn discover_devices() -> Result<Vec<DiscoveredDevice>, String> {
    let mut devices = Vec::new();
    let mut seen_uris: HashSet<String> = HashSet::new();
    let mut primary_err: Option<String> = None;

    let push_unique = |dev: DiscoveredDevice,
                       list: &mut Vec<DiscoveredDevice>,
                       seen: &mut HashSet<String>| {
        if !dev.uri.contains("://") {
            return;
        }
        let key = uri_dedup_key(&dev.uri);
        if seen.insert(key) {
            list.push(dev);
        }
    };

    // 1. CupsPkHelper.DevicesGet (preferred: includes USB & privileged backends)
    let args = (
        5i32,
        0i32,
        Vec::<String>::new(),
        Vec::<String>::new(),
    )
        .to_variant();
    match call_cups_pk("DevicesGet", Some(&args), D_BUS_DEVICES_TIMEOUT_MS) {
        Ok(val) => {
            if let Some((err_str, map)) = val.get::<(String, HashMap<String, String>)>() {
                if !err_str.is_empty() {
                    primary_err = Some(err_str);
                }
                for dev in parse_devices_map(&map) {
                    push_unique(dev, &mut devices, &mut seen_uris);
                }
            }
        }
        Err(err) => {
            primary_err = Some(err);
            if let Some(out) = run_cups("lpinfo", &["-l", "-v"]) {
                for dev in parse_lpinfo_devices(&out) {
                    push_unique(dev, &mut devices, &mut seen_uris);
                }
            }
        }
    }

    // 2. Avahi mDNS discovery supplement (works even when cups-browsed is off)
    if command_exists("avahi-browse") {
        for svc in ["_ipp._tcp", "_ipps._tcp", "_printer._tcp"] {
            if let Some(out) = run_cups("avahi-browse", &["-r", "-t", "-p", svc]) {
                for dev in parse_avahi_browse(&out) {
                    push_unique(dev, &mut devices, &mut seen_uris);
                }
            }
        }
    }

    // 3. driverless URI discovery supplement
    if command_exists("driverless") {
        if let Some(out) = run_cups("driverless", &[]) {
            for line in out.lines() {
                let uri = line.trim();
                if uri.starts_with("ipp://") || uri.starts_with("ipps://") {
                    let host = extract_host_from_input(uri);
                    push_unique(
                        DiscoveredDevice {
                            uri: uri.to_string(),
                            class: "network".to_string(),
                            info: if host.is_empty() {
                                uri.to_string()
                            } else {
                                format!("IPP プリンター ({host})")
                            },
                            make_and_model: "IPP Everywhere".to_string(),
                            device_id: String::new(),
                            location: String::new(),
                        },
                        &mut devices,
                        &mut seen_uris,
                    );
                }
            }
        }
    }

    if devices.is_empty() {
        if let Some(err) = primary_err {
            return Err(err);
        }
    }
    Ok(devices)
}

fn probe_network_host(input: &str) -> Vec<DiscoveredDevice> {
    let host = extract_host_from_input(input);
    if host.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let probes: &[(u16, &str, &str)] = &[
        (631, "ipp", "ipp/print"),
        (9100, "socket", ""),
        (515, "lpd", "queue"),
    ];
    for &(port, scheme, path) in probes {
        let addr_str = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let reachable = addr_str
            .to_socket_addrs()
            .ok()
            .and_then(|mut it| it.next())
            .is_some_and(|sock| TcpStream::connect_timeout(&sock, TCP_PROBE_TIMEOUT).is_ok());
        if reachable {
            let uri = match scheme {
                "socket" => format!("socket://{host}:9100"),
                "lpd" => format!("lpd://{host}/{path}"),
                _ => format!("ipp://{host}/{path}"),
            };
            found.push(DiscoveredDevice {
                uri,
                class: "network".to_string(),
                info: format!("{host} (ポート {port} 応答あり)"),
                make_and_model: if scheme == "ipp" {
                    "IPP / AirPrint 対応候補".to_string()
                } else {
                    scheme.to_uppercase()
                },
                device_id: String::new(),
                location: String::new(),
            });
        }
    }
    found
}

fn list_driver_models() -> Vec<DriverModel> {
    run_cups("lpinfo", &["-m"])
        .map(|out| parse_lpinfo_models(&out))
        .unwrap_or_default()
}

fn read_ppd_driver_label(name: &str) -> String {
    let ppd_path = format!("/etc/cups/ppd/{name}.ppd");
    if let Ok(text) = std::fs::read_to_string(&ppd_path) {
        let mut nickname = String::new();
        let mut model_name = String::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("*NickName:") {
                nickname = rest.trim().trim_matches('"').to_string();
            } else if let Some(rest) = line.strip_prefix("*ModelName:") {
                model_name = rest.trim().trim_matches('"').to_string();
            }
            if !nickname.is_empty() {
                return nickname;
            }
        }
        if !model_name.is_empty() {
            return model_name;
        }
    }
    if let Some(out) = run_cups("lpoptions", &["-p", name]) {
        for tok in out.split_whitespace() {
            if let Some(val) = tok.strip_prefix("printer-make-and-model=") {
                return val.trim_matches('\'').trim_matches('"').to_string();
            }
        }
    }
    String::new()
}

fn load_printer_details(name: &str) -> PrinterDetails {
    let mut details = PrinterDetails::default();
    if let Some(out) = run_cups("lpstat", &["-l", "-p", name]) {
        for line in out.lines() {
            let trimmed = line.trim();
            if let Some(v) = trimmed.strip_prefix("Description:") {
                details.description = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("Location:") {
                details.location = v.trim().to_string();
            }
        }
    }
    details.driver_label = read_ppd_driver_label(name);
    if let Some(opts_out) = run_cups("lpoptions", &["-p", name, "-l"]) {
        details.options = parse_ppd_options(&opts_out);
    }
    details
}

fn set_printer_option(name: &str, key: &str, value: &str) -> Result<(), String> {
    let args = (name, key, vec![value.to_string()]).to_variant();
    if call_cups_pk_status("PrinterAddOption", &args).is_ok() {
        return Ok(());
    }
    if call_cups_pk_status("PrinterAddOptionDefault", &args).is_ok() {
        return Ok(());
    }
    let opt = format!("{key}={value}");
    run_cmd_result("lpoptions", &["-p", name, "-o", &opt]).map(|_| ())
}

fn add_printer(
    name: &str,
    uri: &str,
    driver: &DriverChoice,
    info: &str,
    location: &str,
    initial_paper: &str,
) -> Result<Option<String>, String> {
    match driver {
        DriverChoice::PpdName(ppd) => {
            let args = (name, uri, ppd.as_str(), info, location).to_variant();
            call_cups_pk_status("PrinterAdd", &args)?;
        }
        DriverChoice::PpdFile(path) => {
            let args = (name, uri, path.as_str(), info, location).to_variant();
            call_cups_pk_status("PrinterAddWithPpdFile", &args)?;
        }
    }
    let _ = call_cups_pk_status("PrinterSetEnabled", &(name, true).to_variant());
    let _ = call_cups_pk_status("PrinterSetAcceptJobs", &(name, true, "").to_variant());

    let mut warning = None;
    if !initial_paper.is_empty() {
        if let Err(err) = set_printer_option(name, "PageSize", initial_paper) {
            warning = Some(format!(
                "プリンターは追加しましたが、初期用紙サイズの設定を保留しました ({err})。詳細設定画面から変更できます。"
            ));
        }
    }
    Ok(warning)
}

fn update_printer_driver(
    name: &str,
    uri: &str,
    driver: &DriverChoice,
    info: &str,
    location: &str,
) -> Result<(), String> {
    match driver {
        DriverChoice::PpdName(ppd) => {
            let args = (name, uri, ppd.as_str(), info, location).to_variant();
            call_cups_pk_status("PrinterAdd", &args)
        }
        DriverChoice::PpdFile(path) => {
            let args = (name, uri, path.as_str(), info, location).to_variant();
            call_cups_pk_status("PrinterAddWithPpdFile", &args)
        }
    }
}

fn update_printer_metadata(
    name: &str,
    uri: &str,
    info: &str,
    location: &str,
) -> Result<(), String> {
    if !uri.is_empty() {
        call_cups_pk_status("PrinterSetDevice", &(name, uri).to_variant())?;
    }
    call_cups_pk_status("PrinterSetInfo", &(name, info).to_variant())?;
    call_cups_pk_status("PrinterSetLocation", &(name, location).to_variant())?;
    Ok(())
}

fn set_default_printer(name: &str) -> Result<(), String> {
    if call_cups_pk_status("PrinterSetDefault", &(name,).to_variant()).is_ok() {
        return Ok(());
    }
    run_cmd_result("lpoptions", &["-d", name]).map(|_| ())
}

fn set_printer_enabled(name: &str, enabled: bool) -> Result<(), String> {
    let r1 = call_cups_pk_status("PrinterSetEnabled", &(name, enabled).to_variant());
    let r2 = call_cups_pk_status("PrinterSetAcceptJobs", &(name, enabled, "").to_variant());
    if r1.is_ok() && r2.is_ok() {
        return Ok(());
    }
    let cmd = if enabled { "cupsenable" } else { "cupsdisable" };
    run_cmd_result(cmd, &[name]).map(|_| ())
}

fn delete_printer(name: &str) -> Result<(), String> {
    call_cups_pk_status("PrinterDelete", &(name,).to_variant())
}

fn print_test_page(name: &str) -> Result<(), String> {
    for path in TEST_PAGE_PATHS {
        if Path::new(path).is_file() {
            return run_cmd_result("lp", &["-d", name, "-t", "Ringo Test Page", path]).map(|_| ());
        }
    }
    if !command_exists("lp") {
        return Err("lp コマンドが見つかりません".to_string());
    }
    let mut child = Command::new("lp")
        .args(["-d", name, "-t", "Ringo Test Page"])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("テスト印刷の開始に失敗しました: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let body = format!(
            "Ringo Desktop Printer Test Page\nPrinter: {name}\n\nThis is a test page sent from System Settings.\n"
        );
        let _ = stdin.write_all(body.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("テスト印刷の待機に失敗しました: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("テスト印刷が失敗しました ({})", out.status)
        } else {
            stderr
        });
    }
    Ok(())
}

// ============================================================================
// UI state & shared widgets
// ============================================================================

struct PrintersState {
    root: gtk::Box,
    content_holder: RefCell<Option<gtk::Widget>>,
    view: RefCell<PrinterView>,
    driver_cache: Rc<RefCell<Option<Vec<DriverModel>>>>,
    list_load_gen: Cell<u64>,
}

impl PrintersState {
    fn set_content(&self, widget: gtk::Widget) {
        if let Some(old) = self.content_holder.borrow_mut().take() {
            self.root.remove(&old);
        }
        self.root.append(&widget);
        *self.content_holder.borrow_mut() = Some(widget);
    }

    fn show_list(self: &Rc<Self>) {
        *self.view.borrow_mut() = PrinterView::List;
        self.set_content(self.build_list_view().upcast());
    }

    fn show_add(self: &Rc<Self>) {
        *self.view.borrow_mut() = PrinterView::Add;
        self.set_content(self.build_add_view().upcast());
    }

    fn show_configure(self: &Rc<Self>, name: String) {
        *self.view.borrow_mut() = PrinterView::Configure(name.clone());
        self.set_content(self.build_configure_view(name).upcast());
    }

    fn confirm_delete(self: &Rc<Self>, name: String, return_to_list: bool) {
        let Some(window) = self.root.root().and_downcast::<adw::ApplicationWindow>() else {
            return;
        };
        let dialog = adw::AlertDialog::new(
            Some(&format!("「{name}」を削除しますか？")),
            Some("このプリンターの登録を CUPS から取り除きます。"),
        );
        dialog.add_response("cancel", "キャンセル");
        dialog.add_response("delete", "削除");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let st = Rc::clone(self);
        dialog.connect_response(None, move |_, response| {
            if response != "delete" {
                return;
            }
            let st_done = Rc::clone(&st);
            let name_del = name.clone();
            run_async(
                move || delete_printer(&name_del),
                move |res| match res {
                    Ok(()) => {
                        if return_to_list || matches!(*st_done.view.borrow(), PrinterView::List) {
                            st_done.show_list();
                        }
                    }
                    Err(err) => {
                        helpers::show_error_for(
                            &st_done.root,
                            "プリンターを削除できませんでした",
                            &err,
                        );
                    }
                },
            );
        });
        dialog.present(Some(&window));
    }

    fn make_subpage_header(self: &Rc<Self>, title_text: &str) -> gtk::Box {
        let header = app_common::make_box(false, 10, "settings-subpage-header");
        header.set_valign(gtk::Align::Center);

        let back_btn = gtk::Button::new();
        back_btn.add_css_class("settings-subpage-back");
        let back_inner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let back_icon = gtk::Image::from_icon_name("go-previous-symbolic");
        back_icon.set_pixel_size(14);
        let back_lbl = gtk::Label::new(Some("プリンター"));
        back_inner.append(&back_icon);
        back_inner.append(&back_lbl);
        back_btn.set_child(Some(&back_inner));
        let st_back = Rc::clone(self);
        back_btn.connect_clicked(move |_| st_back.show_list());
        header.append(&back_btn);

        let title = app_common::make_label(
            title_text,
            "settings-subpage-title",
            false,
            false,
            true,
        );
        title.set_xalign(0.0);
        title.set_hexpand(true);
        header.append(&title);

        header
    }

    // ------------------------------------------------------------------------
    // 1. Printer list view
    // ------------------------------------------------------------------------
    fn build_list_view(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let has_backend = Path::new(CUPS_DEFAULT_SOCKET).exists() || command_exists("lpstat");
        if !has_backend {
            page.add(&helpers::status_group(
                "プリンターの情報を読めない",
                Some("CUPS ソケットおよび lpstat が見つからない"),
            ));
        } else {
            let group = adw::PreferencesGroup::builder()
                .title("プリンター")
                .description("読み込み中…")
                .build();

            let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
            refresh_btn.add_css_class("flat");
            refresh_btn.set_valign(gtk::Align::Center);
            refresh_btn.set_tooltip_text(Some("プリンター一覧を更新"));
            refresh_btn.set_sensitive(false);
            let st_ref = Rc::clone(self);
            refresh_btn.connect_clicked(move |_| st_ref.show_list());
            group.set_header_suffix(Some(&refresh_btn));

            let loading_row = adw::ActionRow::builder()
                .title("プリンター一覧を確認中…")
                .build();
            let spinner = gtk::Spinner::new();
            spinner.set_spinning(true);
            spinner.set_valign(gtk::Align::Center);
            loading_row.add_suffix(&spinner);
            group.add(&loading_row);
            page.add(&group);

            let gen = self.list_load_gen.get().wrapping_add(1);
            self.list_load_gen.set(gen);

            let st_done = Rc::clone(self);
            let group_weak = group.downgrade();
            let loading_weak = loading_row.downgrade();
            let refresh_weak = refresh_btn.downgrade();
            run_async(list_printers, move |items| {
                if st_done.list_load_gen.get() != gen
                    || !matches!(*st_done.view.borrow(), PrinterView::List)
                {
                    return;
                }
                let (Some(grp), Some(load_row), Some(ref_btn)) = (
                    group_weak.upgrade(),
                    loading_weak.upgrade(),
                    refresh_weak.upgrade(),
                ) else {
                    return;
                };
                grp.remove(&load_row);
                ref_btn.set_sensitive(true);
                grp.set_description(Some(&if items.is_empty() {
                    "登録済み 0 台".to_string()
                } else {
                    format!("{} 台", items.len())
                }));
                if items.is_empty() {
                    let empty_row = adw::ActionRow::builder()
                        .title("プリンターがまだない")
                        .subtitle("下の「プリンターを追加・設定」から機種を検出して登録できます")
                        .build();
                    grp.add(&empty_row);
                } else {
                    for item in items {
                        grp.add(&st_done.build_printer_row(item));
                    }
                }
            });
        }

        let manage_group = adw::PreferencesGroup::new();
        let add_row = adw::ActionRow::builder()
            .title("プリンターを追加・設定")
            .subtitle("機種の検出、用紙とドライバの設定")
            .activatable(true)
            .build();
        add_row.add_prefix(&gtk::Image::from_icon_name("list-add-symbolic"));
        let chevron = gtk::Image::from_icon_name("go-next-symbolic");
        chevron.set_pixel_size(14);
        chevron.add_css_class("settings-chevron");
        add_row.add_suffix(&chevron);
        let st_add = Rc::clone(self);
        add_row.connect_activated(move |_| st_add.show_add());
        manage_group.add(&add_row);
        page.add(&manage_group);

        page
    }

    fn build_printer_row(self: &Rc<Self>, item: PrinterInfo) -> adw::ExpanderRow {
        let row = adw::ExpanderRow::builder().title(&item.name).build();
        let mut parts = vec![state_label(&item.state)];
        if item.default {
            parts.push("既定");
        }
        row.set_subtitle(&parts.join(" · "));
        row.add_prefix(&gtk::Image::from_icon_name("printer-symbolic"));

        if !item.uri.is_empty() {
            let uri_row = adw::ActionRow::builder().title("接続先").build();
            uri_row.add_suffix(&helpers::dim_value_label(&item.uri, true, true, Some(34)));
            row.add_row(&uri_row);
        }

        let cfg_row = adw::ActionRow::builder()
            .title("用紙とドライバを設定")
            .subtitle("用紙サイズ、両面印刷、カラー、ドライバ、基本情報")
            .activatable(true)
            .build();
        let chevron = gtk::Image::from_icon_name("go-next-symbolic");
        chevron.set_pixel_size(14);
        chevron.add_css_class("settings-chevron");
        cfg_row.add_suffix(&chevron);
        let st_cfg = Rc::clone(self);
        let name_cfg = item.name.clone();
        cfg_row.connect_activated(move |_| st_cfg.show_configure(name_cfg.clone()));
        row.add_row(&cfg_row);

        let default_row = adw::ActionRow::builder().title("既定のプリンターにする").build();
        let def_btn = gtk::Button::with_label(if item.default { "既定" } else { "既定にする" });
        def_btn.set_valign(gtk::Align::Center);
        def_btn.set_sensitive(!item.default);
        if !item.default {
            def_btn.add_css_class("suggested-action");
        }
        let st_def = Rc::clone(self);
        let name_def = item.name.clone();
        def_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            let st_done = Rc::clone(&st_def);
            let name_req = name_def.clone();
            run_async(
                move || set_default_printer(&name_req),
                move |res| match res {
                    Ok(()) => st_done.show_list(),
                    Err(err) => {
                        helpers::show_error_for(
                            &st_done.root,
                            "既定のプリンターを変えられなかった",
                            &err,
                        );
                        st_done.show_list();
                    }
                },
            );
        });
        default_row.add_suffix(&def_btn);
        row.add_row(&default_row);

        let accept_row = adw::SwitchRow::builder()
            .title("印刷を受け付ける")
            .subtitle("切ると新しい印刷を止める")
            .build();
        accept_row.set_active(item.state != "disabled" && item.state != "stopped");
        let st_acc = Rc::clone(self);
        let name_acc = item.name.clone();
        accept_row.connect_active_notify(move |sw| {
            let enabled = sw.is_active();
            sw.set_sensitive(false);
            let st_done = Rc::clone(&st_acc);
            let name_req = name_acc.clone();
            run_async(
                move || set_printer_enabled(&name_req, enabled),
                move |res| {
                    if let Err(err) = res {
                        helpers::show_error_for(
                            &st_done.root,
                            "受付を切り替えられなかった",
                            &err,
                        );
                    }
                    st_done.show_list();
                },
            );
        });
        row.add_row(&accept_row);

        let test_row = adw::ActionRow::builder().title("テストページを印刷").build();
        let test_btn = gtk::Button::with_label("印刷");
        test_btn.set_valign(gtk::Align::Center);
        let st_test = Rc::clone(self);
        let name_test = item.name.clone();
        test_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            let btn_done = btn.clone();
            let st_done = Rc::clone(&st_test);
            let name_req = name_test.clone();
            run_async(
                move || print_test_page(&name_req),
                move |res| {
                    btn_done.set_sensitive(true);
                    match res {
                        Ok(()) => helpers::show_error_for(
                            &st_done.root,
                            "テストページを送信しました",
                            "プリンターの印刷キューへテストジョブを送りました。",
                        ),
                        Err(err) => helpers::show_error_for(
                            &st_done.root,
                            "テスト印刷に失敗しました",
                            &err,
                        ),
                    }
                },
            );
        });
        test_row.add_suffix(&test_btn);
        row.add_row(&test_row);

        let del_row = adw::ActionRow::builder().title("プリンターを削除").build();
        let del_btn = gtk::Button::with_label("削除");
        del_btn.set_valign(gtk::Align::Center);
        del_btn.add_css_class("destructive-action");
        let st_del = Rc::clone(self);
        let name_del = item.name;
        del_btn.connect_clicked(move |_| st_del.confirm_delete(name_del.clone(), true));
        del_row.add_suffix(&del_btn);
        row.add_row(&del_row);

        row
    }

    // ------------------------------------------------------------------------
    // Shared driver picker widget
    // ------------------------------------------------------------------------
    fn build_driver_picker(
        self: &Rc<Self>,
        title: &str,
        selected: Rc<RefCell<Option<DriverChoice>>>,
        on_change: Option<Rc<dyn Fn()>>,
    ) -> (adw::PreferencesGroup, Rc<dyn Fn()>) {
        let group = adw::PreferencesGroup::builder()
            .title(title)
            .description("IPP Everywhere（自動）や機種別ドライバ、PPD ファイルを選択できます")
            .build();

        let selected_row = adw::ActionRow::builder()
            .title("選択中のドライバ")
            .subtitle("未選択")
            .build();
        selected_row.add_prefix(&gtk::Image::from_icon_name("application-x-addon-symbolic"));
        group.add(&selected_row);

        let quick_row = adw::ActionRow::builder()
            .title("クイック選択")
            .subtitle("自動設定または手元の PPD ファイルを使う")
            .build();
        let quick_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        quick_box.set_valign(gtk::Align::Center);
        let auto_btn = gtk::Button::with_label("自動 (IPP Everywhere)");
        let ppd_btn = gtk::Button::with_label("PPD ファイルを選択…");
        quick_box.append(&auto_btn);
        quick_box.append(&ppd_btn);
        quick_row.add_suffix(&quick_box);
        group.add(&quick_row);

        let search_row = adw::ActionRow::builder().build();
        let search_entry = gtk::SearchEntry::new();
        search_entry.set_placeholder_text(Some("メーカー名・機種名で検索（例: Brother, Epson, Canon）"));
        search_entry.set_hexpand(true);
        search_entry.set_valign(gtk::Align::Center);
        search_row.set_child(Some(&search_entry));
        group.add(&search_row);

        let status_row = adw::ActionRow::builder()
            .title("ドライバ一覧を読み込み中…")
            .build();
        let spinner = gtk::Spinner::new();
        spinner.set_spinning(true);
        spinner.set_valign(gtk::Align::Center);
        status_row.add_suffix(&spinner);
        group.add(&status_row);

        let results_list = gtk::ListBox::new();
        results_list.set_selection_mode(gtk::SelectionMode::None);
        results_list.add_css_class("boxed-list");
        let results_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .min_content_height(150)
            .max_content_height(240)
            .child(&results_list)
            .build();
        let results_row = adw::ActionRow::new();
        results_row.set_child(Some(&results_scroller));
        results_row.set_visible(false);
        group.add(&results_row);

        let driver_cache = Rc::clone(&self.driver_cache);
        let update_selected_label = Rc::new(clone!(
            #[weak]
            selected_row,
            #[strong]
            selected,
            #[strong]
            driver_cache,
            #[strong]
            on_change,
            move || {
                let cache_ref = driver_cache.borrow();
                let label = match selected.borrow().as_ref() {
                    Some(choice) => choice.display_label(cache_ref.as_deref()),
                    None => "未選択".to_string(),
                };
                selected_row.set_subtitle(&label);
                drop(cache_ref);
                if let Some(cb) = on_change.as_ref() {
                    cb();
                }
            }
        ));

        let populate_results = Rc::new(clone!(
            #[weak]
            results_list,
            #[weak]
            results_row,
            #[weak]
            status_row,
            #[weak]
            spinner,
            #[weak]
            search_entry,
            #[strong]
            driver_cache,
            #[strong]
            selected,
            #[strong]
            update_selected_label,
            move || {
                while let Some(child) = results_list.first_child() {
                    results_list.remove(&child);
                }
                let cache_opt = driver_cache.borrow().clone();
                let Some(models) = cache_opt else {
                    status_row.set_visible(true);
                    spinner.set_spinning(true);
                    results_row.set_visible(false);
                    return;
                };
                spinner.set_spinning(false);
                spinner.set_visible(false);

                if models.is_empty() {
                    status_row.set_visible(true);
                    status_row.set_title("利用可能なドライバが見つかりませんでした");
                    results_row.set_visible(false);
                    return;
                }

                let query = helpers::normalize_search(search_entry.text().trim());
                let terms: Vec<&str> = query.split_whitespace().collect();
                let matched: Vec<&DriverModel> = models
                    .iter()
                    .filter(|m| {
                        if terms.is_empty() {
                            return true;
                        }
                        terms.iter().all(|t| m.search_key.contains(t))
                    })
                    .collect();

                if matched.is_empty() {
                    status_row.set_visible(true);
                    status_row.set_title("条件に一致するドライバがありません");
                    status_row.set_subtitle(&format!("登録ドライバ総数: {} 件", models.len()));
                    results_row.set_visible(false);
                    return;
                }

                let shown = matched.len().min(DRIVER_LIST_LIMIT);
                status_row.set_visible(true);
                status_row.set_title(&if matched.len() > shown {
                    format!("{} 件中 先頭 {} 件を表示", matched.len(), shown)
                } else {
                    format!("{} 件のドライバ", matched.len())
                });
                status_row.set_subtitle("クリックして選択");
                results_row.set_visible(true);

                for model in matched.into_iter().take(DRIVER_LIST_LIMIT) {
                    let row = adw::ActionRow::builder()
            .title(&model.description)
            .subtitle(&model.ppd_name)
            .activatable(true)
            .build();
                    let is_sel = matches!(
                        selected.borrow().as_ref(),
                        Some(DriverChoice::PpdName(p)) if *p == model.ppd_name
                    );
                    if is_sel {
                        let check = gtk::Image::from_icon_name("object-select-symbolic");
                        check.add_css_class("accent");
                        row.add_suffix(&check);
                    }
                    let ppd = model.ppd_name.clone();
                    let sel_click = Rc::clone(&selected);
                    let upd_click = Rc::clone(&update_selected_label);
                    let list_weak = results_list.downgrade();
                    row.connect_activated(move |activated| {
                        *sel_click.borrow_mut() = Some(DriverChoice::PpdName(ppd.clone()));
                        upd_click();
                        if let Some(lb) = list_weak.upgrade() {
                            // Lightweight visual feedback: select the activated row
                            lb.select_row(Some(activated.upcast_ref::<gtk::ListBoxRow>()));
                        }
                    });
                    results_list.append(&row);
                }
            }
        ));

        {
            let sel = Rc::clone(&selected);
            let upd = Rc::clone(&update_selected_label);
            let pop = Rc::clone(&populate_results);
            auto_btn.connect_clicked(move |_| {
                *sel.borrow_mut() = Some(DriverChoice::PpdName("everywhere".to_string()));
                upd();
                pop();
            });
        }

        {
            let root = self.root.clone();
            let sel = Rc::clone(&selected);
            let upd = Rc::clone(&update_selected_label);
            let pop = Rc::clone(&populate_results);
            ppd_btn.connect_clicked(move |_| {
                let Some(window) = root.root().and_downcast::<gtk::Window>() else {
                    return;
                };
                let dialog = gtk::FileDialog::builder()
                    .title("PPD ドライバファイルを選択")
                    .modal(true)
                    .build();
                let filter = gtk::FileFilter::new();
                filter.set_name(Some("PPD ファイル (*.ppd, *.ppd.gz)"));
                filter.add_suffix("ppd");
                filter.add_suffix("gz");
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);
                dialog.set_filters(Some(&filters));
                dialog.set_default_filter(Some(&filter));

                let sel_cb = Rc::clone(&sel);
                let upd_cb = Rc::clone(&upd);
                let pop_cb = Rc::clone(&pop);
                dialog.open(Some(&window), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            *sel_cb.borrow_mut() =
                                Some(DriverChoice::PpdFile(path.to_string_lossy().to_string()));
                            upd_cb();
                            pop_cb();
                        }
                    }
                });
            });
        }

        {
            let pop = Rc::clone(&populate_results);
            search_entry.connect_search_changed(move |_| pop());
        }

        update_selected_label();
        if self.driver_cache.borrow().is_some() {
            populate_results();
        } else {
            let cache_fill = Rc::clone(&self.driver_cache);
            let pop_done = Rc::clone(&populate_results);
            let upd_done = Rc::clone(&update_selected_label);
            run_async(list_driver_models, move |models| {
                *cache_fill.borrow_mut() = Some(models);
                upd_done();
                pop_done();
            });
        }

        (group, update_selected_label)
    }

    // ------------------------------------------------------------------------
    // 2. Add & discover printer subpage
    // ------------------------------------------------------------------------
    fn build_add_view(self: &Rc<Self>) -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.set_vexpand(true);
        container.append(&self.make_subpage_header("プリンターを追加"));

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let selected_driver: Rc<RefCell<Option<DriverChoice>>> =
            Rc::new(RefCell::new(Some(DriverChoice::PpdName("everywhere".to_string()))));
        let discovered_list: Rc<RefCell<Vec<DiscoveredDevice>>> = Rc::new(RefCell::new(Vec::new()));

        // Group 1: Discovered devices
        let discover_group = adw::PreferencesGroup::builder()
            .title("検出されたプリンター")
            .description("USB 接続およびネットワーク（mDNS / SNMP）上のプリンターを検出します")
            .build();
        let header_suffix = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header_suffix.set_valign(gtk::Align::Center);
        let discover_spinner = gtk::Spinner::new();
        discover_spinner.set_valign(gtk::Align::Center);
        let rescan_btn = gtk::Button::with_label("再検出");
        rescan_btn.set_valign(gtk::Align::Center);
        header_suffix.append(&discover_spinner);
        header_suffix.append(&rescan_btn);
        discover_group.set_header_suffix(Some(&header_suffix));

        let discover_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
        let discover_status = adw::ActionRow::builder()
            .title("プリンターを検出中…")
            .build();
        discover_group.add(&discover_status);
        page.add(&discover_group);

        // Group 2: Manual / IP address input
        let manual_group = adw::PreferencesGroup::builder()
            .title("アドレスから検索・手動入力")
            .description("自動検出されないネットワークプリンターは IP アドレスまたは URI を入力できます")
            .build();

        let proto_labels: Vec<&str> = MANUAL_PROTOCOLS.iter().map(|(_, label)| *label).collect();
        let proto_row = adw::ComboRow::builder()
            .title("プロトコル")
            .model(&gtk::StringList::new(&proto_labels))
            .build();
        manual_group.add(&proto_row);

        let uri_row = adw::EntryRow::builder()
            .title("アドレスまたは接続先 URI")
            .build();
        let probe_btn = gtk::Button::with_label("検出");
        probe_btn.set_valign(gtk::Align::Center);
        probe_btn.set_tooltip_text(Some("入力した IP / ホスト名の印刷ポートを調べます"));
        uri_row.add_suffix(&probe_btn);
        manual_group.add(&uri_row);

        let name_row = adw::EntryRow::builder()
            .title("プリンター名（英数字推奨）")
            .build();
        manual_group.add(&name_row);

        let info_row = adw::EntryRow::builder().title("説明").build();
        manual_group.add(&info_row);

        let location_row = adw::EntryRow::builder().title("場所").build();
        manual_group.add(&location_row);

        page.add(&manual_group);

        // Group 3: Driver picker
        let (driver_group, refresh_driver_label) =
            self.build_driver_picker("ドライバの選択", Rc::clone(&selected_driver), None);
        page.add(&driver_group);

        // Group 4: Initial paper size
        let paper_group = adw::PreferencesGroup::builder()
            .title("初期用紙サイズ")
            .description("追加直後に既定の用紙サイズを設定します（後から詳細設定でも変更可能）")
            .build();
        let paper_labels: Vec<&str> = INITIAL_PAPER_SIZES.iter().map(|(_, l)| *l).collect();
        let paper_row = adw::ComboRow::builder()
            .title("用紙サイズ")
            .model(&gtk::StringList::new(&paper_labels))
            .build();
        paper_group.add(&paper_row);
        page.add(&paper_group);

        // Submit group
        let submit_group = adw::PreferencesGroup::new();
        let submit_row = adw::ActionRow::builder()
            .title("登録を実行")
            .subtitle("追加後、用紙・両面・カラーなどの詳細設定画面が開きます")
            .build();
        let add_btn = gtk::Button::with_label("このプリンターを追加");
        add_btn.add_css_class("suggested-action");
        add_btn.set_valign(gtk::Align::Center);
        submit_row.add_suffix(&add_btn);
        submit_group.add(&submit_row);
        page.add(&submit_group);

        // Helper to apply a discovered device to the form and recommend a driver
        let driver_cache_pick = Rc::clone(&self.driver_cache);
        let apply_device = Rc::new(clone!(
            #[weak]
            uri_row,
            #[weak]
            name_row,
            #[weak]
            info_row,
            #[weak]
            location_row,
            #[strong]
            selected_driver,
            #[strong]
            refresh_driver_label,
            #[strong]
            driver_cache_pick,
            move |dev: &DiscoveredDevice| {
                uri_row.set_text(&dev.uri);
                let base_name = if !dev.info.is_empty() {
                    &dev.info
                } else if !dev.make_and_model.is_empty() {
                    &dev.make_and_model
                } else {
                    "Printer"
                };
                name_row.set_text(&sanitize_printer_name(base_name));
                if !dev.make_and_model.is_empty()
                    && !dev.make_and_model.eq_ignore_ascii_case("unknown")
                {
                    info_row.set_text(&dev.make_and_model);
                } else if !dev.info.is_empty() {
                    info_row.set_text(&dev.info);
                }
                if !dev.location.is_empty() {
                    location_row.set_text(&dev.location);
                }
                let models = driver_cache_pick.borrow().clone().unwrap_or_default();
                if let Some(rec) = recommend_driver(dev, &models) {
                    *selected_driver.borrow_mut() = Some(DriverChoice::PpdName(rec));
                    refresh_driver_label();
                }
            }
        ));

        let render_discovered = Rc::new(clone!(
            #[weak]
            discover_group,
            #[weak]
            discover_status,
            #[strong]
            discover_rows,
            #[strong]
            discovered_list,
            #[strong]
            apply_device,
            move |empty_message: &str| {
                for w in discover_rows.borrow_mut().drain(..) {
                    discover_group.remove(&w);
                }
                let list = discovered_list.borrow().clone();
                if list.is_empty() {
                    discover_status.set_visible(true);
                    discover_status.set_title("プリンターが検出されませんでした");
                    discover_status.set_subtitle(empty_message);
                    return;
                }
                discover_status.set_visible(false);
                for dev in list {
                    let title = if !dev.info.is_empty() {
                        dev.info.clone()
                    } else if !dev.make_and_model.is_empty() {
                        dev.make_and_model.clone()
                    } else {
                        dev.uri.clone()
                    };
                    let mut subs = Vec::new();
                    if dev.class == "direct" {
                        subs.push("USB / 直接接続".to_string());
                    } else if dev.class == "network" {
                        subs.push("ネットワーク".to_string());
                    }
                    if !dev.make_and_model.is_empty()
                        && !dev.make_and_model.eq_ignore_ascii_case("unknown")
                        && dev.make_and_model != title
                    {
                        subs.push(dev.make_and_model.clone());
                    }
                    if !dev.location.is_empty() {
                        subs.push(dev.location.clone());
                    }
                    subs.push(dev.uri.clone());

                    let row = adw::ActionRow::builder()
                        .title(&title)
                        .subtitle(&subs.join(" · "))
                        .activatable(true)
                        .build();
                    let icon_name = if dev.class == "network" {
                        "printer-network-symbolic"
                    } else {
                        "printer-symbolic"
                    };
                    row.add_prefix(&gtk::Image::from_icon_name(icon_name));
                    let use_lbl = gtk::Label::new(Some("選択"));
                    use_lbl.add_css_class("dimmed");
                    row.add_suffix(&use_lbl);

                    let dev_click = dev.clone();
                    let apply_click = Rc::clone(&apply_device);
                    row.connect_activated(move |_| apply_click(&dev_click));
                    discover_group.add(&row);
                    discover_rows.borrow_mut().push(row.upcast());
                }
            }
        ));

        let run_discovery = Rc::new(clone!(
            #[weak]
            discover_spinner,
            #[weak]
            rescan_btn,
            #[weak]
            discover_status,
            #[strong]
            discover_rows,
            #[weak]
            discover_group,
            #[strong]
            discovered_list,
            #[strong]
            render_discovered,
            move || {
                discover_spinner.set_visible(true);
                discover_spinner.set_spinning(true);
                rescan_btn.set_sensitive(false);
                for w in discover_rows.borrow_mut().drain(..) {
                    discover_group.remove(&w);
                }
                discover_status.set_visible(true);
                discover_status.set_title("プリンターを検出中…");
                discover_status.set_subtitle("USB・mDNS・ネットワークプリンターを検索しています");

                let list_dst = Rc::clone(&discovered_list);
                let render_dst = Rc::clone(&render_discovered);
                let spinner_dst = discover_spinner.clone();
                let btn_dst = rescan_btn.clone();
                run_async(discover_devices, move |res| {
                    spinner_dst.set_spinning(false);
                    spinner_dst.set_visible(false);
                    btn_dst.set_sensitive(true);
                    match res {
                        Ok(devs) => {
                            *list_dst.borrow_mut() = devs;
                            render_dst(
                                "プリンターの電源や同じネットワークへの接続を確認するか、下の欄から IP アドレスを入力してください",
                            );
                        }
                        Err(err) => {
                            list_dst.borrow_mut().clear();
                            render_dst(&format!("検出中にエラーが発生しました: {err}"));
                        }
                    }
                });
            }
        ));

        {
            let run_d = Rc::clone(&run_discovery);
            rescan_btn.connect_clicked(move |_| run_d());
        }

        // Address probe handler
        {
            let uri_r = uri_row.clone();
            let root_probe = self.root.clone();
            let list_dst = Rc::clone(&discovered_list);
            let render_dst = Rc::clone(&render_discovered);
            let apply_dst = Rc::clone(&apply_device);
            probe_btn.connect_clicked(move |btn| {
                let raw = uri_r.text().trim().to_string();
                if raw.is_empty() {
                    helpers::show_error_for(
                        &root_probe,
                        "アドレスが未入力です",
                        "IP アドレスまたはホスト名（例: 192.168.0.50 や printer.local）を入力してください。",
                    );
                    return;
                }
                btn.set_sensitive(false);
                let btn_done = btn.clone();
                let root_done = root_probe.clone();
                let list_done = Rc::clone(&list_dst);
                let render_done = Rc::clone(&render_dst);
                let apply_done = Rc::clone(&apply_dst);
                run_async(
                    move || probe_network_host(&raw),
                    move |found| {
                        btn_done.set_sensitive(true);
                        if found.is_empty() {
                            helpers::show_error_for(
                                &root_done,
                                "プリンターが見つかりませんでした",
                                "指定したアドレスのポート 631 / 9100 / 515 から応答がありませんでした。URI を直接入力して追加することもできます。",
                            );
                            return;
                        }
                        {
                            let mut existing = list_done.borrow_mut();
                            let mut seen: HashSet<String> =
                                existing.iter().map(|d| uri_dedup_key(&d.uri)).collect();
                            for dev in &found {
                                if seen.insert(uri_dedup_key(&dev.uri)) {
                                    existing.push(dev.clone());
                                }
                            }
                        }
                        if let Some(first) = found.first() {
                            apply_done(first);
                        }
                        render_done("");
                    },
                );
            });
        }

        // Add printer submit handler
        {
            let st_submit = Rc::clone(self);
            let uri_r = uri_row.clone();
            let proto_r = proto_row.clone();
            let name_r = name_row.clone();
            let info_r = info_row.clone();
            let loc_r = location_row.clone();
            let paper_r = paper_row.clone();
            let sel_drv = Rc::clone(&selected_driver);
            add_btn.connect_clicked(move |btn| {
                let scheme = MANUAL_PROTOCOLS
                    .get(proto_r.selected() as usize)
                    .map(|(s, _)| *s)
                    .unwrap_or("ipp");
                let uri = normalize_manual_uri(&uri_r.text(), scheme);
                if uri.is_empty() {
                    helpers::show_error_for(
                        &st_submit.root,
                        "接続先が未入力です",
                        "検出されたプリンターを選択するか、IP アドレス・URI を入力してください。",
                    );
                    return;
                }
                let mut name = name_r.text().trim().to_string();
                if name.is_empty() {
                    let host = extract_host_from_input(&uri);
                    name = sanitize_printer_name(if host.is_empty() { "Printer" } else { &host });
                    name_r.set_text(&name);
                }
                if let Err(msg) = validate_printer_name(&name) {
                    helpers::show_error_for(&st_submit.root, "プリンター名が不正です", msg);
                    return;
                }
                let Some(driver) = sel_drv.borrow().clone() else {
                    helpers::show_error_for(
                        &st_submit.root,
                        "ドライバが未選択です",
                        "「自動 (IPP Everywhere)」または機種別ドライバ／PPD ファイルを選択してください。",
                    );
                    return;
                };
                let info = info_r.text().trim().to_string();
                let location = loc_r.text().trim().to_string();
                let initial_paper = INITIAL_PAPER_SIZES
                    .get(paper_r.selected() as usize)
                    .map(|(code, _)| (*code).to_string())
                    .unwrap_or_default();

                btn.set_sensitive(false);
                let btn_done = btn.clone();
                let st_done = Rc::clone(&st_submit);
                let name_req = name.clone();
                let uri_req = uri.clone();
                run_async(
                    move || add_printer(&name_req, &uri_req, &driver, &info, &location, &initial_paper),
                    move |res| {
                        btn_done.set_sensitive(true);
                        match res {
                            Ok(maybe_warn) => {
                                if let Some(warn) = maybe_warn {
                                    helpers::show_error_for(
                                        &st_done.root,
                                        "プリンターを追加しました（確認）",
                                        &warn,
                                    );
                                }
                                st_done.show_configure(name);
                            }
                            Err(err) => {
                                helpers::show_error_for(
                                    &st_done.root,
                                    "プリンターを追加できませんでした",
                                    &err,
                                );
                            }
                        }
                    },
                );
            });
        }

        // Start discovery automatically when opening the Add subpage
        run_discovery();

        container.append(&page);
        container
    }

    // ------------------------------------------------------------------------
    // 3. Configure printer (paper / options / driver / metadata / maintenance)
    // ------------------------------------------------------------------------
    fn build_configure_view(self: &Rc<Self>, name: String) -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.set_vexpand(true);
        container.append(&self.make_subpage_header(&format!("{name} の設定")));

        let body_holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body_holder.set_vexpand(true);
        let loading_page = adw::PreferencesPage::new();
        let loading_group = adw::PreferencesGroup::new();
        let loading_row = adw::ActionRow::builder()
            .title("プリンター設定を読み込み中…")
            .build();
        let spinner = gtk::Spinner::new();
        spinner.set_spinning(true);
        spinner.set_valign(gtk::Align::Center);
        loading_row.add_suffix(&spinner);
        loading_group.add(&loading_row);
        loading_page.add(&loading_group);
        body_holder.append(&loading_page);
        container.append(&body_holder);

        let st_done = Rc::clone(self);
        let name_load = name.clone();
        let holder_weak = body_holder.downgrade();
        run_async(
            move || {
                let info = list_printers()
                    .into_iter()
                    .find(|p| p.name == name_load);
                let details = load_printer_details(&name_load);
                (info, details)
            },
            move |(info_opt, details)| {
                let Some(holder) = holder_weak.upgrade() else {
                    return;
                };
                while let Some(child) = holder.first_child() {
                    holder.remove(&child);
                }
                if !matches!(&*st_done.view.borrow(), PrinterView::Configure(cur) if *cur == name) {
                    return;
                }
                let page = st_done.build_configure_loaded_page(&name, info_opt, details);
                holder.append(&page);
            },
        );

        container
    }

    fn build_configure_loaded_page(
        self: &Rc<Self>,
        name: &str,
        info_opt: Option<PrinterInfo>,
        details: PrinterDetails,
    ) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let current_uri = info_opt
            .as_ref()
            .map(|p| p.uri.clone())
            .unwrap_or_default();

        // Group 1: Primary paper & printing options
        let (primary_opts, other_opts): (Vec<PpdOption>, Vec<PpdOption>) = details
            .options
            .into_iter()
            .partition(|opt| is_primary_option(&opt.key));

        let paper_group = adw::PreferencesGroup::builder()
            .title("用紙と印刷の基本設定")
            .description("変更するとすぐに CUPS の既定値へ保存されます")
            .build();
        if primary_opts.is_empty() {
            paper_group.add(&adw::ActionRow::builder()
                .title("変更できる用紙・印刷オプションが見つかりませんでした")
                .subtitle("下の「ドライバの変更」で機種に合ったドライバを選択すると詳細設定が表示されます")
                .build());
        } else {
            for opt in primary_opts {
                paper_group.add(&self.build_ppd_option_row(name, opt));
            }
        }
        page.add(&paper_group);

        // Group 2: Driver change
        let selected_driver: Rc<RefCell<Option<DriverChoice>>> = Rc::new(RefCell::new(None));
        let (driver_group, _) = self.build_driver_picker(
            "ドライバの変更",
            Rc::clone(&selected_driver),
            None,
        );
        let cur_drv_row = adw::ActionRow::builder()
            .title("現在のドライバ")
            .subtitle(if details.driver_label.is_empty() {
                "不明（IPP Everywhere または Raw キュー）"
            } else {
                &details.driver_label
            })
            .build();
        driver_group.add(&cur_drv_row);

        let apply_drv_row = adw::ActionRow::builder()
            .title("選択したドライバを適用")
            .subtitle("適用すると用紙・印刷オプションの一覧を再読み込みします")
            .build();
        let apply_drv_btn = gtk::Button::with_label("ドライバを適用");
        apply_drv_btn.add_css_class("suggested-action");
        apply_drv_btn.set_valign(gtk::Align::Center);
        let st_drv = Rc::clone(self);
        let name_drv = name.to_string();
        let uri_drv = current_uri.clone();
        let desc_drv = details.description.clone();
        let loc_drv = details.location.clone();
        let sel_drv = Rc::clone(&selected_driver);
        apply_drv_btn.connect_clicked(move |btn| {
            let Some(choice) = sel_drv.borrow().clone() else {
                helpers::show_error_for(
                    &st_drv.root,
                    "ドライバが未選択です",
                    "「自動 (IPP Everywhere)」または一覧からドライバ／PPD ファイルを選択してください。",
                );
                return;
            };
            btn.set_sensitive(false);
            let btn_done = btn.clone();
            let st_done = Rc::clone(&st_drv);
            let name_req = name_drv.clone();
            let name_done = name_drv.clone();
            let uri_req = uri_drv.clone();
            let desc_req = desc_drv.clone();
            let loc_req = loc_drv.clone();
            run_async(
                move || update_printer_driver(&name_req, &uri_req, &choice, &desc_req, &loc_req),
                move |res| {
                    btn_done.set_sensitive(true);
                    match res {
                        Ok(()) => st_done.show_configure(name_done),
                        Err(err) => helpers::show_error_for(
                            &st_done.root,
                            "ドライバを変更できませんでした",
                            &err,
                        ),
                    }
                },
            );
        });
        apply_drv_row.add_suffix(&apply_drv_btn);
        driver_group.add(&apply_drv_row);
        page.add(&driver_group);

        // Group 3: Metadata & URI
        let meta_group = adw::PreferencesGroup::builder()
            .title("基本情報・接続先")
            .build();
        let uri_entry = adw::EntryRow::builder().title("接続先 URI").build();
        uri_entry.set_text(&current_uri);
        meta_group.add(&uri_entry);

        let desc_entry = adw::EntryRow::builder().title("説明").build();
        desc_entry.set_text(&details.description);
        meta_group.add(&desc_entry);

        let loc_entry = adw::EntryRow::builder().title("場所").build();
        loc_entry.set_text(&details.location);
        meta_group.add(&loc_entry);

        let save_meta_row = adw::ActionRow::builder().title("基本情報を保存").build();
        let save_meta_btn = gtk::Button::with_label("保存");
        save_meta_btn.set_valign(gtk::Align::Center);
        let st_meta = Rc::clone(self);
        let name_meta = name.to_string();
        save_meta_btn.connect_clicked(move |btn| {
            let new_uri = uri_entry.text().trim().to_string();
            let new_desc = desc_entry.text().trim().to_string();
            let new_loc = loc_entry.text().trim().to_string();
            btn.set_sensitive(false);
            let btn_done = btn.clone();
            let st_done = Rc::clone(&st_meta);
            let name_req = name_meta.clone();
            run_async(
                move || update_printer_metadata(&name_req, &new_uri, &new_desc, &new_loc),
                move |res| {
                    btn_done.set_sensitive(true);
                    match res {
                        Ok(()) => helpers::show_error_for(
                            &st_done.root,
                            "基本情報を保存しました",
                            "接続先・説明・場所の更新を反映しました。",
                        ),
                        Err(err) => helpers::show_error_for(
                            &st_done.root,
                            "基本情報を保存できませんでした",
                            &err,
                        ),
                    }
                },
            );
        });
        save_meta_row.add_suffix(&save_meta_btn);
        meta_group.add(&save_meta_row);
        page.add(&meta_group);

        // Group 4: Other PPD options (collapsed)
        if !other_opts.is_empty() {
            let adv_group = adw::PreferencesGroup::builder()
                .title("その他のドライバ設定")
                .build();
            let expander = adw::ExpanderRow::builder()
                .title(format!("詳細オプション ({} 項目)", other_opts.len()))
                .subtitle("PPD が提供する追加設定")
                .build();
            for opt in other_opts {
                expander.add_row(&self.build_ppd_option_row(name, opt));
            }
            adv_group.add(&expander);
            page.add(&adv_group);
        }

        // Group 5: Maintenance
        let maint_group = adw::PreferencesGroup::builder()
            .title("メンテナンス")
            .build();
        let test_row = adw::ActionRow::builder()
            .title("テストページを印刷")
            .subtitle("接続と用紙・ドライバ設定の動作確認を行います")
            .build();
        let test_btn = gtk::Button::with_label("テスト印刷");
        test_btn.set_valign(gtk::Align::Center);
        let st_test = Rc::clone(self);
        let name_test = name.to_string();
        test_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            let btn_done = btn.clone();
            let st_done = Rc::clone(&st_test);
            let name_req = name_test.clone();
            run_async(
                move || print_test_page(&name_req),
                move |res| {
                    btn_done.set_sensitive(true);
                    match res {
                        Ok(()) => helpers::show_error_for(
                            &st_done.root,
                            "テストページを送信しました",
                            "プリンターの印刷キューへテストジョブを送りました。",
                        ),
                        Err(err) => helpers::show_error_for(
                            &st_done.root,
                            "テスト印刷に失敗しました",
                            &err,
                        ),
                    }
                },
            );
        });
        test_row.add_suffix(&test_btn);
        maint_group.add(&test_row);

        let del_row = adw::ActionRow::builder()
            .title("このプリンターを削除")
            .subtitle("CUPS からプリンター登録を削除します")
            .build();
        let del_btn = gtk::Button::with_label("削除");
        del_btn.add_css_class("destructive-action");
        del_btn.set_valign(gtk::Align::Center);
        let st_del = Rc::clone(self);
        let name_del = name.to_string();
        del_btn.connect_clicked(move |_| st_del.confirm_delete(name_del.clone(), true));
        del_row.add_suffix(&del_btn);
        maint_group.add(&del_row);

        page.add(&maint_group);
        page
    }

    fn build_ppd_option_row(self: &Rc<Self>, printer_name: &str, opt: PpdOption) -> adw::ComboRow {
        let title = option_title_ja(&opt.key, &opt.label);
        let display_choices: Vec<String> = opt
            .choices
            .iter()
            .map(|c| option_value_ja(&opt.key, c))
            .collect();
        let label_refs: Vec<&str> = display_choices.iter().map(String::as_str).collect();

        let combo = adw::ComboRow::builder()
            .title(&title)
            .model(&gtk::StringList::new(&label_refs))
            .build();
        if title != opt.key {
            combo.set_subtitle(&opt.key);
        }

        let initial_idx = opt
            .choices
            .iter()
            .position(|c| c == &opt.default)
            .unwrap_or(0) as u32;
        combo.set_selected(initial_idx);

        let updating = Rc::new(Cell::new(false));
        let last_idx = Rc::new(Cell::new(initial_idx));
        let root = self.root.clone();
        let pname = printer_name.to_string();
        let key = opt.key;
        let choices = opt.choices;
        combo.connect_selected_notify(move |c| {
            if updating.get() {
                return;
            }
            let new_idx = c.selected();
            let prev_idx = last_idx.get();
            if new_idx == prev_idx {
                return;
            }
            let Some(val) = choices.get(new_idx as usize).cloned() else {
                return;
            };
            c.set_sensitive(false);
            let c_done = c.clone();
            let upd_done = Rc::clone(&updating);
            let last_done = Rc::clone(&last_idx);
            let root_done = root.clone();
            let pname_req = pname.clone();
            let key_req = key.clone();
            let title_done = title.clone();
            run_async(
                move || set_printer_option(&pname_req, &key_req, &val),
                move |res| {
                    c_done.set_sensitive(true);
                    match res {
                        Ok(()) => {
                            last_done.set(new_idx);
                        }
                        Err(err) => {
                            upd_done.set(true);
                            c_done.set_selected(prev_idx);
                            upd_done.set(false);
                            helpers::show_error_for(
                                &root_done,
                                &format!("「{title_done}」を保存できませんでした"),
                                &err,
                            );
                        }
                    }
                },
            );
        });

        combo
    }
}

pub fn build_printers_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let state = Rc::new(PrintersState {
        root: root.clone(),
        content_holder: RefCell::new(None),
        view: RefCell::new(PrinterView::List),
        driver_cache: Rc::new(RefCell::new(None)),
        list_load_gen: Cell::new(0),
    });
    state.show_list();
    root
}
