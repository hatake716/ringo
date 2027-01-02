//! 既存 AI エージェント記憶および外部ディレクトリのスキャンと共有ノートへの一括取り込み。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::adapters::{
    collect_source_units, collect_units_from_external_dir, read_lossy, shared_units, Doc,
    SOURCE_ORDER,
};
use crate::frontmatter::parse as parse_frontmatter;
use crate::index::Index;
use crate::notes::{
    normalize_name, one_line, save_note, MAX_BODY, MAX_DESCRIPTION, MAX_NAME_BYTES,
    MAX_NAME_CHARS, TYPES,
};
use crate::paths::{AppError, Paths};
use crate::scrub::{find_secrets, redact};
use crate::storage::{detect_directory_format, CustomSourceFormat};
use crate::transfer::ConflictPolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImportSecretPolicy {
    #[default]
    Redact,
    Skip,
}

impl ImportSecretPolicy {
    pub fn parse_str(raw: &str) -> Result<Self, AppError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "redact" => Ok(Self::Redact),
            "skip" => Ok(Self::Skip),
            other => Err(AppError::Note(format!(
                "未知の秘密情報ポリシーです: '{other}' (redact / skip を指定してください)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Redact => "redact",
            Self::Skip => "skip",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateConflictStatus {
    New,
    Unchanged,
    Conflict,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentImportCandidate {
    pub doc_id: String,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub body: String,
    pub project: String,
    pub note_type: String,
    pub suggested_stem: String,
    pub body_chars: usize,
    pub updated: f64,
    pub path: String,
    pub has_secrets: bool,
    pub existing_status: CandidateConflictStatus,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentImportScan {
    pub origin_label: String,
    pub origin_dir: Option<String>,
    pub detected_format: Option<CustomSourceFormat>,
    pub is_shared_archive: bool,
    pub candidates: Vec<AgentImportCandidate>,
    pub by_source: BTreeMap<String, usize>,
    pub by_kind: BTreeMap<String, usize>,
    pub skipped_errors: usize,
}

#[derive(Debug, Clone)]
pub struct AgentImportOptions {
    pub sources: Vec<String>,
    pub kinds: Vec<String>,
    pub selected_doc_ids: Option<HashSet<String>>,
    pub conflict: ConflictPolicy,
    pub secret_policy: ImportSecretPolicy,
    pub dry_run: bool,
    pub reindex: bool,
}

impl Default for AgentImportOptions {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            kinds: vec!["memory".to_string(), "summary".to_string()],
            selected_doc_ids: None,
            conflict: ConflictPolicy::Skip,
            secret_policy: ImportSecretPolicy::Redact,
            dry_run: false,
            reindex: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentImportReport {
    pub dry_run: bool,
    pub added: usize,
    pub overwritten: usize,
    pub renamed: usize,
    pub unchanged: usize,
    pub skipped_conflict: usize,
    pub skipped_secret: usize,
    pub skipped_empty: usize,
    pub redacted: usize,
    pub failed: Vec<String>,
    pub renamed_notes: Vec<(String, String)>,
    pub indexed_total: Option<usize>,
}

fn short_sha1(text: &str, n: usize) -> String {
    let mut h = Sha1::new();
    h.update(text.as_bytes());
    let hex = format!("{:x}", h.finalize());
    hex.chars().take(n).collect()
}

fn truncate_chars_and_bytes(s: &str, max_chars: usize, max_bytes: usize) -> String {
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

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn make_suffixed_stem(base_stem: &str, suffix: &str) -> Result<String, AppError> {
    let avail_chars = MAX_NAME_CHARS.saturating_sub(suffix.chars().count());
    let avail_bytes = MAX_NAME_BYTES.saturating_sub(suffix.len());
    let head = truncate_chars_and_bytes(base_stem, avail_chars, avail_bytes);
    normalize_name(&format!("{head}{suffix}"))
}

fn find_free_import_stem(notes_dir: &Path, base_stem: &str) -> Result<String, AppError> {
    for idx in 0..1000 {
        let suffix = if idx == 0 {
            "-imported".to_string()
        } else {
            format!("-imported-{}", idx + 1)
        };
        let cand = make_suffixed_stem(base_stem, &suffix)?;
        if !notes_dir.join(format!("{cand}.md")).exists() {
            return Ok(cand);
        }
    }
    Err(AppError::Note(format!(
        "別名保存用の空きファイル名が見つかりません: {base_stem}"
    )))
}

fn build_base_stem(doc: &Doc, is_shared_archive: bool) -> String {
    if is_shared_archive || doc.source == "shared" {
        let raw = doc.id.strip_prefix("shared:").unwrap_or(&doc.id);
        if let Ok(s) = normalize_name(raw) {
            return s;
        }
    }

    let raw_candidate = match doc.source.as_str() {
        "claude" => {
            let leaf = doc.id.rsplit('/').next().unwrap_or(&doc.title);
            format!("claude-{leaf}")
        }
        "codex" => {
            if doc.id.contains("summary/") || doc.id.contains("handbook/") {
                let tail = if !doc.title.trim().is_empty() {
                    doc.title.as_str()
                } else {
                    doc.id.rsplit('/').next().unwrap_or("summary")
                };
                format!("codex-{tail}")
            } else {
                let leaf = doc.id.rsplit('/').next().unwrap_or(&doc.title);
                format!("codex-{leaf}")
            }
        }
        "opencode" => {
            let tail = if !doc.title.trim().is_empty() {
                doc.title.as_str()
            } else {
                doc.id.rsplit('/').next().unwrap_or("session")
            };
            format!("opencode-{tail}")
        }
        "antigravity" => {
            if doc.id.contains("artifact/") {
                let mut parts = doc.id.rsplit('/');
                let fname = parts.next().unwrap_or("artifact");
                let cid = parts.next().unwrap_or("");
                let cid_head: String = cid.chars().take(8).collect();
                if cid_head.is_empty() {
                    format!("agy-{fname}")
                } else {
                    format!("agy-{cid_head}-{fname}")
                }
            } else {
                let tail = if !doc.title.trim().is_empty() {
                    doc.title.as_str()
                } else {
                    doc.id.rsplit('/').next().unwrap_or("agy")
                };
                format!("agy-{tail}")
            }
        }
        "external" => {
            let file_stem = Path::new(&doc.path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            let tail = if !file_stem.is_empty() {
                file_stem
            } else if !doc.title.trim().is_empty() {
                doc.title.as_str()
            } else {
                doc.id.rsplit('/').next().unwrap_or("external")
            };
            format!("ext-{tail}")
        }
        _ => doc.title.clone(),
    };

    normalize_name(&raw_candidate)
        .unwrap_or_else(|_| format!("{}-{}", doc.source, short_sha1(&doc.id, 8)))
}

fn candidate_has_secrets(doc: &Doc) -> bool {
    !find_secrets(&doc.title).is_empty()
        || !find_secrets(&doc.description).is_empty()
        || !find_secrets(&doc.body).is_empty()
        || !find_secrets(&doc.project).is_empty()
}

fn prepare_fields(
    cand: &AgentImportCandidate,
    do_redact: bool,
) -> Option<(String, String, String, String)> {
    let mut stem = cand.suggested_stem.clone();
    let mut desc_raw = if cand.description.trim().is_empty() {
        cand.title.clone()
    } else {
        cand.description.clone()
    };
    if desc_raw.trim().is_empty() {
        desc_raw = stem.clone();
    }
    let mut body_raw = cand.body.trim().to_string();
    if body_raw.is_empty() {
        body_raw = desc_raw.clone();
    }
    let mut proj_raw = cand.project.clone();

    if do_redact {
        stem = redact(&stem);
        desc_raw = redact(&desc_raw);
        body_raw = redact(&body_raw);
        proj_raw = redact(&proj_raw);
    }

    let stem_norm = normalize_name(&stem).ok()?;
    let desc_one = one_line(&desc_raw);
    let desc = truncate_chars(&desc_one, MAX_DESCRIPTION);
    if desc.trim().is_empty() {
        return None;
    }

    let body = if body_raw.chars().count() > MAX_BODY {
        let suffix = "\n\n…（長文のため先頭のみ取り込み）";
        let keep = MAX_BODY.saturating_sub(suffix.chars().count());
        format!("{}{suffix}", truncate_chars(&body_raw, keep))
    } else {
        body_raw
    };
    if body.trim().is_empty() {
        return None;
    }

    let proj = truncate_chars(&one_line(&proj_raw), 240);
    Some((stem_norm, desc, body, proj))
}

fn classify_existing(
    paths: &Paths,
    cand: &AgentImportCandidate,
) -> CandidateConflictStatus {
    let Some((stem, desc, body, _)) = prepare_fields(cand, true) else {
        return CandidateConflictStatus::New;
    };
    let target = paths.notes().join(format!("{stem}.md"));
    if !target.is_file() {
        return CandidateConflictStatus::New;
    }
    let Ok(raw) = read_lossy(&target) else {
        return CandidateConflictStatus::Conflict;
    };
    let (meta, ex_body) = parse_frontmatter(&raw);
    let ex_desc = meta.get_str("description").unwrap_or("");
    if ex_desc.trim() == desc.trim() && ex_body.trim() == body.trim() {
        CandidateConflictStatus::Unchanged
    } else {
        CandidateConflictStatus::Conflict
    }
}

fn build_scan_from_units(
    paths: &Paths,
    units: Vec<crate::adapters::Unit>,
    origin_label: String,
    origin_dir: Option<String>,
    detected_format: Option<CustomSourceFormat>,
    is_shared_archive: bool,
    extra_errors: usize,
) -> AgentImportScan {
    let mut raw_docs: Vec<Doc> = Vec::new();
    let mut skipped_errors = extra_errors;

    for unit in units {
        match unit.load() {
            Ok(docs) => raw_docs.extend(docs),
            Err(_) => skipped_errors += 1,
        }
    }

    // 同一 scan 内の重複 doc_id を排除
    let mut seen_ids = HashSet::new();
    raw_docs.retain(|d| seen_ids.insert(d.id.clone()));

    // 空本文・空タイトルのドキュメントを除外
    raw_docs.retain(|d| !d.body.trim().is_empty() || !d.description.trim().is_empty() || !d.title.trim().is_empty());

    // 安定順序で並び替えてから stem 衝突を解決する
    raw_docs.sort_by(|a, b| {
        b.updated
            .partial_cmp(&a.updated)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });

    let base_stems: Vec<String> = raw_docs
        .iter()
        .map(|d| build_base_stem(d, is_shared_archive))
        .collect();
    let mut stem_counts: HashMap<String, usize> = HashMap::new();
    for s in &base_stems {
        *stem_counts.entry(s.clone()).or_insert(0) += 1;
    }

    let mut used_stems = HashSet::new();
    let mut candidates = Vec::with_capacity(raw_docs.len());
    let mut by_source = BTreeMap::new();
    let mut by_kind = BTreeMap::new();

    for (doc, base_stem) in raw_docs.into_iter().zip(base_stems.into_iter()) {
        let mut stem = if stem_counts.get(&base_stem).copied().unwrap_or(0) > 1 {
            let tag = format!("-{}", short_sha1(&doc.id, 6));
            make_suffixed_stem(&base_stem, &tag).unwrap_or_else(|_| base_stem.clone())
        } else {
            base_stem
        };
        if !used_stems.insert(stem.clone()) {
            let tag = format!("-{}", short_sha1(&doc.id, 8));
            stem = make_suffixed_stem(&stem, &tag).unwrap_or(stem);
            used_stems.insert(stem.clone());
        }

        let note_type = doc
            .meta
            .get("type")
            .and_then(|v| v.as_str())
            .filter(|t| TYPES.contains(t))
            .unwrap_or(match doc.kind.as_str() {
                "summary" | "session" => "reference",
                _ => "project",
            })
            .to_string();

        let title = if doc.title.trim().is_empty() {
            stem.clone()
        } else {
            doc.title.trim().to_string()
        };
        let has_secrets = candidate_has_secrets(&doc);
        let body_chars = doc.body.chars().count();

        let mut cand = AgentImportCandidate {
            doc_id: doc.id,
            source: doc.source,
            kind: doc.kind,
            title,
            description: doc.description,
            body: doc.body,
            project: doc.project,
            note_type,
            suggested_stem: stem,
            body_chars,
            updated: doc.updated,
            path: doc.path,
            has_secrets,
            existing_status: CandidateConflictStatus::New,
        };
        cand.existing_status = classify_existing(paths, &cand);

        *by_source.entry(cand.source.clone()).or_insert(0) += 1;
        *by_kind.entry(cand.kind.clone()).or_insert(0) += 1;
        candidates.push(cand);
    }

    AgentImportScan {
        origin_label,
        origin_dir,
        detected_format,
        is_shared_archive,
        candidates,
        by_source,
        by_kind,
        skipped_errors,
    }
}

/// この PC 上の既存 AI エージェント (Claude / Codex / OpenCode / Antigravity / 外部ソース) の記憶をスキャンする。
pub fn scan_local_agent_memories(paths: &Paths) -> Result<AgentImportScan, AppError> {
    let mut units = Vec::new();
    let mut skipped_errors = 0usize;
    for source in SOURCE_ORDER {
        if source == "shared" {
            continue;
        }
        match collect_source_units(source, paths) {
            Ok(list) => units.extend(list),
            Err(_) => skipped_errors += 1,
        }
    }
    Ok(build_scan_from_units(
        paths,
        units,
        "この PC の AI エージェント記憶".to_string(),
        None,
        None,
        false,
        skipped_errors,
    ))
}

/// 指定ディレクトリの記憶を自動判別 (または指定形式) でスキャンする。
pub fn scan_directory_agent_memories(
    paths: &Paths,
    dir: &Path,
    format: CustomSourceFormat,
) -> Result<AgentImportScan, AppError> {
    if !dir.is_dir() {
        return Err(AppError::Note(format!(
            "ディレクトリが見つかりません: {}",
            dir.display()
        )));
    }
    let detected = detect_directory_format(dir)?;
    let label = dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("external")
        .to_string();

    if format == CustomSourceFormat::Auto && detected.is_shared_archive {
        let arch_paths = Paths {
            home: paths.home.clone(),
            data: dir.to_path_buf(),
            cache: paths.cache.clone(),
        };
        let units = shared_units(&arch_paths);
        return Ok(build_scan_from_units(
            paths,
            units,
            detected.summary,
            Some(dir.to_string_lossy().into_owned()),
            Some(CustomSourceFormat::Markdown),
            true,
            0,
        ));
    }

    let eff_fmt = if format == CustomSourceFormat::Auto {
        detected.detected_format
    } else {
        format
    };
    let units = collect_units_from_external_dir(
        dir,
        eff_fmt,
        "import",
        &label,
        "",
        &paths.home,
        Some("import"),
        None,
    );

    Ok(build_scan_from_units(
        paths,
        units,
        detected.summary,
        Some(dir.to_string_lossy().into_owned()),
        Some(eff_fmt),
        false,
        0,
    ))
}

/// スキャン結果から条件に合う記憶を共有ノート (`notes/*.md`) へ一括取り込みする。
pub fn import_agent_memories(
    paths: &Paths,
    scan: &AgentImportScan,
    opts: &AgentImportOptions,
) -> Result<AgentImportReport, AppError> {
    let mut rep = AgentImportReport {
        dry_run: opts.dry_run,
        ..Default::default()
    };

    let notes_dir = paths.notes();
    if !opts.dry_run {
        fs::create_dir_all(&notes_dir)?;
    }

    let do_redact = opts.secret_policy == ImportSecretPolicy::Redact;

    for cand in &scan.candidates {
        if !opts.sources.is_empty() && !opts.sources.iter().any(|s| s == &cand.source) {
            continue;
        }
        if !opts.kinds.is_empty() && !opts.kinds.iter().any(|k| k == &cand.kind) {
            continue;
        }
        if let Some(ref sel) = opts.selected_doc_ids {
            if !sel.contains(&cand.doc_id) {
                continue;
            }
        }

        if cand.has_secrets && opts.secret_policy == ImportSecretPolicy::Skip {
            rep.skipped_secret += 1;
            continue;
        }

        let Some((stem, desc, body, proj)) = prepare_fields(cand, do_redact) else {
            rep.skipped_empty += 1;
            continue;
        };

        if !find_secrets(&stem).is_empty()
            || !find_secrets(&desc).is_empty()
            || !find_secrets(&body).is_empty()
            || !find_secrets(&proj).is_empty()
        {
            rep.skipped_secret += 1;
            continue;
        }

        let writer = if cand.source == "shared" {
            "import"
        } else {
            cand.source.as_str()
        };

        let target = notes_dir.join(format!("{stem}.md"));
        if target.is_file() {
            if let Ok(raw) = read_lossy(&target) {
                let (meta, ex_body) = parse_frontmatter(&raw);
                let ex_desc = meta.get_str("description").unwrap_or("");
                if ex_desc.trim() == desc.trim() && ex_body.trim() == body.trim() {
                    rep.unchanged += 1;
                    continue;
                }
            }

            match opts.conflict {
                ConflictPolicy::Skip => {
                    rep.skipped_conflict += 1;
                    continue;
                }
                ConflictPolicy::Overwrite => {
                    if !opts.dry_run {
                        match save_note(
                            paths,
                            &stem,
                            &desc,
                            &body,
                            &cand.note_type,
                            &proj,
                            writer,
                            &[],
                        ) {
                            Ok(_) => {
                                if cand.has_secrets && do_redact {
                                    rep.redacted += 1;
                                }
                                rep.overwritten += 1;
                            }
                            Err(_) => rep.failed.push(cand.doc_id.clone()),
                        }
                    } else {
                        if cand.has_secrets && do_redact {
                            rep.redacted += 1;
                        }
                        rep.overwritten += 1;
                    }
                }
                ConflictPolicy::Rename => {
                    let alt_stem = find_free_import_stem(&notes_dir, &stem)?;
                    if !opts.dry_run {
                        match save_note(
                            paths,
                            &alt_stem,
                            &desc,
                            &body,
                            &cand.note_type,
                            &proj,
                            writer,
                            &[],
                        ) {
                            Ok(_) => {
                                if cand.has_secrets && do_redact {
                                    rep.redacted += 1;
                                }
                                rep.renamed += 1;
                                rep.renamed_notes.push((stem, alt_stem));
                            }
                            Err(_) => rep.failed.push(cand.doc_id.clone()),
                        }
                    } else {
                        if cand.has_secrets && do_redact {
                            rep.redacted += 1;
                        }
                        rep.renamed += 1;
                        rep.renamed_notes.push((stem, alt_stem));
                    }
                }
            }
        } else if !opts.dry_run {
            match save_note(
                paths,
                &stem,
                &desc,
                &body,
                &cand.note_type,
                &proj,
                writer,
                &[],
            ) {
                Ok(_) => {
                    if cand.has_secrets && do_redact {
                        rep.redacted += 1;
                    }
                    rep.added += 1;
                }
                Err(_) => rep.failed.push(cand.doc_id.clone()),
            }
        } else {
            if cand.has_secrets && do_redact {
                rep.redacted += 1;
            }
            rep.added += 1;
        }
    }

    if !opts.dry_run && opts.reindex && (rep.added + rep.overwritten + rep.renamed > 0) {
        let idx = Index::open(paths)?;
        idx.refresh(false, true)?;
        rep.indexed_total = Some(idx.stats().total);
    }

    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{add_custom_source, CustomSourceFormat};
    use tempfile::TempDir;

    fn make_paths() -> (TempDir, Paths) {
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

    #[test]
    fn scan_and_import_local_agents_with_secrets_and_conflicts() {
        let (_tmp, paths) = make_paths();
        let claude_mem = paths.home.join(".claude/projects/-etc-nixos/memory");
        fs::create_dir_all(&claude_mem).unwrap();
        let fake_key = format!("sk-{}", "A".repeat(28));
        fs::write(
            claude_mem.join("fan-rule.md"),
            format!(
                "---\nname: fan-rule\ndescription: ポンプ制御の注意\nmetadata:\n  type: project\n---\n\npwm4 は 50% 固定。token={fake_key}\n"
            ),
        )
        .unwrap();

        let codex_notes = paths.home.join(".codex/memories_v2/extensions/ad_hoc/notes");
        fs::create_dir_all(&codex_notes).unwrap();
        fs::write(
            codex_notes.join("codex-tip.md"),
            "# Codex 手順\n\nテストは nix build で実行する。\n",
        )
        .unwrap();

        let scan = scan_local_agent_memories(&paths).unwrap();
        assert_eq!(scan.candidates.len(), 2);
        assert!(scan
            .candidates
            .iter()
            .any(|c| c.source == "claude" && c.has_secrets));

        // 秘密情報 skip のときは Claude がスキップされ Codex だけ取り込まれる
        let rep_skip_sec = import_agent_memories(
            &paths,
            &scan,
            &AgentImportOptions {
                secret_policy: ImportSecretPolicy::Skip,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_skip_sec.added, 1);
        assert_eq!(rep_skip_sec.skipped_secret, 1);

        // 既定 (Redact) では秘密情報を伏せ字化して安全に取り込む
        let rep_red = import_agent_memories(&paths, &scan, &AgentImportOptions::default()).unwrap();
        assert_eq!(rep_red.added, 1);
        assert_eq!(rep_red.unchanged, 1);
        assert_eq!(rep_red.redacted, 1);
        let imported_txt = fs::read_to_string(paths.notes().join("claude-fan-rule.md")).unwrap();
        assert!(imported_txt.contains("[伏せ字:openai_or_anthropic_key]"));
        assert!(!imported_txt.contains(&fake_key));

        // 再実行は冪等 (unchanged 2)
        let rep_again =
            import_agent_memories(&paths, &scan, &AgentImportOptions::default()).unwrap();
        assert_eq!(rep_again.unchanged, 2);
        assert_eq!(rep_again.added, 0);

        // 競合時に Overwrite と Rename を確認
        fs::write(
            codex_notes.join("codex-tip.md"),
            "# Codex 手順\n\n内容を更新しました。\n",
        )
        .unwrap();
        let scan2 = scan_local_agent_memories(&paths).unwrap();
        let rep_ren = import_agent_memories(
            &paths,
            &scan2,
            &AgentImportOptions {
                sources: vec!["codex".into()],
                conflict: ConflictPolicy::Rename,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_ren.renamed, 1);
        assert!(paths.notes().join("codex-codex-tip-imported.md").is_file());

        let rep_ov = import_agent_memories(
            &paths,
            &scan2,
            &AgentImportOptions {
                sources: vec!["codex".into()],
                conflict: ConflictPolicy::Overwrite,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_ov.overwritten, 1);
        assert!(fs::read_dir(paths.history()).unwrap().count() >= 1);
    }

    #[test]
    fn scan_and_import_external_dirs_and_custom_source_indexing() {
        let (tmp, paths) = make_paths();
        let cursor_dir = tmp.path().join("project-rules");
        fs::create_dir_all(cursor_dir.join(".cursor/rules")).unwrap();
        fs::write(
            cursor_dir.join(".cursor/rules/rust.mdc"),
            "# Rust 規約\n\ncrane キャッシュを壊さない。\n",
        )
        .unwrap();

        let scan_ext =
            scan_directory_agent_memories(&paths, &cursor_dir, CustomSourceFormat::Auto).unwrap();
        assert_eq!(scan_ext.candidates.len(), 1);
        assert_eq!(scan_ext.candidates[0].source, "external");

        let rep = import_agent_memories(&paths, &scan_ext, &AgentImportOptions::default()).unwrap();
        assert_eq!(rep.added, 1);
        assert!(paths.notes().join("ext-rust.md").is_file());

        // カスタムソース登録すると直接 Index から検索できる
        add_custom_source(
            &paths,
            &cursor_dir,
            "Cursor Rules",
            CustomSourceFormat::Auto,
            "/etc/nixos",
        )
        .unwrap();
        let idx = Index::open(&paths).unwrap();
        idx.refresh(false, true).unwrap();
        let hits = idx.search("crane", 10, Some(&["external"]), &[], &[]);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].source, "external");
    }
}
