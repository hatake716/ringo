//! Tailscale ADB TLS 自動再接続ヘルパー (`autoconnect.py` 互換)。

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::core::{
    format_endpoint, parse_adb_devices, parse_connect_output, parse_manual_connection,
    parse_mdns_services, split_endpoint, AdbDevice, CONNECT_SERVICE,
};

pub const DEFAULT_PORT_RANGE: [u16; 2] = [32768, 60999];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleProfile {
    pub host: String,
    pub port: u16,
    pub device_id: String,
    #[serde(default = "default_range")]
    pub port_range: [u16; 2],
}

fn default_range() -> [u16; 2] {
    DEFAULT_PORT_RANGE
}

pub fn is_tailscale_ip(s: &str) -> bool {
    let Ok(ip) = s.parse::<Ipv4Addr>() else {
        return false;
    };
    (u32::from(ip) & 0xffc0_0000) == 0x6440_0000
}

fn valid_device_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn validate_profile_value(val: Option<&serde_json::Value>) -> Option<TailscaleProfile> {
    let obj = val?.as_object()?;
    let host = obj.get("host")?.as_str()?;
    if !is_tailscale_ip(host) {
        return None;
    }
    let port_u64 = obj.get("port").and_then(|v| if v.is_boolean() { None } else { v.as_u64() })?;
    if !(1..=65535).contains(&port_u64) {
        return None;
    }
    let device_id = obj.get("device_id")?.as_str()?;
    if !valid_device_id(device_id) {
        return None;
    }
    let port_range = match obj.get("port_range") {
        None | Some(serde_json::Value::Null) => DEFAULT_PORT_RANGE,
        Some(serde_json::Value::Array(arr)) if arr.len() == 2 => {
            let l = arr[0].as_u64()?;
            let h = arr[1].as_u64()?;
            if l < 1024 || l > h || h > 65535 || h - l + 1 > 32768 {
                return None;
            }
            [l as u16, h as u16]
        }
        _ => return None,
    };
    Some(TailscaleProfile {
        host: host.to_string(),
        port: port_u64 as u16,
        device_id: device_id.to_string(),
        port_range,
    })
}

fn run_sync(cmd: &str, args: &[&str], timeout: Duration) -> Option<(i32, String, String)> {
    let mut child = std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let out = child.wait_with_output().ok()?;
                return Some((
                    st.code().unwrap_or(-1),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                ));
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

fn read_serial(adb: &str, endpoint: &str) -> Option<String> {
    let (code, out, _) = run_sync(adb, &["-s", endpoint, "shell", "getprop", "ro.serialno"], Duration::from_secs(6))?;
    if code != 0 {
        return None;
    }
    let serial = out.trim();
    if valid_device_id(serial) {
        Some(serial.to_string())
    } else {
        None
    }
}

fn read_port_range(adb: &str, endpoint: &str) -> [u16; 2] {
    let Some((code, out, _)) = run_sync(
        adb,
        &["-s", endpoint, "shell", "cat", "/proc/sys/net/ipv4/ip_local_port_range"],
        Duration::from_secs(6),
    ) else {
        return DEFAULT_PORT_RANGE;
    };
    if code != 0 {
        return DEFAULT_PORT_RANGE;
    }
    let parts: Vec<&str> = out.split_whitespace().collect();
    if parts.len() != 2 {
        return DEFAULT_PORT_RANGE;
    }
    if let (Ok(l), Ok(h)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
        if (1024..=65535).contains(&l) && l <= h && h <= 65535 && (h - l + 1) <= 32768 {
            return [l as u16, h as u16];
        }
    }
    DEFAULT_PORT_RANGE
}

pub fn learn_profile(adb: &str, endpoint: &str) -> Option<TailscaleProfile> {
    let (h_str, p_str) = split_endpoint(endpoint);
    let target = parse_manual_connection(&h_str, &p_str, "", "").ok()?;
    let addrs: Vec<SocketAddr> = (target.host.as_str(), target.port)
        .to_socket_addrs()
        .ok()?
        .filter(|sa| sa.is_ipv4())
        .collect();
    let ips: std::collections::HashSet<String> = addrs.iter().map(|sa| sa.ip().to_string()).collect();
    if ips.len() != 1 {
        return None;
    }
    let ip = ips.into_iter().next()?;
    if !is_tailscale_ip(&ip) {
        return None;
    }
    let device_id = read_serial(adb, endpoint)?;
    let port_range = read_port_range(adb, endpoint);
    Some(TailscaleProfile {
        host: ip,
        port: target.port,
        device_id,
        port_range,
    })
}

pub fn probe_tls(host: &str, port: u16, timeout: Duration) -> bool {
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    let Some(sa) = addrs.next() else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    let Ok(mut stream) = TcpStream::connect_timeout(&sa, timeout) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(timeout));

    let payload = b"host::\0";
    let sum: u32 = payload.iter().map(|&b| b as u32).sum();
    let cmd: u32 = 0x4E58_4E43;
    let mut pkt = Vec::with_capacity(24 + payload.len());
    for word in [cmd, 0x0100_0001u32, 1_048_576u32, payload.len() as u32, sum, cmd ^ 0xFFFF_FFFF] {
        pkt.extend_from_slice(&word.to_le_bytes());
    }
    pkt.extend_from_slice(payload);
    if stream.write_all(&pkt).is_err() {
        return false;
    }

    let mut hdr = [0u8; 24];
    let mut total = 0usize;
    while total < 24 {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if rem.is_zero() {
            return false;
        }
        let _ = stream.set_read_timeout(Some(rem));
        match stream.read(&mut hdr[total..]) {
            Ok(0) => return false,
            Ok(n) => total += n,
            Err(_) => return false,
        }
    }

    let r_cmd = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let r_len = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
    let r_magic = u32::from_le_bytes(hdr[20..24].try_into().unwrap());
    r_cmd == 0x534C_5453 && r_magic == (r_cmd ^ 0xFFFF_FFFF) && r_len == 0
}

pub fn find_port_with_probe(
    host: &str,
    candidates: &[u16],
    port_range: [u16; 2],
    stop: &Arc<AtomicBool>,
    progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    probe: &(dyn Fn(&str, u16) -> bool + Sync),
    workers: usize,
) -> Option<u16> {
    if !is_tailscale_ip(host) {
        return None;
    }
    let [low, high] = port_range;
    if low < 1024 || low > high || (high as usize - low as usize + 1) > 32768 {
        return None;
    }
    let workers = workers.clamp(1, 128);
    let mut seen = std::collections::HashSet::new();
    for &p in candidates {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if p >= 1 && seen.insert(p) && probe(host, p) {
            if stop.load(Ordering::Acquire) {
                return None;
            }
            return Some(p);
        }
    }

    let ports: Vec<u16> = (low..=high).filter(|p| !seen.contains(p)).collect();
    let total = high as usize - low as usize + 1;
    let next_idx = AtomicUsize::new(0);
    let done_count = AtomicUsize::new(0);
    let found_port = AtomicUsize::new(0);
    let deadline = Instant::now() + Duration::from_secs(125);

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                while !stop.load(Ordering::Acquire)
                    && found_port.load(Ordering::Acquire) == 0
                    && Instant::now() < deadline
                {
                    let idx = next_idx.fetch_add(1, Ordering::AcqRel);
                    if idx >= ports.len() {
                        break;
                    }
                    let port = ports[idx];
                    if probe(host, port) {
                        let _ = found_port.compare_exchange(
                            0,
                            port as usize,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        break;
                    }
                    let d = done_count.fetch_add(1, Ordering::AcqRel) + 1;
                    if let Some(cb) = progress {
                        if d % 64 == 0 {
                            cb(d, total);
                        }
                    }
                }
            });
        }
    });

    if let Some(cb) = progress {
        cb(done_count.load(Ordering::Acquire), total);
    }
    if stop.load(Ordering::Acquire) {
        return None;
    }
    let fp = found_port.load(Ordering::Acquire);
    if fp > 0 { Some(fp as u16) } else { None }
}

fn mdns_hint(adb: &str, device_id: &str) -> Vec<u16> {
    let Some((code, out, _)) = run_sync(adb, &["mdns", "services"], Duration::from_secs(5)) else {
        return Vec::new();
    };
    if code != 0 {
        return Vec::new();
    }
    let prefix = format!("adb-{device_id}-");
    let mut ports = Vec::new();
    for svc in parse_mdns_services(&out) {
        if svc.service_type == CONNECT_SERVICE && svc.instance.starts_with(&prefix) {
            let (_, ps) = split_endpoint(&svc.address);
            if let Ok(p) = ps.parse::<u16>() {
                if p >= 1 {
                    ports.push(p);
                }
            }
        }
    }
    ports
}

pub fn reconnect(
    adb: &str,
    profile: &TailscaleProfile,
    stop: &Arc<AtomicBool>,
    progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
) -> (Option<AdbDevice>, Option<TailscaleProfile>, Option<String>) {
    if !is_tailscale_ip(&profile.host) || !valid_device_id(&profile.device_id) {
        return (None, None, Some("プロファイルが無効です".into()));
    }
    if stop.load(Ordering::Acquire) {
        return (None, None, Some("cancelled".into()));
    }

    if let Some((0, out, _)) = run_sync(adb, &["devices", "-l"], Duration::from_secs(8)) {
        for dev in parse_adb_devices(&out) {
            if !dev.ready() {
                continue;
            }
            let (dh, dp_str) = split_endpoint(&dev.serial);
            let Ok(dp) = dp_str.parse::<u16>() else {
                continue;
            };
            if dh != profile.host || dp == 0 {
                continue;
            }
            if let Some(serial) = read_serial(adb, &dev.serial) {
                if stop.load(Ordering::Acquire) {
                    return (None, None, Some("cancelled".into()));
                }
                if serial == profile.device_id {
                    let mut upd = profile.clone();
                    upd.port = dp;
                    return (Some(dev), Some(upd), None);
                }
            }
        }
    }
    if stop.load(Ordering::Acquire) {
        return (None, None, Some("cancelled".into()));
    }

    let mut candidates = vec![profile.port];
    candidates.extend(mdns_hint(adb, &profile.device_id));
    let Some(port) = find_port_with_probe(
        &profile.host,
        &candidates,
        profile.port_range,
        stop,
        progress,
        &|h, p| probe_tls(h, p, Duration::from_millis(500)),
        128,
    ) else {
        if stop.load(Ordering::Acquire) {
            return (None, None, Some("cancelled".into()));
        }
        return (
            None,
            None,
            Some("Tailscaleとワイヤレスデバッグを有効にしてください".into()),
        );
    };

    let endpoint = format_endpoint(&profile.host, port);
    let Some((code, out, err)) = run_sync(adb, &["connect", &endpoint], Duration::from_secs(8)) else {
        return (None, None, Some("接続に失敗しました".into()));
    };
    if stop.load(Ordering::Acquire) {
        return (None, None, Some("cancelled".into()));
    }
    let combined = format!("{out}{err}");
    if code != 0 || !parse_connect_output(&combined) {
        if combined.to_lowercase().contains("failed to authenticate") {
            return (
                None,
                None,
                Some("認証に失敗しました。QRコードまたはペアリングコードで再ペアリングしてください".into()),
            );
        }
        return (None, None, Some("接続に失敗しました".into()));
    }

    for _ in 0..5 {
        if stop.load(Ordering::Acquire) {
            return (None, None, Some("cancelled".into()));
        }
        if let Some((0, out, _)) = run_sync(adb, &["devices", "-l"], Duration::from_secs(8)) {
            for dev in parse_adb_devices(&out) {
                if dev.serial == endpoint && dev.ready() {
                    if let Some(serial) = read_serial(adb, &endpoint) {
                        if serial == profile.device_id {
                            let mut upd = profile.clone();
                            upd.port = port;
                            return (Some(dev), Some(upd), None);
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    (
        None,
        None,
        Some("認証に失敗しました。QRコードまたはペアリングコードで再ペアリングしてください".into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn profile_validation_rules() {
        let valid = serde_json::json!({"host": "100.64.0.5", "port": 40001, "device_id": "PHONE123", "pairing_code": "drop"});
        let p = validate_profile_value(Some(&valid)).unwrap();
        assert_eq!(p.port_range, DEFAULT_PORT_RANGE);

        for bad_host in ["192.168.1.5", "8.8.8.8", "phone.ts.net", "100.63.255.255"] {
            let v = serde_json::json!({"host": bad_host, "port": 40001, "device_id": "PHONE123"});
            assert!(validate_profile_value(Some(&v)).is_none());
        }
    }

    #[test]
    fn probe_tls_handles_fragmented_reply_and_rejects_bad_replies() {
        let mut stls = Vec::new();
        for w in [0x534C_5453u32, 0x0100_0000, 0, 0, 0, 0x534C_5453 ^ 0xFFFF_FFFF] {
            stls.extend_from_slice(&w.to_le_bytes());
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stls_copy = stls.clone();
        let jh = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 31];
            sock.read_exact(&mut req).unwrap();
            assert_eq!(&req[..4], b"CNXN");
            assert_eq!(&req[24..], b"host::\0");
            for b in stls_copy {
                let _ = sock.write_all(&[b]);
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        assert!(probe_tls("127.0.0.1", port, Duration::from_secs(1)));
        jh.join().unwrap();

        let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let p2 = l2.local_addr().unwrap().port();
        let j2 = std::thread::spawn(move || {
            let (mut sock, _) = l2.accept().unwrap();
            let mut req = [0u8; 31];
            let _ = sock.read_exact(&mut req);
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
        });
        assert!(!probe_tls("127.0.0.1", p2, Duration::from_millis(300)));
        j2.join().unwrap();
    }

    #[test]
    fn find_port_respects_candidates_and_cancellation() {
        let stop = Arc::new(AtomicBool::new(false));
        let found = find_port_with_probe(
            "100.64.0.5",
            &[31000],
            [40000, 40005],
            &stop,
            None,
            &|_, p| p == 31000,
            2,
        );
        assert_eq!(found, Some(31000));

        let found2 = find_port_with_probe(
            "100.64.0.5",
            &[40001],
            [40000, 40005],
            &stop,
            None,
            &|_, p| p == 40004,
            2,
        );
        assert_eq!(found2, Some(40004));

        let stop2 = Arc::new(AtomicBool::new(true));
        assert!(find_port_with_probe(
            "100.64.0.5",
            &[],
            [40000, 40050],
            &stop2,
            None,
            &|_, _| true,
            2,
        )
        .is_none());
    }
}
