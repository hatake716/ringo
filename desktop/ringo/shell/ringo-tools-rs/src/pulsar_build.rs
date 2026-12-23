//! Build-time helpers replacing Python/GJS scripts used when packaging
//! Pulsar GNOME Shell extensions (`metadata.json` localization,
//! `00-pulsaros-theme` GSchema override import, and Liquid Glass `tint-strength-keys`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Localized Japanese extension metadata matching the Pulsar desktop layout.
const EXTENSION_LABELS: &[(&str, &str, &str)] = &[
    (
        "dock@ringo.local",
        "Ringo ドック",
        "お気に入り、起動中のアプリ、ダウンロードをドックに表示します。",
    ),
    (
        "liquid-glass@ringo.local",
        "リキッドグラス",
        "デスクトップのガラス効果、透明度、影、アニメーションを調整します。",
    ),
    (
        "global-menu@ringo.local",
        "アプリのグローバルメニュー",
        "使用中のアプリのメニューを画面上部に表示します。",
    ),
    (
        "circle-to-search@ringo.local",
        "Ringo 囲んで検索",
        "画面で選んだ範囲から文字や QR コードを読み取り、検索します。",
    ),
    (
        "control-center@ringo.local",
        "コントロールセンター",
        "接続、音量、画面などのよく使う設定をまとめて操作します。",
    ),
    (
        "notification-center@ringo.local",
        "通知センター",
        "通知履歴、カレンダー、ウィジェットを日付メニューに表示します。",
    ),
    (
        "menu-bar@ringo.local",
        "Ringo メニューバー",
        "画面上部にシステムの状態やメニューを表示します。",
    ),
    (
        "notch@ringo.local",
        "Ringo ノッチ",
        "画面上部中央に天気、再生中のメディア、ファイルの一時置き場を表示します。",
    ),
];

/// Rewrite `name` and `description` in an extension's `metadata.json` based on `uuid`.
pub fn localize_metadata_file(path: &Path) -> Result<(), String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("{}: invalid JSON: {e}", path.display()))?;
    let obj = val
        .as_object_mut()
        .ok_or_else(|| format!("{}: metadata root must be a JSON object", path.display()))?;
    let uuid = obj
        .get("uuid")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{}: missing string field 'uuid'", path.display()))?
        .to_string();

    let (_, name, desc) = EXTENSION_LABELS
        .iter()
        .find(|&&(id, _, _)| id == uuid)
        .ok_or_else(|| format!("{}: unknown extension uuid '{uuid}'", path.display()))?;

    obj.insert("name".to_string(), serde_json::Value::String((*name).to_string()));
    obj.insert(
        "description".to_string(),
        serde_json::Value::String((*desc).to_string()),
    );

    let mut out = serde_json::to_string_pretty(&val)
        .map_err(|e| format!("{}: serialize failed: {e}", path.display()))?;
    out.push('\n');
    fs::write(path, out.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Parse a `00-pulsaros-theme` INI preset matching Python `configparser.ConfigParser(interpolation=None)`:
/// lowercases keys, ignores blank lines and `#`/`;` comments, and preserves exact raw GVariant values.
fn parse_raw_preset_ini(content: &str) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current: Option<String> = None;

    for (line_no, raw_line) in content.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') {
            let end = trimmed
                .find(']')
                .ok_or_else(|| format!("preset line {}: unterminated section header", line_no + 1))?;
            let sec = trimmed[1..end].trim().to_string();
            sections.entry(sec.clone()).or_default();
            current = Some(sec);
            continue;
        }
        if let Some(eq) = trimmed.find('=') {
            let Some(ref sec_name) = current else {
                return Err(format!("preset line {}: key outside any [section]", line_no + 1));
            };
            let key = trimmed[..eq].trim().to_ascii_lowercase();
            let val = trimmed[eq + 1..].trim().to_string();
            if let Some(sec_map) = sections.get_mut(sec_name) {
                sec_map.insert(key, val);
            }
        }
    }

    Ok(sections)
}

/// Convert `preset_path` (`00-pulsaros-theme`) into `<schemas_dir>/05-ringo-base.gschema.override`
/// keeping only keys actually declared in the `*.gschema.xml` files under `schemas_dir`.
pub fn import_gschema_preset(preset_path: &Path, schemas_dir: &Path) -> Result<PathBuf, String> {
    let preset_raw = fs::read_to_string(preset_path)
        .map_err(|e| format!("{}: {e}", preset_path.display()))?;
    let preset = parse_raw_preset_ini(&preset_raw)?;

    let mut xml_files: Vec<PathBuf> = fs::read_dir(schemas_dir)
        .map_err(|e| format!("{}: {e}", schemas_dir.display()))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()) == Some("xml")
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.ends_with(".gschema.xml"))
        })
        .collect();
    xml_files.sort();

    let mut out = String::new();
    for xml_path in xml_files {
        let xml_text =
            fs::read_to_string(&xml_path).map_err(|e| format!("{}: {e}", xml_path.display()))?;
        let doc = roxmltree::Document::parse(&xml_text)
            .map_err(|e| format!("{}: XML parse error: {e}", xml_path.display()))?;
        for schema in doc
            .root_element()
            .children()
            .filter(|n| n.is_element() && n.has_tag_name("schema"))
        {
            let section = schema.attribute("path").unwrap_or("").trim_matches('/');
            let Some(sec_map) = preset.get(section) else {
                continue;
            };
            let schema_id = schema
                .attribute("id")
                .ok_or_else(|| format!("{}: <schema> missing id", xml_path.display()))?;
            out.push('[');
            out.push_str(schema_id);
            out.push_str("]\n");
            for key_node in schema
                .children()
                .filter(|n| n.is_element() && n.has_tag_name("key"))
            {
                let Some(name) = key_node.attribute("name") else {
                    continue;
                };
                if let Some(val) = sec_map.get(&name.to_ascii_lowercase()) {
                    out.push_str(name);
                    out.push('=');
                    out.push_str(val);
                    out.push('\n');
                }
            }
        }
    }

    let dest = schemas_dir.join("05-ringo-base.gschema.override");
    fs::write(&dest, out.as_bytes()).map_err(|e| format!("{}: {e}", dest.display()))?;
    Ok(dest)
}

/// Strip JS `//` and `/* ... */` comments while preserving quoted string/template literals.
fn strip_js_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            out.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' || b == b'`' {
            in_quote = Some(b);
            out.push(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        out.push(b);
        i += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn parse_js_surfaces(model_src: &str) -> Result<Vec<String>, String> {
    let cleaned = strip_js_comments(model_src);
    if !cleaned.contains("${surface}-${suffix}") {
        return Err("preferences/model.js does not define sharedKeys `${surface}-${suffix}` pattern".to_string());
    }

    let pos = cleaned
        .find("SURFACES")
        .ok_or_else(|| "preferences/model.js missing `SURFACES` export".to_string())?;
    let after_ident = &cleaned[pos + "SURFACES".len()..];
    let eq_pos = after_ident
        .find('=')
        .ok_or_else(|| "preferences/model.js: missing '=' after SURFACES".to_string())?;
    let after_eq = after_ident[eq_pos + 1..].trim_start();
    if !after_eq.starts_with('[') {
        return Err("preferences/model.js: expected '[' after `SURFACES =`".to_string());
    }

    let mut surfaces = Vec::new();
    let bytes = after_eq.as_bytes();
    let mut i = 1; // skip '['
    let mut in_quote: Option<u8> = None;
    let mut current = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                current.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == q {
                let s = String::from_utf8_lossy(&current).into_owned();
                if !s.is_empty() {
                    surfaces.push(s);
                }
                current.clear();
                in_quote = None;
            } else {
                current.push(b);
            }
            i += 1;
            continue;
        }
        if b == b']' {
            break;
        }
        if b == b'\'' || b == b'"' {
            in_quote = Some(b);
        }
        i += 1;
    }

    if surfaces.is_empty() {
        return Err("preferences/model.js: `SURFACES` array parsed as empty".to_string());
    }
    Ok(surfaces)
}

/// Extract ordered `SURFACES` keys for `--suffix` (default `tint-strength`) from Liquid Glass `model.js`,
/// optionally validating every emitted key against `schema_xml` and writing to `output`.
pub fn export_tint_keys(
    model_js_path: &Path,
    suffix: &str,
    schema_xml: Option<&Path>,
    output: Option<&Path>,
) -> Result<Vec<String>, String> {
    let raw = fs::read_to_string(model_js_path)
        .map_err(|e| format!("{}: {e}", model_js_path.display()))?;
    let surfaces = parse_js_surfaces(&raw)?;
    let keys: Vec<String> = surfaces.into_iter().map(|s| format!("{s}-{suffix}")).collect();

    if let Some(schema_path) = schema_xml {
        let xml_text = fs::read_to_string(schema_path)
            .map_err(|e| format!("{}: {e}", schema_path.display()))?;
        let doc = roxmltree::Document::parse(&xml_text)
            .map_err(|e| format!("{}: XML parse error: {e}", schema_path.display()))?;
        let declared: BTreeSet<&str> = doc
            .descendants()
            .filter(|n| n.is_element() && n.has_tag_name("key"))
            .filter_map(|n| n.attribute("name"))
            .collect();
        for key in &keys {
            if !declared.contains(key.as_str()) {
                return Err(format!(
                    "{}: generated key '{key}' is absent from {}",
                    model_js_path.display(),
                    schema_path.display()
                ));
            }
        }
    }

    if let Some(out_path) = output {
        let content = format!("{}\n", keys.join("\n"));
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
        }
        fs::write(out_path, content.as_bytes())
            .map_err(|e| format!("{}: {e}", out_path.display()))?;
    }

    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localize_metadata_updates_name_and_description_preserving_order() {
        let td = tempfile::tempdir().unwrap();
        let meta = td.path().join("metadata.json");
        fs::write(
            &meta,
            r#"{
  "uuid": "dock@ringo.local",
  "name": "Old Name",
  "description": "Old Desc",
  "version": 106
}
"#,
        )
        .unwrap();

        localize_metadata_file(&meta).unwrap();
        let text = fs::read_to_string(&meta).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["name"], "Ringo ドック");
        assert_eq!(
            parsed["description"],
            "お気に入り、起動中のアプリ、ダウンロードをドックに表示します。"
        );
        assert_eq!(parsed["version"], 106);

        let keys: Vec<&String> = parsed.as_object().unwrap().keys().collect();
        assert_eq!(keys, vec!["uuid", "name", "description", "version"]);
    }

    #[test]
    fn localize_metadata_rejects_unknown_uuid() {
        let td = tempfile::tempdir().unwrap();
        let meta = td.path().join("metadata.json");
        fs::write(&meta, r#"{"uuid": "unknown@example.com"}"#).unwrap();
        assert!(localize_metadata_file(&meta).is_err());
    }

    #[test]
    fn import_gschema_preset_preserves_gvariant_literals_and_filters_declared_keys() {
        let td = tempfile::tempdir().unwrap();
        let preset = td.path().join("00-pulsaros-theme");
        let schemas = td.path().join("schemas");
        fs::create_dir_all(&schemas).unwrap();

        fs::write(
            &preset,
            r#"[org/ringo/shell/extensions/dock]
# comment line
dock-position='BOTTOM'
background-opacity=0.15
obsolete-removed-key='ignored'

[org/gnome/desktop/interface]
gtk-theme="Ringo-Base-Dark"
"#,
        )
        .unwrap();

        fs::write(
            schemas.join("org.ringo.shell.extensions.dock.gschema.xml"),
            r#"<schemalist>
  <schema id="org.ringo.shell.extensions.dock" path="/org/ringo/shell/extensions/dock/">
    <key name="dock-position" type="s"><default>'BOTTOM'</default></key>
    <key name="background-opacity" type="d"><default>0.2</default></key>
    <key name="unset-key" type="b"><default>false</default></key>
  </schema>
</schemalist>
"#,
        )
        .unwrap();

        let dest = import_gschema_preset(&preset, &schemas).unwrap();
        let out = fs::read_to_string(dest).unwrap();
        assert_eq!(
            out,
            "[org.ringo.shell.extensions.dock]\ndock-position='BOTTOM'\nbackground-opacity=0.15\n"
        );
    }

    #[test]
    fn export_tint_keys_parses_surfaces_ignores_comments_and_validates_schema() {
        let td = tempfile::tempdir().unwrap();
        let model = td.path().join("model.js");
        let schema = td.path().join("glass.gschema.xml");
        let out_file = td.path().join("tint-strength-keys");

        fs::write(
            &model,
            r#"// SURFACES = ['fake']
export const SURFACES = ['dock', 'menu', /* 'ignored', */ 'osd'];
export const sharedKeys = suffix => SURFACES.map(surface => `${surface}-${suffix}`);
"#,
        )
        .unwrap();

        fs::write(
            &schema,
            r#"<schemalist>
  <schema id="org.example.glass" path="/org/example/glass/">
    <key name="dock-tint-strength" type="d"><default>0.1</default></key>
    <key name="menu-tint-strength" type="d"><default>0.1</default></key>
    <key name="osd-tint-strength" type="d"><default>0.1</default></key>
  </schema>
</schemalist>
"#,
        )
        .unwrap();

        let keys = export_tint_keys(&model, "tint-strength", Some(&schema), Some(&out_file)).unwrap();
        assert_eq!(
            keys,
            vec!["dock-tint-strength", "menu-tint-strength", "osd-tint-strength"]
        );
        assert_eq!(
            fs::read_to_string(&out_file).unwrap(),
            "dock-tint-strength\nmenu-tint-strength\nosd-tint-strength\n"
        );

        let missing_err = export_tint_keys(&model, "blur-radius", Some(&schema), None).unwrap_err();
        assert!(missing_err.contains("absent"));
    }
}
