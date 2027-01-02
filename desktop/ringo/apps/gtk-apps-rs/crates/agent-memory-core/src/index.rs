//! SQLite FTS5 trigram 検索索引の作成・更新・検索 (`agent_memory/index.py` 互換)。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, types::ToSql, Connection};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::adapters::{collect_source_units, project_key, Doc, Unit, SOURCE_ORDER};
use crate::paths::{ensure_private_dir, AppError, Paths};
use crate::{query, scrub};

pub const SCHEMA_VERSION: i32 = 2;
pub const MAX_DOC_CHARS: usize = 200_000;
pub const LONG_TERM_LEN: usize = 3;
pub const CANDIDATE_LIMIT: usize = 400;
pub const BARE_BODY_TERM_WEIGHT: f64 = 0.8;
pub const EMPTY_DB_BUSY_MS: i32 = 10_000;
pub const BUSY_MS: i32 = 300;
pub const SNIPPET_RADIUS: usize = 50;
pub const SNIPPET_WIDTH: usize = 160;

const SQLITE_CORRUPT: i32 = 11;
const SQLITE_NOTADB: i32 = 26;

const SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS units(\
      key TEXT PRIMARY KEY,\
      source TEXT NOT NULL,\
      fingerprint TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS docs(\
      rowid INTEGER PRIMARY KEY,\
      id TEXT UNIQUE NOT NULL,\
      unit_key TEXT NOT NULL,\
      source TEXT NOT NULL,\
      kind TEXT NOT NULL,\
      title TEXT NOT NULL,\
      description TEXT NOT NULL,\
      body TEXT NOT NULL,\
      project TEXT NOT NULL,\
      project_key TEXT NOT NULL,\
      updated REAL NOT NULL,\
      path TEXT NOT NULL,\
      meta TEXT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS docs_unit ON docs(unit_key)",
    "CREATE TABLE IF NOT EXISTS corrections(\
      target TEXT NOT NULL,\
      by_id TEXT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS corrections_target ON corrections(target)",
    "CREATE TABLE IF NOT EXISTS meta(\
      key TEXT PRIMARY KEY,\
      value TEXT NOT NULL)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS docs_fts USING fts5(\
      title, description, body,\
      content='docs', content_rowid='rowid', tokenize='trigram')",
    "CREATE TRIGGER IF NOT EXISTS docs_ai AFTER INSERT ON docs BEGIN \
      INSERT INTO docs_fts(rowid, title, description, body) \
      VALUES (new.rowid, new.title, new.description, new.body); END",
    "CREATE TRIGGER IF NOT EXISTS docs_ad AFTER DELETE ON docs BEGIN \
      INSERT INTO docs_fts(docs_fts, rowid, title, description, body) \
      VALUES ('delete', old.rowid, old.title, old.description, old.body); END",
];

fn kind_weight(kind: &str) -> f64 {
    match kind {
        "note" => 1.3,
        "memory" => 1.2,
        "summary" => 1.0,
        "session" => 0.9,
        _ => 1.0,
    }
}

#[derive(Debug, Clone)]
pub struct ExclusionConfig {
    pub exclude_sources: HashSet<String>,
    pub exclude_projects: Vec<String>,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hit {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub project: String,
    pub updated: f64,
    pub path: String,
    pub snippet: String,
    pub score: f64,
    pub coverage: f64,
    pub corrected_by: Vec<String>,
    pub meta: serde_json::Value,
    pub long_match: bool,
    pub matched_terms: Vec<String>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct StoredDoc {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub body: String,
    pub project: String,
    pub updated: f64,
    pub path: String,
    pub meta: serde_json::Value,
    pub corrected_by: Vec<String>,
    pub corrects: Vec<String>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct RefreshResult {
    pub changed: usize,
    pub removed: usize,
    pub unavailable: Vec<String>,
    pub skipped: bool,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct IndexStats {
    pub total: usize,
    pub by_source: BTreeMap<String, usize>,
    pub by_kind: BTreeMap<String, usize>,
    pub index_path: String,
}

pub fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub fn parse_meta(raw: &str) -> serde_json::Value {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(v @ serde_json::Value::Object(_)) => v,
        _ => serde_json::Value::Object(serde_json::Map::new()),
    }
}

fn make_snippet(body: &str, terms: &[query::Term]) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body_lower = trimmed.to_lowercase();
    let mut sorted_terms: Vec<&query::Term> = terms.iter().collect();
    sorted_terms.sort_by(|a, b| {
        b.weight
            .partial_cmp(&a.weight)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut start_char = 0usize;
    for t in sorted_terms {
        if let Some(byte_pos) = body_lower.find(&t.text.to_lowercase()) {
            start_char = body_lower[..byte_pos].chars().count();
            break;
        }
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let head = start_char.saturating_sub(SNIPPET_RADIUS);
    let tail = (head + SNIPPET_WIDTH).min(chars.len());
    let slice: String = chars[head..tail].iter().collect();
    let collapsed = slice.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = collapsed.trim().to_string();
    if head > 0 {
        out = format!("…{out}");
    }
    if tail < chars.len() {
        out.push('…');
    }
    out
}

pub fn load_config(paths: &Paths) -> Result<ExclusionConfig, AppError> {
    let cfg_path = paths.config();
    let raw: serde_json::Value = match fs::read_to_string(&cfg_path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            AppError::Config(format!(
                "設定ファイルの JSON が壊れています ({}): {e}",
                cfg_path.display()
            ))
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            serde_json::Value::Object(serde_json::Map::new())
        }
        Err(e) => {
            return Err(AppError::Config(format!(
                "設定ファイルを読めません ({}): {e}",
                cfg_path.display()
            )));
        }
    };

    let Some(obj) = raw.as_object() else {
        return Err(AppError::Config(format!(
            "設定ファイルのトップレベルはオブジェクトである必要があります ({})",
            cfg_path.display()
        )));
    };

    let mut sources_list = Vec::new();
    if let Some(sr) = obj.get("exclude_sources") {
        let Some(arr) = sr.as_array() else {
            return Err(AppError::Config(format!(
                "exclude_sources は文字列の配列である必要があります ({})",
                cfg_path.display()
            )));
        };
        for v in arr {
            let Some(s) = v.as_str() else {
                return Err(AppError::Config(format!(
                    "exclude_sources は文字列の配列である必要があります ({})",
                    cfg_path.display()
                )));
            };
            if !SOURCE_ORDER.contains(&s) {
                return Err(AppError::Config(format!(
                    "exclude_sources に未知のソースがあります ({}): {s}",
                    cfg_path.display()
                )));
            }
            sources_list.push(s.to_string());
        }
    }

    let mut cleaned_projects = Vec::new();
    if let Some(pr) = obj.get("exclude_projects") {
        let Some(arr) = pr.as_array() else {
            return Err(AppError::Config(format!(
                "exclude_projects は文字列の配列である必要があります ({})",
                cfg_path.display()
            )));
        };
        for v in arr {
            let Some(p) = v.as_str() else {
                return Err(AppError::Config(format!(
                    "exclude_projects は文字列の配列である必要があります ({})",
                    cfg_path.display()
                )));
            };
            if !p.starts_with('/') {
                return Err(AppError::Config(format!(
                    "exclude_projects は '/' で始まる絶対パスである必要があります ({}): {p}",
                    cfg_path.display()
                )));
            }
            let stripped = p.trim_end_matches('/');
            if !stripped.is_empty() {
                cleaned_projects.push(stripped.to_string());
            }
        }
    }

    let mut sorted_proj = cleaned_projects.clone();
    sorted_proj.sort();
    let mut sorted_src = sources_list.clone();
    sorted_src.sort();
    let mut custom_summary: Vec<(&str, &str, &str, &str, &str)> = Vec::new();
    let storage_settings = crate::storage::load_storage_settings_lossy(paths);
    for cs in &storage_settings.custom_sources {
        if cs.enabled {
            custom_summary.push((
                cs.id.as_str(),
                cs.path.as_str(),
                cs.format.as_str(),
                cs.project.as_str(),
                cs.label.as_str(),
            ));
        }
    }
    custom_summary.sort();
    let summary = serde_json::json!({
        "exclude_projects": sorted_proj,
        "exclude_sources": sorted_src,
        "custom_sources": custom_summary,
    })
    .to_string();
    let mut hasher = Sha1::new();
    hasher.update(summary.as_bytes());
    let digest = format!("{:x}", hasher.finalize());

    Ok(ExclusionConfig {
        exclude_sources: sources_list.into_iter().collect(),
        exclude_projects: cleaned_projects,
        digest,
    })
}

fn is_project_excluded(project: &str, exclude_projects: &[String]) -> bool {
    if project.is_empty() || exclude_projects.is_empty() {
        return false;
    }
    for x in exclude_projects {
        if project.starts_with('/') {
            if project == x || project.starts_with(&format!("{x}/")) {
                return true;
            }
        } else {
            let kx = project_key(x);
            if !kx.is_empty() && (project == kx || project.starts_with(&format!("{kx}-"))) {
                return true;
            }
        }
    }
    false
}

fn is_corrupt_err(err: &rusqlite::Error) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(ffi, _) => {
            let low = ffi.extended_code & 0xFF;
            low == SQLITE_CORRUPT || low == SQLITE_NOTADB
        }
        _ => false,
    }
}

pub struct Index {
    paths: Paths,
    conn: Connection,
}

impl Index {
    pub fn open(paths: &Paths) -> Result<Self, AppError> {
        ensure_private_dir(&paths.cache)?;
        let db_path = paths.index_db();
        let conn = match open_or_init(&db_path) {
            Ok(c) => c,
            Err(OpenErr::SchemaMismatch) => {
                remove_db_files(&db_path);
                open_or_init(&db_path).map_err(map_open_err)?
            }
            Err(OpenErr::Sqlite(e)) if is_corrupt_err(&e) => {
                remove_db_files(&db_path);
                open_or_init(&db_path).map_err(map_open_err)?
            }
            Err(e) => return Err(map_open_err(e)),
        };
        Ok(Self {
            paths: paths.clone(),
            conn,
        })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    fn read_known_units(&self) -> Result<HashMap<String, (String, String)>, rusqlite::Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT key, fingerprint, source FROM units")?;
        let mut out = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows.flatten() {
            out.insert(row.0, (row.1, row.2));
        }
        Ok(out)
    }

    fn is_config_changed(&self, digest: &str) -> bool {
        let row: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'config'", [], |r| {
                r.get(0)
            })
            .ok();
        row.as_deref() != Some(digest)
    }

    pub fn refresh(&self, force: bool, build_if_empty: bool) -> Result<RefreshResult, AppError> {
        let cfg = load_config(&self.paths)?;
        let unit_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM units", [], |r| r.get(0))
            .unwrap_or(0);
        let empty = unit_count == 0;
        if !build_if_empty && empty {
            return Ok(RefreshResult {
                skipped: true,
                ..Default::default()
            });
        }

        let mut units: BTreeMap<String, Unit> = BTreeMap::new();
        let mut unavailable: HashSet<String> = HashSet::new();
        for source in SOURCE_ORDER {
            if cfg.exclude_sources.contains(source) {
                continue;
            }
            match collect_source_units(source, &self.paths) {
                Ok(list) => {
                    for u in list {
                        units.insert(u.key.clone(), u);
                    }
                }
                Err(_) => {
                    unavailable.insert(source.to_string());
                }
            }
        }

        let eff_force = force || self.is_config_changed(&cfg.digest);
        let known = self
            .read_known_units()
            .map_err(|e| AppError::Io(e.to_string()))?;
        let changed_count = units
            .iter()
            .filter(|(k, u)| eff_force || known.get(*k).map(|(fp, _)| fp.as_str()) != Some(&u.fingerprint))
            .count();
        let removed_count = known
            .iter()
            .filter(|(k, (_, src))| !units.contains_key(*k) && !unavailable.contains(src))
            .count();

        if changed_count == 0 && removed_count == 0 {
            let mut unavail_vec: Vec<String> = unavailable.into_iter().collect();
            unavail_vec.sort();
            return Ok(RefreshResult {
                unavailable: unavail_vec,
                ..Default::default()
            });
        }

        let busy_ms = if empty { EMPTY_DB_BUSY_MS } else { BUSY_MS };
        let _ = self
            .conn
            .execute_batch(&format!("PRAGMA busy_timeout={busy_ms}"));
        if self.conn.execute_batch("BEGIN IMMEDIATE").is_err() {
            let _ = self.conn.execute_batch("PRAGMA busy_timeout=0");
            let mut unavail_vec: Vec<String> = unavailable.into_iter().collect();
            unavail_vec.sort();
            return Ok(RefreshResult {
                changed: changed_count,
                removed: removed_count,
                unavailable: unavail_vec,
                skipped: true,
                failed: Vec::new(),
            });
        }

        let tx_res = (|| -> Result<RefreshResult, AppError> {
            let eff_force = force || self.is_config_changed(&cfg.digest);
            let known = self
                .read_known_units()
                .map_err(|e| AppError::Io(e.to_string()))?;
            let changed: Vec<&Unit> = units
                .iter()
                .filter_map(|(k, u)| {
                    if eff_force || known.get(k).map(|(fp, _)| fp.as_str()) != Some(&u.fingerprint) {
                        Some(u)
                    } else {
                        None
                    }
                })
                .collect();
            let removed: Vec<String> = known
                .iter()
                .filter_map(|(k, (_, src))| {
                    if !units.contains_key(k) && !unavailable.contains(src) {
                        Some(k.clone())
                    } else {
                        None
                    }
                })
                .collect();

            for key in &removed {
                self.drop_unit_docs(key)?;
            }

            let mut failed = Vec::new();
            for unit in &changed {
                let Ok(docs) = unit.load() else {
                    failed.push(unit.key.clone());
                    continue;
                };
                self.conn
                    .execute_batch("SAVEPOINT unit")
                    .map_err(|e| AppError::Io(e.to_string()))?;
                let unit_res = (|| -> Result<(), AppError> {
                    self.drop_unit_docs(&unit.key)?;
                    for doc in &docs {
                        if is_project_excluded(&doc.project, &cfg.exclude_projects) {
                            continue;
                        }
                        self.insert_doc(&unit.key, doc)?;
                    }
                    self.conn
                        .execute(
                            "INSERT INTO units(key, source, fingerprint) VALUES (?, ?, ?) \
                             ON CONFLICT(key) DO UPDATE SET \
                             fingerprint=excluded.fingerprint, source=excluded.source",
                            params![&unit.key, &unit.source, &unit.fingerprint],
                        )
                        .map_err(|e| AppError::Io(e.to_string()))?;
                    Ok(())
                })();
                match unit_res {
                    Ok(()) => {
                        let _ = self.conn.execute_batch("RELEASE SAVEPOINT unit");
                    }
                    Err(_) => {
                        let _ = self.conn.execute_batch("ROLLBACK TO SAVEPOINT unit; RELEASE SAVEPOINT unit");
                        failed.push(unit.key.clone());
                    }
                }
            }

            if unavailable.is_empty() && failed.is_empty() {
                self.conn
                    .execute(
                        "INSERT INTO meta(key, value) VALUES ('config', ?) \
                         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                        params![&cfg.digest],
                    )
                    .map_err(|e| AppError::Io(e.to_string()))?;
            }
            self.conn
                .execute_batch("COMMIT")
                .map_err(|e| AppError::Io(e.to_string()))?;

            let mut unavail_vec: Vec<String> = unavailable.into_iter().collect();
            unavail_vec.sort();
            Ok(RefreshResult {
                changed: changed.len(),
                removed: removed.len(),
                unavailable: unavail_vec,
                skipped: false,
                failed,
            })
        })();

        if tx_res.is_err() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
        let _ = self.conn.execute_batch("PRAGMA busy_timeout=0");
        tx_res
    }

    fn drop_unit_docs(&self, unit_key: &str) -> Result<(), AppError> {
        self.conn
            .execute(
                "DELETE FROM corrections WHERE by_id IN (SELECT id FROM docs WHERE unit_key = ?)",
                [unit_key],
            )
            .map_err(|e| AppError::Io(e.to_string()))?;
        self.conn
            .execute("DELETE FROM docs WHERE unit_key = ?", [unit_key])
            .map_err(|e| AppError::Io(e.to_string()))?;
        self.conn
            .execute("DELETE FROM units WHERE key = ?", [unit_key])
            .map_err(|e| AppError::Io(e.to_string()))?;
        Ok(())
    }

    fn insert_doc(&self, unit_key: &str, doc: &Doc) -> Result<(), AppError> {
        let title = scrub::redact(&doc.title);
        let description = scrub::redact(&doc.description);
        let red_body = scrub::redact(&doc.body);
        let body: String = red_body.chars().take(MAX_DOC_CHARS).collect();
        let project = scrub::redact(&doc.project);
        let proj_key = project_key(&project);
        let meta_json = serde_json::to_string(&doc.meta).unwrap_or_else(|_| "{}".to_string());

        self.conn
            .execute(
                "INSERT OR IGNORE INTO docs(id, unit_key, source, kind, title, description, \
                 body, project, project_key, updated, path, meta) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    &doc.id,
                    unit_key,
                    &doc.source,
                    &doc.kind,
                    title,
                    description,
                    body,
                    project,
                    proj_key,
                    doc.updated,
                    &doc.path,
                    meta_json,
                ],
            )
            .map_err(|e| AppError::Io(e.to_string()))?;

        if let Some(arr) = doc.meta.get("corrects").and_then(|v| v.as_array()) {
            for target in arr.iter().filter_map(|v| v.as_str()) {
                self.conn
                    .execute(
                        "INSERT INTO corrections(target, by_id) VALUES (?, ?)",
                        params![target, &doc.id],
                    )
                    .map_err(|e| AppError::Io(e.to_string()))?;
            }
        }
        Ok(())
    }

    pub fn corrections_for(&self, doc_id: &str) -> Vec<String> {
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT by_id FROM corrections WHERE target = ?")
        else {
            return Vec::new();
        };
        stmt.query_map([doc_id], |r| r.get(0))
            .map(|it| it.flatten().collect())
            .unwrap_or_default()
    }

    pub fn search(
        &self,
        query_text: &str,
        limit: usize,
        sources: Option<&[&str]>,
        exclude_sources: &[&str],
        project_keys: &[String],
    ) -> Vec<Hit> {
        let terms = query::tokenize(query_text);
        if terms.is_empty() {
            return Vec::new();
        }
        let wanted: Option<HashSet<&str>> = sources.map(|s| s.iter().copied().collect());
        let excluded: HashSet<&str> = exclude_sources.iter().copied().collect();
        let boost_keys: HashSet<String> = project_keys
            .iter()
            .filter(|k| !k.is_empty())
            .map(|k| project_key(k))
            .collect();

        let long_terms: Vec<&query::Term> = terms
            .iter()
            .filter(|t| t.text.chars().count() >= LONG_TERM_LEN)
            .collect();
        let short_terms: Vec<&query::Term> = terms
            .iter()
            .filter(|t| t.text.chars().count() < LONG_TERM_LEN)
            .collect();

        let mut candidates: HashMap<i64, f64> = HashMap::new();
        if !long_terms.is_empty() {
            let match_expr = long_terms
                .iter()
                .map(|t| format!("\"{}\"", t.text.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" OR ");
            if let Ok(mut stmt) = self.conn.prepare(
                "SELECT rowid, -bm25(docs_fts, 10.0, 5.0, 1.0) FROM docs_fts \
                 WHERE docs_fts MATCH ? ORDER BY bm25(docs_fts, 10.0, 5.0, 1.0) LIMIT ?",
            ) {
                if let Ok(rows) = stmt.query_map(params![match_expr, CANDIDATE_LIMIT as i64], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
                }) {
                    for (rowid, base) in rows.flatten() {
                        candidates.insert(rowid, base);
                    }
                }
            }
        }

        for t in short_terms {
            let pattern = format!("%{}%", escape_like(&t.text));
            if let Ok(mut stmt) = self.conn.prepare(
                "SELECT rowid FROM docs WHERE title LIKE ? ESCAPE '\\' \
                 OR description LIKE ? ESCAPE '\\' OR body LIKE ? ESCAPE '\\' LIMIT ?",
            ) {
                if let Ok(rows) = stmt.query_map(
                    params![&pattern, &pattern, &pattern, CANDIDATE_LIMIT as i64],
                    |r| r.get::<_, i64>(0),
                ) {
                    for rowid in rows.flatten() {
                        candidates.entry(rowid).or_insert(0.0);
                    }
                }
            }
        }

        if candidates.is_empty() {
            return Vec::new();
        }

        let total_weight: f64 = terms.iter().map(|t| t.weight).sum::<f64>().max(1e-9);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        struct Scored {
            score: f64,
            coverage: f64,
            long_match: bool,
            matched_terms: Vec<String>,
            doc_id: String,
            source: String,
            kind: String,
            title: String,
            description: String,
            project: String,
            updated: f64,
            path: String,
            body: String,
            meta_json: String,
        }

        let mut scored = Vec::new();
        let Ok(mut doc_stmt) = self.conn.prepare(
            "SELECT id, source, kind, title, description, body, project, project_key, \
             updated, path, meta FROM docs WHERE rowid = ?",
        ) else {
            return Vec::new();
        };

        for (rowid, base) in candidates {
            let Ok(row) = doc_stmt.query_row([rowid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, f64>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                ))
            }) else {
                continue;
            };
            let (doc_id, source, kind, title, description, body, project, pkey, updated, path, meta_json) =
                row;
            if let Some(ref w) = wanted {
                if !w.contains(source.as_str()) {
                    continue;
                }
            }
            if excluded.contains(source.as_str()) {
                continue;
            }

            let t_lower = title.to_lowercase();
            let d_lower = description.to_lowercase();
            let b_lower = body.to_lowercase();

            let mut matched = 0.0;
            let mut short_bonus = 0.0;
            let mut long_match = false;
            let mut matched_terms = Vec::new();
            for term in &terms {
                let needle = term.text.to_lowercase();
                let in_head = t_lower.contains(&needle) || d_lower.contains(&needle);
                let in_body = b_lower.contains(&needle);
                if !(in_head || in_body) {
                    continue;
                }
                matched += term.weight;
                matched_terms.push(term.text.clone());
                if term.text.chars().count() < LONG_TERM_LEN {
                    short_bonus += term.weight;
                } else if in_head || term.weight >= BARE_BODY_TERM_WEIGHT {
                    long_match = true;
                }
            }
            if matched <= 0.0 {
                continue;
            }

            let coverage = matched / total_weight;
            let age_days = ((now - updated) / 86400.0).max(0.0);
            let corr_exists: bool = self
                .conn
                .query_row("SELECT 1 FROM corrections WHERE target = ?", [&doc_id], |_| Ok(true))
                .unwrap_or(false);
            let proj_boost = if boost_keys.contains(&pkey) { 1.5 } else { 1.0 };
            let corr_factor = if corr_exists { 0.7 } else { 1.0 };
            let score = (base + short_bonus)
                * coverage.powi(2)
                * kind_weight(&kind)
                * proj_boost
                * (1.0 + 0.25 * (-age_days / 60.0).exp())
                * corr_factor;
            if score <= 0.0 {
                continue;
            }
            scored.push(Scored {
                score,
                coverage,
                long_match,
                matched_terms,
                doc_id,
                source,
                kind,
                title,
                description,
                project,
                updated,
                path,
                body,
                meta_json,
            });
        }

        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        scored
            .into_iter()
            .take(limit)
            .map(|s| {
                let corrected_by = self.corrections_for(&s.doc_id);
                Hit {
                    id: s.doc_id,
                    source: s.source,
                    kind: s.kind,
                    title: s.title,
                    description: s.description,
                    project: s.project,
                    updated: s.updated,
                    path: s.path,
                    snippet: make_snippet(&s.body, &terms),
                    score: s.score,
                    coverage: s.coverage,
                    corrected_by,
                    meta: parse_meta(&s.meta_json),
                    long_match: s.long_match,
                    matched_terms: s.matched_terms,
                }
            })
            .collect()
    }

    pub fn get(&self, doc_id: &str) -> Option<StoredDoc> {
        let row = self
            .conn
            .query_row(
                "SELECT id, source, kind, title, description, body, project, updated, path, meta \
                 FROM docs WHERE id = ?",
                [doc_id],
                |r| {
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
                },
            )
            .ok()?;
        let meta = parse_meta(&row.9);
        let corrects = match meta.get("corrects") {
            Some(serde_json::Value::Array(arr)) => arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            Some(serde_json::Value::String(s)) if !s.is_empty() => vec![s.clone()],
            _ => Vec::new(),
        };
        Some(StoredDoc {
            id: row.0,
            source: row.1,
            kind: row.2,
            title: row.3,
            description: row.4,
            body: row.5,
            project: row.6,
            updated: row.7,
            path: row.8,
            meta,
            corrected_by: self.corrections_for(doc_id),
            corrects,
        })
    }

    pub fn recent(&self, limit: usize, sources: Option<&[&str]>) -> Vec<Hit> {
        let mut sql = String::from(
            "SELECT id, source, kind, title, description, body, project, updated, path, meta FROM docs",
        );
        let mut param_vals: Vec<Box<dyn ToSql>> = Vec::new();
        if let Some(srcs) = sources {
            if !srcs.is_empty() {
                let ph = vec!["?"; srcs.len()].join(",");
                sql.push_str(&format!(" WHERE source IN ({ph})"));
                for s in srcs {
                    param_vals.push(Box::new((*s).to_string()));
                }
            }
        }
        sql.push_str(" ORDER BY updated DESC, id LIMIT ?");
        param_vals.push(Box::new(limit as i64));

        let Ok(mut stmt) = self.conn.prepare(&sql) else {
            return Vec::new();
        };
        let refs: Vec<&dyn ToSql> = param_vals.iter().map(|b| b.as_ref()).collect();
        let Ok(rows) = stmt.query_map(refs.as_slice(), |r| {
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
        }) else {
            return Vec::new();
        };

        let mut hits = Vec::new();
        for (doc_id, source, kind, title, description, body, project, updated, path, meta_json) in
            rows.flatten()
        {
            let text: String = if !description.is_empty() {
                description.chars().take(SNIPPET_WIDTH).collect()
            } else {
                body.trim().chars().take(SNIPPET_WIDTH).collect()
            };
            let corrected_by = self.corrections_for(&doc_id);
            hits.push(Hit {
                id: doc_id,
                source,
                kind,
                title,
                description,
                project,
                updated,
                path,
                snippet: text,
                score: 0.0,
                coverage: 0.0,
                corrected_by,
                meta: parse_meta(&meta_json),
                long_match: false,
                matched_terms: Vec::new(),
            });
        }
        hits
    }

    pub fn stats(&self) -> IndexStats {
        let mut by_source = BTreeMap::new();
        if let Ok(mut stmt) = self
            .conn
            .prepare("SELECT source, COUNT(*) FROM docs GROUP BY source")
        {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?))
            }) {
                for (src, cnt) in rows.flatten() {
                    by_source.insert(src, cnt);
                }
            }
        }
        let mut by_kind = BTreeMap::new();
        if let Ok(mut stmt) = self
            .conn
            .prepare("SELECT kind, COUNT(*) FROM docs GROUP BY kind")
        {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?))
            }) {
                for (k, cnt) in rows.flatten() {
                    by_kind.insert(k, cnt);
                }
            }
        }
        let total: usize = self
            .conn
            .query_row("SELECT COUNT(*) FROM docs", [], |r| r.get(0))
            .unwrap_or(0);
        IndexStats {
            total,
            by_source,
            by_kind,
            index_path: self.paths.index_db().to_string_lossy().into_owned(),
        }
    }

    pub fn doc_freq(&self, terms: &[String]) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for term in terms {
            if counts.contains_key(term) || term.is_empty() {
                continue;
            }
            let cnt: usize = if term.chars().count() >= LONG_TERM_LEN {
                let expr = format!("\"{}\"", term.replace('"', "\"\""));
                self.conn
                    .query_row(
                        "SELECT COUNT(*) FROM docs_fts WHERE docs_fts MATCH ?",
                        [expr],
                        |r| r.get::<_, i64>(0),
                    )
                    .map(|n| n.max(0) as usize)
                    .unwrap_or(0)
            } else {
                let pat = format!("%{}%", escape_like(term));
                self.conn
                    .query_row(
                        "SELECT COUNT(*) FROM docs WHERE title LIKE ? ESCAPE '\\' \
                         OR description LIKE ? ESCAPE '\\' OR body LIKE ? ESCAPE '\\'",
                        [&pat, &pat, &pat],
                        |r| r.get::<_, i64>(0),
                    )
                    .map(|n| n.max(0) as usize)
                    .unwrap_or(0)
            };
            counts.insert(term.clone(), cnt);
        }
        counts
    }
}

enum OpenErr {
    SchemaMismatch,
    Sqlite(rusqlite::Error),
    Io(String),
}

fn map_open_err(e: OpenErr) -> AppError {
    match e {
        OpenErr::SchemaMismatch => AppError::Io("index.sqlite schema version mismatch".into()),
        OpenErr::Sqlite(s) => AppError::Io(s.to_string()),
        OpenErr::Io(s) => AppError::Io(s),
    }
}

fn db_files(db: &Path) -> [PathBuf; 3] {
    let base = db.to_string_lossy();
    [
        db.to_path_buf(),
        PathBuf::from(format!("{base}-wal")),
        PathBuf::from(format!("{base}-shm")),
    ]
}

fn remove_db_files(db: &Path) {
    for p in db_files(db) {
        let _ = fs::remove_file(p);
    }
}

fn open_or_init(db_path: &Path) -> Result<Connection, OpenErr> {
    let conn = Connection::open(db_path).map_err(OpenErr::Sqlite)?;
    conn.execute_batch(&format!("PRAGMA busy_timeout={EMPTY_DB_BUSY_MS}"))
        .map_err(OpenErr::Sqlite)?;
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap_or_default();
    if !mode.eq_ignore_ascii_case("wal") {
        let _: Result<String, _> = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0));
    }

    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |r| r.get(0),
        )
        .map_err(OpenErr::Sqlite)?;
    if tables > 0 {
        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(OpenErr::Sqlite)?;
        if version != SCHEMA_VERSION {
            return Err(OpenErr::SchemaMismatch);
        }
    } else {
        conn.execute_batch("BEGIN IMMEDIATE").map_err(OpenErr::Sqlite)?;
        let res = (|| -> Result<(), OpenErr> {
            let tables2: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
                    [],
                    |r| r.get(0),
                )
                .map_err(OpenErr::Sqlite)?;
            if tables2 > 0 {
                let version: i32 = conn
                    .query_row("PRAGMA user_version", [], |r| r.get(0))
                    .map_err(OpenErr::Sqlite)?;
                conn.execute_batch("COMMIT").map_err(OpenErr::Sqlite)?;
                if version != SCHEMA_VERSION {
                    return Err(OpenErr::SchemaMismatch);
                }
            } else {
                for stmt in SCHEMA_STATEMENTS {
                    conn.execute_batch(stmt).map_err(OpenErr::Sqlite)?;
                }
                conn.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION}"))
                    .map_err(OpenErr::Sqlite)?;
                conn.execute_batch("COMMIT").map_err(OpenErr::Sqlite)?;
            }
            Ok(())
        })();
        if res.is_err() {
            let _ = conn.execute_batch("ROLLBACK");
            return res.map(|_| conn);
        }
        fs::set_permissions(db_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| OpenErr::Io(e.to_string()))?;
    }
    let _ = conn.execute_batch("PRAGMA busy_timeout=0");
    Ok(conn)
}
