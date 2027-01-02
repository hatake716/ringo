//! 共有記憶 (`notes/`・`history/`・`trash/`・`config.json`) のエクスポート・インポート。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::adapters::{read_lossy, SOURCE_ORDER};
use crate::frontmatter::{dump, parse as parse_frontmatter, FmValue, OrderMap};
use crate::index::{load_config, Index};
use crate::notes::{
    atomic_write_text, file_stamp_now, normalize_name, one_line, reserve_file, stamp_now,
    stamped_file, MAX_BODY, MAX_DESCRIPTION, MAX_NAME_BYTES, MAX_NAME_CHARS, TYPES,
};
use crate::paths::{ensure_private_dir, set_mode_if_supported, AppError, Paths};
use crate::scrub::find_secrets;

pub const EXPORT_FORMAT: &str = "agent-memory-export";
pub const EXPORT_SCHEMA_VERSION: u32 = 1;
pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARCHIVE_FILENAME_BYTES: usize = 255;

fn default_note_type() -> String {
    "project".to_string()
}

fn archive_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.+)\.\d{8}T\d{6}Z-\d+(?:-\d+)?\.md$").unwrap())
}

fn full_sha1(text: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(text.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn extract_archive_stem(filename: &str) -> String {
    if let Some(cap) = archive_name_re().captures(filename) {
        return cap[1].to_string();
    }
    Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

fn normalize_text_for_write(text: &str) -> String {
    let mut out = text.replace("\r\n", "\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn normalize_project_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        "/".to_string()
    } else {
        stripped.to_string()
    }
}

fn project_matches_prefix(project: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    if prefix == "/" {
        return project.starts_with('/');
    }
    project == prefix || project.starts_with(&format!("{prefix}/"))
}

fn count_md_files(dir: &Path) -> usize {
    fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let p = e.path();
                    p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md")
                })
                .count()
        })
        .unwrap_or(0)
}

fn list_md_files_sorted(dir: &Path) -> Vec<std::path::PathBuf> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<std::path::PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    files
}

fn truncate_to_limits(s: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    for ch in s.chars() {
        if chars + 1 > max_chars || out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
        chars += 1;
    }
    out
}

fn make_suffixed_stem(base_stem: &str, suffix: &str) -> Result<String, AppError> {
    let suffix_chars = suffix.chars().count();
    let suffix_bytes = suffix.len();
    let avail_chars = MAX_NAME_CHARS.saturating_sub(suffix_chars);
    let avail_bytes = MAX_NAME_BYTES.saturating_sub(suffix_bytes);
    let head = truncate_to_limits(base_stem, avail_chars, avail_bytes);
    let candidate = format!("{head}{suffix}");
    normalize_name(&candidate)
}

fn make_suffixed_archive_name(base_name: &str, suffix: &str) -> String {
    let stem = base_name.strip_suffix(".md").unwrap_or(base_name);
    let ext = ".md";
    let avail_bytes = MAX_ARCHIVE_FILENAME_BYTES.saturating_sub(suffix.len() + ext.len());
    let mut head = String::new();
    for ch in stem.chars() {
        if head.len() + ch.len_utf8() > avail_bytes {
            break;
        }
        head.push(ch);
    }
    format!("{head}{suffix}{ext}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportBundle {
    pub format: String,
    pub schema_version: u32,
    pub exported_at: String,
    pub app_version: String,
    #[serde(default)]
    pub notes: Vec<ExportedNote>,
    #[serde(default)]
    pub history: Vec<ExportedArchiveFile>,
    #[serde(default)]
    pub trash: Vec<ExportedArchiveFile>,
    #[serde(default)]
    pub config: Option<ExportedConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportedNote {
    pub stem: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "type", default = "default_note_type")]
    pub note_type: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub modified: String,
    #[serde(default)]
    pub corrects: Vec<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub raw: String,
    #[serde(default)]
    pub sha1: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportedArchiveFile {
    pub filename: String,
    #[serde(default)]
    pub stem: String,
    pub raw: String,
    #[serde(default)]
    pub sha1: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportedConfig {
    #[serde(default)]
    pub exclude_sources: Vec<String>,
    #[serde(default)]
    pub exclude_projects: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportCounts {
    pub notes: usize,
    pub history: usize,
    pub trash: usize,
    pub config_exists: bool,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub include_notes: bool,
    pub include_history: bool,
    pub include_trash: bool,
    pub include_config: bool,
    pub note_names: Vec<String>,
    pub project_prefix: Option<String>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            include_notes: true,
            include_history: true,
            include_trash: true,
            include_config: true,
            note_names: Vec::new(),
            project_prefix: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportReport {
    pub path: Option<String>,
    pub notes: usize,
    pub history: usize,
    pub trash: usize,
    pub config_included: bool,
    pub bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    Skip,
    Overwrite,
    Rename,
}

impl ConflictPolicy {
    pub fn parse_str(s: &str) -> Result<Self, AppError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "skip" => Ok(Self::Skip),
            "overwrite" => Ok(Self::Overwrite),
            "rename" => Ok(Self::Rename),
            other => Err(AppError::Note(format!(
                "未知の競合解決方針です: '{other}' (skip / overwrite / rename を指定してください)"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub include_notes: bool,
    pub include_history: bool,
    pub include_trash: bool,
    pub include_config: bool,
    pub conflict: ConflictPolicy,
    pub dry_run: bool,
    pub reindex: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            include_notes: true,
            include_history: true,
            include_trash: true,
            include_config: true,
            conflict: ConflictPolicy::Skip,
            dry_run: false,
            reindex: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CategoryImportCounts {
    pub added: usize,
    pub overwritten: usize,
    pub renamed: usize,
    pub unchanged: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigImportStatus {
    None,
    Imported,
    Unchanged,
    Skipped,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub dry_run: bool,
    pub notes: CategoryImportCounts,
    pub history: CategoryImportCounts,
    pub trash: CategoryImportCounts,
    pub config: ConfigImportStatus,
    pub renamed_notes: Vec<(String, String)>,
    pub indexed_total: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ImportPreview {
    pub exported_at: String,
    pub app_version: String,
    pub total_notes: usize,
    pub total_history: usize,
    pub total_trash: usize,
    pub has_config: bool,
    pub local_config_exists: bool,
    pub notes_new: usize,
    pub notes_unchanged: usize,
    pub notes_conflict: usize,
    pub history_new: usize,
    pub history_conflict: usize,
    pub trash_new: usize,
    pub trash_conflict: usize,
}

/// 現在のデータディレクトリにあるエクスポート対象件数を返す。
pub fn count_exportable(paths: &Paths) -> ExportCounts {
    ExportCounts {
        notes: count_md_files(&paths.notes()),
        history: count_md_files(&paths.history()),
        trash: count_md_files(&paths.trash()),
        config_exists: paths.config().is_file(),
    }
}

fn read_exported_note(path: &Path) -> Result<ExportedNote, AppError> {
    let raw = read_lossy(path)?;
    let sha1 = full_sha1(&raw);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let (meta, body) = parse_frontmatter(&raw);
    let md = meta.get_map("metadata");
    let name = meta
        .get_str("name")
        .filter(|s| !s.is_empty())
        .unwrap_or(&stem)
        .to_string();
    let description = meta.get_str("description").unwrap_or("").to_string();
    let note_type = md
        .and_then(|m| m.get_str("type"))
        .filter(|t| !t.is_empty())
        .unwrap_or("project")
        .to_string();
    let agent = md.and_then(|m| m.get_str("agent")).unwrap_or("").to_string();
    let created_by = md
        .and_then(|m| m.get_str("created_by"))
        .unwrap_or("")
        .to_string();
    let project = md
        .and_then(|m| m.get_str("project"))
        .unwrap_or("")
        .to_string();
    let created = md
        .and_then(|m| m.get_str("created"))
        .unwrap_or("")
        .to_string();
    let modified = md
        .and_then(|m| m.get_str("modified"))
        .unwrap_or("")
        .to_string();
    let corrects = meta
        .get("corrects")
        .map(FmValue::as_string_list)
        .unwrap_or_default();

    Ok(ExportedNote {
        stem,
        name,
        description,
        note_type,
        agent,
        created_by,
        project,
        created,
        modified,
        corrects,
        body,
        raw,
        sha1,
    })
}

fn read_archive_files(
    dir: &Path,
    stem_filter: Option<&HashSet<String>>,
    project_prefix: Option<&str>,
) -> Result<Vec<ExportedArchiveFile>, AppError> {
    let mut items = Vec::new();
    for path in list_md_files_sorted(dir) {
        let Some(filename) = path.file_name().and_then(|s| s.to_str()).map(str::to_string) else {
            continue;
        };
        let stem = extract_archive_stem(&filename);
        let raw = read_lossy(&path)?;
        if stem_filter.is_some() || project_prefix.is_some() {
            let stem_ok = stem_filter.is_some_and(|allowed| allowed.contains(&stem));
            let keep = if stem_ok {
                true
            } else if let Some(prefix) = project_prefix {
                let (meta, _) = parse_frontmatter(&raw);
                let proj = meta
                    .get_map("metadata")
                    .and_then(|m| m.get_str("project"))
                    .unwrap_or("");
                project_matches_prefix(proj, prefix)
            } else {
                false
            };
            if !keep {
                continue;
            }
        }
        let sha1 = full_sha1(&raw);
        items.push(ExportedArchiveFile {
            filename,
            stem,
            raw,
            sha1,
        });
    }
    Ok(items)
}

/// 共有記憶を指定オプションで `ExportBundle` にまとめる。
pub fn build_export_bundle(paths: &Paths, opts: &ExportOptions) -> Result<ExportBundle, AppError> {
    let has_name_filter = !opts.note_names.is_empty();
    let normalized_prefix = opts
        .project_prefix
        .as_deref()
        .map(normalize_project_prefix)
        .filter(|s| !s.is_empty());
    let has_filter = has_name_filter || normalized_prefix.is_some();

    let requested_stems: Option<Vec<String>> = if has_name_filter {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for name in &opts.note_names {
            let norm = normalize_name(name)?;
            if seen.insert(norm.clone()) {
                out.push(norm);
            }
        }
        Some(out)
    } else {
        None
    };

    let all_notes: Vec<ExportedNote> = if opts.include_notes || has_filter {
        let mut list = Vec::new();
        for path in list_md_files_sorted(&paths.notes()) {
            list.push(read_exported_note(&path)?);
        }
        list
    } else {
        Vec::new()
    };

    let mut available_stems: HashSet<String> = HashSet::new();
    for n in &all_notes {
        available_stems.insert(n.stem.clone());
        if let Ok(norm) = normalize_name(&n.stem) {
            available_stems.insert(norm);
        }
    }

    let requested_set: Option<HashSet<String>> = if let Some(ref req) = requested_stems {
        for stem in req {
            if !available_stems.contains(stem) {
                return Err(AppError::Note(format!(
                    "エクスポート対象の共有ノートが見つかりません: {stem}"
                )));
            }
        }
        Some(req.iter().cloned().collect())
    } else {
        None
    };

    let filtered_notes: Vec<ExportedNote> = all_notes
        .into_iter()
        .filter(|n| {
            if let Some(ref req_set) = requested_set {
                let norm = normalize_name(&n.stem).unwrap_or_else(|_| n.stem.clone());
                if !req_set.contains(&n.stem) && !req_set.contains(&norm) {
                    return false;
                }
            }
            if let Some(ref prefix) = normalized_prefix {
                if !project_matches_prefix(&n.project, prefix) {
                    return false;
                }
            }
            true
        })
        .collect();

    let matched_stems: Option<HashSet<String>> = if has_filter {
        let mut s = HashSet::new();
        for n in &filtered_notes {
            s.insert(n.stem.clone());
            if let Ok(norm) = normalize_name(&n.stem) {
                s.insert(norm);
            }
        }
        Some(s)
    } else {
        None
    };

    let notes = if opts.include_notes {
        filtered_notes
    } else {
        Vec::new()
    };

    let archive_project_filter = if !has_name_filter {
        normalized_prefix.as_deref()
    } else {
        None
    };

    let history = if opts.include_history {
        read_archive_files(&paths.history(), matched_stems.as_ref(), archive_project_filter)?
    } else {
        Vec::new()
    };

    let trash = if opts.include_trash {
        read_archive_files(&paths.trash(), matched_stems.as_ref(), archive_project_filter)?
    } else {
        Vec::new()
    };

    let config = if opts.include_config && !has_filter && paths.config().is_file() {
        let cfg = load_config(paths)?;
        let mut exclude_sources: Vec<String> = cfg.exclude_sources.into_iter().collect();
        exclude_sources.sort();
        let mut exclude_projects = cfg.exclude_projects;
        exclude_projects.sort();
        Some(ExportedConfig {
            exclude_sources,
            exclude_projects,
        })
    } else {
        None
    };

    Ok(ExportBundle {
        format: EXPORT_FORMAT.to_string(),
        schema_version: EXPORT_SCHEMA_VERSION,
        exported_at: stamp_now(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        notes,
        history,
        trash,
        config,
    })
}

/// エクスポート JSON 文字列を生成する。
pub fn export_to_json(paths: &Paths, opts: &ExportOptions) -> Result<(String, ExportReport), AppError> {
    let bundle = build_export_bundle(paths, opts)?;
    let mut json = serde_json::to_string_pretty(&bundle)
        .map_err(|e| AppError::Note(format!("エクスポート JSON の生成に失敗しました: {e}")))?;
    json.push('\n');
    let report = ExportReport {
        path: None,
        notes: bundle.notes.len(),
        history: bundle.history.len(),
        trash: bundle.trash.len(),
        config_included: bundle.config.is_some(),
        bytes: json.len(),
    };
    Ok((json, report))
}

/// 共有記憶を権限 `0600` の JSON ファイルへエクスポートする。
pub fn export_to_file(
    paths: &Paths,
    dest: &Path,
    opts: &ExportOptions,
) -> Result<ExportReport, AppError> {
    let (json, mut report) = export_to_json(paths, opts)?;
    atomic_write_text(dest, &json, 0o600).map_err(|e| {
        AppError::Note(format!(
            "エクスポートファイルを書き込めません ({}): {e}",
            dest.display()
        ))
    })?;
    report.path = Some(dest.to_string_lossy().into_owned());
    Ok(report)
}

/// JSON 文字列をサイズ制限付きで `ExportBundle` へパースし、検証する。
pub fn parse_bundle_str(raw: &str) -> Result<ExportBundle, AppError> {
    if raw.len() as u64 > MAX_IMPORT_BYTES {
        return Err(AppError::Note(format!(
            "インポートデータが大きすぎます ({} バイト、上限 {MAX_IMPORT_BYTES} バイト)",
            raw.len()
        )));
    }
    let bundle: ExportBundle = serde_json::from_str(raw)
        .map_err(|e| AppError::Note(format!("インポート JSON を解釈できません: {e}")))?;
    validate_bundle(&bundle)?;
    Ok(bundle)
}

/// JSON ファイルをサイズ制限付きで読み込み、`ExportBundle` として検証する。
pub fn read_bundle_file(src: &Path) -> Result<ExportBundle, AppError> {
    let meta = fs::metadata(src).map_err(|e| {
        AppError::Note(format!(
            "インポートファイルを開けません ({}): {e}",
            src.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(AppError::Note(format!(
            "インポート対象が通常ファイルではありません: {}",
            src.display()
        )));
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(AppError::Note(format!(
            "インポートファイルが大きすぎます ({} バイト、上限 {MAX_IMPORT_BYTES} バイト)",
            meta.len()
        )));
    }
    let f = File::open(src).map_err(|e| {
        AppError::Note(format!(
            "インポートファイルを読めません ({}): {e}",
            src.display()
        ))
    })?;
    let mut buf = String::new();
    f.take(MAX_IMPORT_BYTES + 1)
        .read_to_string(&mut buf)
        .map_err(|e| {
            AppError::Note(format!(
                "インポートファイルを読めません ({}): {e}",
                src.display()
            ))
        })?;
    parse_bundle_str(&buf)
}

fn validate_archive_filename(name: &str, label: &str) -> Result<(), AppError> {
    if name.is_empty() || name != name.trim() {
        return Err(AppError::Note(format!(
            "{label}のファイル名が不正です: '{name}'"
        )));
    }
    if name.len() > MAX_ARCHIVE_FILENAME_BYTES {
        return Err(AppError::Note(format!(
            "{label}のファイル名が長すぎます ({} バイト): '{name}'",
            name.len()
        )));
    }
    if name.starts_with('.')
        || !name.ends_with(".md")
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.chars().any(char::is_control)
    {
        return Err(AppError::Note(format!(
            "{label}のファイル名に危険または不正な文字が含まれています: '{name}'"
        )));
    }
    let stem = name.strip_suffix(".md").unwrap_or("");
    if stem.is_empty() {
        return Err(AppError::Note(format!(
            "{label}のファイル名が空です: '{name}'"
        )));
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(AppError::Note(format!(
            "{label}のファイル名が単一のファイル名ではありません: '{name}'"
        ))),
    }
}

fn check_no_secrets(label: &str, text: &str) -> Result<(), AppError> {
    let kinds = find_secrets(text);
    if !kinds.is_empty() {
        return Err(AppError::Note(format!(
            "秘密情報が含まれているためインポートできません ({label}): {}",
            kinds.join(", ")
        )));
    }
    Ok(())
}

fn render_note_content(note: &ExportedNote) -> Result<(String, String), AppError> {
    if !note.raw.is_empty() {
        if !note.sha1.is_empty() {
            let actual = full_sha1(&note.raw);
            if !actual.eq_ignore_ascii_case(note.sha1.trim()) {
                let label = if note.stem.is_empty() {
                    &note.name
                } else {
                    &note.stem
                };
                return Err(AppError::Note(format!(
                    "共有ノートの SHA-1 チェックサムが一致しません: {label}"
                )));
            }
        }
        let (meta, body) = parse_frontmatter(&note.raw);
        let candidate = if !note.stem.trim().is_empty() {
            note.stem.as_str()
        } else if let Some(n) = meta.get_str("name").filter(|s| !s.trim().is_empty()) {
            n
        } else {
            note.name.as_str()
        };
        let stem = normalize_name(candidate)?;
        check_no_secrets(&format!("note:{stem}"), &note.raw)?;
        if body.trim().is_empty() {
            return Err(AppError::Note(format!(
                "共有ノートの本文が空です: {stem}"
            )));
        }
        let body_len = body.chars().count();
        if body_len > MAX_BODY {
            return Err(AppError::Note(format!(
                "共有ノートの本文が長すぎます ({stem}: {body_len} 文字、上限 {MAX_BODY})"
            )));
        }
        if let Some(desc) = meta.get_str("description") {
            let desc_len = one_line(desc).chars().count();
            if desc_len > MAX_DESCRIPTION {
                return Err(AppError::Note(format!(
                    "共有ノートの説明が長すぎます ({stem}: {desc_len} 文字、上限 {MAX_DESCRIPTION})"
                )));
            }
        }
        return Ok((stem, normalize_text_for_write(&note.raw)));
    }

    let candidate = if !note.stem.trim().is_empty() {
        note.stem.as_str()
    } else {
        note.name.as_str()
    };
    let stem = normalize_name(candidate)?;
    let desc = one_line(&note.description);
    if desc.is_empty() {
        return Err(AppError::Note(format!(
            "共有ノートの説明 (description) が空です: {stem}"
        )));
    }
    let desc_len = desc.chars().count();
    if desc_len > MAX_DESCRIPTION {
        return Err(AppError::Note(format!(
            "共有ノートの説明が長すぎます ({stem}: {desc_len} 文字、上限 {MAX_DESCRIPTION})"
        )));
    }
    if note.body.trim().is_empty() {
        return Err(AppError::Note(format!(
            "共有ノートの本文が空です: {stem}"
        )));
    }
    let body_len = note.body.chars().count();
    if body_len > MAX_BODY {
        return Err(AppError::Note(format!(
            "共有ノートの本文が長すぎます ({stem}: {body_len} 文字、上限 {MAX_BODY})"
        )));
    }
    let kind = one_line(&note.note_type);
    if !TYPES.contains(&kind.as_str()) {
        return Err(AppError::Note(format!(
            "共有ノートの type が不正です ({stem}: {kind})。使えるのは {} です",
            TYPES.join(" ")
        )));
    }
    let now = stamp_now();
    let agent = {
        let a = one_line(&note.agent);
        if a.is_empty() { "import".to_string() } else { a }
    };
    let created_by = {
        let cb = one_line(&note.created_by);
        if cb.is_empty() { agent.clone() } else { cb }
    };
    let created = {
        let c = one_line(&note.created);
        if c.is_empty() { now.clone() } else { c }
    };
    let modified = {
        let m = one_line(&note.modified);
        if m.is_empty() { created.clone() } else { m }
    };
    let project = one_line(&note.project);
    let mut links = Vec::new();
    for item in &note.corrects {
        let c = item.trim();
        if !c.is_empty() {
            links.push(c.to_string());
        }
    }

    let mut md = OrderMap::new();
    md.insert("type", FmValue::Str(kind));
    md.insert("agent", FmValue::Str(agent));
    md.insert("created_by", FmValue::Str(created_by));
    md.insert("project", FmValue::Str(project));
    md.insert("created", FmValue::Str(created));
    md.insert("modified", FmValue::Str(modified));

    let mut meta = OrderMap::new();
    meta.insert("name", FmValue::Str(stem.clone()));
    meta.insert("description", FmValue::Str(desc));
    meta.insert("metadata", FmValue::Map(md));
    if !links.is_empty() {
        meta.insert("corrects", FmValue::List(links));
    }

    let rendered = normalize_text_for_write(&dump(&meta, &note.body));
    check_no_secrets(&format!("note:{stem}"), &rendered)?;
    Ok((stem, rendered))
}

fn validate_archive_list(
    items: &[ExportedArchiveFile],
    label: &str,
) -> Result<Vec<(String, String)>, AppError> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        validate_archive_filename(&item.filename, label)?;
        if !seen.insert(item.filename.clone()) {
            return Err(AppError::Note(format!(
                "{label}に重複したファイル名があります: {}",
                item.filename
            )));
        }
        if !item.sha1.is_empty() {
            let actual = full_sha1(&item.raw);
            if !actual.eq_ignore_ascii_case(item.sha1.trim()) {
                return Err(AppError::Note(format!(
                    "{label}の SHA-1 チェックサムが一致しません: {}",
                    item.filename
                )));
            }
        }
        if item.raw.trim().is_empty() {
            return Err(AppError::Note(format!(
                "{label}の内容が空です: {}",
                item.filename
            )));
        }
        check_no_secrets(&format!("{label}:{}", item.filename), &item.raw)?;
        out.push((item.filename.clone(), normalize_text_for_write(&item.raw)));
    }
    Ok(out)
}

fn normalize_exported_config(cfg: &ExportedConfig) -> Result<ExportedConfig, AppError> {
    let mut sources = Vec::new();
    for s in &cfg.exclude_sources {
        if !SOURCE_ORDER.contains(&s.as_str()) {
            return Err(AppError::Config(format!(
                "除外設定に未知のソースがあります: {s}"
            )));
        }
        if !sources.iter().any(|x| x == s) {
            sources.push(s.clone());
        }
    }
    sources.sort();

    let mut projects = Vec::new();
    for p in &cfg.exclude_projects {
        if !p.starts_with('/') {
            return Err(AppError::Config(format!(
                "除外プロジェクトは '/' で始まる絶対パスである必要があります: {p}"
            )));
        }
        let norm = normalize_project_prefix(p);
        if !norm.is_empty() && !projects.iter().any(|x| x == &norm) {
            projects.push(norm);
        }
    }
    projects.sort();

    Ok(ExportedConfig {
        exclude_sources: sources,
        exclude_projects: projects,
    })
}

struct ValidatedBundle {
    notes: Vec<(String, String)>,
    history: Vec<(String, String)>,
    trash: Vec<(String, String)>,
    config: Option<ExportedConfig>,
}

fn validate_bundle_inner(bundle: &ExportBundle) -> Result<ValidatedBundle, AppError> {
    if bundle.format != EXPORT_FORMAT {
        return Err(AppError::Note(format!(
            "対応していないファイル形式です: '{}' ('{EXPORT_FORMAT}' を期待)",
            bundle.format
        )));
    }
    if !(1..=EXPORT_SCHEMA_VERSION).contains(&bundle.schema_version) {
        return Err(AppError::Note(format!(
            "対応していないスキーマバージョンです: {} (対応範囲: 1..={EXPORT_SCHEMA_VERSION})",
            bundle.schema_version
        )));
    }

    let mut seen_stems = HashSet::new();
    let mut notes = Vec::with_capacity(bundle.notes.len());
    for note in &bundle.notes {
        let (stem, content) = render_note_content(note)?;
        if !seen_stems.insert(stem.clone()) {
            return Err(AppError::Note(format!(
                "共有ノートに重複した識別名があります: {stem}"
            )));
        }
        notes.push((stem, content));
    }

    let history = validate_archive_list(&bundle.history, "変更履歴")?;
    let trash = validate_archive_list(&bundle.trash, "ゴミ箱")?;
    let config = match &bundle.config {
        Some(cfg) => Some(normalize_exported_config(cfg)?),
        None => None,
    };

    Ok(ValidatedBundle {
        notes,
        history,
        trash,
        config,
    })
}

/// エクスポートバンドル全体の形式・チェックサム・パス安全性・秘密情報を事前検証する。
pub fn validate_bundle(bundle: &ExportBundle) -> Result<(), AppError> {
    let _ = validate_bundle_inner(bundle)?;
    Ok(())
}

fn rewrite_note_name(raw: &str, new_stem: &str) -> String {
    let (mut meta, body) = parse_frontmatter(raw);
    meta.insert("name", FmValue::Str(new_stem.to_string()));
    normalize_text_for_write(&dump(&meta, &body))
}

fn find_free_note_stem(notes_dir: &Path, base_stem: &str) -> Result<String, AppError> {
    for idx in 0..1000 {
        let suffix = if idx == 0 {
            "-imported".to_string()
        } else {
            format!("-imported-{}", idx + 1)
        };
        let candidate = make_suffixed_stem(base_stem, &suffix)?;
        if !notes_dir.join(format!("{candidate}.md")).exists() {
            return Ok(candidate);
        }
    }
    Err(AppError::Note(format!(
        "別名保存用の空いたノート名が見つかりません: {base_stem}"
    )))
}

fn find_free_archive_name(dir: &Path, base_name: &str) -> Result<String, AppError> {
    for idx in 0..1000 {
        let suffix = if idx == 0 {
            "-imported".to_string()
        } else {
            format!("-imported-{}", idx + 1)
        };
        let candidate = make_suffixed_archive_name(base_name, &suffix);
        if !dir.join(&candidate).exists() {
            return Ok(candidate);
        }
    }
    Err(AppError::Note(format!(
        "別名保存用の空いたファイル名が見つかりません: {base_name}"
    )))
}

fn import_archive_files(
    dir: &Path,
    files: &[(String, String)],
    conflict: ConflictPolicy,
    dry_run: bool,
) -> Result<CategoryImportCounts, AppError> {
    let mut counts = CategoryImportCounts::default();
    if files.is_empty() {
        return Ok(counts);
    }
    if !dry_run {
        ensure_private_dir(dir)?;
    }
    for (filename, incoming) in files {
        let target = dir.join(filename);
        if target.is_file() {
            let existing = normalize_text_for_write(&read_lossy(&target)?);
            if existing == *incoming {
                counts.unchanged += 1;
                continue;
            }
            match conflict {
                ConflictPolicy::Skip => counts.skipped += 1,
                ConflictPolicy::Overwrite => {
                    if !dry_run {
                        atomic_write_text(&target, incoming, 0o600).map_err(|e| {
                            AppError::Note(format!(
                                "ファイルを上書きできません ({}): {e}",
                                target.display()
                            ))
                        })?;
                    }
                    counts.overwritten += 1;
                }
                ConflictPolicy::Rename => {
                    let alt = find_free_archive_name(dir, filename)?;
                    if !dry_run {
                        let alt_path = dir.join(&alt);
                        atomic_write_text(&alt_path, incoming, 0o600).map_err(|e| {
                            AppError::Note(format!(
                                "ファイルを別名保存できません ({}): {e}",
                                alt_path.display()
                            ))
                        })?;
                    }
                    counts.renamed += 1;
                }
            }
        } else {
            if !dry_run {
                atomic_write_text(&target, incoming, 0o600).map_err(|e| {
                    AppError::Note(format!(
                        "ファイルを保存できません ({}): {e}",
                        target.display()
                    ))
                })?;
            }
            counts.added += 1;
        }
    }
    Ok(counts)
}

fn import_notes_list(
    paths: &Paths,
    notes: &[(String, String)],
    conflict: ConflictPolicy,
    dry_run: bool,
) -> Result<(CategoryImportCounts, Vec<(String, String)>), AppError> {
    let mut counts = CategoryImportCounts::default();
    let mut renamed = Vec::new();
    if notes.is_empty() {
        return Ok((counts, renamed));
    }
    let notes_dir = paths.notes();
    if !dry_run {
        ensure_private_dir(&notes_dir)?;
    }
    for (stem, incoming) in notes {
        let target = notes_dir.join(format!("{stem}.md"));
        if target.is_file() {
            let existing = normalize_text_for_write(&read_lossy(&target)?);
            if existing == *incoming {
                counts.unchanged += 1;
                continue;
            }
            match conflict {
                ConflictPolicy::Skip => counts.skipped += 1,
                ConflictPolicy::Overwrite => {
                    if !dry_run {
                        let archived = stamped_file(&paths.history(), stem)?;
                        fs::copy(&target, &archived)?;
                        set_mode_if_supported(&archived, 0o600)?;
                        atomic_write_text(&target, incoming, 0o600).map_err(|e| {
                            AppError::Note(format!(
                                "共有ノートを上書きできません ({}): {e}",
                                target.display()
                            ))
                        })?;
                    }
                    counts.overwritten += 1;
                }
                ConflictPolicy::Rename => {
                    let new_stem = find_free_note_stem(&notes_dir, stem)?;
                    if !dry_run {
                        let rewritten = rewrite_note_name(incoming, &new_stem);
                        let alt_path = notes_dir.join(format!("{new_stem}.md"));
                        atomic_write_text(&alt_path, &rewritten, 0o600).map_err(|e| {
                            AppError::Note(format!(
                                "共有ノートを別名保存できません ({}): {e}",
                                alt_path.display()
                            ))
                        })?;
                    }
                    renamed.push((stem.clone(), new_stem));
                    counts.renamed += 1;
                }
            }
        } else {
            if !dry_run {
                atomic_write_text(&target, incoming, 0o600).map_err(|e| {
                    AppError::Note(format!(
                        "共有ノートを保存できません ({}): {e}",
                        target.display()
                    ))
                })?;
            }
            counts.added += 1;
        }
    }
    Ok((counts, renamed))
}

fn backup_config_file(paths: &Paths) -> Result<(), AppError> {
    let cfg_path = paths.config();
    if !cfg_path.is_file() {
        return Ok(());
    }
    let backup_dir = paths.backups().join("config");
    ensure_private_dir(&backup_dir)?;
    let stamp = file_stamp_now();
    let dst = reserve_file(&backup_dir, |suf| format!("config.json.{stamp}{suf}"))?;
    fs::copy(&cfg_path, &dst)?;
    set_mode_if_supported(&dst, 0o600)?;
    Ok(())
}

fn import_config(
    paths: &Paths,
    cfg: &ExportedConfig,
    conflict: ConflictPolicy,
    dry_run: bool,
) -> Result<(ConfigImportStatus, bool), AppError> {
    let cfg_path = paths.config();
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "exclude_sources": cfg.exclude_sources,
        "exclude_projects": cfg.exclude_projects,
    }))
    .unwrap_or_else(|_| "{}".to_string())
        + "\n";

    if cfg_path.is_file() {
        if let Ok(local) = load_config(paths) {
            let mut local_sources: Vec<String> = local.exclude_sources.into_iter().collect();
            local_sources.sort();
            let mut local_projects = local.exclude_projects;
            local_projects.sort();
            let local_norm = ExportedConfig {
                exclude_sources: local_sources,
                exclude_projects: local_projects,
            };
            if local_norm == *cfg {
                return Ok((ConfigImportStatus::Unchanged, false));
            }
        }
        if conflict != ConflictPolicy::Overwrite {
            return Ok((ConfigImportStatus::Skipped, false));
        }
        if !dry_run {
            backup_config_file(paths)?;
            atomic_write_text(&cfg_path, &text, 0o600)?;
        }
        Ok((ConfigImportStatus::Imported, true))
    } else {
        if !dry_run {
            ensure_private_dir(&paths.data)?;
            atomic_write_text(&cfg_path, &text, 0o600)?;
        }
        Ok((ConfigImportStatus::Imported, true))
    }
}

/// インポート前にディスクへ書き込まずに件数・競合状況を算出する。
pub fn preview_import(paths: &Paths, bundle: &ExportBundle) -> Result<ImportPreview, AppError> {
    let report = import_bundle(
        paths,
        bundle,
        &ImportOptions {
            include_notes: true,
            include_history: true,
            include_trash: true,
            include_config: true,
            conflict: ConflictPolicy::Skip,
            dry_run: true,
            reindex: false,
        },
    )?;
    Ok(ImportPreview {
        exported_at: bundle.exported_at.clone(),
        app_version: bundle.app_version.clone(),
        total_notes: bundle.notes.len(),
        total_history: bundle.history.len(),
        total_trash: bundle.trash.len(),
        has_config: bundle.config.is_some(),
        local_config_exists: paths.config().is_file(),
        notes_new: report.notes.added,
        notes_unchanged: report.notes.unchanged,
        notes_conflict: report.notes.skipped,
        history_new: report.history.added,
        history_conflict: report.history.skipped,
        trash_new: report.trash.added,
        trash_conflict: report.trash.skipped,
    })
}

/// 検証済み `ExportBundle` を `paths` へインポートする。
pub fn import_bundle(
    paths: &Paths,
    bundle: &ExportBundle,
    opts: &ImportOptions,
) -> Result<ImportReport, AppError> {
    let validated = validate_bundle_inner(bundle)?;

    // 処理順: history -> trash -> notes -> config -> reindex
    // (notes 上書き時の旧版退避が取り込み対象 history と衝突しないようにする)
    let history_counts = if opts.include_history {
        import_archive_files(&paths.history(), &validated.history, opts.conflict, opts.dry_run)?
    } else {
        CategoryImportCounts::default()
    };

    let trash_counts = if opts.include_trash {
        import_archive_files(&paths.trash(), &validated.trash, opts.conflict, opts.dry_run)?
    } else {
        CategoryImportCounts::default()
    };

    let (notes_counts, renamed_notes) = if opts.include_notes {
        import_notes_list(paths, &validated.notes, opts.conflict, opts.dry_run)?
    } else {
        (CategoryImportCounts::default(), Vec::new())
    };

    let (config_status, config_changed) = if opts.include_config {
        if let Some(ref cfg) = validated.config {
            import_config(paths, cfg, opts.conflict, opts.dry_run)?
        } else {
            (ConfigImportStatus::None, false)
        }
    } else {
        (ConfigImportStatus::None, false)
    };

    let indexed_total = if !opts.dry_run && opts.reindex {
        let idx = Index::open(paths)?;
        idx.refresh(config_changed, true)?;
        Some(idx.stats().total)
    } else {
        None
    };

    Ok(ImportReport {
        dry_run: opts.dry_run,
        notes: notes_counts,
        history: history_counts,
        trash: trash_counts,
        config: config_status,
        renamed_notes,
        indexed_total,
    })
}

/// エクスポート JSON ファイルを読み込んでインポートする。
pub fn import_from_file(
    paths: &Paths,
    src: &Path,
    opts: &ImportOptions,
) -> Result<ImportReport, AppError> {
    let bundle = read_bundle_file(src)?;
    import_bundle(paths, &bundle, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::{forget_note, save_note};
    use std::os::unix::fs::PermissionsExt;

    fn make_paths() -> (tempfile::TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        fs::create_dir_all(base.join("home")).unwrap();
        let paths = Paths {
            home: base.join("home"),
            data: base.join("data"),
            cache: base.join("cache"),
        };
        (tmp, paths)
    }

    fn seed_source(paths: &Paths) {
        save_note(
            paths,
            "pump-limit",
            "ポンプの下限は 35%",
            "pwm4 は 30% で停止するため 50% を下限とする。",
            "project",
            "/etc/nixos",
            "claude",
            &["claude:-etc-nixos/old".into()],
        )
        .unwrap();
        // 上書きして history を 1 件作る
        save_note(
            paths,
            "pump-limit",
            "ポンプの下限は 50%",
            "更新版: pwm4 は 50% を下限として limits.json に設定。",
            "project",
            "/etc/nixos",
            "codex",
            &[],
        )
        .unwrap();
        save_note(
            paths,
            "other-proj-note",
            "別プロジェクトのメモ",
            "アプリ側のメモ内容。",
            "reference",
            "/home/takeshi/other-app",
            "antigravity",
            &[],
        )
        .unwrap();
        save_note(
            paths,
            "obsolete-note",
            "不要になったメモ",
            "削除テスト用の本文。",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        forget_note(paths, "obsolete-note", "整理のため", "user").unwrap();
        ensure_private_dir(&paths.data).unwrap();
        atomic_write_text(
            &paths.config(),
            "{\n  \"exclude_sources\": [\"opencode\"],\n  \"exclude_projects\": [\"/home/takeshi/Private\"]\n}\n",
            0o600,
        )
        .unwrap();
    }

    #[test]
    fn roundtrip_export_import_preserves_metadata_and_mode() {
        let (_t1, src) = make_paths();
        let (_t2, dst) = make_paths();
        let (tmp_out, _) = make_paths();
        seed_source(&src);

        let orig_raw = fs::read_to_string(src.notes().join("pump-limit.md")).unwrap();
        let export_path = tmp_out.path().join("backup.json");
        let exp = export_to_file(&src, &export_path, &ExportOptions::default()).unwrap();
        assert_eq!(exp.notes, 2);
        assert_eq!(exp.history, 1);
        assert_eq!(exp.trash, 1);
        assert!(exp.config_included);
        let exp_mode = fs::metadata(&export_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(exp_mode, 0o600);

        let rep = import_from_file(&dst, &export_path, &ImportOptions::default()).unwrap();
        assert!(!rep.dry_run);
        assert_eq!(rep.notes.added, 2);
        assert_eq!(rep.history.added, 1);
        assert_eq!(rep.trash.added, 1);
        assert_eq!(rep.config, ConfigImportStatus::Imported);
        assert_eq!(rep.indexed_total, Some(2));

        let imported_path = dst.notes().join("pump-limit.md");
        assert_eq!(fs::read_to_string(&imported_path).unwrap(), orig_raw);
        let imp_mode = fs::metadata(&imported_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(imp_mode, 0o600);

        let idx = Index::open(&dst).unwrap();
        let hits = idx.search("limits.json", 5, None, &[], &[]);
        assert!(hits.iter().any(|h| h.id == "shared:pump-limit"));

        // 再インポートは冪等 (unchanged になり履歴も増えない)
        let rep2 = import_from_file(&dst, &export_path, &ImportOptions::default()).unwrap();
        assert_eq!(rep2.notes.added, 0);
        assert_eq!(rep2.notes.unchanged, 2);
        assert_eq!(rep2.history.unchanged, 1);
        assert_eq!(rep2.trash.unchanged, 1);
        assert_eq!(rep2.config, ConfigImportStatus::Unchanged);
        assert_eq!(list_md_files_sorted(&dst.history()).len(), 1);
    }

    #[test]
    fn conflict_policies_skip_overwrite_and_rename() {
        let (_t1, src) = make_paths();
        let (_t2, dst) = make_paths();
        seed_source(&src);
        let bundle = build_export_bundle(&src, &ExportOptions::default()).unwrap();

        // dst に別内容の同名ノートと config.json を用意
        save_note(
            &dst,
            "pump-limit",
            "ローカル版",
            "ローカルの古い内容。",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        ensure_private_dir(&dst.data).unwrap();
        atomic_write_text(
            &dst.config(),
            "{\n  \"exclude_sources\": [],\n  \"exclude_projects\": [\"/tmp/local\"]\n}\n",
            0o600,
        )
        .unwrap();

        // skip
        let rep_skip = import_bundle(
            &dst,
            &bundle,
            &ImportOptions {
                conflict: ConflictPolicy::Skip,
                ..ImportOptions::default()
            },
        )
        .unwrap();
        assert_eq!(rep_skip.notes.skipped, 1);
        assert_eq!(rep_skip.notes.added, 1);
        assert_eq!(rep_skip.config, ConfigImportStatus::Skipped);
        assert!(fs::read_to_string(dst.notes().join("pump-limit.md"))
            .unwrap()
            .contains("ローカルの古い内容"));

        // rename (長い日本語名も含めて確認)
        let long_jp_name = "日本語の共有ノート名".repeat(10);
        let mut rename_bundle = bundle.clone();
        let long_norm = normalize_name(&long_jp_name).unwrap();
        save_note(
            &dst,
            &long_norm,
            "ローカル長名",
            "ローカル本文。",
            "project",
            "",
            "user",
            &[],
        )
        .unwrap();
        rename_bundle.notes.push(ExportedNote {
            stem: long_norm.clone(),
            name: long_norm.clone(),
            description: "外部長名".into(),
            note_type: "project".into(),
            agent: "codex".into(),
            created_by: "codex".into(),
            project: String::new(),
            created: "2026-11-08T00:00:00Z".into(),
            modified: "2026-11-08T00:00:00Z".into(),
            corrects: Vec::new(),
            body: "外部本文。".into(),
            raw: String::new(),
            sha1: String::new(),
        });
        let rep_ren = import_bundle(
            &dst,
            &rename_bundle,
            &ImportOptions {
                conflict: ConflictPolicy::Rename,
                include_history: false,
                include_trash: false,
                include_config: false,
                ..ImportOptions::default()
            },
        )
        .unwrap();
        assert_eq!(rep_ren.notes.renamed, 2);
        assert_eq!(rep_ren.renamed_notes.len(), 2);
        for (_orig, new_stem) in &rep_ren.renamed_notes {
            assert!(new_stem.chars().count() <= MAX_NAME_CHARS);
            assert!(new_stem.len() <= MAX_NAME_BYTES);
            let saved = fs::read_to_string(dst.notes().join(format!("{new_stem}.md"))).unwrap();
            let (meta, _) = parse_frontmatter(&saved);
            assert_eq!(meta.get_str("name"), Some(new_stem.as_str()));
        }

        // overwrite (旧版ノートが history/ に、旧 config.json が backups/config/ に退避される)
        let hist_before = list_md_files_sorted(&dst.history()).len();
        let rep_ov = import_bundle(
            &dst,
            &bundle,
            &ImportOptions {
                conflict: ConflictPolicy::Overwrite,
                ..ImportOptions::default()
            },
        )
        .unwrap();
        assert_eq!(rep_ov.notes.overwritten, 1);
        assert_eq!(rep_ov.config, ConfigImportStatus::Imported);
        assert!(fs::read_to_string(dst.notes().join("pump-limit.md"))
            .unwrap()
            .contains("limits.json"));
        assert_eq!(list_md_files_sorted(&dst.history()).len(), hist_before + 1);
        let cfg_backups = fs::read_dir(dst.backups().join("config"))
            .unwrap()
            .flatten()
            .count();
        assert_eq!(cfg_backups, 1);
    }

    #[test]
    fn filters_and_missing_note_error() {
        let (_t1, src) = make_paths();
        seed_source(&src);

        let by_proj = build_export_bundle(
            &src,
            &ExportOptions {
                project_prefix: Some("/etc/nixos/".into()),
                ..ExportOptions::default()
            },
        )
        .unwrap();
        assert_eq!(by_proj.notes.len(), 1);
        assert_eq!(by_proj.notes[0].stem, "pump-limit");
        assert_eq!(by_proj.history.len(), 1);
        assert_eq!(by_proj.trash.len(), 1);
        assert!(by_proj.config.is_none());

        let by_name = build_export_bundle(
            &src,
            &ExportOptions {
                note_names: vec!["shared:pump-limit".into()],
                include_history: false,
                include_trash: false,
                ..ExportOptions::default()
            },
        )
        .unwrap();
        assert_eq!(by_name.notes.len(), 1);
        assert!(by_name.history.is_empty());
        assert!(by_name.trash.is_empty());
        assert!(by_name.config.is_none());

        let missing = build_export_bundle(
            &src,
            &ExportOptions {
                note_names: vec!["does-not-exist".into()],
                ..ExportOptions::default()
            },
        );
        assert!(matches!(missing, Err(AppError::Note(_))));
    }

    #[test]
    fn dry_run_and_preview_make_no_changes() {
        let (_t1, src) = make_paths();
        let (_t2, dst) = make_paths();
        seed_source(&src);
        let bundle = build_export_bundle(&src, &ExportOptions::default()).unwrap();

        let prev = preview_import(&dst, &bundle).unwrap();
        assert_eq!(prev.total_notes, 2);
        assert_eq!(prev.notes_new, 2);
        assert_eq!(prev.notes_conflict, 0);
        assert_eq!(prev.history_new, 1);
        assert_eq!(prev.trash_new, 1);
        assert!(prev.has_config);
        assert!(!prev.local_config_exists);
        assert!(!dst.data.exists());
        assert!(!dst.cache.exists());

        let dry = import_bundle(
            &dst,
            &bundle,
            &ImportOptions {
                dry_run: true,
                ..ImportOptions::default()
            },
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.notes.added, 2);
        assert!(dry.indexed_total.is_none());
        assert!(!dst.data.exists());
        assert!(!dst.cache.exists());
    }

    #[test]
    fn validation_rejects_bad_bundles_and_supports_structured_note() {
        let (_t1, dst) = make_paths();
        let fake_key = format!("sk-{}", "Z".repeat(28));

        let base = ExportBundle {
            format: EXPORT_FORMAT.into(),
            schema_version: EXPORT_SCHEMA_VERSION,
            exported_at: "2026-12-25T00:00:00Z".into(),
            app_version: "1.0.0".into(),
            notes: Vec::new(),
            history: Vec::new(),
            trash: Vec::new(),
            config: None,
        };

        // bad format
        let mut b = base.clone();
        b.format = "wrong".into();
        assert!(validate_bundle(&b).is_err());

        // bad version
        let mut b = base.clone();
        b.schema_version = 99;
        assert!(validate_bundle(&b).is_err());

        // sha1 mismatch
        let mut b = base.clone();
        b.notes.push(ExportedNote {
            stem: "a".into(),
            name: "a".into(),
            description: "d".into(),
            note_type: "project".into(),
            agent: "u".into(),
            created_by: "u".into(),
            project: String::new(),
            created: String::new(),
            modified: String::new(),
            corrects: Vec::new(),
            body: "body".into(),
            raw: "---\nname: a\ndescription: d\n---\n\nbody\n".into(),
            sha1: "0000000000000000000000000000000000000000".into(),
        });
        assert!(validate_bundle(&b).is_err());

        // path traversal in history
        let mut b = base.clone();
        b.history.push(ExportedArchiveFile {
            filename: "../escape.md".into(),
            stem: "escape".into(),
            raw: "hello".into(),
            sha1: String::new(),
        });
        assert!(validate_bundle(&b).is_err());

        // secret in note
        let mut b = base.clone();
        b.notes.push(ExportedNote {
            stem: "sec".into(),
            name: "sec".into(),
            description: "d".into(),
            note_type: "project".into(),
            agent: "u".into(),
            created_by: "u".into(),
            project: String::new(),
            created: String::new(),
            modified: String::new(),
            corrects: Vec::new(),
            body: format!("key={fake_key}"),
            raw: String::new(),
            sha1: String::new(),
        });
        let err_msg = validate_bundle(&b).unwrap_err().to_string();
        assert!(err_msg.contains("openai_or_anthropic_key"));
        assert!(!err_msg.contains(&fake_key));

        // secret in trash
        let mut b = base.clone();
        b.trash.push(ExportedArchiveFile {
            filename: "old.20261225T000000Z-1.md".into(),
            stem: "old".into(),
            raw: format!("key={fake_key}"),
            sha1: String::new(),
        });
        assert!(validate_bundle(&b).is_err());

        // duplicate stems
        let mut b = base.clone();
        for s in ["Dup-Name", "dup-name"] {
            b.notes.push(ExportedNote {
                stem: s.into(),
                name: s.into(),
                description: "desc".into(),
                note_type: "project".into(),
                agent: "u".into(),
                created_by: "u".into(),
                project: String::new(),
                created: String::new(),
                modified: String::new(),
                corrects: Vec::new(),
                body: "body".into(),
                raw: String::new(),
                sha1: String::new(),
            });
        }
        assert!(validate_bundle(&b).is_err());

        // invalid config
        let mut b = base.clone();
        b.config = Some(ExportedConfig {
            exclude_sources: vec!["unknown".into()],
            exclude_projects: Vec::new(),
        });
        assert!(validate_bundle(&b).is_err());

        let mut b = base.clone();
        b.config = Some(ExportedConfig {
            exclude_sources: Vec::new(),
            exclude_projects: vec!["relative/dir".into()],
        });
        assert!(validate_bundle(&b).is_err());

        // structured-only note synthesis (empty raw)
        let mut b = base;
        b.notes.push(ExportedNote {
            stem: "synth-note".into(),
            name: "synth-note".into(),
            description: "構造化データから生成".into(),
            note_type: "reference".into(),
            agent: "codex".into(),
            created_by: "claude".into(),
            project: "/etc/nixos".into(),
            created: "2026-11-01T00:00:00Z".into(),
            modified: "2026-11-02T00:00:00Z".into(),
            corrects: vec!["shared:old".into()],
            body: "合成テスト本文".into(),
            raw: String::new(),
            sha1: String::new(),
        });
        let rep = import_bundle(&dst, &b, &ImportOptions::default()).unwrap();
        assert_eq!(rep.notes.added, 1);
        let text = fs::read_to_string(dst.notes().join("synth-note.md")).unwrap();
        let (meta, body) = parse_frontmatter(&text);
        assert_eq!(meta.get_str("name"), Some("synth-note"));
        assert_eq!(
            meta.get_map("metadata").and_then(|m| m.get_str("created_by")),
            Some("claude")
        );
        assert_eq!(
            meta.get_map("metadata").and_then(|m| m.get_str("modified")),
            Some("2026-11-02T00:00:00Z")
        );
        assert!(body.contains("合成テスト本文"));
    }
}
