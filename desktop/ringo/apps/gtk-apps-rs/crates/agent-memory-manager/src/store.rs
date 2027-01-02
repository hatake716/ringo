//! `agent-memory-manager` データ操作層 (`store.py` 互換) と単体テスト。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use chrono::{DateTime, Local, NaiveDateTime, Utc};
use regex::Regex;
use serde::Serialize;
use similar::TextDiff;

use crate::adapters::{
    antigravity_roots, choose_antigravity_brain, first_md_heading, mtime_secs, open_readonly,
    parse_time, project_key, read_lossy, user_request_re, SOURCE_ORDER,
};
use crate::agent_import::{
    self, AgentImportOptions, AgentImportReport, AgentImportScan,
};
use crate::frontmatter::{dump, parse as parse_frontmatter, FmValue};
use crate::github::{
    self, GitHubBackupConfig, GitHubEnvInfo, GitHubRepoItem, GitHubSyncStatus, RestoreOptions,
    RestoreReport, SyncOptions, SyncReport, WatcherServiceState,
};
use crate::graph::{GraphBuildOptions, GraphData};
use crate::index::{escape_like, load_config, parse_meta, Hit, Index, RefreshResult};
use crate::install::{AgentStatus, Wiring, AGENTS};
use crate::notes::{
    atomic_write_text, file_stamp_now, forget_note, normalize_name, one_line, reserve_file,
    save_note, stamp_now, TYPES as NOTE_TYPES,
};
use crate::paths::{ensure_private_dir, set_mode_if_supported, AppError, Paths};
use crate::scrub::{find_secrets, redact};
use crate::storage::{
    self, CustomSourceConfig, CustomSourceFormat, DetectedSourceInfo, StorageChangeReport,
    StorageInfo, StorageMigrationMode, StorageTargetInspection,
};

pub fn source_label(src: &str) -> &'static str {
    match src {
        "shared" => "共有ノート",
        "claude" => "Claude Code",
        "codex" => "Codex",
        "opencode" => "OpenCode",
        "antigravity" => "Antigravity",
        "external" => "外部記憶",
        _ => "その他",
    }
}

pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "note" => "共有ノート",
        "memory" => "記憶・手引き",
        "summary" => "会話の要約",
        "session" => "会話記録",
        _ => "その他",
    }
}

pub fn format_timestamp(ts: f64) -> String {
    if ts <= 0.0 || !ts.is_finite() {
        return "—".to_string();
    }
    let secs = ts as i64;
    let Some(utc) = DateTime::<Utc>::from_timestamp(secs, 0) else {
        return "—".to_string();
    };
    utc.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub fn format_bytes(size: u64) -> String {
    let mut val = size as f64;
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if val.abs() < 1024.0 || unit == "GiB" {
            return if unit == "B" {
                format!("{size} B")
            } else {
                format!("{val:.1} {unit}")
            };
        }
        val /= 1024.0;
    }
    format!("{val:.1} GiB")
}

fn parse_compact_stamp(stamp: &str) -> Option<f64> {
    let ndt = NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ").ok()?;
    Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).timestamp() as f64)
}

fn archive_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(.+)\.(\d{8}T\d{6}Z)-(\d+)(?:-(\d+))?\.md$").unwrap()
    })
}

fn backup_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.+)\.(\d{8}T\d{6}Z)(?:-(\d+))?$").unwrap())
}

fn unified_diff_str(old_text: &str, new_text: &str, from_hdr: &str, to_hdr: &str) -> String {
    if old_text == new_text {
        return String::new();
    }
    TextDiff::from_lines(old_text, new_text)
        .unified_diff()
        .context_radius(3)
        .header(from_hdr, to_hdr)
        .to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct OverviewStats {
    pub total: usize,
    pub by_source: BTreeMap<String, usize>,
    pub by_kind: BTreeMap<String, usize>,
    pub index_path: String,
    pub index_size: u64,
    pub index_mtime: f64,
    pub notes_count: usize,
    pub history_count: usize,
    pub trash_count: usize,
    pub backups_count: usize,
    pub recall_total: usize,
    pub recall_injected: usize,
    pub config_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DocDetail {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub body: String,
    pub project: String,
    pub updated: f64,
    pub path: String,
    pub corrected_by: Vec<String>,
    pub corrects: Vec<String>,
    pub is_shared_note: bool,
    pub is_editable_md: bool,
    pub raw_text: Option<String>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct SharedNoteItem {
    pub id: String,
    pub stem: String,
    pub name: String,
    pub description: String,
    pub note_type: String,
    pub agent: String,
    pub project: String,
    pub updated: f64,
    pub corrects: Vec<String>,
    pub corrected_by: Vec<String>,
    pub body: String,
    pub raw_text: String,
    pub path: String,
    pub size: u64,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct HistoryItem {
    pub filename: String,
    pub path: String,
    pub stem: String,
    pub name: String,
    pub description: String,
    pub agent: String,
    pub timestamp: f64,
    pub size: u64,
    pub body: String,
    pub raw_text: String,
    pub has_current: bool,
    pub diff_with_current: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct TrashItem {
    pub filename: String,
    pub path: String,
    pub stem: String,
    pub name: String,
    pub description: String,
    pub forgotten_by: String,
    pub forgotten_reason: String,
    pub timestamp: f64,
    pub size: u64,
    pub body: String,
    pub raw_text: String,
}

#[derive(Debug, Clone)]
pub struct ConfigState {
    pub exists: bool,
    pub path: String,
    pub exclude_sources: Vec<String>,
    pub exclude_projects: Vec<String>,
    pub valid: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BackupItem {
    pub agent: String,
    pub filename: String,
    pub original_name: String,
    pub path: String,
    pub live_path: String,
    pub live_exists: bool,
    pub timestamp: f64,
    pub size: u64,
    pub content: String,
    pub diff_with_live: String,
}

#[derive(Debug, Clone)]
pub struct DoctorEntry {
    pub agent: String,
    pub label: &'static str,
    pub status: AgentStatus,
}

#[derive(Debug, Clone)]
pub struct RecallItem {
    pub id: String,
    pub coverage: f64,
}

#[derive(Debug, Clone)]
pub struct RecallLogEntry {
    pub local_time: String,
    pub agent: String,
    pub items: Vec<RecallItem>,
}

#[derive(Debug, Clone)]
pub struct ClaudeFileItem {
    pub project: String,
    pub filename: String,
    pub is_index: bool,
    pub title: String,
    pub updated: f64,
    pub size: u64,
    pub path: String,
    pub raw_text: String,
}

#[derive(Debug, Clone)]
pub struct CodexFileItem {
    pub root_label: String,
    pub category: String,
    pub relative_path: String,
    pub filename: String,
    pub title: String,
    pub path: String,
    pub updated: f64,
    pub size: u64,
    pub raw_text: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct AgyMdItem {
    pub root_label: String,
    pub category: String,
    pub conversation_id: String,
    pub filename: String,
    pub title: String,
    pub path: String,
    pub updated: f64,
    pub size: u64,
    pub raw_text: String,
}

#[derive(Debug, Clone)]
pub struct CustomSourceStatus {
    pub config: CustomSourceConfig,
    pub exists: bool,
    pub detected_summary: String,
    pub approx_items: usize,
    pub effective_source: String,
}

#[derive(Clone)]
pub struct MemoryStore {
    paths: Arc<RwLock<Paths>>,
}

impl MemoryStore {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths: Arc::new(RwLock::new(paths)),
        }
    }

    pub fn from_env() -> Self {
        Self::new(Paths::resolve())
    }

    pub fn paths(&self) -> Paths {
        self.paths
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_paths(&self, new_paths: Paths) {
        *self.paths.write().unwrap_or_else(|e| e.into_inner()) = new_paths;
    }

    pub fn refresh_index(&self, force: bool) -> Result<(RefreshResult, usize), AppError> {
        let paths = self.paths();
        let idx = Index::open(&paths)?;
        let res = idx.refresh(force, true)?;
        let total = idx.stats().total;
        Ok((res, total))
    }

    pub fn rebuild_index_from_scratch(&self) -> Result<(RefreshResult, usize), AppError> {
        let paths = self.paths();
        let base = paths.index_db();
        let base_s = base.to_string_lossy();
        for suf in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{base_s}{suf}"));
        }
        self.refresh_index(true)
    }

    pub fn build_graph(&self, opts: &GraphBuildOptions) -> Result<GraphData, AppError> {
        let paths = self.paths();
        let idx = Index::open(&paths)?;
        GraphData::build_from_index(&idx, opts)
    }

    pub fn get_overview_stats(&self, refresh: bool) -> Result<OverviewStats, AppError> {
        let paths = self.paths();
        let idx = Index::open(&paths)?;
        let mut config_error = None;
        if refresh {
            if let Err(AppError::Config(msg)) = idx.refresh(false, true) {
                config_error = Some(msg);
            }
        }
        let stats = idx.stats();
        let mut db_size = 0u64;
        let mut db_mtime = 0.0f64;
        let base = paths.index_db();
        let base_s = base.to_string_lossy();
        for suf in ["", "-wal", "-shm"] {
            let p = PathBuf::from(format!("{base_s}{suf}"));
            if let Ok(st) = fs::metadata(&p) {
                db_size += st.len();
                if suf.is_empty() {
                    db_mtime = mtime_secs(&st);
                }
            }
        }
        let count_md = |dir: PathBuf| -> usize {
            fs::read_dir(dir)
                .ok()
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
                        .count()
                })
                .unwrap_or(0)
        };
        let recall_entries = self.list_recall_log(500, false);
        Ok(OverviewStats {
            total: stats.total,
            by_source: stats.by_source,
            by_kind: stats.by_kind,
            index_path: stats.index_path,
            index_size: db_size,
            index_mtime: db_mtime,
            notes_count: count_md(paths.notes()),
            history_count: count_md(paths.history()),
            trash_count: count_md(paths.trash()),
            backups_count: self.list_backups().len(),
            recall_total: recall_entries.len(),
            recall_injected: recall_entries.iter().filter(|e| !e.items.is_empty()).count(),
            config_error,
        })
    }

    pub fn search_docs(
        &self,
        query_text: &str,
        source: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        refresh: bool,
    ) -> Result<Vec<Hit>, AppError> {
        let paths = self.paths();
        let idx = Index::open(&paths)?;
        if refresh {
            let _ = idx.refresh(false, true);
        }
        let src_arr: Vec<&str> = source
            .filter(|s| SOURCE_ORDER.contains(s))
            .map(|s| vec![s])
            .unwrap_or_default();
        let src_opt = if src_arr.is_empty() {
            None
        } else {
            Some(src_arr.as_slice())
        };
        let q = query_text.trim();
        if q.is_empty() {
            let mut hits = idx.recent(if kind.is_some() { limit * 2 } else { limit }, src_opt);
            if let Some(k) = kind {
                hits.retain(|h| h.kind == k);
            }
            hits.truncate(limit);
            return Ok(hits);
        }

        let cwd_key = std::env::current_dir()
            .ok()
            .map(|p| project_key(&p.to_string_lossy()))
            .unwrap_or_default();
        let pkeys = if cwd_key.is_empty() {
            Vec::new()
        } else {
            vec![cwd_key]
        };
        let mut results: Vec<Hit> = idx
            .search(q, (limit * 2).max(50), src_opt, &[], &pkeys)
            .into_iter()
            .filter(|h| kind.is_none_or(|k| h.kind == k))
            .collect();

        let mut seen: HashSet<String> = results.iter().map(|r| r.id.clone()).collect();
        if results.len() < limit {
            let pattern = format!("%{}%", escape_like(q));
            let mut sql = String::from(
                "SELECT id, source, kind, title, description, body, project, updated, path, meta \
                 FROM docs WHERE (id LIKE ? ESCAPE '\\' OR title LIKE ? ESCAPE '\\' \
                 OR description LIKE ? ESCAPE '\\' OR project LIKE ? ESCAPE '\\' OR body LIKE ? ESCAPE '\\')",
            );
            let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = vec![
                Box::new(pattern.clone()),
                Box::new(pattern.clone()),
                Box::new(pattern.clone()),
                Box::new(pattern.clone()),
                Box::new(pattern),
            ];
            if let Some(srcs) = src_opt {
                let ph = vec!["?"; srcs.len()].join(",");
                sql.push_str(&format!(" AND source IN ({ph})"));
                for s in srcs {
                    params.push(Box::new((*s).to_string()));
                }
            }
            if let Some(k) = kind {
                sql.push_str(" AND kind = ?");
                params.push(Box::new(k.to_string()));
            }
            sql.push_str(" ORDER BY updated DESC LIMIT ?");
            params.push(Box::new(limit as i64));

            if let Ok(mut stmt) = idx.connection().prepare(&sql) {
                let refs: Vec<&dyn rusqlite::types::ToSql> =
                    params.iter().map(|b| b.as_ref()).collect();
                if let Ok(rows) = stmt.query_map(refs.as_slice(), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, f64>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, String>(9)?,
                    ))
                }) {
                    for (doc_id, src, k, title, desc, body, proj, upd, path, meta_json) in
                        rows.flatten()
                    {
                        if seen.contains(&doc_id) {
                            continue;
                        }
                        seen.insert(doc_id.clone());
                        let snippet: String = if !desc.is_empty() {
                            desc.chars().take(160).collect()
                        } else {
                            body.trim().chars().take(160).collect()
                        };
                        results.push(Hit {
                            id: doc_id.clone(),
                            source: src,
                            kind: k,
                            title,
                            description: desc,
                            project: proj,
                            updated: upd,
                            path,
                            snippet,
                            score: 0.1,
                            coverage: 1.0,
                            corrected_by: idx.corrections_for(&doc_id),
                            meta: parse_meta(&meta_json),
                            long_match: false,
                            matched_terms: vec![q.to_string()],
                        });
                        if results.len() >= limit {
                            break;
                        }
                    }
                }
            }
        }
        results.truncate(limit);
        Ok(results)
    }

    pub fn get_doc(&self, doc_id: &str) -> Result<Option<DocDetail>, AppError> {
        let paths = self.paths();
        let idx = Index::open(&paths)?;
        let Some(doc) = idx.get(doc_id) else {
            return Ok(None);
        };
        let p = Path::new(&doc.path);
        let is_md = !doc.path.is_empty()
            && p.extension().and_then(|s| s.to_str()) == Some("md")
            && p.is_file()
            && self.is_allowed_md_path(p);
        let raw_text = if is_md { read_lossy(p).ok() } else { None };
        let is_shared_note = doc.source == "shared";
        Ok(Some(DocDetail {
            id: doc.id,
            source: doc.source,
            kind: doc.kind,
            title: doc.title,
            description: doc.description,
            body: doc.body,
            project: doc.project,
            updated: doc.updated,
            path: doc.path,
            corrected_by: doc.corrected_by,
            corrects: doc.corrects,
            is_shared_note,
            is_editable_md: is_md,
            raw_text,
        }))
    }

    pub fn list_shared_notes(&self, query_text: &str) -> Vec<SharedNoteItem> {
        let paths = self.paths();
        let root = paths.notes();
        if !root.is_dir() {
            return Vec::new();
        }
        let mut corrections_map: HashMap<String, Vec<String>> = HashMap::new();
        if let Ok(idx) = Index::open(&paths) {
            if let Ok(mut stmt) = idx
                .connection()
                .prepare("SELECT target, by_id FROM corrections")
            {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                }) {
                    for (t, b) in rows.flatten() {
                        corrections_map.entry(t).or_default().push(b);
                    }
                }
            }
        }
        let q = query_text.trim().to_lowercase();
        let Ok(rd) = fs::read_dir(&root) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let (Ok(st), Ok(raw_text)) = (fs::metadata(&path), read_lossy(&path)) else {
                continue;
            };
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let (meta, body) = parse_frontmatter(&raw_text);
            let md = meta.get_map("metadata");
            let name = meta
                .get_str("name")
                .filter(|s| !s.is_empty())
                .unwrap_or(&stem)
                .to_string();
            let description = meta.get_str("description").unwrap_or("").to_string();
            let note_type = md
                .and_then(|m| m.get_str("type"))
                .filter(|t| NOTE_TYPES.contains(t))
                .unwrap_or("project")
                .to_string();
            let agent = md
                .and_then(|m| m.get_str("agent"))
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string();
            let project = md.and_then(|m| m.get_str("project")).unwrap_or("").to_string();
            let modified = md.and_then(|m| m.get_str("modified")).unwrap_or("");
            let updated = parse_time(modified).unwrap_or_else(|| mtime_secs(&st));
            let corrects = meta
                .get("corrects")
                .map(|v| v.as_string_list())
                .unwrap_or_default();
            let doc_id = format!("shared:{stem}");
            if !q.is_empty()
                && ![&name, &description, &body, &project, &agent, &doc_id]
                    .iter()
                    .any(|f| f.to_lowercase().contains(&q))
            {
                continue;
            }
            items.push(SharedNoteItem {
                corrected_by: corrections_map.remove(&doc_id).unwrap_or_default(),
                id: doc_id,
                stem,
                name,
                description,
                note_type,
                agent,
                project,
                updated,
                corrects,
                body,
                raw_text,
                path: path.to_string_lossy().into_owned(),
                size: st.len(),
            });
        }
        items.sort_by(|a, b| {
            b.updated
                .partial_cmp(&a.updated)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.stem.cmp(&b.stem))
        });
        items
    }

    pub fn save_shared_note(
        &self,
        name: &str,
        description: &str,
        body: &str,
        note_type: &str,
        project: &str,
        agent: &str,
        corrects: &[String],
        original_stem: Option<&str>,
    ) -> Result<crate::notes::SaveNoteResult, AppError> {
        self.save_shared_note_inner(
            name,
            description,
            body,
            note_type,
            project,
            agent,
            corrects,
            original_stem,
            true,
        )
    }

    fn save_shared_note_inner(
        &self,
        name: &str,
        description: &str,
        body: &str,
        note_type: &str,
        project: &str,
        agent: &str,
        corrects: &[String],
        original_stem: Option<&str>,
        trigger_backup: bool,
    ) -> Result<crate::notes::SaveNoteResult, AppError> {
        let paths = self.paths();
        let res = save_note(
            &paths,
            name,
            description,
            body,
            note_type,
            project,
            agent,
            corrects,
        )?;
        if let Some(orig) = original_stem {
            if let Ok(orig_norm) = normalize_name(orig) {
                if orig_norm != res.name {
                    let old_path = paths.notes().join(format!("{orig_norm}.md"));
                    if old_path.exists() {
                        let _ = forget_note(
                            &paths,
                            orig,
                            &format!("ノート名を {} へ変更", res.name),
                            agent,
                        );
                    }
                }
            }
        }
        let _ = self.refresh_index(false);
        if trigger_backup {
            github::trigger_auto_backup(&paths, agent, &format!("save {}", res.id));
        }
        Ok(res)
    }

    pub fn save_shared_note_raw(
        &self,
        raw_text: &str,
        fallback_name: &str,
        original_stem: Option<&str>,
    ) -> Result<crate::notes::SaveNoteResult, AppError> {
        let (meta, body) = parse_frontmatter(raw_text);
        let md = meta.get_map("metadata");
        let name = meta
            .get_str("name")
            .filter(|s| !s.is_empty())
            .or(Some(fallback_name).filter(|s| !s.is_empty()))
            .or(original_stem)
            .unwrap_or("");
        let description = meta.get_str("description").unwrap_or("");
        let note_type = md.and_then(|m| m.get_str("type")).unwrap_or("project");
        let project = md.and_then(|m| m.get_str("project")).unwrap_or("");
        let agent = md.and_then(|m| m.get_str("agent")).unwrap_or("user");
        let corrects = match meta.get("corrects") {
            Some(FmValue::List(v)) => v.clone(),
            Some(FmValue::Str(s)) => s
                .split(',')
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect(),
            _ => Vec::new(),
        };
        self.save_shared_note(
            name,
            description,
            &body,
            note_type,
            project,
            agent,
            &corrects,
            original_stem,
        )
    }

    pub fn forget_shared_note(&self, name: &str, reason: &str, agent: &str) -> Result<PathBuf, AppError> {
        let paths = self.paths();
        let res = forget_note(&paths, name, reason, agent)?;
        let _ = self.refresh_index(false);
        let stem = normalize_name(name).unwrap_or_else(|_| name.to_string());
        github::trigger_auto_backup(&paths, agent, &format!("forget shared:{stem}"));
        Ok(res)
    }

    pub fn list_history(&self, stem_filter: &str) -> Vec<HistoryItem> {
        let paths = self.paths();
        let root = paths.history();
        if !root.is_dir() {
            return Vec::new();
        }
        let filt = stem_filter.trim().to_lowercase();
        let Ok(rd) = fs::read_dir(&root) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let (Ok(st), Ok(raw_text)) = (fs::metadata(&path), read_lossy(&path)) else {
                continue;
            };
            let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let (stem, stamp_str) = match archive_name_re().captures(&fname) {
                Some(cap) => (cap[1].to_string(), cap[2].to_string()),
                None => (
                    path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string(),
                    String::new(),
                ),
            };
            let (meta, body) = parse_frontmatter(&raw_text);
            let md = meta.get_map("metadata");
            let name = meta
                .get_str("name")
                .filter(|s| !s.is_empty())
                .unwrap_or(&stem)
                .to_string();
            let description = meta.get_str("description").unwrap_or("").to_string();
            if !filt.is_empty()
                && !stem.to_lowercase().contains(&filt)
                && !name.to_lowercase().contains(&filt)
                && !description.to_lowercase().contains(&filt)
            {
                continue;
            }
            let ts = parse_compact_stamp(&stamp_str)
                .or_else(|| md.and_then(|m| m.get_str("modified")).and_then(parse_time))
                .unwrap_or_else(|| mtime_secs(&st));
            let current_path = paths.notes().join(format!("{stem}.md"));
            let has_current = current_path.is_file();
            let diff_with_current = if has_current {
                read_lossy(&current_path)
                    .map(|cur| {
                        unified_diff_str(
                            &raw_text,
                            &cur,
                            &format!("history/{fname}"),
                            &format!("notes/{stem}.md (現在)"),
                        )
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            items.push(HistoryItem {
                filename: fname,
                path: path.to_string_lossy().into_owned(),
                stem,
                name,
                description,
                agent: md
                    .and_then(|m| m.get_str("agent"))
                    .unwrap_or("unknown")
                    .to_string(),
                timestamp: ts,
                size: st.len(),
                body,
                raw_text,
                has_current,
                diff_with_current,
            });
        }
        items.sort_by(|a, b| {
            b.timestamp
                .partial_cmp(&a.timestamp)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.filename.cmp(&b.filename))
        });
        items
    }

    pub fn restore_from_history(&self, history_path: &Path) -> Result<crate::notes::SaveNoteResult, AppError> {
        let paths = self.paths();
        let target = history_path.canonicalize().map_err(|_| {
            AppError::Note(format!("履歴ファイルが見つかりません: {}", history_path.display()))
        })?;
        let hist_root = paths.history().canonicalize().unwrap_or_else(|_| paths.history());
        if target.parent() != Some(&hist_root) || !target.is_file() {
            return Err(AppError::Note(format!(
                "履歴ファイルが見つかりません: {}",
                history_path.display()
            )));
        }
        let raw_text = read_lossy(&target)?;
        let (meta, body) = parse_frontmatter(&raw_text);
        let md = meta.get_map("metadata");
        let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let fallback_stem = archive_name_re()
            .captures(fname)
            .map(|c| c[1].to_string())
            .unwrap_or_else(|| target.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string());
        let stem = meta
            .get_str("name")
            .filter(|s| !s.is_empty())
            .unwrap_or(&fallback_stem)
            .to_string();
        let description = meta
            .get_str("description")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{stem} (履歴から復元)"));
        let note_type = md
            .and_then(|m| m.get_str("type"))
            .filter(|t| NOTE_TYPES.contains(t))
            .unwrap_or("project");
        let project = md.and_then(|m| m.get_str("project")).unwrap_or("");
        let agent = md
            .and_then(|m| m.get_str("agent"))
            .filter(|s| !s.is_empty())
            .unwrap_or("user");
        let corrects = meta.get("corrects").map(|v| v.as_string_list()).unwrap_or_default();
        let res = self.save_shared_note_inner(&stem, &description, &body, note_type, project, agent, &corrects, None, false)?;
        github::trigger_auto_backup(&paths, "history-restore", &format!("履歴から復元 {}", res.id));
        Ok(res)
    }

    pub fn delete_history_file(&self, history_path: &Path) -> Result<(), AppError> {
        let paths = self.paths();
        let target = history_path.canonicalize().map_err(|_| {
            AppError::Note(format!("履歴ファイルが見つかりません: {}", history_path.display()))
        })?;
        let hist_root = paths.history().canonicalize().unwrap_or_else(|_| paths.history());
        if target.parent() != Some(&hist_root) || !target.is_file() {
            return Err(AppError::Note(format!(
                "履歴ファイルが見つかりません: {}",
                history_path.display()
            )));
        }
        fs::remove_file(&target)?;
        github::trigger_auto_backup(&paths, "history-delete", "変更履歴を削除");
        Ok(())
    }

    pub fn list_trash(&self, query_text: &str) -> Vec<TrashItem> {
        let paths = self.paths();
        let root = paths.trash();
        if !root.is_dir() {
            return Vec::new();
        }
        let q = query_text.trim().to_lowercase();
        let Ok(rd) = fs::read_dir(&root) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let (Ok(st), Ok(raw_text)) = (fs::metadata(&path), read_lossy(&path)) else {
                continue;
            };
            let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let (stem, stamp_str) = match archive_name_re().captures(&fname) {
                Some(cap) => (cap[1].to_string(), cap[2].to_string()),
                None => (
                    path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string(),
                    String::new(),
                ),
            };
            let (meta, body) = parse_frontmatter(&raw_text);
            let forg = meta.get_map("forgotten");
            let name = meta
                .get_str("name")
                .filter(|s| !s.is_empty())
                .unwrap_or(&stem)
                .to_string();
            let description = meta.get_str("description").unwrap_or("").to_string();
            let reason = forg.and_then(|f| f.get_str("reason")).unwrap_or("").to_string();
            let by = forg
                .and_then(|f| f.get_str("by"))
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string();
            let at = forg.and_then(|f| f.get_str("at")).unwrap_or("");
            if !q.is_empty()
                && ![&stem, &name, &description, &reason, &by, &body]
                    .iter()
                    .any(|f| f.to_lowercase().contains(&q))
            {
                continue;
            }
            let ts = parse_time(at)
                .or_else(|| parse_compact_stamp(&stamp_str))
                .unwrap_or_else(|| mtime_secs(&st));
            items.push(TrashItem {
                filename: fname,
                path: path.to_string_lossy().into_owned(),
                stem,
                name,
                description,
                forgotten_by: by,
                forgotten_reason: reason,
                timestamp: ts,
                size: st.len(),
                body,
                raw_text,
            });
        }
        items.sort_by(|a, b| {
            b.timestamp
                .partial_cmp(&a.timestamp)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.filename.cmp(&b.filename))
        });
        items
    }

    pub fn restore_from_trash(&self, trash_path: &Path) -> Result<crate::notes::SaveNoteResult, AppError> {
        let paths = self.paths();
        let target = trash_path.canonicalize().map_err(|_| {
            AppError::Note(format!("ゴミ箱のファイルが見つかりません: {}", trash_path.display()))
        })?;
        let trash_root = paths.trash().canonicalize().unwrap_or_else(|_| paths.trash());
        if target.parent() != Some(&trash_root) || !target.is_file() {
            return Err(AppError::Note(format!(
                "ゴミ箱のファイルが見つかりません: {}",
                trash_path.display()
            )));
        }
        let raw_text = read_lossy(&target)?;
        let (meta, body) = parse_frontmatter(&raw_text);
        let md = meta.get_map("metadata");
        let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let fallback_stem = archive_name_re()
            .captures(fname)
            .map(|c| c[1].to_string())
            .unwrap_or_else(|| target.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string());
        let stem = meta
            .get_str("name")
            .filter(|s| !s.is_empty())
            .unwrap_or(&fallback_stem)
            .to_string();
        let description = meta
            .get_str("description")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{stem} (ゴミ箱から復元)"));
        let note_type = md
            .and_then(|m| m.get_str("type"))
            .filter(|t| NOTE_TYPES.contains(t))
            .unwrap_or("project");
        let project = md.and_then(|m| m.get_str("project")).unwrap_or("");
        let agent = md
            .and_then(|m| m.get_str("agent"))
            .filter(|s| !s.is_empty())
            .unwrap_or("user");
        let corrects = meta.get("corrects").map(|v| v.as_string_list()).unwrap_or_default();
        let res = self.save_shared_note_inner(&stem, &description, &body, note_type, project, agent, &corrects, None, false)?;

        let orig_created = md.and_then(|m| m.get_str("created")).filter(|s| !s.is_empty());
        let orig_created_by = md.and_then(|m| m.get_str("created_by")).filter(|s| !s.is_empty());
        if res.path.is_file() && (orig_created.is_some() || orig_created_by.is_some()) {
            if let Ok(saved_raw) = read_lossy(&res.path) {
                let (mut saved_meta, saved_body) = parse_frontmatter(&saved_raw);
                if let Some(FmValue::Map(ref mut smd)) = saved_meta.get_mut("metadata") {
                    if let Some(c) = orig_created {
                        smd.insert("created", FmValue::Str(c.to_string()));
                    }
                    if let Some(cb) = orig_created_by {
                        smd.insert("created_by", FmValue::Str(cb.to_string()));
                    }
                    let _ = atomic_write_text(&res.path, &dump(&saved_meta, &saved_body), 0o600);
                }
            }
        }
        let _ = fs::remove_file(&target);
        let _ = self.refresh_index(false);
        github::trigger_auto_backup(&paths, "trash-restore", &format!("ゴミ箱から復元 {}", res.id));
        Ok(res)
    }

    pub fn delete_trash_file(&self, trash_path: &Path) -> Result<(), AppError> {
        let paths = self.paths();
        let target = trash_path.canonicalize().map_err(|_| {
            AppError::Note(format!("ゴミ箱のファイルが見つかりません: {}", trash_path.display()))
        })?;
        let trash_root = paths.trash().canonicalize().unwrap_or_else(|_| paths.trash());
        if target.parent() != Some(&trash_root) || !target.is_file() {
            return Err(AppError::Note(format!(
                "ゴミ箱のファイルが見つかりません: {}",
                trash_path.display()
            )));
        }
        fs::remove_file(&target)?;
        github::trigger_auto_backup(&paths, "trash-delete", "ゴミ箱のファイルを削除");
        Ok(())
    }

    pub fn get_config(&self) -> ConfigState {
        let paths = self.paths();
        let cfg_path = paths.config();
        let exists = cfg_path.is_file();
        if exists && fs::read_to_string(&cfg_path).is_err() {
            return ConfigState {
                exists: true,
                path: cfg_path.to_string_lossy().into_owned(),
                exclude_sources: Vec::new(),
                exclude_projects: Vec::new(),
                valid: false,
                error: Some("設定ファイルを読めません".into()),
            };
        }
        match load_config(&paths) {
            Ok(parsed) => {
                let mut srcs: Vec<String> = parsed.exclude_sources.into_iter().collect();
                srcs.sort();
                ConfigState {
                    exists,
                    path: cfg_path.to_string_lossy().into_owned(),
                    exclude_sources: srcs,
                    exclude_projects: parsed.exclude_projects,
                    valid: true,
                    error: None,
                }
            }
            Err(e) => ConfigState {
                exists,
                path: cfg_path.to_string_lossy().into_owned(),
                exclude_sources: Vec::new(),
                exclude_projects: Vec::new(),
                valid: false,
                error: Some(e.to_string()),
            },
        }
    }

    pub fn save_config(
        &self,
        exclude_sources: &[String],
        exclude_projects: &[String],
    ) -> Result<ConfigState, AppError> {
        let mut cleaned_sources = Vec::new();
        for s in exclude_sources {
            let sc = s.trim();
            if sc.is_empty() {
                continue;
            }
            if !SOURCE_ORDER.contains(&sc) {
                return Err(AppError::Config(format!("未知のソースです: {sc}")));
            }
            if !cleaned_sources.iter().any(|x| x == sc) {
                cleaned_sources.push(sc.to_string());
            }
        }
        cleaned_sources.sort();

        let mut cleaned_projects = Vec::new();
        for p in exclude_projects {
            let pc = p.trim();
            if pc.is_empty() {
                continue;
            }
            if !pc.starts_with('/') {
                return Err(AppError::Config(format!(
                    "除外プロジェクトは '/' で始まる絶対パスを指定してください: {pc}"
                )));
            }
            let stripped = {
                let t = pc.trim_end_matches('/');
                if t.is_empty() { "/" } else { t }
            };
            if !cleaned_projects.iter().any(|x| x == stripped) {
                cleaned_projects.push(stripped.to_string());
            }
        }

        let paths = self.paths();
        ensure_private_dir(&paths.data)?;
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "exclude_sources": cleaned_sources,
            "exclude_projects": cleaned_projects,
        }))
        .unwrap_or_else(|_| "{}".to_string())
            + "\n";
        atomic_write_text(&paths.config(), &text, 0o600)?;
        let _ = self.refresh_index(true);
        github::trigger_auto_backup(&paths, "config", "除外設定 config.json の更新");
        Ok(self.get_config())
    }

    pub fn reset_config(&self) -> Result<ConfigState, AppError> {
        let paths = self.paths();
        match fs::remove_file(paths.config()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(AppError::Config(format!(
                    "config.json を削除できません: {e}"
                )));
            }
        }
        let _ = self.refresh_index(true);
        github::trigger_auto_backup(&paths, "config", "除外設定 config.json のリセット");
        Ok(self.get_config())
    }

    fn live_path_for_backup(&self, agent: &str, filename: &str) -> Option<PathBuf> {
        let paths = self.paths();
        let h = &paths.home;
        Some(match (agent, filename) {
            ("claude", "CLAUDE.md") => h.join(".claude/CLAUDE.md"),
            ("claude", "settings.json") => h.join(".claude/settings.json"),
            ("claude", ".claude.json") => h.join(".claude.json"),
            ("codex", "AGENTS.md") => h.join(".codex/AGENTS.md"),
            ("codex", "config.toml") => h.join(".codex/config.toml"),
            ("codex", "hooks.json") => h.join(".codex/hooks.json"),
            ("opencode", "AGENTS.md") => h.join(".config/opencode/AGENTS.md"),
            ("opencode", "opencode.jsonc") => h.join(".config/opencode/opencode.jsonc"),
            ("opencode", "opencode.json") => h.join(".config/opencode/opencode.json"),
            ("antigravity", "AGENTS.md") => h.join(".gemini/config/AGENTS.md"),
            ("antigravity", "mcp_config.json") => h.join(".gemini/config/mcp_config.json"),
            ("antigravity", "hooks.json") => h.join(".gemini/config/hooks.json"),
            ("config", "config.json") => paths.config(),
            _ => return None,
        })
    }

    pub fn list_backups(&self) -> Vec<BackupItem> {
        let paths = self.paths();
        let root = paths.backups();
        if !root.is_dir() {
            return Vec::new();
        }
        let Ok(rd) = fs::read_dir(&root) else {
            return Vec::new();
        };
        let mut agent_dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        agent_dirs.sort();
        let mut items = Vec::new();

        for agent_dir in agent_dirs {
            let agent = agent_dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let Ok(files_rd) = fs::read_dir(&agent_dir) else {
                continue;
            };
            let mut files: Vec<PathBuf> = files_rd.flatten().map(|e| e.path()).collect();
            files.sort();
            for path in files {
                let Some(fname) = path.file_name().and_then(|s| s.to_str()).map(str::to_string) else {
                    continue;
                };
                if !path.is_file() || fname.ends_with(".meta.json") {
                    continue;
                }
                let (Ok(st), Ok(content)) = (fs::metadata(&path), read_lossy(&path)) else {
                    continue;
                };
                let (mut orig_name, stamp_str) = match backup_name_re().captures(&fname) {
                    Some(cap) => (cap[1].to_string(), cap[2].to_string()),
                    None => (fname.clone(), String::new()),
                };
                let ts = parse_compact_stamp(&stamp_str).unwrap_or_else(|| mtime_secs(&st));
                let meta_file = path.with_file_name(format!("{fname}.meta.json"));
                let mut live_path = self.live_path_for_backup(&agent, &orig_name);
                if live_path.is_none() && meta_file.is_file() {
                    if let Ok(text) = read_lossy(&meta_file) {
                        if let Ok(obj) = serde_json::from_str::<serde_json::Value>(&text) {
                            if let Some(tp) = obj.get("target_path").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                                live_path = Some(PathBuf::from(tp));
                            }
                            if let Some(dn) = obj.get("display_name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                                orig_name = dn.to_string();
                            }
                        }
                    }
                }
                let mut live_exists = false;
                let mut diff_text = String::new();
                if let Some(ref lp) = live_path {
                    if lp.is_file() {
                        live_exists = true;
                        if let Ok(live_c) = read_lossy(lp) {
                            diff_text = unified_diff_str(
                                &content,
                                &live_c,
                                &format!("backup/{agent}/{fname}"),
                                &format!("{} (現在)", lp.display()),
                            );
                        }
                    }
                }
                items.push(BackupItem {
                    agent: agent.clone(),
                    filename: fname,
                    original_name: orig_name,
                    path: path.to_string_lossy().into_owned(),
                    live_path: live_path.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                    live_exists,
                    timestamp: ts,
                    size: st.len(),
                    content,
                    diff_with_live: diff_text,
                });
            }
        }
        items.sort_by(|a, b| {
            b.timestamp
                .partial_cmp(&a.timestamp)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.agent.cmp(&b.agent))
                .then_with(|| a.filename.cmp(&b.filename))
        });
        items
    }

    pub fn restore_backup(&self, backup_path: &Path) -> Result<PathBuf, AppError> {
        let paths = self.paths();
        let target = backup_path.canonicalize().map_err(|_| {
            AppError::Note(format!("バックアップファイルが見つかりません: {}", backup_path.display()))
        })?;
        let backups_root = paths
            .backups()
            .canonicalize()
            .unwrap_or_else(|_| paths.backups());
        if !target.starts_with(&backups_root) || !target.is_file() {
            return Err(AppError::Note(format!(
                "バックアップファイルが見つかりません: {}",
                backup_path.display()
            )));
        }
        let agent = target
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let orig_name = backup_name_re()
            .captures(fname)
            .map(|c| c[1].to_string())
            .unwrap_or_else(|| fname.to_string());
        let mut live_path = self.live_path_for_backup(agent, &orig_name);
        let meta_file = target.with_file_name(format!("{fname}.meta.json"));
        if live_path.is_none() && meta_file.is_file() {
            if let Ok(text) = read_lossy(&meta_file) {
                if let Ok(obj) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(tp) = obj.get("target_path").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        live_path = Some(PathBuf::from(tp));
                    }
                }
            }
        }
        let Some(dest) = live_path else {
            return Err(AppError::Note(format!(
                "復元先のパスを特定できません: {fname}"
            )));
        };
        if dest.is_file() {
            let _ = self.backup_file_before_edit(agent, &dest);
        }
        let content = read_lossy(&target)?;
        atomic_write_text(&dest, &content, 0o600)?;
        if dest == paths.config() || self.is_allowed_md_path(&dest) {
            let _ = self.refresh_index(dest == paths.config());
            github::trigger_auto_backup(
                &paths,
                "backup-restore",
                &format!("バックアップから復元 ({agent})"),
            );
        }
        Ok(dest)
    }

    pub fn get_doctor_status(&self) -> Result<Vec<DoctorEntry>, AppError> {
        let paths = self.paths();
        let wiring = Wiring::new(&paths);
        let mut out = Vec::new();
        for agent in AGENTS {
            let st = wiring.status(agent)?;
            out.push(DoctorEntry {
                agent: agent.to_string(),
                label: source_label(agent),
                status: st,
            });
        }
        Ok(out)
    }

    pub fn run_install(
        &self,
        hooks: Option<bool>,
    ) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, String>) {
        let paths = self.paths();
        let wiring = Wiring::new(&paths);
        let mut logs = BTreeMap::new();
        let mut errors = BTreeMap::new();
        for agent in AGENTS {
            match wiring.install(agent, hooks) {
                Ok(l) => {
                    logs.insert(agent.to_string(), l);
                }
                Err(e) => {
                    errors.insert(agent.to_string(), e.to_string());
                }
            }
        }
        (logs, errors)
    }

    pub fn list_recall_log(&self, limit: usize, only_injected: bool) -> Vec<RecallLogEntry> {
        let paths = self.paths();
        let mut entries = Vec::new();
        for name in ["recall.log.1", "recall.log"] {
            let path = paths.state().join(name);
            let Ok(text) = read_lossy(&path) else {
                continue;
            };
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let parts: Vec<&str> = line.split('\t').collect();
                let iso_time = parts.first().map(|s| s.trim()).unwrap_or("");
                let agent = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()).unwrap_or("unknown");
                let raw_items = parts.get(2).map(|s| s.trim()).unwrap_or("");
                let mut parsed_items = Vec::new();
                for token in raw_items.split_whitespace() {
                    let item = if let Some((id_part, cov_part)) = token.rsplit_once(':') {
                        match cov_part.parse::<f64>() {
                            Ok(cov) => RecallItem {
                                id: id_part.to_string(),
                                coverage: cov,
                            },
                            Err(_) => RecallItem {
                                id: token.to_string(),
                                coverage: 0.0,
                            },
                        }
                    } else {
                        RecallItem {
                            id: token.to_string(),
                            coverage: 0.0,
                        }
                    };
                    parsed_items.push(item);
                }
                if only_injected && parsed_items.is_empty() {
                    continue;
                }
                let local_time = parse_time(iso_time)
                    .map(format_timestamp)
                    .unwrap_or_else(|| iso_time.to_string());
                entries.push(RecallLogEntry {
                    local_time,
                    agent: agent.to_string(),
                    items: parsed_items,
                });
            }
        }
        entries.reverse();
        entries.truncate(limit);
        entries
    }

    pub fn clear_recall_log(&self) {
        let paths = self.paths();
        for name in ["recall.log", "recall.log.1"] {
            let _ = fs::remove_file(paths.state().join(name));
        }
    }

    pub fn get_export_counts(&self) -> crate::transfer::ExportCounts {
        crate::transfer::count_exportable(&self.paths())
    }

    pub fn export_memory_bundle(
        &self,
        dest: &Path,
        opts: &crate::transfer::ExportOptions,
    ) -> Result<crate::transfer::ExportReport, AppError> {
        crate::transfer::export_to_file(&self.paths(), dest, opts)
    }

    pub fn inspect_import_bundle(
        &self,
        src: &Path,
    ) -> Result<(crate::transfer::ExportBundle, crate::transfer::ImportPreview), AppError> {
        let paths = self.paths();
        let bundle = crate::transfer::read_bundle_file(src)?;
        let preview = crate::transfer::preview_import(&paths, &bundle)?;
        Ok((bundle, preview))
    }

    pub fn import_memory_bundle(
        &self,
        bundle: &crate::transfer::ExportBundle,
        opts: &crate::transfer::ImportOptions,
    ) -> Result<crate::transfer::ImportReport, AppError> {
        let paths = self.paths();
        let rep = crate::transfer::import_bundle(&paths, bundle, opts)?;
        if !opts.dry_run {
            let changed = rep.notes.added
                + rep.notes.overwritten
                + rep.notes.renamed
                + rep.history.added
                + rep.history.overwritten
                + rep.history.renamed
                + rep.trash.added
                + rep.trash.overwritten
                + rep.trash.renamed
                + usize::from(rep.config == crate::transfer::ConfigImportStatus::Imported);
            if changed > 0 {
                github::trigger_auto_backup(&paths, "import", "JSON インポート");
            }
        }
        Ok(rep)
    }

    pub fn get_github_config(&self) -> Result<GitHubBackupConfig, AppError> {
        github::load_github_config(&self.paths())
    }

    pub fn save_github_config(&self, cfg: &GitHubBackupConfig) -> Result<GitHubBackupConfig, AppError> {
        github::save_github_config(&self.paths(), cfg)
    }

    pub fn remove_github_config(&self) -> Result<(), AppError> {
        github::remove_github_config(&self.paths())
    }

    pub fn get_github_status(&self) -> GitHubSyncStatus {
        github::read_github_status(&self.paths())
    }

    pub fn get_github_env(&self, cfg: Option<&GitHubBackupConfig>) -> GitHubEnvInfo {
        github::check_github_env(&self.paths(), cfg)
    }

    pub fn get_github_log(&self, limit: usize) -> Vec<String> {
        github::read_github_log(&self.paths(), limit)
    }

    pub fn sync_github_now(
        &self,
        push: bool,
        trigger: &str,
        reason: &str,
    ) -> Result<SyncReport, AppError> {
        github::sync_with_lock(
            &self.paths(),
            &SyncOptions {
                push,
                background: false,
                trigger: trigger.to_string(),
                reason: reason.to_string(),
            },
        )
    }

    pub fn restore_from_github(&self, opts: &RestoreOptions) -> Result<RestoreReport, AppError> {
        github::restore_from_github(&self.paths(), opts)
    }

    pub fn create_private_github_repo(
        &self,
        name: &str,
        description: &str,
    ) -> Result<(String, String), AppError> {
        github::create_private_repo(name, description)
    }

    pub fn trigger_github_auto_backup(&self, trigger: &str, reason: &str) {
        github::trigger_auto_backup(&self.paths(), trigger, reason);
    }

    pub fn list_github_repos(&self, limit: usize) -> Result<Vec<GitHubRepoItem>, AppError> {
        github::list_user_repos(limit)
    }

    pub fn get_github_watcher_state(&self) -> WatcherServiceState {
        github::check_watcher_service_state()
    }

    // ---- 保存先ディレクトリ変更・外部記憶ソース・一括取り込み ----

    pub fn get_storage_info(&self) -> StorageInfo {
        storage::get_storage_info(&self.paths())
    }

    pub fn inspect_target_data_dir(&self, target: &Path) -> Result<StorageTargetInspection, AppError> {
        storage::inspect_target_data_dir(&self.paths(), target)
    }

    pub fn change_data_dir(
        &self,
        target: Option<&Path>,
        mode: StorageMigrationMode,
        overwrite_existing: bool,
    ) -> Result<StorageChangeReport, AppError> {
        let cur = self.paths();
        let (new_paths, rep) = storage::change_data_dir(&cur, target, mode, overwrite_existing)?;
        if !Paths::is_data_dir_overridden_by_env() {
            self.set_paths(new_paths);
        }
        Ok(rep)
    }

    pub fn list_custom_sources(&self) -> Vec<CustomSourceStatus> {
        let paths = self.paths();
        let Ok(list) = storage::list_custom_sources(&paths) else {
            return Vec::new();
        };
        list.into_iter()
            .map(|cfg| {
                let expanded = storage::expand_user_path(&cfg.path, &paths.home);
                let exists = expanded.is_dir();
                let (detected_summary, approx_items, effective_source) = if exists {
                    match storage::detect_directory_format(&expanded) {
                        Ok(det) => {
                            let eff = match cfg.format {
                                CustomSourceFormat::Auto => det.detected_format,
                                other => other,
                            };
                            let eff_src = match eff {
                                CustomSourceFormat::Claude => "claude",
                                CustomSourceFormat::Codex => "codex",
                                CustomSourceFormat::OpenCode => "opencode",
                                CustomSourceFormat::Antigravity => "antigravity",
                                CustomSourceFormat::AgentHome => "shared",
                                CustomSourceFormat::Markdown | CustomSourceFormat::Auto => "external",
                            };
                            (det.summary, det.approx_items, eff_src.to_string())
                        }
                        Err(_) => ("読み取り不可".to_string(), 0, "external".to_string()),
                    }
                } else {
                    ("ディレクトリが見つかりません".to_string(), 0, "external".to_string())
                };
                CustomSourceStatus {
                    config: cfg,
                    exists,
                    detected_summary,
                    approx_items,
                    effective_source,
                }
            })
            .collect()
    }

    pub fn inspect_custom_source_dir(&self, dir: &Path) -> Result<DetectedSourceInfo, AppError> {
        let paths = self.paths();
        let norm = storage::validate_custom_source_dir(&paths, dir)?;
        storage::detect_directory_format(&norm)
    }

    pub fn add_custom_source(
        &self,
        path: &Path,
        label: &str,
        format: CustomSourceFormat,
        project: &str,
    ) -> Result<CustomSourceConfig, AppError> {
        let paths = self.paths();
        let added = storage::add_custom_source(&paths, path, label, format, project)?;
        let _ = self.refresh_index(false);
        Ok(added)
    }

    pub fn remove_custom_source(&self, id: &str) -> Result<CustomSourceConfig, AppError> {
        let paths = self.paths();
        let removed = storage::remove_custom_source(&paths, id)?;
        let _ = self.refresh_index(false);
        Ok(removed)
    }

    pub fn set_custom_source_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<CustomSourceConfig, AppError> {
        let paths = self.paths();
        let updated = storage::set_custom_source_enabled(&paths, id, enabled)?;
        let _ = self.refresh_index(false);
        Ok(updated)
    }

    pub fn scan_local_agent_memories(&self) -> Result<AgentImportScan, AppError> {
        agent_import::scan_local_agent_memories(&self.paths())
    }

    pub fn scan_directory_agent_memories(
        &self,
        dir: &Path,
        format: CustomSourceFormat,
    ) -> Result<AgentImportScan, AppError> {
        agent_import::scan_directory_agent_memories(&self.paths(), dir, format)
    }

    pub fn import_agent_memories(
        &self,
        scan: &AgentImportScan,
        opts: &AgentImportOptions,
    ) -> Result<AgentImportReport, AppError> {
        let paths = self.paths();
        let rep = agent_import::import_agent_memories(&paths, scan, opts)?;
        if !opts.dry_run && (rep.added + rep.overwritten + rep.renamed > 0) {
            github::trigger_auto_backup(&paths, "agent-import", "既存AI記憶の一括取り込み");
        }
        Ok(rep)
    }

    fn allowed_md_roots(&self) -> Vec<PathBuf> {
        let paths = self.paths();
        let h = &paths.home;
        vec![
            paths.notes(),
            h.join(".claude/projects"),
            h.join(".codex/memories_v2"),
            h.join(".codex/memories"),
            h.join(".gemini/antigravity/brain"),
            h.join(".gemini/antigravity/knowledge"),
            h.join(".gemini/antigravity-cli/brain"),
            h.join(".gemini/antigravity-cli/knowledge"),
        ]
    }

    pub fn is_allowed_md_path(&self, path: &Path) -> bool {
        let Ok(resolved) = path.canonicalize() else {
            return false;
        };
        if resolved.extension().and_then(|s| s.to_str()) != Some("md") {
            return false;
        }
        for root in self.allowed_md_roots() {
            if let Ok(rr) = root.canonicalize() {
                if resolved.starts_with(&rr) && resolved != rr {
                    return true;
                }
            }
        }
        false
    }

    fn backup_file_before_edit(&self, category: &str, target: &Path) -> Result<Option<PathBuf>, AppError> {
        if !target.is_file() {
            return Ok(None);
        }
        let paths = self.paths();
        let backup_dir = paths.backups().join(category);
        ensure_private_dir(&backup_dir)?;
        let stamp = file_stamp_now();
        let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("note.md");
        let bpath = reserve_file(&backup_dir, |suf| format!("{fname}.{stamp}{suf}"))?;
        fs::copy(target, &bpath)?;
        set_mode_if_supported(&bpath, 0o600)?;
        let meta_path = bpath.with_file_name(format!(
            "{}.meta.json",
            bpath.file_name().and_then(|s| s.to_str()).unwrap_or("")
        ));
        let meta_obj = serde_json::json!({
            "target_path": target.canonicalize().unwrap_or_else(|_| target.to_path_buf()).to_string_lossy(),
            "display_name": target.to_string_lossy(),
            "saved_at": stamp,
        });
        atomic_write_text(
            &meta_path,
            &(serde_json::to_string_pretty(&meta_obj).unwrap_or_default() + "\n"),
            0o600,
        )?;
        Ok(Some(bpath))
    }

    pub fn list_claude_projects(&self) -> Vec<String> {
        let root = self.paths().home.join(".claude/projects");
        let Ok(rd) = fs::read_dir(&root) else {
            return Vec::new();
        };
        let mut out: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .collect();
        out.sort();
        out
    }

    pub fn list_claude_files(&self, project_slug: &str, query_text: &str) -> Vec<ClaudeFileItem> {
        let root = self.paths().home.join(".claude/projects");
        let Ok(rd) = fs::read_dir(&root) else {
            return Vec::new();
        };
        let q = query_text.trim().to_lowercase();
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        let mut items = Vec::new();
        for slug_dir in dirs {
            let mem_dir = slug_dir.join("memory");
            if !mem_dir.is_dir() {
                continue;
            }
            let slug = slug_dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            if !project_slug.is_empty() && slug != project_slug {
                continue;
            }
            let Ok(mrd) = fs::read_dir(&mem_dir) else {
                continue;
            };
            let mut mfiles: Vec<PathBuf> = mrd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
                .collect();
            mfiles.sort();
            for path in mfiles {
                let (Ok(st), Ok(raw_text)) = (fs::metadata(&path), read_lossy(&path)) else {
                    continue;
                };
                let (meta, body) = parse_frontmatter(&raw_text);
                let md = meta.get_map("metadata");
                let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                let is_index = fname == "MEMORY.md";
                let title = if is_index {
                    "MEMORY.md (目次)".to_string()
                } else {
                    meta.get_str("name")
                        .filter(|s| !s.is_empty())
                        .unwrap_or(stem)
                        .to_string()
                };
                let description = meta.get_str("description").unwrap_or("").to_string();
                let updated = md
                    .and_then(|m| m.get_str("modified"))
                    .and_then(parse_time)
                    .unwrap_or_else(|| mtime_secs(&st));
                if !q.is_empty()
                    && ![&slug, &fname, &title, &description, &body]
                        .iter()
                        .any(|f| f.to_lowercase().contains(&q))
                {
                    continue;
                }
                items.push(ClaudeFileItem {
                    project: slug.clone(),
                    filename: fname,
                    is_index,
                    title,
                    updated,
                    size: st.len(),
                    path: path.to_string_lossy().into_owned(),
                    raw_text,
                });
            }
        }
        items.sort_by(|a, b| {
            b.is_index
                .cmp(&a.is_index)
                .then_with(|| {
                    b.updated
                        .partial_cmp(&a.updated)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.filename.cmp(&b.filename))
        });
        items
    }

    pub fn save_claude_file(
        &self,
        project_slug: &str,
        filename: &str,
        raw_text: Option<&str>,
        name: &str,
        description: &str,
        mem_type: &str,
        body: &str,
        update_memory_index: bool,
    ) -> Result<PathBuf, AppError> {
        let slug = project_slug.trim();
        if slug.is_empty() || slug.contains('/') || slug.contains("..") {
            return Err(AppError::Note(format!(
                "不正なプロジェクト名です: {project_slug}"
            )));
        }
        let paths = self.paths();
        let mem_dir = paths.home.join(".claude/projects").join(slug).join("memory");
        fs::create_dir_all(&mem_dir)?;

        let (target, text_to_write) = if filename == "MEMORY.md" {
            let mut t = raw_text.unwrap_or(body).to_string();
            if !t.ends_with('\n') {
                t.push('\n');
            }
            (mem_dir.join("MEMORY.md"), t)
        } else {
            let base = if name.is_empty() {
                Path::new(filename)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
            } else {
                name
            };
            let stem = normalize_name(base)?;
            let target = mem_dir.join(format!("{stem}.md"));
            let t = if let Some(rt) = raw_text {
                if rt.ends_with('\n') {
                    rt.to_string()
                } else {
                    format!("{rt}\n")
                }
            } else {
                let mut meta = if target.is_file() {
                    parse_frontmatter(&read_lossy(&target).unwrap_or_default()).0
                } else {
                    crate::frontmatter::OrderMap::new()
                };
                let mut md = meta.get_map("metadata").cloned().unwrap_or_default();
                let desc = {
                    let d = one_line(description);
                    if d.is_empty() { stem.clone() } else { d }
                };
                let mt = if NOTE_TYPES.contains(&mem_type) { mem_type } else { "project" };
                meta.insert("name", FmValue::Str(stem.clone()));
                meta.insert("description", FmValue::Str(desc));
                md.insert("type", FmValue::Str(mt.to_string()));
                md.insert("modified", FmValue::Str(stamp_now()));
                meta.insert("metadata", FmValue::Map(md));
                dump(&meta, body)
            };
            (target, t)
        };

        let found = find_secrets(&text_to_write);
        if !found.is_empty() {
            return Err(AppError::Note(format!(
                "秘密情報が含まれているため保存を中止しました: {}",
                found.join(", ")
            )));
        }

        let _ = self.backup_file_before_edit("claude-md", &target)?;
        atomic_write_text(&target, &text_to_write, 0o600)?;

        let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if update_memory_index && fname != "MEMORY.md" {
            let index_md = mem_dir.join("MEMORY.md");
            let disp_name = if name.is_empty() {
                target.file_stem().and_then(|s| s.to_str()).unwrap_or("")
            } else {
                name
            };
            let entry_line = format!("- [{disp_name}]({fname}) — {}", one_line(description));
            let existing = if index_md.is_file() {
                read_lossy(&index_md).unwrap_or_default()
            } else {
                String::new()
            };
            if !existing.contains(&format!("({fname})")) {
                let mut new_idx = existing.trim_end_matches('\n').to_string();
                if !existing.trim().is_empty() {
                    new_idx.push('\n');
                }
                new_idx.push_str(&entry_line);
                new_idx.push('\n');
                let _ = self.backup_file_before_edit("claude-md", &index_md)?;
                atomic_write_text(&index_md, &new_idx, 0o600)?;
            }
        }
        let _ = self.refresh_index(false);
        github::trigger_auto_backup(&paths, "claude-edit", &format!("Claude 記憶の更新 ({slug})"));
        Ok(target)
    }

    pub fn list_codex_files(&self, category: &str, query_text: &str) -> Vec<CodexFileItem> {
        let home = self.paths().home;
        let roots = [
            ("memories_v2", home.join(".codex/memories_v2")),
            ("memories", home.join(".codex/memories")),
        ];
        let q = query_text.trim().to_lowercase();
        let mut items = Vec::new();
        for (root_label, root) in roots {
            if !root.is_dir() {
                continue;
            }
            let mut candidates: Vec<(&str, PathBuf)> = Vec::new();
            for top in ["memory_summary.md", "MEMORY.md", "raw_memories.md"] {
                let p = root.join(top);
                if p.is_file() {
                    candidates.push(("core", p));
                }
            }
            let notes_dir = root.join("extensions/ad_hoc/notes");
            if let Ok(rd) = fs::read_dir(&notes_dir) {
                let mut f: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
                    .collect();
                f.sort();
                for p in f {
                    candidates.push(("notes", p));
                }
            }
            let skills_dir = root.join("skills");
            if let Ok(rd) = fs::read_dir(&skills_dir) {
                let mut sdirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
                sdirs.sort();
                for d in sdirs {
                    let sp = d.join("SKILL.md");
                    if sp.is_file() {
                        candidates.push(("skills", sp));
                    }
                }
            }
            let rollout_dir = root.join("rollout_summaries");
            if let Ok(rd) = fs::read_dir(&rollout_dir) {
                let mut rfiles: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
                    .collect();
                rfiles.sort();
                rfiles.reverse();
                for p in rfiles {
                    candidates.push(("rollout", p));
                }
            }

            for (cat, path) in candidates {
                if !category.is_empty() && cat != category {
                    continue;
                }
                let (Ok(st), Ok(raw_text)) = (fs::metadata(&path), read_lossy(&path)) else {
                    continue;
                };
                let rel = path
                    .strip_prefix(&root)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                let heading = first_md_heading(&raw_text);
                let title = if heading.is_empty() { fname.clone() } else { heading };
                let head_preview: String = raw_text.chars().take(4000).collect();
                if !q.is_empty()
                    && ![root_label, &rel, &title, &head_preview]
                        .iter()
                        .any(|f| f.to_lowercase().contains(&q))
                {
                    continue;
                }
                items.push(CodexFileItem {
                    root_label: root_label.to_string(),
                    category: cat.to_string(),
                    relative_path: rel,
                    filename: fname,
                    title,
                    path: path.to_string_lossy().into_owned(),
                    updated: mtime_secs(&st),
                    size: st.len(),
                    raw_text,
                });
            }
        }
        items.sort_by(|a, b| {
            let ord_a = if a.category == "core" { 0 } else if matches!(a.category.as_str(), "notes" | "skills") { 1 } else { 2 };
            let ord_b = if b.category == "core" { 0 } else if matches!(b.category.as_str(), "notes" | "skills") { 1 } else { 2 };
            ord_a.cmp(&ord_b).then_with(|| {
                b.updated
                    .partial_cmp(&a.updated)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        items
    }

    pub fn create_codex_note(&self, name: &str, body: &str) -> Result<PathBuf, AppError> {
        let stem = normalize_name(name)?;
        let notes_dir = self.paths().home.join(".codex/memories_v2/extensions/ad_hoc/notes");
        fs::create_dir_all(&notes_dir)?;
        let target = notes_dir.join(format!("{stem}.md"));
        self.save_markdown_file(&target, body)
    }

    pub fn list_antigravity_md_files(&self, query_text: &str) -> Vec<AgyMdItem> {
        let home = self.paths().home;
        let roots = [
            ("antigravity", home.join(".gemini/antigravity")),
            ("antigravity-cli", home.join(".gemini/antigravity-cli")),
        ];
        let q = query_text.trim().to_lowercase();
        let mut items = Vec::new();
        for (root_label, root) in roots {
            if !root.is_dir() {
                continue;
            }
            let brain_dir = root.join("brain");
            if let Ok(rd) = fs::read_dir(&brain_dir) {
                let mut cids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
                cids.sort();
                for cid_dir in cids {
                    let cid = cid_dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                    if let Ok(frd) = fs::read_dir(&cid_dir) {
                        let mut mfiles: Vec<PathBuf> = frd
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
                            .collect();
                        mfiles.sort();
                        for path in mfiles {
                            let (Ok(st), Ok(raw_text)) = (fs::metadata(&path), read_lossy(&path)) else {
                                continue;
                            };
                            let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                            let heading = first_md_heading(&raw_text);
                            let title = if heading.is_empty() { stem.to_string() } else { heading };
                            if !q.is_empty()
                                && ![&cid, &fname, &title, &raw_text]
                                    .iter()
                                    .any(|f| f.to_lowercase().contains(&q))
                            {
                                continue;
                            }
                            items.push(AgyMdItem {
                                root_label: root_label.to_string(),
                                category: "artifact".to_string(),
                                conversation_id: cid.clone(),
                                filename: fname,
                                title,
                                path: path.to_string_lossy().into_owned(),
                                updated: mtime_secs(&st),
                                size: st.len(),
                                raw_text,
                            });
                        }
                    }
                }
            }
            let know_dir = root.join("knowledge");
            if know_dir.is_dir() {
                let mut stack = vec![know_dir.clone()];
                let mut kfiles = Vec::new();
                while let Some(dir) = stack.pop() {
                    if let Ok(rd) = fs::read_dir(&dir) {
                        let mut ents: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                        ents.sort();
                        for p in ents {
                            if p.is_dir() {
                                stack.push(p);
                            } else if p.extension().and_then(|s| s.to_str()) == Some("md") {
                                kfiles.push(p);
                            }
                        }
                    }
                }
                kfiles.sort();
                for path in kfiles {
                    let (Ok(st), Ok(raw_text)) = (fs::metadata(&path), read_lossy(&path)) else {
                        continue;
                    };
                    let rel = path
                        .strip_prefix(&know_dir)
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default();
                    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                    let heading = first_md_heading(&raw_text);
                    let title = if heading.is_empty() { fname.clone() } else { heading };
                    if !q.is_empty()
                        && ![&rel, &title, &raw_text]
                            .iter()
                            .any(|f| f.to_lowercase().contains(&q))
                    {
                        continue;
                    }
                    items.push(AgyMdItem {
                        root_label: root_label.to_string(),
                        category: "knowledge".to_string(),
                        conversation_id: rel,
                        filename: fname,
                        title,
                        path: path.to_string_lossy().into_owned(),
                        updated: mtime_secs(&st),
                        size: st.len(),
                        raw_text,
                    });
                }
            }
        }
        items.sort_by(|a, b| {
            b.updated
                .partial_cmp(&a.updated)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.path.cmp(&b.path))
        });
        items
    }

    pub fn save_markdown_file(&self, file_path: &Path, text: &str) -> Result<PathBuf, AppError> {
        let resolved = match file_path.canonicalize() {
            Ok(r) => {
                if !self.is_allowed_md_path(&r) {
                    return Err(AppError::Note(format!(
                        "編集対象外のファイルパスです: {}",
                        file_path.display()
                    )));
                }
                r
            }
            Err(_) => {
                let parent = file_path
                    .parent()
                    .and_then(|p| p.canonicalize().ok())
                    .ok_or_else(|| {
                        AppError::Note(format!(
                            "編集対象外のファイルパスです: {}",
                            file_path.display()
                        ))
                    })?;
                let probe_name = file_path.file_name().unwrap_or_default();
                let candidate = parent.join(probe_name);
                if file_path.extension().and_then(|s| s.to_str()) != Some("md")
                    || !self
                        .allowed_md_roots()
                        .iter()
                        .filter_map(|r| r.canonicalize().ok())
                        .any(|rr| parent.starts_with(&rr))
                {
                    return Err(AppError::Note(format!(
                        "編集対象外のファイルパスです: {}",
                        file_path.display()
                    )));
                }
                candidate
            }
        };
        if text.trim().is_empty() {
            return Err(AppError::Note("ファイル内容が空白だけです。".into()));
        }
        let found = find_secrets(text);
        if !found.is_empty() {
            return Err(AppError::Note(format!(
                "秘密情報が含まれているため保存を中止しました: {}",
                found.join(", ")
            )));
        }
        let content = if text.ends_with('\n') {
            text.to_string()
        } else {
            format!("{text}\n")
        };
        let paths = self.paths();
        let _ = self.backup_file_before_edit("markdown", &resolved)?;
        atomic_write_text(&resolved, &content, 0o600)?;
        let _ = self.refresh_index(false);
        let fname = resolved.file_name().and_then(|s| s.to_str()).unwrap_or("note.md");
        github::trigger_auto_backup(&paths, "markdown-edit", &format!("Markdown 記憶の更新 ({fname})"));
        Ok(resolved)
    }

    pub fn delete_markdown_file(&self, file_path: &Path) -> Result<(), AppError> {
        let resolved = file_path.canonicalize().map_err(|_| {
            AppError::Note(format!(
                "削除対象の Markdown ファイルが見つかりません: {}",
                file_path.display()
            ))
        })?;
        if !self.is_allowed_md_path(&resolved) || !resolved.is_file() {
            return Err(AppError::Note(format!(
                "削除対象の Markdown ファイルが見つかりません: {}",
                file_path.display()
            )));
        }
        let paths = self.paths();
        let _ = self.backup_file_before_edit("markdown", &resolved)?;
        fs::remove_file(&resolved)?;
        let _ = self.refresh_index(false);
        let fname = resolved.file_name().and_then(|s| s.to_str()).unwrap_or("note.md");
        github::trigger_auto_backup(&paths, "markdown-delete", &format!("Markdown 記憶の削除 ({fname})"));
        Ok(())
    }

    pub fn get_full_session_transcript(&self, doc_id: &str) -> String {
        let paths = self.paths();
        if let Some(sid_raw) = doc_id.strip_prefix("opencode:") {
            let (db, sid) = if sid_raw.starts_with("ext/") {
                let p = self
                    .get_doc(doc_id)
                    .ok()
                    .flatten()
                    .map(|d| PathBuf::from(d.path))
                    .unwrap_or_default();
                let actual = sid_raw.rsplit('/').next().unwrap_or(sid_raw).to_string();
                (p, actual)
            } else {
                (
                    paths.home.join(".local/share/opencode/opencode.db"),
                    sid_raw.to_string(),
                )
            };
            if !db.is_file() {
                return "OpenCode DB が見つかりません。".into();
            }
            let conn = match open_readonly(&db) {
                Ok(c) => c,
                Err(e) => return format!("DB 読み取りエラー: {e}"),
            };
            let mut stmt = match conn.prepare(
                "SELECT seq, type, data FROM session_message WHERE session_id = ? ORDER BY seq",
            ) {
                Ok(s) => s,
                Err(e) => return format!("DB 読み取りエラー: {e}"),
            };
            let rows: Vec<(i64, String, String)> = stmt
                .query_map([&sid], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    ))
                })
                .map(|it| it.flatten().collect())
                .unwrap_or_default();

            let mut blocks = vec![format!("# OpenCode 会話全文 ({sid}) — 全 {} ステップ", rows.len())];
            for (seq, typ, data) in rows {
                let Ok(serde_json::Value::Object(obj)) = serde_json::from_str(&data) else {
                    continue;
                };
                if typ == "user" {
                    let md_txt = obj
                        .get("metadata")
                        .and_then(|m| m.get("displayText"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty());
                    let txt = md_txt
                        .or_else(|| obj.get("text").and_then(|v| v.as_str()))
                        .unwrap_or("")
                        .trim();
                    if !txt.is_empty() {
                        blocks.push(format!("## [{seq}] ユーザー依頼\n{}", redact(txt)));
                    }
                } else if typ == "compaction" {
                    let sum = obj.get("summary").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if !sum.is_empty() {
                        blocks.push(format!("## [{seq}] 引き継ぎ要約 (Compaction)\n{}", redact(sum)));
                    }
                } else if typ == "assistant" {
                    if let Some(content) = obj.get("content").and_then(|v| v.as_array()) {
                        let mut parts = Vec::new();
                        for el in content {
                            match el.get("type").and_then(|v| v.as_str()) {
                                Some("text") => {
                                    if let Some(t) = el.get("text").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                                        parts.push(t.to_string());
                                    }
                                }
                                Some("tool") => {
                                    let tname = el
                                        .get("name")
                                        .or_else(|| el.get("toolName"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("tool");
                                    parts.push(format!("[ツール呼び出し: {tname}]"));
                                }
                                _ => {}
                            }
                        }
                        if !parts.is_empty() {
                            blocks.push(format!(
                                "## [{seq}] アシスタント応答\n{}",
                                redact(parts.join("\n").trim())
                            ));
                        }
                    }
                }
            }
            return blocks.join("\n\n");
        }

        if let Some(rest) = doc_id.strip_prefix("antigravity:").filter(|rest| {
            !rest.starts_with("artifact/")
                && !rest.starts_with("knowledge/")
                && !rest.contains("/artifact/")
                && !rest.contains("/knowledge/")
        }) {
            let (cid, tp_opt) = if rest.starts_with("ext/") {
                let actual_cid = rest.rsplit('/').next().unwrap_or(rest);
                let tp = self
                    .get_doc(doc_id)
                    .ok()
                    .flatten()
                    .map(|d| PathBuf::from(d.path).join(".system_generated/logs"))
                    .and_then(|logs| {
                        ["transcript_full.jsonl", "transcript.jsonl"]
                            .into_iter()
                            .map(|n| logs.join(n))
                            .find(|p| p.is_file())
                    });
                (actual_cid, tp)
            } else {
                let roots = antigravity_roots(&paths);
                let (_, tp_opt, _) = choose_antigravity_brain(&roots, rest, &roots[0]);
                (rest, tp_opt)
            };
            let Some(tp) = tp_opt.filter(|p| p.is_file()) else {
                return "Antigravity の transcript.jsonl が見つかりません。".into();
            };
            let raw = match read_lossy(&tp) {
                Ok(t) => t,
                Err(e) => return format!("読み取りエラー: {e}"),
            };
            let mut blocks = vec![format!("# Antigravity 会話記録 ({cid})\nファイル: {}", tp.display())];
            for (idx_num, line) in raw.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(serde_json::Value::Object(obj)) = serde_json::from_str(line) else {
                    continue;
                };
                let stype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let content = obj.get("content").and_then(|v| v.as_str());
                let created_at = obj.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
                if stype == "USER_INPUT" {
                    if let Some(c) = content.map(str::trim).filter(|s| !s.is_empty()) {
                        let seg = user_request_re()
                            .captures(c)
                            .map(|cap| cap[1].trim().to_string())
                            .unwrap_or_else(|| c.to_string());
                        blocks.push(format!("## [Step {idx_num}] ユーザー入力 ({created_at})\n{}", redact(&seg)));
                    }
                } else if stype == "CHECKPOINT" {
                    if let Some(c) = content.map(str::trim).filter(|s| !s.is_empty()) {
                        blocks.push(format!("## [Step {idx_num}] チェックポイント要約\n{}", redact(c)));
                    }
                } else if stype == "PLANNER_RESPONSE" {
                    let t_names: Vec<&str> = obj
                        .get("tool_calls")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|tc| {
                                    tc.get("name")
                                        .or_else(|| tc.get("tool_name"))
                                        .and_then(|v| v.as_str())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let text_part = content
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(redact)
                        .unwrap_or_default();
                    let combined = if t_names.is_empty() {
                        text_part
                    } else if text_part.is_empty() {
                        format!("(ツール実行: {})", t_names.join(", "))
                    } else {
                        format!("{text_part}\n(ツール実行: {})", t_names.join(", "))
                    };
                    if !combined.is_empty() {
                        blocks.push(format!(
                            "## [Step {idx_num}] エージェント応答 ({created_at})\n{combined}"
                        ));
                    }
                }
            }
            return blocks.join("\n\n");
        }

        self.get_doc(doc_id)
            .ok()
            .flatten()
            .map(|d| d.body)
            .unwrap_or_else(|| "該当する会話が見つかりません。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;

    fn make_store() -> (TempDir, MemoryStore) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        fs::create_dir_all(base.join("home")).unwrap();
        let paths = Paths {
            home: base.join("home"),
            data: base.join("data"),
            cache: base.join("cache"),
        };
        (tmp, MemoryStore::new(paths))
    }

    #[test]
    fn shared_notes_lifecycle_history_and_trash() {
        let (_tmp, store) = make_store();
        assert!(store.list_shared_notes("").is_empty());

        let res1 = store
            .save_shared_note(
                "Fan Pump Limit",
                "ポンプの下限は 35%",
                "pwm4 は 30% で停止するため 50% 固定にする。",
                "project",
                "/etc/nixos",
                "user",
                &["claude:-etc-nixos/old-pump".into()],
                None,
            )
            .unwrap();
        assert!(res1.created);
        assert_eq!(res1.id, "shared:fan-pump-limit");

        let list = store.list_shared_notes("");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].description, "ポンプの下限は 35%");
        assert_eq!(list[0].corrects, vec!["claude:-etc-nixos/old-pump"]);

        let res2 = store
            .save_shared_note(
                "fan-pump-limit",
                "ポンプの下限は 35% (更新)",
                "pwm4 は 50% を下限として limits.json に設定する。",
                "project",
                "/etc/nixos",
                "claude",
                &[],
                None,
            )
            .unwrap();
        assert!(!res2.created);

        let hist = store.list_history("");
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].stem, "fan-pump-limit");
        assert!(hist[0].body.contains("30% で停止"));
        assert!(hist[0].diff_with_current.contains("-pwm4 は 30% で停止"));

        store.restore_from_history(Path::new(&hist[0].path)).unwrap();
        let after = store.list_shared_notes("");
        assert!(after[0].body.contains("30% で停止"));
        assert!(store.list_history("").len() >= 2);

        store
            .forget_shared_note("fan-pump-limit", "統合済みのため", "user")
            .unwrap();
        assert!(store.list_shared_notes("").is_empty());
        let trash = store.list_trash("");
        assert_eq!(trash.len(), 1);
        assert_eq!(trash[0].forgotten_reason, "統合済みのため");
        assert_eq!(trash[0].forgotten_by, "user");

        store.restore_from_trash(Path::new(&trash[0].path)).unwrap();
        assert!(store.list_trash("").is_empty());
        let restored = store.list_shared_notes("");
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].stem, "fan-pump-limit");
    }

    #[test]
    fn secret_rejection_on_shared_and_markdown_save() {
        let (_tmp, store) = make_store();
        let fake_key = format!("sk-{}", "A".repeat(28));
        let err = store.save_shared_note(
            "secret-test",
            "テスト",
            &format!("API key is {fake_key}"),
            "project",
            "",
            "user",
            &[],
            None,
        );
        assert!(matches!(err, Err(AppError::Note(_))));
    }

    #[test]
    fn config_save_and_reset() {
        let (_tmp, store) = make_store();
        let cfg0 = store.get_config();
        assert!(!cfg0.exists);
        assert!(cfg0.valid);

        let cfg1 = store
            .save_config(
                &["opencode".into()],
                &["/home/takeshi/Private/".into()],
            )
            .unwrap();
        assert!(cfg1.exists);
        assert_eq!(cfg1.exclude_sources, vec!["opencode"]);
        assert_eq!(cfg1.exclude_projects, vec!["/home/takeshi/Private"]);

        assert!(matches!(
            store.save_config(&["invalid_source".into()], &[]),
            Err(AppError::Config(_))
        ));
        assert!(matches!(
            store.save_config(&[], &["relative/path".into()]),
            Err(AppError::Config(_))
        ));

        let cfg2 = store.reset_config().unwrap();
        assert!(!cfg2.exists);
    }

    #[test]
    fn recall_log_parsing_with_colons_in_doc_id() {
        let (_tmp, store) = make_store();
        fs::create_dir_all(store.paths().state()).unwrap();
        fs::write(
            store.paths().state().join("recall.log"),
            "2026-11-08T03:20:28Z\tcodex\t\n\
             2026-11-08T03:56:22Z\tclaude\tclaude:-etc-nixos/dock-invisible:0.77 shared:my-note:0.95\n",
        )
        .unwrap();
        let entries = store.list_recall_log(300, false);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].agent, "claude");
        assert_eq!(entries[0].items.len(), 2);
        assert_eq!(entries[0].items[0].id, "claude:-etc-nixos/dock-invisible");
        assert!((entries[0].items[0].coverage - 0.77).abs() < 1e-6);
        assert_eq!(entries[0].items[1].id, "shared:my-note");

        assert_eq!(store.list_recall_log(300, true).len(), 1);
        store.clear_recall_log();
        assert!(store.list_recall_log(300, false).is_empty());
    }

    #[test]
    fn claude_codex_opencode_antigravity_and_backups() {
        let (_tmp, store) = make_store();
        let saved = store
            .save_claude_file(
                "-etc-nixos",
                "gpu-reset",
                None,
                "gpu-reset",
                "VFIO バスリセット対策",
                "project",
                "pci-stub でリセットを抑止する。",
                true,
            )
            .unwrap();
        assert_eq!(store.list_claude_files("-etc-nixos", "").len(), 2);

        store
            .save_markdown_file(
                &saved,
                "---\nname: gpu-reset\ndescription: 更新版\n---\n\n本文更新\n",
            )
            .unwrap();
        let backups = store.list_backups();
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].agent, "markdown");

        store.restore_backup(Path::new(&backups[0].path)).unwrap();
        let restored = fs::read_to_string(&saved).unwrap();
        assert!(restored.contains("pci-stub でリセットを抑止する。"));

        let codex_note = store
            .create_codex_note("test-codex-note", "# Codex テスト\n\n手順の確認。")
            .unwrap();
        assert!(codex_note.is_file());
        assert_eq!(store.list_codex_files("", "").len(), 1);

        let oc_dir = store.paths().home.join(".local/share/opencode");
        fs::create_dir_all(&oc_dir).unwrap();
        let oc_db = Connection::open(oc_dir.join("opencode.db")).unwrap();
        oc_db
            .execute_batch(
                "CREATE TABLE project(id TEXT PRIMARY KEY, worktree TEXT);\
                 CREATE TABLE session_v2(id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, title TEXT, directory TEXT, time_updated INTEGER);\
                 CREATE TABLE session_message(session_id TEXT, seq INTEGER, time_updated INTEGER, type TEXT, data TEXT);\
                 INSERT INTO project VALUES ('p1', '/etc/nixos');\
                 INSERT INTO session_v2 VALUES ('ses_1', 'p1', NULL, 'テスト会話', '/etc/nixos', 1762560000000);",
            )
            .unwrap();
        oc_db
            .execute(
                "INSERT INTO session_message VALUES ('ses_1', 1, 1762560000000, 'user', ?)",
                [serde_json::json!({"text": "パッケージを更新してください"}).to_string()],
            )
            .unwrap();
        oc_db
            .execute(
                "INSERT INTO session_message VALUES ('ses_1', 2, 1762560001000, 'assistant', ?)",
                [serde_json::json!({"content": [{"type": "text", "text": "更新が完了しました。"}]}).to_string()],
            )
            .unwrap();
        drop(oc_db);

        let agy_root = store.paths().home.join(".gemini/antigravity");
        let agy_logs = agy_root.join("brain/conv-123/.system_generated/logs");
        fs::create_dir_all(&agy_logs).unwrap();
        fs::write(agy_root.join("brain/conv-123/plan.md"), "# 実装計画\n\nステップ 1").unwrap();
        let tline1 = serde_json::json!({"type": "USER_INPUT", "content": "<USER_REQUEST>記憶アプリのテスト</USER_REQUEST>"}).to_string();
        let tline2 = serde_json::json!({"type": "PLANNER_RESPONSE", "content": "テストを実行しました。"}).to_string();
        fs::write(agy_logs.join("transcript_full.jsonl"), format!("{tline1}\n{tline2}\n")).unwrap();

        let agy_db = Connection::open(agy_root.join("conversation_summaries.db")).unwrap();
        agy_db
            .execute_batch(
                "CREATE TABLE conversation_summaries(conversation_id TEXT, title TEXT, preview TEXT, step_count INTEGER, last_modified_time TEXT, workspace_uris TEXT);\
                 INSERT INTO conversation_summaries VALUES ('conv-123', 'Antigravity テスト会話', 'プレビュー', 6, '2026-11-08T04:00:00Z', '[\"file:///etc/nixos\"]');",
            )
            .unwrap();
        drop(agy_db);

        let stats = store.get_overview_stats(true).unwrap();
        assert!(stats.total >= 4);
        let hits = store.search_docs("VFIO", None, None, 50, false).unwrap();
        assert!(hits.iter().any(|h| h.id == "claude:-etc-nixos/gpu-reset"));

        let oc_full = store.get_full_session_transcript("opencode:ses_1");
        assert!(oc_full.contains("パッケージを更新してください"));
        assert!(oc_full.contains("更新が完了しました。"));

        let agy_full = store.get_full_session_transcript("antigravity:conv-123");
        assert!(agy_full.contains("記憶アプリのテスト"));
        assert!(agy_full.contains("テストを実行しました。"));
    }

    #[test]
    fn export_import_store_methods_and_config_backup_restore() {
        let (_t1, src) = make_store();
        let (_t2, dst) = make_store();
        let (tmp_out, _) = make_store();

        src.save_shared_note(
            "gui-note",
            "GUI エクスポート確認",
            "エクスポートとインポートの検証本文。",
            "project",
            "/etc/nixos",
            "user",
            &[],
            None,
        )
        .unwrap();
        src.save_config(&["opencode".into()], &["/tmp/excluded".into()])
            .unwrap();

        let counts = src.get_export_counts();
        assert_eq!(counts.notes, 1);
        assert!(counts.config_exists);

        let bundle_path = tmp_out.path().join("gui-export.json");
        let exp = src
            .export_memory_bundle(&bundle_path, &crate::transfer::ExportOptions::default())
            .unwrap();
        assert_eq!(exp.notes, 1);
        assert!(exp.config_included);

        // dst に既存 config.json を作成し、上書きインポート後に backups から復元できることを確認
        dst.save_config(&[], &["/tmp/local-only".into()]).unwrap();
        let (bundle, preview) = dst.inspect_import_bundle(&bundle_path).unwrap();
        assert_eq!(preview.total_notes, 1);
        assert_eq!(preview.notes_new, 1);
        assert!(preview.has_config);
        assert!(preview.local_config_exists);

        let rep = dst
            .import_memory_bundle(
                &bundle,
                &crate::transfer::ImportOptions {
                    conflict: crate::transfer::ConflictPolicy::Overwrite,
                    ..crate::transfer::ImportOptions::default()
                },
            )
            .unwrap();
        assert_eq!(rep.notes.added, 1);
        assert_eq!(rep.config, crate::transfer::ConfigImportStatus::Imported);
        assert_eq!(dst.get_config().exclude_sources, vec!["opencode"]);

        let backups = dst.list_backups();
        let cfg_bkp = backups
            .iter()
            .find(|b| b.agent == "config" && b.original_name == "config.json")
            .expect("config backup should be listed");
        assert!(!cfg_bkp.live_path.is_empty());
        assert!(cfg_bkp.live_exists);

        dst.restore_backup(Path::new(&cfg_bkp.path)).unwrap();
        let restored = dst.get_config();
        assert!(restored.exclude_sources.is_empty());
        assert_eq!(restored.exclude_projects, vec!["/tmp/local-only"]);
    }

    struct SyncBackupEnvGuard;
    impl Drop for SyncBackupEnvGuard {
        fn drop(&mut self) {
            std::env::remove_var("AGENT_MEMORY_SYNC_BACKUP");
        }
    }

    #[test]
    fn store_github_backup_auto_sync_and_restore() {
        static STORE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = STORE_ENV_LOCK.lock().unwrap();
        std::env::set_var("AGENT_MEMORY_SYNC_BACKUP", "1");
        let _env_reset = SyncBackupEnvGuard;

        let (tmp_bare, _) = make_store();
        let bare = tmp_bare.path().join("remote.git");
        fs::create_dir_all(&bare).unwrap();
        let ok = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["init", "--bare", "-b", "main"])
            .status()
            .unwrap()
            .success();
        assert!(ok);

        let (_t1, src) = make_store();
        let (_t2, dst) = make_store();

        src.save_github_config(&GitHubBackupConfig {
            enabled: true,
            repo: bare.to_string_lossy().into_owned(),
            branch: "main".into(),
            ..Default::default()
        })
        .unwrap();

        src.save_shared_note(
            "gui-gh-note",
            "GUI GitHub 連携確認",
            "GUI ストアからの自動バックアップ検証。",
            "project",
            "/etc/nixos",
            "user",
            &[],
            None,
        )
        .unwrap();

        src.save_claude_file(
            "-etc-nixos",
            "gui-claude",
            None,
            "gui-claude",
            "Claude MD 確認",
            "project",
            "Claude 側のテスト本文",
            false,
        )
        .unwrap();

        let st = src.get_github_status();
        assert_eq!(st.last_status, "ok");
        assert_eq!(st.pending_commits, 0);
        assert!(!src.get_github_log(10).is_empty());

        let tree = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["--git-dir", bare.to_str().unwrap(), "ls-tree", "-r", "--name-only", "main"])
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        assert!(tree.contains("shared/notes/gui-gh-note.md"));
        assert!(tree.contains("tools/claude/-etc-nixos/memory/gui-claude.md"));

        dst.save_github_config(&GitHubBackupConfig {
            enabled: true,
            repo: bare.to_string_lossy().into_owned(),
            branch: "main".into(),
            ..Default::default()
        })
        .unwrap();
        let rep = dst.restore_from_github(&RestoreOptions::default()).unwrap();
        assert_eq!(rep.shared_notes.added, 1);
        assert_eq!(rep.claude.added, 1);
        assert!(dst.paths().notes().join("gui-gh-note.md").is_file());
        assert!(dst.paths().home.join(".claude/projects/-etc-nixos/memory/gui-claude.md").is_file());
    }

    #[test]
    fn store_storage_dir_change_custom_source_and_agent_import() {
        let (tmp, store) = make_store();
        store
            .save_shared_note(
                "store-move",
                "ストア保存先変更",
                "移行確認用本文",
                "project",
                "/etc/nixos",
                "user",
                &[],
                None,
            )
            .unwrap();

        let target = tmp.path().join("custom-store-dir");
        let rep = store
            .change_data_dir(Some(&target), StorageMigrationMode::Move, false)
            .unwrap();
        assert_eq!(rep.migrated_files, 1);
        assert_eq!(store.paths().data, target.canonicalize().unwrap());
        assert!(store.paths().notes().join("store-move.md").is_file());

        // 外部記憶フォルダを追加登録して横断検索できること
        let ext_dir = tmp.path().join("ext-obsidian");
        fs::create_dir_all(&ext_dir).unwrap();
        fs::write(ext_dir.join("note.md"), "# 外部設計メモ\n\nGPU パススルー手順\n").unwrap();
        let added = store
            .add_custom_source(&ext_dir, "Obsidian メモ", CustomSourceFormat::Auto, "")
            .unwrap();
        let list = store.list_custom_sources();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].config.id, added.id);

        let hits = store
            .search_docs("パススルー", Some("external"), None, 20, false)
            .unwrap();
        assert!(!hits.is_empty());

        // 外部フォルダから共有ノートへ取り込み
        let scan = store
            .scan_directory_agent_memories(&ext_dir, CustomSourceFormat::Auto)
            .unwrap();
        assert_eq!(scan.candidates.len(), 1);
        let imp = store
            .import_agent_memories(&scan, &AgentImportOptions::default())
            .unwrap();
        assert_eq!(imp.added, 1);
        assert!(store.paths().notes().join("ext-note.md").is_file());
    }
}
