//! Chromium app-mode launcher for YouTube Desktop (`org.nixos.YouTubeDesktop`).

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use web_launchers_rs::{
    StandardAppSpec, install_native_messaging_host, run_standard_app_with_prepare,
};

const YOUTUBE_EXT_ORIGIN: &str = "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/";
const YOUTUBE_THEME_HOST_NAME: &str = "org.ringo.youtube_theme";

fn main() -> ExitCode {
    let ext = std::env::var("YOUTUBE_EXTENSION_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "@extension@".to_string());
    let ambient = std::env::var("YOUTUBE_AMBIENT_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "@ambient@".to_string());
    let theme_host = std::env::var("YOUTUBE_THEME_HOST_BIN")
        .ok()
        .filter(|s| !s.is_empty());
    let ext_list = format!("{ext},{ambient}");

    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    run_standard_app_with_prepare(
        StandardAppSpec {
            prog: "youtube-desktop",
            version: "1.0.16",
            app_name: "nixos-youtube-desktop",
            app_class: "org.nixos.YouTubeDesktop",
            app_url: "https://www.youtube.com/?hl=ja&gl=JP",
            window_size: "1600,1000",
            chromium_env: "CHROMIUM_BIN",
            chromium_fallback: "@chromium@",
            extra_args: vec![
                "--lang=ja".to_string(),
                "--accept-lang=ja-JP,ja,en".to_string(),
                format!("--load-extension={ext_list}"),
                format!("--disable-extensions-except={ext_list}"),
            ],
            retire_legacy_ext: false,
            refuse_symlinks: true,
        },
        &args,
        move |profile| {
            if let Some(host_bin) = theme_host.as_deref() {
                if Path::new(host_bin).is_absolute() && host_bin != "@theme-host@" {
                    install_native_messaging_host(
                        profile,
                        YOUTUBE_THEME_HOST_NAME,
                        "Ringo desktop appearance & Liquid Glass theme bridge for YouTube",
                        host_bin,
                        YOUTUBE_EXT_ORIGIN,
                        true,
                    )?;
                }
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use web_launchers_rs::{StandardAppSpec, build_standard_command};

    #[test]
    fn youtube_command_includes_extensions_and_japanese_locale() {
        let ext_list = "/ext,/ambient";
        let spec = StandardAppSpec {
            prog: "youtube-desktop",
            version: "1.0.16",
            app_name: "nixos-youtube-desktop",
            app_class: "org.nixos.YouTubeDesktop",
            app_url: "https://www.youtube.com/?hl=ja&gl=JP",
            window_size: "1600,1000",
            chromium_env: "CHROMIUM_BIN",
            chromium_fallback: "@chromium@",
            extra_args: vec![
                "--lang=ja".to_string(),
                "--accept-lang=ja-JP,ja,en".to_string(),
                format!("--load-extension={ext_list}"),
                format!("--disable-extensions-except={ext_list}"),
            ],
            retire_legacy_ext: false,
            refuse_symlinks: true,
        };
        let cmd = build_standard_command(&spec, "/bin/chromium", Path::new("/tmp/yt-profile"));
        assert!(cmd.contains(&"--lang=ja".to_string()));
        assert!(cmd.contains(&"--accept-lang=ja-JP,ja,en".to_string()));
        assert!(cmd.contains(&"--window-size=1600,1000".to_string()));
        assert!(cmd.contains(&"--load-extension=/ext,/ambient".to_string()));
        assert!(cmd.contains(&"--disable-extensions-except=/ext,/ambient".to_string()));
    }
}
