//! Spotify Soloist 公式再生バイナリの NIX_LD ラッパー (`pkgs/cliamp-support/soloist-tools.nix` の Rust 置換)。

use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{self, Command};

fn soloist_data_home() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_DATA_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local").join("share")
}

fn resolve_soloist_binary() -> PathBuf {
    if let Ok(override_path) = env::var("SOLOIST_BIN_OVERRIDE") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    soloist_data_home()
        .join("cliamp-music")
        .join("soloist")
        .join("soloist")
}

fn is_executable(path: &PathBuf) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

fn normalize_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter()
        .map(|arg| match arg.to_str() {
            Some("--session-dir") => OsString::from("--data-dir"),
            Some("set-key") => OsString::from("setup-api-key"),
            Some("pair") => OsString::from("--pair"),
            _ => arg,
        })
        .collect()
}

fn main() {
    // 資格情報や一時ファイルが他ユーザーから読めないように制限する。
    unsafe {
        libc::umask(0o077);
    }

    let bin = resolve_soloist_binary();
    if !is_executable(&bin) {
        eprintln!("Spotify Soloist がまだ入っていません。ミュージックの設定からセットアップしてください。");
        process::exit(127);
    }

    let keep_env = env::var_os("SOLOIST_WRAPPER_KEEP_ENV").is_some_and(|v| v == "1");
    if !keep_env {
        // programs.nix-ld がシステム全体の NIX_LD_LIBRARY_PATH を設定しているため、
        // 既存の値を維持すると pipewire/pulse が見つからず再生に失敗する。必ず上書きする。
        if let Some(nix_ld) = option_env!("SOLOIST_NIX_LD") {
            if !nix_ld.is_empty() {
                env::set_var("NIX_LD", nix_ld);
            }
        }
        if let Some(lib_path) = option_env!("SOLOIST_NIX_LD_LIBRARY_PATH") {
            if !lib_path.is_empty() {
                env::set_var("NIX_LD_LIBRARY_PATH", lib_path);
            }
        }
        if env::var_os("SSL_CERT_FILE").is_none() {
            if let Some(cert) = option_env!("SOLOIST_SSL_CERT_FILE") {
                if !cert.is_empty() {
                    env::set_var("SSL_CERT_FILE", cert);
                }
            }
        }
    }

    let normalized = normalize_args(env::args_os().skip(1));
    let err = Command::new(&bin).args(&normalized).exec();
    eprintln!("cliamp-music-soloist: {} の起動に失敗しました: {err}", bin.display());
    process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::normalize_args;
    use std::ffi::OsString;

    #[test]
    fn normalizes_legacy_setup_arguments() {
        let out = normalize_args([
            OsString::from("--session-dir"),
            OsString::from("/tmp/s"),
            OsString::from("set-key"),
        ]);
        assert_eq!(out, vec!["--data-dir", "/tmp/s", "setup-api-key"]);

        let pair = normalize_args([
            OsString::from("--session-dir"),
            OsString::from("/tmp/s"),
            OsString::from("pair"),
            OsString::from("--device-name"),
            OsString::from("ミュージック"),
        ]);
        assert_eq!(
            pair,
            vec!["--data-dir", "/tmp/s", "--pair", "--device-name", "ミュージック"]
        );
    }
}
