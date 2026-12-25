//! Pure-Rust htop-equivalent data collection, filtering, sorting, tree builder,
//! process inspector, and process control actions (zero GTK dependencies).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3_600;
    let mins = (rem % 3_600) / 60;
    let s = rem % 60;
    if days > 0 {
        format!("{days}日 {hours:02}:{mins:02}:{s:02}")
    } else {
        format!("{hours:02}:{mins:02}:{s:02}")
    }
}

pub fn format_cpu_time(ticks: u64, clk_tck: u64) -> String {
    let tck = clk_tck.max(1);
    let total_cs = ticks.saturating_mul(100) / tck;
    let cs = total_cs % 100;
    let total_s = total_cs / 100;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{h}h{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}.{cs:02}")
    }
}

pub fn format_bytes_compact(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2}T", b / TIB)
    } else if b >= GIB {
        if b >= 10.0 * GIB {
            format!("{:.1}G", b / GIB)
        } else {
            format!("{:.2}G", b / GIB)
        }
    } else if b >= MIB {
        if b >= 100.0 * MIB {
            format!("{:.0}M", b / MIB)
        } else {
            format!("{:.1}M", b / MIB)
        }
    } else if b >= KIB {
        format!("{:.0}K", b / KIB)
    } else {
        format!("{bytes}B")
    }
}

pub fn state_description(state: char) -> &'static str {
    match state {
        'R' => "実行中 (Running)",
        'S' => "待機中 (Sleeping)",
        'D' => "I/O 待機 (Uninterruptible)",
        'Z' => "ゾンビ (Zombie)",
        'T' => "停止中 (Stopped)",
        't' => "デバッグ停止 (Tracing)",
        'I' => "アイドル (Idle kernel)",
        'W' => "ページング (Paging)",
        'X' | 'x' => "終了済み (Dead)",
        _ => "不明",
    }
}

pub fn sanitize_text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && c != ' ' {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

// ---------------------------------------------------------------------------
// Per-core CPU breakdown
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuCoreTimes {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuCoreTimes {
    pub fn total(&self) -> u64 {
        self.user
            .saturating_add(self.nice)
            .saturating_add(self.system)
            .saturating_add(self.idle)
            .saturating_add(self.iowait)
            .saturating_add(self.irq)
            .saturating_add(self.softirq)
            .saturating_add(self.steal)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuCoreUsage {
    /// `None` for aggregate `cpu`, `Some(idx)` for logical core `cpu{idx}`.
    pub id: Option<usize>,
    pub user_pct: f64,
    pub nice_pct: f64,
    pub system_pct: f64,
    pub iowait_pct: f64,
    /// Combined irq + softirq + steal.
    pub irq_pct: f64,
    /// Active non-idle, non-iowait percentage.
    pub active_pct: f64,
    pub freq_mhz: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct CpuBreakdown {
    pub aggregate: CpuCoreUsage,
    pub cores: Vec<CpuCoreUsage>,
}

/// Parse `/proc/stat` keeping ONLY the first 8 fields so `guest`/`guest_nice`
/// (already included in `user`/`nice`) are never double-counted.
pub fn parse_proc_stat_times(text: &str) -> (Option<CpuCoreTimes>, Vec<(usize, CpuCoreTimes)>) {
    let mut aggregate = None;
    let mut cores = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(label) = parts.next() else {
            continue;
        };
        if !label.starts_with("cpu") {
            continue;
        }
        let nums: Vec<u64> = parts.take(8).filter_map(|p| p.parse().ok()).collect();
        if nums.len() < 4 {
            continue;
        }
        let times = CpuCoreTimes {
            user: nums[0],
            nice: nums[1],
            system: nums[2],
            idle: nums[3],
            iowait: nums.get(4).copied().unwrap_or(0),
            irq: nums.get(5).copied().unwrap_or(0),
            softirq: nums.get(6).copied().unwrap_or(0),
            steal: nums.get(7).copied().unwrap_or(0),
        };
        if label == "cpu" {
            aggregate = Some(times);
        } else if let Ok(idx) = label[3..].parse::<usize>() {
            cores.push((idx, times));
        }
    }
    cores.sort_by_key(|(idx, _)| *idx);
    (aggregate, cores)
}

fn compute_core_usage(
    id: Option<usize>,
    cur: CpuCoreTimes,
    prev: Option<CpuCoreTimes>,
    freq_mhz: Option<u32>,
) -> CpuCoreUsage {
    let Some(p) = prev else {
        return CpuCoreUsage {
            id,
            freq_mhz,
            ..Default::default()
        };
    };
    let d_user = cur.user.saturating_sub(p.user);
    let d_nice = cur.nice.saturating_sub(p.nice);
    let d_sys = cur.system.saturating_sub(p.system);
    let d_idle = cur.idle.saturating_sub(p.idle);
    let d_iowait = cur.iowait.saturating_sub(p.iowait);
    let d_irq = cur
        .irq
        .saturating_sub(p.irq)
        .saturating_add(cur.softirq.saturating_sub(p.softirq))
        .saturating_add(cur.steal.saturating_sub(p.steal));
    let d_total = d_user
        .saturating_add(d_nice)
        .saturating_add(d_sys)
        .saturating_add(d_idle)
        .saturating_add(d_iowait)
        .saturating_add(d_irq);
    if d_total == 0 {
        return CpuCoreUsage {
            id,
            freq_mhz,
            ..Default::default()
        };
    }
    let scale = 100.0 / (d_total as f64);
    let user_pct = (d_user as f64 * scale).clamp(0.0, 100.0);
    let nice_pct = (d_nice as f64 * scale).clamp(0.0, 100.0);
    let system_pct = (d_sys as f64 * scale).clamp(0.0, 100.0);
    let iowait_pct = (d_iowait as f64 * scale).clamp(0.0, 100.0);
    let irq_pct = (d_irq as f64 * scale).clamp(0.0, 100.0);
    let active_pct = (d_total.saturating_sub(d_idle).saturating_sub(d_iowait) as f64 * scale)
        .clamp(0.0, 100.0);
    CpuCoreUsage {
        id,
        user_pct,
        nice_pct,
        system_pct,
        iowait_pct,
        irq_pct,
        active_pct,
        freq_mhz,
    }
}

fn read_core_frequencies(proc_dir: &Path, sys_dir: &Path, core_ids: &[usize]) -> HashMap<usize, u32> {
    let mut out = HashMap::new();
    for &id in core_ids {
        let cpufreq = sys_dir
            .join("devices/system/cpu")
            .join(format!("cpu{id}"))
            .join("cpufreq/scaling_cur_freq");
        if let Ok(raw) = fs::read_to_string(cpufreq) {
            if let Ok(khz) = raw.trim().parse::<u64>() {
                if khz > 0 {
                    out.insert(id, (khz / 1000) as u32);
                }
            }
        }
    }
    if out.len() < core_ids.len() {
        if let Ok(text) = fs::read_to_string(proc_dir.join("cpuinfo")) {
            let mut cur_id: Option<usize> = None;
            let mut seq_idx: usize = 0;
            for line in text.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim();
                    let val = v.trim();
                    if key == "processor" {
                        cur_id = val.parse::<usize>().ok();
                    } else if key == "cpu MHz" {
                        if let Ok(mhz) = val.parse::<f64>() {
                            if mhz.is_finite() && mhz > 0.0 {
                                let id = cur_id.unwrap_or(seq_idx);
                                out.entry(id).or_insert(mhz.round() as u32);
                                seq_idx += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Detailed Memory & Swap breakdown
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetailedMemory {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    /// Headline used bytes = `total - available`.
    pub used: u64,
    /// htop bar segment: non-reclaimable/anonymous used memory.
    pub anon_used: u64,
    pub buffers: u64,
    pub shared: u64,
    pub cache: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub swap_cached: u64,
}

pub fn parse_detailed_memory(text: &str) -> DetailedMemory {
    let mut total = 0u64;
    let mut free = 0u64;
    let mut available: Option<u64> = None;
    let mut buffers = 0u64;
    let mut cached = 0u64;
    let mut sreclaimable = 0u64;
    let mut shmem = 0u64;
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;
    let mut swap_cached = 0u64;

    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(val_str)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(kb) = val_str.parse::<u64>() else {
            continue;
        };
        let bytes = kb.saturating_mul(1024);
        match key {
            "MemTotal:" => total = bytes,
            "MemFree:" => free = bytes,
            "MemAvailable:" => available = Some(bytes),
            "Buffers:" => buffers = bytes,
            "Cached:" => cached = bytes,
            "SReclaimable:" => sreclaimable = bytes,
            "Shmem:" => shmem = bytes,
            "SwapTotal:" => swap_total = bytes,
            "SwapFree:" => swap_free = bytes,
            "SwapCached:" => swap_cached = bytes,
            _ => {}
        }
    }

    let avail = available.unwrap_or(free.saturating_add(buffers).saturating_add(cached));
    let used = total.saturating_sub(avail);
    let total_cache = cached.saturating_add(sreclaimable);
    let anon_used = total.saturating_sub(free.saturating_add(buffers).saturating_add(total_cache));
    let cache = total_cache.saturating_sub(shmem);
    let swap_used = swap_total.saturating_sub(swap_free);

    DetailedMemory {
        total,
        free,
        available: avail,
        used,
        anon_used,
        buffers,
        shared: shmem,
        cache,
        swap_total,
        swap_used,
        swap_cached,
    }
}

// ---------------------------------------------------------------------------
// System summary (/proc/loadavg, /proc/uptime)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemSummary {
    pub load_1: f64,
    pub load_5: f64,
    pub load_15: f64,
    pub running_entities: u64,
    pub total_entities: u64,
    pub uptime_secs: u64,
    pub total_processes: usize,
    pub user_threads: usize,
    pub kernel_threads: usize,
    pub running_processes: usize,
}

pub fn parse_loadavg(text: &str) -> (f64, f64, f64, u64, u64) {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let l1 = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let l5 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let l15 = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let (running, total) = parts
        .get(3)
        .and_then(|s| s.split_once('/'))
        .map(|(r, t)| (r.parse().unwrap_or(0), t.parse().unwrap_or(0)))
        .unwrap_or((0, 0));
    (l1, l5, l15, running, total)
}

pub fn parse_uptime(text: &str) -> u64 {
    text.split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.floor() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Process collection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct ProcessInfo {
    pub pid: i32,
    pub tgid: i32,
    pub is_thread: bool,
    pub is_kernel: bool,
    pub ppid: i32,
    pub pgrp: i32,
    pub session: i32,
    pub uid: u32,
    pub user: String,
    pub comm: String,
    pub cmdline: String,
    pub state: char,
    pub priority: i64,
    pub nice: i64,
    pub num_threads: u64,
    pub vsize_bytes: u64,
    pub rss_bytes: u64,
    pub shr_bytes: u64,
    pub swap_bytes: u64,
    pub utime_ticks: u64,
    pub stime_ticks: u64,
    pub time_ticks: u64,
    pub starttime: u64,
    pub minflt: u64,
    pub majflt: u64,
    pub processor: i32,
    pub cpu_percent: f64,
    pub mem_percent: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProcStat {
    pub pid: i32,
    pub comm: String,
    pub state: char,
    pub ppid: i32,
    pub pgrp: i32,
    pub session: i32,
    pub minflt: u64,
    pub majflt: u64,
    pub utime: u64,
    pub stime: u64,
    pub priority: i64,
    pub nice: i64,
    pub num_threads: u64,
    pub starttime: u64,
    pub vsize: u64,
    pub rss_pages: u64,
    pub processor: i32,
}

/// Safely parse `/proc/[pid]/stat` locating the first `(` and LAST `)` so
/// process names containing spaces or nested parentheses never break parsing.
pub fn parse_proc_stat(text: &str) -> Option<ParsedProcStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid = text[..open].trim().parse::<i32>().ok()?;
    let comm = sanitize_text(&text[open + 1..close]);
    let after = text[close + 1..].trim();
    let f: Vec<&str> = after.split_whitespace().collect();
    // After `)`, index 0 is field 3 (state).
    // Index 1=ppid(4), 2=pgrp(5), 3=session(6), 7=minflt(10), 9=majflt(12),
    // 11=utime(14), 12=stime(15), 15=priority(18), 16=nice(19),
    // 17=num_threads(20), 19=starttime(22), 20=vsize(23), 21=rss(24),
    // 36=processor(39)
    if f.len() < 22 {
        return None;
    }
    let state = f[0].chars().next().unwrap_or('?');
    let ppid = f[1].parse::<i32>().unwrap_or(0);
    let pgrp = f[2].parse::<i32>().unwrap_or(0);
    let session = f[3].parse::<i32>().unwrap_or(0);
    let minflt = f[7].parse::<u64>().unwrap_or(0);
    let majflt = f[9].parse::<u64>().unwrap_or(0);
    let utime = f[11].parse::<u64>().unwrap_or(0);
    let stime = f[12].parse::<u64>().unwrap_or(0);
    let priority = f[15].parse::<i64>().unwrap_or(0);
    let nice = f[16].parse::<i64>().unwrap_or(0);
    let num_threads = f[17].parse::<u64>().unwrap_or(1);
    let starttime = f[19].parse::<u64>().unwrap_or(0);
    let vsize = f[20].parse::<u64>().unwrap_or(0);
    let rss_pages = f[21].parse::<i64>().unwrap_or(0).max(0) as u64;
    let processor = f
        .get(36)
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(-1);

    Some(ParsedProcStat {
        pid,
        comm,
        state,
        ppid,
        pgrp,
        session,
        minflt,
        majflt,
        utime,
        stime,
        priority,
        nice,
        num_threads,
        starttime,
        vsize,
        rss_pages,
        processor,
    })
}

fn parse_proc_status_uid_swap(text: &str) -> (u32, u64) {
    let mut uid = 0u32;
    let mut swap = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            if let Some(real_uid) = rest.split_whitespace().next() {
                uid = real_uid.parse().unwrap_or(0);
            }
        } else if let Some(rest) = line.strip_prefix("VmSwap:") {
            if let Some(kb) = rest.split_whitespace().next() {
                swap = kb.parse::<u64>().unwrap_or(0).saturating_mul(1024);
            }
        }
    }
    (uid, swap)
}

fn parse_cmdline_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let joined = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    sanitize_text(&joined)
}

fn load_passwd_map(path: &Path) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    if let Ok(text) = fs::read_to_string(path) {
        for line in text.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split(':');
            if let (Some(name), Some(_pw), Some(uid_s)) = (parts.next(), parts.next(), parts.next())
            {
                if let Ok(uid) = uid_s.parse::<u32>() {
                    map.entry(uid).or_insert_with(|| name.to_string());
                }
            }
        }
    }
    map
}

#[derive(Debug, Clone)]
pub struct HtopSnapshot {
    pub cpu: CpuBreakdown,
    pub memory: DetailedMemory,
    pub summary: SystemSummary,
    pub processes: Vec<ProcessInfo>,
    pub clk_tck: u64,
    pub num_cpus: usize,
}

pub struct ProcessCollector {
    proc_dir: PathBuf,
    sys_dir: PathBuf,
    uid_map: HashMap<u32, String>,
    current_uid: u32,
    clk_tck: u64,
    page_size: u64,
    prev_agg_cpu: Option<CpuCoreTimes>,
    prev_core_cpu: HashMap<usize, CpuCoreTimes>,
    /// Keyed by `(pid_or_tid, starttime)` to prevent CPU spikes on PID reuse.
    prev_proc_ticks: HashMap<(i32, u64), u64>,
}

impl Default for ProcessCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessCollector {
    pub fn new() -> Self {
        Self::with_paths(PathBuf::from("/proc"), PathBuf::from("/sys"))
    }

    pub fn with_paths(proc_dir: PathBuf, sys_dir: PathBuf) -> Self {
        let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let clk_tck = if clk_tck > 0 { clk_tck as u64 } else { 100 };
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size = if page_size > 0 { page_size as u64 } else { 4096 };
        let current_uid = unsafe { libc::getuid() };
        Self {
            proc_dir,
            sys_dir,
            uid_map: load_passwd_map(Path::new("/etc/passwd")),
            current_uid,
            clk_tck,
            page_size,
            prev_agg_cpu: None,
            prev_core_cpu: HashMap::new(),
            prev_proc_ticks: HashMap::new(),
        }
    }

    pub fn current_uid(&self) -> u32 {
        self.current_uid
    }

    fn resolve_user(&self, uid: u32) -> String {
        self.uid_map
            .get(&uid)
            .cloned()
            .unwrap_or_else(|| uid.to_string())
    }

    pub fn sample(&mut self, include_user_threads: bool) -> HtopSnapshot {
        // 1. CPU breakdown
        let stat_text = fs::read_to_string(self.proc_dir.join("stat")).unwrap_or_default();
        let (agg_opt, core_times) = parse_proc_stat_times(&stat_text);
        let core_ids: Vec<usize> = core_times.iter().map(|(id, _)| *id).collect();
        let freqs = read_core_frequencies(&self.proc_dir, &self.sys_dir, &core_ids);

        let d_agg_total = match (agg_opt, self.prev_agg_cpu) {
            (Some(c), Some(p)) => c.total().saturating_sub(p.total()),
            _ => 0,
        };
        let aggregate = match agg_opt {
            Some(c) => {
                let avg_freq = if !freqs.is_empty() {
                    let sum: u64 = freqs.values().map(|&v| v as u64).sum();
                    Some((sum / freqs.len() as u64) as u32)
                } else {
                    None
                };
                compute_core_usage(None, c, self.prev_agg_cpu, avg_freq)
            }
            None => CpuCoreUsage::default(),
        };
        self.prev_agg_cpu = agg_opt;

        let mut cores = Vec::with_capacity(core_times.len());
        let mut next_core_map = HashMap::with_capacity(core_times.len());
        for (id, times) in core_times {
            let prev = self.prev_core_cpu.get(&id).copied();
            cores.push(compute_core_usage(
                Some(id),
                times,
                prev,
                freqs.get(&id).copied(),
            ));
            next_core_map.insert(id, times);
        }
        self.prev_core_cpu = next_core_map;
        let num_cpus = cores.len().max(1);

        // 2. Memory & swap
        let mem_text = fs::read_to_string(self.proc_dir.join("meminfo")).unwrap_or_default();
        let memory = parse_detailed_memory(&mem_text);

        // 3. Loadavg & uptime
        let load_text = fs::read_to_string(self.proc_dir.join("loadavg")).unwrap_or_default();
        let (load_1, load_5, load_15, running_entities, total_entities) =
            parse_loadavg(&load_text);
        let up_text = fs::read_to_string(self.proc_dir.join("uptime")).unwrap_or_default();
        let uptime_secs = parse_uptime(&up_text);

        // 4. Processes & optional user threads
        let mut processes = Vec::new();
        let mut next_proc_ticks = HashMap::new();
        let mut total_processes = 0usize;
        let mut user_threads = 0usize;
        let mut kernel_threads = 0usize;
        let mut running_processes = 0usize;

        if let Ok(rd) = fs::read_dir(&self.proc_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else {
                    continue;
                };
                if !s.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(pid) = s.parse::<i32>() else {
                    continue;
                };
                let pdir = entry.path();
                let Ok(stat_raw) = fs::read_to_string(pdir.join("stat")) else {
                    continue;
                };
                let Some(ps) = parse_proc_stat(&stat_raw) else {
                    continue;
                };
                let status_raw = fs::read_to_string(pdir.join("status")).unwrap_or_default();
                let (uid, swap_bytes) = parse_proc_status_uid_swap(&status_raw);
                let user = self.resolve_user(uid);

                let shr_bytes = fs::read_to_string(pdir.join("statm"))
                    .ok()
                    .and_then(|t| t.split_whitespace().nth(2)?.parse::<u64>().ok())
                    .map(|pages| pages.saturating_mul(self.page_size))
                    .unwrap_or(0);

                let cmdline = fs::read(pdir.join("cmdline"))
                    .map(|b| parse_cmdline_bytes(&b))
                    .unwrap_or_default();
                let is_kernel =
                    ps.pid == 2 || ps.ppid == 2 || (cmdline.is_empty() && ps.vsize == 0);
                let display_cmd = if cmdline.is_empty() {
                    if is_kernel {
                        format!("[{}]", ps.comm)
                    } else {
                        ps.comm.clone()
                    }
                } else {
                    cmdline
                };

                let rss_bytes = ps.rss_pages.saturating_mul(self.page_size);
                let time_ticks = ps.utime.saturating_add(ps.stime);
                let key = (ps.pid, ps.starttime);
                let cpu_percent = if d_agg_total > 0 {
                    if let Some(&prev_t) = self.prev_proc_ticks.get(&key) {
                        let d_proc = time_ticks.saturating_sub(prev_t);
                        // Irix mode: 100% = 1 full logical core.
                        ((d_proc as f64) * (num_cpus as f64) * 100.0 / (d_agg_total as f64))
                            .clamp(0.0, (num_cpus as f64) * 100.0)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                next_proc_ticks.insert(key, time_ticks);

                let mem_percent = if memory.total > 0 {
                    ((rss_bytes as f64) * 100.0 / (memory.total as f64)).clamp(0.0, 100.0)
                } else {
                    0.0
                };

                if is_kernel {
                    kernel_threads += 1;
                } else {
                    total_processes += 1;
                    user_threads += ps.num_threads.saturating_sub(1) as usize;
                }
                if ps.state == 'R' {
                    running_processes += 1;
                }

                processes.push(ProcessInfo {
                    pid: ps.pid,
                    tgid: ps.pid,
                    is_thread: false,
                    is_kernel,
                    ppid: ps.ppid,
                    pgrp: ps.pgrp,
                    session: ps.session,
                    uid,
                    user: user.clone(),
                    comm: ps.comm.clone(),
                    cmdline: display_cmd.clone(),
                    state: ps.state,
                    priority: ps.priority,
                    nice: ps.nice,
                    num_threads: ps.num_threads,
                    vsize_bytes: ps.vsize,
                    rss_bytes,
                    shr_bytes,
                    swap_bytes,
                    utime_ticks: ps.utime,
                    stime_ticks: ps.stime,
                    time_ticks,
                    starttime: ps.starttime,
                    minflt: ps.minflt,
                    majflt: ps.majflt,
                    processor: ps.processor,
                    cpu_percent,
                    mem_percent,
                });

                if include_user_threads && !is_kernel {
                    if let Ok(trd) = fs::read_dir(pdir.join("task")) {
                        for tent in trd.flatten() {
                            let tname = tent.file_name();
                            let Some(ts) = tname.to_str() else {
                                continue;
                            };
                            let Ok(tid) = ts.parse::<i32>() else {
                                continue;
                            };
                            if tid == pid {
                                continue;
                            }
                            let Ok(tstat) = fs::read_to_string(tent.path().join("stat")) else {
                                continue;
                            };
                            let Some(tps) = parse_proc_stat(&tstat) else {
                                continue;
                            };
                            let t_ticks = tps.utime.saturating_add(tps.stime);
                            let t_key = (tid, tps.starttime);
                            let t_cpu = if d_agg_total > 0 {
                                if let Some(&prev_t) = self.prev_proc_ticks.get(&t_key) {
                                    let d_t = t_ticks.saturating_sub(prev_t);
                                    ((d_t as f64) * (num_cpus as f64) * 100.0
                                        / (d_agg_total as f64))
                                        .clamp(0.0, (num_cpus as f64) * 100.0)
                                } else {
                                    0.0
                                }
                            } else {
                                0.0
                            };
                            next_proc_ticks.insert(t_key, t_ticks);
                            processes.push(ProcessInfo {
                                pid: tid,
                                tgid: pid,
                                is_thread: true,
                                is_kernel: false,
                                ppid: pid,
                                pgrp: tps.pgrp,
                                session: tps.session,
                                uid,
                                user: user.clone(),
                                comm: tps.comm.clone(),
                                cmdline: if tps.comm.is_empty() {
                                    display_cmd.clone()
                                } else {
                                    tps.comm.clone()
                                },
                                state: tps.state,
                                priority: tps.priority,
                                nice: tps.nice,
                                num_threads: 1,
                                vsize_bytes: tps.vsize,
                                rss_bytes,
                                shr_bytes,
                                swap_bytes,
                                utime_ticks: tps.utime,
                                stime_ticks: tps.stime,
                                time_ticks: t_ticks,
                                starttime: tps.starttime,
                                minflt: tps.minflt,
                                majflt: tps.majflt,
                                processor: tps.processor,
                                cpu_percent: t_cpu,
                                mem_percent,
                            });
                        }
                    }
                }
            }
        }
        self.prev_proc_ticks = next_proc_ticks;

        HtopSnapshot {
            cpu: CpuBreakdown { aggregate, cores },
            memory,
            summary: SystemSummary {
                load_1,
                load_5,
                load_15,
                running_entities,
                total_entities,
                uptime_secs,
                total_processes,
                user_threads,
                kernel_threads,
                running_processes,
            },
            processes,
            clk_tck: self.clk_tck,
            num_cpus,
        }
    }
}

// ---------------------------------------------------------------------------
// Filtering, Sorting & Tree View
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortField {
    Pid,
    User,
    Nice,
    State,
    Cpu,
    Mem,
    Res,
    Virt,
    Shr,
    Time,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserFilter {
    All,
    Mine(u32),
    Named(String),
}

#[derive(Debug, Clone)]
pub struct ProcessViewOptions {
    pub search: String,
    pub user_filter: UserFilter,
    pub show_kernel_threads: bool,
    pub show_user_threads: bool,
    pub tree_view: bool,
    pub sort_field: SortField,
    pub sort_dir: SortDir,
    pub collapsed_pids: HashSet<i32>,
}

impl Default for ProcessViewOptions {
    fn default() -> Self {
        Self {
            search: String::new(),
            user_filter: UserFilter::All,
            show_kernel_threads: false,
            show_user_threads: false,
            tree_view: false,
            sort_field: SortField::Cpu,
            sort_dir: SortDir::Desc,
            collapsed_pids: HashSet::new(),
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DisplayProcessRow {
    pub info: ProcessInfo,
    pub tree_prefix: String,
    pub tree_depth: usize,
    pub has_children: bool,
    pub is_collapsed: bool,
    pub is_match: bool,
}

pub fn collect_sorted_users(processes: &[ProcessInfo]) -> Vec<String> {
    let set: BTreeSet<String> = processes.iter().map(|p| p.user.clone()).collect();
    set.into_iter().collect()
}

fn matches_filter(p: &ProcessInfo, opts: &ProcessViewOptions, needle: &str) -> bool {
    if p.is_kernel && !opts.show_kernel_threads {
        return false;
    }
    if p.is_thread && !opts.show_user_threads {
        return false;
    }
    match &opts.user_filter {
        UserFilter::All => {}
        UserFilter::Mine(uid) => {
            if p.uid != *uid {
                return false;
            }
        }
        UserFilter::Named(name) => {
            if &p.user != name {
                return false;
            }
        }
    }
    if needle.is_empty() {
        return true;
    }
    p.pid.to_string().contains(needle)
        || p.comm.to_lowercase().contains(needle)
        || p.cmdline.to_lowercase().contains(needle)
        || p.user.to_lowercase().contains(needle)
}

fn compare_procs(a: &ProcessInfo, b: &ProcessInfo, field: SortField, dir: SortDir) -> std::cmp::Ordering {
    let ord = match field {
        SortField::Pid => a.pid.cmp(&b.pid),
        SortField::User => a.user.to_lowercase().cmp(&b.user.to_lowercase()),
        SortField::Nice => a.nice.cmp(&b.nice),
        SortField::State => a.state.cmp(&b.state),
        SortField::Cpu => a
            .cpu_percent
            .partial_cmp(&b.cpu_percent)
            .unwrap_or(std::cmp::Ordering::Equal),
        SortField::Mem => a
            .mem_percent
            .partial_cmp(&b.mem_percent)
            .unwrap_or(std::cmp::Ordering::Equal),
        SortField::Res => a.rss_bytes.cmp(&b.rss_bytes),
        SortField::Virt => a.vsize_bytes.cmp(&b.vsize_bytes),
        SortField::Shr => a.shr_bytes.cmp(&b.shr_bytes),
        SortField::Time => a.time_ticks.cmp(&b.time_ticks),
        SortField::Command => a.comm.to_lowercase().cmp(&b.comm.to_lowercase()),
    };
    let ord = match dir {
        SortDir::Asc => ord,
        SortDir::Desc => ord.reverse(),
    };
    ord.then_with(|| a.pid.cmp(&b.pid))
}

pub fn build_display_rows(processes: &[ProcessInfo], opts: &ProcessViewOptions) -> Vec<DisplayProcessRow> {
    let needle = opts.search.trim().to_lowercase();

    if !opts.tree_view {
        let mut rows: Vec<&ProcessInfo> = processes
            .iter()
            .filter(|p| matches_filter(p, opts, &needle))
            .collect();
        rows.sort_by(|a, b| compare_procs(a, b, opts.sort_field, opts.sort_dir));
        return rows
            .into_iter()
            .map(|p| DisplayProcessRow {
                info: p.clone(),
                tree_prefix: String::new(),
                tree_depth: 0,
                has_children: false,
                is_collapsed: false,
                is_match: true,
            })
            .collect();
    }

    // Tree mode: filter by thread/kernel flags first, keep ancestor chain for search/user matches.
    let by_pid: HashMap<i32, &ProcessInfo> = processes.iter().map(|p| (p.pid, p)).collect();
    let mut direct_match: HashSet<i32> = HashSet::new();
    let mut visible: HashSet<i32> = HashSet::new();
    let filtering = !needle.is_empty() || !matches!(opts.user_filter, UserFilter::All);

    for p in processes {
        if p.is_kernel && !opts.show_kernel_threads {
            continue;
        }
        if p.is_thread && !opts.show_user_threads {
            continue;
        }
        if matches_filter(p, opts, &needle) {
            direct_match.insert(p.pid);
            visible.insert(p.pid);
            if filtering {
                // Walk ancestors to preserve tree context (cycle-safe).
                let mut cur = p.ppid;
                let mut steps = 0usize;
                while cur > 0 && steps < 256 && !visible.contains(&cur) {
                    if let Some(parent) = by_pid.get(&cur) {
                        if (parent.is_kernel && !opts.show_kernel_threads)
                            || (parent.is_thread && !opts.show_user_threads)
                        {
                            break;
                        }
                        visible.insert(cur);
                        if parent.ppid == cur {
                            break;
                        }
                        cur = parent.ppid;
                    } else {
                        break;
                    }
                    steps += 1;
                }
            }
        }
    }

    let mut children: HashMap<i32, Vec<&ProcessInfo>> = HashMap::new();
    let mut roots: Vec<&ProcessInfo> = Vec::new();
    for &pid in &visible {
        if let Some(&p) = by_pid.get(&pid) {
            if p.ppid > 0 && p.ppid != p.pid && visible.contains(&p.ppid) {
                children.entry(p.ppid).or_default().push(p);
            } else {
                roots.push(p);
            }
        }
    }

    roots.sort_by(|a, b| compare_procs(a, b, opts.sort_field, opts.sort_dir));
    for list in children.values_mut() {
        list.sort_by(|a, b| compare_procs(a, b, opts.sort_field, opts.sort_dir));
    }

    let mut out = Vec::with_capacity(visible.len());
    let mut visited: HashSet<i32> = HashSet::new();

    #[allow(clippy::too_many_arguments)]
    fn walk<'a>(
        node: &'a ProcessInfo,
        children: &HashMap<i32, Vec<&'a ProcessInfo>>,
        opts: &ProcessViewOptions,
        direct_match: &HashSet<i32>,
        visited: &mut HashSet<i32>,
        out: &mut Vec<DisplayProcessRow>,
        ancestor_lines: &mut Vec<bool>,
        is_root: bool,
        is_last: bool,
    ) {
        if !visited.insert(node.pid) {
            return;
        }
        let has_children = children.get(&node.pid).is_some_and(|c| !c.is_empty());
        let is_collapsed = opts.collapsed_pids.contains(&node.pid);
        let prefix = if is_root {
            String::new()
        } else {
            let mut s = String::new();
            for &draw_bar in ancestor_lines.iter() {
                if draw_bar {
                    s.push_str("│  ");
                } else {
                    s.push_str("   ");
                }
            }
            if is_last {
                s.push_str("└─ ");
            } else {
                s.push_str("├─ ");
            }
            s
        };
        let depth = if is_root { 0 } else { ancestor_lines.len() + 1 };
        out.push(DisplayProcessRow {
            info: node.clone(),
            tree_prefix: prefix,
            tree_depth: depth,
            has_children,
            is_collapsed,
            is_match: direct_match.contains(&node.pid),
        });
        if is_collapsed {
            return;
        }
        if let Some(kids) = children.get(&node.pid) {
            if !is_root {
                ancestor_lines.push(!is_last);
            }
            let last_idx = kids.len().saturating_sub(1);
            for (idx, kid) in kids.iter().enumerate() {
                walk(
                    kid,
                    children,
                    opts,
                    direct_match,
                    visited,
                    out,
                    ancestor_lines,
                    false,
                    idx == last_idx,
                );
            }
            if !is_root {
                ancestor_lines.pop();
            }
        }
    }

    let mut ancestor_lines = Vec::new();
    for root in roots {
        walk(
            root,
            &children,
            opts,
            &direct_match,
            &mut visited,
            &mut out,
            &mut ancestor_lines,
            true,
            true,
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Process details (Inspector)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct ProcessDetails {
    pub pid: i32,
    pub comm: String,
    pub state: char,
    pub ppid: i32,
    pub pgrp: i32,
    pub session: i32,
    pub uid: u32,
    pub user: String,
    pub nice: i64,
    pub priority: i64,
    pub num_threads: u64,
    pub processor: i32,
    pub cmdline: String,
    pub exe: Option<String>,
    pub cwd: Option<String>,
    pub cgroup: Option<String>,
    pub oom_score: Option<i64>,
    pub vsize_bytes: u64,
    pub rss_bytes: u64,
    pub shr_bytes: u64,
    pub swap_bytes: u64,
    pub minflt: u64,
    pub majflt: u64,
    pub utime_ticks: u64,
    pub stime_ticks: u64,
    pub rchar: Option<u64>,
    pub wchar: Option<u64>,
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
    pub io_error: Option<String>,
    pub environ: Vec<(String, String)>,
    pub environ_error: Option<String>,
    pub fds: Vec<(u64, String)>,
    pub fd_total: usize,
    pub fd_error: Option<String>,
}

pub fn read_process_details(pid: i32) -> Result<ProcessDetails, String> {
    if pid <= 0 {
        return Err("無効な PID です".to_string());
    }
    let pdir = PathBuf::from("/proc").join(pid.to_string());
    if !pdir.exists() {
        return Err(format!("プロセス {pid} は既に終了しています"));
    }
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = if page_size > 0 { page_size as u64 } else { 4096 };
    let uid_map = load_passwd_map(Path::new("/etc/passwd"));

    let stat_raw = fs::read_to_string(pdir.join("stat"))
        .map_err(|e| format!("プロセス情報を読み取れません: {e}"))?;
    let ps = parse_proc_stat(&stat_raw).ok_or_else(|| "stat の解析に失敗しました".to_string())?;
    let status_raw = fs::read_to_string(pdir.join("status")).unwrap_or_default();
    let (uid, swap_bytes) = parse_proc_status_uid_swap(&status_raw);
    let user = uid_map.get(&uid).cloned().unwrap_or_else(|| uid.to_string());

    let shr_bytes = fs::read_to_string(pdir.join("statm"))
        .ok()
        .and_then(|t| t.split_whitespace().nth(2)?.parse::<u64>().ok())
        .map(|pages| pages.saturating_mul(page_size))
        .unwrap_or(0);

    let cmdline = fs::read(pdir.join("cmdline"))
        .map(|b| parse_cmdline_bytes(&b))
        .unwrap_or_default();
    let exe = fs::read_link(pdir.join("exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let cwd = fs::read_link(pdir.join("cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let cgroup = fs::read_to_string(pdir.join("cgroup"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let oom_score = fs::read_to_string(pdir.join("oom_score"))
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok());

    let (rchar, wchar, read_bytes, write_bytes, io_error) = match fs::read_to_string(pdir.join("io")) {
        Ok(io_text) => {
            let mut rc = None;
            let mut wc = None;
            let mut rb = None;
            let mut wb = None;
            for line in io_text.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let num = v.trim().parse::<u64>().ok();
                    match k.trim() {
                        "rchar" => rc = num,
                        "wchar" => wc = num,
                        "read_bytes" => rb = num,
                        "write_bytes" => wb = num,
                        _ => {}
                    }
                }
            }
            (rc, wc, rb, wb, None)
        }
        Err(e) => (None, None, None, None, Some(format!("読み取り不可: {e}"))),
    };

    let (environ, environ_error) = match fs::read(pdir.join("environ")) {
        Ok(bytes) => {
            let mut pairs = Vec::new();
            for chunk in bytes.split(|&b| b == 0) {
                if chunk.is_empty() {
                    continue;
                }
                let s = String::from_utf8_lossy(chunk);
                if let Some((k, v)) = s.split_once('=') {
                    pairs.push((k.to_string(), sanitize_text(v)));
                } else {
                    pairs.push((sanitize_text(&s), String::new()));
                }
            }
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            (pairs, None)
        }
        Err(e) => (Vec::new(), Some(format!("権限がないため取得できません: {e}"))),
    };

    let (fds, fd_total, fd_error) = match fs::read_dir(pdir.join("fd")) {
        Ok(rd) => {
            let mut list = Vec::new();
            for entry in rd.flatten() {
                let name = entry.file_name();
                let Some(num) = name.to_str().and_then(|s| s.parse::<u64>().ok()) else {
                    continue;
                };
                let target = fs::read_link(entry.path())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| "(解決不可)".to_string());
                list.push((num, target));
            }
            list.sort_by_key(|(n, _)| *n);
            let total = list.len();
            list.truncate(512);
            (list, total, None)
        }
        Err(e) => (Vec::new(), 0, Some(format!("権限がないため取得できません: {e}"))),
    };

    Ok(ProcessDetails {
        pid: ps.pid,
        comm: ps.comm,
        state: ps.state,
        ppid: ps.ppid,
        pgrp: ps.pgrp,
        session: ps.session,
        uid,
        user,
        nice: ps.nice,
        priority: ps.priority,
        num_threads: ps.num_threads,
        processor: ps.processor,
        cmdline,
        exe,
        cwd,
        cgroup,
        oom_score,
        vsize_bytes: ps.vsize,
        rss_bytes: ps.rss_pages.saturating_mul(page_size),
        shr_bytes,
        swap_bytes,
        minflt: ps.minflt,
        majflt: ps.majflt,
        utime_ticks: ps.utime,
        stime_ticks: ps.stime,
        rchar,
        wchar,
        read_bytes,
        write_bytes,
        io_error,
        environ,
        environ_error,
        fds,
        fd_total,
        fd_error,
    })
}

// ---------------------------------------------------------------------------
// Process control actions (signal / nice / CPU affinity)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SignalSpec {
    pub num: i32,
    pub name: &'static str,
    pub label: &'static str,
    pub destructive: bool,
}

pub const SIGNALS: &[SignalSpec] = &[
    SignalSpec { num: libc::SIGTERM, name: "SIGTERM", label: "通常終了 (SIGTERM)", destructive: false },
    SignalSpec { num: libc::SIGKILL, name: "SIGKILL", label: "強制終了 (SIGKILL)", destructive: true },
    SignalSpec { num: libc::SIGINT, name: "SIGINT", label: "割り込み (SIGINT)", destructive: false },
    SignalSpec { num: libc::SIGHUP, name: "SIGHUP", label: "再読込 / ハングアップ (SIGHUP)", destructive: false },
    SignalSpec { num: libc::SIGSTOP, name: "SIGSTOP", label: "一時停止 (SIGSTOP)", destructive: false },
    SignalSpec { num: libc::SIGCONT, name: "SIGCONT", label: "再開 (SIGCONT)", destructive: false },
    SignalSpec { num: libc::SIGUSR1, name: "SIGUSR1", label: "ユーザー定義 1 (SIGUSR1)", destructive: false },
    SignalSpec { num: libc::SIGUSR2, name: "SIGUSR2", label: "ユーザー定義 2 (SIGUSR2)", destructive: false },
];

fn is_allowed_signal(sig: i32) -> bool {
    SIGNALS.iter().any(|s| s.num == sig)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionResult {
    Ok,
    PermissionDenied(String),
    Error(String),
}

fn find_program(name: &str) -> String {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    name.to_string()
}

pub fn send_signal(pid: i32, sig: i32) -> ActionResult {
    if pid <= 0 {
        return ActionResult::Error("無効な PID です".to_string());
    }
    if !is_allowed_signal(sig) {
        return ActionResult::Error("許可されていないシグナルです".to_string());
    }
    let rc = unsafe { libc::kill(pid, sig) };
    if rc == 0 {
        return ActionResult::Ok;
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EPERM) => {
            ActionResult::PermissionDenied("権限が不足しています。管理者権限で実行できます。".to_string())
        }
        Some(libc::ESRCH) => ActionResult::Error(format!("プロセス {pid} が見つかりません")),
        _ => ActionResult::Error(format!("シグナル送信に失敗しました: {err}")),
    }
}

pub fn send_signal_elevated(pid: i32, sig: i32) -> ActionResult {
    if pid <= 0 {
        return ActionResult::Error("無効な PID です".to_string());
    }
    if !is_allowed_signal(sig) {
        return ActionResult::Error("許可されていないシグナルです".to_string());
    }
    let kill_bin = find_program("kill");
    let status = Command::new("/run/wrappers/bin/pkexec")
        .arg(&kill_bin)
        .arg(format!("-{sig}"))
        .arg(pid.to_string())
        .status();
    match status {
        Ok(st) if st.success() => ActionResult::Ok,
        Ok(st) if st.code() == Some(126) || st.code() == Some(127) => {
            ActionResult::Error("管理者認証がキャンセルされました".to_string())
        }
        Ok(st) => ActionResult::Error(format!("管理者権限でのシグナル送信に失敗しました (終了コード {:?})", st.code())),
        Err(e) => ActionResult::Error(format!("pkexec の起動に失敗しました: {e}")),
    }
}

pub fn set_nice(pid: i32, nice: i32) -> ActionResult {
    if pid <= 0 {
        return ActionResult::Error("無効な PID です".to_string());
    }
    let nice = nice.clamp(-20, 19);
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice) };
    if rc == 0 {
        return ActionResult::Ok;
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EPERM) | Some(libc::EACCES) => {
            ActionResult::PermissionDenied("優先度の変更には管理者権限が必要です。".to_string())
        }
        Some(libc::ESRCH) => ActionResult::Error(format!("プロセス {pid} が見つかりません")),
        _ => ActionResult::Error(format!("優先度の変更に失敗しました: {err}")),
    }
}

pub fn set_nice_elevated(pid: i32, nice: i32) -> ActionResult {
    if pid <= 0 {
        return ActionResult::Error("無効な PID です".to_string());
    }
    let nice = nice.clamp(-20, 19);
    let renice_bin = find_program("renice");
    let status = Command::new("/run/wrappers/bin/pkexec")
        .arg(&renice_bin)
        .arg("-n")
        .arg(nice.to_string())
        .arg("-p")
        .arg(pid.to_string())
        .status();
    match status {
        Ok(st) if st.success() => ActionResult::Ok,
        Ok(st) if st.code() == Some(126) || st.code() == Some(127) => {
            ActionResult::Error("管理者認証がキャンセルされました".to_string())
        }
        Ok(st) => ActionResult::Error(format!("管理者権限での優先度変更に失敗しました (終了コード {:?})", st.code())),
        Err(e) => ActionResult::Error(format!("pkexec の起動に失敗しました: {e}")),
    }
}

pub fn get_cpu_affinity(pid: i32, num_cpus: usize) -> Result<Vec<bool>, String> {
    if pid <= 0 {
        return Err("無効な PID です".to_string());
    }
    let n = num_cpus.max(1).min(libc::CPU_SETSIZE as usize);
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::sched_getaffinity(pid, std::mem::size_of::<libc::cpu_set_t>(), &mut set) };
    if rc != 0 {
        return Err(format!(
            "CPU アフィニティを取得できません: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mask = (0..n)
        .map(|i| unsafe { libc::CPU_ISSET(i, &set) })
        .collect();
    Ok(mask)
}

pub fn format_cpu_list(mask: &[bool]) -> String {
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < mask.len() {
        if mask[i] {
            let start = i;
            while i + 1 < mask.len() && mask[i + 1] {
                i += 1;
            }
            if start == i {
                ranges.push(format!("{start}"));
            } else {
                ranges.push(format!("{start}-{i}"));
            }
        }
        i += 1;
    }
    ranges.join(",")
}

pub fn set_cpu_affinity(pid: i32, mask: &[bool]) -> ActionResult {
    if pid <= 0 {
        return ActionResult::Error("無効な PID です".to_string());
    }
    if !mask.iter().any(|&b| b) {
        return ActionResult::Error("少なくとも 1 つの CPU コアを選択してください".to_string());
    }
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    unsafe { libc::CPU_ZERO(&mut set) };
    for (i, &enabled) in mask.iter().enumerate() {
        if enabled && i < libc::CPU_SETSIZE as usize {
            unsafe { libc::CPU_SET(i, &mut set) };
        }
    }
    let rc = unsafe { libc::sched_setaffinity(pid, std::mem::size_of::<libc::cpu_set_t>(), &set) };
    if rc == 0 {
        return ActionResult::Ok;
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EPERM) => {
            ActionResult::PermissionDenied("CPU 割当の変更には管理者権限が必要です。".to_string())
        }
        Some(libc::ESRCH) => ActionResult::Error(format!("プロセス {pid} が見つかりません")),
        _ => ActionResult::Error(format!("CPU 割当の変更に失敗しました: {err}")),
    }
}

pub fn set_cpu_affinity_elevated(pid: i32, mask: &[bool]) -> ActionResult {
    if pid <= 0 {
        return ActionResult::Error("無効な PID です".to_string());
    }
    let list = format_cpu_list(mask);
    if list.is_empty() {
        return ActionResult::Error("少なくとも 1 つの CPU コアを選択してください".to_string());
    }
    let taskset_bin = find_program("taskset");
    let status = Command::new("/run/wrappers/bin/pkexec")
        .arg(&taskset_bin)
        .arg("-pc")
        .arg(&list)
        .arg(pid.to_string())
        .status();
    match status {
        Ok(st) if st.success() => ActionResult::Ok,
        Ok(st) if st.code() == Some(126) || st.code() == Some(127) => {
            ActionResult::Error("管理者認証がキャンセルされました".to_string())
        }
        Ok(st) => ActionResult::Error(format!("管理者権限での CPU 割当変更に失敗しました (終了コード {:?})", st.code())),
        Err(e) => ActionResult::Error(format!("pkexec の起動に失敗しました: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("sysmon-htop-{}-{n}", std::process::id()));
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
    fn proc_stat_breakdown_excludes_guest_double_count() {
        let s1 = "\
cpu  100 20 30 800 10 20 15 5 999 888\n\
cpu0 50 10 15 400 5 10 8 2 500 400\n\
cpu1 50 10 15 400 5 10 7 3 499 488\n\
intr 123\n";
        let s2 = "\
cpu  140 30 50 810 20 25 20 5 1200 1000\n\
cpu0 80 15 25 400 10 15 10 2 600 500\n\
cpu1 60 15 25 410 10 10 10 3 600 500\n";
        let (agg1, cores1) = parse_proc_stat_times(s1);
        let (agg2, cores2) = parse_proc_stat_times(s2);
        assert_eq!(cores1.len(), 2);
        // Delta aggregate: user=40, nice=10, sys=20, idle=10, iowait=10, irq=5+5+0=10 => total=100
        let u = compute_core_usage(None, agg2.unwrap(), agg1, Some(3600));
        assert!((u.user_pct - 40.0).abs() < 1e-6);
        assert!((u.nice_pct - 10.0).abs() < 1e-6);
        assert!((u.system_pct - 20.0).abs() < 1e-6);
        assert!((u.iowait_pct - 10.0).abs() < 1e-6);
        assert!((u.irq_pct - 10.0).abs() < 1e-6);
        assert!((u.active_pct - 80.0).abs() < 1e-6);
        assert_eq!(u.freq_mhz, Some(3600));
        assert_eq!(cores2.len(), 2);
    }

    #[test]
    fn detailed_memory_and_swap_conservation() {
        let raw = "\
MemTotal:       16000 kB\n\
MemFree:         2000 kB\n\
MemAvailable:    8000 kB\n\
Buffers:         1000 kB\n\
Cached:          5000 kB\n\
SReclaimable:    1000 kB\n\
Shmem:           1500 kB\n\
SwapTotal:       4000 kB\n\
SwapFree:        3000 kB\n\
SwapCached:       200 kB\n";
        let m = parse_detailed_memory(raw);
        assert_eq!(m.total, 16000 * 1024);
        assert_eq!(m.used, 8000 * 1024);
        assert_eq!(m.anon_used, 7000 * 1024);
        assert_eq!(m.buffers, 1000 * 1024);
        assert_eq!(m.shared, 1500 * 1024);
        assert_eq!(m.cache, 4500 * 1024);
        assert_eq!(
            m.anon_used + m.buffers + m.shared + m.cache + m.free,
            m.total
        );
        assert_eq!(m.swap_total, 4000 * 1024);
        assert_eq!(m.swap_used, 1000 * 1024);
        assert_eq!(m.swap_cached, 200 * 1024);
    }

    #[test]
    fn loadavg_uptime_and_formatters() {
        assert_eq!(parse_loadavg("1.23 0.45 0.67 3/512 9876\n"), (1.23, 0.45, 0.67, 3, 512));
        assert_eq!(parse_uptime("172890.42 654321.11\n"), 172890);
        assert_eq!(format_uptime(172890), "2日 00:01:30");
        assert_eq!(format_uptime(3661), "01:01:01");
        assert_eq!(format_cpu_time(6543, 100), "1:05.43");
        assert_eq!(format_cpu_time(366100, 100), "1h01:01");
        assert_eq!(format_bytes_compact(512), "512B");
        assert_eq!(format_bytes_compact(2048), "2K");
        assert_eq!(format_bytes_compact(5 * 1024 * 1024), "5.0M");
        assert_eq!(format_bytes_compact(256 * 1024 * 1024), "256M");
        assert_eq!(format_bytes_compact(2 * 1024 * 1024 * 1024), "2.00G");
        assert_eq!(format_cpu_list(&[true, true, false, true, false, true, true, true]), "0-1,3,5-7");
    }

    #[test]
    fn proc_stat_parses_nested_parens_and_spaces() {
        let mut fields = vec!["0"; 37];
        fields[0] = "S"; // state
        fields[1] = "1"; // ppid
        fields[2] = "100"; // pgrp
        fields[3] = "100"; // session
        fields[7] = "50"; // minflt
        fields[9] = "2"; // majflt
        fields[11] = "120"; // utime
        fields[12] = "30"; // stime
        fields[15] = "20"; // priority
        fields[16] = "5"; // nice
        fields[17] = "4"; // num_threads
        fields[19] = "999"; // starttime
        fields[20] = "1048576"; // vsize
        fields[21] = "256"; // rss pages
        fields[36] = "3"; // processor
        let line = format!("4242 (Web Content (1) test) {}\n", fields.join(" "));
        let p = parse_proc_stat(&line).unwrap();
        assert_eq!(p.pid, 4242);
        assert_eq!(p.comm, "Web Content (1) test");
        assert_eq!(p.state, 'S');
        assert_eq!(p.ppid, 1);
        assert_eq!(p.utime, 120);
        assert_eq!(p.stime, 30);
        assert_eq!(p.nice, 5);
        assert_eq!(p.num_threads, 4);
        assert_eq!(p.starttime, 999);
        assert_eq!(p.rss_pages, 256);
        assert_eq!(p.processor, 3);
    }

    #[test]
    fn collector_prevents_cpu_spike_on_pid_reuse() {
        let tmp = TempDir::new();
        let proc_dir = tmp.0.join("proc");
        let sys_dir = tmp.0.join("sys");
        fs::create_dir_all(proc_dir.join("100")).unwrap();
        fs::create_dir_all(&sys_dir).unwrap();
        fs::write(proc_dir.join("meminfo"), "MemTotal: 1000000 kB\nMemFree: 500000 kB\n").unwrap();
        fs::write(proc_dir.join("loadavg"), "0.50 0.40 0.30 1/100 100\n").unwrap();
        fs::write(proc_dir.join("uptime"), "100.0 200.0\n").unwrap();

        let make_stat = |pid: i32, utime: u64, starttime: u64| {
            let mut f = vec!["0"; 37];
            f[0] = "R";
            f[1] = "1";
            f[11] = "0";
            let u = utime.to_string();
            let st = starttime.to_string();
            f[11] = &u;
            f[19] = &st;
            f[20] = "4096";
            f[21] = "100";
            format!("{pid} (app) {}\n", f.join(" "))
        };

        fs::write(proc_dir.join("stat"), "cpu  100 0 0 900 0 0 0 0\ncpu0 50 0 0 450 0 0 0 0\ncpu1 50 0 0 450 0 0 0 0\n").unwrap();
        fs::write(proc_dir.join("100/stat"), make_stat(100, 10, 111)).unwrap();
        fs::write(proc_dir.join("100/status"), "Uid:\t1000\t1000\t1000\t1000\n").unwrap();
        fs::write(proc_dir.join("100/cmdline"), b"app\0--run").unwrap();

        let mut col = ProcessCollector::with_paths(proc_dir.clone(), sys_dir);
        let s1 = col.sample(false);
        assert_eq!(s1.processes.len(), 1);
        assert_eq!(s1.processes[0].cpu_percent, 0.0);

        // Same PID, same starttime, +50 ticks over 200 total ticks across 2 cores => 50%
        fs::write(proc_dir.join("stat"), "cpu  200 0 0 1000 0 0 0 0\ncpu0 100 0 0 500 0 0 0 0\ncpu1 100 0 0 500 0 0 0 0\n").unwrap();
        fs::write(proc_dir.join("100/stat"), make_stat(100, 60, 111)).unwrap();
        let s2 = col.sample(false);
        assert!((s2.processes[0].cpu_percent - 50.0).abs() < 1e-6);

        // PID reused (different starttime, huge utime) => must report 0%, not spike
        fs::write(proc_dir.join("stat"), "cpu  300 0 0 1100 0 0 0 0\ncpu0 150 0 0 550 0 0 0 0\ncpu1 150 0 0 550 0 0 0 0\n").unwrap();
        fs::write(proc_dir.join("100/stat"), make_stat(100, 999999, 222)).unwrap();
        let s3 = col.sample(false);
        assert_eq!(s3.processes[0].cpu_percent, 0.0);
    }

    #[test]
    fn tree_view_retains_ancestors_and_respects_collapse() {
        let p = |pid, ppid, comm: &str, cpu, kernel| ProcessInfo {
            pid,
            tgid: pid,
            is_thread: false,
            is_kernel: kernel,
            ppid,
            user: "alice".to_string(),
            comm: comm.to_string(),
            cmdline: comm.to_string(),
            state: 'S',
            cpu_percent: cpu,
            ..Default::default()
        };
        let procs = vec![
            p(1, 0, "systemd", 1.0, false),
            p(2, 0, "kthreadd", 0.0, true),
            p(10, 1, "shell", 2.0, false),
            p(20, 10, "worker-alpha", 40.0, false),
            p(30, 1, "browser", 25.0, false),
        ];

        // Flat sorted by CPU desc, hiding kernel threads
        let mut opts = ProcessViewOptions::default();
        let flat = build_display_rows(&procs, &opts);
        assert_eq!(flat.iter().map(|r| r.info.pid).collect::<Vec<_>>(), vec![20, 30, 10, 1]);

        // Tree view with search keeps ancestor chain (1 -> 10 -> 20)
        opts.tree_view = true;
        opts.search = "alpha".to_string();
        let tree = build_display_rows(&procs, &opts);
        assert_eq!(tree.iter().map(|r| r.info.pid).collect::<Vec<_>>(), vec![1, 10, 20]);
        assert!(!tree[0].is_match);
        assert!(!tree[1].is_match);
        assert!(tree[2].is_match);
        assert!(tree[2].tree_prefix.contains("└─"));

        // Collapse PID 10 hides child 20
        opts.search.clear();
        opts.collapsed_pids.insert(10);
        let collapsed = build_display_rows(&procs, &opts);
        assert_eq!(collapsed.iter().map(|r| r.info.pid).collect::<Vec<_>>(), vec![1, 30, 10]);
        assert!(collapsed[2].has_children);
        assert!(collapsed[2].is_collapsed);
    }
}
