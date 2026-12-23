//! Native Rust replacement for `desktop/ringo/ui/gtk-palette.py`.
//!
//! Validates light/dark `@define-color` palettes and CSS custom property twins
//! in GTK finish sheets, and splits `ringo-gtk3.css` into user rules + light,
//! dark, and fallback palettes.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub const DARK_QUERY: &str = "(prefers-color-scheme: dark)";
pub const LIGHT_QUERY: &str = "(prefers-color-scheme: light)";
pub const FALLBACK_QUERY: &str = "(palette: fallback)";
pub const PALETTE_BEGIN: &str = "/* @palette-begin */";
pub const PALETTE_END: &str = "/* @palette-end */";

pub const FALLBACK_REFERENCES: &[&str] = &[
    "theme_fg_color",
    "theme_bg_color",
    "theme_base_color",
    "theme_selected_bg_color",
    "theme_selected_fg_color",
    "theme_unfocused_bg_color",
    "borders",
    "unfocused_borders",
    "error_color",
];

pub const FRAMEWORK_COLORS: &[&str] = &["accent_bg_color"];

#[derive(Debug, Clone)]
pub struct Rule {
    pub selector: String,
    pub declarations: Vec<(String, String)>,
    pub line: usize,
}

impl Rule {
    pub fn properties(&self) -> Vec<&str> {
        self.declarations.iter().map(|(k, _)| k.as_str()).collect()
    }
}

#[derive(Debug, Clone)]
pub struct Media {
    pub query: String,
    pub body: Sheet,
    pub line: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Sheet {
    pub defines: Vec<(String, String, usize)>,
    pub rules: Vec<Rule>,
    pub media: Vec<Media>,
}

#[derive(Debug, Clone)]
pub struct Gtk3Split {
    pub user: String,
    pub light: Vec<(String, String)>,
    pub dark: Vec<(String, String)>,
    pub light_rules: String,
    pub fallback: Vec<(String, String)>,
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_valid_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty() && is_name_start(bytes[0]) && bytes[1..].iter().all(|&b| is_name_char(b))
}

fn line_at(text: &str, byte_idx: usize) -> usize {
    text[..byte_idx.min(text.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
        + 1
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Replace CSS comments with spaces while preserving newlines (for line numbers).
pub fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out.push_str("  ");
            i += 2;
            while i < bytes.len() {
                if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    out.push_str("  ");
                    i += 2;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    for _ in 0..ch.len_utf8() {
                        out.push(' ');
                    }
                    i += ch.len_utf8();
                }
            }
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn matching_brace(whole: &str, text: &str, start: usize, base: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    for (idx, ch) in text[start..].char_indices() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                return Ok(start + idx);
            }
        }
    }
    Err(format!("{} 行目の {{ が閉じていない", line_at(whole, base + start)))
}

pub fn parse(text: &str, offset_text: Option<&str>, base: usize) -> Result<Sheet, String> {
    let whole = offset_text.unwrap_or(text);
    let mut sheet = Sheet::default();
    let bytes = text.as_bytes();
    let mut index = 0usize;

    while index < bytes.len() {
        let ch = text[index..].chars().next().unwrap();
        if ch.is_whitespace() {
            index += ch.len_utf8();
            continue;
        }
        if ch == '@' {
            let kw_start = index + 1;
            let mut kw_end = kw_start;
            while kw_end < bytes.len()
                && (bytes[kw_end].is_ascii_alphabetic() || bytes[kw_end] == b'-')
            {
                kw_end += 1;
            }
            if kw_end == kw_start {
                return Err(format!(
                    "{} 行目: 読めない @ 規則",
                    line_at(whole, base + index)
                ));
            }
            let keyword = &text[kw_start..kw_end];
            if keyword == "media" {
                let brace_rel = text[index..]
                    .find('{')
                    .ok_or_else(|| format!("{} 行目: @media に {{ が無い", line_at(whole, base + index)))?;
                let brace = index + brace_rel;
                let query = normalize(&text[index + "@media".len()..brace]);
                let end = matching_brace(whole, text, brace, base)?;
                let body = parse(&text[brace + 1..end], Some(whole), base + brace + 1)?;
                sheet.media.push(Media {
                    query,
                    body,
                    line: line_at(whole, base + index),
                });
                index = end + 1;
                continue;
            }
            let semi_rel = text[index..]
                .find(';')
                .ok_or_else(|| format!("{} 行目: @{keyword} に ; が無い", line_at(whole, base + index)))?;
            let end = index + semi_rel;
            let statement = normalize(&text[index..end]);
            if keyword == "define-color" {
                let mut parts = statement.splitn(3, ' ');
                let _ = parts.next();
                let name = parts.next();
                let value = parts.next();
                match (name, value) {
                    (Some(n), Some(v)) if is_valid_name(n) => {
                        sheet
                            .defines
                            .push((n.to_string(), v.to_string(), line_at(whole, base + index)));
                    }
                    _ => {
                        return Err(format!(
                            "{} 行目: @define-color の形が違う: {statement}",
                            line_at(whole, base + index)
                        ));
                    }
                }
            } else if keyword != "import" {
                return Err(format!(
                    "{} 行目: 想定外の @{keyword}",
                    line_at(whole, base + index)
                ));
            }
            index = end + 1;
            continue;
        }
        let brace_rel = text[index..]
            .find('{')
            .ok_or_else(|| format!("{} 行目: 規則の外に文字がある", line_at(whole, base + index)))?;
        let brace = index + brace_rel;
        let end = matching_brace(whole, text, brace, base)?;
        let selector = normalize(&text[index..brace]);
        if selector.is_empty() {
            return Err(format!(
                "{} 行目: セレクタの無い規則",
                line_at(whole, base + index)
            ));
        }
        let mut declarations = Vec::new();
        for part in text[brace + 1..end].split(';') {
            if part.trim().is_empty() {
                continue;
            }
            let Some((name, value)) = part.split_once(':') else {
                return Err(format!(
                    "{} 行目: 宣言の形が違う: {}",
                    line_at(whole, base + brace),
                    normalize(part)
                ));
            };
            declarations.push((name.trim().to_string(), normalize(value)));
        }
        sheet.rules.push(Rule {
            selector,
            declarations,
            line: line_at(whole, base + index),
        });
        index = end + 1;
    }

    Ok(sheet)
}

fn find_color_refs(value: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && i + 1 < bytes.len() && is_name_start(bytes[i + 1]) {
            let start = i + 1;
            let mut end = start + 1;
            while end < bytes.len() && is_name_char(bytes[end]) {
                end += 1;
            }
            found.push(value[start..end].to_string());
            i = end;
        } else {
            i += 1;
        }
    }
    found
}

fn references(rules: &[Rule]) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    for rule in rules {
        for (_, value) in &rule.declarations {
            for name in find_color_refs(value) {
                found.push((name, rule.line));
            }
        }
    }
    found
}

fn palettes(
    sheet: &Sheet,
    where_: &str,
) -> Result<(Vec<(String, String)>, Vec<(String, String)>), String> {
    let mut errors = Vec::new();
    let mut light: Vec<(String, String)> = Vec::new();
    let mut light_names = BTreeSet::new();

    for (name, value, line) in &sheet.defines {
        if !light_names.insert(name.clone()) {
            errors.push(format!("{where_}:{line}: {name} をトップレベルで 2 度定義している"));
            if let Some((_, v)) = light.iter_mut().find(|(k, _)| k == name) {
                *v = value.clone();
            }
        } else {
            light.push((name.clone(), value.clone()));
        }
    }

    let mut dark = light.clone();
    for media in &sheet.media {
        if media.query == DARK_QUERY {
            for (name, value, line) in &media.body.defines {
                if !light_names.contains(name) {
                    errors.push(format!(
                        "{where_}:{line}: {name} はダークにだけあり、ライトの既定が無い"
                    ));
                    dark.push((name.clone(), value.clone()));
                } else if let Some((_, v)) = dark.iter_mut().find(|(k, _)| k == name) {
                    *v = value.clone();
                }
            }
        } else if !media.body.defines.is_empty() {
            errors.push(format!(
                "{where_}:{}: @define-color は {DARK_QUERY} の中にだけ置く",
                media.line
            ));
        }
        if !media.body.media.is_empty() {
            errors.push(format!("{where_}:{}: @media の入れ子は使わない", media.line));
        }
    }

    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok((light, dark))
}

fn check_twins(sheet: &Sheet, where_: &str) -> Vec<String> {
    let mut errors = Vec::new();
    for media in &sheet.media {
        if media.query != DARK_QUERY && media.query != LIGHT_QUERY {
            errors.push(format!(
                "{where_}:{}: 想定外の @media {}",
                media.line, media.query
            ));
            continue;
        }
        if media.query != DARK_QUERY {
            continue;
        }
        for rule in &media.body.rules {
            let twin = sheet
                .rules
                .iter()
                .rev()
                .find(|top| top.selector == rule.selector && top.line < rule.line);
            let Some(twin) = twin else {
                errors.push(format!(
                    "{where_}:{}: ダークの規則 '{}' に、前に置いた ライトの対が無い",
                    rule.line, rule.selector
                ));
                continue;
            };
            let mut lp = twin.properties();
            let mut rp = rule.properties();
            lp.sort_unstable();
            rp.sort_unstable();
            if lp != rp {
                let ls: BTreeSet<_> = lp.into_iter().collect();
                let rs: BTreeSet<_> = rp.into_iter().collect();
                let only_l: Vec<_> = ls.difference(&rs).copied().collect();
                let only_r: Vec<_> = rs.difference(&ls).copied().collect();
                errors.push(format!(
                    "{where_}:{}: '{}' のライト ({} 行目) と ダークで宣言の組が違う: ライトだけ {:?} / ダークだけ {:?}",
                    rule.line, rule.selector, twin.line, only_l, only_r
                ));
            }
        }
    }
    errors
}

fn all_rules(sheet: &Sheet) -> Vec<Rule> {
    let mut rules = sheet.rules.clone();
    for media in &sheet.media {
        rules.extend(media.body.rules.clone());
    }
    rules
}

pub fn check_sheet(path: &Path) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let where_ = path.display().to_string();
    let sheet = parse(&strip_comments(&text), None, 0)?;
    let (light, _) = palettes(&sheet, &where_)?;
    let light_set: BTreeSet<&str> = light.iter().map(|(k, _)| k.as_str()).collect();
    let mut errors = check_twins(&sheet, &where_);
    let rules = all_rules(&sheet);
    let refs = references(&rules);
    for (name, line) in &refs {
        if !light_set.contains(name.as_str()) && !FRAMEWORK_COLORS.contains(&name.as_str()) {
            errors.push(format!(
                "{where_}:{line}: @{name} がパレットに無い (GTK は黙って透明にする)"
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    let used: BTreeSet<&str> = refs.iter().map(|(n, _)| n.as_str()).collect();
    let unused: Vec<&str> = light_set
        .into_iter()
        .filter(|n| !used.contains(n))
        .collect();
    let note = if unused.is_empty() {
        String::new()
    } else {
        format!("、未使用 {}", unused.join(", "))
    };
    println!(
        "{where_}: パレット {} 色、規則 {} 個に問題なし{note}",
        light.len(),
        rules.len()
    );
    Ok(())
}

fn render_rules(rules: &[Rule]) -> String {
    let mut out = Vec::new();
    for rule in rules {
        let mut body = String::new();
        for (name, value) in &rule.declarations {
            body.push_str(&format!("  {name}: {value};\n"));
        }
        out.push(format!("{} {{\n{body}}}\n", rule.selector));
    }
    out.join("\n")
}

fn split_fallback(sheet: Sheet) -> Result<(Sheet, Vec<(String, String)>), String> {
    let mut rest = Sheet {
        defines: sheet.defines,
        rules: sheet.rules,
        media: Vec::new(),
    };
    let mut blocks = Vec::new();
    for media in sheet.media {
        if media.query == FALLBACK_QUERY {
            blocks.push(media);
        } else {
            rest.media.push(media);
        }
    }
    if blocks.len() != 1 {
        return Err(format!(
            "パレットの範囲に @media {FALLBACK_QUERY} がちょうど 1 つ要る ({} 個ある)。",
            blocks.len()
        ));
    }
    let block = blocks.remove(0).body;
    let mut errors = Vec::new();
    if !block.rules.is_empty() || !block.media.is_empty() {
        errors.push(format!("@media {FALLBACK_QUERY} には @define-color だけを置く"));
    }
    let mut fallback: Vec<(String, String)> = Vec::new();
    let mut seen = BTreeSet::new();
    for (name, value, line) in block.defines {
        if !seen.insert(name.clone()) {
            errors.push(format!("{line} 行目: 代わりのパレットで {name} を 2 度定義している"));
        }
        for r in find_color_refs(&value) {
            if !FALLBACK_REFERENCES.contains(&r.as_str()) {
                errors.push(format!(
                    "{line} 行目: 代わりのパレットの {name} が @{r} を指している (指してよいのは {})",
                    FALLBACK_REFERENCES.join(", ")
                ));
            }
        }
        fallback.push((name, value));
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok((rest, fallback))
}

pub fn split_gtk3(source: &str) -> Result<Gtk3Split, String> {
    let begin_count = source.matches(PALETTE_BEGIN).count();
    let end_count = source.matches(PALETTE_END).count();
    let begin = source.find(PALETTE_BEGIN);
    let end = source.find(PALETTE_END);
    let (Some(begin), Some(end)) = (begin, end) else {
        return Err(format!("{PALETTE_BEGIN} と {PALETTE_END} が 1 組だけ要る"));
    };
    if end < begin || begin_count != 1 || end_count != 1 {
        return Err(format!("{PALETTE_BEGIN} と {PALETTE_END} が 1 組だけ要る"));
    }

    let user = format!(
        "{}{}",
        &source[..begin],
        &source[end + PALETTE_END.len()..]
    );
    let stripped = strip_comments(source);
    let start = begin + PALETTE_BEGIN.len();
    let (palette_sheet, fallback) =
        split_fallback(parse(&stripped[start..end], Some(&stripped), start)?)?;
    if !palette_sheet.rules.is_empty() {
        return Err("パレットの範囲のトップレベルに規則がある (@define-color だけを置く)".to_string());
    }
    let (light, dark) = palettes(&palette_sheet, "パレット")?;
    let light_set: BTreeSet<&str> = light.iter().map(|(k, _)| k.as_str()).collect();
    let dark_set: BTreeSet<&str> = dark.iter().map(|(k, _)| k.as_str()).collect();
    if light_set != dark_set {
        return Err("ダークのパレットの名前がライトと揃っていない".to_string());
    }

    let mut light_rules = Vec::new();
    for media in &palette_sheet.media {
        if media.query == DARK_QUERY && !media.body.rules.is_empty() {
            return Err(format!(
                "パレットの {DARK_QUERY} に規則がある (ダークのテーマへは色の名前しか足さない)"
            ));
        }
        if media.query == LIGHT_QUERY {
            light_rules.extend(media.body.rules.clone());
        } else if media.query != DARK_QUERY {
            return Err(format!("パレットの範囲に想定外の @media {}", media.query));
        }
    }

    let user_sheet = parse(&strip_comments(&user), None, 0)?;
    if !user_sheet.media.is_empty() || !user_sheet.defines.is_empty() {
        return Err(
            "パレットの外に @media か @define-color がある (GTK3 は @media を読めない)"
                .to_string(),
        );
    }

    let mut errors = Vec::new();
    for (name, line) in references(&user_sheet.rules) {
        if !light_set.contains(name.as_str()) {
            errors.push(format!(
                "{line} 行目 (パレットを除いた位置): @{name} がパレットに無い"
            ));
        }
    }
    for (name, _) in references(&light_rules) {
        if !light_set.contains(name.as_str()) {
            errors.push(format!("ライトだけの規則: @{name} がパレットに無い"));
        }
    }
    let fb_set: BTreeSet<&str> = fallback.iter().map(|(k, _)| k.as_str()).collect();
    let missing: Vec<&str> = light_set.difference(&fb_set).copied().collect();
    if !missing.is_empty() {
        errors.push(format!(
            "代わりのパレット (@media {FALLBACK_QUERY}) に無い名前: {}",
            missing.join(", ")
        ));
    }
    let extra: Vec<&str> = fb_set.difference(&light_set).copied().collect();
    if !extra.is_empty() {
        errors.push(format!(
            "代わりのパレットにだけある名前: {}",
            extra.join(", ")
        ));
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }

    let ordered_fb: Vec<(String, String)> = light
        .iter()
        .map(|(k, _)| {
            let v = fallback
                .iter()
                .find(|(fk, _)| fk == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            (k.clone(), v)
        })
        .collect();

    Ok(Gtk3Split {
        user,
        light,
        dark,
        light_rules: render_rules(&light_rules),
        fallback: ordered_fb,
    })
}

pub fn render_palette(values: &[(String, String)]) -> String {
    let mut out = String::new();
    for (name, value) in values {
        out.push_str(&format!("@define-color {name} {value};\n"));
    }
    out
}

pub fn run_gtk3_split(
    src_path: &Path,
    user_out: &Path,
    light_out: &Path,
    dark_out: &Path,
    fallback_out: &Path,
) -> Result<(), String> {
    let source =
        fs::read_to_string(src_path).map_err(|e| format!("{}: {e}", src_path.display()))?;
    let split = split_gtk3(&source)?;
    fs::write(user_out, &split.user).map_err(|e| format!("{}: {e}", user_out.display()))?;
    let mut light_text = render_palette(&split.light);
    if !split.light_rules.is_empty() {
        light_text.push('\n');
        light_text.push_str(&split.light_rules);
    }
    fs::write(light_out, light_text).map_err(|e| format!("{}: {e}", light_out.display()))?;
    fs::write(dark_out, render_palette(&split.dark))
        .map_err(|e| format!("{}: {e}", dark_out.display()))?;
    fs::write(fallback_out, render_palette(&split.fallback))
        .map_err(|e| format!("{}: {e}", fallback_out.display()))?;
    println!(
        "{}: パレット {} 色を分けた (代わりのパレットも同じ数)",
        src_path.display(),
        split.light.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_good_and_rejects_bad_sheets() {
        let td = tempfile::tempdir().unwrap();
        let good = td.path().join("good.css");
        fs::write(
            &good,
            "@define-color x_fg #000;\n@media (prefers-color-scheme: dark) { @define-color x_fg #fff; }\n\
:root { --a: #111; }\n@media (prefers-color-scheme: dark) { :root { --a: #eee; } }\nlabel { color: @x_fg; }\n",
        )
        .unwrap();
        check_sheet(&good).unwrap();

        let bad_ref = td.path().join("bad_ref.css");
        fs::write(&bad_ref, "label { color: @missing; }\n").unwrap();
        assert!(check_sheet(&bad_ref).is_err());

        let bad_twin = td.path().join("bad_twin.css");
        fs::write(
            &bad_twin,
            ":root { --a: #111; --b: #222; }\n@media (prefers-color-scheme: dark) { :root { --a: #eee; } }\n",
        )
        .unwrap();
        assert!(check_sheet(&bad_twin).is_err());
    }

    #[test]
    fn splits_gtk3_palette_and_checks_fallback() {
        let src = r#"
/* @palette-begin */
@define-color liquid_fg #111;
@media (prefers-color-scheme: dark) {
  @define-color liquid_fg #eee;
}
@media (prefers-color-scheme: light) {
  button.suggested-action { color: @liquid_fg; }
}
@media (palette: fallback) {
  @define-color liquid_fg @theme_fg_color;
}
/* @palette-end */
label { color: @liquid_fg; }
"#;
        let split = split_gtk3(src).unwrap();
        assert_eq!(split.light.len(), 1);
        assert_eq!(split.dark[0].1, "#eee");
        assert!(split.light_rules.contains("suggested-action"));
        assert_eq!(split.fallback[0].1, "@theme_fg_color");

        let bad = src.replace("@theme_fg_color", "@liquid_fg");
        assert!(split_gtk3(&bad).is_err());
    }
}
