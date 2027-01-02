//! Real-time Obsidian-style AI Shared Memory Graph desktop widget (`kind = "memory-graph"`).
//!
//! Features:
//! - Shared background watcher (`MemoryGraphHub`) combining Linux `inotify` + lightweight
//!   metadata fingerprinting across `agent-memory` notes, index, recall log, and tool stores
//!   (Claude Code, Codex, OpenCode, Antigravity) with zero CPU when no graph widget is placed.
//! - Fast-path tailing of `$AGENT_MEMORY_CACHE/state/recall.log` for instant live recall pulses
//!   without spawning a subprocess, plus debounced `agent-memory graph --json` incremental
//!   rebuilds that preserve existing node coordinates via Barnes-Hut 2D force layout.
//! - Custom GTK4 `MemoryGraphCanvas` widget with Liquid Glass and 16-bit Pixel Art renderers,
//!   CJK Pango labels, animated live sonar pulses, zoom/pan, node selection, and double-click
//!   deep-linking into `agent-memory-manager --graph [--focus ID]`.

use chrono::{DateTime, Local};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use ringo_common::color::icons8_accent_palette;
use ringo_ipc::AppearanceMode;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::TAU;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::pixel_widgets::{
    draw_mac9_bevel_rect, draw_mac9_outline, macos9_palette, pixel_widget_opacity, WidgetRenderStyle,
    PIXEL_STEP,
};

pub const MEMORY_GRAPH_MIN_W: f64 = 168.0;
pub const MEMORY_GRAPH_MIN_H: f64 = 168.0;

const MIN_ZOOM: f64 = 0.08;
const MAX_ZOOM: f64 = 5.0;
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(650);
const MIN_AUTO_REFRESH_COOLDOWN: Duration = Duration::from_secs(2);
const FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(3);
const ERROR_BACKOFF_SECS: &[u64] = &[5, 15, 30, 60];
const PULSE_DURATION_SECS: f64 = 4.5;
const ACTIVITY_BANNER_SECS: u64 = 15;
const MAX_ACTIVE_PULSES: usize = 24;

// Barnes-Hut 2D layout constants (matched with agent-memory-manager/src/graph_sim.rs)
const BH_THETA: f64 = 0.7;
const BH_MAX_DEPTH: usize = 16;
const BH_SOFTENING_D2: f64 = 16.0;
const BH_MAX_SPEED: f64 = 40.0;
const BH_ALPHA_DECAY: f64 = 0.985;

static CFG_REV: AtomicU64 = AtomicU64::new(1);
static CFG_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static RESET_REQUESTS: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryGraphColorMode {
    #[default]
    Source,
    Project,
    Recency,
}

impl MemoryGraphColorMode {
    pub const fn label_ja(self) -> &'static str {
        match self {
            Self::Source => "エージェント別",
            Self::Project => "プロジェクト別",
            Self::Recency => "更新の新しさ",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryGraphConfig {
    pub color_mode: MemoryGraphColorMode,
    pub show_shared: bool,
    pub show_claude: bool,
    pub show_codex: bool,
    pub show_opencode: bool,
    pub show_antigravity: bool,
    pub show_related: bool,
    pub show_orphans: bool,
    pub show_labels: bool,
}

impl Default for MemoryGraphConfig {
    fn default() -> Self {
        Self {
            color_mode: MemoryGraphColorMode::Source,
            show_shared: true,
            show_claude: true,
            show_codex: true,
            show_opencode: true,
            show_antigravity: true,
            show_related: true,
            show_orphans: true,
            show_labels: true,
        }
    }
}

impl MemoryGraphConfig {
    pub fn source_enabled(&self, src: &str) -> bool {
        match src {
            "shared" => self.show_shared,
            "claude" => self.show_claude,
            "codex" => self.show_codex,
            "opencode" => self.show_opencode,
            "antigravity" => self.show_antigravity,
            _ => true,
        }
    }

    pub fn set_source_enabled(&mut self, src: &str, enabled: bool) {
        match src {
            "shared" => self.show_shared = enabled,
            "claude" => self.show_claude = enabled,
            "codex" => self.show_codex = enabled,
            "opencode" => self.show_opencode = enabled,
            "antigravity" => self.show_antigravity = enabled,
            _ => {}
        }
    }
}

fn config_file_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("ringo").join("memory-graph-widgets.json")
}

fn read_all_configs_locked() -> HashMap<String, MemoryGraphConfig> {
    let path = config_file_path();
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<HashMap<String, MemoryGraphConfig>>(&s).ok())
        .unwrap_or_default()
}

fn write_all_configs_locked(map: &HashMap<String, MemoryGraphConfig>) {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(map) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn memory_graph_config_revision() -> u64 {
    CFG_REV.load(Ordering::Acquire)
}

pub fn load_memory_graph_config(widget_id: &str) -> MemoryGraphConfig {
    let _guard = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read_all_configs_locked()
        .get(widget_id)
        .cloned()
        .unwrap_or_default()
}

pub fn save_memory_graph_config(widget_id: &str, cfg: &MemoryGraphConfig) {
    {
        let _guard = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = read_all_configs_locked();
        map.insert(widget_id.to_string(), cfg.clone());
        write_all_configs_locked(&map);
    }
    CFG_REV.fetch_add(1, Ordering::Release);
}

pub fn delete_memory_graph_config(widget_id: &str) {
    let removed = {
        let _guard = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = read_all_configs_locked();
        let ex = map.remove(widget_id).is_some();
        if ex {
            write_all_configs_locked(&map);
        }
        ex
    };
    if removed {
        CFG_REV.fetch_add(1, Ordering::Release);
    }
    let mut reqs = RESET_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    reqs.remove(widget_id);
}

pub fn request_camera_reset(widget_id: &str) {
    let mut reqs = RESET_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = reqs.entry(widget_id.to_string()).or_insert(0);
    *entry = entry.wrapping_add(1);
}

fn current_camera_reset_seq(widget_id: &str) -> u64 {
    let reqs = RESET_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    reqs.get(widget_id).copied().unwrap_or(0)
}

pub fn open_memory_manager_graph(focus_doc_id: Option<&str>) {
    let args: Vec<&str> = match focus_doc_id {
        Some(id) if !id.is_empty() => vec!["--graph", "--focus", id],
        _ => vec!["--graph"],
    };
    if !crate::sysinfo::spawn_detached_app("agent-memory-manager", &args) {
        let _ = crate::sysinfo::spawn_detached_app(
            "/run/current-system/sw/bin/agent-memory-manager",
            &args,
        );
    }
}

// ---- Wire JSON types matching `agent-memory graph --json` ----

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WireNodeKind {
    Doc,
    Unresolved,
    Project,
}

impl WireNodeKind {
    fn from_str(s: &str) -> Self {
        match s {
            "unresolved" => Self::Unresolved,
            "project" => Self::Project,
            _ => Self::Doc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WireEdgeKind {
    Wikilink,
    DocRef,
    MdLink,
    Correction,
    Related,
    Project,
}

impl WireEdgeKind {
    fn from_str(s: &str) -> Self {
        match s {
            "wikilink" => Self::Wikilink,
            "doc_ref" => Self::DocRef,
            "md_link" => Self::MdLink,
            "correction" => Self::Correction,
            "related" => Self::Related,
            "project" => Self::Project,
            _ => Self::Related,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RawWireNode {
    id: String,
    #[serde(default)]
    node_kind: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    project_key: String,
    #[serde(default)]
    updated: f64,
    #[serde(default)]
    total_degree: usize,
}

#[derive(Debug, Clone, Deserialize)]
struct RawWireEdge {
    source: usize,
    target: usize,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    weight: f32,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawWireGraph {
    #[serde(default)]
    nodes: Vec<RawWireNode>,
    #[serde(default)]
    edges: Vec<RawWireEdge>,
}

#[derive(Debug, Clone)]
pub struct WireGraphNode {
    pub id: String,
    pub node_kind: WireNodeKind,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub project_key: String,
    pub updated: f64,
    pub total_degree: usize,
}

#[derive(Debug, Clone)]
pub struct WireGraphEdge {
    pub source: usize,
    pub target: usize,
    pub kind: WireEdgeKind,
    pub weight: f32,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedGraphData {
    pub nodes: Vec<WireGraphNode>,
    pub edges: Vec<WireGraphEdge>,
    pub id_to_idx: HashMap<String, usize>,
    pub counts_by_source: [usize; 5],
    pub min_ts: f64,
    pub max_ts: f64,
}

pub const SOURCE_KEYS: [&str; 5] = ["shared", "claude", "codex", "opencode", "antigravity"];

pub fn source_short_label(src: &str) -> &'static str {
    match src {
        "shared" => "共有",
        "claude" => "Claude",
        "codex" => "Codex",
        "opencode" => "OpenCode",
        "antigravity" => "Agy",
        "external" => "外部",
        _ => "その他",
    }
}

pub fn source_index(src: &str) -> Option<usize> {
    match src {
        "shared" => Some(0),
        "claude" => Some(1),
        "codex" => Some(2),
        "opencode" => Some(3),
        "antigravity" => Some(4),
        _ => None,
    }
}

pub fn parse_graph_json_bytes(bytes: &[u8]) -> Result<ParsedGraphData, String> {
    let raw: RawWireGraph =
        serde_json::from_slice(bytes).map_err(|e| format!("JSON parse error: {e}"))?;
    let mut id_to_idx = HashMap::with_capacity(raw.nodes.len());
    let mut counts_by_source = [0usize; 5];
    let mut min_ts = f64::INFINITY;
    let mut max_ts = f64::NEG_INFINITY;

    let mut nodes = Vec::with_capacity(raw.nodes.len());
    for (idx, rn) in raw.nodes.into_iter().enumerate() {
        let node_kind = WireNodeKind::from_str(&rn.node_kind);
        if node_kind == WireNodeKind::Doc {
            if let Some(si) = source_index(&rn.source) {
                counts_by_source[si] += 1;
            }
            if rn.updated > 0.0 && rn.updated.is_finite() {
                min_ts = min_ts.min(rn.updated);
                max_ts = max_ts.max(rn.updated);
            }
        }
        id_to_idx.insert(rn.id.clone(), idx);
        let title = if rn.title.trim().is_empty() {
            rn.id.clone()
        } else {
            rn.title
        };
        nodes.push(WireGraphNode {
            id: rn.id,
            node_kind,
            source: rn.source,
            kind: rn.kind,
            title,
            project_key: rn.project_key,
            updated: rn.updated,
            total_degree: rn.total_degree,
        });
    }

    if !min_ts.is_finite() || !max_ts.is_finite() {
        min_ts = 0.0;
        max_ts = 0.0;
    }

    let n = nodes.len();
    let edges: Vec<WireGraphEdge> = raw
        .edges
        .into_iter()
        .filter(|e| e.source < n && e.target < n && e.source != e.target)
        .map(|e| WireGraphEdge {
            source: e.source,
            target: e.target,
            kind: WireEdgeKind::from_str(&e.kind),
            weight: if e.weight.is_finite() { e.weight } else { 1.0 },
        })
        .collect();

    Ok(ParsedGraphData {
        nodes,
        edges,
        id_to_idx,
        counts_by_source,
        min_ts,
        max_ts,
    })
}

// ---- Self-contained Barnes-Hut 2D incremental force layout ----

#[derive(Debug, Clone, Copy)]
struct SimBody {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
}

#[derive(Debug, Clone)]
struct QuadCell {
    cx: f64,
    cy: f64,
    half: f64,
    mass: f64,
    com_x: f64,
    com_y: f64,
    body: Option<usize>,
    children: [u32; 4],
}

impl QuadCell {
    fn new(cx: f64, cy: f64, half: f64) -> Self {
        Self {
            cx,
            cy,
            half,
            mass: 0.0,
            com_x: 0.0,
            com_y: 0.0,
            body: None,
            children: [u32::MAX; 4],
        }
    }

    fn is_leaf(&self) -> bool {
        self.children[0] == u32::MAX
            && self.children[1] == u32::MAX
            && self.children[2] == u32::MAX
            && self.children[3] == u32::MAX
    }

    fn quadrant_for(&self, x: f64, y: f64) -> usize {
        let east = usize::from(x >= self.cx);
        let south = usize::from(y >= self.cy);
        (south << 1) | east
    }
}

struct QuadTree {
    cells: Vec<QuadCell>,
    masses: Vec<f64>,
    coords: Vec<(f64, f64)>,
}

impl QuadTree {
    fn build(bodies: &[SimBody], masses: &[f64]) -> Self {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut count = 0usize;

        for n in bodies {
            if n.x.is_finite() && n.y.is_finite() {
                min_x = min_x.min(n.x);
                max_x = max_x.max(n.x);
                min_y = min_y.min(n.y);
                max_y = max_y.max(n.y);
                count += 1;
            }
        }

        let (cx, cy, half) = if count == 0 {
            (0.0, 0.0, 100.0)
        } else {
            let cx = 0.5 * (min_x + max_x);
            let cy = 0.5 * (min_y + max_y);
            let half = (0.5 * (max_x - min_x).max(max_y - min_y)).max(10.0) + 2.0;
            (cx, cy, half)
        };

        let mut tree = Self {
            cells: Vec::with_capacity(count * 2 + 8),
            masses: masses.to_vec(),
            coords: bodies.iter().map(|b| (b.x, b.y)).collect(),
        };
        tree.cells.push(QuadCell::new(cx, cy, half));

        for (i, n) in bodies.iter().enumerate() {
            if n.x.is_finite() && n.y.is_finite() {
                tree.insert(0, i, 0);
            }
        }
        tree
    }

    fn insert(&mut self, cell_idx: usize, body_idx: usize, depth: usize) {
        let (bx, by) = self.coords[body_idx];
        let bm = self.masses[body_idx];
        let new_mass = self.cells[cell_idx].mass + bm;
        if new_mass > 0.0 {
            let old_mass = self.cells[cell_idx].mass;
            self.cells[cell_idx].com_x =
                (self.cells[cell_idx].com_x * old_mass + bx * bm) / new_mass;
            self.cells[cell_idx].com_y =
                (self.cells[cell_idx].com_y * old_mass + by * bm) / new_mass;
        }
        self.cells[cell_idx].mass = new_mass;

        if self.cells[cell_idx].is_leaf() {
            match self.cells[cell_idx].body {
                None => {
                    if depth == 0 || new_mass == bm {
                        self.cells[cell_idx].body = Some(body_idx);
                    }
                    return;
                }
                Some(existing) => {
                    if depth >= BH_MAX_DEPTH {
                        self.cells[cell_idx].body = None;
                        return;
                    }
                    self.cells[cell_idx].body = None;
                    let (ex, ey) = self.coords[existing];
                    let q_ex = self.cells[cell_idx].quadrant_for(ex, ey);
                    let child_ex = self.ensure_child(cell_idx, q_ex);
                    self.insert_fresh(child_ex, existing, depth + 1);

                    let q_new = self.cells[cell_idx].quadrant_for(bx, by);
                    let child_new = self.ensure_child(cell_idx, q_new);
                    self.insert(child_new, body_idx, depth + 1);
                    return;
                }
            }
        }

        let q = self.cells[cell_idx].quadrant_for(bx, by);
        let child = self.ensure_child(cell_idx, q);
        self.insert(child, body_idx, depth + 1);
    }

    fn insert_fresh(&mut self, cell_idx: usize, body_idx: usize, depth: usize) {
        let (bx, by) = self.coords[body_idx];
        let bm = self.masses[body_idx];
        let c = &mut self.cells[cell_idx];
        if c.mass == 0.0 && c.is_leaf() && c.body.is_none() {
            c.mass = bm;
            c.com_x = bx;
            c.com_y = by;
            c.body = Some(body_idx);
        } else {
            self.insert(cell_idx, body_idx, depth);
        }
    }

    fn ensure_child(&mut self, parent_idx: usize, q: usize) -> usize {
        let existing = self.cells[parent_idx].children[q];
        if existing != u32::MAX {
            return existing as usize;
        }
        let p = &self.cells[parent_idx];
        let half = p.half * 0.5;
        let dx = if (q & 1) != 0 { half } else { -half };
        let dy = if (q & 2) != 0 { half } else { -half };
        let child = QuadCell::new(p.cx + dx, p.cy + dy, half);
        let child_idx = self.cells.len();
        self.cells.push(child);
        self.cells[parent_idx].children[q] = child_idx as u32;
        child_idx
    }

    fn repel_force(&self, body_idx: usize, x: f64, y: f64, k_repel: f64) -> (f64, f64) {
        let mut fx = 0.0;
        let mut fy = 0.0;
        let mut stack = Vec::with_capacity(64);
        stack.push(0usize);

        while let Some(ci) = stack.pop() {
            let cell = &self.cells[ci];
            if cell.mass <= 0.0 {
                continue;
            }
            if cell.is_leaf() && cell.body == Some(body_idx) {
                continue;
            }
            let dx = x - cell.com_x;
            let dy = y - cell.com_y;
            let d2 = dx * dx + dy * dy;
            let size = cell.half * 2.0;

            if cell.is_leaf() || (size * size) < (BH_THETA * BH_THETA * d2) {
                if d2 < 1e-8 {
                    let angle = ((body_idx as f64) * 2.399963) % TAU;
                    let scale = k_repel * cell.mass / (BH_SOFTENING_D2 * BH_SOFTENING_D2.sqrt());
                    fx += angle.cos() * scale;
                    fy += angle.sin() * scale;
                } else {
                    let soft = d2.max(BH_SOFTENING_D2);
                    let f = k_repel * cell.mass / (soft * soft.sqrt());
                    fx += dx * f;
                    fy += dy * f;
                }
            } else {
                for &ch in &cell.children {
                    if ch != u32::MAX {
                        stack.push(ch as usize);
                    }
                }
            }
        }
        (fx, fy)
    }
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn unit_rand(seed: u64) -> f64 {
    ((splitmix64(seed) >> 11) as f64) / ((1u64 << 53) as f64)
}

fn source_sector(src: &str) -> usize {
    match src {
        "shared" => 0,
        "claude" => 1,
        "codex" => 2,
        "opencode" => 3,
        "antigravity" => 4,
        _ => 5,
    }
}

pub fn compute_incremental_layout(
    prev_nodes: &[WireGraphNode],
    prev_pos: &[(f64, f64)],
    prev_edges: &[WireGraphEdge],
    new_nodes: &[WireGraphNode],
    new_edges: &[WireGraphEdge],
) -> Vec<(f64, f64)> {
    let n = new_nodes.len();
    if n == 0 {
        return Vec::new();
    }

    // Fast skip when node IDs and edges are unchanged
    if prev_nodes.len() == n
        && prev_pos.len() == n
        && prev_edges.len() == new_edges.len()
        && prev_nodes.iter().zip(new_nodes.iter()).all(|(a, b)| a.id == b.id)
        && prev_edges
            .iter()
            .zip(new_edges.iter())
            .all(|(a, b)| a.source == b.source && a.target == b.target && a.kind == b.kind)
    {
        return prev_pos.to_vec();
    }

    let mut old_map: HashMap<&str, (f64, f64)> = HashMap::with_capacity(prev_nodes.len());
    for (node, &pos) in prev_nodes.iter().zip(prev_pos.iter()) {
        if pos.0.is_finite() && pos.1.is_finite() {
            old_map.insert(node.id.as_str(), pos);
        }
    }

    let is_cold_start = old_map.is_empty();
    let scale = (n as f64).sqrt().max(2.0);
    let mut adj_old_pos: Vec<Vec<(f64, f64)>> = vec![Vec::new(); n];
    if !is_cold_start {
        for e in new_edges {
            if let Some(&pos) = old_map.get(new_nodes[e.target].id.as_str()) {
                adj_old_pos[e.source].push(pos);
            }
            if let Some(&pos) = old_map.get(new_nodes[e.source].id.as_str()) {
                adj_old_pos[e.target].push(pos);
            }
        }
    }

    let mut bodies = Vec::with_capacity(n);
    let mut masses = Vec::with_capacity(n);
    let mut anchored = vec![false; n];
    let mut anchors = vec![(0.0, 0.0); n];

    for (i, node) in new_nodes.iter().enumerate() {
        let (x, y, was_existing) = if let Some(&(ox, oy)) = old_map.get(node.id.as_str()) {
            (ox, oy, true)
        } else if !adj_old_pos[i].is_empty() {
            let cnt = adj_old_pos[i].len() as f64;
            let cx: f64 = adj_old_pos[i].iter().map(|p| p.0).sum::<f64>() / cnt;
            let cy: f64 = adj_old_pos[i].iter().map(|p| p.1).sum::<f64>() / cnt;
            let h = fnv1a_64(&node.id);
            let ang = unit_rand(h ^ 0xA5A5_5A5A) * TAU;
            let jit = 16.0 + unit_rand(h ^ 0x1234_5678) * 18.0;
            (cx + ang.cos() * jit, cy + ang.sin() * jit, false)
        } else {
            let sec = source_sector(&node.source);
            let base_angle = (sec as f64 / 6.0) * TAU;
            let h = fnv1a_64(&node.id);
            let r1 = unit_rand(h ^ 0xA5A5_5A5A);
            let r2 = unit_rand(h ^ 0x1234_5678);
            let angle = base_angle + (r1 - 0.5) * 0.95;
            let radius = if node.total_degree == 0 {
                (75.0 + scale * 16.0) * (0.82 + 0.36 * r2)
            } else {
                let hub_factor = 1.0 / (1.0 + (node.total_degree as f64).ln());
                (28.0 + scale * 12.0) * hub_factor * (0.45 + 0.85 * r2)
            };
            (angle.cos() * radius, angle.sin() * radius, false)
        };

        anchored[i] = was_existing;
        anchors[i] = (x, y);
        bodies.push(SimBody {
            x,
            y,
            vx: 0.0,
            vy: 0.0,
        });
        masses.push(1.0 + (node.total_degree as f64).ln_1p() * 0.15);
    }

    let (mut alpha, steps) = if is_cold_start {
        (1.0_f64, 110usize)
    } else {
        (0.24_f64, 32usize)
    };

    let center_strength = 0.06_f64;
    let repel_strength = 260.0_f64;
    let link_strength = 0.35_f64;
    let link_distance = 65.0_f64;
    let damping = 0.86_f64;

    let mut fx = vec![0.0_f64; n];
    let mut fy = vec![0.0_f64; n];

    for _ in 0..steps {
        if alpha < 0.004 {
            break;
        }
        fx.fill(0.0);
        fy.fill(0.0);

        let tree = QuadTree::build(&bodies, &masses);
        let k_repel = repel_strength * 35.0 * alpha;

        for i in 0..n {
            let b = &bodies[i];
            let (rx, ry) = tree.repel_force(i, b.x, b.y, k_repel);
            fx[i] += rx - b.x * center_strength * alpha;
            fy[i] += ry - b.y * center_strength * alpha;
            if anchored[i] {
                // Soft anchor spring keeps existing layout stable while accommodating additions.
                fx[i] += (anchors[i].0 - b.x) * 0.18;
                fy[i] += (anchors[i].1 - b.y) * 0.18;
            }
        }

        for e in new_edges {
            let (sa, sb) = (bodies[e.source], bodies[e.target]);
            let dx = sb.x - sa.x;
            let dy = sb.y - sa.y;
            let dist = (dx * dx + dy * dy).sqrt().max(0.01);
            let target_len = match e.kind {
                WireEdgeKind::Correction => link_distance * 0.68,
                WireEdgeKind::Related => link_distance * 1.32,
                WireEdgeKind::Project => link_distance * 1.45,
                _ => link_distance,
            };
            let k_mult = match e.kind {
                WireEdgeKind::Correction => 1.5,
                WireEdgeKind::Related => 0.45,
                WireEdgeKind::Project => 0.35,
                _ => 1.0,
            };
            let pull = (dist - target_len) / dist * link_strength * k_mult * alpha;
            let px = dx * pull;
            let py = dy * pull;
            fx[e.source] += px;
            fy[e.source] += py;
            fx[e.target] -= px;
            fy[e.target] -= py;
        }

        for (i, b) in bodies.iter_mut().enumerate() {
            b.vx = (b.vx + fx[i]) * damping;
            b.vy = (b.vy + fy[i]) * damping;
            let sp = (b.vx * b.vx + b.vy * b.vy).sqrt();
            if sp > BH_MAX_SPEED {
                let s = BH_MAX_SPEED / sp;
                b.vx *= s;
                b.vy *= s;
            }
            b.x += b.vx;
            b.y += b.vy;
        }

        alpha *= BH_ALPHA_DECAY;
    }

    bodies.into_iter().map(|b| (b.x, b.y)).collect()
}

// ---- Live pulse, recall tailing & diff tracking ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseKind {
    Added,
    Updated,
    Recalled,
}

#[derive(Debug, Clone)]
pub struct LivePulse {
    pub node_id: String,
    pub kind: PulseKind,
    pub agent: String,
    pub started_at: Instant,
}

#[derive(Debug, Clone)]
pub struct ActivityNotice {
    pub label: String,
    pub kind: PulseKind,
    pub agent: String,
    pub at: Instant,
}

pub fn diff_graph_nodes(
    prev: &[WireGraphNode],
    next: &[WireGraphNode],
    now: Instant,
) -> (Vec<LivePulse>, Option<ActivityNotice>) {
    if prev.is_empty() {
        return (Vec::new(), None);
    }
    let prev_updated: HashMap<&str, f64> =
        prev.iter().map(|n| (n.id.as_str(), n.updated)).collect();
    let mut pulses = Vec::new();
    let mut added_titles: Vec<(String, String)> = Vec::new();
    let mut updated_titles: Vec<(String, String)> = Vec::new();

    for node in next {
        if node.node_kind != WireNodeKind::Doc {
            continue;
        }
        match prev_updated.get(node.id.as_str()) {
            None => {
                pulses.push(LivePulse {
                    node_id: node.id.clone(),
                    kind: PulseKind::Added,
                    agent: node.source.clone(),
                    started_at: now,
                });
                added_titles.push((node.title.clone(), node.source.clone()));
            }
            Some(&old_u) if node.updated > old_u + 0.5 => {
                pulses.push(LivePulse {
                    node_id: node.id.clone(),
                    kind: PulseKind::Updated,
                    agent: node.source.clone(),
                    started_at: now,
                });
                updated_titles.push((node.title.clone(), node.source.clone()));
            }
            _ => {}
        }
    }

    let notice = if let Some((title, src)) = added_titles.first() {
        let label = if added_titles.len() == 1 {
            format!("✦ 新規記憶: {title}")
        } else {
            format!("✦ 新規記憶 {} 件: {title}", added_titles.len())
        };
        Some(ActivityNotice {
            label,
            kind: PulseKind::Added,
            agent: src.clone(),
            at: now,
        })
    } else if let Some((title, src)) = updated_titles.first() {
        let label = if updated_titles.len() == 1 {
            format!("↻ 記憶を更新: {title}")
        } else {
            format!("↻ 記憶を更新 {} 件: {title}", updated_titles.len())
        };
        Some(ActivityNotice {
            label,
            kind: PulseKind::Updated,
            agent: src.clone(),
            at: now,
        })
    } else {
        None
    };

    if pulses.len() > MAX_ACTIVE_PULSES {
        pulses.truncate(MAX_ACTIVE_PULSES);
    }

    (pulses, notice)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallLogEvent {
    pub agent: String,
    pub doc_ids: Vec<String>,
}

/// Parses appended lines from `recall.log` (`<iso_ts>\t<agent>\t<doc_id>:<score>[,...]`).
/// Note: `doc_id` itself contains colons (e.g. `shared:agent-memory-manager-app:0.70`),
/// so the trailing score is split off using `rsplit_once(':')`.
pub fn parse_recall_log_chunk(chunk: &str) -> Vec<RecallLogEvent> {
    let mut events = Vec::new();
    for line in chunk.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let _ts = parts.next();
        let Some(agent) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        let mut doc_ids = Vec::new();
        for token in rest.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()) {
            let doc_id = match token.rsplit_once(':') {
                Some((id, score_s)) if !id.is_empty() && score_s.parse::<f32>().is_ok() => id,
                _ => token,
            };
            if !doc_id.is_empty() {
                doc_ids.push(doc_id.to_string());
            }
        }
        if !doc_ids.is_empty() {
            events.push(RecallLogEvent {
                agent: agent.trim().to_string(),
                doc_ids,
            });
        }
    }
    events
}

// ---- Path resolution, Inotify, and Lightweight Fingerprinting ----

const MAX_CUSTOM_WATCH_DIRS: usize = 24;

#[derive(Deserialize, Default)]
#[serde(default)]
struct StorageConfigSnapshot {
    data_dir: Option<String>,
    custom_sources: Vec<StorageCustomSourceSnapshot>,
}

#[derive(Deserialize)]
struct StorageCustomSourceSnapshot {
    path: String,
    #[serde(default = "default_true_flag")]
    enabled: bool,
}

fn default_true_flag() -> bool {
    true
}

fn expand_tilde_path(raw: &str, home_dir: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return Some(home_dir.to_path_buf());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return Some(home_dir.join(rest));
    }
    Some(PathBuf::from(trimmed))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MemoryPaths {
    home: PathBuf,
    data: PathBuf,
    cache: PathBuf,
    config_dir: PathBuf,
    custom_dirs: Vec<PathBuf>,
}

impl MemoryPaths {
    fn resolve() -> Self {
        let env_home = PathBuf::from(
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "/tmp".to_string()),
        );
        let env_sources = std::env::var("AGENT_MEMORY_SOURCES_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let env_data = std::env::var("AGENT_MEMORY_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let env_cache = std::env::var("AGENT_MEMORY_CACHE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let env_storage_cfg = std::env::var("AGENT_MEMORY_STORAGE_CONFIG")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self::resolve_from(
            &env_home,
            env_sources.as_deref(),
            env_data.as_deref(),
            env_cache.as_deref(),
            env_storage_cfg.as_deref(),
        )
    }

    fn resolve_from(
        env_home: &Path,
        env_sources: Option<&Path>,
        env_data: Option<&Path>,
        env_cache: Option<&Path>,
        env_storage_cfg: Option<&Path>,
    ) -> Self {
        let home = env_sources
            .map(Path::to_path_buf)
            .unwrap_or_else(|| env_home.to_path_buf());
        let cache = env_cache
            .map(Path::to_path_buf)
            .unwrap_or_else(|| env_home.join(".cache/agent-memory"));
        let storage_cfg_path = env_storage_cfg
            .map(Path::to_path_buf)
            .unwrap_or_else(|| env_home.join(".config/agent-memory/storage.json"));
        let config_dir = storage_cfg_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| env_home.join(".config/agent-memory"));

        let parsed_cfg: StorageConfigSnapshot = fs::read_to_string(&storage_cfg_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let configured_data = parsed_cfg
            .data_dir
            .as_deref()
            .and_then(|raw| expand_tilde_path(raw, env_home));
        let data = env_data
            .map(Path::to_path_buf)
            .or(configured_data)
            .unwrap_or_else(|| env_home.join(".local/share/agent-memory"));

        let mut custom_dirs = Vec::new();
        let mut seen = HashSet::new();
        for src in parsed_cfg.custom_sources {
            if !src.enabled {
                continue;
            }
            if let Some(p) = expand_tilde_path(&src.path, env_home) {
                if seen.insert(p.clone()) {
                    custom_dirs.push(p);
                    if custom_dirs.len() >= MAX_CUSTOM_WATCH_DIRS {
                        break;
                    }
                }
            }
        }

        Self {
            home,
            data,
            cache,
            config_dir,
            custom_dirs,
        }
    }

    fn notes_dir(&self) -> PathBuf {
        self.data.join("notes")
    }

    fn state_dir(&self) -> PathBuf {
        self.cache.join("state")
    }

    fn recall_log(&self) -> PathBuf {
        self.state_dir().join("recall.log")
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![
            self.config_dir.clone(),
            self.data.clone(),
            self.notes_dir(),
            self.cache.clone(),
            self.state_dir(),
            self.home.join(".claude/projects"),
            self.home.join(".codex"),
            self.home.join(".codex/memories"),
            self.home.join(".codex/memories_v2"),
            self.home.join(".local/share/opencode"),
            self.home.join(".gemini/antigravity"),
            self.home.join(".gemini/antigravity/brain"),
            self.home.join(".gemini/antigravity/knowledge"),
            self.home.join(".gemini/antigravity-cli"),
        ];
        roots.extend(self.custom_dirs.iter().cloned());
        roots
    }
}

#[derive(Default)]
struct InotifyBatch {
    any_recall: bool,
    any_memory_change: bool,
    need_resync_watches: bool,
}

struct InotifyWatcher {
    fd: RawFd,
    path_to_wd: HashMap<PathBuf, i32>,
    wd_to_path: HashMap<i32, PathBuf>,
    state_dir: PathBuf,
    cache_dir: PathBuf,
    config_dir: PathBuf,
}

impl InotifyWatcher {
    fn new(paths: &MemoryPaths) -> Option<Self> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let mut w = Self {
            fd,
            path_to_wd: HashMap::new(),
            wd_to_path: HashMap::new(),
            state_dir: paths.state_dir(),
            cache_dir: paths.cache.clone(),
            config_dir: paths.config_dir.clone(),
        };
        w.sync_watches(paths);
        Some(w)
    }

    fn add_watch(&mut self, dir: &Path) {
        if self.path_to_wd.contains_key(dir) || !dir.is_dir() {
            return;
        }
        if self.path_to_wd.len() >= 160 {
            return;
        }
        let Ok(cpath) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else {
            return;
        };
        let mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_TO
            | libc::IN_MOVED_FROM
            | libc::IN_CLOSE_WRITE
            | libc::IN_MODIFY;
        let wd = unsafe { libc::inotify_add_watch(self.fd, cpath.as_ptr(), mask) };
        if wd >= 0 {
            self.path_to_wd.insert(dir.to_path_buf(), wd);
            self.wd_to_path.insert(wd, dir.to_path_buf());
        }
    }

    fn sync_watches(&mut self, paths: &MemoryPaths) {
        for root in paths.watch_roots() {
            self.add_watch(&root);
        }
        // Watch one-level subdirectories under Claude projects and Antigravity brain
        let claude_proj = paths.home.join(".claude/projects");
        if let Ok(rd) = fs::read_dir(&claude_proj) {
            for entry in rd.flatten().take(48) {
                let p = entry.path();
                if p.is_dir() {
                    let mem = p.join("memory");
                    if mem.is_dir() {
                        self.add_watch(&mem);
                    } else {
                        self.add_watch(&p);
                    }
                }
            }
        }
        let agy_brain = paths.home.join(".gemini/antigravity/brain");
        if let Ok(rd) = fs::read_dir(&agy_brain) {
            for entry in rd.flatten().take(48) {
                let p = entry.path();
                if p.is_dir() {
                    self.add_watch(&p);
                }
            }
        }
    }

    fn poll_events(&mut self, timeout_ms: i32) -> InotifyBatch {
        let mut batch = InotifyBatch::default();
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            return batch;
        }
        self.read_available(&mut batch);
        batch
    }

    fn drain(&mut self) {
        let mut discard = InotifyBatch::default();
        self.read_available(&mut discard);
    }

    fn read_available(&mut self, batch: &mut InotifyBatch) {
        let mut buf = [0u8; 8192];
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let n = n as usize;
            let hdr_sz = std::mem::size_of::<libc::inotify_event>();
            let mut off = 0usize;
            while off + hdr_sz <= n {
                let ev: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(buf[off..].as_ptr().cast()) };
                let name_len = ev.len as usize;
                let end = (off + hdr_sz + name_len).min(n);
                let name = if name_len > 0 && off + hdr_sz < end {
                    let raw_name = &buf[off + hdr_sz..end];
                    let nul = raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len());
                    std::str::from_utf8(&raw_name[..nul]).unwrap_or("")
                } else {
                    ""
                };
                off += hdr_sz + name_len;

                if (ev.mask & libc::IN_ISDIR) != 0 && (ev.mask & (libc::IN_CREATE | libc::IN_MOVED_TO)) != 0 {
                    batch.need_resync_watches = true;
                }

                let dir = self.wd_to_path.get(&ev.wd);
                if dir.is_some_and(|d| d == &self.config_dir) {
                    if name == "storage.json" {
                        batch.any_memory_change = true;
                        batch.need_resync_watches = true;
                    }
                    continue;
                }
                if dir.is_some_and(|d| d == &self.state_dir) {
                    if name == "recall.log" {
                        batch.any_recall = true;
                    }
                    continue;
                }
                if dir.is_some_and(|d| d == &self.cache_dir) && name.starts_with("index.sqlite") {
                    // Any external write to index.sqlite triggers a lightweight reload,
                    // while our own refreshes drain inotify afterwards.
                    batch.any_memory_change = true;
                    continue;
                }
                if !name.ends_with(".tmp") && !name.starts_with('.') {
                    batch.any_memory_change = true;
                } else if name.ends_with(".md") || name.ends_with(".sqlite") {
                    batch.any_memory_change = true;
                }
            }
        }
    }
}

impl Drop for InotifyWatcher {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
    }
}

fn mix_meta_hash(hash: &mut u64, p: &Path) {
    if let Ok(meta) = fs::metadata(p) {
        *hash ^= fnv1a_64(&p.to_string_lossy());
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        *hash ^= mtime ^ meta.len().rotate_left(17);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

fn compute_memory_fingerprint(paths: &MemoryPaths) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for root in paths.watch_roots() {
        if root == paths.state_dir() {
            continue;
        }
        mix_meta_hash(&mut h, &root);
        if let Ok(rd) = fs::read_dir(&root) {
            for entry in rd.flatten().take(96) {
                let p = entry.path();
                if p.file_name().and_then(|s| s.to_str()) == Some("recall.log") {
                    continue;
                }
                mix_meta_hash(&mut h, &p);
            }
        }
    }
    let claude_proj = paths.home.join(".claude/projects");
    if let Ok(rd) = fs::read_dir(&claude_proj) {
        for entry in rd.flatten().take(48) {
            let mem = entry.path().join("memory");
            if mem.is_dir() {
                mix_meta_hash(&mut h, &mem);
                if let Ok(mrd) = fs::read_dir(&mem) {
                    for me in mrd.flatten().take(48) {
                        mix_meta_hash(&mut h, &me.path());
                    }
                }
            }
        }
    }
    let agy_brain = paths.home.join(".gemini/antigravity/brain");
    if let Ok(rd) = fs::read_dir(&agy_brain) {
        for entry in rd.flatten().take(48) {
            let p = entry.path();
            if p.is_dir() {
                mix_meta_hash(&mut h, &p);
            }
        }
    }
    mix_meta_hash(&mut h, &paths.cache.join("index.sqlite"));
    mix_meta_hash(&mut h, &paths.cache.join("index.sqlite-wal"));
    h
}

fn resolve_agent_memory_bin() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("agent-memory");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let fallback = PathBuf::from("/run/current-system/sw/bin/agent-memory");
    if fallback.is_file() {
        Some(fallback)
    } else {
        None
    }
}

fn fetch_graph_json_via_cli() -> Result<ParsedGraphData, String> {
    let bin = resolve_agent_memory_bin()
        .ok_or_else(|| "agent-memory コマンドが見つかりません".to_string())?;
    let mut child = Command::new(&bin)
        .args(["graph", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("agent-memory 起動失敗: {e}"))?;
    let stdout_h = child.stdout.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = r.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_h = child.stderr.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = r.read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("agent-memory graph がタイムアウトしました (10s)".to_string());
            }
            Err(e) => return Err(format!("agent-memory 待機失敗: {e}")),
        }
    };
    let stdout = stdout_h.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = stderr_h.and_then(|h| h.join().ok()).unwrap_or_default();
    if !status.success() {
        let stderr_s = String::from_utf8_lossy(&stderr);
        return Err(format!(
            "agent-memory graph 終了コード {:?}: {}",
            status.code(),
            stderr_s.trim()
        ));
    }
    parse_graph_json_bytes(&stdout)
}

// ---- Shared Multi-Widget / Multi-Monitor Hub ----

#[derive(Debug, Clone)]
pub struct GraphSnapshotData {
    pub revision: u64,
    pub nodes: Vec<WireGraphNode>,
    pub edges: Vec<WireGraphEdge>,
    pub id_to_idx: HashMap<String, usize>,
    pub positions: Vec<(f64, f64)>,
    pub counts_by_source: [usize; 5],
    pub min_ts: f64,
    pub max_ts: f64,
    pub pulses: Vec<LivePulse>,
    pub last_activity: Option<ActivityNotice>,
    pub last_updated: Option<DateTime<Local>>,
    pub last_error: Option<String>,
    pub fetching: bool,
}

impl Default for GraphSnapshotData {
    fn default() -> Self {
        Self {
            revision: 0,
            nodes: Vec::new(),
            edges: Vec::new(),
            id_to_idx: HashMap::new(),
            positions: Vec::new(),
            counts_by_source: [0; 5],
            min_ts: 0.0,
            max_ts: 0.0,
            pulses: Vec::new(),
            last_activity: None,
            last_updated: None,
            last_error: None,
            fetching: false,
        }
    }
}

struct HubState {
    active_widgets: usize,
    worker_started: bool,
    force_refresh: bool,
    snapshot: Arc<GraphSnapshotData>,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            active_widgets: 0,
            worker_started: false,
            force_refresh: false,
            snapshot: Arc::new(GraphSnapshotData::default()),
        }
    }
}

struct MemoryGraphHub {
    revision: AtomicU64,
    state: Mutex<HubState>,
    cvar: Condvar,
}

static GRAPH_HUB: OnceLock<MemoryGraphHub> = OnceLock::new();

fn hub() -> &'static MemoryGraphHub {
    GRAPH_HUB.get_or_init(|| MemoryGraphHub {
        revision: AtomicU64::new(0),
        state: Mutex::new(HubState::default()),
        cvar: Condvar::new(),
    })
}

pub struct MemoryGraphLease {
    _private: (),
}

impl Drop for MemoryGraphLease {
    fn drop(&mut self) {
        let h = hub();
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        st.active_widgets = st.active_widgets.saturating_sub(1);
    }
}

pub fn register_widget_lease() -> MemoryGraphLease {
    let h = hub();
    let mut bump = false;
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        let was_inactive = st.active_widgets == 0;
        st.active_widgets += 1;
        if !st.worker_started {
            st.worker_started = true;
            std::thread::Builder::new()
                .name("ringo-mgraph-watch".to_string())
                .spawn(worker_loop)
                .ok();
        }
        if was_inactive || st.snapshot.last_updated.is_none() {
            st.force_refresh = true;
            let mut next_snap = (*st.snapshot).clone();
            next_snap.fetching = true;
            let rev = h.revision.load(Ordering::Acquire) + 1;
            next_snap.revision = rev;
            st.snapshot = Arc::new(next_snap);
            bump = true;
        }
        h.cvar.notify_all();
    }
    if bump {
        h.revision.fetch_add(1, Ordering::Release);
    }
    MemoryGraphLease { _private: () }
}

pub fn request_refresh_now() {
    let h = hub();
    let mut bump = false;
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.active_widgets > 0 {
            st.force_refresh = true;
            if !st.snapshot.fetching {
                let mut next_snap = (*st.snapshot).clone();
                next_snap.fetching = true;
                next_snap.revision = h.revision.load(Ordering::Acquire) + 1;
                st.snapshot = Arc::new(next_snap);
                bump = true;
            }
            h.cvar.notify_all();
        }
    }
    if bump {
        h.revision.fetch_add(1, Ordering::Release);
    }
}

pub fn hub_revision() -> u64 {
    hub().revision.load(Ordering::Acquire)
}

pub fn current_snapshot() -> Arc<GraphSnapshotData> {
    let h = hub();
    let st = h.state.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(&st.snapshot)
}

const MAX_RECALL_TAIL_BYTES: u64 = 512 * 1024;

fn read_recall_tail(path: &Path, offset: &mut u64) -> Vec<RecallLogEvent> {
    let Ok(meta) = fs::metadata(path) else {
        *offset = 0;
        return Vec::new();
    };
    let len = meta.len();
    if len < *offset {
        *offset = 0;
    }
    if len == *offset {
        return Vec::new();
    }
    // Cap unread tail window to 512 KiB so bursts never allocate unbounded memory.
    if len - *offset > MAX_RECALL_TAIL_BYTES {
        *offset = len - MAX_RECALL_TAIL_BYTES;
    }
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    if f.seek(SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity((len - *offset).min(65536) as usize);
    if f.take(MAX_RECALL_TAIL_BYTES).read_to_end(&mut buf).is_err() || buf.is_empty() {
        return Vec::new();
    }
    let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
        return Vec::new();
    };
    let slice = &buf[..=last_nl];
    *offset += slice.len() as u64;
    let text = String::from_utf8_lossy(slice);
    parse_recall_log_chunk(&text)
}

fn worker_loop() {
    let h = hub();
    let mut paths = MemoryPaths::resolve();
    let mut watcher = InotifyWatcher::new(&paths);
    let mut recall_offset: u64 = fs::metadata(paths.recall_log())
        .map(|m| m.len())
        .unwrap_or(0);
    let mut last_fp: u64 = 0;
    let mut pending_since: Option<Instant> = None;
    let mut last_refresh_at: Option<Instant> = None;
    let mut last_fp_poll = Instant::now();
    let mut backoff_idx: usize = 0;
    let mut next_retry_at: Option<Instant> = None;

    loop {
        let force_now = {
            let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.active_widgets == 0 {
                pending_since = None;
                st = h.cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                // Re-sync tail offset & fingerprint on wake-up so stale idle edits don't pulse.
                paths = MemoryPaths::resolve();
                recall_offset = fs::metadata(paths.recall_log())
                    .map(|m| m.len())
                    .unwrap_or(0);
                if let Some(ref mut w) = watcher {
                    w.sync_watches(&paths);
                    w.drain();
                }
            }
            if st.force_refresh {
                st.force_refresh = false;
                true
            } else {
                false
            }
        };

        if force_now {
            paths = MemoryPaths::resolve();
            if let Some(ref mut w) = watcher {
                w.sync_watches(&paths);
            }
            next_retry_at = None;
            backoff_idx = 0;
            pending_since = None;
        }

        // Wait briefly on inotify or sleep 250ms before checking timers/fingerprint
        let batch = if !force_now {
            if let Some(ref mut w) = watcher {
                let wait_ms = if pending_since.is_some() { 150 } else { 350 };
                let b = w.poll_events(wait_ms);
                if b.need_resync_watches {
                    paths = MemoryPaths::resolve();
                    w.sync_watches(&paths);
                }
                b
            } else {
                std::thread::sleep(Duration::from_millis(350));
                InotifyBatch::default()
            }
        } else {
            InotifyBatch::default()
        };

        let pressure =
            ringo_ipc::PressureLevel::from_u8(crate::sysinfo::current_pressure_level_u8());
        let locked = crate::sysinfo::is_screen_locked();
        let occluded = crate::widgets::is_desktop_occluded();
        let skip_fallback_fp = locked || pressure == ringo_ipc::PressureLevel::Critical;
        let fallback_interval = if occluded || pressure == ringo_ipc::PressureLevel::Elevated {
            Duration::from_secs(12)
        } else {
            FALLBACK_POLL_INTERVAL
        };

        // Fast-path recall.log check
        let recall_events = if batch.any_recall
            || (!skip_fallback_fp && last_fp_poll.elapsed() >= fallback_interval)
        {
            read_recall_tail(&paths.recall_log(), &mut recall_offset)
        } else {
            Vec::new()
        };

        let mut unknown_recalled_doc = false;
        if !recall_events.is_empty() {
            let now = Instant::now();
            let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut next_snap = (*st.snapshot).clone();
            next_snap.pulses.retain(|p| now.duration_since(p.started_at).as_secs_f64() < PULSE_DURATION_SECS);
            let mut latest_notice: Option<ActivityNotice> = None;

            for ev in &recall_events {
                for doc_id in &ev.doc_ids {
                    if !next_snap.id_to_idx.contains_key(doc_id) {
                        unknown_recalled_doc = true;
                    }
                    next_snap.pulses.push(LivePulse {
                        node_id: doc_id.clone(),
                        kind: PulseKind::Recalled,
                        agent: ev.agent.clone(),
                        started_at: now,
                    });
                    let title = next_snap
                        .id_to_idx
                        .get(doc_id)
                        .and_then(|&idx| next_snap.nodes.get(idx))
                        .map(|n| n.title.as_str())
                        .unwrap_or(doc_id.as_str());
                    latest_notice = Some(ActivityNotice {
                        label: format!("⚡ {} 想起: {title}", source_short_label(&ev.agent)),
                        kind: PulseKind::Recalled,
                        agent: ev.agent.clone(),
                        at: now,
                    });
                }
            }
            if next_snap.pulses.len() > MAX_ACTIVE_PULSES {
                let drop_n = next_snap.pulses.len() - MAX_ACTIVE_PULSES;
                next_snap.pulses.drain(0..drop_n);
            }
            if let Some(notice) = latest_notice {
                next_snap.last_activity = Some(notice);
            }
            let rev = h.revision.fetch_add(1, Ordering::AcqRel) + 1;
            next_snap.revision = rev;
            st.snapshot = Arc::new(next_snap);
        }

        if batch.any_memory_change || unknown_recalled_doc {
            pending_since.get_or_insert_with(Instant::now);
        } else if !skip_fallback_fp && last_fp_poll.elapsed() >= fallback_interval {
            last_fp_poll = Instant::now();
            paths = MemoryPaths::resolve();
            if let Some(ref mut w) = watcher {
                w.sync_watches(&paths);
            }
            let fp = compute_memory_fingerprint(&paths);
            if last_fp != 0 && fp != last_fp {
                pending_since.get_or_insert_with(Instant::now);
            }
            last_fp = fp;
        }

        let due_debounce = pending_since.is_some_and(|t| {
            t.elapsed() >= DEBOUNCE_WINDOW
                && last_refresh_at.is_none_or(|lr| lr.elapsed() >= MIN_AUTO_REFRESH_COOLDOWN)
                && next_retry_at.is_none_or(|nr| Instant::now() >= nr)
        });
        let due_retry = next_retry_at.is_some_and(|nr| Instant::now() >= nr);

        if !force_now && !due_debounce && !due_retry {
            continue;
        }

        pending_since = None;
        next_retry_at = None;

        // Mark fetching if initial load or forced
        {
            let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.snapshot.fetching {
                let mut next_snap = (*st.snapshot).clone();
                next_snap.fetching = true;
                next_snap.revision = h.revision.fetch_add(1, Ordering::AcqRel) + 1;
                st.snapshot = Arc::new(next_snap);
            }
        }

        let res = fetch_graph_json_via_cli();
        let now = Instant::now();
        last_refresh_at = Some(now);

        // CRITICAL: Refresh fingerprint & drain inotify AFTER `agent-memory graph --json`
        // finishes so its own `index.sqlite` / `-wal` refresh never triggers a feedback loop!
        last_fp = compute_memory_fingerprint(&paths);
        last_fp_poll = now;
        if let Some(ref mut w) = watcher {
            w.drain();
        }

        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        let prev = Arc::clone(&st.snapshot);
        match res {
            Ok(parsed) => {
                backoff_idx = 0;
                let (mut new_pulses, new_notice) =
                    diff_graph_nodes(&prev.nodes, &parsed.nodes, now);
                let positions = compute_incremental_layout(
                    &prev.nodes,
                    &prev.positions,
                    &prev.edges,
                    &parsed.nodes,
                    &parsed.edges,
                );
                let mut pulses: Vec<LivePulse> = prev
                    .pulses
                    .iter()
                    .filter(|p| now.duration_since(p.started_at).as_secs_f64() < PULSE_DURATION_SECS)
                    .cloned()
                    .collect();
                pulses.append(&mut new_pulses);
                if pulses.len() > MAX_ACTIVE_PULSES {
                    let drop_n = pulses.len() - MAX_ACTIVE_PULSES;
                    pulses.drain(0..drop_n);
                }
                let last_activity = new_notice.or_else(|| {
                    prev.last_activity
                        .as_ref()
                        .filter(|a| now.duration_since(a.at).as_secs() < ACTIVITY_BANNER_SECS)
                        .cloned()
                });
                let rev = h.revision.fetch_add(1, Ordering::AcqRel) + 1;
                st.snapshot = Arc::new(GraphSnapshotData {
                    revision: rev,
                    nodes: parsed.nodes,
                    edges: parsed.edges,
                    id_to_idx: parsed.id_to_idx,
                    positions,
                    counts_by_source: parsed.counts_by_source,
                    min_ts: parsed.min_ts,
                    max_ts: parsed.max_ts,
                    pulses,
                    last_activity,
                    last_updated: Some(Local::now()),
                    last_error: None,
                    fetching: false,
                });
            }
            Err(err) => {
                let wait = ERROR_BACKOFF_SECS
                    .get(backoff_idx)
                    .copied()
                    .unwrap_or(60);
                backoff_idx = (backoff_idx + 1).min(ERROR_BACKOFF_SECS.len() - 1);
                next_retry_at = Some(now + Duration::from_secs(wait));

                let mut next_snap = (*prev).clone();
                next_snap.fetching = false;
                next_snap.last_error = Some(err);
                next_snap.revision = h.revision.fetch_add(1, Ordering::AcqRel) + 1;
                st.snapshot = Arc::new(next_snap);
            }
        }
    }
}

// ---- Graph Filtering, Colors, Camera & Hit Testing ----

fn source_rgb(src: &str, dark: bool) -> (f64, f64, f64) {
    match (src, dark) {
        ("shared", false) => (52.0 / 255.0, 199.0 / 255.0, 89.0 / 255.0),
        ("shared", true) => (48.0 / 255.0, 209.0 / 255.0, 88.0 / 255.0),
        ("claude", false) => (1.0, 149.0 / 255.0, 0.0),
        ("claude", true) => (1.0, 159.0 / 255.0, 10.0 / 255.0),
        ("codex", false) => (0.0, 122.0 / 255.0, 1.0),
        ("codex", true) => (10.0 / 255.0, 132.0 / 255.0, 1.0),
        ("opencode", false) => (175.0 / 255.0, 82.0 / 255.0, 222.0 / 255.0),
        ("opencode", true) => (191.0 / 255.0, 90.0 / 255.0, 242.0 / 255.0),
        ("antigravity", false) => (50.0 / 255.0, 173.0 / 255.0, 230.0 / 255.0),
        ("antigravity", true) => (100.0 / 255.0, 210.0 / 255.0, 1.0),
        ("external", false) => (48.0 / 255.0, 176.0 / 255.0, 199.0 / 255.0),
        ("external", true) => (64.0 / 255.0, 200.0 / 255.0, 224.0 / 255.0),
        ("project", false) => (1.0, 59.0 / 255.0, 48.0 / 255.0),
        ("project", true) => (1.0, 69.0 / 255.0, 58.0 / 255.0),
        _ => (142.0 / 255.0, 142.0 / 255.0, 147.0 / 255.0),
    }
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h % 360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = if hp < 1.0 {
        (c, x, 0.0)
    } else if hp < 2.0 {
        (x, c, 0.0)
    } else if hp < 3.0 {
        (0.0, c, x)
    } else if hp < 4.0 {
        (0.0, x, c)
    } else if hp < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c * 0.5;
    (r1 + m, g1 + m, b1 + m)
}

fn project_rgb(pkey: &str, dark: bool) -> (f64, f64, f64) {
    if pkey.is_empty() {
        return (0.56, 0.56, 0.58);
    }
    let mut hash = 2166136261u32;
    for b in pkey.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let hue = (hash % 360) as f64;
    if dark {
        hsl_to_rgb(hue, 0.72, 0.62)
    } else {
        hsl_to_rgb(hue, 0.68, 0.46)
    }
}

fn recency_rgb(updated: f64, min_ts: f64, max_ts: f64, dark: bool) -> (f64, f64, f64) {
    if updated <= 0.0 || max_ts <= min_ts {
        return (0.56, 0.56, 0.58);
    }
    let t = ((updated - min_ts) / (max_ts - min_ts)).clamp(0.0, 1.0);
    let (r0, g0, b0) = if dark { (0.36, 0.46, 0.78) } else { (0.28, 0.39, 0.68) };
    let (r1, g1, b1) = if dark { (0.20, 0.84, 0.50) } else { (0.14, 0.72, 0.40) };
    (r0 + (r1 - r0) * t, g0 + (g1 - g0) * t, b0 + (b1 - b0) * t)
}

fn node_color(
    node: &WireGraphNode,
    mode: MemoryGraphColorMode,
    dark: bool,
    min_ts: f64,
    max_ts: f64,
) -> (f64, f64, f64) {
    if node.node_kind != WireNodeKind::Doc {
        return source_rgb(&node.source, dark);
    }
    match mode {
        MemoryGraphColorMode::Source => source_rgb(&node.source, dark),
        MemoryGraphColorMode::Project => project_rgb(&node.project_key, dark),
        MemoryGraphColorMode::Recency => recency_rgb(node.updated, min_ts, max_ts, dark),
    }
}

fn pulse_rgb(kind: PulseKind, dark: bool) -> (f64, f64, f64) {
    match (kind, dark) {
        (PulseKind::Added, _) => (48.0 / 255.0, 209.0 / 255.0, 88.0 / 255.0),
        (PulseKind::Updated, true) => (1.0, 214.0 / 255.0, 10.0 / 255.0),
        (PulseKind::Updated, false) => (220.0 / 255.0, 145.0 / 255.0, 0.0),
        (PulseKind::Recalled, true) => (100.0 / 255.0, 210.0 / 255.0, 1.0),
        (PulseKind::Recalled, false) => (10.0 / 255.0, 132.0 / 255.0, 1.0),
    }
}

fn edge_allowed(e: &WireGraphEdge, cfg: &MemoryGraphConfig) -> bool {
    match e.kind {
        WireEdgeKind::Related => cfg.show_related,
        WireEdgeKind::Project => false,
        _ => true,
    }
}

pub fn compute_active_mask(snap: &GraphSnapshotData, cfg: &MemoryGraphConfig) -> Vec<bool> {
    let n = snap.nodes.len();
    let mut active = vec![false; n];
    for (i, node) in snap.nodes.iter().enumerate() {
        active[i] = match node.node_kind {
            WireNodeKind::Doc => cfg.source_enabled(&node.source),
            WireNodeKind::Unresolved | WireNodeKind::Project => false,
        };
    }
    if !cfg.show_orphans {
        let mut deg = vec![0usize; n];
        for e in &snap.edges {
            if edge_allowed(e, cfg) && active[e.source] && active[e.target] {
                deg[e.source] += 1;
                deg[e.target] += 1;
            }
        }
        for i in 0..n {
            if deg[i] == 0 {
                active[i] = false;
            }
        }
    }
    active
}

fn node_screen_radius(node: &WireGraphNode, zoom: f64, canvas_min_dim: f64) -> f64 {
    let compact_scale = (canvas_min_dim / 260.0).clamp(0.55, 1.0);
    let base = 3.2 + (node.total_degree as f64).ln_1p() * 1.7;
    (base * compact_scale * zoom.powf(0.58)).clamp(2.0, 18.0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct CameraState {
    pub cam_x: f64,
    pub cam_y: f64,
    pub zoom: f64,
}

impl Default for CameraState {
    fn default() -> Self {
        Self {
            cam_x: 0.0,
            cam_y: 0.0,
            zoom: 1.0,
        }
    }
}

impl CameraState {
    pub fn world_to_screen(&self, wx: f64, wy: f64, w: f64, h: f64) -> (f64, f64) {
        (
            (wx - self.cam_x) * self.zoom + w * 0.5,
            (wy - self.cam_y) * self.zoom + h * 0.5,
        )
    }

    pub fn screen_to_world(&self, sx: f64, sy: f64, w: f64, h: f64) -> (f64, f64) {
        (
            (sx - w * 0.5) / self.zoom + self.cam_x,
            (sy - h * 0.5) / self.zoom + self.cam_y,
        )
    }
}

pub fn compute_fit_camera(
    positions: &[(f64, f64)],
    active: &[bool],
    w: f64,
    h: f64,
) -> Option<CameraState> {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    let mut any = false;
    for (&(x, y), &vis) in positions.iter().zip(active.iter()) {
        if vis && x.is_finite() && y.is_finite() {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
            any = true;
        }
    }
    if !any {
        return None;
    }
    let bw = (x1 - x0).max(70.0);
    let bh = (y1 - y0).max(70.0);
    let pad = (w.min(h) * 0.14).clamp(16.0, 44.0);
    let usable_w = (w - pad * 2.0).max(40.0);
    let usable_h = (h - pad * 2.0).max(40.0);
    let zoom = (usable_w / bw).min(usable_h / bh).clamp(0.10, 1.80);
    Some(CameraState {
        cam_x: 0.5 * (x0 + x1),
        cam_y: 0.5 * (y0 + y1),
        zoom,
    })
}

pub fn hit_test_nodes(
    snap: &GraphSnapshotData,
    active: &[bool],
    cam: &CameraState,
    sx: f64,
    sy: f64,
    w: f64,
    h: f64,
) -> Option<usize> {
    let min_dim = w.min(h);
    let mut best: Option<(usize, f64)> = None;
    for (i, node) in snap.nodes.iter().enumerate() {
        if !active.get(i).copied().unwrap_or(false) {
            continue;
        }
        let Some(&(wx, wy)) = snap.positions.get(i) else {
            continue;
        };
        let (nx, ny) = cam.world_to_screen(wx, wy, w, h);
        let r = node_screen_radius(node, cam.zoom, min_dim);
        let hit_r = (r + 4.5).max(8.5);
        let dx = sx - nx;
        let dy = sy - ny;
        let d2 = dx * dx + dy * dy;
        if d2 <= hit_r * hit_r && best.is_none_or(|(_, bd2)| d2 < bd2) {
            best = Some((i, d2));
        }
    }
    best.map(|(i, _)| i)
}

#[derive(Debug, Clone)]
pub struct SelectedNodeInfo {
    pub id: String,
    pub title: String,
    pub source: String,
    pub total_degree: usize,
}

#[derive(Clone, Copy)]
struct AnimCamera {
    target_x: f64,
    target_y: f64,
    target_zoom: f64,
}

struct CanvasInner {
    snap: Arc<GraphSnapshotData>,
    cfg: MemoryGraphConfig,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    active: Vec<bool>,
    cam: CameraState,
    fit_zoom: f64,
    manual_camera: bool,
    needs_fit: bool,
    last_alloc: (i32, i32),
    anim: Option<AnimCamera>,
    hovered: Option<usize>,
    selected: Option<usize>,
    last_cursor: Option<(f64, f64)>,
    click_press: Option<(f64, f64)>,
    panning: bool,
    pan_start_cam_x: f64,
    pan_start_cam_y: f64,
    tick_active: bool,
    on_select: Option<Rc<dyn Fn(Option<SelectedNodeInfo>)>>,
}

impl Default for CanvasInner {
    fn default() -> Self {
        Self {
            snap: Arc::new(GraphSnapshotData::default()),
            cfg: MemoryGraphConfig::default(),
            render_style: Rc::new(Cell::new(WidgetRenderStyle::default())),
            active: Vec::new(),
            cam: CameraState::default(),
            fit_zoom: 1.0,
            manual_camera: false,
            needs_fit: true,
            last_alloc: (0, 0),
            anim: None,
            hovered: None,
            selected: None,
            last_cursor: None,
            click_press: None,
            panning: false,
            pan_start_cam_x: 0.0,
            pan_start_cam_y: 0.0,
            tick_active: false,
            on_select: None,
        }
    }
}

impl CanvasInner {
    fn is_interactive_zoom(&self) -> bool {
        self.manual_camera || self.cam.zoom > self.fit_zoom * 1.08
    }

    fn fit_instant(&mut self, w: f64, h: f64) {
        if let Some(cam) = compute_fit_camera(&self.snap.positions, &self.active, w, h) {
            self.fit_zoom = cam.zoom;
            self.cam = cam;
            self.anim = None;
        }
    }

    fn has_active_pulses(&self, now: Instant) -> bool {
        self.snap
            .pulses
            .iter()
            .any(|p| now.duration_since(p.started_at).as_secs_f64() < PULSE_DURATION_SECS)
    }
}

#[inline]
fn q2(v: f64) -> f64 {
    (v / PIXEL_STEP).round() * PIXEL_STEP
}

#[inline]
fn rgb_f(c: [u8; 3]) -> (f64, f64, f64) {
    (
        f64::from(c[0]) / 255.0,
        f64::from(c[1]) / 255.0,
        f64::from(c[2]) / 255.0,
    )
}

fn rounded_rect_path(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -0.5 * std::f64::consts::PI, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, 0.5 * std::f64::consts::PI);
    cr.arc(x + r, y + h - r, r, 0.5 * std::f64::consts::PI, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphCacheKey {
    pub wi: i32,
    pub hi: i32,
    pub scale: i32,
    pub snap_revision: u64,
    pub node_count: usize,
    pub edge_count: usize,
    pub cfg: MemoryGraphConfig,
    pub cam_x_bits: u64,
    pub cam_y_bits: u64,
    pub zoom_bits: u64,
    pub hovered: Option<usize>,
    pub selected: Option<usize>,
    pub pixel_art: bool,
    pub dark: bool,
    pub high_contrast: bool,
    pub tint_bits: u64,
    pub palette: [[u8; 3]; 5],
}

impl GraphCacheKey {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_state(
        wi: i32,
        hi: i32,
        scale: i32,
        snap: &GraphSnapshotData,
        cfg: &MemoryGraphConfig,
        cam: &CameraState,
        hovered: Option<usize>,
        selected: Option<usize>,
        rstyle: WidgetRenderStyle,
        palette: [[u8; 3]; 5],
    ) -> Self {
        Self {
            wi,
            hi,
            scale,
            snap_revision: snap.revision,
            node_count: snap.nodes.len(),
            edge_count: snap.edges.len(),
            cfg: cfg.clone(),
            cam_x_bits: cam.cam_x.to_bits(),
            cam_y_bits: cam.cam_y.to_bits(),
            zoom_bits: cam.zoom.to_bits(),
            hovered,
            selected,
            pixel_art: rstyle.pixel_art,
            dark: rstyle.mode == AppearanceMode::Dark,
            high_contrast: rstyle.high_contrast,
            tint_bits: rstyle.tint.to_bits(),
            palette,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct EdgeBatchKey {
    tier: u8,
    dashed: u8,
    lw_bits: u64,
    r_bits: u64,
    g_bits: u64,
    b_bits: u64,
    a_bits: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct NodeFillKey {
    bright: bool,
    r_bits: u64,
    g_bits: u64,
    b_bits: u64,
    a_bits: u64,
}

#[allow(clippy::too_many_arguments)]
fn draw_single_node(
    cr: &cairo::Context,
    is_pixel: bool,
    dark: bool,
    ink: [u8; 3],
    accent_c: [u8; 3],
    nx: f64,
    ny: f64,
    r: f64,
    cr_r: f64,
    cr_g: f64,
    cr_b: f64,
    alpha: f64,
    dimmed: bool,
    is_hovered: bool,
    is_selected: bool,
) {
    if is_pixel {
        let side = q2((r * 2.0).max(4.0)).max(4.0);
        let px = q2(nx - side * 0.5);
        let py = q2(ny - side * 0.5);
        if is_hovered || is_selected {
            let (ar, ag, ab) = rgb_f(accent_c);
            cr.set_source_rgba(ar, ag, ab, 0.88);
            cr.rectangle(px - 4.0, py - 4.0, side + 8.0, side + 8.0);
            let _ = cr.fill();
        }
        if !dimmed {
            let (ir, ig, ib) = rgb_f(ink);
            cr.set_source_rgba(ir, ig, ib, 0.88);
            cr.rectangle(px - 2.0, py - 2.0, side + 4.0, side + 4.0);
            let _ = cr.fill();
        }
        cr.set_source_rgba(cr_r, cr_g, cr_b, alpha);
        cr.rectangle(px, py, side, side);
        let _ = cr.fill();
        if side >= 6.0 && !dimmed {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.62);
            cr.rectangle(px, py, (side - PIXEL_STEP).max(PIXEL_STEP), PIXEL_STEP);
            cr.rectangle(px, py + PIXEL_STEP, PIXEL_STEP, (side - 2.0 * PIXEL_STEP).max(0.0));
            let _ = cr.fill();
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.34);
            cr.rectangle(px + PIXEL_STEP, py + side - PIXEL_STEP, (side - PIXEL_STEP).max(PIXEL_STEP), PIXEL_STEP);
            cr.rectangle(px + side - PIXEL_STEP, py, PIXEL_STEP, side);
            let _ = cr.fill();
        }
    } else {
        if is_hovered || is_selected {
            cr.set_source_rgba(cr_r, cr_g, cr_b, 0.28);
            cr.new_sub_path();
            cr.arc(nx, ny, r + 5.0, 0.0, TAU);
            let _ = cr.fill();
        }
        cr.set_source_rgba(cr_r, cr_g, cr_b, alpha);
        cr.new_sub_path();
        cr.arc(nx, ny, r, 0.0, TAU);
        let _ = cr.fill();

        if is_selected || is_hovered {
            if dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
            } else {
                cr.set_source_rgba(0.10, 0.12, 0.16, 0.86);
            }
            cr.set_line_width(if is_selected { 2.0 } else { 1.4 });
            cr.new_sub_path();
            cr.arc(nx, ny, r + 1.5, 0.0, TAU);
            let _ = cr.stroke();
        } else if !dimmed {
            if dark {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.28);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
            }
            cr.set_line_width(0.75);
            cr.new_sub_path();
            cr.arc(nx, ny, r, 0.0, TAU);
            let _ = cr.stroke();
        }
    }
}

fn render_graph_static_texture(
    st: &CanvasInner,
    key: &GraphCacheKey,
    focus_idx: Option<usize>,
    focus_adj: &HashSet<usize>,
) -> Option<gdk::MemoryTexture> {
    let wi = key.wi;
    let hi = key.hi;
    let scale = key.scale.max(1);
    let tex_w = wi.saturating_mul(scale);
    let tex_h = hi.saturating_mul(scale);
    if tex_w <= 0 || tex_h <= 0 || tex_w > 8192 || tex_h > 8192 {
        return None;
    }

    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, tex_w, tex_h).ok()?;
    surface.set_device_scale(scale as f64, scale as f64);

    let w = wi as f64;
    let h = hi as f64;
    let min_dim = w.min(h);
    let rstyle = st.render_style.get();
    let is_pixel = key.pixel_art;
    let dark = key.dark;
    let op = pixel_widget_opacity(rstyle.tint, rstyle.high_contrast);
    let [ink, _shadow, accent_c, _tint_c, _paper] = key.palette;

    {
        let cr = cairo::Context::new(&surface).ok()?;
        if is_pixel {
            cr.set_antialias(cairo::Antialias::None);
            let mac9 = macos9_palette(rstyle);
            let (ir, ig, ib) = rgb_f(mac9.ink);
            let (wr, wg, wb) = rgb_f(mac9.well_bg);
            let well_a = if rstyle.high_contrast {
                1.0
            } else {
                (0.32 + 0.42 * rstyle.tint).clamp(0.32, 0.78)
            };
            cr.set_source_rgba(wr, wg, wb, well_a);
            cr.rectangle(2.0, 2.0, (w - 4.0).max(0.0), (h - 4.0).max(0.0));
            let _ = cr.fill();

            draw_mac9_bevel_rect(
                &cr,
                1.0,
                1.0,
                (w - 2.0).max(0.0),
                (h - 2.0).max(0.0),
                1.0,
                mac9.chrome_dark,
                0.72,
                mac9.chrome_hi,
                if dark { 0.34 } else { 0.82 },
            );
            cr.set_source_rgba(ir, ig, ib, op.border * 0.82);
            draw_mac9_outline(&cr, 0.0, 0.0, w, h, 1.0);
        } else {
            let well_a = if rstyle.high_contrast {
                0.92
            } else if dark {
                0.26
            } else {
                0.32
            };
            rounded_rect_path(&cr, 0.5, 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0), 14.0);
            if dark {
                cr.set_source_rgba(12.0 / 255.0, 14.0 / 255.0, 20.0 / 255.0, well_a);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, well_a);
            }
            let _ = cr.fill_preserve();
            if dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.08);
            }
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            rounded_rect_path(&cr, 1.0, 1.0, (w - 2.0).max(0.0), (h - 2.0).max(0.0), 13.5);
            cr.clip();
        }

        // Dot grid
        let grid_world = if st.cam.zoom < 0.35 {
            200.0
        } else if st.cam.zoom < 0.75 {
            100.0
        } else {
            50.0
        };
        let grid_px = grid_world * st.cam.zoom;
        if grid_px >= 18.0 {
            let dot_alpha = ((grid_px - 18.0) / 28.0).clamp(0.0, 1.0)
                * if dark { 0.11 } else { 0.09 };
            if dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, dot_alpha);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, dot_alpha);
            }
            let (wx0, wy0) = st.cam.screen_to_world(0.0, 0.0, w, h);
            let (wx1, wy1) = st.cam.screen_to_world(w, h, w, h);
            let gx0 = (wx0 / grid_world).floor() as i64;
            let gx1 = (wx1 / grid_world).ceil() as i64;
            let gy0 = (wy0 / grid_world).floor() as i64;
            let gy1 = (wy1 / grid_world).ceil() as i64;
            if (gx1 - gx0) * (gy1 - gy0) < 2500 {
                for gx in gx0..=gx1 {
                    for gy in gy0..=gy1 {
                        let (sx, sy) = st.cam.world_to_screen(
                            gx as f64 * grid_world,
                            gy as f64 * grid_world,
                            w,
                            h,
                        );
                        if is_pixel {
                            cr.rectangle(q2(sx), q2(sy), PIXEL_STEP, PIXEL_STEP);
                        } else {
                            cr.rectangle(sx - 0.65, sy - 0.65, 1.3, 1.3);
                        }
                    }
                }
                let _ = cr.fill();
            }
        }

        // Batched edges grouped by (tier, dash, line_width, rgba)
        let margin = 36.0;
        if !is_pixel {
            cr.set_line_cap(cairo::LineCap::Round);
        }
        let mut edge_batches: BTreeMap<EdgeBatchKey, Vec<(f64, f64, f64, f64)>> = BTreeMap::new();
        for e in &st.snap.edges {
            if !edge_allowed(e, &st.cfg) {
                continue;
            }
            if !st.active.get(e.source).copied().unwrap_or(false)
                || !st.active.get(e.target).copied().unwrap_or(false)
            {
                continue;
            }
            let (Some(&(ax, ay)), Some(&(bx, by))) =
                (st.snap.positions.get(e.source), st.snap.positions.get(e.target))
            else {
                continue;
            };
            let (mut x0, mut y0) = st.cam.world_to_screen(ax, ay, w, h);
            let (mut x1, mut y1) = st.cam.world_to_screen(bx, by, w, h);
            if is_pixel {
                x0 = q2(x0) + 1.0;
                y0 = q2(y0) + 1.0;
                x1 = q2(x1) + 1.0;
                y1 = q2(y1) + 1.0;
            }
            if (x0 < -margin && x1 < -margin)
                || (x0 > w + margin && x1 > w + margin)
                || (y0 < -margin && y1 < -margin)
                || (y0 > h + margin && y1 > h + margin)
            {
                continue;
            }

            let incident = focus_idx == Some(e.source) || focus_idx == Some(e.target);
            let dimmed = focus_idx.is_some() && !incident;
            let base_alpha = match e.kind {
                WireEdgeKind::Correction => 0.72,
                WireEdgeKind::Related => 0.30,
                _ => 0.44,
            };
            let alpha: f64 = if incident {
                0.92
            } else if dimmed {
                base_alpha * 0.14
            } else {
                base_alpha
            };

            let (r, g, b, dashed, tier) = match e.kind {
                WireEdgeKind::Correction => {
                    let (r, g, b) = if dark {
                        (1.0, 0.56, 0.16)
                    } else {
                        (0.84, 0.31, 0.05)
                    };
                    (r, g, b, 0u8, if incident { 3u8 } else { 2u8 })
                }
                WireEdgeKind::Related => {
                    let (r, g, b) = if incident {
                        if dark {
                            (0.55, 0.80, 1.0)
                        } else {
                            (0.15, 0.45, 0.88)
                        }
                    } else if dark {
                        (0.75, 0.78, 0.88)
                    } else {
                        (0.28, 0.32, 0.42)
                    };
                    (r, g, b, 1u8, if incident { 3u8 } else { 1u8 })
                }
                _ => {
                    let (r, g, b) = if incident {
                        source_rgb(&st.snap.nodes[e.source].source, dark)
                    } else if dark {
                        (0.72, 0.75, 0.84)
                    } else {
                        (0.30, 0.33, 0.42)
                    };
                    (r, g, b, 0u8, if incident { 3u8 } else { 0u8 })
                }
            };

            let lw: f64 = if is_pixel {
                if incident { 2.0 } else { 1.0 }
            } else {
                let base_w = match e.kind {
                    WireEdgeKind::Correction => 1.4,
                    WireEdgeKind::Related => 0.9,
                    _ => 1.1,
                };
                base_w * if incident { 1.45 } else { 1.0 }
            };

            let bkey = EdgeBatchKey {
                tier,
                dashed,
                lw_bits: lw.to_bits(),
                r_bits: r.to_bits(),
                g_bits: g.to_bits(),
                b_bits: b.to_bits(),
                a_bits: alpha.to_bits(),
            };
            edge_batches.entry(bkey).or_default().push((x0, y0, x1, y1));
        }

        for (bkey, segs) in edge_batches {
            cr.set_source_rgba(
                f64::from_bits(bkey.r_bits),
                f64::from_bits(bkey.g_bits),
                f64::from_bits(bkey.b_bits),
                f64::from_bits(bkey.a_bits),
            );
            cr.set_line_width(f64::from_bits(bkey.lw_bits));
            if bkey.dashed != 0 {
                if is_pixel {
                    cr.set_dash(&[4.0, 4.0], 0.0);
                } else {
                    cr.set_dash(&[3.0, 4.0], 0.0);
                }
            } else {
                cr.set_dash(&[], 0.0);
            }
            for (x0, y0, x1, y1) in segs {
                cr.move_to(x0, y0);
                cr.line_to(x1, y1);
            }
            let _ = cr.stroke();
        }
        cr.set_dash(&[], 0.0);

        // Batched static nodes (hovered/selected drawn on top last)
        let mut node_fills: BTreeMap<NodeFillKey, Vec<(f64, f64, f64)>> = BTreeMap::new();
        let mut pixel_outlines: Vec<(f64, f64, f64)> = Vec::new();
        let mut pixel_highlights: Vec<(f64, f64)> = Vec::new();
        let mut glass_rims: Vec<(f64, f64, f64)> = Vec::new();
        let mut focus_nodes: Vec<(f64, f64, f64, f64, f64, f64, f64, bool, bool)> = Vec::new();

        for (i, node) in st.snap.nodes.iter().enumerate() {
            if !st.active.get(i).copied().unwrap_or(false) {
                continue;
            }
            let Some(&(wx, wy)) = st.snap.positions.get(i) else {
                continue;
            };
            let (nx, ny) = st.cam.world_to_screen(wx, wy, w, h);
            let r = node_screen_radius(node, st.cam.zoom, min_dim);
            if nx + r < -24.0
                || nx - r > w + 24.0
                || ny + r < -24.0
                || ny - r > h + 24.0
            {
                continue;
            }

            let (cr_r, cr_g, cr_b) = node_color(
                node,
                st.cfg.color_mode,
                dark,
                st.snap.min_ts,
                st.snap.max_ts,
            );
            let is_hovered = st.hovered == Some(i);
            let is_selected = st.selected == Some(i);
            let dimmed = focus_idx.is_some() && !focus_adj.contains(&i);
            let alpha = if dimmed { 0.20 } else { 0.96 };

            if is_hovered || is_selected {
                focus_nodes.push((nx, ny, r, cr_r, cr_g, cr_b, alpha, is_hovered, is_selected));
                continue;
            }

            let fkey = NodeFillKey {
                bright: !dimmed,
                r_bits: cr_r.to_bits(),
                g_bits: cr_g.to_bits(),
                b_bits: cr_b.to_bits(),
                a_bits: alpha.to_bits(),
            };
            if is_pixel {
                let side = q2((r * 2.0).max(4.0)).max(4.0);
                let px = q2(nx - side * 0.5);
                let py = q2(ny - side * 0.5);
                if !dimmed {
                    pixel_outlines.push((px, py, side));
                    if side >= 6.0 {
                        pixel_highlights.push((px, py));
                    }
                }
                node_fills.entry(fkey).or_default().push((px, py, side));
            } else {
                node_fills.entry(fkey).or_default().push((nx, ny, r));
                if !dimmed {
                    glass_rims.push((nx, ny, r));
                }
            }
        }

        if is_pixel {
            if !pixel_outlines.is_empty() {
                let (ir, ig, ib) = rgb_f(ink);
                cr.set_source_rgba(ir, ig, ib, 0.82);
                for &(px, py, side) in &pixel_outlines {
                    cr.rectangle(px - 2.0, py - 2.0, side + 4.0, side + 4.0);
                }
                let _ = cr.fill();
            }
            for (fkey, rects) in node_fills {
                cr.set_source_rgba(
                    f64::from_bits(fkey.r_bits),
                    f64::from_bits(fkey.g_bits),
                    f64::from_bits(fkey.b_bits),
                    f64::from_bits(fkey.a_bits),
                );
                for (px, py, side) in rects {
                    cr.rectangle(px, py, side, side);
                }
                let _ = cr.fill();
            }
            if !pixel_highlights.is_empty() {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.62);
                for &(px, py) in &pixel_highlights {
                    cr.rectangle(px, py, PIXEL_STEP, PIXEL_STEP);
                    cr.rectangle(px + PIXEL_STEP, py, PIXEL_STEP, PIXEL_STEP);
                    cr.rectangle(px, py + PIXEL_STEP, PIXEL_STEP, PIXEL_STEP);
                }
                let _ = cr.fill();
            }
        } else {
            for (fkey, discs) in node_fills {
                cr.set_source_rgba(
                    f64::from_bits(fkey.r_bits),
                    f64::from_bits(fkey.g_bits),
                    f64::from_bits(fkey.b_bits),
                    f64::from_bits(fkey.a_bits),
                );
                for (nx, ny, r) in discs {
                    cr.new_sub_path();
                    cr.arc(nx, ny, r, 0.0, TAU);
                }
                let _ = cr.fill();
            }
            if !glass_rims.is_empty() {
                if dark {
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.28);
                } else {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
                }
                cr.set_line_width(0.75);
                for &(nx, ny, r) in &glass_rims {
                    cr.new_sub_path();
                    cr.arc(nx, ny, r, 0.0, TAU);
                }
                let _ = cr.stroke();
            }
        }

        for (nx, ny, r, cr_r, cr_g, cr_b, alpha, is_hovered, is_selected) in focus_nodes {
            draw_single_node(
                &cr,
                is_pixel,
                dark,
                ink,
                accent_c,
                nx,
                ny,
                r,
                cr_r,
                cr_g,
                cr_b,
                alpha,
                false,
                is_hovered,
                is_selected,
            );
        }
    }

    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().ok()?;
    let slice: &[u8] = &data;
    let bytes = glib::Bytes::from(slice);
    Some(gdk::MemoryTexture::new(
        tex_w,
        tex_h,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride,
    ))
}

mod imp {
    use super::*;

    pub struct MemoryGraphCanvasPriv {
        pub inner: RefCell<CanvasInner>,
        pub static_cache: RefCell<Option<(GraphCacheKey, gdk::MemoryTexture)>>,
        pub last_pulse_draw_us: Cell<i64>,
        pub last_anim_tick_us: Cell<i64>,
    }

    impl Default for MemoryGraphCanvasPriv {
        fn default() -> Self {
            Self {
                inner: RefCell::new(CanvasInner::default()),
                static_cache: RefCell::new(None),
                last_pulse_draw_us: Cell::new(0),
                last_anim_tick_us: Cell::new(0),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MemoryGraphCanvasPriv {
        const NAME: &'static str = "RingoMemoryGraphWidgetCanvas";
        type Type = super::MemoryGraphCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for MemoryGraphCanvasPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.add_css_class("ringo-mgraph-canvas");
        }
    }

    impl WidgetImpl for MemoryGraphCanvasPriv {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (0, 260, -1, -1),
                gtk::Orientation::Vertical => (0, 180, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let wi = obj.width();
            let hi = obj.height();
            if wi <= 0 || hi <= 0 {
                return;
            }
            let w = wi as f64;
            let h = hi as f64;
            let scale = obj.scale_factor().max(1);

            {
                let Ok(mut st) = self.inner.try_borrow_mut() else {
                    return;
                };
                let alloc_changed = st.last_alloc != (wi, hi);
                st.last_alloc = (wi, hi);
                if st.needs_fit || (!st.manual_camera && alloc_changed) {
                    st.needs_fit = false;
                    st.fit_instant(w, h);
                }
            }

            let Ok(st) = self.inner.try_borrow() else {
                return;
            };
            let rstyle = st.render_style.get();
            let is_pixel = rstyle.pixel_art;
            let dark = rstyle.mode == AppearanceMode::Dark;
            let now = Instant::now();
            let min_dim = w.min(h);
            let pal = icons8_accent_palette(rstyle.accent_rgb);
            let [ink, _shadow, accent_c, tint_c, _paper] = pal;

            let focus_idx = st.hovered.or(st.selected);
            let key = GraphCacheKey::from_state(
                wi,
                hi,
                scale,
                &st.snap,
                &st.cfg,
                &st.cam,
                st.hovered,
                st.selected,
                rstyle,
                pal,
            );
            let cached_tex = self
                .static_cache
                .try_borrow()
                .ok()
                .and_then(|c| c.as_ref().and_then(|(k, t)| (k == &key).then(|| t.clone())));

            let mut focus_adj: Option<HashSet<usize>> = None;
            fn get_focus_adj<'a>(
                slot: &'a mut Option<HashSet<usize>>,
                st: &CanvasInner,
                focus_idx: Option<usize>,
            ) -> &'a HashSet<usize> {
                slot.get_or_insert_with(|| {
                    let mut adj = HashSet::new();
                    if let Some(fidx) = focus_idx {
                        adj.insert(fidx);
                        for e in &st.snap.edges {
                            if !edge_allowed(e, &st.cfg) {
                                continue;
                            }
                            let vis_s = st.active.get(e.source).copied().unwrap_or(false);
                            let vis_t = st.active.get(e.target).copied().unwrap_or(false);
                            if !vis_s || !vis_t {
                                continue;
                            }
                            if e.source == fidx {
                                adj.insert(e.target);
                            } else if e.target == fidx {
                                adj.insert(e.source);
                            }
                        }
                    }
                    adj
                })
            }

            let static_tex = if let Some(tex) = cached_tex {
                Some(tex)
            } else {
                let adj = get_focus_adj(&mut focus_adj, &st, focus_idx);
                let rendered = render_graph_static_texture(&st, &key, focus_idx, adj);
                if let (Some(ref tex), Ok(mut c)) = (&rendered, self.static_cache.try_borrow_mut()) {
                    *c = Some((key, tex.clone()));
                }
                rendered
            };

            let rect = gtk::graphene::Rect::new(0.0, 0.0, wi as f32, hi as f32);
            if let Some(ref tex) = static_tex {
                snapshot.append_texture(tex, &rect);
            }

            // Active live pulses mapped by node index
            let mut pulse_by_idx: HashMap<usize, (PulseKind, f64)> = HashMap::new();
            for p in &st.snap.pulses {
                let age = now.duration_since(p.started_at).as_secs_f64();
                if age < PULSE_DURATION_SECS {
                    if let Some(&idx) = st.snap.id_to_idx.get(&p.node_id) {
                        let frac = (age / PULSE_DURATION_SECS).clamp(0.0, 1.0);
                        pulse_by_idx
                            .entry(idx)
                            .and_modify(|e| {
                                if frac < e.1 {
                                    *e = (p.kind, frac);
                                }
                            })
                            .or_insert((p.kind, frac));
                    }
                }
            }

            // Empty / Loading / Error state message
            let visible_count = st.active.iter().filter(|&&v| v).count();
            if visible_count == 0 {
                let msg = if st.snap.fetching && st.snap.nodes.is_empty() {
                    "記憶グラフ読込中…"
                } else if st.snap.last_error.is_some() && st.snap.nodes.is_empty() {
                    "agent-memory 取得待機中"
                } else if st.snap.nodes.is_empty() {
                    "共有記憶がまだありません"
                } else {
                    "表示対象がありません"
                };
                let mut desc = pango::FontDescription::new();
                desc.set_family(if is_pixel {
                    "Fira Mono, IBM Plex Sans JP, monospace"
                } else {
                    "Geist, IBM Plex Sans JP, sans-serif"
                });
                desc.set_size((if w < 200.0 { 9 } else { 11 }) * pango::SCALE);
                let layout = obj.create_pango_layout(Some(msg));
                layout.set_font_description(Some(&desc));
                layout.set_width(((w - 16.0).max(40.0) as i32) * pango::SCALE);
                layout.set_ellipsize(pango::EllipsizeMode::End);
                let (_, logical) = layout.pixel_extents();
                let ex = (w - logical.width() as f64) * 0.5;
                let ey = (h - logical.height() as f64) * 0.5;
                let fg = if dark {
                    gdk::RGBA::new(0.88, 0.90, 0.96, 0.68)
                } else {
                    gdk::RGBA::new(0.10, 0.12, 0.16, 0.62)
                };
                snapshot.save();
                snapshot.translate(&gtk::graphene::Point::new(ex as f32, ey as f32));
                snapshot.append_layout(&layout, &fg);
                snapshot.restore();
                return;
            }

            if !pulse_by_idx.is_empty() {
                let clipped_glass = !is_pixel;
                if clipped_glass {
                    let clip_r = gtk::graphene::Rect::new(
                        1.0,
                        1.0,
                        (w - 2.0).max(0.0) as f32,
                        (h - 2.0).max(0.0) as f32,
                    );
                    snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(clip_r, 13.5));
                }
                for (&i, &(pkind, frac)) in &pulse_by_idx {
                    if !st.active.get(i).copied().unwrap_or(false) {
                        continue;
                    }
                    let Some(node) = st.snap.nodes.get(i) else {
                        continue;
                    };
                    let Some(&(wx, wy)) = st.snap.positions.get(i) else {
                        continue;
                    };
                    let (nx, ny) = st.cam.world_to_screen(wx, wy, w, h);
                    let r = node_screen_radius(node, st.cam.zoom, min_dim);
                    if nx + r < -40.0
                        || nx - r > w + 40.0
                        || ny + r < -40.0
                        || ny - r > h + 40.0
                    {
                        continue;
                    }

                    let (pr, pg, pb) = pulse_rgb(pkind, dark);
                    let wave_alpha = ((1.0 - frac).powf(1.4) * 0.88) as f32;
                    let wave_r = r + 3.0 + frac * (14.0 + r * 0.9);
                    let (cr_r, cr_g, cr_b) = node_color(
                        node,
                        st.cfg.color_mode,
                        dark,
                        st.snap.min_ts,
                        st.snap.max_ts,
                    );
                    let hovered = st.hovered == Some(i);
                    let selected = st.selected == Some(i);

                    if is_pixel {
                        let side_p = q2(wave_r * 2.0).max(4.0);
                        let px_p = q2(nx - side_p * 0.5);
                        let py_p = q2(ny - side_p * 0.5);
                        let wave_rgba = gdk::RGBA::new(pr as f32, pg as f32, pb as f32, wave_alpha);
                        let mid_h = (side_p - 4.0).max(0.0) as f32;
                        let step_f = PIXEL_STEP as f32;
                        snapshot.append_color(
                            &wave_rgba,
                            &gtk::graphene::Rect::new(px_p as f32, py_p as f32, side_p as f32, step_f),
                        );
                        snapshot.append_color(
                            &wave_rgba,
                            &gtk::graphene::Rect::new(
                                px_p as f32,
                                (py_p + side_p - PIXEL_STEP) as f32,
                                side_p as f32,
                                step_f,
                            ),
                        );
                        snapshot.append_color(
                            &wave_rgba,
                            &gtk::graphene::Rect::new(px_p as f32, (py_p + PIXEL_STEP) as f32, step_f, mid_h),
                        );
                        snapshot.append_color(
                            &wave_rgba,
                            &gtk::graphene::Rect::new(
                                (px_p + side_p - PIXEL_STEP) as f32,
                                (py_p + PIXEL_STEP) as f32,
                                step_f,
                                mid_h,
                            ),
                        );

                        let side = q2((r * 2.0).max(4.0)).max(4.0);
                        let px = q2(nx - side * 0.5);
                        let py = q2(ny - side * 0.5);
                        if hovered || selected {
                            let halo = gdk::RGBA::new(
                                f32::from(accent_c[0]) / 255.0,
                                f32::from(accent_c[1]) / 255.0,
                                f32::from(accent_c[2]) / 255.0,
                                0.88,
                            );
                            snapshot.append_color(
                                &halo,
                                &gtk::graphene::Rect::new(
                                    (px - 4.0) as f32,
                                    (py - 4.0) as f32,
                                    (side + 8.0) as f32,
                                    (side + 8.0) as f32,
                                ),
                            );
                        }
                        let outline = gdk::RGBA::new(
                            f32::from(ink[0]) / 255.0,
                            f32::from(ink[1]) / 255.0,
                            f32::from(ink[2]) / 255.0,
                            0.82,
                        );
                        snapshot.append_color(
                            &outline,
                            &gtk::graphene::Rect::new(
                                (px - 2.0) as f32,
                                (py - 2.0) as f32,
                                (side + 4.0) as f32,
                                (side + 4.0) as f32,
                            ),
                        );
                        let fill = gdk::RGBA::new(cr_r as f32, cr_g as f32, cr_b as f32, 0.96);
                        snapshot.append_color(
                            &fill,
                            &gtk::graphene::Rect::new(px as f32, py as f32, side as f32, side as f32),
                        );
                        if side >= 6.0 {
                            snapshot.append_color(
                                &gdk::RGBA::new(1.0, 1.0, 1.0, 0.45),
                                &gtk::graphene::Rect::new(px as f32, py as f32, step_f, step_f),
                            );
                        }
                    } else {
                        let center = gtk::graphene::Point::new(nx as f32, ny as f32);
                        let rf = r as f32;
                        let wr = wave_r as f32;

                        let wave_pb = gtk::gsk::PathBuilder::new();
                        wave_pb.add_circle(&center, wr);
                        let wave_path = wave_pb.to_path();
                        snapshot.append_fill(
                            &wave_path,
                            gtk::gsk::FillRule::Winding,
                            &gdk::RGBA::new(pr as f32, pg as f32, pb as f32, wave_alpha * 0.28),
                        );
                        snapshot.append_stroke(
                            &wave_path,
                            &gtk::gsk::Stroke::new(1.8),
                            &gdk::RGBA::new(pr as f32, pg as f32, pb as f32, wave_alpha),
                        );

                        if hovered || selected {
                            let halo_pb = gtk::gsk::PathBuilder::new();
                            halo_pb.add_circle(&center, rf + 5.0);
                            snapshot.append_fill(
                                &halo_pb.to_path(),
                                gtk::gsk::FillRule::Winding,
                                &gdk::RGBA::new(cr_r as f32, cr_g as f32, cr_b as f32, 0.28),
                            );
                        }

                        let node_pb = gtk::gsk::PathBuilder::new();
                        node_pb.add_circle(&center, rf);
                        let node_path = node_pb.to_path();
                        snapshot.append_fill(
                            &node_path,
                            gtk::gsk::FillRule::Winding,
                            &gdk::RGBA::new(cr_r as f32, cr_g as f32, cr_b as f32, 0.96),
                        );

                        if selected || hovered {
                            let ring_pb = gtk::gsk::PathBuilder::new();
                            ring_pb.add_circle(&center, rf + 1.5);
                            let border_c = if dark {
                                gdk::RGBA::new(1.0, 1.0, 1.0, 0.92)
                            } else {
                                gdk::RGBA::new(0.10, 0.12, 0.16, 0.86)
                            };
                            snapshot.append_stroke(
                                &ring_pb.to_path(),
                                &gtk::gsk::Stroke::new(if selected { 2.0 } else { 1.4 }),
                                &border_c,
                            );
                        } else {
                            let border_c = if dark {
                                gdk::RGBA::new(0.0, 0.0, 0.0, 0.28)
                            } else {
                                gdk::RGBA::new(1.0, 1.0, 1.0, 0.55)
                            };
                            snapshot.append_stroke(
                                &node_path,
                                &gtk::gsk::Stroke::new(0.75),
                                &border_c,
                            );
                        }
                    }
                }
                if clipped_glass {
                    snapshot.pop();
                }
            }

            // Pango labels for hovered, selected, pulsing, and top-degree hub nodes
            if w < 140.0 || h < 90.0 {
                return;
            }
            let focus_adj = get_focus_adj(&mut focus_adj, &st, focus_idx);
            let show_hub_labels = st.cfg.show_labels && w >= 210.0 && h >= 140.0;
            let mut candidates: Vec<(usize, u8, usize)> = Vec::new();
            for (i, node) in st.snap.nodes.iter().enumerate() {
                if !st.active.get(i).copied().unwrap_or(false) {
                    continue;
                }
                let prio = if st.hovered == Some(i) {
                    5
                } else if st.selected == Some(i) {
                    4
                } else if pulse_by_idx.contains_key(&i) {
                    3
                } else if focus_idx.is_some() && focus_adj.contains(&i) {
                    2
                } else if show_hub_labels && node.total_degree > 0 {
                    1
                } else {
                    0
                };
                if prio > 0 {
                    candidates.push((i, prio, node.total_degree));
                }
            }
            candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));

            let mut font_desc = pango::FontDescription::new();
            font_desc.set_family(if is_pixel {
                "Fira Mono, IBM Plex Sans JP, monospace"
            } else {
                "Geist, IBM Plex Sans JP, sans-serif"
            });
            let font_pt = if is_pixel {
                9.5
            } else {
                (9.5 * st.cam.zoom.powf(0.12)).clamp(8.5, 11.5)
            };
            font_desc.set_size((font_pt * pango::SCALE as f64) as i32);

            let max_labels = if w >= 520.0 {
                28
            } else if w >= 320.0 {
                14
            } else {
                6
            };
            let mut placed_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
            let mut drawn = 0usize;

            for (i, prio, _) in candidates {
                if prio == 1 && drawn >= max_labels {
                    break;
                }
                let node = &st.snap.nodes[i];
                let Some(&(wx, wy)) = st.snap.positions.get(i) else {
                    continue;
                };
                let (nx, ny) = st.cam.world_to_screen(wx, wy, w, h);
                let r = node_screen_radius(node, st.cam.zoom, min_dim);
                if nx < -40.0 || nx > w + 40.0 || ny < -24.0 || ny > h + 24.0 {
                    continue;
                }

                let layout = obj.create_pango_layout(Some(&node.title));
                layout.set_font_description(Some(&font_desc));
                layout.set_width((w.min(148.0) as i32) * pango::SCALE);
                layout.set_ellipsize(pango::EllipsizeMode::End);
                let (_, logical) = layout.pixel_extents();
                let lw = logical.width() as f64;
                let lh = logical.height() as f64;
                let lx = (nx - lw * 0.5).clamp(4.0, (w - lw - 4.0).max(4.0));
                let ly = (ny + r + 3.0).clamp(4.0, (h - lh - 4.0).max(4.0));

                let box_rect = (lx - 4.0, ly - 2.0, lx + lw + 4.0, ly + lh + 2.0);
                if prio < 3
                    && placed_boxes.iter().any(|&(px0, py0, px1, py1)| {
                        box_rect.0 < px1 && box_rect.2 > px0 && box_rect.1 < py1 && box_rect.3 > py0
                    })
                {
                    continue;
                }
                placed_boxes.push(box_rect);

                if prio >= 3 {
                    let pill = gtk::graphene::Rect::new(
                        (lx - 5.0) as f32,
                        (ly - 2.0) as f32,
                        (lw + 10.0) as f32,
                        (lh + 4.0) as f32,
                    );
                    if is_pixel {
                        let (ir, ig, ib) = rgb_f(ink);
                        let (tr, tg, tb) = rgb_f(tint_c);
                        let bg = if dark {
                            gdk::RGBA::new(0.08, 0.10, 0.16, 0.94)
                        } else {
                            gdk::RGBA::new(0.98, 0.98, 1.0, 0.95)
                        };
                        let border = if prio == 3 {
                            gdk::RGBA::new(tr as f32, tg as f32, tb as f32, 0.95)
                        } else {
                            gdk::RGBA::new(ir as f32, ig as f32, ib as f32, 0.92)
                        };
                        let rr = gtk::gsk::RoundedRect::from_rect(pill, 0.0);
                        snapshot.append_color(&bg, &pill);
                        snapshot.append_border(&rr, &[1.5; 4], &[border; 4]);
                    } else {
                        let rr = gtk::gsk::RoundedRect::from_rect(pill, 5.0);
                        let bg = if dark {
                            gdk::RGBA::new(0.11, 0.12, 0.16, 0.88)
                        } else {
                            gdk::RGBA::new(0.97, 0.98, 1.0, 0.90)
                        };
                        let border = if dark {
                            gdk::RGBA::new(1.0, 1.0, 1.0, 0.16)
                        } else {
                            gdk::RGBA::new(0.0, 0.0, 0.0, 0.12)
                        };
                        snapshot.push_rounded_clip(&rr);
                        snapshot.append_color(&bg, &pill);
                        snapshot.pop();
                        snapshot.append_border(&rr, &[1.0; 4], &[border; 4]);
                    }
                }

                let alpha = if prio >= 3 {
                    1.0
                } else if prio == 2 {
                    0.92
                } else if focus_idx.is_some() {
                    0.26
                } else {
                    0.82
                };
                let fg = if dark {
                    gdk::RGBA::new(0.95, 0.96, 0.99, alpha)
                } else {
                    gdk::RGBA::new(0.08, 0.09, 0.12, alpha)
                };
                snapshot.save();
                snapshot.translate(&gtk::graphene::Point::new(lx as f32, ly as f32));
                snapshot.append_layout(&layout, &fg);
                snapshot.restore();
                drawn += 1;
            }
        }
    }
}

glib::wrapper! {
    pub struct MemoryGraphCanvas(ObjectSubclass<imp::MemoryGraphCanvasPriv>)
        @extends gtk::Widget;
}

impl MemoryGraphCanvas {
    pub fn new(
        render_style: Rc<Cell<WidgetRenderStyle>>,
        on_select: Rc<dyn Fn(Option<SelectedNodeInfo>)>,
    ) -> Self {
        let canvas: Self = glib::Object::new();
        {
            let mut st = canvas.imp().inner.borrow_mut();
            st.render_style = render_style;
            st.on_select = Some(on_select);
        }
        canvas.setup_controllers();
        canvas
    }

    pub fn new_preview(
        render_style: Rc<Cell<WidgetRenderStyle>>,
        snap: Arc<GraphSnapshotData>,
        cfg: MemoryGraphConfig,
    ) -> Self {
        let canvas: Self = glib::Object::new();
        {
            let mut st = canvas.imp().inner.borrow_mut();
            st.render_style = render_style;
            st.snap = snap;
            st.cfg = cfg;
            st.active = compute_active_mask(&st.snap, &st.cfg);
            st.needs_fit = true;
        }
        canvas
    }

    fn sync_interactive_class(&self, interactive: bool) {
        if interactive {
            if !self.has_css_class("ringo-graph-interactive") {
                self.add_css_class("ringo-graph-interactive");
            }
        } else if self.has_css_class("ringo-graph-interactive") {
            self.remove_css_class("ringo-graph-interactive");
        }
    }

    fn ensure_tick(&self) {
        let should_start = {
            let mut st = self.imp().inner.borrow_mut();
            if st.tick_active || !st.render_style.get().enable_animations {
                false
            } else if st.anim.is_some() || st.has_active_pulses(Instant::now()) {
                st.tick_active = true;
                true
            } else {
                false
            }
        };
        if !should_start {
            return;
        }
        self.imp().last_anim_tick_us.set(0);

        let weak = self.downgrade();
        self.add_tick_callback(move |_, clock| {
            let Some(w) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let now = Instant::now();
            let frame_us = clock.frame_time();
            let prev_tick_us = w.imp().last_anim_tick_us.get();
            let dt_s = if prev_tick_us > 0 && frame_us > prev_tick_us {
                ((frame_us - prev_tick_us) as f64 / 1_000_000.0).clamp(1.0 / 240.0, 0.05)
            } else {
                1.0 / 144.0
            };
            w.imp().last_anim_tick_us.set(frame_us);
            let lerp_alpha = (1.0 - (-18.0 * dt_s).exp()).clamp(0.05, 1.0);
            let mut redraw = false;
            let mut anim_step = false;
            let keep = {
                let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                    return glib::ControlFlow::Continue;
                };
                if !st.render_style.get().enable_animations {
                    if let Some(anim) = st.anim.take() {
                        st.cam.cam_x = anim.target_x;
                        st.cam.cam_y = anim.target_y;
                        st.cam.zoom = anim.target_zoom;
                        redraw = true;
                    }
                    st.tick_active = false;
                    false
                } else {
                    if let Some(anim) = st.anim {
                        let dx = anim.target_x - st.cam.cam_x;
                        let dy = anim.target_y - st.cam.cam_y;
                        let dz = anim.target_zoom - st.cam.zoom;
                        if dx.abs() < 0.4 && dy.abs() < 0.4 && dz.abs() < 0.004 {
                            st.cam.cam_x = anim.target_x;
                            st.cam.cam_y = anim.target_y;
                            st.cam.zoom = anim.target_zoom;
                            st.anim = None;
                        } else {
                            st.cam.cam_x += dx * lerp_alpha;
                            st.cam.cam_y += dy * lerp_alpha;
                            st.cam.zoom += dz * lerp_alpha;
                        }
                        anim_step = true;
                        redraw = true;
                    }
                    let has_pulses = st.has_active_pulses(now);
                    if has_pulses {
                        let last_us = w.imp().last_pulse_draw_us.get();
                        if anim_step || last_us <= 0 || frame_us.saturating_sub(last_us) >= 6_500 {
                            w.imp().last_pulse_draw_us.set(frame_us.max(1));
                            redraw = true;
                        }
                    }
                    let cont = st.anim.is_some() || has_pulses;
                    if !cont {
                        st.tick_active = false;
                    }
                    cont
                }
            };
            if redraw && w.is_mapped() {
                w.queue_draw();
            }
            if keep {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }

    pub fn update_state(&self, snap: Arc<GraphSnapshotData>, cfg: MemoryGraphConfig) {
        let interactive;
        let need_tick;
        let mut selection_cleared = false;
        {
            let mut st = self.imp().inner.borrow_mut();
            let was_empty = st.snap.nodes.is_empty() && !snap.nodes.is_empty();
            let had_selected = st.selected.is_some();
            let selected_id = st
                .selected
                .and_then(|i| st.snap.nodes.get(i))
                .map(|n| n.id.clone());
            st.snap = snap;
            st.cfg = cfg;
            st.active = compute_active_mask(&st.snap, &st.cfg);
            st.selected = selected_id.and_then(|id| st.snap.id_to_idx.get(&id).copied());
            if let Some(sel) = st.selected {
                if !st.active.get(sel).copied().unwrap_or(false) {
                    st.selected = None;
                }
            }
            if had_selected && st.selected.is_none() {
                selection_cleared = true;
            }
            st.hovered = None;
            if was_empty || !st.manual_camera {
                let w = self.width() as f64;
                let h = self.height() as f64;
                if w > 0.0 && h > 0.0 {
                    st.fit_instant(w, h);
                } else {
                    st.needs_fit = true;
                }
            }
            interactive = st.is_interactive_zoom();
            need_tick = st.has_active_pulses(Instant::now()) && st.render_style.get().enable_animations;
        }
        self.sync_interactive_class(interactive);
        self.queue_draw();
        if selection_cleared {
            self.emit_select(None);
        }
        if need_tick {
            self.ensure_tick();
        }
    }

    pub fn reset_camera(&self) {
        let w = self.width() as f64;
        let h = self.height() as f64;
        let use_anim;
        {
            let mut st = self.imp().inner.borrow_mut();
            st.manual_camera = false;
            use_anim = st.render_style.get().enable_animations && w > 0.0 && h > 0.0;
            if w > 0.0 && h > 0.0 {
                if let Some(cam) = compute_fit_camera(&st.snap.positions, &st.active, w, h) {
                    st.fit_zoom = cam.zoom;
                    if use_anim {
                        st.anim = Some(AnimCamera {
                            target_x: cam.cam_x,
                            target_y: cam.cam_y,
                            target_zoom: cam.zoom,
                        });
                    } else {
                        st.cam = cam;
                        st.anim = None;
                    }
                }
            } else {
                st.needs_fit = true;
            }
        }
        self.sync_interactive_class(false);
        self.queue_draw();
        if use_anim {
            self.ensure_tick();
        }
    }

    pub fn queue_refit(&self) {
        let interactive;
        {
            let mut st = self.imp().inner.borrow_mut();
            if !st.manual_camera {
                st.needs_fit = true;
            }
            interactive = st.is_interactive_zoom();
        }
        self.sync_interactive_class(interactive);
        self.queue_draw();
    }

    pub fn flush_animations(&self) {
        let mut st = self.imp().inner.borrow_mut();
        st.tick_active = false;
        if let Some(anim) = st.anim.take() {
            st.cam.cam_x = anim.target_x;
            st.cam.cam_y = anim.target_y;
            st.cam.zoom = anim.target_zoom;
        }
    }

    pub fn clear_for_destroy(&self) {
        if let Ok(mut st) = self.imp().inner.try_borrow_mut() {
            st.tick_active = false;
            st.on_select = None;
            st.anim = None;
            st.active.clear();
            st.snap = Arc::new(GraphSnapshotData::default());
        }
        if let Ok(mut c) = self.imp().static_cache.try_borrow_mut() {
            *c = None;
        }
    }

    fn emit_select(&self, info: Option<SelectedNodeInfo>) {
        let cb = self
            .imp()
            .inner
            .try_borrow()
            .ok()
            .and_then(|st| st.on_select.clone());
        if let Some(f) = cb {
            f(info);
        }
    }

    fn selected_info_at(st: &CanvasInner, idx: usize) -> Option<SelectedNodeInfo> {
        let node = st.snap.nodes.get(idx)?;
        Some(SelectedNodeInfo {
            id: node.id.clone(),
            title: node.title.clone(),
            source: node.source.clone(),
            total_degree: node.total_degree,
        })
    }

    fn setup_controllers(&self) {
        // Hover hit testing
        let motion = gtk::EventControllerMotion::new();
        {
            let weak = self.downgrade();
            motion.connect_motion(move |_, sx, sy| {
                let Some(w) = weak.upgrade() else { return };
                let width = w.width() as f64;
                let height = w.height() as f64;
                let mut changed = false;
                let panning;
                let hit_some;
                {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    st.last_cursor = Some((sx, sy));
                    panning = st.panning;
                    if !panning {
                        let hit = hit_test_nodes(&st.snap, &st.active, &st.cam, sx, sy, width, height);
                        if hit != st.hovered {
                            st.hovered = hit;
                            changed = true;
                        }
                        hit_some = hit.is_some();
                    } else {
                        hit_some = false;
                    }
                }
                if panning {
                    w.set_cursor_from_name(Some("grabbing"));
                } else if hit_some {
                    w.set_cursor_from_name(Some("pointer"));
                } else {
                    w.set_cursor(None);
                }
                if changed {
                    w.queue_draw();
                }
            });
        }
        {
            let weak = self.downgrade();
            motion.connect_leave(move |_| {
                let Some(w) = weak.upgrade() else { return };
                let changed = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    st.last_cursor = None;
                    st.hovered.take().is_some()
                };
                w.set_cursor(None);
                if changed {
                    w.queue_draw();
                }
            });
        }
        self.add_controller(motion);

        // Scroll wheel zoom around widget-local cursor
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        {
            let weak = self.downgrade();
            scroll.connect_scroll(move |_ctrl, _dx, dy| {
                let Some(w) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let width = w.width() as f64;
                let height = w.height() as f64;
                if width <= 1.0 || height <= 1.0 {
                    return glib::Propagation::Proceed;
                }
                let mut need_tick = false;
                let interactive = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return glib::Propagation::Proceed;
                    };
                    let (mx, my) = st.last_cursor.unwrap_or((width * 0.5, height * 0.5));
                    let factor = (-dy * 0.14).exp();
                    let base = match st.anim {
                        Some(a) => CameraState {
                            cam_x: a.target_x,
                            cam_y: a.target_y,
                            zoom: a.target_zoom,
                        },
                        None => st.cam.clone(),
                    };
                    let next_zoom = (base.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                    if (next_zoom - base.zoom).abs() > 1e-6 {
                        let (wx, wy) = base.screen_to_world(mx, my, width, height);
                        let target_x = wx - (mx - width * 0.5) / next_zoom;
                        let target_y = wy - (my - height * 0.5) / next_zoom;
                        if st.render_style.get().enable_animations && w.is_mapped() {
                            st.anim = Some(AnimCamera {
                                target_x,
                                target_y,
                                target_zoom: next_zoom,
                            });
                            need_tick = true;
                        } else {
                            st.cam.zoom = next_zoom;
                            st.cam.cam_x = target_x;
                            st.cam.cam_y = target_y;
                            st.anim = None;
                        }
                        st.manual_camera = (next_zoom - st.fit_zoom).abs() > st.fit_zoom * 0.06;
                    }
                    st.is_interactive_zoom()
                };
                w.sync_interactive_class(interactive);
                if need_tick {
                    w.ensure_tick();
                } else {
                    w.queue_draw();
                }
                glib::Propagation::Stop
            });
        }
        self.add_controller(scroll);

        // Left-button drag pans ONLY when zoomed in (`ringo-graph-interactive`);
        // otherwise denies sequence so WidgetsWindow can move the card smoothly.
        let drag_left = gtk::GestureDrag::builder().button(1).build();
        {
            let weak = self.downgrade();
            drag_left.connect_drag_begin(move |gesture, _, _| {
                let Some(w) = weak.upgrade() else { return };
                let should_claim = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    if !st.is_interactive_zoom() {
                        false
                    } else {
                        st.panning = true;
                        st.pan_start_cam_x = st.cam.cam_x;
                        st.pan_start_cam_y = st.cam.cam_y;
                        st.anim = None;
                        true
                    }
                };
                if should_claim {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    w.set_cursor_from_name(Some("grabbing"));
                } else {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                }
            });
        }
        {
            let weak = self.downgrade();
            drag_left.connect_drag_update(move |_, dx, dy| {
                let Some(w) = weak.upgrade() else { return };
                let redraw = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    if st.panning {
                        st.cam.cam_x = st.pan_start_cam_x - dx / st.cam.zoom;
                        st.cam.cam_y = st.pan_start_cam_y - dy / st.cam.zoom;
                        st.manual_camera = true;
                        true
                    } else {
                        false
                    }
                };
                if redraw {
                    w.queue_draw();
                }
            });
        }
        {
            let weak = self.downgrade();
            drag_left.connect_drag_end(move |_, _, _| {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut st) = w.imp().inner.try_borrow_mut() {
                    st.panning = false;
                }
                w.set_cursor(None);
            });
        }
        {
            let weak = self.downgrade();
            drag_left.connect_cancel(move |_, _| {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut st) = w.imp().inner.try_borrow_mut() {
                    st.panning = false;
                }
                w.set_cursor(None);
            });
        }
        self.add_controller(drag_left);

        // Middle-button drag always pans
        let drag_mid = gtk::GestureDrag::builder().button(2).build();
        {
            let weak = self.downgrade();
            drag_mid.connect_drag_begin(move |gesture, _, _| {
                let Some(w) = weak.upgrade() else { return };
                {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    st.panning = true;
                    st.pan_start_cam_x = st.cam.cam_x;
                    st.pan_start_cam_y = st.cam.cam_y;
                    st.anim = None;
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                w.set_cursor_from_name(Some("grabbing"));
            });
        }
        {
            let weak = self.downgrade();
            drag_mid.connect_drag_update(move |_, dx, dy| {
                let Some(w) = weak.upgrade() else { return };
                let redraw = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    if st.panning {
                        st.cam.cam_x = st.pan_start_cam_x - dx / st.cam.zoom;
                        st.cam.cam_y = st.pan_start_cam_y - dy / st.cam.zoom;
                        st.manual_camera = true;
                        true
                    } else {
                        false
                    }
                };
                if redraw {
                    w.queue_draw();
                }
            });
        }
        {
            let weak = self.downgrade();
            drag_mid.connect_drag_end(move |_, _, _| {
                let Some(w) = weak.upgrade() else { return };
                let interactive = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        w.set_cursor(None);
                        return;
                    };
                    st.panning = false;
                    st.is_interactive_zoom()
                };
                w.sync_interactive_class(interactive);
                w.set_cursor(None);
            });
        }
        {
            let weak = self.downgrade();
            drag_mid.connect_cancel(move |_, _| {
                let Some(w) = weak.upgrade() else { return };
                let interactive = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        w.set_cursor(None);
                        return;
                    };
                    st.panning = false;
                    st.is_interactive_zoom()
                };
                w.sync_interactive_class(interactive);
                w.set_cursor(None);
            });
        }
        self.add_controller(drag_mid);

        // Single-click selects node; double-click opens in agent-memory-manager or resets fit
        let click = gtk::GestureClick::builder().button(1).build();
        {
            let weak = self.downgrade();
            click.connect_pressed(move |_, _, sx, sy| {
                if let Some(w) = weak.upgrade() {
                    if let Ok(mut st) = w.imp().inner.try_borrow_mut() {
                        st.click_press = Some((sx, sy));
                    }
                }
            });
        }
        {
            let weak = self.downgrade();
            click.connect_released(move |_, n_press, sx, sy| {
                let Some(w) = weak.upgrade() else { return };
                let was_drag = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    let moved = st
                        .click_press
                        .take()
                        .is_some_and(|(px, py)| (sx - px).hypot(sy - py) > 6.0);
                    moved || st.panning
                };
                if was_drag {
                    return;
                }
                let width = w.width() as f64;
                let height = w.height() as f64;
                let hit = {
                    let Ok(st) = w.imp().inner.try_borrow() else {
                        return;
                    };
                    hit_test_nodes(&st.snap, &st.active, &st.cam, sx, sy, width, height)
                };
                if n_press >= 2 {
                    if let Some(idx) = hit {
                        let doc_id = {
                            let Ok(st) = w.imp().inner.try_borrow() else {
                                return;
                            };
                            st.snap.nodes.get(idx).map(|n| n.id.clone())
                        };
                        if let Some(id) = doc_id {
                            open_memory_manager_graph(Some(&id));
                        }
                    } else {
                        w.reset_camera();
                    }
                    return;
                }
                let info = {
                    let Ok(mut st) = w.imp().inner.try_borrow_mut() else {
                        return;
                    };
                    if hit == st.selected && hit.is_none() {
                        return;
                    }
                    st.selected = hit;
                    hit.and_then(|idx| Self::selected_info_at(&st, idx))
                };
                w.queue_draw();
                w.emit_select(info);
            });
        }
        self.add_controller(click);
    }
}

// ---- Card Handle & UI Builder ----

struct MemoryGraphRuntime {
    widget_id: String,
    card_w: f64,
    card_h: f64,
    canvas: MemoryGraphCanvas,
    title_lbl: gtk::Label,
    fit_btn: gtk::Button,
    footer_box: gtk::Box,
    last_snap: Arc<GraphSnapshotData>,
    last_cfg: MemoryGraphConfig,
    selected_info: Option<SelectedNodeInfo>,
    live_dot: gtk::Box,
    live_text: gtk::Label,
    live_btn: gtk::Button,
}

#[derive(Clone)]
pub struct MemoryGraphHandle {
    runtime: Rc<RefCell<MemoryGraphRuntime>>,
}

impl MemoryGraphHandle {
    pub fn set_frame_size(&self, w: f64, h: f64) {
        let Ok(mut rt) = self.runtime.try_borrow_mut() else {
            return;
        };
        if (rt.card_w - w).abs() < 0.25 && (rt.card_h - h).abs() < 0.25 {
            return;
        }
        let prev_w = rt.card_w;
        rt.card_w = w;
        rt.card_h = h;
        apply_responsive_chrome(&rt);
        let crossed_footer_tier = (prev_w < 280.0) != (w < 280.0)
            || (prev_w < 340.0) != (w < 340.0)
            || (prev_w < 460.0) != (w < 460.0);
        if crossed_footer_tier {
            rebuild_footer(&rt);
        }
        rt.canvas.queue_refit();
    }

    pub fn set_resizing(&self, _resizing: bool) {}

    pub fn flush_animations_for_test(&self) {
        if let Ok(rt) = self.runtime.try_borrow() {
            rt.canvas.flush_animations();
        }
    }

    /// Regression helper for `--desktop-smoke-test`: simulates selecting a node in
    /// `MemoryGraphCanvas` and then running the poll-update path that filters/clears
    /// that selection, verifying no `RefCell` re-entrancy panic occurs.
    pub fn trigger_selection_clear_smoke_test(&self) {
        let snap1 = Arc::new(GraphSnapshotData {
            revision: 1,
            nodes: vec![WireGraphNode {
                id: "shared:smoke-1".to_string(),
                node_kind: WireNodeKind::Doc,
                source: "shared".to_string(),
                kind: "note".to_string(),
                title: "Smoke Node".to_string(),
                project_key: "-etc-nixos".to_string(),
                updated: 100.0,
                total_degree: 0,
            }],
            edges: Vec::new(),
            id_to_idx: HashMap::from([("shared:smoke-1".to_string(), 0)]),
            positions: vec![(0.0, 0.0)],
            counts_by_source: [1, 0, 0, 0, 0],
            min_ts: 100.0,
            max_ts: 100.0,
            last_updated: None,
            last_error: None,
            fetching: false,
            pulses: Vec::new(),
            last_activity: None,
        });
        let cfg_all = MemoryGraphConfig::default();
        let canvas = {
            let mut rt = self.runtime.borrow_mut();
            rt.last_snap = Arc::clone(&snap1);
            rt.last_cfg = cfg_all.clone();
            rt.canvas.clone()
        };
        canvas.update_state(snap1, cfg_all);
        {
            let mut st = canvas.imp().inner.borrow_mut();
            st.selected = Some(0);
            let info = MemoryGraphCanvas::selected_info_at(&st, 0);
            drop(st);
            canvas.emit_select(info);
        }
        assert!(self.runtime.borrow().selected_info.is_some());

        let mut cfg_filtered = MemoryGraphConfig::default();
        cfg_filtered.show_shared = false;
        let snap2 = {
            let mut rt = self.runtime.borrow_mut();
            rt.last_cfg = cfg_filtered.clone();
            Arc::clone(&rt.last_snap)
        };
        // Mirrors the 350ms poll timer: `rt` is NOT borrowed across `update_state`.
        canvas.update_state(snap2, cfg_filtered);
        let rt = self.runtime.borrow();
        update_header_status(&rt);
        rebuild_footer(&rt);
        assert!(
            rt.selected_info.is_none(),
            "selection must clear cleanly via on_select without RefCell panic"
        );
    }
}

fn apply_responsive_chrome(rt: &MemoryGraphRuntime) {
    let narrow = rt.card_w < 240.0;
    rt.title_lbl
        .set_text(if narrow { "記憶グラフ" } else { "AI 共有記憶" });
    rt.fit_btn.set_visible(rt.card_w >= 220.0);
    let show_footer = rt.card_w >= 220.0 && rt.card_h >= 210.0;
    rt.footer_box.set_visible(show_footer);
}

fn update_header_status(rt: &MemoryGraphRuntime) {
    for cls in ["live", "syncing", "offline"] {
        rt.live_dot.remove_css_class(cls);
    }
    let snap = &rt.last_snap;
    let vis_nodes = snap
        .nodes
        .iter()
        .filter(|n| n.node_kind == WireNodeKind::Doc && rt.last_cfg.source_enabled(&n.source))
        .count();
    if snap.fetching && snap.nodes.is_empty() {
        rt.live_dot.add_css_class("syncing");
        rt.live_text.set_text("同期中…");
    } else if snap.last_error.is_some() && snap.nodes.is_empty() {
        rt.live_dot.add_css_class("offline");
        rt.live_text.set_text("待機");
    } else {
        if snap.fetching {
            rt.live_dot.add_css_class("syncing");
        } else if snap.last_error.is_some() {
            rt.live_dot.add_css_class("offline");
        } else {
            rt.live_dot.add_css_class("live");
        }
        rt.live_text.set_text(&format!("{vis_nodes}"));
    }

    let time_str = snap
        .last_updated
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "未取得".to_string());
    let mut tip = format!(
        "ノード: {} 件 / リンク: {} 件\n最終同期: {time_str}\nクリックで今すぐ更新",
        snap.nodes.len(),
        snap.edges.len()
    );
    if let Some(ref err) = snap.last_error {
        tip.push_str(&format!("\n警告: {err}"));
    }
    rt.live_btn.set_tooltip_text(Some(&tip));
}

fn rebuild_footer(rt: &MemoryGraphRuntime) {
    while let Some(c) = rt.footer_box.first_child() {
        rt.footer_box.remove(&c);
    }

    // Mode 1: Selected node bar
    if let Some(ref sel) = rt.selected_info {
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("ringo-mgraph-dot");
        dot.add_css_class(&format!("ringo-mgraph-dot-{}", sel.source));
        dot.set_valign(gtk::Align::Center);

        let lbl = gtk::Label::new(Some(&sel.title));
        lbl.add_css_class("ringo-mgraph-selected-lbl");
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        lbl.set_width_chars(1);
        lbl.set_ellipsize(pango::EllipsizeMode::End);

        let deg = gtk::Label::new(Some(&format!("{} link", sel.total_degree)));
        deg.add_css_class("ringo-mgraph-live-text");

        let open_btn = gtk::Button::with_label("開く");
        open_btn.add_css_class("ringo-mgraph-open-btn");
        open_btn.set_has_frame(false);
        open_btn.set_cursor_from_name(Some("pointer"));
        let doc_id = sel.id.clone();
        open_btn.connect_clicked(move |_| {
            open_memory_manager_graph(Some(&doc_id));
        });

        rt.footer_box.append(&dot);
        rt.footer_box.append(&lbl);
        rt.footer_box.append(&deg);
        rt.footer_box.append(&open_btn);
        return;
    }

    // Mode 2: Recent live activity banner (when narrow, replaces chips for 15s; when wide, shown alongside chips)
    let active_banner = rt
        .last_snap
        .last_activity
        .as_ref()
        .filter(|act| Instant::now().duration_since(act.at).as_secs() < ACTIVITY_BANNER_SECS);
    if let Some(act) = active_banner {
        if rt.card_w >= 260.0 && rt.card_w < 460.0 {
            let pill = gtk::Label::new(Some(&act.label));
            pill.add_css_class("ringo-mgraph-activity");
            pill.set_xalign(0.0);
            pill.set_hexpand(true);
            pill.set_width_chars(1);
            pill.set_ellipsize(pango::EllipsizeMode::End);
            rt.footer_box.append(&pill);
            return;
        }
    }

    // Mode 3: Source filter chips (plus optional trailing activity pill on wide cards)
    let show_counts = rt.card_w >= 340.0;
    for (idx, &src) in SOURCE_KEYS.iter().enumerate() {
        let count = rt.last_snap.counts_by_source[idx];
        let enabled = rt.last_cfg.source_enabled(src);
        let btn = gtk::Button::new();
        btn.add_css_class("ringo-mgraph-source-chip");
        if enabled {
            btn.add_css_class("active");
        } else {
            btn.add_css_class("inactive");
        }
        btn.set_has_frame(false);
        btn.set_cursor_from_name(Some("pointer"));

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("ringo-mgraph-dot");
        dot.add_css_class(&format!("ringo-mgraph-dot-{src}"));
        dot.set_valign(gtk::Align::Center);
        row.append(&dot);

        if rt.card_w >= 280.0 {
            let text = if show_counts {
                format!("{} {count}", source_short_label(src))
            } else {
                source_short_label(src).to_string()
            };
            let lbl = gtk::Label::new(Some(&text));
            lbl.set_ellipsize(pango::EllipsizeMode::End);
            row.append(&lbl);
        }
        btn.set_child(Some(&row));
        btn.set_tooltip_text(Some(&format!(
            "{}: {count} 件（クリックで表示切替）",
            source_short_label(src)
        )));

        let wid = rt.widget_id.clone();
        let src_s = src.to_string();
        btn.connect_clicked(move |_| {
            let mut next = load_memory_graph_config(&wid);
            let cur = next.source_enabled(&src_s);
            next.set_source_enabled(&src_s, !cur);
            save_memory_graph_config(&wid, &next);
        });
        rt.footer_box.append(&btn);
    }

    if let Some(act) = active_banner {
        if rt.card_w >= 460.0 {
            let pill = gtk::Label::new(Some(&act.label));
            pill.add_css_class("ringo-mgraph-activity");
            pill.set_xalign(1.0);
            pill.set_hexpand(true);
            pill.set_width_chars(1);
            pill.set_ellipsize(pango::EllipsizeMode::End);
            rt.footer_box.append(&pill);
        }
    }
}

fn sample_memory_graph_snapshot() -> GraphSnapshotData {
    let raw_nodes: [(&str, &str, &str, f64, f64, f64, usize); 16] = [
        ("shared:ringo-arch", "shared", "Ringo 設計方針", 0.0, 0.0, 1000.0, 6),
        ("shared:widget-spec", "shared", "ウィジェット仕様", -72.0, -48.0, 960.0, 4),
        ("shared:glass-theme", "shared", "Liquid Glass", 78.0, -42.0, 940.0, 4),
        ("shared:kernel-v3", "shared", "Linux 7.4", -12.0, 74.0, 900.0, 3),
        ("claude:ui-review", "claude", "UI 改善メモ", -128.0, -14.0, 880.0, 3),
        ("claude:css-audit", "claude", "CSS 同期検証", -104.0, -96.0, 860.0, 2),
        ("claude:tests", "claude", "単体テスト", -144.0, 56.0, 820.0, 2),
        ("codex:compositor", "codex", "Smithay 0.7", 132.0, 16.0, 980.0, 3),
        ("codex:ipc-proto", "codex", "IPC 契約", 104.0, -88.0, 910.0, 2),
        ("codex:spring-physics", "codex", "減衰スプリング", 148.0, 78.0, 850.0, 2),
        ("opencode:strata-llm", "opencode", "Strata LLM", -68.0, 106.0, 870.0, 3),
        ("opencode:local-rag", "opencode", "RAG 検索", -128.0, 114.0, 800.0, 2),
        ("opencode:tools", "opencode", "MCP 連携", -16.0, 134.0, 780.0, 2),
        ("antigravity:gallery", "antigravity", "ギャラリー見本", 42.0, -104.0, 990.0, 3),
        ("antigravity:pixel-art", "antigravity", "16bit ピクセル", 48.0, 58.0, 970.0, 3),
        ("antigravity:launcher", "antigravity", "ランチャー配置", 96.0, 108.0, 920.0, 2),
    ];
    let mut nodes = Vec::with_capacity(raw_nodes.len());
    let mut positions = Vec::with_capacity(raw_nodes.len());
    let mut id_to_idx = HashMap::with_capacity(raw_nodes.len());
    let mut counts_by_source = [0usize; 5];
    for (idx, (id, src, title, x, y, upd, deg)) in raw_nodes.iter().enumerate() {
        if let Some(si) = source_index(src) {
            counts_by_source[si] += 1;
        }
        id_to_idx.insert((*id).to_string(), idx);
        positions.push((*x, *y));
        nodes.push(WireGraphNode {
            id: (*id).to_string(),
            node_kind: WireNodeKind::Doc,
            source: (*src).to_string(),
            kind: "note".to_string(),
            title: (*title).to_string(),
            project_key: "nixos".to_string(),
            updated: *upd,
            total_degree: *deg,
        });
    }
    let edge_defs: [(usize, usize, WireEdgeKind); 22] = [
        (0, 1, WireEdgeKind::Wikilink),
        (0, 2, WireEdgeKind::Wikilink),
        (0, 3, WireEdgeKind::Wikilink),
        (0, 4, WireEdgeKind::Related),
        (0, 7, WireEdgeKind::Related),
        (0, 14, WireEdgeKind::Wikilink),
        (1, 4, WireEdgeKind::Wikilink),
        (1, 5, WireEdgeKind::Related),
        (1, 13, WireEdgeKind::Wikilink),
        (2, 8, WireEdgeKind::Related),
        (2, 13, WireEdgeKind::Wikilink),
        (2, 14, WireEdgeKind::Wikilink),
        (3, 10, WireEdgeKind::Wikilink),
        (3, 12, WireEdgeKind::Related),
        (4, 5, WireEdgeKind::Wikilink),
        (4, 6, WireEdgeKind::Related),
        (7, 8, WireEdgeKind::Wikilink),
        (7, 9, WireEdgeKind::Related),
        (10, 11, WireEdgeKind::Wikilink),
        (10, 12, WireEdgeKind::Related),
        (14, 15, WireEdgeKind::Wikilink),
        (13, 5, WireEdgeKind::Correction),
    ];
    let edges = edge_defs
        .iter()
        .map(|&(source, target, kind)| WireGraphEdge {
            source,
            target,
            kind,
            weight: 1.0,
        })
        .collect();
    GraphSnapshotData {
        revision: 1,
        nodes,
        edges,
        id_to_idx,
        positions,
        counts_by_source,
        min_ts: 780.0,
        max_ts: 1000.0,
        pulses: Vec::new(),
        last_activity: None,
        last_updated: Some(Local::now()),
        last_error: None,
        fetching: false,
    }
}

/// Populates a static, timer-free `memory-graph` preview card matching real widget chrome & graph rendering.
pub(crate) fn build_memory_graph_preview_content(
    card: &gtk::Box,
    card_w: f64,
    card_h: f64,
    color_mode: MemoryGraphColorMode,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-mgraph");
    card.set_spacing(6);

    let live = current_snapshot();
    let snap: Arc<GraphSnapshotData> = if live.nodes.len() >= 4 && live.positions.len() == live.nodes.len() {
        let mut cloned = (*live).clone();
        cloned.pulses.clear();
        cloned.last_activity = None;
        cloned.fetching = false;
        cloned.last_error = None;
        Arc::new(cloned)
    } else {
        Arc::new(sample_memory_graph_snapshot())
    };
    let cfg = MemoryGraphConfig {
        color_mode,
        ..MemoryGraphConfig::default()
    };

    let narrow = card_w < 240.0;
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    header.add_css_class("ringo-mgraph-header");

    let title_lbl = gtk::Label::new(Some(if narrow { "記憶グラフ" } else { "AI 共有記憶" }));
    title_lbl.add_css_class("ringo-widget-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_hexpand(true);
    title_lbl.set_width_chars(1);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    header.append(&title_lbl);

    let live_btn = gtk::Button::new();
    live_btn.add_css_class("ringo-mgraph-live-btn");
    live_btn.set_has_frame(false);
    live_btn.set_valign(gtk::Align::Center);
    let live_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    live_dot.add_css_class("ringo-mgraph-live-dot");
    live_dot.add_css_class("live");
    live_dot.set_valign(gtk::Align::Center);
    let vis_nodes = snap
        .nodes
        .iter()
        .filter(|n| n.node_kind == WireNodeKind::Doc && cfg.source_enabled(&n.source))
        .count();
    let live_text = gtk::Label::new(Some(&vis_nodes.to_string()));
    live_text.add_css_class("ringo-mgraph-live-text");
    live_text.set_width_chars(1);
    live_text.set_ellipsize(pango::EllipsizeMode::End);
    live_box.append(&live_dot);
    live_box.append(&live_text);
    live_btn.set_child(Some(&live_box));
    header.append(&live_btn);

    if card_w >= 220.0 {
        let fit_btn = gtk::Button::from_icon_name("zoom-fit-best-symbolic");
        fit_btn.add_css_class("ringo-mgraph-tool-btn");
        fit_btn.set_has_frame(false);
        fit_btn.set_valign(gtk::Align::Center);
        header.append(&fit_btn);
    }

    let app_btn = gtk::Button::from_icon_name("external-link-symbolic");
    app_btn.add_css_class("ringo-mgraph-tool-btn");
    app_btn.set_has_frame(false);
    app_btn.set_valign(gtk::Align::Center);
    header.append(&app_btn);
    card.append(&header);

    let canvas = MemoryGraphCanvas::new_preview(render_style, Arc::clone(&snap), cfg.clone());
    card.append(&canvas);

    if card_w >= 220.0 && card_h >= 210.0 {
        let footer_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        footer_box.add_css_class("ringo-mgraph-footer");
        let show_counts = card_w >= 340.0;
        for (idx, &src) in SOURCE_KEYS.iter().enumerate() {
            let count = snap.counts_by_source[idx];
            let btn = gtk::Button::new();
            btn.add_css_class("ringo-mgraph-source-chip");
            btn.add_css_class("active");
            btn.set_has_frame(false);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("ringo-mgraph-dot");
            dot.add_css_class(&format!("ringo-mgraph-dot-{src}"));
            dot.set_valign(gtk::Align::Center);
            row.append(&dot);
            if card_w >= 280.0 {
                let text = if show_counts {
                    format!("{} {count}", source_short_label(src))
                } else {
                    source_short_label(src).to_string()
                };
                let lbl = gtk::Label::new(Some(&text));
                lbl.set_ellipsize(pango::EllipsizeMode::End);
                row.append(&lbl);
            }
            btn.set_child(Some(&row));
            footer_box.append(&btn);
        }
        card.append(&footer_box);
    }
}

pub fn build_memory_graph_card_content(
    widget_id: String,
    card: &gtk::Box,
    init_w: f64,
    init_h: f64,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) -> MemoryGraphHandle {
    card.add_css_class("ringo-widget-mgraph");
    card.set_spacing(6);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    header.add_css_class("ringo-mgraph-header");

    let title_lbl = gtk::Label::new(Some("AI 共有記憶"));
    title_lbl.add_css_class("ringo-widget-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_hexpand(true);
    title_lbl.set_width_chars(1);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    header.append(&title_lbl);

    let live_btn = gtk::Button::new();
    live_btn.add_css_class("ringo-mgraph-live-btn");
    live_btn.set_has_frame(false);
    live_btn.set_valign(gtk::Align::Center);
    live_btn.set_cursor_from_name(Some("pointer"));
    let live_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    live_dot.add_css_class("ringo-mgraph-live-dot");
    live_dot.set_valign(gtk::Align::Center);
    let live_text = gtk::Label::new(Some("同期中…"));
    live_text.add_css_class("ringo-mgraph-live-text");
    live_text.set_width_chars(1);
    live_text.set_ellipsize(pango::EllipsizeMode::End);
    live_box.append(&live_dot);
    live_box.append(&live_text);
    live_btn.set_child(Some(&live_box));
    live_btn.connect_clicked(|_| {
        request_refresh_now();
    });
    header.append(&live_btn);

    let fit_btn = gtk::Button::from_icon_name("zoom-fit-best-symbolic");
    fit_btn.add_css_class("ringo-mgraph-tool-btn");
    fit_btn.set_has_frame(false);
    fit_btn.set_valign(gtk::Align::Center);
    fit_btn.set_cursor_from_name(Some("pointer"));
    fit_btn.set_tooltip_text(Some("全体表示にリセット"));
    header.append(&fit_btn);

    let app_btn = gtk::Button::from_icon_name("external-link-symbolic");
    app_btn.add_css_class("ringo-mgraph-tool-btn");
    app_btn.set_has_frame(false);
    app_btn.set_valign(gtk::Align::Center);
    app_btn.set_cursor_from_name(Some("pointer"));
    app_btn.set_tooltip_text(Some("「AI 共有記憶」アプリでグラフを開く"));
    app_btn.connect_clicked(|_| {
        open_memory_manager_graph(None);
    });
    header.append(&app_btn);
    card.append(&header);

    let runtime_slot: Rc<RefCell<Weak<RefCell<MemoryGraphRuntime>>>> =
        Rc::new(RefCell::new(Weak::new()));
    let slot_sel = Rc::clone(&runtime_slot);
    let canvas = MemoryGraphCanvas::new(
        render_style,
        Rc::new(move |info| {
            let rt_opt = slot_sel.borrow().upgrade();
            if let Some(rt_rc) = rt_opt {
                if let Ok(mut rt) = rt_rc.try_borrow_mut() {
                    rt.selected_info = info;
                    rebuild_footer(&rt);
                }
            }
        }),
    );
    card.append(&canvas);

    {
        let canvas_fit = canvas.downgrade();
        fit_btn.connect_clicked(move |_| {
            if let Some(c) = canvas_fit.upgrade() {
                c.reset_camera();
            }
        });
    }

    let footer_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    footer_box.add_css_class("ringo-mgraph-footer");
    card.append(&footer_box);

    let mut lease = Some(register_widget_lease());
    let init_snap = current_snapshot();
    let init_cfg = load_memory_graph_config(&widget_id);

    canvas.update_state(Arc::clone(&init_snap), init_cfg.clone());

    let runtime = Rc::new(RefCell::new(MemoryGraphRuntime {
        widget_id: widget_id.clone(),
        card_w: init_w,
        card_h: init_h,
        canvas,
        title_lbl,
        fit_btn,
        footer_box: footer_box.clone(),
        last_snap: init_snap.clone(),
        last_cfg: init_cfg,
        selected_info: None,
        live_dot,
        live_text,
        live_btn,
    }));
    *runtime_slot.borrow_mut() = Rc::downgrade(&runtime);

    {
        let rt = runtime.borrow();
        apply_responsive_chrome(&rt);
        update_header_status(&rt);
        rebuild_footer(&rt);
    }

    {
        let canvas_d = runtime.borrow().canvas.downgrade();
        let slot_d = Rc::clone(&runtime_slot);
        card.connect_destroy(move |_| {
            if let Ok(mut s) = slot_d.try_borrow_mut() {
                *s = Weak::new();
            }
            if let Some(c) = canvas_d.upgrade() {
                c.clear_for_destroy();
            }
        });
    }

    let mut last_hub_rev = init_snap.revision;
    let mut last_cfg_rev = memory_graph_config_revision();
    let mut last_reset_seq = current_camera_reset_seq(&widget_id);
    let mut banner_was_visible = init_snap
        .last_activity
        .as_ref()
        .is_some_and(|act| Instant::now().duration_since(act.at).as_secs() < ACTIVITY_BANNER_SECS);
    let weak_card = card.downgrade();
    let rt_poll = Rc::downgrade(&runtime);
    let wid_poll = widget_id;

    glib::timeout_add_local(Duration::from_millis(350), move || {
        let Some(_card_alive) = weak_card.upgrade() else {
            lease.take();
            return glib::ControlFlow::Break;
        };
        let Some(rt_rc) = rt_poll.upgrade() else {
            lease.take();
            return glib::ControlFlow::Break;
        };
        if crate::sysinfo::is_screen_locked() || crate::widgets::is_desktop_occluded() {
            return glib::ControlFlow::Continue;
        }
        let hrev = hub_revision();
        let crev = memory_graph_config_revision();
        let rseq = current_camera_reset_seq(&wid_poll);

        if hrev != last_hub_rev || crev != last_cfg_rev || rseq != last_reset_seq {
            let update_args = {
                let Ok(mut rt) = rt_rc.try_borrow_mut() else {
                    return glib::ControlFlow::Continue;
                };
                if hrev != last_hub_rev {
                    last_hub_rev = hrev;
                    rt.last_snap = current_snapshot();
                }
                if crev != last_cfg_rev {
                    last_cfg_rev = crev;
                    rt.last_cfg = load_memory_graph_config(&rt.widget_id);
                }
                let need_reset = if rseq != last_reset_seq {
                    last_reset_seq = rseq;
                    true
                } else {
                    false
                };
                (
                    rt.canvas.clone(),
                    Arc::clone(&rt.last_snap),
                    rt.last_cfg.clone(),
                    need_reset,
                )
            };
            // Drop `rt` before calling canvas methods that can emit `on_select` re-entrantly.
            let (canvas_u, snap_c, cfg_c, need_reset) = update_args;
            if need_reset {
                canvas_u.reset_camera();
            }
            canvas_u.update_state(snap_c, cfg_c);
            if let Ok(rt) = rt_rc.try_borrow() {
                update_header_status(&rt);
                rebuild_footer(&rt);
                banner_was_visible = rt
                    .last_snap
                    .last_activity
                    .as_ref()
                    .is_some_and(|act| {
                        Instant::now().duration_since(act.at).as_secs() < ACTIVITY_BANNER_SECS
                    });
            }
        } else if banner_was_visible {
            let still_visible = rt_rc
                .try_borrow()
                .ok()
                .and_then(|rt| {
                    rt.last_snap
                        .last_activity
                        .as_ref()
                        .map(|act| {
                            Instant::now().duration_since(act.at).as_secs() < ACTIVITY_BANNER_SECS
                        })
                })
                .unwrap_or(true);
            if !still_visible {
                banner_was_visible = false;
                if let Ok(rt) = rt_rc.try_borrow() {
                    rebuild_footer(&rt);
                }
            }
        }
        glib::ControlFlow::Continue
    });

    MemoryGraphHandle { runtime }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agent_memory_graph_json_and_counts_sources() {
        let json = r#"{
          "nodes": [
            {"id":"shared:n1","node_kind":"doc","source":"shared","kind":"note","title":"共有ノート1","project_key":"-etc-nixos","updated":100.0,"total_degree":2},
            {"id":"claude:n2","node_kind":"doc","source":"claude","kind":"memory","title":"Claude記憶","project_key":"-etc-nixos","updated":200.0,"total_degree":1},
            {"id":"codex:n3","node_kind":"doc","source":"codex","kind":"memory","title":"Codex記憶","project_key":"-etc-nixos","updated":300.0,"total_degree":1},
            {"id":"opencode:n4","node_kind":"doc","source":"opencode","kind":"session","title":"OpenCode","project_key":"-etc-nixos","updated":400.0,"total_degree":0},
            {"id":"antigravity:n5","node_kind":"doc","source":"antigravity","kind":"session","title":"Agy","project_key":"-etc-nixos","updated":500.0,"total_degree":0}
          ],
          "edges": [
            {"source":0,"target":1,"kind":"wikilink","weight":1.0},
            {"source":0,"target":2,"kind":"related","weight":0.45}
          ]
        }"#.as_bytes();
        let parsed = parse_graph_json_bytes(json).expect("graph json parses");
        assert_eq!(parsed.nodes.len(), 5);
        assert_eq!(parsed.edges.len(), 2);
        assert_eq!(parsed.counts_by_source, [1, 1, 1, 1, 1]);
        assert_eq!(parsed.min_ts, 100.0);
        assert_eq!(parsed.max_ts, 500.0);
        assert_eq!(parsed.edges[0].kind, WireEdgeKind::Wikilink);
        assert_eq!(parsed.edges[1].kind, WireEdgeKind::Related);
    }

    #[test]
    fn incremental_layout_preserves_existing_node_positions_and_places_new_nodes() {
        let n0 = WireGraphNode {
            id: "shared:a".into(),
            node_kind: WireNodeKind::Doc,
            source: "shared".into(),
            kind: "note".into(),
            title: "A".into(),
            project_key: "p".into(),
            updated: 10.0,
            total_degree: 1,
        };
        let n1 = WireGraphNode {
            id: "claude:b".into(),
            node_kind: WireNodeKind::Doc,
            source: "claude".into(),
            kind: "memory".into(),
            title: "B".into(),
            project_key: "p".into(),
            updated: 20.0,
            total_degree: 1,
        };
        let pos0 = compute_incremental_layout(&[], &[], &[], &[n0.clone(), n1.clone()], &[WireGraphEdge {
            source: 0,
            target: 1,
            kind: WireEdgeKind::Wikilink,
            weight: 1.0,
        }]);
        assert_eq!(pos0.len(), 2);
        assert!(pos0.iter().all(|p| p.0.is_finite() && p.1.is_finite()));

        // Identical topology returns exact coordinates
        let same = compute_incremental_layout(
            &[n0.clone(), n1.clone()],
            &pos0,
            &[WireGraphEdge {
                source: 0,
                target: 1,
                kind: WireEdgeKind::Wikilink,
                weight: 1.0,
            }],
            &[n0.clone(), n1.clone()],
            &[WireGraphEdge {
                source: 0,
                target: 1,
                kind: WireEdgeKind::Wikilink,
                weight: 1.0,
            }],
        );
        assert_eq!(same, pos0);

        // Adding a new node linked to shared:a keeps existing coordinates close & places new node nearby
        let n2 = WireGraphNode {
            id: "antigravity:c".into(),
            node_kind: WireNodeKind::Doc,
            source: "antigravity".into(),
            kind: "session".into(),
            title: "C".into(),
            project_key: "p".into(),
            updated: 30.0,
            total_degree: 1,
        };
        let pos1 = compute_incremental_layout(
            &[n0.clone(), n1.clone()],
            &pos0,
            &[WireGraphEdge {
                source: 0,
                target: 1,
                kind: WireEdgeKind::Wikilink,
                weight: 1.0,
            }],
            &[n0, n1, n2],
            &[
                WireGraphEdge {
                    source: 0,
                    target: 1,
                    kind: WireEdgeKind::Wikilink,
                    weight: 1.0,
                },
                WireGraphEdge {
                    source: 0,
                    target: 2,
                    kind: WireEdgeKind::DocRef,
                    weight: 1.0,
                },
            ],
        );
        assert_eq!(pos1.len(), 3);
        assert!(pos1.iter().all(|p| p.0.is_finite() && p.1.is_finite()));
        let drift0 = (pos1[0].0 - pos0[0].0).hypot(pos1[0].1 - pos0[0].1);
        assert!(drift0 < 40.0, "existing node drifted unexpectedly: {drift0}");
    }

    #[test]
    fn diff_graph_detects_added_and_updated_nodes_without_false_positives() {
        let now = Instant::now();
        let make = |id: &str, title: &str, updated: f64| WireGraphNode {
            id: id.into(),
            node_kind: WireNodeKind::Doc,
            source: "shared".into(),
            kind: "note".into(),
            title: title.into(),
            project_key: "p".into(),
            updated,
            total_degree: 0,
        };
        // Initial load -> no pulses
        let (p0, n0) = diff_graph_nodes(&[], &[make("shared:a", "A", 10.0)], now);
        assert!(p0.is_empty() && n0.is_none());

        // Same timestamps -> no pulses
        let prev = vec![make("shared:a", "A", 10.0), make("shared:b", "B", 20.0)];
        let (p1, n1) = diff_graph_nodes(&prev, &prev, now);
        assert!(p1.is_empty() && n1.is_none());

        // Updated + added
        let next = vec![
            make("shared:a", "A", 10.0),
            make("shared:b", "B", 25.0),
            make("shared:c", "C", 30.0),
        ];
        let (p2, n2) = diff_graph_nodes(&prev, &next, now);
        assert_eq!(p2.len(), 2);
        assert!(p2.iter().any(|p| p.node_id == "shared:b" && p.kind == PulseKind::Updated));
        assert!(p2.iter().any(|p| p.node_id == "shared:c" && p.kind == PulseKind::Added));
        assert!(n2.unwrap().label.contains("C"));
    }

    #[test]
    fn parses_recall_log_tail_entries_with_colon_doc_ids() {
        let chunk = "\
2026-12-29T08:16:38Z\tantigravity\t\n\
2026-12-29T08:16:39Z\tantigravity\tshared:agent-memory-manager-app:0.70,claude:-etc-nixos/fan-pump:0.62\n\
2026-12-29T08:16:40Z\tcodex\tcodex:thread-123\n";
        let evs = parse_recall_log_chunk(chunk);
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].agent, "antigravity");
        assert_eq!(
            evs[0].doc_ids,
            vec!["shared:agent-memory-manager-app", "claude:-etc-nixos/fan-pump"]
        );
        assert_eq!(evs[1].agent, "codex");
        assert_eq!(evs[1].doc_ids, vec!["codex:thread-123"]);
    }

    #[test]
    fn filter_mask_respects_sources_related_and_orphans() {
        let json = br#"{
          "nodes": [
            {"id":"shared:1","node_kind":"doc","source":"shared","kind":"note","title":"1","total_degree":1},
            {"id":"claude:2","node_kind":"doc","source":"claude","kind":"memory","title":"2","total_degree":1},
            {"id":"codex:3","node_kind":"doc","source":"codex","kind":"memory","title":"3","total_degree":0}
          ],
          "edges": [
            {"source":0,"target":1,"kind":"related","weight":0.5}
          ]
        }"#;
        let parsed = parse_graph_json_bytes(json).unwrap();
        let snap = GraphSnapshotData {
            nodes: parsed.nodes,
            edges: parsed.edges,
            id_to_idx: parsed.id_to_idx,
            ..GraphSnapshotData::default()
        };

        let mut cfg = MemoryGraphConfig::default();
        assert_eq!(compute_active_mask(&snap, &cfg), vec![true, true, true]);

        cfg.show_orphans = false;
        assert_eq!(compute_active_mask(&snap, &cfg), vec![true, true, false]);

        cfg.show_related = false;
        assert_eq!(compute_active_mask(&snap, &cfg), vec![false, false, false]);

        cfg.show_orphans = true;
        cfg.show_claude = false;
        assert_eq!(compute_active_mask(&snap, &cfg), vec![true, false, true]);
    }

    #[test]
    fn camera_fit_and_screen_world_roundtrip_and_hit_test() {
        let positions = vec![(-100.0, -50.0), (100.0, 50.0)];
        let active = vec![true, true];
        let cam = compute_fit_camera(&positions, &active, 400.0, 300.0).expect("fit camera");
        assert!((cam.cam_x - 0.0).abs() < 1e-6);
        assert!((cam.cam_y - 0.0).abs() < 1e-6);
        let (sx, sy) = cam.world_to_screen(100.0, 50.0, 400.0, 300.0);
        let (wx, wy) = cam.screen_to_world(sx, sy, 400.0, 300.0);
        assert!((wx - 100.0).abs() < 1e-6 && (wy - 50.0).abs() < 1e-6);

        let snap = GraphSnapshotData {
            nodes: vec![
                WireGraphNode {
                    id: "shared:0".into(),
                    node_kind: WireNodeKind::Doc,
                    source: "shared".into(),
                    kind: "note".into(),
                    title: "0".into(),
                    project_key: String::new(),
                    updated: 0.0,
                    total_degree: 2,
                },
                WireGraphNode {
                    id: "claude:1".into(),
                    node_kind: WireNodeKind::Doc,
                    source: "claude".into(),
                    kind: "memory".into(),
                    title: "1".into(),
                    project_key: String::new(),
                    updated: 0.0,
                    total_degree: 4,
                },
            ],
            positions,
            ..GraphSnapshotData::default()
        };
        assert_eq!(
            hit_test_nodes(&snap, &active, &cam, sx, sy, 400.0, 300.0),
            Some(1)
        );
        assert_eq!(
            hit_test_nodes(&snap, &active, &cam, 0.0, 0.0, 400.0, 300.0),
            None
        );
    }

    #[test]
    fn graph_cache_key_invalidates_on_revision_camera_focus_and_style() {
        let mut snap = GraphSnapshotData {
            revision: 7,
            ..GraphSnapshotData::default()
        };
        let mut cfg = MemoryGraphConfig::default();
        let mut cam = CameraState {
            cam_x: 12.0,
            cam_y: -8.0,
            zoom: 1.25,
        };
        let mut rstyle = WidgetRenderStyle::default();
        let pal = icons8_accent_palette(rstyle.accent_rgb);

        let base = GraphCacheKey::from_state(
            360, 240, 1, &snap, &cfg, &cam, None, None, rstyle, pal,
        );
        let same = GraphCacheKey::from_state(
            360, 240, 1, &snap, &cfg, &cam, None, None, rstyle, pal,
        );
        assert_eq!(base, same);

        snap.revision = 8;
        assert_ne!(
            base,
            GraphCacheKey::from_state(360, 240, 1, &snap, &cfg, &cam, None, None, rstyle, pal)
        );
        snap.revision = 7;

        cam.zoom = 1.5;
        assert_ne!(
            base,
            GraphCacheKey::from_state(360, 240, 1, &snap, &cfg, &cam, None, None, rstyle, pal)
        );
        cam.zoom = 1.25;

        assert_ne!(
            base,
            GraphCacheKey::from_state(360, 240, 1, &snap, &cfg, &cam, Some(3), None, rstyle, pal)
        );
        assert_ne!(
            base,
            GraphCacheKey::from_state(360, 240, 1, &snap, &cfg, &cam, None, Some(2), rstyle, pal)
        );

        cfg.show_related = false;
        assert_ne!(
            base,
            GraphCacheKey::from_state(360, 240, 1, &snap, &cfg, &cam, None, None, rstyle, pal)
        );
        cfg.show_related = true;

        rstyle.pixel_art = !base.pixel_art;
        assert_ne!(
            base,
            GraphCacheKey::from_state(360, 240, 1, &snap, &cfg, &cam, None, None, rstyle, pal)
        );
        rstyle.pixel_art = base.pixel_art;

        rstyle.mode = if base.dark {
            AppearanceMode::Light
        } else {
            AppearanceMode::Dark
        };
        assert_ne!(
            base,
            GraphCacheKey::from_state(360, 240, 1, &snap, &cfg, &cam, None, None, rstyle, pal)
        );
    }

    #[test]
    fn memory_paths_resolve_from_reads_storage_json_and_limits_custom_sources() {
        let unique = format!(
            "ringo-mem-paths-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let env_home = root.join("home");
        let cfg_dir = env_home.join(".config/agent-memory");
        fs::create_dir_all(&cfg_dir).unwrap();

        let mut sources_json = Vec::new();
        for idx in 0..28 {
            sources_json.push(format!(
                r#"{{"id":"ext-{idx}","path":"~/ext/dir-{idx}","enabled":true}}"#
            ));
        }
        sources_json.push(r#"{"id":"ext-disabled","path":"~/ext/disabled","enabled":false}"#.to_string());
        sources_json.push(r#"{"id":"ext-dup","path":"~/ext/dir-0","enabled":true}"#.to_string());

        let cfg_body = format!(
            r#"{{"data_dir":"~/Drive/agent-memory","custom_sources":[{}]}}"#,
            sources_json.join(",")
        );
        let cfg_file = cfg_dir.join("storage.json");
        fs::write(&cfg_file, cfg_body).unwrap();

        let resolved = MemoryPaths::resolve_from(&env_home, None, None, None, None);
        assert_eq!(resolved.data, env_home.join("Drive/agent-memory"));
        assert_eq!(resolved.config_dir, cfg_dir);
        assert_eq!(resolved.custom_dirs.len(), MAX_CUSTOM_WATCH_DIRS);
        assert!(resolved.custom_dirs.contains(&env_home.join("ext/dir-0")));
        assert!(!resolved.custom_dirs.contains(&env_home.join("ext/disabled")));

        let roots = resolved.watch_roots();
        assert!(roots.contains(&cfg_dir));
        assert!(roots.contains(&env_home.join("ext/dir-0")));

        let env_override = env_home.join("override-data");
        let overridden =
            MemoryPaths::resolve_from(&env_home, None, Some(&env_override), None, None);
        assert_eq!(overridden.data, env_override);
        assert_eq!(source_short_label("external"), "外部");
        assert_ne!(source_rgb("external", false), source_rgb("unknown", false));

        let _ = fs::remove_dir_all(&root);
    }
}
