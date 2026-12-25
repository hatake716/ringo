//! 共有メモの読み書き (`agent_memory/notes.py` 互換)。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;
use unicode_general_category::{get_general_category, GeneralCategory};

use crate::frontmatter::{dump, parse, FmValue, OrderMap};
use crate::paths::{ensure_private_dir, AppError, Paths};
use crate::scrub::find_secrets;

pub const MAX_BODY: usize = 20000;
pub const MAX_DESCRIPTION: usize = 300;
pub const TYPES: [&str; 4] = ["user", "feedback", "project", "reference"];
pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_NAME_BYTES: usize = 200;

fn shared_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^shared:").unwrap())
}

fn name_unsafe_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^\w-]+").unwrap())
}

fn name_runs_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[-_]{2,}").unwrap())
}

fn name_edges_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[-_]+|[-_]+$").unwrap())
}

/// ノート名をファイル名に使える形へ直す。
pub fn normalize_name(name: &str) -> Result<String, AppError> {
    let trimmed = name.trim().to_lowercase();
    let no_prefix = shared_prefix_re().replace(&trimmed, "");
    let replaced = name_unsafe_re().replace_all(&no_prefix, "-");
    let collapsed = name_runs_re().replace_all(&replaced, "-");
    let mut value = name_edges_re().replace_all(&collapsed, "").to_string();

    if value.chars().count() > MAX_NAME_CHARS {
        value = value.chars().take(MAX_NAME_CHARS).collect();
    }
    if value.len() > MAX_NAME_BYTES {
        let mut end = MAX_NAME_BYTES;
        while end > 0 && !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
    }
    value = name_edges_re().replace_all(&value, "").to_string();
    if value.is_empty() {
        return Err(AppError::Note(format!(
            "ノート名から識別子を作れません: '{name}'。文字を含んだ名前にしてください"
        )));
    }
    Ok(value)
}

/// 1 行の欄の値から、空白類と制御文字を 1 個の空白にまとめ、前後を除く。
pub fn one_line(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut last_space = false;
    for ch in text.chars() {
        let bad = ch.is_whitespace()
            || matches!(
                get_general_category(ch),
                GeneralCategory::Control
                    | GeneralCategory::Format
                    | GeneralCategory::LineSeparator
                    | GeneralCategory::ParagraphSeparator
            );
        if bad {
            if !last_space {
                collapsed.push(' ');
                last_space = true;
            }
        } else {
            collapsed.push(ch);
            last_space = false;
        }
    }
    collapsed.trim().to_string()
}

pub fn stamp_now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn file_stamp_now() -> String {
    Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

/// まだ無いファイル名を `O_EXCL` で確保する。
pub fn reserve_file(dirpath: &Path, mut make_name: impl FnMut(&str) -> String) -> Result<PathBuf, std::io::Error> {
    for idx in 0..1000 {
        let suffix = if idx == 0 {
            String::new()
        } else {
            format!("-{}", idx + 1)
        };
        let path = dirpath.join(make_name(&suffix));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("{} に使える名前が残っていません", dirpath.display()),
    ))
}

pub fn stamped_file(dirpath: &Path, stem: &str) -> Result<PathBuf, AppError> {
    ensure_private_dir(dirpath)?;
    let moment = file_stamp_now();
    let pid = std::process::id();
    let p = reserve_file(dirpath, |suffix| format!("{stem}.{moment}-{pid}{suffix}.md"))?;
    Ok(p)
}

/// 同じディレクトリの一時ファイルへ書いて fsync + rename する。
pub fn atomic_write_text(target: &Path, text: &str, mode: u32) -> Result<(), std::io::Error> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let target_name = target.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
    let pid = std::process::id();
    let tmp = reserve_file(parent, |suffix| format!(".{target_name}.{pid}{suffix}.tmp"))?;
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = OpenOptions::new().write(true).truncate(true).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

fn check_secrets_fields(fields: &[(&str, String)]) -> Result<(), AppError> {
    let mut found = Vec::new();
    for (label, value) in fields {
        let kinds = find_secrets(value);
        if !kinds.is_empty() {
            found.push(format!("{label}={}", kinds.join("/")));
        }
    }
    if !found.is_empty() {
        return Err(AppError::Note(format!(
            "秘密情報を含めて保存できません: {}。値そのものは書かないでください",
            found.join(", ")
        )));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct SaveNoteResult {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub created: bool,
}

/// 共有ノートを 1 件保存する。既存なら history に残してから置き換える。
pub fn save_note(
    paths: &Paths,
    name: &str,
    description: &str,
    body: &str,
    note_type: &str,
    project: &str,
    agent: &str,
    corrects: &[String],
) -> Result<SaveNoteResult, AppError> {
    let stem = normalize_name(name)?;
    let summary = one_line(description);
    if summary.is_empty() {
        return Err(AppError::Note(
            "description が空白だけです。1 行の説明を書いてください".into(),
        ));
    }
    let summary_len = summary.chars().count();
    if summary_len > MAX_DESCRIPTION {
        return Err(AppError::Note(format!(
            "description が長すぎます ({summary_len} 文字)。{MAX_DESCRIPTION} 文字以内にしてください"
        )));
    }
    if body.trim().is_empty() {
        return Err(AppError::Note(
            "本文が空白だけです。メモに残す内容を書いてください".into(),
        ));
    }
    let body_len = body.chars().count();
    if body_len > MAX_BODY {
        return Err(AppError::Note(format!(
            "本文が長すぎます ({body_len} 文字)。{MAX_BODY} 文字以内にしてください"
        )));
    }
    let kind = one_line(note_type);
    if !TYPES.contains(&kind.as_str()) {
        return Err(AppError::Note(format!(
            "type が分かりません ({kind})。使えるのは {} です",
            TYPES.join(" ")
        )));
    }
    let where_str = one_line(project);
    let who = {
        let w = one_line(agent);
        if w.is_empty() { "unknown".to_string() } else { w }
    };
    let mut links = Vec::new();
    for item in corrects {
        let c = item.trim();
        if c.is_empty() {
            return Err(AppError::Note(
                "corrects の各要素は空でない文字列にしてください".into(),
            ));
        }
        links.push(c.to_string());
    }
    check_secrets_fields(&[
        ("name", name.to_string()),
        ("description", summary.clone()),
        ("body", body.to_string()),
        ("project", where_str.clone()),
        ("corrects", links.join("\n")),
    ])?;

    let moment = stamp_now();
    ensure_private_dir(&paths.notes())?;
    let target = paths.notes().join(format!("{stem}.md"));
    let created = !target.exists();
    let mut prev_created_by = None;
    let mut prev_created = None;

    if !created {
        let raw = fs::read(&target).map(|b| String::from_utf8_lossy(&b).into_owned())?;
        let (prev_meta, _) = parse(&raw);
        if let Some(md) = prev_meta.get_map("metadata") {
            prev_created_by = md.get_str("created_by").map(str::to_string);
            prev_created = md.get_str("created").map(str::to_string);
        }
        let archived = stamped_file(&paths.history(), &stem)?;
        fs::copy(&target, &archived)?;
        fs::set_permissions(&archived, fs::Permissions::from_mode(0o600))?;
    }

    let mut md = OrderMap::new();
    md.insert("type", FmValue::Str(kind));
    md.insert("agent", FmValue::Str(who.clone()));
    md.insert(
        "created_by",
        FmValue::Str(prev_created_by.filter(|s| !s.is_empty()).unwrap_or(who)),
    );
    md.insert("project", FmValue::Str(where_str));
    md.insert(
        "created",
        FmValue::Str(prev_created.filter(|s| !s.is_empty()).unwrap_or_else(|| moment.clone())),
    );
    md.insert("modified", FmValue::Str(moment));

    let mut meta = OrderMap::new();
    meta.insert("name", FmValue::Str(stem.clone()));
    meta.insert("description", FmValue::Str(summary));
    meta.insert("metadata", FmValue::Map(md));
    if !links.is_empty() {
        meta.insert("corrects", FmValue::List(links));
    }

    atomic_write_text(&target, &dump(&meta, body), 0o600).map_err(|e| {
        AppError::Note(format!(
            "ノートを保存できません ({}): {e}",
            paths.notes().display()
        ))
    })?;

    Ok(SaveNoteResult {
        id: format!("shared:{stem}"),
        name: stem,
        path: target,
        created,
    })
}

/// 共有ノートを `trash/` に移動し、`forgotten` ブロックを frontmatter に残す。
pub fn forget_note(paths: &Paths, name: &str, reason: &str, agent: &str) -> Result<PathBuf, AppError> {
    let stem = normalize_name(name)?;
    let why = one_line(reason);
    if why.is_empty() {
        return Err(AppError::Note(
            "理由を書いてください。理由が残っているとあとで経緯を調べられます".into(),
        ));
    }
    let who = {
        let w = one_line(agent);
        if w.is_empty() { "unknown".to_string() } else { w }
    };
    let moment = stamp_now();
    let source = paths.notes().join(format!("{stem}.md"));
    if !source.exists() {
        return Err(AppError::Note(format!("ノートが見つかりません: {stem}")));
    }
    let target = stamped_file(&paths.trash(), &stem)?;
    fs::rename(&source, &target).map_err(|e| {
        AppError::Note(format!(
            "ノートをゴミ箱に移せません ({}): {e}",
            paths.trash().display()
        ))
    })?;
    let raw = fs::read(&target).map(|b| String::from_utf8_lossy(&b).into_owned())?;
    let (mut meta, body) = parse(&raw);
    let mut forg = OrderMap::new();
    forg.insert("by", FmValue::Str(who));
    forg.insert("reason", FmValue::Str(why));
    forg.insert("at", FmValue::Str(moment));
    meta.insert("forgotten", FmValue::Map(forg));
    atomic_write_text(&target, &dump(&meta, &body), 0o600)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_preserves_japanese_and_strips_shared_prefix() {
        assert_eq!(normalize_name("Fan Pump Limit").unwrap(), "fan-pump-limit");
        assert_eq!(normalize_name("shared:設定メモ!").unwrap(), "設定メモ");
        assert!(normalize_name("...---").is_err());
    }
}
