//! Read-only Linux network observations matching `network_core.py`.

use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::proc_util::run_command_timeout;
use crate::sha256::sha256_hex_prefix;

pub const MAX_CONNECTIONS: usize = 4096;
pub const MAX_JSON_BYTES: usize = 2_000_000;

pub const LIMITATIONS: &[&str] = &[
    "不審判定は確認の手掛かりです。通信内容や暗号化の有無、相手の安全性は判定しません。",
    "接続一覧は現在のネットワーク名前空間の定期観測です。短時間で終了する接続は取りこぼす場合があります。",
    "他ユーザーのプロセス名、UDP の通信量、TCP の未提供カウンターは取得できない場合があります。",
    "接続の開始方向は待受ポートとの照合による推定です。送信・受信のバイト数とは別の情報です。",
    "拒否ログはレート制限付きの記録です。拒否件数は全パケット数ではありません。",
    "firewall.service はシステム側のサービス状態です。ルールの実効性やコンテナー・別ネットワーク名前空間の保護は検証しません。",
];

fn plaintext_port_name(port: u16) -> Option<&'static str> {
    match port {
        21 => Some("FTP"),
        23 => Some("Telnet"),
        80 => Some("HTTP"),
        110 => Some("POP3"),
        143 => Some("IMAP"),
        513 => Some("rlogin"),
        _ => None,
    }
}

fn is_lan_discovery_port(port: u16) -> bool {
    matches!(port, 67 | 68 | 1900 | 5353 | 5355)
}

fn parse_ip_mapped(value: &str) -> Option<IpAddr> {
    let bare = value.split('%').next()?;
    let addr: IpAddr = bare.parse().ok()?;
    match addr {
        IpAddr::V6(v6) => Some(match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        }),
        IpAddr::V4(v4) => Some(IpAddr::V4(v4)),
    }
}

fn is_ipv4_local(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_link_local()
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

fn is_ipv4_global(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    !v4.is_unspecified()
        && !v4.is_loopback()
        && !v4.is_multicast()
        && !is_ipv4_local(v4)
        && !v4.is_broadcast()
        && !(o[0] == 192 && o[1] == 0 && o[2] == 0)
        && !(o[0] == 192 && o[1] == 0 && o[2] == 2)
        && !(o[0] == 198 && (o[1] == 18 || o[1] == 19))
        && !(o[0] == 198 && o[1] == 51 && o[2] == 100)
        && !(o[0] == 203 && o[1] == 0 && o[2] == 113)
        && o[0] < 240
}

fn is_ipv6_local(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
}

fn is_ipv6_global(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    !v6.is_unspecified()
        && !v6.is_loopback()
        && !v6.is_multicast()
        && !is_ipv6_local(v6)
        && !(s[0] == 0x2001 && s[1] == 0x0db8)
        && !(s[0] == 0x2001 && (s[1] == 0x0002 || s[1] == 0x0010 || (s[1] & 0xff00) == 0x0100))
}

pub fn address_scope(value: &str) -> &'static str {
    let Some(addr) = parse_ip_mapped(value) else {
        return "wildcard";
    };
    if addr.is_unspecified() {
        return "wildcard";
    }
    if addr.is_loopback() {
        return "loopback";
    }
    if addr.is_multicast() {
        return "multicast";
    }
    match addr {
        IpAddr::V4(v4) => {
            if is_ipv4_local(v4) {
                "local"
            } else if is_ipv4_global(v4) {
                "internet"
            } else {
                "other"
            }
        }
        IpAddr::V6(v6) => {
            if is_ipv6_local(v6) {
                "local"
            } else if is_ipv6_global(v6) {
                "internet"
            } else {
                "other"
            }
        }
    }
}

pub fn parse_endpoint(value: &str) -> Result<(String, Option<u16>), String> {
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let Some(close) = rest.find(']') else {
            return Err("invalid IPv6 endpoint".into());
        };
        if !rest[close + 1..].starts_with(':') {
            return Err("invalid IPv6 endpoint".into());
        }
        (&rest[..close], &rest[close + 2..])
    } else {
        let Some((h, p)) = value.rsplit_once(':') else {
            return Err("missing endpoint port".into());
        };
        (h, p)
    };
    if host != "*" && parse_ip_mapped(host).is_none() {
        return Err("invalid numeric address".into());
    }
    if port == "*" {
        return Ok((host.to_string(), None));
    }
    let number: u16 = port.parse().map_err(|_| "invalid port".to_string())?;
    Ok((host.to_string(), Some(number)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetConnection {
    pub id: String,
    pub protocol: String,
    pub state: String,
    pub local_address: String,
    pub local_port: Option<u16>,
    pub remote_address: String,
    pub remote_port: Option<u16>,
    pub process: String,
    pub pid: Option<i64>,
    pub service: String,
    pub cgroup: String,
    pub origin: String,
    pub origin_note: String,
    pub scope: String,
    pub tx_bps: Option<f64>,
    pub rx_bps: Option<f64>,
    pub risk: String,
    pub reasons: Vec<String>,
    pub tx_bytes: Option<u64>,
    pub rx_bytes: Option<u64>,
}

fn listener_matches(listener: &NetConnection, conn: &NetConnection) -> bool {
    if listener.local_port != conn.local_port {
        return false;
    }
    let l_addr = listener.local_address.split('%').next().unwrap_or("");
    let c_addr = conn.local_address.split('%').next().unwrap_or("");
    if address_scope(l_addr) != "wildcard" {
        return parse_ip_mapped(l_addr) == parse_ip_mapped(c_addr);
    }
    match (l_addr.parse::<IpAddr>(), c_addr.parse::<IpAddr>()) {
        (Ok(IpAddr::V4(_)), Ok(IpAddr::V4(_))) | (Ok(IpAddr::V6(_)), Ok(IpAddr::V6(_))) => true,
        _ => false,
    }
}

pub fn parse_ss(text: &str) -> Vec<NetConnection> {
    static HEADER_RE: OnceLock<Regex> = OnceLock::new();
    static PROC_RE: OnceLock<Regex> = OnceLock::new();
    static CGROUP_RE: OnceLock<Regex> = OnceLock::new();
    static SENT_RE: OnceLock<Regex> = OnceLock::new();
    static RECV_RE: OnceLock<Regex> = OnceLock::new();
    static INO_RE: OnceLock<Regex> = OnceLock::new();

    let header_re = HEADER_RE.get_or_init(|| Regex::new(r"^(tcp|udp)\s").unwrap());
    let proc_re = PROC_RE.get_or_init(|| Regex::new(r#"users:\(\("([^"\n]{1,256})",pid=(\d+)"#).unwrap());
    let cgroup_re = CGROUP_RE.get_or_init(|| Regex::new(r"(?:^|\s)cgroup:(\S+)").unwrap());
    let sent_re = SENT_RE.get_or_init(|| Regex::new(r"\bbytes_sent:(\d+)\b").unwrap());
    let recv_re = RECV_RE.get_or_init(|| Regex::new(r"\bbytes_received:(\d+)\b").unwrap());
    let ino_re = INO_RE.get_or_init(|| Regex::new(r"\bino:(\d+)\b").unwrap());

    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if header_re.is_match(line) {
            lines.push(line.trim().to_string());
        } else if line.chars().next().is_some_and(char::is_whitespace) {
            if let Some(last) = lines.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        }
    }

    let mut connections = Vec::new();
    for line in lines.into_iter().take(MAX_CONNECTIONS) {
        let mut iter = line.split_whitespace();
        let (Some(proto), Some(state), Some(rq), Some(sq), Some(local), Some(remote)) = (
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
        ) else {
            continue;
        };
        let detail: String = iter.collect::<Vec<_>>().join(" ");
        if rq.parse::<i64>().is_err() || sq.parse::<i64>().is_err() {
            continue;
        }
        let Ok((local_address, local_port)) = parse_endpoint(local) else {
            continue;
        };
        let Ok((remote_address, remote_port)) = parse_endpoint(remote) else {
            continue;
        };
        let (process, pid) = match proc_re.captures(&detail) {
            Some(c) => (c[1].to_string(), c[2].parse::<i64>().ok()),
            None => ("取得不可".to_string(), None),
        };
        let tail = detail.rsplit("))").next().unwrap_or(&detail);
        let cgroup = cgroup_re
            .captures(tail)
            .map(|c| c[1].to_string())
            .unwrap_or_default();
        let service = cgroup.rsplit('/').next().unwrap_or("").to_string();
        let tx_bytes = sent_re.captures(&detail).and_then(|c| c[1].parse::<u64>().ok());
        let rx_bytes = recv_re.captures(&detail).and_then(|c| c[1].parse::<u64>().ok());
        let inode = ino_re.captures(&detail).map(|c| c[1].to_string()).unwrap_or_default();
        let identity = format!("{proto}|{local}|{remote}|{inode}");
        let is_listener = state == "LISTEN" || (proto == "udp" && remote_port.is_none());
        let scope = address_scope(if is_listener { &local_address } else { &remote_address });

        connections.push(NetConnection {
            id: sha256_hex_prefix(&identity, 12),
            protocol: proto.to_ascii_uppercase(),
            state: state.to_string(),
            local_address,
            local_port,
            remote_address,
            remote_port,
            process,
            pid,
            service,
            cgroup,
            origin: if is_listener { "listener" } else { "unknown" }.into(),
            origin_note: if is_listener { "待受ソケット" } else { "開始方向は取得不可" }.into(),
            scope: scope.into(),
            tx_bps: None,
            rx_bps: None,
            risk: "normal".into(),
            reasons: Vec::new(),
            tx_bytes,
            rx_bytes,
        });
    }

    let listeners: Vec<NetConnection> = connections
        .iter()
        .filter(|c| c.protocol == "TCP" && c.origin == "listener")
        .cloned()
        .collect();
    for c in &mut connections {
        if c.origin == "listener" {
            continue;
        }
        if c.protocol == "TCP" && c.state == "SYN-SENT" {
            c.origin = "outbound".into();
            c.origin_note = "SYN-SENT による開始方向".into();
        } else if c.protocol == "TCP" && listeners.iter().any(|l| listener_matches(l, c)) {
            c.origin = "inbound".into();
            c.origin_note = "同一の待受アドレス・ポートとの照合による推定".into();
        }
    }
    connections
}

pub fn parse_netdev(text: &str) -> HashMap<String, (u64, u64)> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some((name, rest)) = line.rsplit_once(':') else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 16 {
            continue;
        }
        let (Ok(rx), Ok(tx)) = (fields[0].parse::<u64>(), fields[8].parse::<u64>()) else {
            continue;
        };
        out.insert(name.trim().to_string(), (rx, tx));
    }
    out
}

pub fn rate(current: Option<u64>, previous: Option<u64>, elapsed: f64) -> Option<f64> {
    let (c, p) = (current?, previous?);
    if elapsed <= 0.0 || c < p {
        return None;
    }
    Some((c - p) as f64 / elapsed)
}

fn is_tailscale_control(conn: &NetConnection) -> bool {
    if conn.cgroup != "/system.slice/tailscaled.service"
        || conn.protocol != "TCP"
        || conn.remote_port != Some(80)
        || !matches!(conn.origin.as_str(), "outbound" | "unknown")
        || conn.state == "SYN-RECV"
    {
        return false;
    }
    match parse_ip_mapped(&conn.remote_address) {
        Some(IpAddr::V4(v4)) => {
            let o = v4.octets();
            o[0] == 192 && o[1] == 200 && o[2] == 0
        }
        Some(IpAddr::V6(v6)) => {
            let s = v6.segments();
            s[0] == 0x2606 && s[1] == 0xb740 && s[2] == 0x0049
        }
        None => false,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NetAlert {
    pub id: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    pub source: String,
    pub timestamp: f64,
}

pub fn assess_connections(connections: &mut [NetConnection], now: f64) -> Vec<NetAlert> {
    let mut alerts = Vec::new();
    for c in connections {
        let mut reasons = Vec::new();
        let mut risk = "normal".to_string();
        let listener = c.origin == "listener";
        let discovery = c.protocol == "UDP" && c.local_port.is_some_and(is_lan_discovery_port);
        if listener && matches!(c.scope.as_str(), "internet" | "wildcard") && !discovery {
            risk = "notice".into();
            reasons.push("全アドレスまたはグローバルアドレスで待受中です。到達可能性はファイアウォール等に依存します。".into());
        }
        let peer_port = if listener || c.origin == "inbound" {
            c.local_port
        } else {
            c.remote_port
        };
        if !matches!(c.scope.as_str(), "loopback" | "multicast") {
            if let Some(svc_name) = peer_port.and_then(plaintext_port_name) {
                if !is_tailscale_control(c) {
                    risk = "review".into();
                    let p = peer_port.unwrap();
                    reasons.push(format!(
                        "{svc_name} の一般的なポート {p} を使用しています。平文通信の可能性を確認してください。ポートだけでは暗号化を確定できません。"
                    ));
                }
            }
        }
        c.risk = risk.clone();
        c.reasons = reasons.clone();
        if !reasons.is_empty() {
            let local_ep = format!("{}:{}", c.local_address, c.local_port.map_or("*".into(), |p| p.to_string()));
            let remote_ep = format!("{}:{}", c.remote_address, c.remote_port.map_or("*".into(), |p| p.to_string()));
            let target = if listener { local_ep } else { format!("{local_ep} ↔ {remote_ep}") };
            alerts.push(NetAlert {
                id: format!("socket-{}", c.id),
                severity: risk,
                title: if listener { "待受範囲の確認" } else { "通信方式の確認" }.into(),
                detail: format!("{} · {target}\n{}", c.process, reasons.join("\n")),
                source: "socket".into(),
                timestamp: now,
            });
        }
    }
    alerts
}

fn bounded_json(path: &Path) -> Result<Value, (bool, String)> {
    let raw = fs::read(path).map_err(|e| (e.kind() == std::io::ErrorKind::NotFound, e.to_string()))?;
    if raw.len() > MAX_JSON_BYTES {
        return Err((false, "JSON size limit exceeded".into()));
    }
    let val: Value = serde_json::from_slice(&raw).map_err(|e| (false, e.to_string()))?;
    if !val.is_object() {
        return Err((false, "expected JSON object".into()));
    }
    Ok(val)
}

fn nonneg_count(v: Option<&Value>, default: u64) -> u64 {
    let Some(val) = v else {
        return default;
    };
    if val.is_boolean() {
        return default;
    }
    val.as_u64().unwrap_or(default)
}

pub fn firewall_observation(directory: &Path, now: f64) -> (Value, Vec<NetAlert>) {
    firewall_observation_with_service(directory, now, None)
}

pub fn firewall_observation_with_service(
    directory: &Path,
    now: f64,
    monitor_installed: Option<bool>,
) -> (Value, Vec<NetAlert>) {
    let status = match bounded_json(&directory.join("status.json")) {
        Ok(v) => v,
        Err((not_found, e)) => {
            if not_found && monitor_installed == Some(false) {
                return (
                    json!({
                        "state": "disabled",
                        "checked_at": null,
                        "detail": "拒否ログ監視サービスは無効です（SPモード設定で有効化できます）",
                        "refused_records": null,
                        "muted_records": null,
                        "sources": [],
                    }),
                    Vec::new(),
                );
            }
            return (
                json!({
                    "state": "unavailable",
                    "checked_at": null,
                    "detail": format!("拒否ログ監視を取得できません: {}", &e[..e.len().min(200)]),
                    "refused_records": null,
                    "muted_records": null,
                    "sources": [],
                }),
                Vec::new(),
            );
        }
    };
    let checked = status
        .get("checked_epoch")
        .filter(|v| !v.is_boolean())
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0 && *c <= now + 5.0);
    let Some(checked) = checked else {
        return (
            json!({
                "state": "unavailable", "checked_at": null,
                "detail": "拒否ログ監視を取得できません: invalid observation timestamp",
                "refused_records": null, "muted_records": null, "sources": [],
            }),
            Vec::new(),
        );
    };
    if let Some(err) = status.get("error") {
        let msg = err.as_str().map(String::from).unwrap_or_else(|| err.to_string());
        return (
            json!({
                "state": "unavailable", "checked_at": null,
                "detail": format!("拒否ログ監視を取得できません: {}", &msg[..msg.len().min(200)]),
                "refused_records": null, "muted_records": null, "sources": [],
            }),
            Vec::new(),
        );
    }
    let stale = now - checked > 180.0;
    let Some(sources) = status.get("sources").and_then(Value::as_array) else {
        return (
            json!({
                "state": "unavailable", "checked_at": null,
                "detail": "拒否ログ監視を取得できません: invalid source list",
                "refused_records": null, "muted_records": null, "sources": [],
            }),
            Vec::new(),
        );
    };

    let mut sanitized = Vec::new();
    for item in sources.iter().take(1024) {
        let Some(src) = item.get("source").and_then(Value::as_str) else {
            continue;
        };
        if parse_ip_mapped(src).is_none() {
            continue;
        }
        sanitized.push((
            src.to_string(),
            nonneg_count(item.get("records"), 0),
            nonneg_count(item.get("distinct_protocol_ports"), 0),
        ));
    }

    let rec_thresh = nonneg_count(status.get("record_threshold"), 10).max(1);
    let port_thresh = nonneg_count(status.get("port_threshold"), 3).max(1);
    let mut alerts = Vec::new();
    if !stale {
        for (src, rec, ports) in &sanitized {
            if *rec >= rec_thresh || *ports >= port_thresh {
                alerts.push(NetAlert {
                    id: format!("refused-{src}"),
                    severity: "review".into(),
                    title: "繰り返し拒否された通信".into(),
                    detail: format!("{src} から {rec} 件の拒否ログ、{ports} 種類のプロトコル・ポート。探索や設定不整合の場合もあります。ログは間引かれるため全通信数ではありません。"),
                    source: "firewall".into(),
                    timestamp: checked,
                });
            }
        }
    }

    let san_json: Vec<Value> = sanitized
        .into_iter()
        .map(|(s, r, p)| json!({"source": s, "records": r, "distinct_protocol_ports": p}))
        .collect();
    let health = json!({
        "state": if stale { "stale" } else { "ok" },
        "checked_at": checked,
        "detail": if stale { "拒否ログ監視の更新が 3 分以上前です" } else { "既存の拒否ログ監視から取得" },
        "refused_records": nonneg_count(status.get("refused_records_in_window"), 0),
        "muted_records": nonneg_count(status.get("muted_records_in_window"), 0),
        "window_seconds": nonneg_count(status.get("window_seconds"), 300),
        "sources": san_json,
        "log_limit_reached": status.get("journal_limit_reached").and_then(Value::as_bool).unwrap_or(false),
    });
    (health, alerts)
}

pub fn parse_firewall_service_props(stdout: &str, status: i32, stderr: &str, now: f64) -> Value {
    parse_firewall_service_props_named("firewall.service", stdout, status, stderr, now)
}

pub fn parse_firewall_service_props_named(
    unit_name: &str,
    stdout: &str,
    status: i32,
    stderr: &str,
    now: f64,
) -> Value {
    let err = |msg: &str| {
        json!({
            "state": "unavailable",
            "service_active": null,
            "active_state": null,
            "sub_state": null,
            "checked_at": now,
            "detail": format!("ファイアウォールサービスの状態を取得できません: {}", &msg[..msg.len().min(200)]),
        })
    };
    if status != 0 {
        let msg = if stderr.trim().is_empty() {
            format!("exit {status}")
        } else {
            stderr.trim().to_string()
        };
        return err(&msg);
    }
    let mut props = HashMap::new();
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once('=') {
            props.insert(k, v);
        }
    }
    let load_state = props.get("LoadState").copied().unwrap_or("unknown");
    if !matches!(load_state, "loaded" | "masked") {
        return err(&format!("{unit_name} を読み込めません: {load_state}"));
    }
    let Some(&active) = props.get("ActiveState") else {
        return err(&format!("{unit_name} の状態が不足しています"));
    };
    let Some(&sub) = props.get("SubState") else {
        return err(&format!("{unit_name} の状態が不足しています"));
    };
    let result_state = props.get("Result").copied();
    let (state, detail) = if active == "active" && matches!(result_state, None | Some("success")) {
        (
            "ok",
            format!("{unit_name} は active です。ルール本体と到達可能性は未検証です。"),
        )
    } else if matches!(active, "inactive" | "failed") {
        (
            "inactive",
            format!("{unit_name} が {active} です。意図したファイアウォール設定が適用されているか確認してください。"),
        )
    } else {
        (
            "unavailable",
            format!("{unit_name} は {active}/{sub} です。サービスの処理完了・結果を確認してください。"),
        )
    };
    json!({
        "state": state,
        "unit": unit_name,
        "service_active": active == "active",
        "active_state": active,
        "sub_state": sub,
        "result": result_state,
        "checked_at": now,
        "detail": detail,
    })
}

fn is_systemd_unit_loaded(systemctl: &str, unit: &str) -> Option<bool> {
    let out = run_command_timeout(
        systemctl,
        &["show", unit, "--property=LoadState", "--no-pager"],
        None,
        None,
        Duration::from_secs(2),
        16 * 1024,
    )
    .ok()?;
    if out.status != 0 {
        return None;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(state) = line.strip_prefix("LoadState=") {
            return Some(matches!(state.trim(), "loaded" | "masked"));
        }
    }
    None
}

pub fn firewall_service_observation(systemctl: &str, now: f64) -> Value {
    let mut first_result: Option<Value> = None;
    for unit in ["firewall.service", "nftables.service", "firewalld.service", "ufw.service"] {
        match run_command_timeout(
            systemctl,
            &[
                "show",
                unit,
                "--property=LoadState",
                "--property=ActiveState",
                "--property=SubState",
                "--property=Result",
                "--no-pager",
            ],
            None,
            None,
            Duration::from_secs(2),
            64 * 1024,
        ) {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                let parsed = parse_firewall_service_props_named(unit, &stdout, out.status, &stderr, now);
                let not_found = out.status == 0
                    && stdout
                        .lines()
                        .any(|l| l.trim() == "LoadState=not-found");
                if !not_found {
                    return parsed;
                }
                if first_result.is_none() {
                    first_result = Some(parsed);
                }
            }
            Err(e) => {
                if first_result.is_none() {
                    first_result = Some(parse_firewall_service_props_named(
                        unit,
                        "",
                        1,
                        &e.to_string(),
                        now,
                    ));
                }
                break;
            }
        }
    }
    first_result.unwrap_or_else(|| {
        parse_firewall_service_props_named("firewall.service", "", 1, "unavailable", now)
    })
}

pub struct Collector {
    pub ss: String,
    pub ip: String,
    pub systemctl: String,
    pub proc_net_dev: PathBuf,
    pub firewall_dir: PathBuf,
    pub sys_class_net: PathBuf,
    interface_previous: HashMap<String, (u64, u64)>,
    socket_previous: HashMap<String, (Option<u64>, Option<u64>)>,
    previous_time: Option<Instant>,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

impl Collector {
    pub fn new() -> Self {
        Self {
            ss: "ss".into(),
            ip: "ip".into(),
            systemctl: "systemctl".into(),
            proc_net_dev: PathBuf::from("/proc/net/dev"),
            firewall_dir: PathBuf::from("/var/lib/network-access-monitor"),
            sys_class_net: PathBuf::from("/sys/class/net"),
            interface_previous: HashMap::new(),
            socket_previous: HashMap::new(),
            previous_time: None,
        }
    }

    fn run_sys(&self, cmd: &[&str]) -> Result<String, String> {
        let out = run_command_timeout(cmd[0], &cmd[1..], None, None, Duration::from_secs(5), MAX_JSON_BYTES)
            .map_err(|e| e.to_string())?;
        if out.status != 0 {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(if err.trim().is_empty() {
                format!("exit {}", out.status)
            } else {
                err.trim().chars().take(250).collect()
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn sample(&mut self) -> Value {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mono_now = Instant::now();
        let elapsed = self
            .previous_time
            .map(|t| mono_now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);

        let mut health = json!({"limitations": LIMITATIONS});
        let mut interfaces: Vec<Value> = Vec::new();
        let mut included_totals: Vec<(Option<u64>, Option<u64>, Option<f64>, Option<f64>)> = Vec::new();

        match fs::read_to_string(&self.proc_net_dev).map(|t| parse_netdev(&t)) {
            Ok(counters) if !counters.is_empty() => {
                let mut metadata: HashMap<String, Value> = HashMap::new();
                let metadata_state = match self
                    .run_sys(&[&self.ip, "-j", "address", "show"])
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.as_array().cloned())
                {
                    Some(arr) => {
                        for entry in arr {
                            if let Some(n) = entry.get("ifname").and_then(Value::as_str) {
                                metadata.insert(n.to_string(), entry);
                            }
                        }
                        "ok"
                    }
                    None => "unavailable",
                };
                let physical_any = counters.keys().any(|n| self.sys_class_net.join(n).join("device").exists());
                for (name, (rx_b, tx_b)) in &counters {
                    let prev = self.interface_previous.get(name).copied();
                    let rx_bps = rate(Some(*rx_b), prev.map(|p| p.0), elapsed);
                    let tx_bps = rate(Some(*tx_b), prev.map(|p| p.1), elapsed);
                    let data = metadata.get(name);
                    let is_virt = [
                        "lo",
                        "docker",
                        "virbr",
                        "br-",
                        "veth",
                        "tun",
                        "tap",
                        "tailscale",
                        "wg",
                        "zt",
                        "cni",
                        "flannel",
                        "podman",
                        "vnet",
                        "dummy",
                        "sit",
                        "gre",
                        "ip6tnl",
                        "ifb",
                    ]
                    .iter()
                    .any(|p| name.starts_with(p));
                    let net_dir = self.sys_class_net.join(name);
                    let is_phys = net_dir.join("device").exists();
                    let is_wifi = net_dir.join("wireless").exists() || net_dir.join("phy80211").exists();
                    let kind = if name == "lo" {
                        "loopback"
                    } else if is_wifi {
                        "wifi"
                    } else if is_phys {
                        "ethernet"
                    } else {
                        "virtual"
                    };
                    let included = if physical_any { is_phys } else { !is_virt };
                    if included {
                        included_totals.push((Some(*rx_b), Some(*tx_b), rx_bps, tx_bps));
                    }
                    let up: Option<bool> = data.map(|d| {
                        let op = d.get("operstate").and_then(Value::as_str);
                        let has_up = d
                            .get("flags")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|f| f.as_str() == Some("UP")));
                        op == Some("UP") || (matches!(op, None | Some("UNKNOWN")) && has_up)
                    });
                    interfaces.push(json!({
                        "name": name,
                        "kind": kind,
                        "rx_bytes": rx_b,
                        "tx_bytes": tx_b,
                        "rx_bps": rx_bps,
                        "tx_bps": tx_bps,
                        "up": up,
                        "included_in_totals": included,
                        "physical": is_phys,
                    }));
                }
                interfaces.sort_by(|a, b| {
                    let key = |v: &Value| {
                        (
                            !v["included_in_totals"].as_bool().unwrap_or(false),
                            !(v["up"].as_bool() == Some(true)),
                            !v["physical"].as_bool().unwrap_or(false),
                            v["name"].as_str().unwrap_or("").to_string(),
                        )
                    };
                    key(a).cmp(&key(b))
                });
                self.interface_previous = counters;
                health["interfaces"] = json!({
                    "state": "ok",
                    "detail": "/proc/net/dev から実測",
                    "addresses_state": metadata_state,
                    "totals_scope": if physical_any { "物理インターフェースの合計" } else { "loopback・仮想インターフェースを除く合計" },
                });
            }
            Ok(_) | Err(_) => {
                self.interface_previous.clear();
                health["interfaces"] = json!({"state": "unavailable", "detail": "interface counters unavailable"});
            }
        }

        let mut connections = Vec::new();
        match self.run_sys(&[&self.ss, "-H", "-n", "-t", "-u", "-a", "-p", "-e", "-i", "-O"]) {
            Ok(raw) => {
                connections = parse_ss(&raw);
                for c in &mut connections {
                    if let Some(&(old_tx, old_rx)) = self.socket_previous.get(&c.id) {
                        c.tx_bps = rate(c.tx_bytes, old_tx, elapsed);
                        c.rx_bps = rate(c.rx_bytes, old_rx, elapsed);
                    }
                }
                self.socket_previous = connections
                    .iter()
                    .map(|c| (c.id.clone(), (c.tx_bytes, c.rx_bytes)))
                    .collect();
                let proc_unavail = connections.iter().filter(|c| c.pid.is_none()).count();
                health["connections"] = json!({
                    "state": "ok",
                    "detail": "カーネルの TCP/UDP ソケットを取得",
                    "limit_reached": connections.len() >= MAX_CONNECTIONS,
                    "processes_unavailable": proc_unavail,
                });
            }
            Err(e) => {
                self.socket_previous.clear();
                health["connections"] = json!({"state": "unavailable", "detail": &e[..e.len().min(250)]});
            }
        }

        let mut alerts = assess_connections(&mut connections, now);
        health["protection"] = firewall_service_observation(&self.systemctl, now);
        if health["protection"]["state"].as_str() != Some("ok") {
            let inactive = health["protection"]["state"].as_str() == Some("inactive");
            alerts.insert(
                0,
                NetAlert {
                    id: "firewall-service-state".into(),
                    severity: if inactive { "review" } else { "notice" }.into(),
                    title: if inactive {
                        "ファイアウォールサービスが停止しています"
                    } else {
                        "ファイアウォールサービスを確認できません"
                    }
                    .into(),
                    detail: health["protection"]["detail"].as_str().unwrap_or("").into(),
                    source: "protection".into(),
                    timestamp: now,
                },
            );
        }
        let monitor_installed = if !self.firewall_dir.join("status.json").exists() {
            is_systemd_unit_loaded(&self.systemctl, "network-access-monitor.timer")
                .or_else(|| is_systemd_unit_loaded(&self.systemctl, "network-access-monitor.service"))
        } else {
            Some(true)
        };
        let (fw_health, ref_alerts) =
            firewall_observation_with_service(&self.firewall_dir, now, monitor_installed);
        health["firewall"] = fw_health;
        alerts.extend(ref_alerts);
        alerts.truncate(1024);
        self.previous_time = Some(mono_now);

        let totals = json!({
            "rx_bytes": (!included_totals.is_empty() && included_totals.iter().all(|x| x.0.is_some()))
                .then(|| included_totals.iter().filter_map(|x| x.0).sum::<u64>()),
            "tx_bytes": (!included_totals.is_empty() && included_totals.iter().all(|x| x.1.is_some()))
                .then(|| included_totals.iter().filter_map(|x| x.1).sum::<u64>()),
            "rx_bps": (!included_totals.is_empty() && included_totals.iter().all(|x| x.2.is_some()))
                .then(|| included_totals.iter().filter_map(|x| x.2).sum::<f64>()),
            "tx_bps": (!included_totals.is_empty() && included_totals.iter().all(|x| x.3.is_some()))
                .then(|| included_totals.iter().filter_map(|x| x.3).sum::<f64>()),
        });

        json!({
            "sampled_at": now,
            "interfaces": interfaces,
            "totals": totals,
            "connections": connections,
            "alerts": alerts,
            "health": health,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("ns-core-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ipv6_zones_and_mapped_scopes() {
        assert_eq!(parse_endpoint("[fe80::10%eth0]:443").unwrap(), ("fe80::10%eth0".into(), Some(443)));
        assert_eq!(parse_endpoint("127.0.0.53%lo:53").unwrap(), ("127.0.0.53%lo".into(), Some(53)));
        assert_eq!(parse_endpoint("*:22").unwrap(), ("*".into(), Some(22)));
        for invalid in ["bad:443", "[::1]bad", "[::1]:65536", "host:80"] {
            assert!(parse_endpoint(invalid).is_err());
        }
        assert_eq!(address_scope("::ffff:127.0.0.1"), "loopback");
        assert_eq!(address_scope("::ffff:192.168.0.5"), "local");
        assert_eq!(address_scope("fe80::1%eth0"), "local");
        assert_eq!(address_scope("224.0.0.251"), "multicast");
        assert_eq!(address_scope("8.8.8.8"), "internet");
    }

    #[test]
    fn socket_parsing_listener_matching_and_tailscale_rule() {
        let mut conns = parse_ss(
            "tcp LISTEN 0 128 0.0.0.0:53317 0.0.0.0:* ino:1\n\
             tcp ESTAB 0 0 192.168.0.2:53317 192.168.0.3:61000 ino:2\n\
             tcp ESTAB 0 0 192.168.0.2:61000 8.8.8.8:443 ino:3\n\
             tcp SYN-SENT 0 1 192.168.0.2:61001 8.8.8.8:443 ino:4\n",
        );
        let origins: Vec<&str> = conns.iter().map(|c| c.origin.as_str()).collect();
        assert_eq!(origins, vec!["listener", "inbound", "unknown", "outbound"]);

        let mut ts = parse_ss(
            "tcp ESTAB 0 0 192.168.0.2:33284 192.200.0.102:80 ino:1 cgroup:/system.slice/tailscaled.service\n\
             tcp SYN-SENT 0 1 [2001:db8::2]:33285 [2606:b740:49::108]:80 ino:2 cgroup:/system.slice/tailscaled.service",
        );
        assert!(assess_connections(&mut ts, 100.0).is_empty());

        let mut bad_ts = parse_ss(
            "tcp ESTAB 0 0 192.168.0.2:33284 192.200.1.102:80 cgroup:/system.slice/tailscaled.service\n\
             udp ESTAB 0 0 192.168.0.2:33284 192.200.0.102:80 cgroup:/system.slice/tailscaled.service",
        );
        assert_eq!(assess_connections(&mut bad_ts, 100.0).len(), 2);
        assert!(assess_connections(&mut conns, 100.0).len() == 1);
    }

    #[test]
    fn netdev_and_firewall_observations() {
        let vals = parse_netdev("eth0: 123 2 0 0 0 0 0 0 456 3 0 0 0 0 0 0\ninvalid: text\n");
        assert_eq!(vals.get("eth0"), Some(&(123, 456)));
        assert_eq!(rate(Some(200), Some(100), 2.0), Some(50.0));
        assert_eq!(rate(Some(50), Some(100), 2.0), None);

        let fw_ok = parse_firewall_service_props("LoadState=loaded\nActiveState=active\nSubState=exited\nResult=success\n", 0, "", 1000.0);
        assert_eq!(fw_ok["state"], "ok");
        assert_eq!(fw_ok["service_active"], true);

        let tmp = TempDir::new();
        fs::write(
            tmp.0.join("status.json"),
            r#"{"checked_epoch":1000,"refused_records_in_window":24,"muted_records_in_window":20,"sources":[{"source":"8.8.8.8","records":4,"distinct_protocol_ports":3}]}"#,
        )
        .unwrap();
        let (h, a) = firewall_observation(&tmp.0, 1020.0);
        assert_eq!(h["state"], "ok");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].id, "refused-8.8.8.8");

        let empty_dir = TempDir::new();
        let (disabled_h, disabled_a) = firewall_observation_with_service(&empty_dir.0, 1020.0, Some(false));
        assert_eq!(disabled_h["state"], "disabled");
        assert!(disabled_a.is_empty());

        let nft_ok = parse_firewall_service_props_named(
            "nftables.service",
            "LoadState=loaded\nActiveState=active\nSubState=exited\nResult=success\n",
            0,
            "",
            1000.0,
        );
        assert_eq!(nft_ok["state"], "ok");
        assert_eq!(nft_ok["unit"], "nftables.service");
    }
}
