//! Native `strata` CLI entrypoint.

use serde_json::Value;
use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use strata_cli::http_local::request_http;
use strata_cli::paths::strata_source_dir;
use strata_cli::release::run_default_release;
use strata_cli::model_config::MODEL_FAMILY_LABEL;

const STRATA_HOST: &str = "127.0.0.1";
const STRATA_PORT: u16 = 8080;
const STRATA_URL: &str = "http://127.0.0.1:8080";

fn message(msg: &str) {
    println!("{msg}");
    let has_gui = env::var("DISPLAY").map(|s| !s.is_empty()).unwrap_or(false)
        || env::var("WAYLAND_DISPLAY")
            .map(|s| !s.is_empty())
            .unwrap_or(false);
    if has_gui {
        let _ = Command::new("notify-send")
            .args(["--app-name=Strata", "--icon=strata", "Strata", msg])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn health_ok(require_loaded: bool) -> bool {
    let Ok(resp) = request_http(
        STRATA_HOST,
        STRATA_PORT,
        "GET",
        "/health",
        None,
        None,
        Duration::from_secs(2),
        65_536,
    ) else {
        return false;
    };
    if resp.status != 200 {
        return false;
    }
    let Ok(val) = resp.json() else {
        return false;
    };
    let is_strata = val.get("service").and_then(Value::as_str) == Some("strata");
    let status_ok = val.get("status").and_then(Value::as_str) == Some("ok");
    let loaded_ok = !require_loaded || val.get("loaded").and_then(Value::as_bool) == Some(true);
    is_strata && status_ok && loaded_ok
}

fn service_active_state() -> String {
    Command::new("systemctl")
        .args(["--user", "show", "strata.service", "--property=ActiveState", "--value"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn start_server() -> Result<(), ()> {
    let ok = Command::new("systemctl")
        .args(["--user", "start", "strata.service"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        message("Strataを起動できませんでした。strata logs で詳細を確認できます。");
        return Err(());
    }
    Ok(())
}

fn open_chat() -> i32 {
    if start_server().is_err() {
        return 1;
    }
    if !health_ok(true) {
        message("モデルを読み込んでいます。チャット画面で進行状況を確認できます。初回は数分かかります。");
    }
    let deadline = Instant::now() + Duration::from_secs(600);
    while Instant::now() < deadline {
        let state = service_active_state();
        if state != "active" && state != "activating" {
            message("Strataの起動が停止しました。strata logs で詳細を確認できます。");
            return 1;
        }
        if health_ok(false) {
            let err = Command::new("xdg-open").arg(STRATA_URL).exec();
            eprintln!("strata: failed to exec xdg-open: {err}");
            return 1;
        }
        thread::sleep(Duration::from_secs(2));
    }
    message("チャット画面の起動に時間がかかっています。strata logs で状態を確認してください。");
    1
}

fn run_version() -> i32 {
    let source_ver = env::var("STRATA_SOURCE_VERSION").unwrap_or_else(|_| "unknown".to_string());
    let engine_ver = env::var("STRATA_ENGINE_VERSION").unwrap_or_else(|_| "unknown".to_string());
    println!("Strata {source_ver} ({MODEL_FAMILY_LABEL} engine {engine_ver})");

    let source = strata_source_dir();
    let engine_path = source.join("engine/strata");
    let build_json = engine_path
        .parent()
        .map(|p| p.join("BUILD.json"))
        .unwrap_or_else(|| PathBuf::from("BUILD.json"));

    let mut lib_dirs: Vec<String> = Vec::new();
    if build_json.is_file() {
        let raw = match fs::read_to_string(&build_json) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Error reading BUILD.json: {e}");
                return 1;
            }
        };
        let data: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Error reading BUILD.json: {e}");
                return 1;
            }
        };
        if let Some(arr) = data.get("lib_dirs") {
            let Some(items) = arr.as_array() else {
                eprintln!("Error: BUILD.json lib_dirs must be a list of strings");
                return 1;
            };
            for item in items {
                let Some(s) = item.as_str() else {
                    eprintln!("Error: BUILD.json lib_dirs must be a list of strings");
                    return 1;
                };
                let p = Path::new(s);
                let resolved = if p.is_absolute() {
                    p.to_path_buf()
                } else if let Some(parent) = engine_path.parent() {
                    parent.join(p)
                } else {
                    p.to_path_buf()
                };
                if resolved.is_dir() {
                    lib_dirs.push(resolved.to_string_lossy().into_owned());
                }
            }
        }
    }

    if !lib_dirs.is_empty() {
        let mut new_ld = lib_dirs.join(":");
        if let Ok(cur) = env::var("LD_LIBRARY_PATH")
            && !cur.is_empty()
        {
            new_ld.push(':');
            new_ld.push_str(&cur);
        }
        unsafe { env::set_var("LD_LIBRARY_PATH", new_ld) };
    }

    let runtime_bin = env::var("STRATA_RUNTIME_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "strata-runtime".to_string());
    for extra_rel in [
        "engine/q4-lite/strata",
        "engine/strata-q4-lite",
        "engine/glimmer/strata-glimmer",
    ] {
        let extra_engine = source.join(extra_rel);
        if extra_engine.is_file() {
            match Command::new(&runtime_bin)
                .arg(&extra_engine)
                .arg("--version")
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => return status.code().unwrap_or(1),
                Err(e) => {
                    eprintln!("strata: {}: {e}", extra_engine.display());
                    return 1;
                }
            }
        }
    }
    let err = Command::new(&runtime_bin)
        .arg(&engine_path)
        .arg("--version")
        .exec();
    eprintln!("strata: failed to exec {runtime_bin}: {err}");
    127
}

fn workspace_bin() -> String {
    env::var("STRATA_WORKSPACE_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "strata-agent-workspace".to_string())
}

fn run_workspace(rest: &[String]) -> i32 {
    let bin = workspace_bin();
    if let Some(target) = rest.first() {
        let ok = Command::new(&bin)
            .arg(target)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return 1;
        }
        let _ = Command::new("systemctl")
            .args(["--user", "restart", "strata.service"])
            .status();
        message("作業フォルダーを変更しました。新しいチャットで作業を依頼してください。");
        open_chat()
    } else {
        let out = match Command::new(&bin).output() {
            Ok(o) if o.status.success() => o,
            Ok(o) => {
                eprint!("{}", String::from_utf8_lossy(&o.stderr));
                return o.status.code().unwrap_or(1);
            }
            Err(e) => {
                eprintln!("strata: failed to invoke {bin}: {e}");
                return 1;
            }
        };
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let err = Command::new("xdg-open").arg(&path).exec();
        eprintln!("strata: failed to exec xdg-open: {err}");
        127
    }
}

fn print_help() {
    println!("Usage: strata [open|web|start|stop|restart|status|logs|workspace [PATH]|release|version]");
    println!("models: Qwen4-35B-A3B GSQ-RCO-Q4_K_S, Qwen4-35B-A3B Enpitsu-JA v2.1, Meta Muse-Glimmer 1.5 30B GSQ-RCO-IQ3_S");
    println!("web (open): ブラウザーで従来のWebUIを開きます。通常の操作画面はOpenCodeです。");
    println!("workspace: 作業フォルダーを開きます。PATH を指定すると作業対象を変更して再起動します。");
    println!("release: アイドル状態の Strata の GPU メモリを解放します。");
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("open");

    let code = match cmd {
        "open" | "web" => open_chat(),
        "version" | "--version" => run_version(),
        "workspace" => run_workspace(&args[1..]),
        "start" => {
            if start_server().is_err() {
                1
            } else {
                message("Strataを起動しました。OpenCodeから接続できます（strata web でブラウザーのWebUIも開けます）。");
                0
            }
        }
        "stop" => {
            let ok = Command::new("systemctl")
                .args(["--user", "stop", "strata.service"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                message("Strataを停止しました。モデルのRAMとVRAMを解放しました。");
                0
            } else {
                1
            }
        }
        "restart" => {
            let ok = Command::new("systemctl")
                .args(["--user", "restart", "strata.service"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                message("Strataを再起動しています。起動後にOpenCodeから接続できます。");
                0
            } else {
                1
            }
        }
        "status" => {
            let err = Command::new("systemctl")
                .args(["--user", "status", "strata.service", "--no-pager"])
                .exec();
            eprintln!("strata: failed to exec systemctl: {err}");
            127
        }
        "logs" => {
            let err = Command::new("journalctl")
                .args(["--user", "--unit=strata.service", "--follow", "--lines=80"])
                .exec();
            eprintln!("strata: failed to exec journalctl: {err}");
            127
        }
        "release" | "release-for-win11" => match run_default_release() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        "help" | "--help" | "-h" => {
            print_help();
            0
        }
        _ => {
            eprintln!("Usage: strata [open|web|start|stop|restart|status|logs|workspace [PATH]|release|version]");
            2
        }
    };
    process::exit(code);
}
