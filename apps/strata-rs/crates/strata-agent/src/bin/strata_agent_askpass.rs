//! `strata-agent-askpass`: GUI sudo askpass helper for Strata agent commands.

use std::env;
use std::os::unix::process::CommandExt;
use std::process::{self, Command};

fn main() {
    let has_display = env::var("DISPLAY").map(|s| !s.is_empty()).unwrap_or(false)
        || env::var("WAYLAND_DISPLAY")
            .map(|s| !s.is_empty())
            .unwrap_or(false);
    if !has_display {
        eprintln!(
            "Strata: グラフィカル環境が検出されません。ディスプレイセッションを起動してください。"
        );
        process::exit(1);
    }

    for var in [
        "LD_LIBRARY_PATH",
        "GTK_PATH",
        "GTK_IM_MODULE_FILE",
        "GI_TYPELIB_PATH",
        "GTK_IM_MODULE",
    ] {
        unsafe { env::remove_var(var) };
    }
    unsafe { env::set_var("GSK_RENDERER", "cairo") };

    let zenity = env::var("STRATA_ZENITY_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "zenity".to_string());

    let err = Command::new(&zenity)
        .args([
            "--password",
            "--title",
            "Strata 管理者認証（管理者権限が必要です）",
            "--timeout",
            "120",
            "--ok-label",
            "OK",
            "--cancel-label",
            "キャンセル",
        ])
        .exec();
    eprintln!("strata-agent-askpass: failed to exec {zenity}: {err}");
    process::exit(1);
}
