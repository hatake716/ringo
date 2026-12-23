//! Native Rust port of `desktop/ringo/ui/tests/test_gtk_palette.py`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::gtk_palette::{
    self as gp, DARK_QUERY, FALLBACK_REFERENCES, PALETTE_BEGIN, PALETTE_END, Rule, Sheet,
};
use crate::verify::{ScopedTempDir, Suite, TestOutcome, TestResult};
use crate::{vassert, vassert_eq, vassert_ne, vfail, vskip};

const GOOD: &str = "
@define-color x_fg #000000;
@media (prefers-color-scheme: dark) {
  @define-color x_fg #ffffff;
}
:root { --a: #111111; }
@media (prefers-color-scheme: dark) {
  :root { --a: #eeeeee; }
}
label { color: @x_fg; }
";

const GTK3_GOOD: &str = "
/* @palette-begin */
@define-color x_fg #000000;
@define-color x_bg #ffffff;
@media (prefers-color-scheme: dark) {
  @define-color x_fg #ffffff;
  @define-color x_bg #000000;
}
@media (palette: fallback) {
  @define-color x_fg @theme_fg_color;
  @define-color x_bg alpha(@theme_bg_color, 0.9);
}
/* @palette-end */
label { color: @x_fg; background-color: @x_bg; }
";

const BUTTON_SUFFIXES: &[&str] = &[
    "",
    "_sheen_top",
    "_sheen_bottom",
    "_edge",
    "_highlight",
    "_shadow",
    "_hover",
    "_hover_edge",
    "_hover_highlight",
    "_hover_shadow",
    "_active",
    "_active_edge",
    "_active_inset",
];

const BUILTIN_THEMES: &[&str] = &[
    "Adwaita-gtk-contained.css",
    "Adwaita-gtk-contained-dark.css",
    "HighContrast-gtk-contained.css",
    "HighContrast-gtk-contained-inverse.css",
    "WhiteSur-Light.css",
    "WhiteSur-Dark.css",
];

fn build_tool() -> String {
    std::env::var("RINGO_BUILD_TOOL").unwrap_or_else(|_| "ringo-build-tool".to_string())
}

fn themes_dir() -> PathBuf {
    if let Ok(v) = std::env::var("GTK_PALETTE_THEMES") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from("desktop/ringo/themes")
}

fn is_strict() -> bool {
    std::env::var("GTK_PALETTE_STRICT").is_ok_and(|v| v == "1")
}

fn material(var: &str) -> Result<Result<PathBuf, String>, String> {
    if let Ok(val) = std::env::var(var) {
        if !val.is_empty() {
            let p = PathBuf::from(val);
            if p.is_dir() {
                return Ok(Ok(p));
            }
        }
    }
    if is_strict() {
        Err(format!("{var} が無い (GTK_PALETTE_STRICT=1)"))
    } else {
        Ok(Err(format!("{var} が無い")))
    }
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn names_in(value: &str) -> Vec<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && i + 1 < bytes.len() && is_name_start(bytes[i + 1]) {
            let start = i + 1;
            let mut j = start + 1;
            while j < bytes.len() && is_name_char(bytes[j]) {
                j += 1;
            }
            out.push(value[start..j].to_string());
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

fn references(rules: &[Rule]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for rule in rules {
        for (_, val) in &rule.declarations {
            for name in names_in(val) {
                out.push((name, rule.line));
            }
        }
    }
    out
}

fn palettes(sheet: &Sheet) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut light = BTreeMap::new();
    for (n, v, _) in &sheet.defines {
        light.insert(n.clone(), v.clone());
    }
    let mut dark = light.clone();
    for m in &sheet.media {
        if m.query == DARK_QUERY {
            for (n, v, _) in &m.body.defines {
                dark.insert(n.clone(), v.clone());
            }
        }
    }
    (light, dark)
}

fn defined_names(css: &str) -> BTreeSet<String> {
    let stripped = gp::strip_comments(css);
    let mut out = BTreeSet::new();
    let mut rest = stripped.as_str();
    let needle = "@define-color";
    while let Some(pos) = rest.find(needle) {
        let after = &rest[pos + needle.len()..];
        let trimmed = after.trim_start();
        if after.len() == trimmed.len() {
            rest = after;
            continue;
        }
        let b = trimmed.as_bytes();
        if !b.is_empty() && is_name_start(b[0]) {
            let mut j = 1;
            while j < b.len() && is_name_char(b[j]) {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_whitespace() {
                out.insert(trimmed[..j].to_string());
            }
            rest = &trimmed[j..];
        } else {
            rest = trimmed;
        }
    }
    out
}

fn check_sheet_cli(path: &Path) -> Result<(), String> {
    let out = Command::new(build_tool())
        .args(["gtk-palette", "check"])
        .arg(path)
        .output()
        .map_err(|e| format!("spawn ringo-build-tool: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Err(if !err.is_empty() { err } else { stdout });
    }
    Ok(())
}

fn parse_palette_file(path: &Path) -> Result<(BTreeMap<String, String>, String), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut defines = BTreeMap::new();
    let mut rest = Vec::new();
    for line in text.lines() {
        if let Some(after) = line.strip_prefix("@define-color") {
            let trimmed = after.trim_start();
            if after.len() != trimmed.len() {
                let bytes = trimmed.as_bytes();
                if !bytes.is_empty() && is_name_start(bytes[0]) {
                    let mut j = 1;
                    while j < bytes.len() && is_name_char(bytes[j]) {
                        j += 1;
                    }
                    let rest_after_name = &trimmed[j..];
                    if rest_after_name.starts_with(char::is_whitespace) {
                        let val_part = rest_after_name.trim();
                        if let Some(val) = val_part.strip_suffix(';') {
                            defines.insert(trimmed[..j].to_string(), val.to_string());
                            continue;
                        }
                    }
                }
            }
        }
        rest.push(line);
    }
    Ok((defines, rest.join("\n").trim().to_string()))
}

struct SplitOut {
    user: String,
    light: BTreeMap<String, String>,
    dark: BTreeMap<String, String>,
    light_rules: String,
    fallback: BTreeMap<String, String>,
}

fn split_gtk3_cli(source: &str) -> Result<SplitOut, String> {
    let td = ScopedTempDir::new("gtk-palette-split-")?;
    let src = td.path().join("src.css");
    let user_p = td.path().join("user.css");
    let light_p = td.path().join("light.css");
    let dark_p = td.path().join("dark.css");
    let fb_p = td.path().join("fallback.css");
    fs::write(&src, source).map_err(|e| format!("write src.css: {e}"))?;
    let out = Command::new(build_tool())
        .args(["gtk-palette", "gtk3"])
        .args([&src, &user_p, &light_p, &dark_p, &fb_p])
        .output()
        .map_err(|e| format!("spawn ringo-build-tool: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Err(if !err.is_empty() { err } else { stdout });
    }
    let (light, light_rules) = parse_palette_file(&light_p)?;
    let (dark, _) = parse_palette_file(&dark_p)?;
    let (fallback, _) = parse_palette_file(&fb_p)?;
    let user = fs::read_to_string(&user_p).map_err(|e| format!("read user.css: {e}"))?;
    Ok(SplitOut {
        user,
        light,
        dark,
        light_rules,
        fallback,
    })
}

fn names_leaking_into_dark(sheet: &Sheet, same_in_both: &BTreeSet<&str>) -> BTreeMap<String, usize> {
    let mut top: BTreeMap<&str, (&str, usize)> = BTreeMap::new();
    for (n, v, l) in &sheet.defines {
        top.insert(n.as_str(), (v.as_str(), *l));
    }
    let mut dark_defines: Vec<(&str, &str, usize)> = Vec::new();
    let mut dark_names: BTreeSet<&str> = BTreeSet::new();
    let mut shared: Vec<&Rule> = sheet.rules.iter().collect();
    for m in &sheet.media {
        if m.query == DARK_QUERY {
            for (n, v, l) in &m.body.defines {
                dark_defines.push((n.as_str(), v.as_str(), *l));
                dark_names.insert(n.as_str());
            }
            for r in &m.body.rules {
                shared.push(r);
            }
        }
    }
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    for r in shared {
        for (_, val) in &r.declarations {
            for ref_name in names_in(val) {
                queue.push_back((ref_name, r.line));
            }
        }
    }
    for (_, val, line) in dark_defines {
        for ref_name in names_in(val) {
            queue.push_back((ref_name, line));
        }
    }

    let mut found = BTreeMap::new();
    let mut seen = BTreeSet::new();
    while let Some((name, line)) = queue.pop_front() {
        if dark_names.contains(name.as_str()) || seen.contains(&name) {
            continue;
        }
        seen.insert(name.clone());
        if !same_in_both.contains(name.as_str()) {
            found.insert(name.clone(), line);
        }
        if let Some((val, where_line)) = top.get(name.as_str()) {
            for ref_name in names_in(val) {
                queue.push_back((ref_name, *where_line));
            }
        }
    }
    found
}

fn split_selectors(selector: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut cur = String::new();
    for ch in selector.chars() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
        }
        if ch == ',' && depth == 0 {
            let trimmed = cur.trim().to_string();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let trimmed = cur.trim().to_string();
    if !trimmed.is_empty() {
        parts.push(trimmed);
    }
    parts
}

fn specificity_of(compound: &str) -> Result<(usize, usize, usize), String> {
    let bytes = compound.as_bytes();
    let (mut ids, mut cls, mut elements) = (0, 0, 0);
    let mut pos = 0;
    while pos < bytes.len() {
        if pos == 0 && (bytes[pos].is_ascii_alphabetic() || bytes[pos] == b'*') {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            if &compound[pos..j] != "*" {
                elements += 1;
            }
            pos = j;
        } else if bytes[pos] == b'.' {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            if j == pos + 1 {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            cls += 1;
            pos = j;
        } else if bytes[pos] == b'#' {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            if j == pos + 1 {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            ids += 1;
            pos = j;
        } else if compound[pos..].starts_with(":not(") {
            let start = pos + 5;
            let end_rel = compound[start..]
                .find(')')
                .ok_or_else(|| format!("読めないセレクタ: {compound:?}"))?;
            let inner = &compound[start..start + end_rel];
            if inner.contains('(') {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            let (di, dc, de) = specificity_of(inner.trim())?;
            ids += di;
            cls += dc;
            elements += de;
            pos = start + end_rel + 1;
        } else if bytes[pos] == b':' {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            if j == pos + 1 {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            cls += 1;
            pos = j;
        } else {
            return Err(format!("読めないセレクタ: {compound:?}"));
        }
    }
    Ok((ids, cls, elements))
}

fn compound_match(
    compound: &str,
    element: &str,
    classes: &BTreeSet<&str>,
    states: &BTreeSet<&str>,
) -> Result<Option<(usize, usize, usize)>, String> {
    let bytes = compound.as_bytes();
    let (mut ids, mut cls, mut elements) = (0, 0, 0);
    let mut pos = 0;
    while pos < bytes.len() {
        if pos == 0 && (bytes[pos].is_ascii_alphabetic() || bytes[pos] == b'*') {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            let name = &compound[pos..j];
            if name != "*" {
                if name != element {
                    return Ok(None);
                }
                elements += 1;
            }
            pos = j;
        } else if bytes[pos] == b'.' {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            if j == pos + 1 {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            if !classes.contains(&compound[pos + 1..j]) {
                return Ok(None);
            }
            cls += 1;
            pos = j;
        } else if bytes[pos] == b'#' {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            if j == pos + 1 {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            return Ok(None);
        } else if compound[pos..].starts_with(":not(") {
            let start = pos + 5;
            let end_rel = compound[start..]
                .find(')')
                .ok_or_else(|| format!("読めないセレクタ: {compound:?}"))?;
            let inner = compound[start..start + end_rel].trim();
            if inner.contains('(') {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            if compound_match(inner, element, classes, states)?.is_some() {
                return Ok(None);
            }
            let (di, dc, de) = specificity_of(inner)?;
            ids += di;
            cls += dc;
            elements += de;
            pos = start + end_rel + 1;
        } else if bytes[pos] == b':' {
            let mut j = pos + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            if j == pos + 1 {
                return Err(format!("読めないセレクタ: {compound:?}"));
            }
            if !states.contains(&compound[pos + 1..j]) {
                return Ok(None);
            }
            cls += 1;
            pos = j;
        } else {
            return Err(format!("読めないセレクタ: {compound:?}"));
        }
    }
    Ok(Some((ids, cls, elements)))
}

fn shorthands_for(prop: &str) -> &'static [&'static str] {
    match prop {
        "background-color" | "background-image" => &["background", "all"],
        "box-shadow" => &["all"],
        _ => &[],
    }
}

fn winning_rule<'a>(
    rules: &'a [Rule],
    prop: &str,
    element: &str,
    classes: &BTreeSet<&str>,
    states: &BTreeSet<&str>,
) -> Result<Option<(&'a Rule, String)>, String> {
    let shorthands = shorthands_for(prop);
    let mut best: Option<(((usize, usize, usize), usize), &'a Rule, String)> = None;
    for (order, rule) in rules.iter().enumerate() {
        let props = rule.properties();
        if !props.contains(&prop) && !shorthands.iter().any(|s| props.contains(s)) {
            continue;
        }
        for sel in split_selectors(&rule.selector) {
            if sel.chars().any(|c| c.is_whitespace() || matches!(c, '>' | '+' | '~')) {
                continue;
            }
            if let Some(spec) = compound_match(&sel, element, classes, states)? {
                let key = (spec, order);
                if best.as_ref().is_none_or(|(bkey, _, _)| key >= *bkey) {
                    best = Some((key, rule, sel));
                }
            }
        }
    }
    Ok(best.map(|(_, r, s)| (r, s)))
}

fn split_top_level_commas(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in value.char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
        } else if ch == ',' && depth == 0 {
            parts.push(&value[start..i]);
            start = i + 1;
        }
    }
    parts.push(&value[start..]);
    parts
}

fn tooltip_losers(
    rules: &[Rule],
    states: &BTreeSet<&str>,
    classes: &BTreeSet<&str>,
) -> Result<Vec<String>, String> {
    let mut problems = Vec::new();
    for prop in ["background-color", "background-image"] {
        let Some((rule, sel)) = winning_rule(rules, prop, "tooltip", classes, states)? else {
            problems.push(format!("ツールチップの {prop} を決める規則が無い"));
            continue;
        };
        let decl_map: BTreeMap<&str, &str> = rule
            .declarations
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let value = decl_map
            .get(prop)
            .copied()
            .or_else(|| {
                shorthands_for(prop)
                    .iter()
                    .find_map(|s| decl_map.get(*s).copied())
            })
            .unwrap_or("");
        if !value.contains("@liquid_tooltip") {
            let sorted_states: Vec<&&str> = states.iter().collect();
            problems.push(format!(
                "{sorted_states:?} のツールチップの {prop} が {sel:?} ({} 行目、パレットを除いた位置) の {value:?} に負けている",
                rule.line
            ));
        }
    }
    if let Some((rule, sel)) = winning_rule(rules, "box-shadow", "tooltip", classes, states)? {
        let decl_map: BTreeMap<&str, &str> = rule
            .declarations
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let value = decl_map.get("box-shadow").copied().unwrap_or("");
        let outer: Vec<&str> = split_top_level_commas(value)
            .into_iter()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with("inset") && *s != "none")
            .collect();
        if !outer.is_empty() {
            let sorted_states: Vec<&&str> = states.iter().collect();
            problems.push(format!(
                "{sorted_states:?} のツールチップに外側の影 {outer:?} がある ({sel:?}、{} 行目、パレットを除いた位置)",
                rule.line
            ));
        }
    }
    Ok(problems)
}

fn gtk3_probe_path() -> Result<Result<PathBuf, String>, String> {
    if let Ok(v) = std::env::var("RINGO_GTK3_CSS_PROBE") {
        if !v.is_empty() {
            let p = PathBuf::from(v);
            if p.is_file() {
                return Ok(Ok(p));
            }
        }
    }
    if is_strict() {
        Err("RINGO_GTK3_CSS_PROBE が無い (GTK_PALETTE_STRICT=1)".to_string())
    } else {
        Ok(Err("RINGO_GTK3_CSS_PROBE が無い".to_string()))
    }
}

fn probe_load(probe: &Path, path: &Path) -> Result<String, String> {
    let out = Command::new(probe)
        .arg(path)
        .output()
        .map_err(|e| format!("spawn {}: {e}", probe.display()))?;
    if !out.status.success() {
        return Err(format!(
            "gtk3-css-probe failed on {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn assert_mirrors(
    palette: &BTreeMap<String, String>,
    pairs: &[(&str, &str)],
    where_name: &str,
) -> Result<(), String> {
    for &(copy, orig) in pairs {
        let actual = palette
            .get(copy)
            .ok_or_else(|| format!("{where_name}: missing {copy}"))?;
        let expected = palette
            .get(orig)
            .map(String::as_str)
            .unwrap_or(orig);
        vassert_eq!(actual.as_str(), expected, "{where_name}: mirror {copy}");
    }
    Ok(())
}

pub fn run() -> i32 {
    let mut suite = Suite::new("gtk_palette");

    // RealSheets
    suite.run("RealSheets::test_gtk4_and_nautilus_pass", || -> TestResult {
        check_sheet_cli(&themes_dir().join("ringo-gtk4.css"))?;
        Ok(TestOutcome::Pass)
    });

    suite.run("RealSheets::test_gtk3_splits_into_rules_and_two_palettes", || -> TestResult {
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        let light_keys: BTreeSet<&str> = split.light.keys().map(String::as_str).collect();
        let dark_keys: BTreeSet<&str> = split.dark.keys().map(String::as_str).collect();
        let fb_keys: BTreeSet<&str> = split.fallback.keys().map(String::as_str).collect();
        vassert_eq!(light_keys, dark_keys);
        vassert_eq!(light_keys, fb_keys);
        let user_sheet = gp::parse(&gp::strip_comments(&split.user), None, 0)?;
        vassert!(user_sheet.defines.is_empty());
        vassert!(user_sheet.media.is_empty());
        vassert_eq!(split.dark.get("liquid_window").map(String::as_str), Some("rgb(18, 20, 27)"));
        vassert_eq!(split.dark.get("liquid_accent").map(String::as_str), Some("#0a84ff"));
        vassert_ne!(split.light.get("liquid_window"), split.dark.get("liquid_window"));
        vassert!(split.light_rules.contains("suggested-action"));
        Ok(TestOutcome::Pass)
    });

    // DarkMirrors
    suite.run("DarkMirrors::test_gtk3_dark_mirrors", || -> TestResult {
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        assert_mirrors(&split.light, &[("liquid_menu_hover", "liquid_row_hover")], "gtk3 light")?;
        let mut owned_pairs: Vec<(String, String)> = vec![
            ("liquid_menu_hover", "liquid_row_hover"),
            ("liquid_view_selected", "liquid_view"),
            ("liquid_view_selected_backdrop", "liquid_view"),
            ("liquid_selected_backdrop", "liquid_selected"),
            ("liquid_selected_backdrop_fg", "#ffffff"),
            ("liquid_button_checked", "liquid_button"),
            ("liquid_button_checked_sheen_top", "liquid_button_sheen_top"),
            ("liquid_button_checked_sheen_bottom", "liquid_button_sheen_bottom"),
            ("liquid_button_checked_tint", "liquid_button"),
            ("liquid_button_flat_checked", "liquid_button_active"),
            ("liquid_destructive_hover", "liquid_button_hover"),
            ("liquid_destructive_active", "liquid_button_active"),
            ("liquid_suggested_hover", "liquid_button_hover"),
            ("liquid_suggested_active", "liquid_button_active"),
            ("liquid_osd_button", "liquid_button"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        for s in BUTTON_SUFFIXES {
            owned_pairs.push((format!("liquid_dark_button{s}"), format!("liquid_button{s}")));
        }
        for s in ["", "_sheen_top", "_sheen_bottom", "_edge", "_highlight", "_lowline", "_shadow"] {
            owned_pairs.push((format!("liquid_tooltip{s}"), format!("liquid_floating{s}")));
        }
        let pair_refs: Vec<(&str, &str)> = owned_pairs
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_mirrors(&split.dark, &pair_refs, "gtk3 dark")?;
        for s in BUTTON_SUFFIXES {
            let k = format!("liquid_dark_button{s}");
            let orig = format!("liquid_button{s}");
            vassert_eq!(split.light.get(&k), split.dark.get(&orig), "light {k}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("DarkMirrors::test_gtk4_dark_button_copies", || -> TestResult {
        let src = fs::read_to_string(themes_dir().join("ringo-gtk4.css"))
            .map_err(|e| format!("read ringo-gtk4.css: {e}"))?;
        let sheet = gp::parse(&gp::strip_comments(&src), None, 0)?;
        let (light, dark) = palettes(&sheet);
        for s in BUTTON_SUFFIXES {
            let k = format!("liquid_dark_button{s}");
            let orig = format!("liquid_button{s}");
            vassert_eq!(light.get(&k), dark.get(&orig), "gtk4 light {k}");
            vassert_eq!(dark.get(&k), dark.get(&orig), "gtk4 dark {k}");
        }
        Ok(TestOutcome::Pass)
    });

    // LightOnlyNames
    let same_in_both_table: &[(&str, &[&str])] = &[
        (
            "ringo-gtk4.css",
            &[
                "liquid_osd",
                "liquid_osd_sheen_top",
                "liquid_osd_sheen_bottom",
                "liquid_osd_edge",
                "liquid_osd_highlight",
                "liquid_osd_lowline",
                "liquid_osd_shadow",
                "liquid_accent_highlight",
                "liquid_switch_on_highlight",
            ],
        ),
    ];

    suite.run("LightOnlyNames::test_shared_rules_use_only_dark_redefined_names", || -> TestResult {
        for &(name, same) in same_in_both_table {
            let src = fs::read_to_string(themes_dir().join(name))
                .map_err(|e| format!("read {name}: {e}"))?;
            let sheet = gp::parse(&gp::strip_comments(&src), None, 0)?;
            let same_set: BTreeSet<&str> = same.iter().copied().collect();
            let leaked = names_leaking_into_dark(&sheet, &same_set);
            vassert!(
                leaked.is_empty(),
                "{name}: ダークで定義し直していない名前をダークで使っている: {leaked:?}"
            );
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("LightOnlyNames::test_same_in_both_list_is_current", || -> TestResult {
        for &(sheet_name, same) in same_in_both_table {
            let src = fs::read_to_string(themes_dir().join(sheet_name))
                .map_err(|e| format!("read {sheet_name}: {e}"))?;
            let sheet = gp::parse(&gp::strip_comments(&src), None, 0)?;
            let (light, _) = palettes(&sheet);
            let dark_names: BTreeSet<&str> = sheet
                .media
                .iter()
                .filter(|m| m.query == DARK_QUERY)
                .flat_map(|m| m.body.defines.iter().map(|(n, _, _)| n.as_str()))
                .collect();
            for &name in same {
                vassert!(light.contains_key(name), "{sheet_name}: missing {name}");
                vassert!(!dark_names.contains(name), "{sheet_name}: {name} redefined in dark");
                vassert!(names_in(&light[name]).is_empty(), "{sheet_name}: {name} references another name");
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("LightOnlyNames::test_detects_light_default_in_shared_rule", || -> TestResult {
        let empty = BTreeSet::new();
        let broken = gp::parse(
            &gp::strip_comments(&format!(
                "{GOOD}\n@define-color x_light_only #123456;\nbox {{ color: @x_light_only; }}\n"
            )),
            None,
            0,
        )?;
        vassert!(names_leaking_into_dark(&broken, &empty).contains_key("x_light_only"));
        let fine = gp::parse(
            &gp::strip_comments(&format!(
                "{GOOD}\n@define-color x_light_only #123456;\n@media (prefers-color-scheme: light) {{ box {{ color: @x_light_only; }} }}\n"
            )),
            None,
            0,
        )?;
        vassert!(!names_leaking_into_dark(&fine, &empty).contains_key("x_light_only"));
        let good = gp::parse(&gp::strip_comments(GOOD), None, 0)?;
        vassert!(names_leaking_into_dark(&good, &empty).is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("LightOnlyNames::test_detects_light_default_in_dark_define", || -> TestResult {
        let empty = BTreeSet::new();
        let mk = |rhs: &str| {
            format!(
                "
@define-color x_fg #000000;
@define-color x_bg #ffffff;
@define-color x_light_only #123456;
@define-color x_alias @x_light_only;
@media (prefers-color-scheme: dark) {{
  @define-color x_bg #111111;
  @define-color x_fg {rhs};
}}
label {{ color: @x_fg; background-color: @x_bg; }}
@media (prefers-color-scheme: light) {{ box {{ color: @x_light_only; }} }}
"
            )
        };
        let direct = gp::parse(&gp::strip_comments(&mk("@x_light_only")), None, 0)?;
        let dkeys: BTreeSet<String> = names_leaking_into_dark(&direct, &empty).into_keys().collect();
        vassert_eq!(dkeys, BTreeSet::from(["x_light_only".to_string()]));

        let chained = gp::parse(&gp::strip_comments(&mk("@x_alias")), None, 0)?;
        let ckeys: BTreeSet<String> = names_leaking_into_dark(&chained, &empty).into_keys().collect();
        vassert_eq!(ckeys, BTreeSet::from(["x_alias".to_string(), "x_light_only".to_string()]));
        let alias_allowed = BTreeSet::from(["x_alias"]);
        let akeys: BTreeSet<String> = names_leaking_into_dark(&chained, &alias_allowed).into_keys().collect();
        vassert_eq!(akeys, BTreeSet::from(["x_light_only".to_string()]));

        let fine = gp::parse(&gp::strip_comments(&mk("@x_bg")), None, 0)?;
        vassert!(names_leaking_into_dark(&fine, &empty).is_empty());
        Ok(TestOutcome::Pass)
    });

    // Gtk3Fallback
    suite.run("Gtk3Fallback::test_covers_every_name_the_rules_use", || -> TestResult {
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        let fb_names: BTreeSet<String> = split.fallback.keys().cloned().collect();
        let user_sheet = gp::parse(&gp::strip_comments(&split.user), None, 0)?;
        let used: BTreeSet<String> = references(&user_sheet.rules).into_iter().map(|(n, _)| n).collect();
        vassert!(!used.is_empty(), "規則から名前を 1 つも拾えていない");
        let missing: Vec<_> = used.difference(&fb_names).collect();
        vassert!(missing.is_empty(), "missing in fallback: {missing:?}");

        let light_sheet = gp::parse(&gp::strip_comments(&split.light_rules), None, 0)?;
        let light_used: BTreeSet<String> = references(&light_sheet.rules).into_iter().map(|(n, _)| n).collect();
        let light_missing: Vec<_> = light_used.difference(&fb_names).collect();
        vassert!(light_missing.is_empty(), "light rules missing in fallback: {light_missing:?}");
        Ok(TestOutcome::Pass)
    });

    suite.run("Gtk3Fallback::test_aliases_point_only_at_standard_names", || -> TestResult {
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        for (name, val) in &split.fallback {
            for r in names_in(val) {
                vassert!(FALLBACK_REFERENCES.contains(&r.as_str()), "{name} -> @{r}");
                vassert!(!r.starts_with("liquid_"), "{name} -> @{r}");
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("Gtk3Fallback::test_standard_names_exist_in_every_theme", || -> TestResult {
        let builtin = match material("GTK_PALETTE_BUILTIN")? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        let fb_refs: BTreeSet<&str> = FALLBACK_REFERENCES.iter().copied().collect();
        for val in split.fallback.values() {
            for r in names_in(val) {
                vassert!(fb_refs.contains(r.as_str()), "unexpected fallback ref @{r}");
            }
        }
        for file in BUILTIN_THEMES {
            let css = fs::read_to_string(builtin.join(file))
                .map_err(|e| format!("read {file}: {e}"))?;
            let names = defined_names(&css);
            vassert!(names.len() > 10, "{file} から名前を読めていない");
            let missing: Vec<_> = FALLBACK_REFERENCES
                .iter()
                .filter(|n| !names.contains(**n))
                .collect();
            vassert!(missing.is_empty(), "{file} missing standard names: {missing:?}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("Gtk3Fallback::test_themes_with_the_palette_do_not_need_the_fallback", || -> TestResult {
        let themes = match material("GTK_PALETTE_GTK_THEMES")? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        for name in ["Ringo-Light", "Ringo-Dark"] {
            let css = fs::read_to_string(themes.join(name).join("gtk-3.0/gtk.css"))
                .map_err(|e| format!("read {name}: {e}"))?;
            let names = defined_names(&css);
            let missing: Vec<_> = split.fallback.keys().filter(|k| !names.contains(*k)).collect();
            vassert!(missing.is_empty(), "{name} missing: {missing:?}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("Gtk3Fallback::test_key_themes_carry_the_whole_fallback", || -> TestResult {
        let keys = match material("GTK_PALETTE_KEY_THEMES")? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        let expected_names: BTreeSet<String> = split.fallback.keys().cloned().collect();
        for name in ["Default", "Emacs"] {
            let css = fs::read_to_string(keys.join(name).join("gtk-3.0/gtk-keys.css"))
                .map_err(|e| format!("read {name}: {e}"))?;
            vassert_eq!(defined_names(&css), expected_names, "{name}");
            for (color, val) in &split.fallback {
                let needle = format!("@define-color {color} {val};");
                vassert!(css.contains(&needle), "{name} missing {needle}");
            }
        }
        let emacs = fs::read_to_string(keys.join("Emacs/gtk-3.0/gtk-keys.css"))
            .map_err(|e| format!("read Emacs: {e}"))?;
        vassert!(emacs.contains("@binding-set gtk-emacs-text-entry"));
        Ok(TestOutcome::Pass)
    });

    // TooltipBackground
    let load_user_rules = || -> Result<Vec<Rule>, String> {
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let split = split_gtk3_cli(&src)?;
        Ok(gp::parse(&gp::strip_comments(&split.user), None, 0)?.rules)
    };

    suite.run("TooltipBackground::test_normal_and_backdrop", || -> TestResult {
        let rules = load_user_rules()?;
        let bg_csd = BTreeSet::from(["background", "csd"]);
        let bg_only = BTreeSet::from(["background"]);
        let empty = BTreeSet::new();
        let backdrop = BTreeSet::from(["backdrop"]);
        for classes in [&bg_csd, &bg_only] {
            for states in [&empty, &backdrop] {
                let problems = tooltip_losers(&rules, states, classes)?;
                vassert!(problems.is_empty(), "{problems:?}");
            }
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("TooltipBackground::test_detects_shorthand", || -> TestResult {
        let mut rules = load_user_rules()?;
        let bg_csd = BTreeSet::from(["background", "csd"]);
        let empty = BTreeSet::new();
        let mut broken = rules.clone();
        broken.push(Rule {
            selector: ".background.csd".to_string(),
            declarations: vec![("background".to_string(), "@liquid_window".to_string())],
            line: 0,
        });
        vassert!(!tooltip_losers(&broken, &empty, &bg_csd)?.is_empty());
        rules.push(Rule {
            selector: ".background.csd".to_string(),
            declarations: vec![("background-clip".to_string(), "border-box".to_string())],
            line: 0,
        });
        vassert!(tooltip_losers(&rules, &empty, &bg_csd)?.is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("TooltipBackground::test_detects_losing_selector", || -> TestResult {
        let rules: Vec<Rule> = load_user_rules()?
            .into_iter()
            .map(|r| Rule {
                selector: r
                    .selector
                    .replace("tooltip.background:backdrop,", "")
                    .replace("tooltip.background,", ""),
                declarations: r.declarations,
                line: r.line,
            })
            .collect();
        let bg_csd = BTreeSet::from(["background", "csd"]);
        vassert!(!tooltip_losers(&rules, &BTreeSet::new(), &bg_csd)?.is_empty());
        vassert!(!tooltip_losers(&rules, &BTreeSet::from(["backdrop"]), &bg_csd)?.is_empty());
        Ok(TestOutcome::Pass)
    });

    suite.run("TooltipBackground::test_detects_outer_shadow", || -> TestResult {
        let orig = load_user_rules()?;
        let rules: Vec<Rule> = orig
            .iter()
            .filter(|r| {
                !(r.selector.starts_with("tooltip.background")
                    && r.properties() == vec!["box-shadow"])
            })
            .cloned()
            .collect();
        vassert_eq!(rules.len(), orig.len() - 1);
        let probs = tooltip_losers(&rules, &BTreeSet::new(), &BTreeSet::from(["background", "csd"]))?;
        vassert!(probs.iter().any(|p| p.contains("外側の影")));
        Ok(TestOutcome::Pass)
    });

    suite.run("TooltipBackground::test_matcher", || -> TestResult {
        vassert_eq!(
            compound_match("tooltip.background", "tooltip", &BTreeSet::from(["background"]), &BTreeSet::new())?,
            Some((0, 1, 1))
        );
        vassert_eq!(
            compound_match(".background:backdrop", "tooltip", &BTreeSet::from(["background"]), &BTreeSet::from(["backdrop"]))?,
            Some((0, 2, 0))
        );
        vassert_eq!(
            compound_match(".background:backdrop", "tooltip", &BTreeSet::from(["background"]), &BTreeSet::new())?,
            None
        );
        vassert_eq!(
            compound_match("window", "tooltip", &BTreeSet::from(["background"]), &BTreeSet::new())?,
            None
        );
        vassert_eq!(
            compound_match("button:not(.flat)", "button", &BTreeSet::new(), &BTreeSet::new())?,
            Some((0, 1, 1))
        );
        vassert_eq!(
            compound_match("button:not(.flat)", "button", &BTreeSet::from(["flat"]), &BTreeSet::new())?,
            None
        );
        Ok(TestOutcome::Pass)
    });

    // Gtk3Parses
    suite.run("Gtk3Parses::test_key_themes_parse", || -> TestResult {
        let probe = match gtk3_probe_path()? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let keys = match material("GTK_PALETTE_KEY_THEMES")? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let names: BTreeSet<String> = split_gtk3_cli(&src)?.fallback.into_keys().collect();
        for name in ["Default", "Emacs"] {
            let printed = probe_load(&probe, &keys.join(name).join("gtk-3.0/gtk-keys.css"))?;
            vassert_eq!(defined_names(&printed), names, "{name}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("Gtk3Parses::test_macos_themes_parse", || -> TestResult {
        let probe = match gtk3_probe_path()? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let themes = match material("GTK_PALETTE_GTK_THEMES")? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let src = fs::read_to_string(themes_dir().join("ringo-gtk3.css"))
            .map_err(|e| format!("read ringo-gtk3.css: {e}"))?;
        let names: BTreeSet<String> = split_gtk3_cli(&src)?.light.into_keys().collect();
        let import_line = "@import url(\"resource:///org/gnome/theme/gtk.css\");";
        for name in ["Ringo-Light", "Ringo-Dark"] {
            let text = fs::read_to_string(themes.join(name).join("gtk-3.0/gtk.css"))
                .map_err(|e| format!("read {name}: {e}"))?;
            vassert_eq!(text.matches(import_line).count(), 1);
            let td = ScopedTempDir::new("gtk3-parse-")?;
            let own = td.path().join("gtk.css");
            fs::write(&own, text.replace(import_line, ""))
                .map_err(|e| format!("write own gtk.css: {e}"))?;
            let printed = probe_load(&probe, &own)?;
            let got = defined_names(&printed);
            let missing: Vec<_> = names.difference(&got).collect();
            vassert!(missing.is_empty(), "{name} missing parsed colors: {missing:?}");
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("Gtk3Parses::test_detects_broken_define", || -> TestResult {
        let probe = match gtk3_probe_path()? {
            Ok(p) => p,
            Err(r) => vskip!("{r}"),
        };
        let td = ScopedTempDir::new("gtk3-broken-")?;
        let path = td.path().join("gtk-keys.css");
        fs::write(
            &path,
            "@define-color liquid_window @theme_bg_color;\n@define-color liquid_view mix(@theme_bg_color);\n",
        )
        .map_err(|e| format!("write broken css: {e}"))?;
        vassert!(probe_load(&probe, &path).is_err(), "expected broken define to fail");
        Ok(TestOutcome::Pass)
    });

    // BrokenSheets
    let check_text = |text: &str| -> Result<(), String> {
        let td = ScopedTempDir::new("gtk-palette-broken-")?;
        let p = td.path().join("sheet.css");
        fs::write(&p, text).map_err(|e| format!("write sheet.css: {e}"))?;
        check_sheet_cli(&p)
    };

    let expect_err_contains = |res: Result<(), String>, needle: &str| -> TestResult {
        match res {
            Ok(()) => vfail!("expected error containing {needle:?}, got Ok"),
            Err(msg) => {
                vassert!(msg.contains(needle), "expected {needle:?} in error {msg:?}");
                Ok(TestOutcome::Pass)
            }
        }
    };

    suite.run("BrokenSheets::test_good_sheet_passes", || {
        check_text(GOOD)?;
        Ok(TestOutcome::Pass)
    });

    suite.run("BrokenSheets::test_misspelt_name_fails", || {
        expect_err_contains(
            check_text(&GOOD.replace("color: @x_fg;", "color: @x_fgg;")),
            "x_fgg",
        )
    });

    suite.run("BrokenSheets::test_name_defined_only_for_dark_fails", || {
        expect_err_contains(
            check_text(&GOOD.replace("  @define-color x_fg #ffffff;", "  @define-color x_bg #ffffff;")),
            "x_bg",
        )
    });

    suite.run("BrokenSheets::test_css_variable_pair_mismatch_fails", || {
        expect_err_contains(
            check_text(&GOOD.replace(":root { --a: #111111; }", ":root { --a: #111111; --b: #222222; }")),
            "--b",
        )
    });

    suite.run("BrokenSheets::test_dark_rule_without_light_pair_fails", || {
        expect_err_contains(
            check_text(&GOOD.replace(":root { --a: #111111; }\n", "")),
            "対が無い",
        )
    });

    suite.run("BrokenSheets::test_empty_selector_fails", || {
        expect_err_contains(
            check_text(&format!("{GOOD}\n{{ color: red; }}\n")),
            "セレクタの無い",
        )
    });

    suite.run("BrokenSheets::test_framework_accent_bg_color_reference_passes", || {
        check_text(&format!(
            "{GOOD}\n@media (prefers-color-scheme: light) {{ :root {{ --native-accent: @accent_bg_color; }} }}\n"
        ))?;
        Ok(TestOutcome::Pass)
    });

    suite.run("BrokenSheets::test_misspelt_framework_accent_name_fails", || {
        expect_err_contains(
            check_text(&GOOD.replace("color: @x_fg;", "color: @accent_bg_colour;")),
            "accent_bg_colour",
        )
    });

    suite.run("BrokenSheets::test_gtk3_rules_in_dark_palette_are_rejected", || {
        let src = format!(
            "\n{PALETTE_BEGIN}\n@define-color x_fg #000000;\n@media (prefers-color-scheme: dark) {{\n  @define-color x_fg #ffffff;\n  label {{ color: red; }}\n}}\n@media (palette: fallback) {{\n  @define-color x_fg @theme_fg_color;\n}}\n{PALETTE_END}\nlabel {{ color: @x_fg; }}\n"
        );
        expect_err_contains(split_gtk3_cli(&src).map(|_| ()), "ダーク")
    });

    suite.run("BrokenSheets::test_gtk3_define_outside_palette_is_rejected", || {
        let src = format!(
            "\n{PALETTE_BEGIN}\n@define-color x_fg #000000;\n@media (palette: fallback) {{\n  @define-color x_fg @theme_fg_color;\n}}\n{PALETTE_END}\n@define-color x_fg #ffffff;\nlabel {{ color: @x_fg; }}\n"
        );
        expect_err_contains(split_gtk3_cli(&src).map(|_| ()), "パレットの外")
    });

    suite.run("BrokenSheets::test_gtk3_good_sheet_splits_with_fallback", || {
        let split = split_gtk3_cli(GTK3_GOOD)?;
        let expected = BTreeMap::from([
            ("x_fg".to_string(), "@theme_fg_color".to_string()),
            ("x_bg".to_string(), "alpha(@theme_bg_color, 0.9)".to_string()),
        ]);
        vassert_eq!(split.fallback, expected);
        Ok(TestOutcome::Pass)
    });

    suite.run("BrokenSheets::test_gtk3_missing_fallback_block_is_rejected", || {
        let start = GTK3_GOOD.find("@media (palette: fallback)").unwrap();
        let anchor = GTK3_GOOD.find("x_bg alpha").unwrap();
        let end = anchor + GTK3_GOOD[anchor..].find('}').unwrap() + 1;
        let broken = format!("{}{}", &GTK3_GOOD[..start], &GTK3_GOOD[end..]);
        expect_err_contains(split_gtk3_cli(&broken).map(|_| ()), "palette: fallback")
    });

    suite.run("BrokenSheets::test_gtk3_name_missing_from_fallback_is_rejected", || {
        let broken = GTK3_GOOD.replace("  @define-color x_bg alpha(@theme_bg_color, 0.9);\n", "");
        let res = split_gtk3_cli(&broken).map(|_| ());
        match res {
            Ok(()) => vfail!("expected error mentioning 代わりのパレット and x_bg"),
            Err(msg) => {
                vassert!(msg.contains("代わりのパレット") && msg.contains("x_bg"), "got: {msg}");
                Ok(TestOutcome::Pass)
            }
        }
    });

    suite.run("BrokenSheets::test_gtk3_fallback_pointing_at_palette_is_rejected", || {
        for target in ["@x_fg", "@theme_unfocused_selected_bg_color", "@accent_bg_color"] {
            let broken = GTK3_GOOD.replace(
                "x_bg alpha(@theme_bg_color, 0.9)",
                &format!("x_bg {target}"),
            );
            expect_err_contains(split_gtk3_cli(&broken).map(|_| ()), "指している")?;
        }
        Ok(TestOutcome::Pass)
    });

    suite.run("BrokenSheets::test_gtk3_rules_in_fallback_are_rejected", || {
        let broken = GTK3_GOOD.replace(
            "  @define-color x_fg @theme_fg_color;\n",
            "  @define-color x_fg @theme_fg_color;\n  label { color: red; }\n",
        );
        expect_err_contains(split_gtk3_cli(&broken).map(|_| ()), "@define-color だけ")
    });

    suite.run("BrokenSheets::test_gtk3_fallback_only_name_is_rejected", || {
        let broken = GTK3_GOOD.replace(
            "  @define-color x_fg @theme_fg_color;\n",
            "  @define-color x_fg @theme_fg_color;\n  @define-color x_extra @theme_fg_color;\n",
        );
        expect_err_contains(split_gtk3_cli(&broken).map(|_| ()), "x_extra")
    });

    suite.finish()
}
