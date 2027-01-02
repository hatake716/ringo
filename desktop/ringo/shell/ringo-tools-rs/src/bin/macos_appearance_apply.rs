//! CLI entrypoint for `ringo-appearance-apply`.

use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use desktop_tools_rs::before_light::PROG;
use desktop_tools_rs::matugen::sync_icons_if_not_multicolor;
use desktop_tools_rs::normalize_icons::{
    default_desktop_dirs, default_icon_dirs, default_output_dir, default_pixmap_dirs,
    default_state_file, run_normalize,
};
use desktop_tools_rs::{
    apply_mode, clear_appearance_caches, current_mode, log_msg, measure_appearance_caches, run_cmd,
};

const USAGE: &str = "使い方: ringo-appearance-apply [light|dark|--clear-cache [--json]|--cache-size]";

struct FlockGuard {
    file: Option<File>,
}

impl FlockGuard {
    fn acquire() -> Self {
        let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") else {
            return Self { file: None };
        };
        if runtime.is_empty() || !Path::new(&runtime).is_dir() {
            return Self { file: None };
        }
        let lock_path = Path::new(&runtime).join(format!("{PROG}.lock"));
        let file = match OpenOptions::new().create(true).write(true).truncate(false).open(&lock_path)
        {
            Ok(f) => f,
            Err(e) => {
                log_msg(&format!("lock: {e}"));
                return Self { file: None };
            }
        };
        let fd = file.as_raw_fd();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Self { file: Some(file) };
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                if Instant::now() >= deadline {
                    log_msg("lock: 30 秒待っても空かないので、そのまま進む");
                    return Self { file: Some(file) };
                }
                std::thread::sleep(Duration::from_millis(100));
            } else {
                log_msg(&format!("lock: {err}"));
                return Self { file: Some(file) };
            }
        }
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        let _ = self.file.take();
    }
}

fn restart_qt_services() {
    if let Some(cp) = run_cmd(
        &[
            "systemctl",
            "--user",
            "--no-block",
            "try-restart",
            "copyq.service",
        ],
        15,
    ) {
        if cp.status != 0 {
            log_msg(&format!("copyq.service を起こし直せない: {}", cp.stderr.trim()));
        }
    }
}

fn reload_fcitx() {
    let Some(owner) = run_cmd(
        &[
            "gdbus",
            "call",
            "--session",
            "--dest",
            "org.freedesktop.DBus",
            "--object-path",
            "/org/freedesktop/DBus",
            "--method",
            "org.freedesktop.DBus.NameHasOwner",
            "org.fcitx.Fcitx5",
        ],
        5,
    ) else {
        return;
    };
    if owner.status != 0 || !owner.stdout.contains("true") {
        return;
    }
    if let Some(cp) = run_cmd(
        &[
            "gdbus",
            "call",
            "--session",
            "--dest",
            "org.fcitx.Fcitx5",
            "--object-path",
            "/controller",
            "--method",
            "org.fcitx.Fcitx.Controller1.ReloadAddonConfig",
            "classicui",
        ],
        5,
    ) {
        if cp.status != 0 {
            log_msg(&format!(
                "fcitx5 に classicui を読み直させられない: {}",
                cp.stderr.trim()
            ));
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        if first == "-h" || first == "--help" {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        if first == "--cache-size" {
            if args.len() > 1 {
                log_msg(USAGE);
                return ExitCode::from(2);
            }
            let stats = measure_appearance_caches();
            let payload = serde_json::json!({
                "bytes": stats.freed_bytes,
                "dirs": stats.removed_dirs,
                "files": stats.removed_files,
            });
            println!("{payload}");
            return ExitCode::SUCCESS;
        }
        if first == "--clear-cache" {
            let json_out = match args.get(1).map(String::as_str) {
                None => false,
                Some("--json") if args.len() == 2 => true,
                _ => {
                    log_msg(USAGE);
                    return ExitCode::from(2);
                }
            };
            let _lock = FlockGuard::acquire();
            let cleared = clear_appearance_caches();

            // Rebuild normalized fallback icons so default app icons remain uniform.
            let norm_primary = vec![
                "Ringo-Icons-Base-Dark".to_string(),
                "Ringo-Icons-Base-Light".to_string(),
            ];
            if let Err(e) = run_normalize(
                &default_desktop_dirs(),
                &default_icon_dirs(),
                &default_pixmap_dirs(),
                &norm_primary,
                &default_output_dir(),
                &default_state_file(),
            ) {
                log_msg(&format!("normalize-app-icons rebuild: {e}"));
            }

            let rebuilt_mode = current_mode();
            if let Some(ref mode) = rebuilt_mode {
                let mut result = apply_mode(mode, None);
                if std::env::var_os("RINGO_APPEARANCE_ACCENT_ASSETS")
                    .is_some_and(|v| !v.is_empty())
                {
                    sync_icons_if_not_multicolor(&mut result);
                }
                if result.kinds.contains("qt") {
                    restart_qt_services();
                }
                if result.host_fcitx_changed {
                    reload_fcitx();
                }
                if result.host_ghostty_changed {
                    desktop_tools_rs::console_theme::reload_running_ghostty();
                }
                if result.host_opencode_changed {
                    desktop_tools_rs::opencode_theme::reload_running_opencode();
                }
            }

            let remaining = measure_appearance_caches();
            if json_out {
                let payload = serde_json::json!({
                    "freed_bytes": cleared.freed_bytes,
                    "removed_dirs": cleared.removed_dirs,
                    "removed_files": cleared.removed_files,
                    "remaining_bytes": remaining.freed_bytes,
                    "rebuilt_mode": rebuilt_mode,
                });
                println!("{payload}");
            } else {
                println!(
                    "{PROG}: キャッシュを削除しました ({} フォルダ, {} ファイル, {} bytes 解放)",
                    cleared.removed_dirs, cleared.removed_files, cleared.freed_bytes
                );
            }
            return ExitCode::SUCCESS;
        }
    }

    if args.len() > 1 {
        log_msg(USAGE);
        return ExitCode::from(2);
    }
    if let Some(arg) = args.first() {
        if arg != "light" && arg != "dark" {
            log_msg(&format!("不正な引数 {arg:?}。{USAGE}"));
            return ExitCode::from(2);
        }
    }

    let _lock = FlockGuard::acquire();
    let mode = match args.first() {
        Some(m) => m.clone(),
        None => match current_mode() {
            Some(m) => m,
            None => {
                log_msg("外観を決められないので何も変えない");
                return ExitCode::SUCCESS;
            }
        },
    };

    let mut result = apply_mode(&mode, None);
    if std::env::var_os("RINGO_APPEARANCE_ACCENT_ASSETS")
        .is_some_and(|v| !v.is_empty())
    {
        sync_icons_if_not_multicolor(&mut result);
    }
    if result.kinds.contains("qt") {
        restart_qt_services();
    }
    if result.host_fcitx_changed {
        reload_fcitx();
    }
    if result.host_ghostty_changed {
        desktop_tools_rs::console_theme::reload_running_ghostty();
    }
    if result.host_opencode_changed {
        desktop_tools_rs::opencode_theme::reload_running_opencode();
    }

    if !result.changed.is_empty() {
        println!(
            "{PROG}: {mode}: {} 個のファイルを書き換えた",
            result.changed.len()
        );
    }
    ExitCode::SUCCESS
}
