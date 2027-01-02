//! 記憶間の明示リンク・訂正関係・TF-IDF 関連性から Obsidian 互換グラフを構築する。

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::index::{parse_meta, Index};
use crate::paths::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Doc,
    Unresolved,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Wikilink,
    DocRef,
    MdLink,
    Correction,
    Related,
    Project,
}

impl EdgeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Wikilink => "wikilink",
            Self::DocRef => "doc_ref",
            Self::MdLink => "md_link",
            Self::Correction => "correction",
            Self::Related => "related",
            Self::Project => "project",
        }
    }

    pub fn label_ja(&self) -> &'static str {
        match self {
            Self::Wikilink => "Wikiリンク",
            Self::DocRef => "ID参照",
            Self::MdLink => "Markdownリンク",
            Self::Correction => "訂正・補足",
            Self::Related => "関連推定",
            Self::Project => "プロジェクト",
        }
    }

    pub fn is_explicit(&self) -> bool {
        matches!(
            self,
            Self::Wikilink | Self::DocRef | Self::MdLink | Self::Correction
        )
    }

    fn priority(&self) -> u8 {
        match self {
            Self::Correction => 6,
            Self::Wikilink => 5,
            Self::DocRef => 4,
            Self::MdLink => 3,
            Self::Related => 2,
            Self::Project => 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub node_kind: NodeKind,
    pub source: String,
    pub kind: String,
    pub note_type: String,
    pub title: String,
    pub description: String,
    pub project: String,
    pub project_key: String,
    pub updated: f64,
    pub path: String,
    pub out_degree: usize,
    pub in_degree: usize,
    pub total_degree: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: usize,
    pub target: usize,
    pub kind: EdgeKind,
    pub weight: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphBuildOptions {
    pub include_explicit: bool,
    pub include_related: bool,
    pub include_unresolved: bool,
    pub include_projects: bool,
    pub related_threshold: f32,
    pub related_max_per_node: usize,
}

impl Default for GraphBuildOptions {
    fn default() -> Self {
        Self {
            include_explicit: true,
            include_related: true,
            include_unresolved: false,
            include_projects: false,
            related_threshold: 0.35,
            related_max_per_node: 2,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphStats {
    pub total_nodes: usize,
    pub total_edges: usize,
    pub nodes_by_source: BTreeMap<String, usize>,
    pub edges_by_kind: BTreeMap<String, usize>,
    pub isolated_nodes: usize,
    pub connected_components: usize,
    pub top_hubs: Vec<(String, String, usize)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphData {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

struct RawDocRow {
    id: String,
    source: String,
    kind: String,
    title: String,
    description: String,
    body: String,
    project: String,
    project_key: String,
    updated: f64,
    path: String,
    meta_json: String,
}

const TFIDF_STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "this", "that", "from", "have", "what", "how", "why", "are",
    "was", "were", "not", "but", "all", "can", "will", "into", "use", "using", "true", "false",
    "null", "none", "src", "usr", "etc", "home", "takeshi", "nixos", "ringo", "確認", "修正",
    "作成", "設定", "追加", "削除", "変更", "更新", "実行", "対応", "調査", "反映", "使用",
    "利用", "問題", "機能", "必要", "場合", "方法", "現在", "最新", "環境", "実装", "作業",
    "内容", "状態", "依頼", "応答", "引き継ぎ", "要約", "会話",
];

fn wiki_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[([^\[\]|#\n]{1,120})(?:[#|][^\[\]\n]*)?\]\]").unwrap())
}

fn doc_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b((?:shared|claude|codex|opencode|antigravity|external):[A-Za-z0-9_./\-\p{Han}\p{Hiragana}\p{Katakana}]+)",
        )
        .unwrap()
    })
}

fn md_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[[^\]]+\]\(([^)\s#]+\.md)(?:#[^)]*)?\)").unwrap())
}

fn tfidf_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[A-Za-z][A-Za-z0-9_.\-]{2,32}|[ァ-ヶー]{2,20}|[々一-龥]{2,12}").unwrap()
    })
}

fn fallback_title_from_id(doc_id: &str) -> String {
    let after_colon = doc_id.split_once(':').map(|(_, r)| r).unwrap_or(doc_id);
    let tail = after_colon.rsplit('/').next().unwrap_or(after_colon);
    if tail.is_empty() {
        doc_id.to_string()
    } else {
        tail.to_string()
    }
}

fn strip_fenced_code_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;

    for chunk in text.split_inclusive('\n') {
        let line = chunk.strip_suffix('\n').unwrap_or(chunk);
        let has_nl = chunk.ends_with('\n');
        let trimmed = line.trim_start();
        if let Some((fch, flen)) = fence {
            let count = trimmed.chars().take_while(|&c| c == fch).count();
            if count >= flen && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            out.push(' ');
            if has_nl {
                out.push('\n');
            }
            continue;
        }
        let first = trimmed.chars().next();
        if matches!(first, Some('`') | Some('~')) {
            let fch = first.unwrap();
            let count = trimmed.chars().take_while(|&c| c == fch).count();
            if count >= 3 {
                fence = Some((fch, count));
                out.push(' ');
                if has_nl {
                    out.push('\n');
                }
                continue;
            }
        }
        out.push_str(chunk);
    }
    out
}

fn looks_like_bash_test(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return true;
    }
    if t.starts_with(['!', '-', '$', '"', '\'']) {
        return true;
    }
    const MARKERS: &[&str] = &[
        " -d ", " -f ", " -e ", " -n ", " -z ", " == ", " != ", " =~ ", " && ", " || ",
    ];
    MARKERS.iter().any(|m| t.contains(m))
}

fn normalize_lexical_path(base_dir: &Path, rel: &str) -> String {
    let joined = if rel.starts_with('/') {
        PathBuf::from(rel)
    } else {
        base_dir.join(rel)
    };
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                } else if !joined.is_absolute() {
                    stack.push(comp);
                }
            }
            _ => stack.push(comp),
        }
    }
    let out: PathBuf = stack.into_iter().collect();
    out.to_string_lossy().into_owned()
}

fn insert_directed_edge(
    edge_map: &mut HashMap<(usize, usize), (EdgeKind, f32)>,
    source: usize,
    target: usize,
    kind: EdgeKind,
    weight: f32,
) {
    if source == target {
        return;
    }
    match edge_map.get_mut(&(source, target)) {
        Some((cur_kind, cur_weight)) => {
            let p_new = kind.priority();
            let p_cur = cur_kind.priority();
            if p_new > p_cur || (p_new == p_cur && weight > *cur_weight) {
                *cur_kind = kind;
                *cur_weight = weight;
            }
        }
        None => {
            edge_map.insert((source, target), (kind, weight));
        }
    }
}

fn tokenize_for_tfidf(title: &str, desc: &str, body: &str) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let body_head: String = body.chars().take(1600).collect();
    let stop: HashSet<&'static str> = TFIDF_STOP_WORDS.iter().copied().collect();

    let mut feed = |text: &str, mult: usize| {
        for m in tfidf_token_re().find_iter(text) {
            let raw = m.as_str();
            let w = if raw.is_ascii() {
                raw.to_lowercase()
                    .trim_matches(['.', '_', '-'])
                    .to_string()
            } else {
                raw.to_string()
            };
            if w.chars().count() < 2 || w.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if stop.contains(w.as_str()) {
                continue;
            }
            *counts.entry(w).or_insert(0) += mult;
        }
    };

    feed(title, 2);
    feed(desc, 2);
    feed(&body_head, 1);

    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(24);
    ranked
}

fn compute_related_edges(
    rows: &[RawDocRow],
    explicit_pairs: &HashSet<(usize, usize)>,
    threshold: f32,
    max_per_node: usize,
) -> Vec<(usize, usize, f32)> {
    let n = rows.len();
    if n < 2 || max_per_node == 0 {
        return Vec::new();
    }

    let doc_tf: Vec<Vec<(String, usize)>> = rows
        .iter()
        .map(|r| tokenize_for_tfidf(&r.title, &r.description, &r.body))
        .collect();

    let mut df: HashMap<&str, usize> = HashMap::new();
    for terms in &doc_tf {
        for (term, _) in terms {
            *df.entry(term.as_str()).or_insert(0) += 1;
        }
    }

    let max_df = ((n * 8) / 100).max(5);
    let n_f = n as f64;
    let mut inv: HashMap<&str, Vec<(usize, f64)>> = HashMap::new();
    let mut doc_vecs: Vec<Vec<(&str, f64)>> = vec![Vec::new(); n];

    for (i, terms) in doc_tf.iter().enumerate() {
        let mut vec_i: Vec<(&str, f64)> = Vec::new();
        let mut norm2 = 0.0f64;
        for (term, tf) in terms {
            let d = df.get(term.as_str()).copied().unwrap_or(0);
            if d < 2 || d > max_df {
                continue;
            }
            let w = (1.0 + (*tf as f64).ln()) * ((n_f + 1.0) / (d as f64 + 1.0)).ln();
            if w > 0.0 {
                norm2 += w * w;
                vec_i.push((term.as_str(), w));
            }
        }
        let norm = norm2.sqrt();
        if norm > 0.0 {
            for (term, w) in &mut vec_i {
                *w /= norm;
                inv.entry(*term).or_default().push((i, *w));
            }
            doc_vecs[i] = vec_i;
        }
    }

    let mut pair_weights: HashMap<(usize, usize), f32> = HashMap::new();
    let thresh = threshold.max(0.01) as f64;

    for (i, vec_i) in doc_vecs.iter().enumerate() {
        if vec_i.is_empty() {
            continue;
        }
        let mut scores: HashMap<usize, f64> = HashMap::new();
        for &(term, wi) in vec_i {
            if let Some(postings) = inv.get(term) {
                for &(j, wj) in postings {
                    if j != i {
                        *scores.entry(j).or_insert(0.0) += wi * wj;
                    }
                }
            }
        }
        let mut candidates: Vec<(f64, usize)> = scores
            .into_iter()
            .filter(|&(_, sc)| sc >= thresh)
            .map(|(j, sc)| (sc, j))
            .collect();
        candidates.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        candidates.truncate(max_per_node);

        for (sc, j) in candidates {
            let (u, v) = if i < j { (i, j) } else { (j, i) };
            if explicit_pairs.contains(&(i, j)) || explicit_pairs.contains(&(j, i)) {
                continue;
            }
            let w = (sc as f32).clamp(0.1, 1.0);
            pair_weights
                .entry((u, v))
                .and_modify(|prev| {
                    if w > *prev {
                        *prev = w;
                    }
                })
                .or_insert(w);
        }
    }

    let mut out: Vec<(usize, usize, f32)> = pair_weights
        .into_iter()
        .map(|((u, v), w)| (u, v, w))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    out
}

impl GraphData {
    /// 検索索引 (`index.sqlite`) からグラフデータを構築する。
    pub fn build_from_index(idx: &Index, opts: &GraphBuildOptions) -> Result<Self, AppError> {
        let conn = idx.connection();
        let mut stmt = conn
            .prepare(
                "SELECT id, source, kind, title, description, body, project, project_key, \
                 updated, path, meta FROM docs ORDER BY id",
            )
            .map_err(|e| AppError::Io(e.to_string()))?;

        let rows_iter = stmt
            .query_map([], |r| {
                Ok(RawDocRow {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    kind: r.get(2)?,
                    title: r.get(3)?,
                    description: r.get(4)?,
                    body: r.get(5)?,
                    project: r.get(6)?,
                    project_key: r.get(7)?,
                    updated: r.get(8)?,
                    path: r.get(9)?,
                    meta_json: r.get(10)?,
                })
            })
            .map_err(|e| AppError::Io(e.to_string()))?;

        let rows: Vec<RawDocRow> = rows_iter.flatten().collect();
        if rows.is_empty() {
            return Ok(Self::default());
        }

        // project_key ごとに代表プロジェクトパス（'/' 始まり優先）を決定
        let mut rep_project: HashMap<String, String> = HashMap::new();
        for r in &rows {
            if r.project_key.is_empty() || r.project.is_empty() {
                continue;
            }
            rep_project
                .entry(r.project_key.clone())
                .and_modify(|cur| {
                    let cur_abs = cur.starts_with('/');
                    let new_abs = r.project.starts_with('/');
                    if (new_abs && !cur_abs) || (new_abs == cur_abs && r.project.len() > cur.len())
                    {
                        *cur = r.project.clone();
                    }
                })
                .or_insert_with(|| r.project.clone());
        }

        let mut nodes: Vec<GraphNode> = Vec::with_capacity(rows.len());
        let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(rows.len());
        let mut path_to_idx: HashMap<String, usize> = HashMap::new();
        let mut shared_stem_to_idx: HashMap<String, usize> = HashMap::new();
        let mut claude_proj_stem: HashMap<(String, String), usize> = HashMap::new();
        let mut other_stem_to_idx: HashMap<String, Vec<usize>> = HashMap::new();
        let mut title_unique: HashMap<String, Option<usize>> = HashMap::new();

        for (i, r) in rows.iter().enumerate() {
            let meta = parse_meta(&r.meta_json);
            let note_type = meta
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let title = if r.title.trim().is_empty() {
                fallback_title_from_id(&r.id)
            } else {
                r.title.clone()
            };
            let proj = rep_project
                .get(&r.project_key)
                .cloned()
                .unwrap_or_else(|| r.project.clone());

            id_to_idx.insert(r.id.clone(), i);

            if !r.path.is_empty() {
                let norm_path = normalize_lexical_path(Path::new("/"), &r.path);
                path_to_idx.insert(norm_path, i);
                if let Some(bn) = Path::new(&r.path).file_name().and_then(|s| s.to_str()) {
                    if let Some(stem) = bn.strip_suffix(".md") {
                        other_stem_to_idx
                            .entry(stem.to_lowercase())
                            .or_default()
                            .push(i);
                    }
                }
            }

            if r.source == "shared" {
                let stem = r.id.strip_prefix("shared:").unwrap_or(&r.id).to_lowercase();
                shared_stem_to_idx.insert(stem, i);
            } else if r.source == "claude" {
                let leaf = r.id.rsplit('/').next().unwrap_or(&r.id).to_lowercase();
                claude_proj_stem.insert((r.project_key.clone(), leaf.clone()), i);
                other_stem_to_idx.entry(leaf).or_default().push(i);
            }

            let title_key = title.trim().to_lowercase();
            if !title_key.is_empty() {
                title_unique
                    .entry(title_key)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(i));
            }

            nodes.push(GraphNode {
                id: r.id.clone(),
                node_kind: NodeKind::Doc,
                source: r.source.clone(),
                kind: r.kind.clone(),
                note_type,
                title,
                description: r.description.clone(),
                project: proj,
                project_key: r.project_key.clone(),
                updated: r.updated,
                path: r.path.clone(),
                out_degree: 0,
                in_degree: 0,
                total_degree: 0,
            });
        }

        let mut edge_map: HashMap<(usize, usize), (EdgeKind, f32)> = HashMap::new();
        let mut unresolved_map: HashMap<String, usize> = HashMap::new();

        let ensure_unresolved = |key: &str,
                                 nodes: &mut Vec<GraphNode>,
                                 unresolved_map: &mut HashMap<String, usize>|
         -> usize {
            let clean = key.trim();
            if let Some(&idx) = unresolved_map.get(clean) {
                return idx;
            }
            let idx = nodes.len();
            let uid = if clean.starts_with("unresolved:") {
                clean.to_string()
            } else {
                format!("unresolved:{clean}")
            };
            let title = clean.strip_prefix("unresolved:").unwrap_or(clean).to_string();
            nodes.push(GraphNode {
                id: uid,
                node_kind: NodeKind::Unresolved,
                source: "unresolved".to_string(),
                kind: String::new(),
                note_type: String::new(),
                title,
                description: "未作成または索引外の参照先".to_string(),
                project: String::new(),
                project_key: String::new(),
                updated: 0.0,
                path: String::new(),
                out_degree: 0,
                in_degree: 0,
                total_degree: 0,
            });
            unresolved_map.insert(clean.to_string(), idx);
            idx
        };

        if opts.include_explicit {
            // 1. corrections テーブル
            if let Ok(mut cstmt) = conn.prepare("SELECT target, by_id FROM corrections") {
                if let Ok(crows) = cstmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                }) {
                    for (target_id, by_id) in crows.flatten() {
                        let Some(&src_idx) = id_to_idx.get(&by_id) else {
                            continue;
                        };
                        if let Some(&dst_idx) = id_to_idx.get(&target_id) {
                            insert_directed_edge(
                                &mut edge_map,
                                src_idx,
                                dst_idx,
                                EdgeKind::Correction,
                                1.2,
                            );
                        } else if opts.include_unresolved {
                            let dst_idx =
                                ensure_unresolved(&target_id, &mut nodes, &mut unresolved_map);
                            insert_directed_edge(
                                &mut edge_map,
                                src_idx,
                                dst_idx,
                                EdgeKind::Correction,
                                1.2,
                            );
                        }
                    }
                }
            }

            // 2. 本文からの明示リンク抽出
            let w_re = wiki_re();
            let id_re = doc_ref_re();
            let m_re = md_link_re();

            for (i, r) in rows.iter().enumerate() {
                let cleaned = strip_fenced_code_blocks(&r.body);

                // 2a. [[wikilink]]
                for cap in w_re.captures_iter(&cleaned) {
                    let raw = cap.get(1).map(|m| m.as_str()).unwrap_or("").trim();
                    if looks_like_bash_test(raw) {
                        continue;
                    }
                    let key = raw.strip_suffix(".md").unwrap_or(raw).to_lowercase();
                    let resolved = id_to_idx
                        .get(raw)
                        .copied()
                        .or_else(|| shared_stem_to_idx.get(&key).copied())
                        .or_else(|| {
                            claude_proj_stem
                                .get(&(r.project_key.clone(), key.clone()))
                                .copied()
                        })
                        .or_else(|| {
                            other_stem_to_idx.get(&key).and_then(|cands| {
                                if cands.len() == 1 {
                                    Some(cands[0])
                                } else {
                                    cands
                                        .iter()
                                        .copied()
                                        .find(|&idx| rows[idx].project_key == r.project_key)
                                }
                            })
                        })
                        .or_else(|| title_unique.get(&raw.to_lowercase()).copied().flatten());

                    if let Some(dst_idx) = resolved {
                        insert_directed_edge(
                            &mut edge_map,
                            i,
                            dst_idx,
                            EdgeKind::Wikilink,
                            1.0,
                        );
                    } else if opts.include_unresolved {
                        let dst_idx = ensure_unresolved(raw, &mut nodes, &mut unresolved_map);
                        insert_directed_edge(
                            &mut edge_map,
                            i,
                            dst_idx,
                            EdgeKind::Wikilink,
                            1.0,
                        );
                    }
                }

                // 2b. 明示 ID 参照 (インラインコード内も含む)
                for cap in id_re.captures_iter(&cleaned) {
                    let raw_cand = cap.get(1).map(|m| m.as_str()).unwrap_or("");
                    let cand = raw_cand.trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '`', '\'', '"']);
                    if let Some(&dst_idx) = id_to_idx.get(cand) {
                        insert_directed_edge(&mut edge_map, i, dst_idx, EdgeKind::DocRef, 0.95);
                    }
                }

                // 2c. 相対 Markdown リンク
                if !r.path.is_empty() {
                    if let Some(parent) = Path::new(&r.path).parent() {
                        for cap in m_re.captures_iter(&cleaned) {
                            let href = cap.get(1).map(|m| m.as_str()).unwrap_or("");
                            if href.is_empty() || href.contains("://") {
                                continue;
                            }
                            let resolved_path = normalize_lexical_path(parent, href);
                            if let Some(&dst_idx) = path_to_idx.get(&resolved_path) {
                                insert_directed_edge(
                                    &mut edge_map,
                                    i,
                                    dst_idx,
                                    EdgeKind::MdLink,
                                    0.9,
                                );
                            }
                        }
                    }
                }
            }
        }

        // 3. TF-IDF 関連リンク
        if opts.include_related {
            let explicit_pairs: HashSet<(usize, usize)> = edge_map.keys().copied().collect();
            let related = compute_related_edges(
                &rows,
                &explicit_pairs,
                opts.related_threshold,
                opts.related_max_per_node,
            );
            for (u, v, w) in related {
                insert_directed_edge(&mut edge_map, u, v, EdgeKind::Related, w);
            }
        }

        // 4. プロジェクトハブノード
        if opts.include_projects {
            let mut by_pkey: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (i, r) in rows.iter().enumerate() {
                if !r.project_key.is_empty() {
                    by_pkey.entry(r.project_key.clone()).or_default().push(i);
                }
            }
            for (pkey, members) in by_pkey {
                if members.len() < 2 {
                    continue;
                }
                let ptitle = rep_project
                    .get(&pkey)
                    .cloned()
                    .unwrap_or_else(|| pkey.clone());
                let max_upd = members
                    .iter()
                    .map(|&idx| rows[idx].updated)
                    .fold(0.0f64, f64::max);
                let hub_idx = nodes.len();
                nodes.push(GraphNode {
                    id: format!("project:{pkey}"),
                    node_kind: NodeKind::Project,
                    source: "project".to_string(),
                    kind: String::new(),
                    note_type: String::new(),
                    title: ptitle.clone(),
                    description: format!("{} 件の記憶が属するプロジェクト", members.len()),
                    project: ptitle,
                    project_key: pkey,
                    updated: max_upd,
                    path: String::new(),
                    out_degree: 0,
                    in_degree: 0,
                    total_degree: 0,
                });
                for m_idx in members {
                    insert_directed_edge(&mut edge_map, m_idx, hub_idx, EdgeKind::Project, 0.4);
                }
            }
        }

        let mut edges: Vec<GraphEdge> = edge_map
            .into_iter()
            .map(|((source, target), (kind, weight))| GraphEdge {
                source,
                target,
                kind,
                weight,
            })
            .collect();
        edges.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| a.target.cmp(&b.target))
                .then_with(|| a.kind.cmp(&b.kind))
        });

        for e in &edges {
            if let Some(sn) = nodes.get_mut(e.source) {
                sn.out_degree += 1;
                sn.total_degree += 1;
            }
            if let Some(tn) = nodes.get_mut(e.target) {
                tn.in_degree += 1;
                tn.total_degree += 1;
            }
        }

        Ok(Self { nodes, edges })
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    pub fn neighbors(
        &self,
        node_idx: usize,
    ) -> (Vec<(usize, EdgeKind, f32)>, Vec<(usize, EdgeKind, f32)>) {
        let mut outgoing = Vec::new();
        let mut incoming = Vec::new();
        for e in &self.edges {
            if e.source == node_idx {
                outgoing.push((e.target, e.kind, e.weight));
            } else if e.target == node_idx {
                incoming.push((e.source, e.kind, e.weight));
            }
        }
        (outgoing, incoming)
    }

    pub fn local_subgraph(
        &self,
        center_idx: usize,
        depth: usize,
        include_incoming: bool,
        include_outgoing: bool,
        allowed_edges: impl Fn(&GraphEdge) -> bool,
    ) -> HashSet<usize> {
        let mut visited = HashSet::new();
        if center_idx >= self.nodes.len() {
            return visited;
        }
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for e in &self.edges {
            if !allowed_edges(e) {
                continue;
            }
            let sym = matches!(e.kind, EdgeKind::Related);
            if include_outgoing || sym {
                adj[e.source].push(e.target);
            }
            if include_incoming || sym {
                adj[e.target].push(e.source);
            }
        }

        let mut queue = VecDeque::new();
        visited.insert(center_idx);
        queue.push_back((center_idx, 0usize));

        while let Some((cur, dist)) = queue.pop_front() {
            if dist >= depth {
                continue;
            }
            for &nxt in &adj[cur] {
                if visited.insert(nxt) {
                    queue.push_back((nxt, dist + 1));
                }
            }
        }
        visited
    }

    pub fn stats(&self) -> GraphStats {
        let mut nodes_by_source = BTreeMap::new();
        let mut isolated_nodes = 0usize;
        for n in &self.nodes {
            *nodes_by_source.entry(n.source.clone()).or_insert(0) += 1;
            if n.total_degree == 0 {
                isolated_nodes += 1;
            }
        }

        let mut edges_by_kind = BTreeMap::new();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for e in &self.edges {
            *edges_by_kind
                .entry(e.kind.as_str().to_string())
                .or_insert(0) += 1;
            if e.source < adj.len() && e.target < adj.len() {
                adj[e.source].push(e.target);
                adj[e.target].push(e.source);
            }
        }

        let mut seen = vec![false; self.nodes.len()];
        let mut connected_components = 0usize;
        for start in 0..self.nodes.len() {
            if seen[start] {
                continue;
            }
            connected_components += 1;
            let mut q = VecDeque::new();
            seen[start] = true;
            q.push_back(start);
            while let Some(u) = q.pop_front() {
                for &v in &adj[u] {
                    if !seen[v] {
                        seen[v] = true;
                        q.push_back(v);
                    }
                }
            }
        }

        let mut hub_refs: Vec<&GraphNode> = self
            .nodes
            .iter()
            .filter(|n| n.node_kind == NodeKind::Doc && n.total_degree > 0)
            .collect();
        hub_refs.sort_by(|a, b| {
            b.total_degree
                .cmp(&a.total_degree)
                .then_with(|| a.id.cmp(&b.id))
        });
        let top_hubs = hub_refs
            .into_iter()
            .take(10)
            .map(|n| (n.id.clone(), n.title.clone(), n.total_degree))
            .collect();

        GraphStats {
            total_nodes: self.nodes.len(),
            total_edges: self.edges.len(),
            nodes_by_source,
            edges_by_kind,
            isolated_nodes,
            connected_components,
            top_hubs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::save_note;
    use crate::paths::Paths;
    use std::fs;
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
    fn empty_index_builds_empty_graph_safely() {
        let (_tmp, paths) = make_paths();
        let idx = Index::open(&paths).unwrap();
        let g = GraphData::build_from_index(&idx, &GraphBuildOptions::default()).unwrap();
        assert!(g.nodes.is_empty());
        assert!(g.edges.is_empty());
        let st = g.stats();
        assert_eq!(st.total_nodes, 0);
        assert_eq!(st.connected_components, 0);
    }

    #[test]
    fn extracts_wikilinks_refs_corrections_and_ignores_bash_and_fences() {
        let (_tmp, paths) = make_paths();
        save_note(
            &paths,
            "alpha",
            "Alpha note",
            "Links to [[beta|Beta Alias]] and [[gamma#Heading]] and [[missing-note]].\n\
             Also references `shared:delta`.\n\
             Bash test [[ ! -d \"$here/lib\" ]] and [[ -f /tmp/x ]] must be ignored.\n\
             ```markdown\n\
             [[should-not-link]]\n\
             ```\n",
            "project",
            "/etc/nixos",
            "claude",
            &[],
        )
        .unwrap();
        save_note(
            &paths,
            "beta",
            "Beta note",
            "Body mentioning [[alpha]] and correction target.",
            "project",
            "/etc/nixos",
            "codex",
            &["shared:alpha".into()],
        )
        .unwrap();
        save_note(
            &paths,
            "gamma",
            "Gamma note",
            "Standalone gamma note.",
            "reference",
            "/etc/nixos",
            "opencode",
            &[],
        )
        .unwrap();
        save_note(
            &paths,
            "delta",
            "Delta note",
            "Delta target note.",
            "reference",
            "/home/takeshi/other",
            "antigravity",
            &[],
        )
        .unwrap();

        let idx = Index::open(&paths).unwrap();
        idx.refresh(false, true).unwrap();

        // 既定: unresolved OFF
        let g = GraphData::build_from_index(
            &idx,
            &GraphBuildOptions {
                include_related: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(g.nodes.len(), 4);

        let a = g.index_of("shared:alpha").unwrap();
        let b = g.index_of("shared:beta").unwrap();
        let c = g.index_of("shared:gamma").unwrap();
        let d = g.index_of("shared:delta").unwrap();

        assert!(g
            .edges
            .iter()
            .any(|e| e.source == a && e.target == b && e.kind == EdgeKind::Wikilink));
        assert!(g
            .edges
            .iter()
            .any(|e| e.source == a && e.target == c && e.kind == EdgeKind::Wikilink));
        assert!(g
            .edges
            .iter()
            .any(|e| e.source == a && e.target == d && e.kind == EdgeKind::DocRef));
        // beta -> alpha は Wikilink かつ Correction なので Correction が優先集約される
        let ba_edges: Vec<&GraphEdge> = g
            .edges
            .iter()
            .filter(|e| e.source == b && e.target == a)
            .collect();
        assert_eq!(ba_edges.len(), 1);
        assert_eq!(ba_edges[0].kind, EdgeKind::Correction);

        // Bash / code fence 偽陽性がないこと
        let g_unres = GraphData::build_from_index(
            &idx,
            &GraphBuildOptions {
                include_related: false,
                include_unresolved: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(g_unres.index_of("unresolved:missing-note").is_some());
        assert!(!g_unres
            .nodes
            .iter()
            .any(|n| n.title.contains("-d") || n.title.contains("should-not-link")));
    }

    #[test]
    fn resolves_relative_markdown_links_and_project_hubs() {
        assert_eq!(
            normalize_lexical_path(Path::new("/a/b"), "../c/doc.md"),
            "/a/c/doc.md"
        );
        let (_tmp, paths) = make_paths();
        let claude_mem = paths.home.join(".claude/projects/-etc-nixos/memory");
        fs::create_dir_all(&claude_mem).unwrap();
        fs::write(
            claude_mem.join("index-guide.md"),
            "# Index\n- [Wayland Tips](wayland-tips.md#section)\n",
        )
        .unwrap();
        fs::write(
            claude_mem.join("wayland-tips.md"),
            "---\nname: wayland-tips\ndescription: Wayland notes\ntype: project\n---\n\nDetails about wayland compositor.",
        )
        .unwrap();

        let idx = Index::open(&paths).unwrap();
        idx.refresh(false, true).unwrap();

        let g = GraphData::build_from_index(
            &idx,
            &GraphBuildOptions {
                include_related: false,
                include_projects: true,
                ..Default::default()
            },
        )
        .unwrap();

        let mem = g.index_of("claude:-etc-nixos/index-guide").unwrap();
        let tips = g.index_of("claude:-etc-nixos/wayland-tips").unwrap();
        let hub = g.index_of("project:-etc-nixos").unwrap();
        assert!(g
            .edges
            .iter()
            .any(|e| e.source == mem && e.target == tips && e.kind == EdgeKind::MdLink));
        assert!(g
            .edges
            .iter()
            .any(|e| e.source == mem && e.target == hub && e.kind == EdgeKind::Project));
        assert!(g
            .edges
            .iter()
            .any(|e| e.source == tips && e.target == hub && e.kind == EdgeKind::Project));
    }

    #[test]
    fn tfidf_connects_similar_docs_and_local_subgraph_respects_depth() {
        let (_tmp, paths) = make_paths();
        save_note(
            &paths,
            "gpu-vfio-1",
            "Radeon RX7800XT VFIO passthrough",
            "Looking Glass and QEMU VFIO passthrough for Radeon RX7800XT dual GPU.",
            "project",
            "/etc/nixos",
            "claude",
            &[],
        )
        .unwrap();
        save_note(
            &paths,
            "gpu-vfio-2",
            "QEMU Looking Glass RX7800XT hook",
            "Radeon RX7800XT VFIO dynamic unbind hook before QEMU Looking Glass launch.",
            "project",
            "/etc/nixos",
            "codex",
            &[],
        )
        .unwrap();
        save_note(
            &paths,
            "music-1",
            "Music playlist equalizer pipewire",
            "Equalizer preset and PipeWire resampling for lossless FLAC playback.",
            "reference",
            "/etc/nixos",
            "opencode",
            &[],
        )
        .unwrap();
        save_note(
            &paths,
            "chain-a",
            "Chain A",
            "See [[chain-b]]",
            "project",
            "/etc/nixos",
            "shared",
            &[],
        )
        .unwrap();
        save_note(
            &paths,
            "chain-b",
            "Chain B",
            "See [[chain-c]]",
            "project",
            "/etc/nixos",
            "shared",
            &[],
        )
        .unwrap();
        save_note(
            &paths,
            "chain-c",
            "Chain C",
            "End of chain.",
            "project",
            "/etc/nixos",
            "shared",
            &[],
        )
        .unwrap();

        let idx = Index::open(&paths).unwrap();
        idx.refresh(false, true).unwrap();

        let g = GraphData::build_from_index(&idx, &GraphBuildOptions::default()).unwrap();
        let g1 = g.index_of("shared:gpu-vfio-1").unwrap();
        let g2 = g.index_of("shared:gpu-vfio-2").unwrap();
        let m1 = g.index_of("shared:music-1").unwrap();
        assert!(g
            .edges
            .iter()
            .any(|e| ((e.source == g1 && e.target == g2) || (e.source == g2 && e.target == g1))
                && e.kind == EdgeKind::Related));
        assert!(!g
            .edges
            .iter()
            .any(|e| (e.source == g1 && e.target == m1) || (e.source == m1 && e.target == g1)));

        let ca = g.index_of("shared:chain-a").unwrap();
        let cb = g.index_of("shared:chain-b").unwrap();
        let cc = g.index_of("shared:chain-c").unwrap();
        let d1_out = g.local_subgraph(ca, 1, false, true, |e| e.kind.is_explicit());
        assert!(d1_out.contains(&ca));
        assert!(d1_out.contains(&cb));
        assert!(!d1_out.contains(&cc));

        let d2_out = g.local_subgraph(ca, 2, false, true, |e| e.kind.is_explicit());
        assert!(d2_out.contains(&cc));

        let d1_in_only_c = g.local_subgraph(cc, 1, true, false, |e| e.kind.is_explicit());
        assert!(d1_in_only_c.contains(&cb));
        assert!(!d1_in_only_c.contains(&ca));
    }
}
