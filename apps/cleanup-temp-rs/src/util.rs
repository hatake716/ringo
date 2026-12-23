use regex::Regex;
use std::collections::VecDeque;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::UnicodeWidthChar;

pub const DAY: f64 = 86_400.0;
pub const MIB: u64 = 1024 * 1024;
pub const STORE: &str = "/nix/store";
pub const FALLBACK_BIN_DIRS: &[&str] = &["/run/wrappers/bin", "/run/current-system/sw/bin"];

#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        self.status == 0
    }
}

pub fn current_time_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.is_dir() {
        return false;
    }
    let bytes = path.as_os_str().as_bytes();
    let Ok(cstr) = std::ffi::CString::new(bytes) else {
        return false;
    };
    // SAFETY: cstr is a valid NUL-terminated C string.
    unsafe { libc::access(cstr.as_ptr(), libc::X_OK) == 0 }
}

pub fn which(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_executable_file(&p).then_some(p);
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join(name);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    for dir in FALLBACK_BIN_DIRS {
        let cand = Path::new(dir).join(name);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

pub fn sudo_path() -> Option<PathBuf> {
    let wrapper = Path::new("/run/wrappers/bin/sudo");
    if is_executable_file(wrapper) {
        return Some(wrapper.to_path_buf());
    }
    which("sudo")
}

fn spawn_and_capture(mut command: Command, timeout: Duration) -> Option<CmdOutput> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;

    // Drain stdout and stderr concurrently on worker threads to avoid pipe buffer deadlocks.
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut reader = stdout;
        let _ = reader.read_to_end(&mut buf);
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut reader = stderr;
        let _ = reader.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let out_bytes = out_handle.join().unwrap_or_default();
    let err_bytes = err_handle.join().unwrap_or_default();
    let status = exit_status?;

    Some(CmdOutput {
        status: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
    })
}

pub fn run_cmd(cmd: &[&str], timeout: Duration) -> Option<CmdOutput> {
    if cmd.is_empty() {
        return None;
    }
    let exe = if Path::new(cmd[0]).is_absolute() {
        PathBuf::from(cmd[0])
    } else {
        which(cmd[0])?
    };
    let mut command = Command::new(exe);
    command.args(&cmd[1..]).stdin(Stdio::null());
    spawn_and_capture(command, timeout)
}

pub fn run_sudo(cmd: &[&str], timeout: Duration) -> Option<CmdOutput> {
    if cmd.is_empty() {
        return None;
    }
    let sudo = sudo_path()?;
    let exe = if Path::new(cmd[0]).is_absolute() {
        PathBuf::from(cmd[0])
    } else {
        which(cmd[0])?
    };
    let mut command = Command::new(sudo);
    command.arg(exe).args(&cmd[1..]).stdin(Stdio::inherit());
    spawn_and_capture(command, timeout)
}

pub fn run_sudo_validate() -> bool {
    let Some(sudo) = sudo_path() else {
        return false;
    };
    Command::new(sudo)
        .arg("-v")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn human(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut n = bytes as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB"] {
        n /= 1024.0;
        if n < 1024.0 || unit == "TiB" {
            return if n < 100.0 {
                format!("{n:.1} {unit}")
            } else {
                format!("{n:.0} {unit}")
            };
        }
    }
    unreachable!()
}

pub fn disp_width(s: &str) -> usize {
    s.chars()
        .map(|c| {
            if matches!(UnicodeWidthChar::width(c), Some(2)) {
                2
            } else {
                1
            }
        })
        .sum()
}

pub fn pad(s: &str, width: usize, right: bool) -> String {
    let fill = " ".repeat(width.saturating_sub(disp_width(s)));
    if right {
        format!("{fill}{s}")
    } else {
        format!("{s}{fill}")
    }
}

pub fn format_commas(n: usize) -> String {
    let s = n.to_string();
    let len = s.len();
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (len - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn format_g(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let s = format!("{v}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

pub fn age_text(now: f64, mtime: f64) -> String {
    if mtime <= 0.0 {
        return "-".to_string();
    }
    let secs = (now - mtime).max(0.0);
    if secs < DAY {
        let hrs = ((secs / 3600.0).floor() as i64).max(1);
        format!("{hrs} 時間前")
    } else {
        let days = (secs / DAY).floor() as i64;
        format!("{days} 日前")
    }
}

pub fn wrap(text: &str, width: usize) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[\x21-\x7e]+|\s+|.").expect("valid wrap regex"));

    let mut lines = Vec::new();
    let mut cur = String::new();
    for m in re.find_iter(text) {
        let unit = m.as_str();
        if unit.chars().all(char::is_whitespace) {
            if !cur.is_empty() {
                cur.push(' ');
            }
            continue;
        }
        if !cur.is_empty() && disp_width(&cur) + disp_width(unit) > width {
            lines.push(cur.trim_end().to_string());
            cur.clear();
        }
        cur.push_str(unit);
    }
    if !cur.trim().is_empty() {
        lines.push(cur.trim_end().to_string());
    }
    lines
}

fn push_components(queue: &mut VecDeque<OsString>, path: &Path) {
    let mut items = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {}
            Component::CurDir => items.push(OsString::from(".")),
            Component::ParentDir => items.push(OsString::from("..")),
            Component::Normal(s) => items.push(s.to_os_string()),
            Component::Prefix(_) => {}
        }
    }
    for item in items.into_iter().rev() {
        queue.push_front(item);
    }
}

/// Best-effort `os.path.realpath` equivalent that resolves symlinks even when trailing
/// components do not exist.
pub fn realpath_best_effort(p: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(p) {
        return canon;
    }
    let mut resolved = if p.is_absolute() {
        PathBuf::from("/")
    } else {
        env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    let mut queue = VecDeque::new();
    push_components(&mut queue, p);
    let mut symlinks_followed = 0usize;

    while let Some(part) = queue.pop_front() {
        if part == "." {
            continue;
        }
        if part == ".." {
            resolved.pop();
            continue;
        }
        let cand = resolved.join(&part);
        if symlinks_followed < 40 {
            if let Ok(target) = fs::read_link(&cand) {
                symlinks_followed += 1;
                if target.is_absolute() {
                    resolved = PathBuf::from("/");
                }
                push_components(&mut queue, &target);
                continue;
            }
        }
        resolved = cand;
    }
    resolved
}

pub fn short_path(home: &Path, p: &Path) -> String {
    let s = p.to_string_lossy();
    let h = home.to_string_lossy();
    if s.as_ref() == h.as_ref() {
        return "~".to_string();
    }
    if let Some(rest) = s.strip_prefix(h.as_ref()) {
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    s.into_owned()
}
