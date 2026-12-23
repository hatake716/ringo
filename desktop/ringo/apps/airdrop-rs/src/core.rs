//! AirDrop の中身のうち、GTK にも D-Bus にも触れない純粋ロジック。

use std::net::Ipv4Addr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use url::Url;

const LINK_SCHEMES: &[&str] = &["http", "https", "mailto", "tel", "geo"];
const SCHEMES_NEEDING_HOST: &[&str] = &["http", "https"];

pub fn is_shareable_link(text: &str) -> bool {
    let candidate = text.trim();
    if candidate.is_empty() || candidate.chars().any(char::is_whitespace) {
        return false;
    }
    let Ok(parsed) = Url::parse(candidate) else {
        return false;
    };
    let scheme = parsed.scheme();
    if !LINK_SCHEMES.contains(&scheme) {
        return false;
    }
    if SCHEMES_NEEDING_HOST.contains(&scheme) {
        parsed.host_str().is_some()
    } else {
        !parsed.path().is_empty()
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn path_to_uri(path: &Path, cwd: Option<&Path>) -> String {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(base) = cwd {
        base.join(path)
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let norm = normalize_lexical(&full);
    Url::from_file_path(&norm)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", norm.display()))
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let parsed = Url::parse(uri).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    match parsed.host_str() {
        None | Some("") | Some("localhost") => {}
        _ => return None,
    }
    parsed.to_file_path().ok()
}

pub fn uri_display_name(uri: &str) -> String {
    if let Some(path) = uri_to_path(uri) {
        if let Some(name) = path.file_name() {
            return name.to_string_lossy().into_owned();
        }
        let s = path.to_string_lossy().into_owned();
        if !s.is_empty() {
            return s;
        }
    }
    uri.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadKind {
    Files,
    Text,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub kind: PayloadKind,
    pub uris: Vec<String>,
    pub text: String,
}

impl Payload {
    pub fn files(uris: Vec<String>) -> Self {
        Self {
            kind: PayloadKind::Files,
            uris,
            text: String::new(),
        }
    }

    pub fn from_text(text: &str) -> Self {
        if is_shareable_link(text) {
            Self {
                kind: PayloadKind::Link,
                uris: Vec::new(),
                text: text.trim().to_string(),
            }
        } else {
            Self {
                kind: PayloadKind::Text,
                uris: Vec::new(),
                text: text.to_string(),
            }
        }
    }

    pub fn count(&self) -> usize {
        if self.kind == PayloadKind::Files {
            self.uris.len()
        } else {
            1
        }
    }

    pub fn describe(&self) -> String {
        match self.kind {
            PayloadKind::Files => {
                if self.uris.is_empty() {
                    return "項目がありません".into();
                }
                let first = uri_display_name(&self.uris[0]);
                if self.uris.len() == 1 {
                    first
                } else {
                    format!("{first} ほか {} 項目", self.uris.len() - 1)
                }
            }
            PayloadKind::Link => self.text.clone(),
            PayloadKind::Text => format!("“{}”", shorten(&self.text, 40)),
        }
    }

    pub fn heading(&self) -> &'static str {
        match self.kind {
            PayloadKind::Files => {
                if self.uris.len() == 1 {
                    "送るファイル"
                } else {
                    "送る項目"
                }
            }
            PayloadKind::Link => "送るリンク",
            PayloadKind::Text => "送るテキスト",
        }
    }
}

pub fn shorten(text: &str, limit: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= limit {
        flat
    } else {
        let take = limit.saturating_sub(1).max(1);
        let mut s: String = chars.into_iter().take(take).collect();
        s.push('…');
        s
    }
}

pub fn payload_from_arguments(
    files: &[(String, Option<PathBuf>)],
    text: Option<&str>,
) -> Result<Option<Payload>, String> {
    if text.is_some() && !files.is_empty() {
        return Err("--text とファイルは同時に指定できません".into());
    }
    if let Some(t) = text {
        if t.trim().is_empty() {
            return Err("送るテキストが空です".into());
        }
        return Ok(Some(Payload::from_text(t)));
    }
    if files.is_empty() {
        return Ok(None);
    }

    let mut uris = Vec::with_capacity(files.len());
    for (uri, path) in files {
        if let Some(p) = path {
            uris.push(path_to_uri(p, None));
        } else if is_shareable_link(uri)
            && Url::parse(uri)
                .ok()
                .is_some_and(|u| SCHEMES_NEEDING_HOST.contains(&u.scheme()))
        {
            uris.push(uri.clone());
        } else {
            return Err(format!("ローカルのファイルではないため送れません: {uri}"));
        }
    }

    if uris.len() == 1 && files[0].1.is_none() {
        return Ok(Some(Payload {
            kind: PayloadKind::Link,
            uris: Vec::new(),
            text: uris.into_iter().next().unwrap(),
        }));
    }
    Ok(Some(Payload::files(uris)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub name: String,
    pub reason: &'static str,
}

pub fn split_sendable(uris: &[String]) -> (Vec<String>, Vec<Rejected>) {
    let mut sendable = Vec::new();
    let mut rejected = Vec::new();
    for uri in uris {
        let Some(path) = uri_to_path(uri) else {
            sendable.push(uri.clone());
            continue;
        };
        let name = uri_display_name(uri);
        if path.is_dir() {
            rejected.push(Rejected {
                name,
                reason: "フォルダーは送れません",
            });
        } else if !path.exists() {
            rejected.push(Rejected {
                name,
                reason: "見つかりません",
            });
        } else if !path.is_file() {
            rejected.push(Rejected {
                name,
                reason: "通常のファイルではありません",
            });
        } else {
            let readable = std::ffi::CString::new(path.as_os_str().as_bytes())
                .ok()
                .is_some_and(|c| unsafe { libc::access(c.as_ptr(), libc::R_OK) == 0 });
            if !readable {
                rejected.push(Rejected {
                    name,
                    reason: "読み取れません",
                });
            } else {
                sendable.push(uri.clone());
            }
        }
    }
    (sendable, rejected)
}

pub fn describe_rejections(rejected: &[Rejected]) -> String {
    let Some(first) = rejected.first() else {
        return String::new();
    };
    if rejected.len() == 1 {
        format!("{}: {}", first.name, first.reason)
    } else {
        format!(
            "{}: {} (ほか {} 項目も送れません)",
            first.name,
            first.reason,
            rejected.len() - 1
        )
    }
}

pub fn sent_message(device_name: &str, payload: &Payload) -> String {
    if payload.kind == PayloadKind::Files && payload.count() > 1 {
        format!("{device_name} へ送信しました ({} 項目)", payload.count())
    } else {
        format!("{device_name} へ送信しました")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub reachable: bool,
    pub paired: bool,
    pub pair_requested: bool,
    pub pair_requested_by_peer: bool,
    pub verification_key: String,
    pub share_enabled: bool,
    pub share_loaded: bool,
    pub battery: Option<i32>,
    pub charging: bool,
}

impl Device {
    pub fn can_send(&self) -> bool {
        self.paired && self.reachable && self.share_enabled && self.share_loaded
    }

    pub fn icon_names(&self) -> &'static [&'static str] {
        match self.device_type.to_ascii_lowercase().as_str() {
            "phone" | "smartphone" => &["phone-symbolic"],
            "tablet" => &["tablet-symbolic", "phone-symbolic"],
            "laptop" => &["laptop-symbolic", "computer-symbolic"],
            "desktop" => &["computer-symbolic"],
            "tv" => &["video-display-symbolic", "computer-symbolic"],
            _ => &["phone-symbolic", "computer-symbolic"],
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self.device_type.to_ascii_lowercase().as_str() {
            "phone" | "smartphone" => "スマートフォン",
            "tablet" => "タブレット",
            "laptop" => "ノートパソコン",
            "desktop" => "デスクトップ",
            "tv" => "テレビ",
            _ => "端末",
        }
    }

    pub fn status_text(&self) -> &'static str {
        if !self.reachable {
            "オフライン"
        } else if !self.paired {
            if self.pair_requested_by_peer {
                "ペア承認待ち"
            } else if self.pair_requested {
                "ペア要求中"
            } else {
                "未ペア設定"
            }
        } else if !self.share_enabled {
            "共有オフ"
        } else if !self.share_loaded {
            "準備中"
        } else {
            "送信できます"
        }
    }

    pub fn battery_text(&self) -> String {
        match self.battery {
            Some(b) => format!("{b}%"),
            None => String::new(),
        }
    }

    pub fn battery_icon_name(&self) -> Option<String> {
        battery_icon_name(self.battery, self.charging)
    }

    pub fn tooltip(&self) -> String {
        let mut parts = vec![
            self.name.clone(),
            self.kind_name().to_string(),
            self.status_text().to_string(),
        ];
        if let Some(b) = self.battery {
            let suffix = if self.charging { " (充電中)" } else { "" };
            parts.push(format!("電池 {b}%{suffix}"));
        }
        parts.join(" · ")
    }
}

pub fn battery_icon_name(charge: Option<i32>, charging: bool) -> Option<String> {
    let c = charge?;
    if c < 0 {
        return None;
    }
    let level = ((((c as f64) / 10.0).round() as i32) * 10).clamp(0, 100);
    if charging && level == 100 {
        return Some("battery-level-100-charged-symbolic".into());
    }
    let suffix = if charging { "-charging" } else { "" };
    Some(format!("battery-level-{level}{suffix}-symbolic"))
}

pub fn sort_devices(mut devices: Vec<Device>) -> Vec<Device> {
    devices.sort_by(|a, b| {
        (
            !a.can_send(),
            !a.reachable,
            a.name.to_lowercase(),
            a.id.as_str(),
        )
            .cmp(&(
                !b.can_send(),
                !b.reachable,
                b.name.to_lowercase(),
                b.id.as_str(),
            ))
    });
    devices
}

pub fn sendable_devices(devices: &[Device]) -> Vec<&Device> {
    devices.iter().filter(|d| d.can_send()).collect()
}

pub fn ready_device<'a>(devices: &'a [Device], payload: Option<&Payload>) -> Option<&'a Device> {
    payload?;
    let candidates = sendable_devices(devices);
    if candidates.len() == 1 {
        Some(candidates[0])
    } else {
        None
    }
}

pub fn accept_state(devices: &[Device]) -> &'static str {
    let paired: Vec<&Device> = devices.iter().filter(|d| d.paired).collect();
    if paired.is_empty() {
        return "none";
    }
    let all_true = paired.iter().all(|d| d.share_enabled);
    let all_false = paired.iter().all(|d| !d.share_enabled);
    if all_true {
        "accept"
    } else if all_false {
        "refuse"
    } else {
        "mixed"
    }
}

pub fn validate_direct_host(host: &str) -> Result<String, String> {
    if host.is_empty() || host.len() > 253 {
        return Err("接続先が不正です".into());
    }
    if host
        .bytes()
        .any(|b| b < 32 || b == 127 || b == b' ')
    {
        return Err("接続先に不正な文字があります".into());
    }
    if host.starts_with('-') {
        return Err("接続先はハイフンで始められません".into());
    }
    if host.contains(':') {
        return Err("IPv6は未対応です。IPv4またはMagicDNS名を指定してください".into());
    }
    if host.chars().any(|c| matches!(c, '/' | '@' | '?' | '#' | '%')) {
        return Err("接続先にURLやパスは使えません".into());
    }
    if !host.is_ascii() {
        return Err("接続先はASCIIで指定してください".into());
    }
    if host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        let ip: Ipv4Addr = host
            .parse()
            .map_err(|_| "IPv4アドレスが不正です".to_string())?;
        if ip.is_multicast() || ip.is_unspecified() {
            return Err("IPv4アドレスが不正です".into());
        }
        return Ok(ip.to_string());
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("DNSラベルが不正です".into());
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return Err("接続先に不正な文字があります".into());
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err("接続先に不正な文字があります".into());
        }
    }
    Ok(host.to_ascii_lowercase())
}

pub fn validate_direct_port(port: &str) -> Result<u16, String> {
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err("ポート番号が不正です".into());
    }
    let val: u32 = port
        .parse()
        .map_err(|_| "ポート番号が不正です".to_string())?;
    if !(1..=65535).contains(&val) {
        return Err("ポート番号が不正です".into());
    }
    Ok(val as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shareable_link_rules() {
        assert!(is_shareable_link("https://example.com/path"));
        assert!(is_shareable_link("mailto:user@example.com"));
        assert!(!is_shareable_link("file:///etc/passwd"));
        assert!(!is_shareable_link("example.com"));
        assert!(!is_shareable_link("https://example.com two words"));
    }

    #[test]
    fn direct_host_and_port_validation() {
        assert_eq!(validate_direct_host("100.64.0.1").unwrap(), "100.64.0.1");
        assert_eq!(validate_direct_host("Phone.Tailnet.ts.net").unwrap(), "phone.tailnet.ts.net");
        assert!(validate_direct_host("224.0.0.167").is_err());
        assert!(validate_direct_host("0.0.0.0").is_err());
        assert!(validate_direct_host("::1").is_err());
        assert!(validate_direct_host("https://example.com").is_err());
        assert_eq!(validate_direct_port("53317").unwrap(), 53317);
        assert!(validate_direct_port("0").is_err());
        assert!(validate_direct_port("65536").is_err());
    }

    #[test]
    fn unpaired_device_status_and_accept_state() {
        let mut dev = Device {
            id: "peer1".into(),
            name: "Pixel".into(),
            device_type: "phone".into(),
            reachable: true,
            paired: false,
            pair_requested: false,
            pair_requested_by_peer: false,
            verification_key: String::new(),
            share_enabled: false,
            share_loaded: false,
            battery: None,
            charging: false,
        };
        assert!(!dev.can_send());
        assert_eq!(dev.status_text(), "未ペア設定");
        assert_eq!(accept_state(&[dev.clone()]), "none");

        dev.pair_requested = true;
        assert_eq!(dev.status_text(), "ペア要求中");

        dev.pair_requested = false;
        dev.pair_requested_by_peer = true;
        assert_eq!(dev.status_text(), "ペア承認待ち");

        let paired = Device {
            id: "peer2".into(),
            name: "Tab".into(),
            device_type: "tablet".into(),
            reachable: true,
            paired: true,
            pair_requested: false,
            pair_requested_by_peer: false,
            verification_key: String::new(),
            share_enabled: true,
            share_loaded: true,
            battery: None,
            charging: false,
        };
        assert_eq!(accept_state(&[dev, paired]), "accept");
    }
}
