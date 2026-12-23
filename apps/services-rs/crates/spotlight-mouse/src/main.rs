//! マウス中ボタンのダブルクリックで Nix-Spotlight を開く常駐ウォッチャー。
//!
//! 使い方: nix-spotlight-mouse <systemd-run の絶対パス> <nix-spotlight の絶対パス>

use evdev::{Device, EventSummary, KeyCode};
use std::collections::{HashMap, HashSet};
use std::env;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// GNOME のダブルクリック既定（400ms）に合わせる
const DOUBLE_CLICK_SEC: f64 = 0.4;
// 起動直後の三連クリック等で二重起動しないための不応期間
const DEBOUNCE_SEC: f64 = 1.5;
const RESCAN_SEC: Duration = Duration::from_secs(15);

fn log(message: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "[nix-spotlight-mouse] {message}");
    let _ = out.flush();
}

/// 押下タイムスタンプ列から中ボタンのダブルクリックを判定する純粋ロジック。
#[derive(Debug, Clone)]
struct DoubleClickDetector {
    window_sec: f64,
    debounce_sec: f64,
    last_press: Option<f64>,
    last_trigger: Option<f64>,
}

impl DoubleClickDetector {
    fn new(window_sec: f64, debounce_sec: f64) -> Self {
        Self {
            window_sec,
            debounce_sec,
            last_press: None,
            last_trigger: None,
        }
    }

    /// 押下1回を通知し、ダブルクリックが成立したら true を返す。
    fn press(&mut self, now: f64) -> bool {
        if let Some(last_trigger) = self.last_trigger {
            if now - last_trigger < self.debounce_sec {
                self.last_press = None;
                return false;
            }
        }
        if let Some(last_press) = self.last_press {
            if now - last_press <= self.window_sec {
                self.last_press = None;
                self.last_trigger = Some(now);
                return true;
            }
        }
        self.last_press = Some(now);
        false
    }
}

/// Nix-Spotlight を一時的な user ユニットとして起動する。
fn activate(systemd_run: &str, spotlight: &str) {
    log("中ボタンダブルクリック → Nix-Spotlight を起動");
    let status = Command::new(systemd_run)
        .args(["--user", "--collect", "--quiet", "--service-type=exec", spotlight])
        .status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => log(&format!("Nix-Spotlight の起動に失敗しました: exit {s}")),
        Err(err) => log(&format!("Nix-Spotlight の起動に失敗しました: {err}")),
    }
}

/// イベントループを止めずに起動要求を出す。
fn activate_async(systemd_run: String, spotlight: String) {
    thread::spawn(move || activate(&systemd_run, &spotlight));
}

fn event_timestamp_secs(ts: SystemTime) -> f64 {
    ts.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

struct WatchedDevice {
    path: PathBuf,
    device: Device,
}

fn scan_devices(
    devices: &mut HashMap<RawFd, WatchedDevice>,
    opened: &mut HashSet<PathBuf>,
    announced_none: &mut bool,
) {
    for (path, device) in evdev::enumerate() {
        if opened.contains(&path) {
            continue;
        }
        let has_middle = device
            .supported_keys()
            .is_some_and(|keys| keys.contains(KeyCode::BTN_MIDDLE));
        if !has_middle {
            continue;
        }
        if device.set_nonblocking(true).is_err() {
            continue;
        }
        let fd = device.as_raw_fd();
        let name = device.name().unwrap_or("unknown").to_string();
        log(&format!("監視を開始: {name} ({})", path.display()));
        opened.insert(path.clone());
        devices.insert(fd, WatchedDevice { path, device });
    }

    if devices.is_empty() && !*announced_none {
        *announced_none = true;
        log("中ボタンを持つ入力デバイスへアクセスできません。udev ルール適用後の再接続または再ログインが必要な場合があります。");
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: {} SYSTEMD_RUN NIX_SPOTLIGHT", args[0]);
        return ExitCode::from(2);
    }
    let systemd_run = args[1].clone();
    let spotlight = args[2].clone();

    let mut detector = DoubleClickDetector::new(DOUBLE_CLICK_SEC, DEBOUNCE_SEC);
    let mut devices: HashMap<RawFd, WatchedDevice> = HashMap::new();
    let mut opened: HashSet<PathBuf> = HashSet::new();
    let mut last_scan: Option<Instant> = None;
    let mut announced_none = false;

    loop {
        let should_scan = match last_scan {
            None => true,
            Some(prev) => prev.elapsed() >= RESCAN_SEC || devices.is_empty(),
        };
        if should_scan {
            last_scan = Some(Instant::now());
            scan_devices(&mut devices, &mut opened, &mut announced_none);
        }

        if devices.is_empty() {
            thread::sleep(RESCAN_SEC);
            continue;
        }

        let mut pollfds: Vec<libc::pollfd> = devices
            .keys()
            .map(|&fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();

        let ret = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 2000) };
        if ret <= 0 {
            continue;
        }

        let mut dead_fds: Vec<RawFd> = Vec::new();
        for pfd in &pollfds {
            if pfd.revents == 0 {
                continue;
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                dead_fds.push(pfd.fd);
                continue;
            }
            let Some(entry) = devices.get_mut(&pfd.fd) else {
                continue;
            };
            match entry.device.fetch_events() {
                Ok(events) => {
                    for ev in events {
                        if let EventSummary::Key(_, KeyCode::BTN_MIDDLE, 1) = ev.destructure() {
                            let ts = event_timestamp_secs(ev.timestamp());
                            if detector.press(ts) {
                                activate_async(systemd_run.clone(), spotlight.clone());
                            }
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => {
                    dead_fds.push(pfd.fd);
                }
            }
        }

        for fd in dead_fds {
            if let Some(removed) = devices.remove(&fd) {
                opened.remove(&removed.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_presses_within_window_trigger() {
        let mut d = DoubleClickDetector::new(0.4, 1.5);
        assert!(!d.press(10.0));
        assert!(d.press(10.2));
    }

    #[test]
    fn presses_outside_window_do_not_trigger() {
        let mut d = DoubleClickDetector::new(0.4, 1.5);
        assert!(!d.press(10.0));
        assert!(!d.press(10.5));
        assert!(d.press(10.8));
    }

    #[test]
    fn triple_click_triggers_once() {
        let mut d = DoubleClickDetector::new(0.4, 1.5);
        assert!(!d.press(10.0));
        assert!(d.press(10.2));
        assert!(!d.press(10.3));
        assert!(!d.press(10.4));
    }

    #[test]
    fn debounce_resets_pending_press() {
        let mut d = DoubleClickDetector::new(0.4, 1.5);
        assert!(!d.press(10.0));
        assert!(d.press(10.2));
        // 不応期間内の押下は次回の1回目として記憶されない
        assert!(!d.press(11.6));
        assert!(!d.press(11.8));
        assert!(d.press(12.0));
    }
}
