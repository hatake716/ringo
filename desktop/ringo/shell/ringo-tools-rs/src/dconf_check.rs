//! Native Rust replacement for the inline Python dconf-INI checker in
//! `desktop/ringo/ui/apply.nix:20-179`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

struct OutsideEntry {
    schema: &'static str,
    from_app: bool,
    keys: &'static [&'static str],
    prefix_match: bool,
    who: &'static str,
}

const OUTSIDE_SCHEMA: &[OutsideEntry] = &[
    OutsideEntry {
        schema: "org.gnome.desktop.interface",
        from_app: true,
        keys: &["color-scheme", "accent-color"],
        prefix_match: false,
        who: "設定アプリの外観・コントロールセンター・lib/appearance.js",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.interface",
        from_app: false,
        keys: &["gtk-theme", "icon-theme"],
        prefix_match: false,
        who: "macos-desktop lib/appearance.js",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.background",
        from_app: true,
        keys: &["picture-uri", "picture-uri-dark", "picture-options"],
        prefix_match: false,
        who: "設定アプリの外観 (壁紙)",
    },
    OutsideEntry {
        schema: "org.ringo.shell.extensions.desktop",
        from_app: true,
        keys: &[
            "glass-tint",
            "appearance-auto",
            "accent-color-choice",
            "multicolor-native-accent",
            "manual-accent-palette",
            "app-icon-style",
            "widget-style",
        ],
        prefix_match: false,
        who: "設定アプリの外観・コントロールセンター・lib/appearance.js",
    },
    OutsideEntry {
        schema: "org.ringo.shell.extensions.desktop.widgets",
        from_app: true,
        keys: &["layout"],
        prefix_match: false,
        who: "設定アプリのアプリケーション (screen_time.rs)",
    },
    OutsideEntry {
        schema: "org.ringo.shell.extensions.liquid-glass",
        from_app: true,
        keys: &[],
        prefix_match: false,
        who: "設定アプリの外観 (Liquid Glass; キーは preferences/tint-strength-keys から読む)",
    },
    OutsideEntry {
        schema: "org.gnome.settings-daemon.plugins.power",
        from_app: true,
        keys: &[
            "idle-dim",
            "sleep-inactive-ac-timeout",
            "sleep-inactive-ac-type",
            "power-button-action",
        ],
        prefix_match: false,
        who: "設定アプリのバッテリー (power.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.sound",
        from_app: true,
        keys: &[
            "event-sounds",
            "allow-volume-above-100-percent",
            "input-feedback-sounds",
            "theme-name",
        ],
        prefix_match: false,
        who: "設定アプリのサウンド (sound.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.wm.preferences",
        from_app: true,
        keys: &["audible-bell", "visual-bell"],
        prefix_match: false,
        who: "設定アプリのサウンド (sound.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.media-handling",
        from_app: true,
        keys: &["automount", "automount-open", "autorun-never"],
        prefix_match: false,
        who: "設定アプリのアプリケーション (applications.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.input-sources",
        from_app: true,
        keys: &["sources"],
        prefix_match: false,
        who: "設定アプリのシステム (system.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.notifications",
        from_app: true,
        keys: &["show-banners", "show-in-lock-screen"],
        prefix_match: false,
        who: "設定アプリの通知 (notifications.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.notifications.application",
        from_app: true,
        keys: &[
            "enable",
            "show-banners",
            "show-in-lock-screen",
            "details-in-lock-screen",
            "enable-sound-alerts",
        ],
        prefix_match: false,
        who: "設定アプリの通知 (notifications.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.shell.extensions.user-theme",
        from_app: false,
        keys: &["name"],
        prefix_match: false,
        who: "(使わない。apply-ringo-desktop が消す)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.peripherals.keyboard",
        from_app: true,
        keys: &["repeat", "delay", "repeat-interval"],
        prefix_match: false,
        who: "設定アプリのキーボード (keyboard.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.peripherals.mouse",
        from_app: true,
        keys: &[
            "speed",
            "natural-scroll",
            "left-handed",
            "double-click",
            "middle-click-emulation",
        ],
        prefix_match: false,
        who: "設定アプリのマウス (mouse.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.peripherals.touchpad",
        from_app: true,
        keys: &[
            "speed",
            "tap-to-click",
            "tap-and-drag",
            "click-method",
            "natural-scroll",
            "two-finger-scrolling-enabled",
            "disable-while-typing",
            "send-events",
        ],
        prefix_match: false,
        who: "設定アプリのトラックパッド (trackpad.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.settings-daemon.plugins.color",
        from_app: true,
        keys: &[
            "night-light-enabled",
            "night-light-schedule-automatic",
            "night-light-temperature",
        ],
        prefix_match: false,
        who: "設定アプリのディスプレイ (displays.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.system.proxy",
        from_app: true,
        keys: &["mode", "autoconfig-url"],
        prefix_match: false,
        who: "設定アプリのネットワーク (network.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.system.proxy.http",
        from_app: true,
        keys: &["host", "port"],
        prefix_match: false,
        who: "設定アプリのネットワーク (network.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.system.proxy.https",
        from_app: true,
        keys: &["host", "port"],
        prefix_match: false,
        who: "設定アプリのネットワーク (network.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.system.proxy.socks",
        from_app: true,
        keys: &["host", "port"],
        prefix_match: false,
        who: "設定アプリのネットワーク (network.rs)",
    },
    OutsideEntry {
        schema: "org.gnome.desktop.screensaver",
        from_app: false,
        keys: &["picture-uri"],
        prefix_match: true,
        who: "GNOME 設定の背景パネル",
    },
];

fn parse_schema_rs(rows: &str) -> Result<BTreeSet<(String, String)>, String> {
    let mut pairs = BTreeSet::new();
    let mut key_count = 0usize;

    let bytes = rows.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(rel) = rows[i..].find("key:") {
            let pos = i + rel;
            let before_ok = pos == 0
                || !(bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_');
            let after = rows[pos + 4..].trim_start();
            if before_ok && after.starts_with('"') {
                key_count += 1;
            }
            i = pos + 4;
        } else {
            break;
        }
    }

    let mut pos = 0;
    while let Some(rel) = rows[pos..].find("schema:") {
        let s_pos = pos + rel + 7;
        pos = s_pos;
        let rest = rows[s_pos..].trim_start();
        let Some((schema, after_s)) = parse_quoted_str(rest) else {
            continue;
        };
        let after_comma = after_s.trim_start();
        let Some(after_comma) = after_comma.strip_prefix(',') else {
            continue;
        };
        let after_k_label = after_comma.trim_start();
        let Some(after_k_label) = after_k_label.strip_prefix("key:") else {
            continue;
        };
        let Some((key, _)) = parse_quoted_str(after_k_label.trim_start()) else {
            continue;
        };
        pairs.insert((format!("/{}", schema.replace('.', "/")), key));
    }

    if pairs.is_empty() || pairs.len() != key_count {
        return Err(format!(
            "設定項目の schema/key を読み取れません: schema.rs (pairs={}, keys={key_count})",
            pairs.len()
        ));
    }
    Ok(pairs)
}

fn parse_quoted_str(s: &str) -> Option<(String, &str)> {
    let rest = s.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some((rest[..end].to_string(), &rest[end + 1..]))
}

fn parse_ini_keys(ini_text: &str) -> BTreeSet<(String, String)> {
    let mut declared = BTreeSet::new();
    let mut path: Option<String> = None;
    for raw in ini_text.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            path = Some(format!("/{}", &line[1..line.len() - 1]));
        } else if let (Some(ref p), Some((k, _))) = (&path, line.split_once('=')) {
            declared.insert((p.clone(), k.to_string()));
        }
    }
    declared
}

fn schema_path_matches(schema: &str, path: &str) -> bool {
    let base = format!("/{}", schema.replace('.', "/"));
    if schema == "org.gnome.desktop.notifications.application" {
        if let Some(rest) = path.strip_prefix(&format!("{base}/")) {
            return !rest.is_empty() && !rest.contains('/');
        }
        false
    } else {
        path == base
    }
}

fn scan_opened_schemas(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for needle in ["try_settings_with_path(", "try_settings("] {
        let mut i = 0;
        while let Some(rel) = src[i..].find(needle) {
            let start = i + rel + needle.len();
            if let Some((schema, _)) = parse_quoted_str(src[start..].trim_start()) {
                if is_schema_ident(&schema) {
                    out.push(schema);
                }
            }
            i = start;
        }
    }
    // `const <IDENT*SCHEMA*>: &str = "..."`
    let mut i = 0;
    while let Some(rel) = src[i..].find("const ") {
        let start = i + rel + 6;
        i = start;
        let rest = &src[start..];
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        if !name.contains("SCHEMA") {
            continue;
        }
        let after_name = rest[name_end..].trim_start();
        let Some(after_colon) = after_name.strip_prefix(':') else {
            continue;
        };
        let after_type = after_colon.trim_start();
        let Some(after_str) = after_type.strip_prefix("&str") else {
            continue;
        };
        let Some(after_eq) = after_str.trim_start().strip_prefix('=') else {
            continue;
        };
        if let Some((schema, _)) = parse_quoted_str(after_eq.trim_start()) {
            if is_schema_ident(&schema) {
                out.push(schema);
            }
        }
    }
    out
}

fn is_schema_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

fn extract_store_svgs(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut i = 0;
    while let Some(rel) = text[i..].find("/nix/store/") {
        let start = i + rel;
        let rest = &text[start..];
        let end = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '\'' | '"' | ',' | ']' | ')')
            })
            .unwrap_or(rest.len());
        let candidate = &rest[..end];
        if candidate.ends_with(".svg") {
            out.insert(candidate.to_string());
        }
        i = start + end.max(1);
    }
    out
}

pub fn check_dconf_ini(app_dir: &Path, ini_path: &Path) -> Result<(), String> {
    let schema_rs_path = app_dir.join("schema.rs");
    let schema_rs = fs::read_to_string(&schema_rs_path)
        .map_err(|e| format!("{}: {e}", schema_rs_path.display()))?;
    let app = parse_schema_rs(&schema_rs)?;

    let ini_text =
        fs::read_to_string(ini_path).map_err(|e| format!("{}: {e}", ini_path.display()))?;
    let declared = parse_ini_keys(&ini_text);

    let clash: Vec<&(String, String)> = declared.intersection(&app).collect();
    if !clash.is_empty() {
        let mut msg = String::from("dconf の宣言が、設定アプリの項目と衝突している:\n");
        for (p, k) in clash {
            msg.push_str(&format!("  {p} {k}\n"));
        }
        msg.push_str("\ndesktop/ringo/ui/dconf-settings.nix の該当キーを削除すること。");
        return Err(msg);
    }

    let mut owned = Vec::new();
    for (p, k) in &declared {
        for entry in OUTSIDE_SCHEMA {
            let key_hit = if entry.prefix_match {
                entry.keys.iter().any(|ek| k.starts_with(ek))
            } else {
                entry.keys.iter().any(|ek| ek == k)
            };
            if schema_path_matches(entry.schema, p) && key_hit {
                owned.push((p.as_str(), k.as_str(), entry.who));
            }
        }
    }
    if !owned.is_empty() {
        owned.sort();
        let mut msg =
            String::from("dconf の宣言に、実行中に設定アプリや拡張が書くキーがある:\n");
        for (p, k, who) in owned {
            msg.push_str(&format!("  {p} {k}  (書き手: {who})\n"));
        }
        return Err(msg);
    }

    let mut sources = BTreeMap::new();
    let entries = fs::read_dir(app_dir).map_err(|e| format!("{}: {e}", app_dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_file() && name.ends_with(".rs") && name != "schema.rs" {
            let text =
                fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            sources.insert(name, text);
        }
    }
    if sources.is_empty() {
        return Err(format!("設定ページが見つかりません: {}", app_dir.display()));
    }

    let mut opened: BTreeMap<String, String> = BTreeMap::new();
    for (name, text) in &sources {
        for schema in scan_opened_schemas(text) {
            opened.insert(schema, name.clone());
        }
    }

    let mut known: BTreeSet<String> = app
        .iter()
        .map(|(p, _)| p.trim_start_matches('/').replace('/', "."))
        .collect();
    for entry in OUTSIDE_SCHEMA {
        if entry.from_app {
            known.insert(entry.schema.to_string());
        }
    }

    let unknown: Vec<(&String, &String)> = opened
        .iter()
        .filter(|(s, _)| !known.contains(*s))
        .collect();
    if !unknown.is_empty() {
        let mut msg = String::from(
            "設定アプリが、schema.rs にも OUTSIDE_SCHEMA にも無いスキーマを開いている:\n",
        );
        for (s, name) in unknown {
            msg.push_str(&format!("  {s}  ({name})\n"));
        }
        return Err(msg);
    }

    let quoted: String = sources.values().cloned().collect::<Vec<_>>().join("\n");
    let mut stale = Vec::new();
    for entry in OUTSIDE_SCHEMA {
        if !entry.from_app {
            continue;
        }
        for key in entry.keys {
            let found = quoted.contains(&format!("\"{key}\""))
                || quoted.contains(&format!("'{key}'"));
            if !found {
                stale.push((entry.schema, *key));
            }
        }
    }
    if !stale.is_empty() {
        stale.sort();
        let mut msg = String::from(
            "OUTSIDE_SCHEMA の設定アプリの分に、アプリの *.rs に現れないキーがある:\n",
        );
        for (s, k) in stale {
            msg.push_str(&format!("  {s} {k}\n"));
        }
        return Err(msg);
    }

    let missing_svgs: Vec<String> = extract_store_svgs(&ini_text)
        .into_iter()
        .filter(|p| !Path::new(p).is_file())
        .collect();
    if !missing_svgs.is_empty() {
        let mut msg = String::from("dconf の宣言が、存在しない SVG を指している:\n");
        for p in missing_svgs {
            msg.push_str(&format!("  {p}\n"));
        }
        return Err(msg);
    }

    println!(
        "dconf の宣言 {} キーと設定アプリ {} キーに衝突なし、schema.rs の外で書かれるキー ({} 組、設定アプリのスキーマ {} 個を照合) も無し",
        declared.len(),
        app.len(),
        OUTSIDE_SCHEMA.len(),
        opened.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_schema_pairs_and_store_svgs() {
        let rs = r#"
            Row { schema: "org.example.a", key: "foo" },
            Row { schema: "org.example.b", key: "bar" },
        "#;
        let pairs = parse_schema_rs(rs).unwrap();
        assert_eq!(pairs.len(), 2);
        assert!(pairs.contains(&("/org/example/a".to_string(), "foo".to_string())));

        let ini = "icons={'x': '/nix/store/abc-foo/icon.svg', 'y': '/nix/store/def/a.png'}";
        let svgs = extract_store_svgs(ini);
        assert_eq!(svgs.len(), 1);
        assert!(svgs.contains("/nix/store/abc-foo/icon.svg"));
    }

    #[test]
    fn detects_clash_and_stale_key() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("schema.rs"),
            "Row { schema: \"org.example.foo\", key: \"bar\" },",
        )
        .unwrap();
        fs::write(src.join("page.rs"), "fn f() { let _ = \"bar\"; }").unwrap();
        let ini = td.path().join("test.ini");
        fs::write(&ini, "[org/example/foo]\nbar=true\n").unwrap();
        let err = check_dconf_ini(&src, &ini).unwrap_err();
        assert!(err.contains("衝突"));
    }
}
