//! Fan Studio privileged runtime systemd service installer (paired with `apps/services-rs/crates/fan-studio-daemon`).

mod fan_hw;
mod sha256;

use std::env;
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{symlink, DirBuilderExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use serde_json::Value;

use crate::fan_hw::hardware_snapshot;

const UNIT_MARKER: &str = "# Fan Studio managed unit";
const RUNTIME_UNIT_PATH: &str = "/run/systemd/system/fan-studio.service";
const ETC_UNIT_PATH: &str = "/etc/systemd/system/fan-studio.service";
const PROBE_HWMON_MODULES: &[&str] = &[
    "nct6775",
    "nct6683",
    "it87",
    "f71882fg",
    "w83627ehf",
    "w83627hf",
    "asus-ec-sensors",
    "dell-smm-hwmon",
];

fn env_or(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn clean_env() -> [(&'static str, &'static str); 3] {
    [
        ("PATH", "/run/current-system/sw/bin:/run/wrappers/bin"),
        ("HOME", "/root"),
        ("LANG", "C.UTF-8"),
    ]
}

fn run_checked(prog: &str, args: &[&str]) {
    let mut cmd = Command::new(prog);
    cmd.args(args).env_clear();
    for (k, v) in clean_env() {
        cmd.env(k, v);
    }
    match cmd.status() {
        Ok(st) if st.success() => {}
        _ => {
            eprintln!("コマンド失敗: {prog} {}", args.join(" "));
            std::process::exit(1);
        }
    }
}

fn has_controllable_fans(snap: &Value) -> bool {
    snap.get("controls")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
}

fn try_modprobe(prog: &str, module: &str) -> bool {
    let mut cmd = Command::new(prog);
    cmd.arg(module)
        .env_clear()
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in clean_env() {
        cmd.env(k, v);
    }
    cmd.status().is_ok_and(|s| s.success())
}

fn check_runtime_unit() -> (Option<String>, bool) {
    let p = Path::new(RUNTIME_UNIT_PATH);
    let Ok(meta) = fs::symlink_metadata(p) else {
        return (None, false);
    };
    if !meta.file_type().is_symlink() {
        eprintln!("エラー: 既存のランタイムユニットはシンボリックリンクではありません");
        std::process::exit(1);
    }
    let Ok(target) = fs::canonicalize(p) else {
        eprintln!("エラー: 既存のランタイムユニットのターゲットはファイルではありません");
        std::process::exit(1);
    };
    let target_s = target.to_string_lossy().into_owned();
    if !target_s.starts_with("/nix/store/") {
        eprintln!("エラー: 既存のランタイムユニットはNix storeを指していません");
        std::process::exit(1);
    }
    if !target.is_file() {
        eprintln!("エラー: 既存のランタイムユニットのターゲットはファイルではありません");
        std::process::exit(1);
    }
    let Ok(file) = fs::File::open(&target) else {
        eprintln!("エラー: 既存のランタイムユニットを読み取れません");
        std::process::exit(1);
    };
    let mut first = String::new();
    if BufReader::new(file).read_line(&mut first).is_err() || first.trim() != UNIT_MARKER {
        eprintln!("エラー: 既存のランタイムユニットのマーカーが一致しません");
        std::process::exit(1);
    }
    (Some(target_s), true)
}

fn check_foreign_service(systemctl: &str) {
    let mut cmd = Command::new(systemctl);
    cmd.args(["show", "--property=FragmentPath", "--value", "fan-studio.service"])
        .env_clear()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in clean_env() {
        cmd.env(k, v);
    }
    let Ok(out) = cmd.output() else {
        eprintln!("エラー: サービスフラグメントの確認に失敗しました");
        std::process::exit(1);
    };
    let frag = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !frag.is_empty() {
        let (target, owned) = check_runtime_unit();
        if !owned {
            eprintln!("エラー: 外部のサービスフラグメントが検出されました");
            std::process::exit(1);
        }
        let Ok(canon) = fs::canonicalize(&frag) else {
            eprintln!("エラー: 外部のサービスフラグメントが検出されました");
            std::process::exit(1);
        };
        if Some(canon.to_string_lossy().into_owned()) != target {
            eprintln!("エラー: 外部のサービスフラグメントが検出されました");
            std::process::exit(1);
        }
    }
}

fn main() -> ExitCode {
    if env::args().nth(1).is_some() {
        eprintln!("エラー: 引数は受け付けません");
        return ExitCode::from(1);
    }
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("エラー: root権限が必要です");
        return ExitCode::from(1);
    }
    let exe_in_store = env::current_exe()
        .ok()
        .and_then(|p| fs::canonicalize(p).ok())
        .is_some_and(|p| p.to_string_lossy().starts_with("/nix/store/"));
    if !exe_in_store {
        eprintln!("エラー: 実行ファイルがNix store外にあります");
        return ExitCode::from(1);
    }

    let unit_path = env_or("FAN_STUDIO_UNIT_PATH", "");
    let modprobe_path = env_or("FAN_STUDIO_MODPROBE_BIN", "/run/current-system/sw/bin/modprobe");
    let systemctl_path = env_or("FAN_STUDIO_SYSTEMCTL_BIN", "/run/current-system/sw/bin/systemctl");

    if fs::symlink_metadata(ETC_UNIT_PATH).is_ok() {
        eprintln!("Ringoで管理済みのサービスはRingo設定から更新してください");
        return ExitCode::from(1);
    }
    let (_target, owned) = check_runtime_unit();
    check_foreign_service(&systemctl_path);

    let up = PathBuf::from(&unit_path);
    if !up.is_file() {
        eprintln!("エラー: ユニットファイルが見つかりません");
        return ExitCode::from(1);
    }
    let mut first = String::new();
    match fs::File::open(&up).and_then(|f| BufReader::new(f).read_line(&mut first)) {
        Ok(_) if first.trim() == UNIT_MARKER => {}
        _ => {
            eprintln!("エラー: ユニットマーカーが一致しません");
            return ExitCode::from(1);
        }
    }

    let hwmon_path = Path::new("/sys/class/hwmon");
    let mut snap = hardware_snapshot(hwmon_path);
    if !has_controllable_fans(&snap) {
        for module in PROBE_HWMON_MODULES {
            if try_modprobe(&modprobe_path, module) {
                snap = hardware_snapshot(hwmon_path);
                if has_controllable_fans(&snap) {
                    break;
                }
            }
        }
    }

    if !has_controllable_fans(&snap) {
        eprintln!("制御可能な PWM ファンコントローラーが見つかりませんでした（ACPI/EC によりファームウェア制御のみ、または未対応のハードウェアです）");
        return ExitCode::from(1);
    }

    if owned {
        let mut st_cmd = Command::new(&systemctl_path);
        st_cmd.args(["stop", "fan-studio.service"]).env_clear();
        for (k, v) in clean_env() {
            st_cmd.env(k, v);
        }
        if !st_cmd.status().is_ok_and(|s| s.success()) {
            eprintln!("エラー: 既存のサービスを停止できません");
            return ExitCode::from(1);
        }
    }

    let runtime_dir = Path::new("/run/systemd/system");
    let _ = DirBuilder::new().recursive(true).mode(0o755).create(runtime_dir);
    let stage_dir = runtime_dir.join(format!(".fan-studio-{}", std::process::id()));
    let _ = fs::create_dir(&stage_dir);
    let stage_file = stage_dir.join("fan-studio.service");
    let res = symlink(&unit_path, &stage_file).and_then(|_| fs::rename(&stage_file, RUNTIME_UNIT_PATH));
    let _ = fs::remove_dir_all(&stage_dir);
    if res.is_err() {
        eprintln!("エラー: サービスユニットを配置できません");
        return ExitCode::from(1);
    }

    run_checked(&systemctl_path, &["daemon-reload"]);
    run_checked(&systemctl_path, &["enable", "--runtime", "--now", "fan-studio.service"]);

    let mut active_cmd = Command::new(&systemctl_path);
    active_cmd
        .args(["is-active", "--quiet", "fan-studio.service"])
        .env_clear();
    for (k, v) in clean_env() {
        active_cmd.env(k, v);
    }
    if !active_cmd.status().is_ok_and(|s| s.success()) {
        eprintln!("エラー: サービスが起動しません");
        return ExitCode::from(1);
    }

    println!("Fan Studioは現在のブートセッションでのみ有効です。");
    println!("永続的な有効化には、システム設定の「SPモード」からファン制御を有効化するか、desktop/ringo/modules/fan-studio.nixを設定してください。");
    ExitCode::SUCCESS
}
