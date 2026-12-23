//! GUI sudo askpass helper for OpenCode (`opencode-askpass`).

use std::env;
use std::os::unix::process::CommandExt;
use std::process::{self, Command};

fn normalize_summary(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let collapsed = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let first_64: String = chars.by_ref().take(64).collect();
    if chars.next().is_some() {
        let trimmed: String = first_64.chars().take(61).collect();
        format!("{trimmed}...")
    } else {
        first_64
    }
}

fn build_title() -> String {
    let raw = env::var("OPENCODE_SUDO_ARGV")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("OPENCODE_SUDO_COMMAND").ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let summary = normalize_summary(&raw);
    if summary.is_empty() {
        "OpenCode 管理者認証 (パスワードと承認)".to_string()
    } else {
        format!("OpenCode 管理者認証 (パスワードと承認): {summary}")
    }
}

fn main() {
    let has_display = env::var("DISPLAY").map(|s| !s.is_empty()).unwrap_or(false)
        || env::var("WAYLAND_DISPLAY")
            .map(|s| !s.is_empty())
            .unwrap_or(false);
    if !has_display {
        eprintln!("OpenCode: グラフィカルセッションが見つからないため、管理者認証ポップアップを表示できません。");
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

    let title = build_title();
    let zenity = env::var("OPENCODE_ZENITY_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "zenity".to_string());

    let err = Command::new(&zenity)
        .args([
            "--password",
            "--title",
            &title,
            "--timeout",
            "120",
            "--ok-label",
            "承認",
            "--cancel-label",
            "キャンセル",
        ])
        .exec();
    eprintln!("opencode-askpass: failed to exec {zenity}: {err}");
    process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_truncates_sudo_command_summary() {
        assert_eq!(normalize_summary("  ls   -la\n/tmp\t "), "ls -la /tmp");
        let long = "x".repeat(80);
        let truncated = normalize_summary(&long);
        assert_eq!(truncated.chars().count(), 64);
        assert!(truncated.ends_with("..."));
    }
}
