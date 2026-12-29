//! 導入済みブラウザのプロフィールを検出し、yt-dlp `--cookies-from-browser` 候補を作る。

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserOption {
    pub label: String,
    pub spec: String,
    pub detail: String,
}

/// ホームディレクトリ配下から利用可能なブラウザの Cookie 取得先候補を列挙する。
pub fn discover_browser_options(home: &Path) -> Vec<BrowserOption> {
    let mut options = vec![BrowserOption {
        label: "使わない（標準・ログイン不要）".to_string(),
        spec: String::new(),
        detail: "通常の検索・再生はログイン不要です".to_string(),
    }];

    let candidates: &[(&str, &str, &str, bool, bool)] = &[
        (
            "Google Chrome（Flatpak）",
            ".var/app/com.google.Chrome/config/google-chrome",
            "chrome",
            true,
            false,
        ),
        (
            "Chromium（Flatpak）",
            ".var/app/org.chromium.Chromium/config/chromium",
            "chromium",
            true,
            false,
        ),
        (
            "Brave（Flatpak）",
            ".var/app/com.brave.Browser/config/BraveSoftware/Brave-Browser",
            "brave",
            true,
            false,
        ),
        (
            "Firefox（Flatpak）",
            ".var/app/org.mozilla.firefox/.mozilla/firefox",
            "firefox",
            true,
            true,
        ),
        ("Google Chrome", ".config/google-chrome", "chrome", false, false),
        ("Chromium", ".config/chromium", "chromium", false, false),
        (
            "Brave",
            ".config/BraveSoftware/Brave-Browser",
            "brave",
            false,
            false,
        ),
        ("Vivaldi", ".config/vivaldi", "vivaldi", false, false),
        ("Microsoft Edge", ".config/microsoft-edge", "edge", false, false),
        ("Firefox", ".mozilla/firefox", "firefox", false, true),
    ];

    for &(label, rel, engine, include_path, require_profiles_ini) in candidates {
        let dir = home.join(rel);
        let present = if require_profiles_ini {
            dir.join("profiles.ini").is_file()
        } else {
            dir.is_dir()
        };
        if !present {
            continue;
        }
        let spec = if include_path {
            format!("{engine}:{}", dir.display())
        } else {
            engine.to_string()
        };
        let detail = if include_path {
            dir.display().to_string()
        } else {
            format!("標準プロファイル ({})", dir.display())
        };
        options.push(BrowserOption {
            label: label.to_string(),
            spec,
            detail,
        });
    }

    options
}

/// 現在の `cookies_from` 設定値に対応する人間向けの表示名を返す。
pub fn friendly_cookies_label(spec: &str, options: &[BrowserOption]) -> String {
    let trimmed = spec.trim();
    if let Some(found) = options.iter().find(|o| o.spec == trimmed) {
        return found.label.clone();
    }
    if trimmed.is_empty() {
        return "使わない（標準・ログイン不要）".to_string();
    }
    if trimmed.chars().count() > 36 {
        let head: String = trimmed.chars().take(35).collect();
        format!("カスタム ({head}…)")
    } else {
        format!("カスタム ({trimmed})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn discovers_flatpak_and_native_browsers_with_default_first() {
        let home = std::env::temp_dir().join(format!(
            "cliamp-music-browser-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();

        let empty = discover_browser_options(&home);
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].spec, "");

        let fp_chrome = home.join(".var/app/com.google.Chrome/config/google-chrome");
        fs::create_dir_all(&fp_chrome).unwrap();
        let native_chromium = home.join(".config/chromium");
        fs::create_dir_all(&native_chromium).unwrap();
        // Firefox without profiles.ini should be ignored
        fs::create_dir_all(home.join(".mozilla/firefox")).unwrap();

        let opts = discover_browser_options(&home);
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[1].label, "Google Chrome（Flatpak）");
        assert_eq!(opts[1].spec, format!("chrome:{}", fp_chrome.display()));
        assert_eq!(opts[2].label, "Chromium");
        assert_eq!(opts[2].spec, "chromium");

        assert_eq!(
            friendly_cookies_label(&opts[1].spec, &opts),
            "Google Chrome（Flatpak）"
        );
        assert_eq!(friendly_cookies_label("", &opts), "使わない（標準・ログイン不要）");
        assert_eq!(friendly_cookies_label("vivaldi", &opts), "カスタム (vivaldi)");

        let _ = fs::remove_dir_all(&home);
    }
}
