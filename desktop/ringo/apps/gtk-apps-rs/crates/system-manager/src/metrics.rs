//! Hardware & local Strata metrics matching `metrics.py`.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

#[derive(Debug, Clone, Default)]
pub struct CpuMetrics {
    pub usage: Option<f64>,
    pub temperature: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryMetrics {
    pub total: Option<u64>,
    pub used: Option<u64>,
    pub available: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct StorageMetrics {
    pub mount: String,
    pub device: String,
    pub filesystem: String,
    pub used: Option<u64>,
    pub total: Option<u64>,
    pub available: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct GpuMetrics {
    pub name: String,
    pub pci: String,
    pub driver: Option<String>,
    pub usage: Option<f64>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub temperature: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmMetrics {
    pub status: String,
    pub model: Option<String>,
    pub input_tps: Option<f64>,
    pub output_tps: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct SystemSample {
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub storage: Vec<StorageMetrics>,
    pub gpus: Vec<GpuMetrics>,
    pub llm: LlmMetrics,
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn read_u64(path: &Path) -> Option<u64> {
    read_text(path).parse().ok()
}

fn read_temperature(chip: &Path, label: &str) -> Option<f64> {
    let entries = fs::read_dir(chip).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !(name.starts_with("temp") && name.ends_with("_label")) {
            continue;
        }
        if read_text(&p) == label {
            let input_name = name.replacen("_label", "_input", 1);
            if let Some(raw) = read_u64(&p.with_file_name(input_name)) {
                return Some(raw as f64 / 1000.0);
            }
        }
    }
    None
}

pub fn processor_name() -> String {
    if let Ok(text) = fs::read_to_string("/proc/cpuinfo") {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim() == "model name" {
                    let s = v.trim();
                    return s.strip_suffix(" Processor").unwrap_or(s).to_string();
                }
            }
        }
    }
    "プロセッサ".to_string()
}

pub fn read_graphics(pci_dir: &Path) -> Vec<GpuMetrics> {
    let mut cards = Vec::new();
    let Ok(rd) = fs::read_dir(pci_dir) else {
        return cards;
    };
    let mut devices: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    devices.sort();

    for device in devices {
        if !read_text(&device.join("class")).starts_with("0x03") {
            continue;
        }
        let pci_name = device
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let sv = read_text(&device.join("subsystem_vendor"));
        let sd = read_text(&device.join("subsystem_device"));
        let name = match (sv.as_str(), sd.as_str()) {
            ("0x1043", "0x060d") => "ASUS Radeon RX 7800 XT".to_string(),
            ("0x1849", "0x5324") => "ASRock Radeon RX 7800 XT".to_string(),
            _ => format!("GPU {pci_name}"),
        };
        let driver = fs::read_link(device.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));

        let mut card = GpuMetrics {
            name,
            pci: pci_name,
            driver: driver.clone(),
            usage: None,
            vram_used: None,
            vram_total: None,
            temperature: None,
        };
        if driver.as_deref() == Some("amdgpu") {
            let chip = fs::read_dir(device.join("hwmon"))
                .ok()
                .and_then(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("hwmon")))
                });
            card.usage = read_u64(&device.join("gpu_busy_percent")).map(|v| v as f64);
            card.vram_used = read_u64(&device.join("mem_info_vram_used"));
            card.vram_total = read_u64(&device.join("mem_info_vram_total"));
            card.temperature = chip.as_deref().and_then(|c| read_temperature(c, "edge"));
        }
        cards.push(card);
    }
    cards
}

pub fn cpu_times(stat_path: &Path) -> Option<(u64, u64)> {
    let text = fs::read_to_string(stat_path).ok()?;
    let first = text.lines().next()?;
    let mut parts = first.split_whitespace();
    let name = parts.next()?;
    if name != "cpu" {
        return None;
    }
    let fields: Vec<u64> = parts.take(8).filter_map(|p| p.parse().ok()).collect();
    if fields.len() < 4 {
        return None;
    }
    let total: u64 = fields.iter().sum();
    let idle = fields[3] + fields.get(4).copied().unwrap_or(0);
    Some((total, idle))
}

pub fn read_memory(meminfo: &Path) -> MemoryMetrics {
    let mut total = None;
    let mut available = None;
    for line in read_text(meminfo).lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 3 && parts[2] == "kB" {
            if let Ok(kb) = parts[1].parse::<u64>() {
                let bytes = kb.saturating_mul(1024);
                match parts[0] {
                    "MemTotal:" => total = Some(bytes),
                    "MemAvailable:" => available = Some(bytes),
                    _ => {}
                }
            }
        }
    }
    let used = match (total, available) {
        (Some(t), Some(a)) if a <= t => Some(t - a),
        _ => None,
    };
    MemoryMetrics {
        total,
        used,
        available,
    }
}

fn unescape_mount_field(field: &str) -> String {
    static OCTAL_RE: OnceLock<Regex> = OnceLock::new();
    let re = OCTAL_RE.get_or_init(|| Regex::new(r"\\([0-7]{3})").unwrap());
    re.replace_all(field, |caps: &regex::Captures<'_>| {
        let code = u8::from_str_radix(&caps[1], 8).unwrap_or(b'?');
        (code as char).to_string()
    })
    .into_owned()
}

#[derive(Debug, Clone)]
pub struct FsStats {
    pub bsize: u64,
    pub frsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
}

fn os_stat_mount(mount: &str, expected_dev: &str) -> Option<FsStats> {
    let c_path = CString::new(Path::new(mount).as_os_str().as_bytes()).ok()?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return None;
    }
    let res = (|| {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return None;
        }
        let dev_str = format!("{}:{}", libc::major(st.st_dev), libc::minor(st.st_dev));
        if dev_str != expected_dev {
            return None;
        }
        let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatvfs(fd, &mut vfs) } != 0 {
            return None;
        }
        Some(FsStats {
            bsize: vfs.f_bsize,
            frsize: vfs.f_frsize,
            blocks: vfs.f_blocks,
            bfree: vfs.f_bfree,
            bavail: vfs.f_bavail,
        })
    })();
    unsafe {
        libc::close(fd);
    }
    res
}

pub fn local_storage(mountinfo: &Path, sys_path: &Path) -> Vec<StorageMetrics> {
    local_storage_with(mountinfo, sys_path, &os_stat_mount)
}

pub fn local_storage_with(
    mountinfo: &Path,
    sys_path: &Path,
    stat_fn: &dyn Fn(&str, &str) -> Option<FsStats>,
) -> Vec<StorageMetrics> {
    #[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
    struct Priority {
        not_root_mount: bool,
        not_root_tree: bool,
        mount_len: usize,
        mount: String,
    }
    struct Selected {
        priority: Priority,
        number: String,
        mount: String,
        device: String,
        fs_type: String,
    }

    let mut filesystems: BTreeMap<(String, String), Selected> = BTreeMap::new();
    for line in read_text(mountinfo).lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = before.split_whitespace().collect();
        let info: Vec<&str> = after.split_whitespace().collect();
        if fields.len() < 6 || info.len() < 2 {
            continue;
        }
        let number = fields[2].to_string();
        let root = fields[3].to_string();
        let raw_mount = fields[4];
        let fs_type = info[0].to_string();
        let device = unescape_mount_field(info[1]);
        if !device.starts_with("/dev/") || device.starts_with("/dev/loop") {
            continue;
        }
        let identity = if fs_type == "btrfs" || fs_type == "fuseblk" {
            let resolved = fs::canonicalize(&device)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| device.clone());
            (fs_type.clone(), resolved)
        } else if sys_path.join("dev/block").join(&number).exists() {
            (fs_type.clone(), number.clone())
        } else {
            continue;
        };
        let mount = unescape_mount_field(raw_mount);
        let priority = Priority {
            not_root_mount: mount != "/",
            not_root_tree: root != "/",
            mount_len: mount.len(),
            mount: mount.clone(),
        };
        let replace = match filesystems.get(&identity) {
            None => true,
            Some(prev) => priority < prev.priority,
        };
        if replace {
            filesystems.insert(
                identity,
                Selected {
                    priority,
                    number,
                    mount,
                    device,
                    fs_type,
                },
            );
        }
    }

    let mut items: Vec<Selected> = filesystems.into_values().collect();
    items.sort_by(|a, b| a.mount.cmp(&b.mount));

    items
        .into_iter()
        .map(|s| {
            let mut row = StorageMetrics {
                mount: s.mount.clone(),
                device: s.device,
                filesystem: s.fs_type,
                used: None,
                total: None,
                available: None,
            };
            if let Some(st) = stat_fn(&s.mount, &s.number) {
                let unit = if st.frsize > 0 { st.frsize } else { st.bsize };
                if let Some(total) = st.blocks.checked_mul(unit) {
                    let used = st.blocks.saturating_sub(st.bfree).saturating_mul(unit);
                    let available = st.bavail.saturating_mul(unit);
                    row.total = Some(total);
                    row.used = Some(used);
                    row.available = Some(available);
                }
            }
            row
        })
        .collect()
}

fn rate_val(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if v.is_boolean() {
        return None;
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 {
        Some(f)
    } else {
        None
    }
}

fn empty_llm(status: &str) -> LlmMetrics {
    LlmMetrics {
        status: status.to_string(),
        model: None,
        input_tps: None,
        output_tps: None,
    }
}

pub fn strata_metrics(data: &Value) -> LlmMetrics {
    let Some(obj) = data.as_object() else {
        return empty_llm("Strata の応答形式を確認してください");
    };
    let Some(live) = obj.get("live").and_then(Value::as_object) else {
        return empty_llm("Strata の応答形式を確認してください");
    };
    let state = live.get("state").and_then(Value::as_str).unwrap_or("");
    let status = match state {
        "reading" => "入力処理中",
        "generating" => "生成中",
        "idle" => "待機中",
        "unloaded" => "モデル未ロード",
        _ => "状態不明",
    };
    let mut llm = empty_llm(status);
    llm.model = obj
        .get("engine")
        .and_then(|e| e.get("model"))
        .and_then(Value::as_str)
        .map(|s| s.to_string());

    if matches!(state, "reading" | "generating") {
        llm.input_tps = rate_val(live.get("prefill_tok_s_mean"));
        if state == "generating" {
            llm.output_tps = rate_val(live.get("tok_s"));
        }
    } else if state == "idle" {
        if let Some(prev) = obj
            .get("requests")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_object)
        {
            let mut read = rate_val(prev.get("prompt_read"));
            if read.is_none() {
                if let (Some(prompt), Some(cached)) =
                    (rate_val(prev.get("prompt_tokens")), rate_val(prev.get("reused")))
                {
                    if prompt >= cached {
                        read = Some(prompt - cached);
                    }
                }
            }
            let prompt_ms = rate_val(prev.get("prompt_ms"));
            if let (Some(r), Some(ms)) = (read, prompt_ms) {
                if r > 0.0 && ms > 0.0 {
                    llm.input_tps = Some(r * 1000.0 / ms);
                }
            }
            llm.output_tps = rate_val(prev.get("decode_tok_s"));
            if llm.input_tps.is_some() || llm.output_tps.is_some() {
                llm.status = "待機中 · 直近のリクエスト".to_string();
            }
        }
    }
    llm
}

fn parse_loopback_http(raw_url: &str) -> Option<(String, u16)> {
    let rest = raw_url.strip_prefix("http://")?;
    let authority = rest.split('/').next()?.split('?').next()?;
    if authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(after_l) = authority.strip_prefix('[') {
        let (h, rem) = after_l.split_once(']')?;
        let port = if let Some(p_str) = rem.strip_prefix(':') {
            p_str.parse::<u16>().ok()?
        } else if rem.is_empty() {
            80
        } else {
            return None;
        };
        (h, port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        (h, p_str.parse::<u16>().ok()?)
    } else {
        (authority, 80)
    };
    match host {
        "127.0.0.1" | "localhost" => Some(("127.0.0.1".to_string(), port)),
        "::1" => Some(("::1".to_string(), port)),
        _ => None,
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(glib::home_dir);
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn decode_chunked(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let pos = body.windows(2).position(|w| w == b"\r\n")?;
        let line = std::str::from_utf8(&body[..pos]).ok()?;
        let hex = line.split(';').next()?.trim();
        let len = usize::from_str_radix(hex, 16).ok()?;
        body = &body[pos + 2..];
        if len == 0 {
            return Some(out);
        }
        if body.len() < len + 2 {
            return None;
        }
        out.extend_from_slice(&body[..len]);
        body = &body[len + 2..];
    }
}

pub fn read_strata() -> LlmMetrics {
    let base = std::env::var("STRATA_BASE_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    let Some((host, port)) = parse_loopback_http(&base) else {
        return empty_llm("ローカルの Strata 接続先を確認してください");
    };
    let addr: SocketAddr = if host == "::1" {
        format!("[::1]:{port}").parse().unwrap()
    } else {
        format!("127.0.0.1:{port}").parse().unwrap()
    };

    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(700)) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            return empty_llm("Strata は停止中");
        }
        Err(_) => return empty_llm("Strata の計測値を取得できません"),
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(700)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(700)));

    let key_path = std::env::var("STRATA_KEY_FILE").unwrap_or_else(|_| "~/.config/strata/opencode.key".into());
    let key = read_text(&expand_tilde(&key_path));
    let mut req = format!(
        "GET /metrics HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n"
    );
    if !key.is_empty() {
        req.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    req.push_str("\r\n");

    if stream.write_all(req.as_bytes()).is_err() {
        return empty_llm("Strata の計測値を取得できません");
    }

    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    while raw.len() < 1024 * 1024 {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }

    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return empty_llm("Strata の計測値を取得できません");
    };
    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
    let status_code = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if matches!(status_code, 401 | 403) {
        return empty_llm("Strata の認証を確認してください");
    }
    if status_code != 200 {
        return empty_llm("Strata の計測値を取得できません");
    }

    let chunked = hdr_str
        .lines()
        .any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
    let body_raw = &raw[hdr_end + 4..];
    let body = if chunked {
        let Some(d) = decode_chunked(body_raw) else {
            return empty_llm("Strata の計測値を取得できません");
        };
        d
    } else {
        body_raw.to_vec()
    };

    match serde_json::from_slice::<Value>(&body) {
        Ok(val) => strata_metrics(&val),
        Err(_) => empty_llm("Strata の計測値を取得できません"),
    }
}

pub struct Monitor {
    pub stat_path: PathBuf,
    pub sys_path: PathBuf,
    previous: Option<(u64, u64)>,
    storage: Vec<StorageMetrics>,
    next_storage_refresh: Option<Instant>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self::new(PathBuf::from("/proc/stat"), PathBuf::from("/sys"))
    }
}

impl Monitor {
    pub fn new(stat_path: PathBuf, sys_path: PathBuf) -> Self {
        Self {
            stat_path,
            sys_path,
            previous: None,
            storage: Vec::new(),
            next_storage_refresh: None,
        }
    }

    pub fn sample(&mut self) -> SystemSample {
        self.sample_with(&read_strata)
    }

    pub fn sample_with(&mut self, llm_reader: &dyn Fn() -> LlmMetrics) -> SystemSample {
        let now = Instant::now();
        if self.next_storage_refresh.is_none_or(|d| now >= d) {
            let parent = self.stat_path.parent().unwrap_or_else(|| Path::new("/proc"));
            self.storage = local_storage(&parent.join("self/mountinfo"), &self.sys_path);
            self.next_storage_refresh = Some(now + Duration::from_secs(5));
        }

        let current = cpu_times(&self.stat_path);
        let usage = match (current, self.previous) {
            (Some((c_tot, c_idle)), Some((p_tot, p_idle))) => {
                let elapsed = c_tot.saturating_sub(p_tot);
                let idle = c_idle.saturating_sub(p_idle);
                if elapsed > 0 && c_tot >= p_tot && c_idle >= p_idle && idle <= elapsed {
                    Some(100.0 * (elapsed - idle) as f64 / elapsed as f64)
                } else {
                    None
                }
            }
            _ => None,
        };
        self.previous = current;

        let cpu_chip = fs::read_dir(self.sys_path.join("class/hwmon"))
            .ok()
            .and_then(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .find(|p| {
                        p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("hwmon"))
                            && read_text(&p.join("name")) == "k10temp"
                    })
            });

        let proc_parent = self.stat_path.parent().unwrap_or_else(|| Path::new("/proc"));
        SystemSample {
            cpu: CpuMetrics {
                usage,
                temperature: cpu_chip.as_deref().and_then(|c| read_temperature(c, "Tctl")),
            },
            memory: read_memory(&proc_parent.join("meminfo")),
            storage: self.storage.clone(),
            gpus: read_graphics(&self.sys_path.join("bus/pci/devices")),
            llm: llm_reader(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("sysmon-metrics-{}-{n}", std::process::id()));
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
    fn memory_uses_available_including_reclaimable_cache() {
        let tmp = TempDir::new();
        let info = tmp.0.join("meminfo");
        fs::write(&info, "MemTotal: 100 kB\nMemFree: 10 kB\nMemAvailable: 40 kB\n").unwrap();
        assert_eq!(
            read_memory(&info),
            MemoryMetrics {
                total: Some(102400),
                available: Some(40960),
                used: Some(61440),
            }
        );
        fs::write(&info, "MemTotal: 100 kB\n").unwrap();
        assert_eq!(read_memory(&info).used, None);
    }

    #[test]
    fn space_skips_cloud_and_bind_alias_before_query() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new();
        let root = &tmp.0;
        let volume = root.join("local storage");
        fs::create_dir_all(&volume).unwrap();
        let dev = fs::metadata(&volume).unwrap().dev();
        let number = format!("{}:{}", libc::major(dev), libc::minor(dev));
        let blocks = root.join("dev/block");
        fs::create_dir_all(&blocks).unwrap();
        fs::write(blocks.join(&number), b"").unwrap();
        let mountinfo = root.join("mountinfo");
        let target = volume.to_string_lossy().replace(' ', r"\040");
        fs::write(
            &mountinfo,
            format!(
                "1 0 {number} /bind /other/bind rw - ext4 /dev/md127 rw\n\
                 2 0 {number} / {target} rw - ext4 /dev/md127 rw\n\
                 3 0 0:99 / /cloud rw - fuse.rclone drive: rw\n\
                 4 0 0:55 / /net rw - nfs nas:/remote rw\n\
                 5 0 0:12 / /auto rw - autofs systemd-1 rw\n"
            ),
        )
        .unwrap();

        let queried: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let counts = FsStats {
            bsize: 4096,
            frsize: 1024,
            blocks: 1000,
            bfree: 400,
            bavail: 350,
        };
        let rows = local_storage_with(&mountinfo, root, &|m, _n| {
            queried.borrow_mut().push(m.to_string());
            Some(counts.clone())
        });
        assert_eq!(queried.into_inner(), vec![volume.to_string_lossy().into_owned()]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].device, "/dev/md127");
        assert_eq!((rows[0].total, rows[0].used, rows[0].available), (Some(1024000), Some(614400), Some(358400)));
    }

    #[test]
    fn btrfs_subvolumes_share_one_capacity() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new();
        let root = &tmp.0;
        let volume = root.join("base");
        fs::create_dir_all(&volume).unwrap();
        let dev = fs::metadata(&volume).unwrap().dev();
        let number = format!("{}:{}", libc::major(dev), libc::minor(dev));
        let mountinfo = root.join("mountinfo");
        let vol_s = volume.to_string_lossy();
        fs::write(
            &mountinfo,
            format!(
                "1 0 {number} /@ {vol_s} rw - btrfs /dev/nvme0n1p2 rw\n\
                 2 0 0:99 /@home {vol_s}/home rw - btrfs /dev/nvme0n1p2 rw\n"
            ),
        )
        .unwrap();
        let rows = local_storage(&mountinfo, root);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].mount, vol_s.as_ref());
        assert!(rows[0].total.unwrap_or(0) > 0);
    }

    #[test]
    fn cpu_delta_does_not_count_guest_twice() {
        let tmp = TempDir::new();
        let stat = tmp.0.join("stat");
        fs::write(&stat, "cpu  100 0 0 100 0 0 0 0 25 0\n").unwrap();
        let mut monitor = Monitor::new(stat.clone(), tmp.0.clone());
        let stub_llm = || empty_llm("待機中");
        assert_eq!(monitor.sample_with(&stub_llm).cpu.usage, None);
        fs::write(&stat, "cpu  150 0 0 150 0 0 0 0 50 0\n").unwrap();
        assert_eq!(monitor.sample_with(&stub_llm).cpu.usage, Some(50.0));
        assert_eq!(monitor.sample_with(&stub_llm).cpu.usage, None);
    }

    #[test]
    fn gpu_identity_survives_rebinding_to_vfio() {
        let tmp = TempDir::new();
        let gpu = tmp.0.join("0000:0b:00.0");
        let chip = gpu.join("hwmon/hwmon9");
        fs::create_dir_all(&chip).unwrap();
        fs::write(chip.join("temp1_input"), "38000").unwrap();
        fs::write(chip.join("temp1_label"), "edge").unwrap();
        for (name, val) in [
            ("class", "0x030000"),
            ("subsystem_vendor", "0x1849"),
            ("subsystem_device", "0x5324"),
            ("gpu_busy_percent", "0"),
            ("mem_info_vram_total", "17163091968"),
            ("mem_info_vram_used", "1024"),
        ] {
            fs::write(gpu.join(name), val).unwrap();
        }
        let driver = gpu.join("driver");
        symlink("drivers/amdgpu", &driver).unwrap();
        let host = &read_graphics(&tmp.0)[0];
        assert_eq!(host.temperature, Some(38.0));
        assert_eq!(host.usage, Some(0.0));
        assert_eq!(host.vram_used, Some(1024));
        assert_eq!(host.vram_total, Some(17163091968));

        fs::remove_file(&driver).unwrap();
        symlink("drivers/vfio-pci", &driver).unwrap();
        let guest = &read_graphics(&tmp.0)[0];
        assert_eq!((&guest.name, &guest.pci), (&host.name, &host.pci));
        assert_eq!(guest.driver.as_deref(), Some("vfio-pci"));
        assert_eq!(guest.temperature, None);
        assert_eq!(guest.usage, None);
        assert_eq!(guest.vram_used, None);
        assert_eq!(guest.vram_total, None);
    }

    #[test]
    fn strata_live_measurements_and_unavailable() {
        let snap = |state: &str, prefill: Option<f64>, tok: Option<f64>| {
            strata_metrics(&json!({
                "engine": {"model": "local-model"},
                "live": {"state": state, "prefill_tok_s_mean": prefill, "tok_s": tok},
                "requests": [{"prompt_tokens": 5000, "reused": 4950, "prompt_ms": 100, "decode_tok_s": 44.5}],
            }))
        };
        let reading = snap("reading", Some(220.0), Some(0.0));
        assert_eq!(reading.input_tps, Some(220.0));
        assert_eq!(reading.output_tps, None);
        let generating = snap("generating", Some(220.0), Some(50.0));
        assert_eq!(generating.output_tps, Some(50.0));
        assert_eq!(generating.model.as_deref(), Some("local-model"));
        let idle = snap("idle", Some(999.0), None);
        assert!(idle.status.contains("直近"));
        assert_eq!((idle.input_tps, idle.output_tps), (Some(500.0), Some(44.5)));

        for st in ["reading", "generating", "unloaded"] {
            let res = snap(st, None, None);
            assert_eq!(res.input_tps, None);
            assert_eq!(res.output_tps, None);
        }
    }
}
