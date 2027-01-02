//! エージェント固有の保存場所から記憶単位 (Unit) を列挙・読み込みする (`agent_memory/adapters.py` 互換)。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{FixedOffset, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use sha1::{Digest, Sha1};

use crate::frontmatter::parse as parse_frontmatter;
use crate::notes::normalize_name;
use crate::paths::{AppError, Paths};
use crate::storage::{
    detect_directory_format, expand_user_path, load_storage_settings_lossy, CustomSourceConfig,
    CustomSourceFormat,
};

pub const SOURCE_ORDER: [&str; 6] = [
    "shared",
    "claude",
    "codex",
    "opencode",
    "antigravity",
    "external",
];

fn format_scoped_id(source: &str, prefix: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        format!("{source}:{suffix}")
    } else {
        format!("{source}:{prefix}/{suffix}")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Doc {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub body: String,
    pub project: String,
    pub updated: f64,
    pub path: String,
    pub meta: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone)]
pub enum UnitLoader {
    SharedNote { path: PathBuf },
    ClaudeNote {
        path: PathBuf,
        slug: String,
        doc_id: String,
    },
    CodexSummary {
        v2: PathBuf,
        v1: PathBuf,
        id_prefix: String,
    },
    CodexHandbook {
        path: PathBuf,
        id_prefix: String,
    },
    CodexRollout {
        path: PathBuf,
        id_prefix: String,
    },
    CodexNote { path: PathBuf, key: String },
    CodexSkill { path: PathBuf, key: String },
    CodexThread {
        db_path: PathBuf,
        tid: String,
        title: String,
        first_user_message: String,
        cwd: String,
        updated_at_ms: i64,
        rollout_path: String,
        id_prefix: String,
    },
    OpenCodeSession {
        db_path: PathBuf,
        sid: String,
        doc_id: String,
        title: String,
        project: String,
        time_updated: i64,
    },
    AntigravitySession {
        brain_root: PathBuf,
        cid: String,
        doc_id: String,
        title: String,
        preview: String,
        project: String,
        last_modified_time: String,
        home: PathBuf,
    },
    AntigravityMd {
        path: PathBuf,
        doc_id: String,
        project: String,
        fallback: String,
    },
    ExternalMd {
        path: PathBuf,
        doc_id: String,
        project: String,
        source_label: String,
        custom_source_id: String,
    },
}

#[derive(Debug, Clone)]
pub struct Unit {
    pub key: String,
    pub source: String,
    pub fingerprint: String,
    pub loader: UnitLoader,
}

impl Unit {
    pub fn load(&self) -> Result<Vec<Doc>, AppError> {
        self.loader.load()
    }
}

impl UnitLoader {
    pub fn load(&self) -> Result<Vec<Doc>, AppError> {
        match self {
            Self::SharedNote { path } => load_shared_note(path),
            Self::ClaudeNote { path, slug, doc_id } => load_claude_note(path, slug, doc_id),
            Self::CodexSummary { v2, v1, id_prefix } => load_codex_summary(v2, v1, id_prefix),
            Self::CodexHandbook { path, id_prefix } => load_codex_handbook(path, id_prefix),
            Self::CodexRollout { path, id_prefix } => load_codex_rollout(path, id_prefix),
            Self::CodexNote { path, key } => load_codex_note(path, key),
            Self::CodexSkill { path, key } => load_codex_skill(path, key),
            Self::CodexThread {
                db_path,
                tid,
                title,
                first_user_message,
                cwd,
                updated_at_ms,
                rollout_path,
                id_prefix,
            } => Ok(load_codex_thread(
                db_path,
                tid,
                title,
                first_user_message,
                cwd,
                *updated_at_ms,
                rollout_path,
                id_prefix,
            )),
            Self::OpenCodeSession {
                db_path,
                sid,
                doc_id,
                title,
                project,
                time_updated,
            } => load_opencode_session(db_path, sid, doc_id, title, project, *time_updated),
            Self::AntigravitySession {
                brain_root,
                cid,
                doc_id,
                title,
                preview,
                project,
                last_modified_time,
                home,
            } => Ok(load_antigravity_session(
                brain_root,
                cid,
                doc_id,
                title,
                preview,
                project,
                last_modified_time,
                home,
            )),
            Self::AntigravityMd {
                path,
                doc_id,
                project,
                fallback,
            } => load_antigravity_md(path, doc_id, project, fallback),
            Self::ExternalMd {
                path,
                doc_id,
                project,
                source_label,
                custom_source_id,
            } => load_external_md(path, doc_id, project, source_label, custom_source_id),
        }
    }
}

pub fn project_key(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    p.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn dt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2}))?)?(?:\.\d+)?(Z|[+-]\d{2}:?\d{2})?$",
        )
        .unwrap()
    })
}

pub fn parse_time(s: &str) -> Option<f64> {
    let cap = dt_re().captures(s.trim())?;
    let year: i32 = cap[1].parse().ok()?;
    let month: u32 = cap[2].parse().ok()?;
    let day: u32 = cap[3].parse().ok()?;
    let hour: u32 = cap.get(4).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let min: u32 = cap.get(5).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let sec: u32 = cap.get(6).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);

    let nd = NaiveDate::from_ymd_opt(year, month, day)?;
    let ndt: NaiveDateTime = nd.and_hms_opt(hour, min, sec)?;

    let offset_secs = match cap.get(7).map(|m| m.as_str()) {
        None | Some("Z") => 0i32,
        Some(suf) => {
            let sign = if suf.starts_with('+') { 1 } else { -1 };
            let body = suf[1..].replace(':', "");
            let h: i32 = body.get(0..2).and_then(|x| x.parse().ok()).unwrap_or(0);
            let m: i32 = body.get(2..4).and_then(|x| x.parse().ok()).unwrap_or(0);
            sign * (h * 3600 + m * 60)
        }
    };
    let tz = FixedOffset::east_opt(offset_secs)?;
    let dt = tz.from_local_datetime(&ndt).single()?;
    Some(dt.timestamp() as f64)
}

pub fn sha1_head(text: &str, n: usize) -> String {
    let mut hasher = Sha1::new();
    hasher.update(text.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    hex.chars().take(n).collect()
}

pub fn mtime_secs(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn mtime_ns(meta: &fs::Metadata) -> i128 {
    (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128)
}

pub fn fingerprint_of(meta: &fs::Metadata) -> String {
    format!("{}:{}", mtime_ns(meta), meta.len())
}

pub fn read_lossy(path: &Path) -> Result<String, std::io::Error> {
    let bytes = fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn first_heading(text: &str, prefix: &str) -> String {
    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    String::new()
}

pub fn first_md_heading(text: &str) -> String {
    for line in text.split('\n') {
        if line.starts_with("## ") || line.starts_with("# ") {
            return line.trim_start_matches('#').trim().to_string();
        }
    }
    String::new()
}

fn under_temp(path: &str, home: Option<&Path>) -> bool {
    if path == "/tmp" || path.starts_with("/tmp/") || path == "/run" || path.starts_with("/run/") {
        return true;
    }
    if let Some(h) = home {
        let state_dir = h.join(".local/state");
        let s = state_dir.to_string_lossy();
        if path == s.as_ref() || path.starts_with(&format!("{s}/")) {
            return true;
        }
    }
    false
}

pub fn open_readonly(db: &Path) -> Result<Connection, AppError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db, flags)
        .map_err(|e| AppError::Io(format!("DB を開けません: {}: {e}", db.display())))?;
    let _ = conn.busy_timeout(Duration::from_millis(1000));
    Ok(conn)
}

fn sorted_md_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    out.sort();
    out
}

fn sorted_subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
    out.sort();
    out
}

fn walk_md_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk_md_recursive(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(p);
        }
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

// --- shared -----------------------------------------------------------------

fn load_shared_note(path: &Path) -> Result<Vec<Doc>, AppError> {
    let text = read_lossy(path)?;
    let st = fs::metadata(path).ok();
    let (meta, body) = parse_frontmatter(&text);
    let stem = file_stem(path);
    let md = meta.get_map("metadata");
    let title = meta
        .get_str("name")
        .filter(|s| !s.is_empty())
        .unwrap_or(&stem)
        .to_string();
    let description = meta.get_str("description").unwrap_or("").to_string();
    let updated = md
        .and_then(|m| m.get_str("modified"))
        .and_then(parse_time)
        .unwrap_or_else(|| st.as_ref().map(mtime_secs).unwrap_or(0.0));
    let project = md.and_then(|m| m.get_str("project")).unwrap_or("").to_string();

    let mut note_meta = serde_json::Map::new();
    if let Some(m) = md {
        for name in ["type", "agent", "created_by"] {
            if let Some(v) = m.get(name) {
                note_meta.insert(name.to_string(), serde_json::Value::String(v.as_str_lossy()));
            }
        }
    }
    if let Some(v) = meta.get("corrects") {
        let list = v
            .as_string_list()
            .into_iter()
            .map(serde_json::Value::String)
            .collect();
        note_meta.insert("corrects".to_string(), serde_json::Value::Array(list));
    }

    Ok(vec![Doc {
        id: format!("shared:{stem}"),
        source: "shared".to_string(),
        kind: "note".to_string(),
        title,
        description,
        body,
        project,
        updated,
        path: path.to_string_lossy().into_owned(),
        meta: note_meta,
    }])
}

pub fn shared_units(paths: &Paths) -> Vec<Unit> {
    let root = paths.notes();
    if !root.is_dir() {
        return Vec::new();
    }
    let mut units = Vec::new();
    for path in sorted_md_files(&root) {
        let Ok(st) = fs::metadata(&path) else {
            continue;
        };
        let stem = file_stem(&path);
        units.push(Unit {
            key: format!("shared:{stem}"),
            source: "shared".to_string(),
            fingerprint: fingerprint_of(&st),
            loader: UnitLoader::SharedNote { path },
        });
    }
    units
}

// --- claude -----------------------------------------------------------------

fn load_claude_note(path: &Path, slug: &str, doc_id: &str) -> Result<Vec<Doc>, AppError> {
    let text = read_lossy(path)?;
    let st = fs::metadata(path).ok();
    let (meta, body) = parse_frontmatter(&text);
    let md = meta.get_map("metadata");
    let stem = file_stem(path);
    let updated = md
        .and_then(|m| m.get_str("modified"))
        .and_then(parse_time)
        .unwrap_or_else(|| st.as_ref().map(mtime_secs).unwrap_or(0.0));
    let mut note_meta = serde_json::Map::new();
    if let Some(m) = md {
        if let Some(t) = m.get("type") {
            note_meta.insert("type".to_string(), serde_json::Value::String(t.as_str_lossy()));
        }
    }
    Ok(vec![Doc {
        id: doc_id.to_string(),
        source: "claude".to_string(),
        kind: "memory".to_string(),
        title: meta
            .get_str("name")
            .filter(|s| !s.is_empty())
            .unwrap_or(&stem)
            .to_string(),
        description: meta.get_str("description").unwrap_or("").to_string(),
        body,
        project: slug.to_string(),
        updated,
        path: path.to_string_lossy().into_owned(),
        meta: note_meta,
    }])
}

fn push_claude_mem_dir_units(mem_dir: &Path, slug: &str, id_prefix: &str, units: &mut Vec<Unit>) {
    let md_files = sorted_md_files(mem_dir);
    let has_non_index = md_files
        .iter()
        .any(|p| p.file_name().and_then(|s| s.to_str()) != Some("MEMORY.md"));
    for path in md_files {
        if has_non_index && path.file_name().and_then(|s| s.to_str()) == Some("MEMORY.md") {
            continue;
        }
        let Ok(st) = fs::metadata(&path) else {
            continue;
        };
        let stem = file_stem(&path);
        let doc_id = format_scoped_id("claude", id_prefix, &format!("{slug}/{stem}"));
        units.push(Unit {
            key: doc_id.clone(),
            source: "claude".to_string(),
            fingerprint: fingerprint_of(&st),
            loader: UnitLoader::ClaudeNote {
                path,
                slug: slug.to_string(),
                doc_id,
            },
        });
    }
}

pub fn collect_claude_units_from_dir(dir: &Path, id_prefix: Option<&str>) -> Vec<Unit> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let prefix = id_prefix.unwrap_or("");
    let mut units = Vec::new();

    let projects_dir = dir.join("projects");
    if projects_dir.is_dir() {
        for slug_dir in sorted_subdirs(&projects_dir) {
            let mem_dir = slug_dir.join("memory");
            if !mem_dir.is_dir() {
                continue;
            }
            let slug = slug_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            push_claude_mem_dir_units(&mem_dir, &slug, prefix, &mut units);
        }
        return units;
    }

    if dir.file_name().and_then(|s| s.to_str()) == Some(".claude") {
        return units;
    }

    let mut found_sub_memory = false;
    for sub in sorted_subdirs(dir) {
        let mem_dir = sub.join("memory");
        if mem_dir.is_dir() {
            found_sub_memory = true;
            let slug = sub
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            push_claude_mem_dir_units(&mem_dir, &slug, prefix, &mut units);
        }
    }
    if found_sub_memory {
        return units;
    }

    let direct_mem = dir.join("memory");
    let slug = dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("claude")
        .to_string();
    if direct_mem.is_dir() {
        push_claude_mem_dir_units(&direct_mem, &slug, prefix, &mut units);
        return units;
    }

    push_claude_mem_dir_units(dir, &slug, prefix, &mut units);
    units
}

pub fn claude_units(paths: &Paths) -> Vec<Unit> {
    let projects_dir = paths.home.join(".claude/projects");
    let mut units = if projects_dir.is_dir() {
        collect_claude_units_from_dir(&paths.home.join(".claude"), None)
    } else {
        Vec::new()
    };
    for src in load_storage_settings_lossy(paths).custom_sources {
        if !src.enabled {
            continue;
        }
        let dir = expand_user_path(&src.path, &paths.home);
        if dir.is_dir() {
            units.extend(collect_units_for_custom_source(
                &src,
                &paths.home,
                Some("claude"),
            ));
        }
    }
    units
}

// --- codex ------------------------------------------------------------------

fn codex_rollout_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-[A-Za-z0-9]{4})").unwrap())
}

fn codex_roots(paths: &Paths) -> [PathBuf; 2] {
    let base = paths.home.join(".codex");
    [base.join("memories_v2"), base.join("memories")]
}

fn codex_summary_doc(heading: &str, body: &str, path: &Path, updated: f64, id_prefix: &str) -> Doc {
    Doc {
        id: format_scoped_id("codex", id_prefix, &format!("summary/{}", sha1_head(heading, 10))),
        source: "codex".to_string(),
        kind: "memory".to_string(),
        title: format!("Codex の要約: {heading}"),
        description: String::new(),
        body: body.trim().to_string(),
        project: String::new(),
        updated,
        path: path.to_string_lossy().into_owned(),
        meta: serde_json::Map::new(),
    }
}

fn parse_codex_summary_sections(text: &str) -> Vec<(String, Vec<String>)> {
    let mut sections = Vec::new();
    let mut heading: Option<String> = None;
    let mut lines = Vec::new();
    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("## ") {
            if let Some(h) = heading.take() {
                sections.push((h, std::mem::take(&mut lines)));
            }
            heading = Some(rest.trim().to_string());
        } else if heading.is_some() {
            lines.push(line.to_string());
        }
    }
    if let Some(h) = heading {
        sections.push((h, lines));
    }
    sections
}

fn load_codex_summary(v2_path: &Path, v1_path: &Path, id_prefix: &str) -> Result<Vec<Doc>, AppError> {
    let mut docs = Vec::new();
    if v2_path.is_file() {
        let text_v2 = read_lossy(v2_path)?;
        let updated = fs::metadata(v2_path).ok().as_ref().map(mtime_secs).unwrap_or(0.0);
        let v2_sections = parse_codex_summary_sections(&text_v2);
        let mut v1_by_heading: HashMap<String, Vec<String>> = HashMap::new();
        if v1_path.is_file() {
            if let Ok(text_v1) = read_lossy(v1_path) {
                for (h, lns) in parse_codex_summary_sections(&text_v1) {
                    v1_by_heading.entry(h).or_default().extend(lns);
                }
            }
        }
        for (heading, lines) in v2_sections {
            let mut body_text = lines.join("\n").trim().to_string();
            if heading != "What's in Memory" {
                if let Some(v1_lines) = v1_by_heading.get(&heading) {
                    let mut existing: HashSet<String> = lines
                        .iter()
                        .map(|l| l.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let mut extra = Vec::new();
                    for line in v1_lines {
                        let s = line.trim().to_string();
                        if !s.is_empty() && !existing.contains(&s) {
                            existing.insert(s);
                            extra.push(line.as_str());
                        }
                    }
                    if !extra.is_empty() {
                        let extra_text = extra.join("\n").trim().to_string();
                        if body_text.is_empty() {
                            body_text = extra_text;
                        } else {
                            body_text = format!("{body_text}\n{extra_text}");
                        }
                    }
                }
            }
            docs.push(codex_summary_doc(&heading, &body_text, v2_path, updated, id_prefix));
        }
        return Ok(docs);
    }

    if v1_path.is_file() {
        let text_v1 = read_lossy(v1_path)?;
        let updated = fs::metadata(v1_path).ok().as_ref().map(mtime_secs).unwrap_or(0.0);
        for (heading, lines) in parse_codex_summary_sections(&text_v1) {
            docs.push(codex_summary_doc(
                &heading,
                &lines.join("\n"),
                v1_path,
                updated,
                id_prefix,
            ));
        }
    }
    Ok(docs)
}

fn load_codex_handbook(path: &Path, id_prefix: &str) -> Result<Vec<Doc>, AppError> {
    static SCOPE_RE: OnceLock<Regex> = OnceLock::new();
    static CWD_RE: OnceLock<Regex> = OnceLock::new();
    static DATE_RE: OnceLock<Regex> = OnceLock::new();
    let scope_re = SCOPE_RE.get_or_init(|| Regex::new(r"^scope:[ \t]*(.*)$").unwrap());
    let cwd_re = CWD_RE.get_or_init(|| Regex::new(r"cwd=([^\s;]+)").unwrap());
    let date_re = DATE_RE.get_or_init(|| Regex::new(r"rollout_summaries/(\d{4}-\d{2}-\d{2})").unwrap());

    let text = read_lossy(path)?;
    let mtime = fs::metadata(path).ok().as_ref().map(mtime_secs).unwrap_or(0.0);
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;

    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("# Task Group: ") {
            if let Some(prev) = current.take() {
                groups.push(prev);
            }
            current = Some((rest.trim().to_string(), Vec::new()));
        } else if let Some((_, ref mut lines)) = current {
            lines.push(line.to_string());
        }
    }
    if let Some(last) = current {
        groups.push(last);
    }

    let mut docs = Vec::new();
    for (title, lines) in groups {
        let body = lines.join("\n").trim().to_string();
        let mut desc = String::new();
        let mut project = String::new();
        for line in &lines {
            if desc.is_empty() {
                if let Some(cap) = scope_re.captures(line) {
                    desc = cap[1].trim().to_string();
                }
            }
            if project.is_empty() && line.starts_with("applies_to:") {
                if let Some(cap) = cwd_re.captures(line) {
                    project = cap[1].trim().to_string();
                }
            }
        }
        let mut updated = mtime;
        let max_date = date_re
            .captures_iter(&body)
            .filter_map(|c| parse_time(&c[1]))
            .fold(None::<f64>, |acc, v| Some(acc.map_or(v, |a| a.max(v))));
        if let Some(d) = max_date {
            updated = d;
        }
        docs.push(Doc {
            id: format_scoped_id("codex", id_prefix, &format!("handbook/{}", sha1_head(&title, 10))),
            source: "codex".to_string(),
            kind: "memory".to_string(),
            title,
            description: desc,
            body,
            project,
            updated,
            path: path.to_string_lossy().into_owned(),
            meta: serde_json::Map::new(),
        });
    }
    Ok(docs)
}

fn load_codex_rollout(path: &Path, id_prefix: &str) -> Result<Vec<Doc>, AppError> {
    static FIELD_RE: OnceLock<Regex> = OnceLock::new();
    let field_re = FIELD_RE.get_or_init(|| Regex::new(r"^([A-Za-z_]+):[ \t]*(.*)$").unwrap());

    let text = read_lossy(path)?;
    let mtime = fs::metadata(path).ok().as_ref().map(mtime_secs).unwrap_or(0.0);
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut body_lines = Vec::new();
    let mut in_header = true;

    for line in text.split('\n') {
        if in_header {
            if line.is_empty() {
                in_header = false;
                continue;
            }
            if let Some(cap) = field_re.captures(line) {
                fields.insert(cap[1].to_string(), cap[2].trim().to_string());
                continue;
            }
            in_header = false;
        }
        body_lines.push(line);
    }
    let body = body_lines.join("\n").trim().to_string();
    let stem = file_stem(path);
    let prefix = codex_rollout_re()
        .captures(&stem)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| stem.clone());
    let heading = first_md_heading(&body);
    let title = if heading.is_empty() {
        stem.strip_prefix(&prefix)
            .unwrap_or("")
            .trim_matches('-')
            .to_string()
    } else {
        heading
    };
    let updated = fields
        .get("updated_at")
        .and_then(|s| parse_time(s))
        .unwrap_or(mtime);
    let mut meta = serde_json::Map::new();
    for k in ["thread_id", "rollout_path"] {
        if let Some(v) = fields.get(k) {
            meta.insert(k.to_string(), serde_json::Value::String(v.clone()));
        }
    }

    Ok(vec![Doc {
        id: format_scoped_id("codex", id_prefix, &format!("rollout/{prefix}")),
        source: "codex".to_string(),
        kind: "summary".to_string(),
        title,
        description: String::new(),
        body,
        project: fields.get("cwd").cloned().unwrap_or_default(),
        updated,
        path: path.to_string_lossy().into_owned(),
        meta,
    }])
}

fn load_codex_note(path: &Path, key: &str) -> Result<Vec<Doc>, AppError> {
    let text = read_lossy(path)?;
    let updated = fs::metadata(path).ok().as_ref().map(mtime_secs).unwrap_or(0.0);
    let title = {
        let h = first_heading(&text, "# ");
        if h.is_empty() { file_stem(path) } else { h }
    };
    Ok(vec![Doc {
        id: key.to_string(),
        source: "codex".to_string(),
        kind: "memory".to_string(),
        title,
        description: String::new(),
        body: text.trim().to_string(),
        project: String::new(),
        updated,
        path: path.to_string_lossy().into_owned(),
        meta: serde_json::Map::new(),
    }])
}

fn load_codex_skill(path: &Path, key: &str) -> Result<Vec<Doc>, AppError> {
    let text = read_lossy(path)?;
    let updated = fs::metadata(path).ok().as_ref().map(mtime_secs).unwrap_or(0.0);
    let (meta, body) = parse_frontmatter(&text);
    let parent_name = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let title = meta
        .get_str("name")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(parent_name);
    Ok(vec![Doc {
        id: key.to_string(),
        source: "codex".to_string(),
        kind: "memory".to_string(),
        title,
        description: meta.get_str("description").unwrap_or("").to_string(),
        body: body.trim().to_string(),
        project: String::new(),
        updated,
        path: path.to_string_lossy().into_owned(),
        meta: serde_json::Map::new(),
    }])
}

fn read_tail_lossy(path: &Path, max_bytes: u64) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    if size > max_bytes {
        f.seek(SeekFrom::Start(size - max_bytes)).ok()?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[allow(clippy::too_many_arguments)]
fn load_codex_thread(
    db_path: &Path,
    tid: &str,
    title: &str,
    first_user_message: &str,
    cwd: &str,
    updated_at_ms: i64,
    rollout_path: &str,
    id_prefix: &str,
) -> Vec<Doc> {
    let msg = first_user_message;
    let doc_title = {
        let t = title.trim();
        if !t.is_empty() {
            t.to_string()
        } else {
            msg.trim().chars().take(60).collect()
        }
    };
    let mut sections = Vec::new();
    if !msg.is_empty() {
        let truncated: String = msg.chars().take(1000).collect();
        sections.push(format!("## 依頼\n{truncated}"));
    }
    if !rollout_path.is_empty() {
        let rp = Path::new(rollout_path);
        if rp.is_file() {
            if let Some(raw) = read_tail_lossy(rp, 1024 * 1024) {
                let mut responses = Vec::new();
                for line in raw.split('\n') {
                    let s = line.trim();
                    if s.is_empty() {
                        continue;
                    }
                    let Ok(obj) = serde_json::from_str::<serde_json::Value>(s) else {
                        continue;
                    };
                    if obj.get("type").and_then(|v| v.as_str()) != Some("response_item") {
                        continue;
                    }
                    let Some(payload) = obj.get("payload").and_then(|v| v.as_object()) else {
                        continue;
                    };
                    if payload.get("type").and_then(|v| v.as_str()) != Some("message")
                        || payload.get("role").and_then(|v| v.as_str()) != Some("assistant")
                    {
                        continue;
                    }
                    let Some(content) = payload.get("content").and_then(|v| v.as_array()) else {
                        continue;
                    };
                    let parts: Vec<String> = content
                        .iter()
                        .filter_map(|el| {
                            if el.get("type").and_then(|v| v.as_str()) == Some("output_text") {
                                el.get("text")
                                    .and_then(|v| v.as_str())
                                    .filter(|t| !t.is_empty())
                                    .map(str::to_string)
                            } else {
                                None
                            }
                        })
                        .collect();
                    if !parts.is_empty() {
                        responses.push(parts.join("\n"));
                    }
                }
                if !responses.is_empty() {
                    let start = responses.len().saturating_sub(3);
                    let tail: Vec<String> = responses[start..]
                        .iter()
                        .map(|r| r.chars().take(4000).collect())
                        .collect();
                    sections.push(format!("## 応答\n{}", tail.join("\n")));
                }
            }
        }
    }
    let mut meta = serde_json::Map::new();
    meta.insert("thread_id".to_string(), serde_json::Value::String(tid.to_string()));
    meta.insert(
        "rollout_path".to_string(),
        serde_json::Value::String(rollout_path.to_string()),
    );
    vec![Doc {
        id: format_scoped_id("codex", id_prefix, &format!("thread/{tid}")),
        source: "codex".to_string(),
        kind: "session".to_string(),
        title: doc_title,
        description: String::new(),
        body: sections.join("\n\n"),
        project: cwd.to_string(),
        updated: (updated_at_ms as f64) / 1000.0,
        path: db_path.to_string_lossy().into_owned(),
        meta,
    }]
}

fn latest_codex_state_db(codex_dir: &Path) -> Option<PathBuf> {
    static STATE_RE: OnceLock<Regex> = OnceLock::new();
    let re = STATE_RE.get_or_init(|| Regex::new(r"^state_(\d+)\.sqlite$").unwrap());
    let rd = fs::read_dir(codex_dir).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(cap) = re.captures(name) {
            if let Ok(n) = cap[1].parse::<u64>() {
                if best.as_ref().is_none_or(|(bn, _)| n > *bn) {
                    best = Some((n, p));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

fn codex_summarized_thread_ids(roots: &[PathBuf]) -> HashSet<String> {
    static TID_RE: OnceLock<Regex> = OnceLock::new();
    let tid_re = TID_RE.get_or_init(|| Regex::new(r"^thread_id:[ \t]*(.+)$").unwrap());
    let mut ids = HashSet::new();
    for root in roots {
        let mem_dir = root.join("rollout_summaries");
        if !mem_dir.is_dir() {
            continue;
        }
        for path in sorted_md_files(&mem_dir) {
            let Ok(mut f) = File::open(&path) else {
                continue;
            };
            let mut buf = [0u8; 512];
            let Ok(n) = f.read(&mut buf) else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..n]);
            for line in head.split('\n') {
                if line.is_empty() {
                    break;
                }
                if let Some(cap) = tid_re.captures(line) {
                    ids.insert(cap[1].trim().to_string());
                    break;
                }
            }
        }
    }
    ids
}

pub fn collect_codex_units_from_dir(
    dir: &Path,
    home: &Path,
    id_prefix: Option<&str>,
) -> Vec<Unit> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let prefix_str = id_prefix.unwrap_or("").to_string();
    let roots: Vec<PathBuf> = if dir.join("memories_v2").is_dir() || dir.join("memories").is_dir() {
        vec![dir.join("memories_v2"), dir.join("memories")]
    } else {
        vec![dir.to_path_buf()]
    };
    let mut units = Vec::new();

    if roots.len() >= 2 {
        let v2_summary = roots[0].join("memory_summary.md");
        let v1_summary = roots[1].join("memory_summary.md");
        let st_v2 = fs::metadata(&v2_summary).ok();
        let st_v1 = fs::metadata(&v1_summary).ok();
        if st_v2.is_some() || st_v1.is_some() {
            let fp_v2 = st_v2.as_ref().map_or_else(|| "-".into(), fingerprint_of);
            let fp_v1 = st_v1.as_ref().map_or_else(|| "-".into(), fingerprint_of);
            units.push(Unit {
                key: format_scoped_id("codex", &prefix_str, "summary"),
                source: "codex".to_string(),
                fingerprint: format!("{fp_v2}|{fp_v1}"),
                loader: UnitLoader::CodexSummary {
                    v2: v2_summary,
                    v1: v1_summary,
                    id_prefix: prefix_str.clone(),
                },
            });
        }
    } else if let Some(root) = roots.first() {
        let summary_path = root.join("memory_summary.md");
        if let Ok(st) = fs::metadata(&summary_path) {
            units.push(Unit {
                key: format_scoped_id("codex", &prefix_str, "summary"),
                source: "codex".to_string(),
                fingerprint: format!("{}|-", fingerprint_of(&st)),
                loader: UnitLoader::CodexSummary {
                    v2: summary_path,
                    v1: PathBuf::new(),
                    id_prefix: prefix_str.clone(),
                },
            });
        }
    }

    for root in &roots {
        let hb = root.join("MEMORY.md");
        if let Ok(st) = fs::metadata(&hb) {
            units.push(Unit {
                key: format_scoped_id("codex", &prefix_str, "handbook"),
                source: "codex".to_string(),
                fingerprint: fingerprint_of(&st),
                loader: UnitLoader::CodexHandbook {
                    path: hb,
                    id_prefix: prefix_str.clone(),
                },
            });
            break;
        }
    }

    let mut chosen: BTreeMap<String, (PathBuf, fs::Metadata, f64)> = BTreeMap::new();
    for root in &roots {
        let mem_dir = root.join("rollout_summaries");
        if !mem_dir.is_dir() {
            continue;
        }
        for path in sorted_md_files(&mem_dir) {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(cap) = codex_rollout_re().captures(name) else {
                continue;
            };
            let Ok(st) = fs::metadata(&path) else {
                continue;
            };
            if st.len() < 600 {
                continue;
            }
            let prefix = cap[1].to_string();
            let mt = mtime_secs(&st);
            let replace = chosen.get(&prefix).is_none_or(|(_, _, cur)| mt > *cur);
            if replace {
                chosen.insert(prefix, (path, st, mt));
            }
        }
    }
    for (prefix, (path, st, _)) in chosen {
        let fp = format!("{}:{}", path.display(), fingerprint_of(&st));
        units.push(Unit {
            key: format_scoped_id("codex", &prefix_str, &format!("rollout/{prefix}")),
            source: "codex".to_string(),
            fingerprint: fp,
            loader: UnitLoader::CodexRollout {
                path,
                id_prefix: prefix_str.clone(),
            },
        });
    }

    let mut notes: BTreeMap<String, PathBuf> = BTreeMap::new();
    for root in &roots {
        let mem_dir = root.join("extensions/ad_hoc/notes");
        if !mem_dir.is_dir() {
            continue;
        }
        for path in sorted_md_files(&mem_dir) {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                notes.entry(name.to_string()).or_insert(path);
            }
        }
    }
    for (_, path) in notes {
        let Ok(st) = fs::metadata(&path) else {
            continue;
        };
        let key = format_scoped_id("codex", &prefix_str, &format!("note/{}", file_stem(&path)));
        units.push(Unit {
            key: key.clone(),
            source: "codex".to_string(),
            fingerprint: fingerprint_of(&st),
            loader: UnitLoader::CodexNote { path, key },
        });
    }

    let mut skills: BTreeMap<String, (PathBuf, fs::Metadata)> = BTreeMap::new();
    for root in &roots {
        let skills_dir = root.join("skills");
        if !skills_dir.is_dir() {
            continue;
        }
        for skill_dir in sorted_subdirs(&skills_dir) {
            let path = skill_dir.join("SKILL.md");
            if let Ok(st) = fs::metadata(&path) {
                if let Some(name) = skill_dir.file_name().and_then(|s| s.to_str()) {
                    skills.entry(name.to_string()).or_insert((path, st));
                }
            }
        }
    }
    for (name, (path, st)) in skills {
        let key = format_scoped_id("codex", &prefix_str, &format!("skill/{name}"));
        units.push(Unit {
            key: key.clone(),
            source: "codex".to_string(),
            fingerprint: fingerprint_of(&st),
            loader: UnitLoader::CodexSkill { path, key },
        });
    }

    if let Some(state_db) = latest_codex_state_db(dir) {
        if let Ok(conn) = open_readonly(&state_db) {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT id, title, first_user_message, cwd, updated_at_ms, rollout_path \
                 FROM threads WHERE source IN ('cli', 'vscode') AND tokens_used >= 50000 ORDER BY id",
            ) {
                let rows: Vec<(String, String, String, String, i64, String)> = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                            r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                            r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                            r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                            r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                            r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                        ))
                    })
                    .map(|iter| iter.flatten().collect())
                    .unwrap_or_default();

                if !rows.is_empty() {
                    let summarized = codex_summarized_thread_ids(&roots);
                    for (tid, title, msg, cwd, updated_at_ms, rollout_path) in rows {
                        if tid.is_empty()
                            || summarized.contains(&tid)
                            || title.starts_with("Imported session")
                            || under_temp(&cwd, Some(home))
                        {
                            continue;
                        }
                        let key = format_scoped_id("codex", &prefix_str, &format!("thread/{tid}"));
                        units.push(Unit {
                            key,
                            source: "codex".to_string(),
                            fingerprint: updated_at_ms.to_string(),
                            loader: UnitLoader::CodexThread {
                                db_path: state_db.clone(),
                                tid,
                                title,
                                first_user_message: msg,
                                cwd,
                                updated_at_ms,
                                rollout_path,
                                id_prefix: prefix_str.clone(),
                            },
                        });
                    }
                }
            }
        }
    }

    units
}

pub fn codex_units(paths: &Paths) -> Vec<Unit> {
    let mut units = collect_codex_units_from_dir(&paths.home.join(".codex"), &paths.home, None);
    for src in load_storage_settings_lossy(paths).custom_sources {
        if !src.enabled {
            continue;
        }
        let dir = expand_user_path(&src.path, &paths.home);
        if dir.is_dir() {
            units.extend(collect_units_for_custom_source(
                &src,
                &paths.home,
                Some("codex"),
            ));
        }
    }
    units
}

// --- opencode ---------------------------------------------------------------

fn opencode_db_path(paths: &Paths) -> PathBuf {
    paths.home.join(".local/share/opencode/opencode.db")
}

fn load_opencode_session(
    db: &Path,
    sid: &str,
    doc_id: &str,
    title: &str,
    project: &str,
    time_updated: i64,
) -> Result<Vec<Doc>, AppError> {
    let conn = open_readonly(db)?;
    let mut stmt = conn
        .prepare("SELECT type, data FROM session_message WHERE session_id = ? ORDER BY seq")
        .map_err(|e| AppError::Io(format!("OpenCode クエリ失敗: {e}")))?;
    let rows: Vec<(String, String)> = stmt
        .query_map([sid], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        })
        .map_err(|e| AppError::Io(format!("OpenCode 読み取り失敗: {e}")))?
        .flatten()
        .collect();

    let mut users = Vec::new();
    let mut plain_assistants = Vec::new();
    let mut tool_assistants = Vec::new();
    let mut compaction: Option<String> = None;

    for (typ, data) in rows {
        let Ok(serde_json::Value::Object(obj)) = serde_json::from_str(&data) else {
            continue;
        };
        if typ == "user" {
            let md_txt = obj
                .get("metadata")
                .and_then(|m| m.get("displayText"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let txt = md_txt.or_else(|| {
                obj.get("text")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            });
            if let Some(t) = txt {
                users.push(t.to_string());
            }
        } else if typ == "assistant" {
            let Some(content) = obj.get("content").and_then(|v| v.as_array()) else {
                continue;
            };
            let parts: Vec<String> = content
                .iter()
                .filter_map(|el| {
                    if el.get("type").and_then(|v| v.as_str()) == Some("text") {
                        el.get("text")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    } else {
                        None
                    }
                })
                .collect();
            if parts.is_empty() {
                continue;
            }
            let has_tool = content
                .iter()
                .any(|el| el.get("type").and_then(|v| v.as_str()) == Some("tool"));
            if has_tool {
                tool_assistants.push(parts.join("\n"));
            } else {
                plain_assistants.push(parts.join("\n"));
            }
        } else if typ == "compaction"
            && obj.get("status").and_then(|v| v.as_str()) == Some("completed")
        {
            if let Some(s) = obj
                .get("summary")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                compaction = Some(s.to_string());
            }
        }
    }

    let assistants = if !plain_assistants.is_empty() {
        plain_assistants
    } else {
        tool_assistants
    };
    if users.is_empty() && assistants.is_empty() {
        return Ok(Vec::new());
    }

    let mut sections = Vec::new();
    if !users.is_empty() {
        let joined: Vec<String> = users
            .iter()
            .take(3)
            .map(|u| u.chars().take(1000).collect())
            .collect();
        sections.push(format!("## 依頼\n{}", joined.join("\n")));
    }
    if let Some(comp) = compaction {
        let truncated: String = comp.chars().take(12000).collect();
        sections.push(format!("## 引き継ぎ要約\n{truncated}"));
    }
    if !assistants.is_empty() {
        let start = assistants.len().saturating_sub(3);
        let joined: Vec<String> = assistants[start..]
            .iter()
            .map(|a| a.chars().take(4000).collect())
            .collect();
        sections.push(format!("## 応答\n{}", joined.join("\n")));
    }

    Ok(vec![Doc {
        id: doc_id.to_string(),
        source: "opencode".to_string(),
        kind: "session".to_string(),
        title: title.to_string(),
        description: String::new(),
        body: sections.join("\n\n"),
        project: project.to_string(),
        updated: (time_updated as f64) / 1000.0,
        path: db.to_string_lossy().into_owned(),
        meta: serde_json::Map::new(),
    }])
}

pub fn collect_opencode_units_from_db(
    db: &Path,
    home: &Path,
    id_prefix: Option<&str>,
) -> Result<Vec<Unit>, AppError> {
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let prefix = id_prefix.unwrap_or("");
    let conn = open_readonly(db)?;
    let mut stmt = conn
        .prepare(
            "SELECT s.id, s.title, s.directory, s.time_updated, p.worktree, \
             (SELECT max(m.time_updated) FROM session_message m WHERE m.session_id = s.id) \
             FROM session_v2 s LEFT JOIN project p ON p.id = s.project_id \
             WHERE s.parent_id IS NULL",
        )
        .map_err(|e| AppError::Io(format!("OpenCode DB クエリ失敗: {e}")))?;

    let mut units = Vec::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ))
        })
        .map_err(|e| AppError::Io(format!("OpenCode rows 失敗: {e}")))?;

    for row in rows.flatten() {
        let (sid, title, directory, time_updated, worktree, msg_updated) = row;
        let project = match worktree.as_deref() {
            Some(wt) if !wt.is_empty() && wt != "/" => wt.to_string(),
            _ => directory.clone(),
        };
        if under_temp(&project, Some(home)) || under_temp(&directory, Some(home)) {
            continue;
        }
        let fp_time = match msg_updated {
            Some(mu) if mu > time_updated => mu,
            _ => time_updated,
        };
        let doc_id = format_scoped_id("opencode", prefix, &sid);
        units.push(Unit {
            key: doc_id.clone(),
            source: "opencode".to_string(),
            fingerprint: fp_time.to_string(),
            loader: UnitLoader::OpenCodeSession {
                db_path: db.to_path_buf(),
                sid,
                doc_id,
                title,
                project,
                time_updated,
            },
        });
    }
    Ok(units)
}

pub fn opencode_units(paths: &Paths) -> Result<Vec<Unit>, AppError> {
    let mut units = collect_opencode_units_from_db(&opencode_db_path(paths), &paths.home, None)?;
    for src in load_storage_settings_lossy(paths).custom_sources {
        if !src.enabled {
            continue;
        }
        let dir = expand_user_path(&src.path, &paths.home);
        if dir.is_dir() {
            units.extend(collect_units_for_custom_source(
                &src,
                &paths.home,
                Some("opencode"),
            ));
        }
    }
    Ok(units)
}

// --- antigravity ------------------------------------------------------------

pub fn antigravity_roots(paths: &Paths) -> [PathBuf; 2] {
    [
        paths.home.join(".gemini/antigravity"),
        paths.home.join(".gemini/antigravity-cli"),
    ]
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn antigravity_project(workspace_uris: &str) -> String {
    let Ok(serde_json::Value::Array(arr)) = serde_json::from_str(workspace_uris) else {
        return String::new();
    };
    let Some(first) = arr.first().and_then(|v| v.as_str()) else {
        return String::new();
    };
    let stripped = first.strip_prefix("file://").unwrap_or(first);
    percent_decode(stripped)
}

fn antigravity_transcript_in_root(root: &Path, cid: &str) -> Option<(PathBuf, fs::Metadata)> {
    let logs = root.join("brain").join(cid).join(".system_generated/logs");
    for name in ["transcript_full.jsonl", "transcript.jsonl"] {
        let p = logs.join(name);
        if let Ok(st) = fs::metadata(&p) {
            return Some((p, st));
        }
    }
    None
}

pub fn choose_antigravity_brain<'a>(
    roots: &'a [PathBuf],
    cid: &str,
    row_root: &'a Path,
) -> (PathBuf, Option<PathBuf>, String) {
    let mut candidates = Vec::new();
    for root in roots {
        if let Some((tp, st)) = antigravity_transcript_in_root(root, cid) {
            candidates.push((root, tp, st));
        }
    }
    if candidates.is_empty() {
        return (row_root.to_path_buf(), None, "-".to_string());
    }
    if candidates.len() == 1 {
        let (r, tp, st) = &candidates[0];
        return (
            (*r).to_path_buf(),
            Some(tp.clone()),
            fingerprint_of(st),
        );
    }
    let mut best = &candidates[0];
    let mut best_ns = mtime_ns(&best.2);
    for cand in &candidates[1..] {
        let ns = mtime_ns(&cand.2);
        if ns > best_ns || (ns == best_ns && cand.0 == row_root) {
            best = cand;
            best_ns = ns;
        }
    }
    (
        best.0.to_path_buf(),
        Some(best.1.clone()),
        fingerprint_of(&best.2),
    )
}

pub fn user_request_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<USER_REQUEST>(.*)</USER_REQUEST>").unwrap())
}

#[allow(clippy::too_many_arguments)]
fn load_antigravity_session(
    brain_root: &Path,
    cid: &str,
    doc_id: &str,
    title: &str,
    preview: &str,
    initial_project: &str,
    last_modified_time: &str,
    home: &Path,
) -> Vec<Doc> {
    static MENTION_RE: OnceLock<Regex> = OnceLock::new();
    let mention_re = MENTION_RE.get_or_init(|| Regex::new(r"@\[(/[^\]\s]+)\]").unwrap());

    let title_text = if !title.trim().is_empty() {
        title.trim().to_string()
    } else {
        preview.trim().to_string()
    };
    let preview_trimmed = preview.trim();
    let description = if !preview_trimmed.is_empty() && preview_trimmed != title_text {
        preview_trimmed.to_string()
    } else {
        String::new()
    };
    let updated = parse_time(last_modified_time).unwrap_or(0.0);
    let mut body = title_text.clone();
    let mut project = initial_project.to_string();

    if let Some((tp, _)) = antigravity_transcript_in_root(brain_root, cid) {
        if let Ok(raw) = read_lossy(&tp) {
            let mut users = Vec::new();
            let mut responses = Vec::new();
            let mut checkpoint: Option<String> = None;
            let mut first_user: Option<String> = None;

            for line in raw.split('\n') {
                let s = line.trim();
                if s.is_empty() {
                    continue;
                }
                let Ok(serde_json::Value::Object(obj)) = serde_json::from_str(s) else {
                    continue;
                };
                let typ = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let content = obj.get("content").and_then(|v| v.as_str());
                if typ == "USER_INPUT" {
                    if let Some(c) = content {
                        if first_user.is_none() {
                            first_user = Some(c.to_string());
                        }
                        let seg = user_request_re()
                            .captures(c)
                            .map(|cap| cap[1].trim().to_string())
                            .unwrap_or_else(|| c.trim().to_string());
                        if !seg.is_empty() {
                            users.push(seg);
                        }
                    }
                } else if typ == "CHECKPOINT" {
                    if let Some(c) = content {
                        let mut cp_lines: Vec<&str> = c.split('\n').collect();
                        if cp_lines
                            .first()
                            .is_some_and(|l| l.trim() == "# Resuming from a compaction")
                        {
                            cp_lines.remove(0);
                        }
                        let cp_text = cp_lines.join("\n").trim().to_string();
                        if !cp_text.is_empty() {
                            checkpoint = Some(cp_text);
                        }
                    }
                } else if typ == "PLANNER_RESPONSE"
                    && obj.get("tool_calls").is_none_or(|v| {
                        v.is_null() || v.as_array().is_some_and(|a| a.is_empty())
                    })
                {
                    if let Some(c) = content.map(str::trim).filter(|t| !t.is_empty()) {
                        responses.push(c.to_string());
                    }
                }
            }

            if project.is_empty() {
                if let Some(ref fu) = first_user {
                    if let Some(cap) = mention_re.captures(fu) {
                        project = cap[1].to_string();
                        if under_temp(&project, Some(home)) {
                            return Vec::new();
                        }
                    }
                }
            }

            let mut sections = Vec::new();
            if !users.is_empty() {
                let joined: Vec<String> = users
                    .iter()
                    .take(3)
                    .map(|u| u.chars().take(1000).collect())
                    .collect();
                sections.push(format!("## 依頼\n{}", joined.join("\n")));
            }
            if let Some(cp) = checkpoint {
                let truncated: String = cp.chars().take(12000).collect();
                sections.push(format!("## 引き継ぎ要約\n{truncated}"));
            }
            if !responses.is_empty() {
                let start = responses.len().saturating_sub(5);
                let joined: Vec<String> = responses[start..]
                    .iter()
                    .map(|r| r.chars().take(4000).collect())
                    .collect();
                sections.push(format!("## 応答\n{}", joined.join("\n")));
            }
            if !sections.is_empty() {
                body = sections.join("\n\n");
            }
        }
    }

    vec![Doc {
        id: doc_id.to_string(),
        source: "antigravity".to_string(),
        kind: "session".to_string(),
        title: title_text,
        description,
        body,
        project,
        updated,
        path: brain_root.join("brain").join(cid).to_string_lossy().into_owned(),
        meta: serde_json::Map::new(),
    }]
}

fn load_antigravity_md(
    path: &Path,
    doc_id: &str,
    project: &str,
    fallback: &str,
) -> Result<Vec<Doc>, AppError> {
    let text = read_lossy(path)?;
    let updated = fs::metadata(path).ok().as_ref().map(mtime_secs).unwrap_or(0.0);
    let heading = first_heading(&text, "# ");
    let title = if heading.is_empty() {
        fallback.to_string()
    } else {
        heading
    };
    Ok(vec![Doc {
        id: doc_id.to_string(),
        source: "antigravity".to_string(),
        kind: "memory".to_string(),
        title,
        description: String::new(),
        body: text.trim().to_string(),
        project: project.to_string(),
        updated,
        path: path.to_string_lossy().into_owned(),
        meta: serde_json::Map::new(),
    }])
}

#[derive(Clone)]
struct AgyMergedRow {
    root: PathBuf,
    stamp: f64,
    last_modified_time: String,
    title: String,
    preview: String,
    step_count: i64,
    project: String,
}

pub fn collect_antigravity_units_from_roots(
    roots: &[PathBuf],
    home: &Path,
    id_prefix: Option<&str>,
) -> Result<Vec<Unit>, AppError> {
    let prefix = id_prefix.unwrap_or("");
    let mut merged: BTreeMap<String, AgyMergedRow> = BTreeMap::new();

    for root in roots {
        let db = root.join("conversation_summaries.db");
        if !db.is_file() {
            continue;
        }
        let conn = open_readonly(&db)?;
        let mut stmt = conn
            .prepare(
                "SELECT conversation_id, title, preview, step_count, last_modified_time, \
                 workspace_uris FROM conversation_summaries WHERE step_count >= 5",
            )
            .map_err(|e| AppError::Io(format!("Antigravity DB クエリ失敗: {e}")))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                ))
            })
            .map_err(|e| AppError::Io(format!("Antigravity rows 失敗: {e}")))?;

        for row in rows.flatten() {
            let (cid, title, preview, step_count, lmt, ws) = row;
            if cid.is_empty() {
                continue;
            }
            let stamp = parse_time(&lmt).unwrap_or(0.0);
            let cur = AgyMergedRow {
                root: root.clone(),
                stamp,
                last_modified_time: lmt,
                title: title.trim().to_string(),
                preview: preview.trim().to_string(),
                step_count,
                project: antigravity_project(&ws),
            };
            match merged.get(&cid) {
                None => {
                    merged.insert(cid, cur);
                }
                Some(prev) => {
                    let (pri, sec) = if cur.stamp >= prev.stamp {
                        (&cur, prev)
                    } else {
                        (prev, &cur)
                    };
                    let combined = AgyMergedRow {
                        root: pri.root.clone(),
                        stamp: pri.stamp,
                        last_modified_time: pri.last_modified_time.clone(),
                        title: if pri.title.is_empty() {
                            sec.title.clone()
                        } else {
                            pri.title.clone()
                        },
                        preview: if pri.preview.is_empty() {
                            sec.preview.clone()
                        } else {
                            pri.preview.clone()
                        },
                        step_count: pri.step_count.max(sec.step_count),
                        project: if pri.project.is_empty() {
                            sec.project.clone()
                        } else {
                            pri.project.clone()
                        },
                    };
                    merged.insert(cid, combined);
                }
            }
        }
    }

    let mut units = Vec::new();
    let mut seen_cids = HashSet::new();
    for (cid, info) in merged {
        if under_temp(&info.project, Some(home)) {
            continue;
        }
        seen_cids.insert(cid.clone());
        let (brain_root, _, t_fp) = choose_antigravity_brain(roots, &cid, &info.root);
        let fp = format!("{}|{}|{t_fp}", info.last_modified_time, info.step_count);
        let doc_id = format_scoped_id("antigravity", prefix, &cid);
        units.push(Unit {
            key: doc_id.clone(),
            source: "antigravity".to_string(),
            fingerprint: fp,
            loader: UnitLoader::AntigravitySession {
                brain_root: brain_root.clone(),
                cid: cid.clone(),
                doc_id,
                title: info.title,
                preview: info.preview,
                project: info.project.clone(),
                last_modified_time: info.last_modified_time,
                home: home.to_path_buf(),
            },
        });

        let brain_dir = brain_root.join("brain").join(&cid);
        for path in sorted_md_files(&brain_dir) {
            let Ok(st) = fs::metadata(&path) else {
                continue;
            };
            let stem = file_stem(&path);
            let doc_id = format_scoped_id("antigravity", prefix, &format!("artifact/{cid}/{stem}"));
            units.push(Unit {
                key: doc_id.clone(),
                source: "antigravity".to_string(),
                fingerprint: fingerprint_of(&st),
                loader: UnitLoader::AntigravityMd {
                    path,
                    doc_id,
                    project: info.project.clone(),
                    fallback: stem,
                },
            });
        }
    }

    if !prefix.is_empty() {
        for root in roots {
            let brain_root = root.join("brain");
            if !brain_root.is_dir() {
                continue;
            }
            for cid_dir in sorted_subdirs(&brain_root) {
                if !cid_dir.is_dir() {
                    continue;
                }
                let cid = cid_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                if cid.is_empty() || seen_cids.contains(&cid) {
                    continue;
                }
                for path in sorted_md_files(&cid_dir) {
                    let Ok(st) = fs::metadata(&path) else {
                        continue;
                    };
                    let stem = file_stem(&path);
                    let doc_id =
                        format_scoped_id("antigravity", prefix, &format!("artifact/{cid}/{stem}"));
                    units.push(Unit {
                        key: doc_id.clone(),
                        source: "antigravity".to_string(),
                        fingerprint: fingerprint_of(&st),
                        loader: UnitLoader::AntigravityMd {
                            path,
                            doc_id,
                            project: String::new(),
                            fallback: stem,
                        },
                    });
                }
            }
        }
    }

    for root in roots {
        let know_dir = root.join("knowledge");
        if !know_dir.is_dir() {
            continue;
        }
        let root_name = root.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let mut files = Vec::new();
        walk_md_recursive(&know_dir, &mut files);
        for path in files {
            let Ok(st) = fs::metadata(&path) else {
                continue;
            };
            let rel = path
                .strip_prefix(&know_dir)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let doc_id = format_scoped_id(
                "antigravity",
                prefix,
                &format!("knowledge/{root_name}/{}", sha1_head(&rel, 10)),
            );
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            units.push(Unit {
                key: doc_id.clone(),
                source: "antigravity".to_string(),
                fingerprint: fingerprint_of(&st),
                loader: UnitLoader::AntigravityMd {
                    path,
                    doc_id,
                    project: String::new(),
                    fallback: fname,
                },
            });
        }
    }

    Ok(units)
}

pub fn antigravity_units(paths: &Paths) -> Result<Vec<Unit>, AppError> {
    let roots = antigravity_roots(paths);
    let mut units = collect_antigravity_units_from_roots(&roots, &paths.home, None)?;
    for src in load_storage_settings_lossy(paths).custom_sources {
        if !src.enabled {
            continue;
        }
        let dir = expand_user_path(&src.path, &paths.home);
        if dir.is_dir() {
            units.extend(collect_units_for_custom_source(
                &src,
                &paths.home,
                Some("antigravity"),
            ));
        }
    }
    Ok(units)
}

// --- external / custom markdown & directory collectors ----------------------

const MAX_EXTERNAL_DEPTH: usize = 8;
const MAX_EXTERNAL_FILES: usize = 1000;
const MAX_EXTERNAL_FILE_BYTES: u64 = 2 * 1024 * 1024;

fn load_external_md(
    path: &Path,
    doc_id: &str,
    default_project: &str,
    source_label: &str,
    custom_source_id: &str,
) -> Result<Vec<Doc>, AppError> {
    let text = read_lossy(path)?;
    let st = fs::metadata(path).ok();
    let (meta, body) = parse_frontmatter(&text);
    let md = meta.get_map("metadata");
    let stem = file_stem(path);

    let title = meta
        .get_str("name")
        .or_else(|| meta.get_str("title"))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let h = first_md_heading(&body);
            if h.is_empty() {
                stem.clone()
            } else {
                h
            }
        });
    let description = meta.get_str("description").unwrap_or("").to_string();
    let project = md
        .and_then(|m| m.get_str("project"))
        .or_else(|| meta.get_str("project"))
        .filter(|s| !s.is_empty())
        .unwrap_or(default_project)
        .to_string();
    let updated = md
        .and_then(|m| m.get_str("modified"))
        .and_then(parse_time)
        .unwrap_or_else(|| st.as_ref().map(mtime_secs).unwrap_or(0.0));

    let mut note_meta = serde_json::Map::new();
    if let Some(t) = md.and_then(|m| m.get("type")) {
        note_meta.insert("type".to_string(), serde_json::Value::String(t.as_str_lossy()));
    } else {
        note_meta.insert("type".to_string(), serde_json::Value::String("reference".into()));
    }
    if !custom_source_id.is_empty() {
        note_meta.insert(
            "custom_source_id".to_string(),
            serde_json::Value::String(custom_source_id.to_string()),
        );
    }
    if !source_label.is_empty() {
        note_meta.insert(
            "custom_source_label".to_string(),
            serde_json::Value::String(source_label.to_string()),
        );
    }

    Ok(vec![Doc {
        id: doc_id.to_string(),
        source: "external".to_string(),
        kind: "memory".to_string(),
        title,
        description,
        body: body.trim().to_string(),
        project,
        updated,
        path: path.to_string_lossy().into_owned(),
        meta: note_meta,
    }])
}

fn is_ignored_external_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".venv"
            | "__pycache__"
            | ".cache"
            | "vendor"
            | ".idea"
            | ".vscode"
            | ".system_generated"
            | "scratch"
    )
}

pub fn collect_markdown_units_from_dir(
    dir: &Path,
    src_id: &str,
    label: &str,
    default_project: &str,
) -> Vec<Unit> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_EXTERNAL_DEPTH || files.len() >= MAX_EXTERNAL_FILES {
            break;
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        let mut ents: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        ents.sort();
        for p in ents {
            if p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if p.is_dir() {
                if is_ignored_external_dir(name) {
                    continue;
                }
                if name.starts_with('.')
                    && !matches!(name, ".cursor" | ".claude" | ".windsurf" | ".cline")
                {
                    continue;
                }
                stack.push((p, depth + 1));
            } else if p.is_file() {
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                if matches!(ext, "md" | "markdown" | "mdc") {
                    files.push(p);
                    if files.len() >= MAX_EXTERNAL_FILES {
                        break;
                    }
                }
            }
        }
    }
    files.sort();

    let mut units = Vec::new();
    for path in files {
        let Ok(st) = fs::metadata(&path) else {
            continue;
        };
        if st.len() == 0 || st.len() > MAX_EXTERNAL_FILE_BYTES {
            continue;
        }
        let rel = path
            .strip_prefix(dir)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
        let stem_clean = normalize_name(&file_stem(&path)).unwrap_or_else(|_| "doc".to_string());
        let doc_id = format!("external:{src_id}/{stem_clean}-{}", sha1_head(&rel, 8));
        units.push(Unit {
            key: doc_id.clone(),
            source: "external".to_string(),
            fingerprint: fingerprint_of(&st),
            loader: UnitLoader::ExternalMd {
                path,
                doc_id,
                project: default_project.to_string(),
                source_label: label.to_string(),
                custom_source_id: src_id.to_string(),
            },
        });
    }
    units
}

pub fn collect_units_from_external_dir(
    dir: &Path,
    format: CustomSourceFormat,
    src_id: &str,
    label: &str,
    default_project: &str,
    home: &Path,
    id_prefix: Option<&str>,
    only_source: Option<&str>,
) -> Vec<Unit> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let eff = match format {
        CustomSourceFormat::Auto => detect_directory_format(dir)
            .map(|d| d.detected_format)
            .unwrap_or(CustomSourceFormat::Markdown),
        other => other,
    };

    let want = |target: &str| only_source.is_none_or(|s| s == target);
    let mut out = Vec::new();
    match eff {
        CustomSourceFormat::Claude => {
            if want("claude") {
                out.extend(collect_claude_units_from_dir(dir, id_prefix));
            }
        }
        CustomSourceFormat::Codex => {
            if want("codex") {
                out.extend(collect_codex_units_from_dir(dir, home, id_prefix));
            }
        }
        CustomSourceFormat::OpenCode => {
            if want("opencode") {
                let db = dir.join("opencode.db");
                if db.is_file() {
                    if let Ok(u) = collect_opencode_units_from_db(&db, home, id_prefix) {
                        out.extend(u);
                    }
                }
            }
        }
        CustomSourceFormat::Antigravity => {
            if want("antigravity") {
                let roots = if dir.join("antigravity").is_dir() || dir.join("antigravity-cli").is_dir()
                {
                    vec![dir.join("antigravity"), dir.join("antigravity-cli")]
                } else {
                    vec![dir.to_path_buf()]
                };
                if let Ok(u) = collect_antigravity_units_from_roots(&roots, home, id_prefix) {
                    out.extend(u);
                }
            }
        }
        CustomSourceFormat::Markdown | CustomSourceFormat::Auto => {
            if want("external") {
                out.extend(collect_markdown_units_from_dir(
                    dir,
                    src_id,
                    label,
                    default_project,
                ));
            }
        }
        CustomSourceFormat::AgentHome => {
            if want("claude") {
                let c = dir.join(".claude");
                if c.is_dir() {
                    out.extend(collect_claude_units_from_dir(&c, id_prefix));
                }
            }
            if want("codex") {
                let cx = dir.join(".codex");
                if cx.is_dir() {
                    out.extend(collect_codex_units_from_dir(&cx, home, id_prefix));
                }
            }
            if want("opencode") {
                let db = dir.join(".local/share/opencode/opencode.db");
                if db.is_file() {
                    if let Ok(u) = collect_opencode_units_from_db(&db, home, id_prefix) {
                        out.extend(u);
                    }
                }
            }
            if want("antigravity") {
                let roots = [
                    dir.join(".gemini/antigravity"),
                    dir.join(".gemini/antigravity-cli"),
                ];
                if roots.iter().any(|r| r.is_dir()) {
                    if let Ok(u) = collect_antigravity_units_from_roots(&roots, home, id_prefix) {
                        out.extend(u);
                    }
                }
            }
        }
    }
    out
}

pub fn collect_units_for_custom_source(
    src: &CustomSourceConfig,
    home: &Path,
    only_source: Option<&str>,
) -> Vec<Unit> {
    let dir = expand_user_path(&src.path, home);
    let prefix = format!("ext/{}", src.id);
    collect_units_from_external_dir(
        &dir,
        src.format,
        &src.id,
        &src.label,
        &src.project,
        home,
        Some(&prefix),
        only_source,
    )
}

pub fn external_units(paths: &Paths) -> Vec<Unit> {
    let mut units = Vec::new();
    for src in load_storage_settings_lossy(paths).custom_sources {
        if !src.enabled {
            continue;
        }
        units.extend(collect_units_for_custom_source(
            &src,
            &paths.home,
            Some("external"),
        ));
    }
    units
}

pub fn collect_source_units(source: &str, paths: &Paths) -> Result<Vec<Unit>, AppError> {
    match source {
        "shared" => Ok(shared_units(paths)),
        "claude" => Ok(claude_units(paths)),
        "codex" => Ok(codex_units(paths)),
        "opencode" => opencode_units(paths),
        "antigravity" => antigravity_units(paths),
        "external" => Ok(external_units(paths)),
        other => Err(AppError::Config(format!("未知のソースです: {other}"))),
    }
}
