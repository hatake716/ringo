//! Curated per-application shortcut mapping store (`shortcuts/index.json` +
//! `shortcuts/apps/*.json` + `~/.config/global-menu/shortcuts/apps/*.json`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tempfile::NamedTempFile;

use crate::accelerator::{normalized_accelerator_key, parse_accelerator};
use crate::i18n::{format_warning, tr, tr_app};

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutItem {
    #[serde(default, skip_serializing_if = "is_false")]
    pub separator: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<ShortcutItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gsettings: Option<Value>,
}

impl ShortcutItem {
    pub fn separator() -> Self {
        Self {
            separator: true,
            label: String::new(),
            items: None,
            action: None,
            target: None,
            shortcut: None,
            gsettings: None,
        }
    }

    pub fn is_simple_leaf(&self) -> bool {
        !self.separator && self.items.is_none() && self.gsettings.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutMenuDef {
    pub label: String,
    pub items: Vec<ShortcutItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutMapping {
    pub format: i64,
    pub app: String,
    pub name: String,
    pub identifiers: Vec<String>,
    pub menus: Vec<ShortcutMenuDef>,
    pub blank: bool,
    pub builtin: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningLevel {
    Warn,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreWarning {
    pub file: String,
    pub message: String,
    pub level: WarningLevel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownAppEntry {
    pub app: String,
    pub has_builtin: bool,
    pub has_user: bool,
}

#[derive(Debug, Default, Clone)]
pub struct ShortcutStore {
    builtin_dir: PathBuf,
    user_dir: PathBuf,
    mappings: HashMap<String, ShortcutMapping>,
    ordered: Vec<ShortcutMapping>,
    warnings: Vec<StoreWarning>,
    known: Vec<KnownAppEntry>,
}

impl ShortcutStore {
    pub fn new(builtin_dir: PathBuf, user_dir: PathBuf) -> Self {
        Self {
            builtin_dir,
            user_dir,
            ..Self::default()
        }
    }

    pub fn load(builtin_dir: &Path, user_dir: &Path) -> Self {
        let mut store = Self::new(builtin_dir.to_path_buf(), user_dir.to_path_buf());
        store.reload();
        store
    }

    pub fn reload(&mut self) {
        self.reload_with(tr, tr_app);
    }

    pub(crate) fn reload_with(
        &mut self,
        translate_label: fn(&str) -> String,
        translate_app: fn(&str) -> String,
    ) {
        let mut warnings = Vec::new();
        let mut builtins = Vec::new();

        let index_path = self.builtin_dir.join("index.json");
        let index = read_json_file(&index_path, &mut warnings);
        let builtin_apps_dir = self.builtin_dir.join("apps");
        let builtin_files = builtin_names(index.as_ref(), &mut warnings);
        for name in &builtin_files {
            if let Some(raw) = read_json_file(&builtin_apps_dir.join(name), &mut warnings) {
                let stem = name.strip_suffix(".json").unwrap_or(name);
                if let Some(mapping) =
                    build_mapping(&raw, stem, true, &mut warnings, translate_label, translate_app)
                {
                    builtins.push(mapping);
                }
            }
        }

        let mut users = Vec::new();
        let user_apps_dir = self.user_dir.join("apps");
        let user_files = list_json_names(&user_apps_dir);
        for name in &user_files {
            if let Some(raw) = read_json_file(&user_apps_dir.join(name), &mut warnings) {
                let stem = name.strip_suffix(".json").unwrap_or(name);
                if let Some(mapping) =
                    build_mapping(&raw, stem, false, &mut warnings, translate_label, translate_app)
                {
                    users.push(mapping);
                }
            }
        }

        let known = known_apps(&builtin_files, &user_files);
        self.commit(builtins, users, warnings, known);
    }

    fn commit(
        &mut self,
        builtins: Vec<ShortcutMapping>,
        users: Vec<ShortcutMapping>,
        mut warnings: Vec<StoreWarning>,
        known: Vec<KnownAppEntry>,
    ) {
        let mut mappings = HashMap::new();
        for m in &builtins {
            mappings.insert(m.app.clone(), m.clone());
        }
        for m in &users {
            mappings.insert(m.app.clone(), m.clone());
        }

        let mut ordered = Vec::with_capacity(users.len() + builtins.len());
        ordered.extend(users);
        for m in builtins {
            if mappings.get(&m.app).map(|cur| cur.builtin).unwrap_or(false) {
                ordered.push(m);
            }
        }

        let mut identifier_index: HashMap<String, String> = HashMap::new();
        for mapping in &ordered {
            for id in &mapping.identifiers {
                match identifier_index.get(id) {
                    None => {
                        identifier_index.insert(id.clone(), mapping.app.clone());
                    }
                    Some(owner) if owner != &mapping.app => {
                        warnings.push(StoreWarning {
                            file: format!("{}.json", mapping.app),
                            level: WarningLevel::Warn,
                            message: format_warning(
                                "Identifier \"{0}\" already claimed by \"{1}\", which wins",
                                &[id, owner],
                            ),
                        });
                    }
                    Some(_) => {}
                }
            }
        }

        for mapping in &ordered {
            collect_duplicate_shortcuts(mapping, &mut warnings);
        }

        self.mappings = mappings;
        self.ordered = ordered;
        self.warnings = warnings;
        self.known = known;
    }

    pub fn mappings(&self) -> &HashMap<String, ShortcutMapping> {
        &self.mappings
    }

    pub fn mapping(&self, app: &str) -> Option<&ShortcutMapping> {
        self.mappings.get(app)
    }

    pub fn warnings(&self) -> &[StoreWarning] {
        &self.warnings
    }

    pub fn list_known_app_ids(&self) -> &[KnownAppEntry] {
        &self.known
    }

    pub fn resolve_mapping(&self, candidates: &[String]) -> Option<&ShortcutMapping> {
        let lower: Vec<String> = candidates.iter().map(|c| c.to_lowercase()).collect();
        self.ordered.iter().find(|mapping| {
            mapping
                .identifiers
                .iter()
                .any(|id| lower.iter().any(|c| c == id))
        })
    }

    pub fn builtin_dir(&self) -> &Path {
        &self.builtin_dir
    }

    pub fn user_dir(&self) -> &Path {
        &self.user_dir
    }
}

pub fn default_user_shortcuts_dir() -> PathBuf {
    glib::user_config_dir()
        .join("global-menu")
        .join("shortcuts")
}

/// Sanitize a desktop id or free-form application identifier into a safe filename stem.
pub fn sanitize_app_id(text: &str) -> String {
    let lower = text.to_lowercase();
    let no_desktop = lower.strip_suffix(".desktop").unwrap_or(&lower);

    let mut replaced = String::with_capacity(no_desktop.len());
    let mut prev_dash = false;
    for ch in no_desktop.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            replaced.push(ch);
            prev_dash = false;
        } else if ch == '-' {
            if !prev_dash {
                replaced.push('-');
                prev_dash = true;
            }
        } else if !prev_dash {
            replaced.push('-');
            prev_dash = true;
        }
    }
    let trimmed = replaced.trim_matches('-');
    if trimmed.is_empty() {
        "app".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Validate a parsed JSON value as a shortcut mapping for `<stem>.json`.
pub fn validate_mapping(
    raw: &Value,
    stem: &str,
    warnings: &mut Vec<StoreWarning>,
) -> Option<ShortcutMapping> {
    let file = format!("{stem}.json");
    let push_warn = |warnings: &mut Vec<StoreWarning>, message: String| {
        warnings.push(StoreWarning {
            file: file.clone(),
            level: WarningLevel::Warn,
            message,
        });
    };

    let Some(obj) = raw.as_object() else {
        push_warn(warnings, tr("Not a JSON object"));
        return None;
    };

    if obj.get("format").and_then(Value::as_i64) != Some(1) {
        let fmt_str = obj
            .get("format")
            .map(Value::to_string)
            .unwrap_or_else(|| "undefined".to_string());
        push_warn(
            warnings,
            format_warning("Unsupported format {0} (expected 1)", &[&fmt_str]),
        );
        return None;
    }

    let app_val = obj.get("app");
    if app_val.and_then(Value::as_str) != Some(stem) {
        let app_str = app_val
            .map(Value::to_string)
            .unwrap_or_else(|| "undefined".to_string());
        push_warn(
            warnings,
            format_warning(
                "\"app\" ({0}) must equal the filename stem (\"{1}\")",
                &[&app_str, stem],
            ),
        );
        return None;
    }

    let identifiers: Vec<String> = obj
        .get("identifiers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    if identifiers.is_empty() {
        push_warn(warnings, tr("No usable identifiers"));
        return None;
    }

    let Some(raw_menus) = obj.get("menus").and_then(Value::as_array) else {
        push_warn(warnings, tr("\"menus\" missing or not an array"));
        return None;
    };

    let mut menus = Vec::new();
    for menu in raw_menus {
        let Some(mobj) = menu.as_object() else {
            push_warn(
                warnings,
                tr("Malformed top-level menu dropped (need {label, items})"),
            );
            continue;
        };
        let Some(label) = mobj.get("label").and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            push_warn(
                warnings,
                tr("Malformed top-level menu dropped (need {label, items})"),
            );
            continue;
        };
        let Some(raw_items) = mobj.get("items").and_then(Value::as_array) else {
            push_warn(
                warnings,
                tr("Malformed top-level menu dropped (need {label, items})"),
            );
            continue;
        };
        menus.push(ShortcutMenuDef {
            label: label.to_string(),
            items: sanitize_items(raw_items, label, &file, warnings),
        });
    }

    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(stem)
        .to_string();

    Some(ShortcutMapping {
        format: 1,
        app: stem.to_string(),
        name,
        identifiers,
        menus,
        blank: obj.get("blank").and_then(Value::as_bool) == Some(true),
        builtin: false,
    })
}

fn sanitize_items(
    items: &[Value],
    path: &str,
    file: &str,
    warnings: &mut Vec<StoreWarning>,
) -> Vec<ShortcutItem> {
    let mut out = Vec::new();
    let push_warn = |warnings: &mut Vec<StoreWarning>, message: String| {
        warnings.push(StoreWarning {
            file: file.to_string(),
            level: WarningLevel::Warn,
            message,
        });
    };

    for item in items {
        let Some(obj) = item.as_object() else {
            push_warn(
                warnings,
                format_warning("{0}: non-object item dropped", &[path]),
            );
            continue;
        };
        if obj.get("separator").and_then(Value::as_bool) == Some(true) {
            out.push(ShortcutItem::separator());
            continue;
        }
        let Some(label) = obj.get("label").and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            push_warn(
                warnings,
                format_warning("{0}: item without label dropped", &[path]),
            );
            continue;
        };

        let gsettings = obj.get("gsettings").cloned();

        if let Some(sub_items) = obj.get("items").and_then(Value::as_array) {
            let sub_path = format!("{path} » {label}");
            out.push(ShortcutItem {
                separator: false,
                label: label.to_string(),
                items: Some(sanitize_items(sub_items, &sub_path, file, warnings)),
                action: None,
                target: None,
                shortcut: None,
                gsettings,
            });
            continue;
        }

        if let Some(action) = obj
            .get("action")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let shortcut = match obj.get("shortcut") {
                Some(sc_val) => {
                    let Some(sc) = sc_val
                        .as_str()
                        .filter(|s| parse_accelerator(s).is_some())
                    else {
                        let sc_repr = sc_val.to_string();
                        push_warn(
                            warnings,
                            format_warning(
                                "{0} » {1}: unparseable shortcut {2}, item dropped",
                                &[path, label, &sc_repr],
                            ),
                        );
                        continue;
                    };
                    Some(sc.to_string())
                }
                None => None,
            };

            let target = match obj.get("target") {
                Some(tgt_val) => {
                    let Some(t) = tgt_val.as_i64() else {
                        push_warn(
                            warnings,
                            format_warning(
                                "{0} » {1}: target must be an integer, item dropped",
                                &[path, label],
                            ),
                        );
                        continue;
                    };
                    Some(t)
                }
                None => None,
            };

            out.push(ShortcutItem {
                separator: false,
                label: label.to_string(),
                items: None,
                action: Some(action.to_string()),
                target,
                shortcut,
                gsettings,
            });
        } else if let Some(sc_val) = obj.get("shortcut") {
            let Some(sc) = sc_val
                .as_str()
                .filter(|s| parse_accelerator(s).is_some())
            else {
                let sc_repr = sc_val.to_string();
                push_warn(
                    warnings,
                    format_warning(
                        "{0} » {1}: unparseable shortcut {2}, item dropped",
                        &[path, label, &sc_repr],
                    ),
                );
                continue;
            };
            out.push(ShortcutItem {
                separator: false,
                label: label.to_string(),
                items: None,
                action: None,
                target: None,
                shortcut: Some(sc.to_string()),
                gsettings,
            });
        } else {
            out.push(ShortcutItem {
                separator: false,
                label: label.to_string(),
                items: None,
                action: None,
                target: None,
                shortcut: None,
                gsettings,
            });
        }
    }

    out
}

fn collect_duplicate_shortcuts(mapping: &ShortcutMapping, warnings: &mut Vec<StoreWarning>) {
    let mut by_accel: HashMap<String, Vec<String>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    fn walk(
        items: &[ShortcutItem],
        path: &str,
        by_accel: &mut HashMap<String, Vec<String>>,
        order: &mut Vec<String>,
    ) {
        for item in items {
            if item.separator {
                continue;
            }
            let item_path = format!("{path} » {}", item.label);
            if let Some(sub) = &item.items {
                walk(sub, &item_path, by_accel, order);
            } else if let Some(sc) = &item.shortcut {
                if let Some(norm) = normalized_accelerator_key(sc) {
                    if !by_accel.contains_key(&norm) {
                        order.push(norm.clone());
                    }
                    by_accel.entry(norm).or_default().push(item_path);
                }
            }
        }
    }

    for menu in &mapping.menus {
        walk(&menu.items, &menu.label, &mut by_accel, &mut order);
    }

    for norm in order {
        if let Some(paths) = by_accel.get(&norm) {
            if paths.len() > 1 {
                warnings.push(StoreWarning {
                    file: format!("{}.json", mapping.app),
                    level: WarningLevel::Info,
                    message: format_warning(
                        "Duplicate shortcut on: {0}",
                        &[&paths.join(", ")],
                    ),
                });
            }
        }
    }
}

fn read_json_file(path: &Path, warnings: &mut Vec<StoreWarning>) -> Option<Value> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(err) => {
            warnings.push(StoreWarning {
                file: path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string(),
                level: WarningLevel::Warn,
                message: format_warning("Cannot read or parse: {0}", &[&err.to_string()]),
            });
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(err) => {
            warnings.push(StoreWarning {
                file: path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string(),
                level: WarningLevel::Warn,
                message: format_warning("Cannot read or parse: {0}", &[&err.to_string()]),
            });
            None
        }
    }
}

fn list_json_names(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    names
}

fn builtin_names(index: Option<&Value>, warnings: &mut Vec<StoreWarning>) -> Vec<String> {
    let Some(val) = index else {
        return Vec::new();
    };
    let Some(obj) = val.as_object() else {
        warnings.push(StoreWarning {
            file: "index.json".to_string(),
            level: WarningLevel::Warn,
            message: tr("Malformed index (need {format: 1, apps: [...]})"),
        });
        return Vec::new();
    };
    let fmt_ok = obj.get("format").and_then(Value::as_i64) == Some(1);
    let Some(apps) = obj.get("apps").and_then(Value::as_array).filter(|_| fmt_ok) else {
        warnings.push(StoreWarning {
            file: "index.json".to_string(),
            level: WarningLevel::Warn,
            message: tr("Malformed index (need {format: 1, apps: [...]})"),
        });
        return Vec::new();
    };

    let mut out = Vec::new();
    for entry in apps {
        if let Some(name) = entry.as_str().filter(|s| s.ends_with(".json")) {
            out.push(name.to_string());
        } else {
            let repr = entry.to_string();
            warnings.push(StoreWarning {
                file: "index.json".to_string(),
                level: WarningLevel::Warn,
                message: format_warning("Invalid apps entry {0} skipped", &[&repr]),
            });
        }
    }
    out
}

fn localize_items(items: &mut [ShortcutItem], translate_label: fn(&str) -> String) {
    for item in items {
        if !item.label.is_empty() {
            item.label = translate_label(&item.label);
        }
        if let Some(sub) = &mut item.items {
            localize_items(sub, translate_label);
        }
    }
}

fn build_mapping(
    raw: &Value,
    stem: &str,
    builtin: bool,
    warnings: &mut Vec<StoreWarning>,
    translate_label: fn(&str) -> String,
    translate_app: fn(&str) -> String,
) -> Option<ShortcutMapping> {
    let mut mapping = validate_mapping(raw, stem, warnings)?;
    mapping.builtin = builtin;
    if builtin {
        mapping.name = translate_app(&mapping.name);
        for menu in &mut mapping.menus {
            menu.label = translate_label(&menu.label);
            localize_items(&mut menu.items, translate_label);
        }
    }
    Some(mapping)
}

fn known_apps(builtin_files: &[String], user_files: &[String]) -> Vec<KnownAppEntry> {
    let stem = |n: &str| n.strip_suffix(".json").unwrap_or(n).to_string();
    let builtin_ids: HashSet<String> = builtin_files.iter().map(|n| stem(n)).collect();
    let user_ids: HashSet<String> = user_files.iter().map(|n| stem(n)).collect();

    let mut all = BTreeSet::new();
    all.extend(builtin_ids.iter().cloned());
    all.extend(user_ids.iter().cloned());

    all.into_iter()
        .map(|app| KnownAppEntry {
            has_builtin: builtin_ids.contains(&app),
            has_user: user_ids.contains(&app),
            app,
        })
        .collect()
}

/// Build the serializable JSON object for saving a user mapping file.
pub fn build_raw_mapping(
    app_id: &str,
    name: &str,
    identifiers: &[String],
    menus: &[ShortcutMenuDef],
    blank: bool,
) -> Value {
    let mut obj = Map::new();
    obj.insert("format".to_string(), Value::from(1));
    obj.insert("app".to_string(), Value::from(app_id));
    obj.insert("name".to_string(), Value::from(name));
    obj.insert("identifiers".to_string(), serde_json::to_value(identifiers).unwrap_or(Value::Array(vec![])));
    obj.insert("menus".to_string(), serde_json::to_value(menus).unwrap_or(Value::Array(vec![])));
    if blank {
        obj.insert("blank".to_string(), Value::Bool(true));
    }
    Value::Object(obj)
}

/// Atomically write `<user_apps_dir>/<app_id>.json` using a sibling temp file.
pub fn write_user_mapping(user_apps_dir: &Path, app_id: &str, raw: &Value) -> std::io::Result<()> {
    fs::create_dir_all(user_apps_dir)?;
    let target = user_apps_dir.join(format!("{app_id}.json"));
    let json = serde_json::to_vec_pretty(raw)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut tmp = NamedTempFile::new_in(user_apps_dir)?;
    tmp.write_all(&json)?;
    tmp.flush()?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

/// Delete `<user_apps_dir>/<app_id>.json`.
pub fn delete_user_mapping(user_apps_dir: &Path, app_id: &str) -> std::io::Result<()> {
    fs::remove_file(user_apps_dir.join(format!("{app_id}.json")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitize_app_id_normalizes_desktop_and_symbols() {
        assert_eq!(sanitize_app_id("org.gnome.Nautilus.desktop"), "org-gnome-nautilus");
        assert_eq!(sanitize_app_id("  FOO__Bar!!  "), "foo-bar");
        assert_eq!(sanitize_app_id("...desktop"), "app");
        assert_eq!(sanitize_app_id("pulsar-finder"), "pulsar-finder");
    }

    #[test]
    fn validate_mapping_checks_format_app_stem_identifiers_and_items() {
        let mut warnings = Vec::new();
        assert!(validate_mapping(&json!([]), "foo", &mut warnings).is_none());
        assert!(validate_mapping(&json!({"format": 2, "app": "foo"}), "foo", &mut warnings).is_none());
        assert!(validate_mapping(&json!({"format": 1, "app": "bar"}), "foo", &mut warnings).is_none());
        assert!(validate_mapping(
            &json!({"format": 1, "app": "foo", "identifiers": ["  "], "menus": []}),
            "foo",
            &mut warnings
        )
        .is_none());

        let mut item_warnings = Vec::new();
        let valid = validate_mapping(
            &json!({
                "format": 1,
                "app": "foo",
                "name": "Foo & Bar",
                "identifiers": ["Foo.Desktop"],
                "menus": [
                    {
                        "label": "File",
                        "items": [
                            {"label": "Bad Meta", "shortcut": "<Meta>N"},
                            {"label": "Bad Target", "action": "open", "target": "nope"},
                            {"separator": true},
                            {"label": "New", "shortcut": "<Ctrl>N"},
                            {"label": "Zoom", "action": "zoom", "target": 1, "shortcut": "<Ctrl>plus"}
                        ]
                    }
                ]
            }),
            "foo",
            &mut item_warnings,
        )
        .expect("valid mapping with dropped bad items");
        assert_eq!(valid.name, "Foo & Bar");
        assert_eq!(valid.identifiers, vec!["foo.desktop"]);
        assert_eq!(valid.menus[0].items.len(), 3);
        assert!(valid.menus[0].items[0].separator);
        assert_eq!(valid.menus[0].items[1].label, "New");
        assert_eq!(valid.menus[0].items[2].target, Some(1));
        assert_eq!(item_warnings.len(), 2);
    }

    #[test]
    fn store_user_overrides_builtin_claims_identifiers_first_and_preserves_verbatim_labels() {
        let dir = tempfile::tempdir().unwrap();
        let builtin_dir = dir.path().join("builtin");
        let user_dir = dir.path().join("user");
        fs::create_dir_all(builtin_dir.join("apps")).unwrap();
        fs::create_dir_all(user_dir.join("apps")).unwrap();

        fs::write(
            builtin_dir.join("index.json"),
            r#"{"format":1,"apps":["alpha.json","beta.json"]}"#,
        )
        .unwrap();
        fs::write(
            builtin_dir.join("apps/alpha.json"),
            r#"{
              "format": 1,
              "app": "alpha",
              "name": "Alpha",
              "identifiers": ["shared.desktop", "alpha"],
              "menus": [{"label": "File", "items": [{"label": "Quit", "shortcut": "<Ctrl>Q"}]}]
            }"#,
        )
        .unwrap();
        fs::write(
            builtin_dir.join("apps/beta.json"),
            r#"{
              "format": 1,
              "app": "beta",
              "name": "Beta",
              "identifiers": ["shared.desktop", "beta"],
              "menus": [{"label": "Edit", "items": [{"label": "Copy", "shortcut": "<Ctrl>C"}]}]
            }"#,
        )
        .unwrap();

        // User overrides beta and claims "shared.desktop"; user also adds gamma.
        let user_beta = build_raw_mapping(
            "beta",
            "My Custom <Beta> & More",
            &["shared.desktop".into(), "beta".into()],
            &[ShortcutMenuDef {
                label: "Custom Menu".into(),
                items: vec![ShortcutItem {
                    separator: false,
                    label: "Custom Copy".into(),
                    items: None,
                    action: None,
                    target: None,
                    shortcut: Some("<Ctrl>C".into()),
                    gsettings: None,
                }],
            }],
            false,
        );
        write_user_mapping(&user_dir.join("apps"), "beta", &user_beta).unwrap();

        let store = ShortcutStore::load(&builtin_dir, &user_dir);
        // User mapping wins "shared.desktop" over built-in alpha.
        let resolved = store
            .resolve_mapping(&["shared.desktop".into()])
            .expect("resolved");
        assert_eq!(resolved.app, "beta");
        assert!(!resolved.builtin);
        assert_eq!(resolved.name, "My Custom <Beta> & More");
        assert_eq!(resolved.menus[0].label, "Custom Menu");

        // Alpha keeps builtin=true and emits identifier-claim warning.
        assert!(store.mapping("alpha").unwrap().builtin);
        assert!(store
            .warnings()
            .iter()
            .any(|w| w.file == "alpha.json" && w.message.contains("beta")));

        let known = store.list_known_app_ids();
        assert_eq!(
            known,
            &[
                KnownAppEntry { app: "alpha".into(), has_builtin: true, has_user: false },
                KnownAppEntry { app: "beta".into(), has_builtin: true, has_user: true },
            ]
        );

        delete_user_mapping(&user_dir.join("apps"), "beta").unwrap();
        let reloaded = ShortcutStore::load(&builtin_dir, &user_dir);
        assert!(reloaded.mapping("beta").unwrap().builtin);
    }

    #[test]
    fn load_real_bundled_shortcuts_without_errors() {
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("assets/shortcuts");
        let empty_user = tempfile::tempdir().unwrap();
        let store = ShortcutStore::load(&bundled, empty_user.path());
        assert!(
            store.mappings().len() >= 250,
            "expected >=250 bundled mappings, got {}",
            store.mappings().len()
        );
        let warn_errors: Vec<_> = store
            .warnings()
            .iter()
            .filter(|w| w.level == WarningLevel::Warn && !w.message.contains("already claimed"))
            .collect();
        assert!(
            warn_errors.is_empty(),
            "unexpected validation warnings in bundled shortcuts: {warn_errors:?}"
        );
    }

    #[test]
    fn duplicate_shortcuts_emit_info_warning_and_blank_flag_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let builtin_dir = dir.path().join("builtin");
        let user_dir = dir.path().join("user");
        fs::create_dir_all(builtin_dir.join("apps")).unwrap();
        fs::create_dir_all(user_dir.join("apps")).unwrap();

        fs::write(
            builtin_dir.join("index.json"),
            r#"{"format":1,"apps":["dup.json","blankapp.json"]}"#,
        )
        .unwrap();
        fs::write(
            builtin_dir.join("apps/dup.json"),
            r#"{
              "format": 1,
              "app": "dup",
              "name": "Dup",
              "identifiers": ["dup"],
              "menus": [
                {"label": "File", "items": [
                  {"label": "Save", "shortcut": "<Ctrl><Shift>S"},
                  {"label": "Save Copy", "shortcut": "<Shift><Ctrl>s"}
                ]}
              ]
            }"#,
        )
        .unwrap();
        fs::write(
            builtin_dir.join("apps/blankapp.json"),
            r#"{
              "format": 1,
              "app": "blankapp",
              "name": "Blank App",
              "identifiers": ["blankapp"],
              "blank": true,
              "menus": []
            }"#,
        )
        .unwrap();

        let store = ShortcutStore::load(&builtin_dir, &user_dir);
        assert!(store.mapping("blankapp").unwrap().blank);
        assert!(store.warnings().iter().any(|w| {
            w.file == "dup.json"
                && w.level == WarningLevel::Info
                && w.message.contains("File » Save")
                && w.message.contains("File » Save Copy")
        }));
    }

    #[test]
    fn strip_mnemonic_and_normalize_key_integration() {
        assert_eq!(
            normalized_accelerator_key("<Shift><Primary>s"),
            normalized_accelerator_key("<Ctrl><Shift>S")
        );
        assert_eq!(crate::accelerator::strip_mnemonic("Open (_O)…"), "Open…");
    }

    #[test]
    fn builtin_mappings_localize_recursively_while_user_mappings_stay_verbatim() {
        fn mock_label(s: &str) -> String {
            format!("JA:{s}")
        }
        fn mock_app(s: &str) -> String {
            format!("APP_JA:{s}")
        }

        let dir = tempfile::tempdir().unwrap();
        let builtin_dir = dir.path().join("builtin");
        let user_dir = dir.path().join("user");
        fs::create_dir_all(builtin_dir.join("apps")).unwrap();
        fs::create_dir_all(user_dir.join("apps")).unwrap();

        fs::write(
            builtin_dir.join("index.json"),
            r#"{"format":1,"apps":["nativeapp.json"]}"#,
        )
        .unwrap();
        fs::write(
            builtin_dir.join("apps/nativeapp.json"),
            r#"{
              "format": 1,
              "app": "nativeapp",
              "name": "Calculator",
              "identifiers": ["nativeapp"],
              "menus": [{"label": "File", "items": [
                {"label": "Sub", "items": [{"label": "Quit", "shortcut": "<Ctrl>Q"}]}
              ]}]
            }"#,
        )
        .unwrap();
        let user_raw = build_raw_mapping(
            "customapp",
            "Calculator",
            &["customapp".into()],
            &[ShortcutMenuDef {
                label: "File".into(),
                items: vec![ShortcutItem {
                    separator: false,
                    label: "Quit".into(),
                    items: None,
                    action: None,
                    target: None,
                    shortcut: Some("<Ctrl>Q".into()),
                    gsettings: None,
                }],
            }],
            false,
        );
        write_user_mapping(&user_dir.join("apps"), "customapp", &user_raw).unwrap();

        let mut store = ShortcutStore::new(builtin_dir, user_dir);
        store.reload_with(mock_label, mock_app);

        let b = store.mapping("nativeapp").unwrap();
        assert_eq!(b.name, "APP_JA:Calculator");
        assert_eq!(b.menus[0].label, "JA:File");
        assert_eq!(b.menus[0].items[0].label, "JA:Sub");
        assert_eq!(
            b.menus[0].items[0].items.as_ref().unwrap()[0].label,
            "JA:Quit"
        );

        let u = store.mapping("customapp").unwrap();
        assert_eq!(u.name, "Calculator");
        assert_eq!(u.menus[0].label, "File");
        assert_eq!(u.menus[0].items[0].label, "Quit");
    }
}
