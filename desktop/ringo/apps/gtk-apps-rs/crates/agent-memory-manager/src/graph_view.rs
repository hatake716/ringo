//! Obsidian 風グラフビュー (`GraphCanvas` カスタムウィジェット＋操作 HUD＋設定パネル＋詳細インスペクター)。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::rc::Rc;

use adw::prelude::*;
use app_common::{clear_box, make_box, make_label, make_text_editor, set_textview_text};
use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::pango;
use gtk::subclass::prelude::*;

use crate::adapters::SOURCE_ORDER;
use crate::graph::{EdgeKind, GraphBuildOptions, GraphData, GraphEdge, GraphNode, NodeKind};
use crate::graph_sim::{ForceParams, GraphSim};
use crate::store::{format_timestamp, kind_label, source_label, DocDetail};

const MIN_ZOOM: f64 = 0.08;
const MAX_ZOOM: f64 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Source,
    Project,
    Kind,
    Recency,
}

#[derive(Debug, Clone)]
pub struct ColorGroup {
    pub query: String,
    pub rgb: (f64, f64, f64),
    pub css_class: &'static str,
}

#[derive(Debug, Clone)]
pub struct GraphFilterState {
    pub query: String,
    pub sources: HashMap<&'static str, bool>,
    pub kinds: HashMap<&'static str, bool>,
    pub show_explicit: bool,
    pub show_related: bool,
    pub show_orphans: bool,
    pub show_unresolved: bool,
    pub show_projects: bool,
}

impl Default for GraphFilterState {
    fn default() -> Self {
        let mut sources = HashMap::new();
        for &s in &SOURCE_ORDER {
            sources.insert(s, true);
        }
        let mut kinds = HashMap::new();
        for k in ["note", "memory", "summary", "session"] {
            kinds.insert(k, true);
        }
        Self {
            query: String::new(),
            sources,
            kinds,
            show_explicit: true,
            show_related: true,
            show_orphans: true,
            show_unresolved: false,
            show_projects: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GraphDisplayState {
    pub color_mode: ColorMode,
    pub color_groups: Vec<ColorGroup>,
    pub show_arrows: bool,
    pub text_fade_threshold: f64,
    pub node_scale: f64,
    pub link_thickness: f64,
}

impl Default for GraphDisplayState {
    fn default() -> Self {
        Self {
            color_mode: ColorMode::Source,
            color_groups: Vec::new(),
            show_arrows: false,
            text_fade_threshold: 0.55,
            node_scale: 1.0,
            link_thickness: 1.2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalGraphState {
    pub center_id: Option<String>,
    pub depth: usize,
    pub incoming: bool,
    pub outgoing: bool,
}

impl Default for LocalGraphState {
    fn default() -> Self {
        Self {
            center_id: None,
            depth: 2,
            incoming: true,
            outgoing: true,
        }
    }
}

fn match_single_token(node: &GraphNode, tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("source:") {
        let v = rest.to_lowercase();
        return node.source.to_lowercase() == v
            || source_label(&node.source).to_lowercase().contains(&v);
    }
    if let Some(rest) = tok.strip_prefix("kind:") {
        let v = rest.to_lowercase();
        return node.kind.to_lowercase() == v || kind_label(&node.kind).to_lowercase().contains(&v);
    }
    if let Some(rest) = tok.strip_prefix("type:") {
        return node.note_type.eq_ignore_ascii_case(rest);
    }
    if let Some(rest) = tok.strip_prefix("project:") {
        let v = rest.to_lowercase();
        return node.project.to_lowercase().contains(&v)
            || node.project_key.to_lowercase().contains(&v);
    }
    let needle = tok.to_lowercase();
    [
        node.title.as_str(),
        node.id.as_str(),
        node.description.as_str(),
        node.project.as_str(),
        node.source.as_str(),
        node.kind.as_str(),
        node.note_type.as_str(),
    ]
    .iter()
    .any(|field| field.to_lowercase().contains(&needle))
}

pub fn matches_query(node: &GraphNode, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    for tok in q.split_whitespace() {
        if let Some(neg) = tok.strip_prefix('-') {
            if !neg.is_empty() && match_single_token(node, neg) {
                return false;
            }
        } else if !match_single_token(node, tok) {
            return false;
        }
    }
    true
}

fn parse_hex_rgb(hex: &str) -> (f64, f64, f64) {
    let h = hex.trim().trim_start_matches('#');
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
        }
    }
    (0.35, 0.55, 0.95)
}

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
        ("external", false) => (0.0, 199.0 / 255.0, 190.0 / 255.0),
        ("external", true) => (99.0 / 255.0, 230.0 / 255.0, 226.0 / 255.0),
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

fn kind_rgb(kind: &str, dark: bool) -> (f64, f64, f64) {
    match kind {
        "note" => source_rgb("shared", dark),
        "memory" => source_rgb("claude", dark),
        "summary" => source_rgb("codex", dark),
        "session" => source_rgb("opencode", dark),
        _ => (0.56, 0.56, 0.58),
    }
}

fn recency_rgb(updated: f64, min_ts: f64, max_ts: f64, dark: bool) -> (f64, f64, f64) {
    if updated <= 0.0 || max_ts <= min_ts {
        return (0.56, 0.56, 0.58);
    }
    let t = ((updated - min_ts) / (max_ts - min_ts)).clamp(0.0, 1.0);
    // 古い (スレート青) -> 中間 (シアン) -> 最新 (エメラルド緑)
    let (r0, g0, b0) = if dark {
        (0.36, 0.46, 0.78)
    } else {
        (0.28, 0.39, 0.68)
    };
    let (r1, g1, b1) = if dark {
        (0.20, 0.84, 0.50)
    } else {
        (0.14, 0.72, 0.40)
    };
    (
        r0 + (r1 - r0) * t,
        g0 + (g1 - g0) * t,
        b0 + (b1 - b0) * t,
    )
}

fn node_color(
    node: &GraphNode,
    display: &GraphDisplayState,
    dark: bool,
    min_ts: f64,
    max_ts: f64,
) -> (f64, f64, f64) {
    for grp in &display.color_groups {
        if !grp.query.trim().is_empty() && matches_query(node, &grp.query) {
            return grp.rgb;
        }
    }
    if node.node_kind != NodeKind::Doc {
        return source_rgb(&node.source, dark);
    }
    match display.color_mode {
        ColorMode::Source => source_rgb(&node.source, dark),
        ColorMode::Project => project_rgb(&node.project_key, dark),
        ColorMode::Kind => kind_rgb(&node.kind, dark),
        ColorMode::Recency => recency_rgb(node.updated, min_ts, max_ts, dark),
    }
}

fn node_screen_radius(node: &GraphNode, node_scale: f64, zoom: f64) -> f64 {
    let base = match node.node_kind {
        NodeKind::Project => 6.4,
        NodeKind::Unresolved => 3.8,
        NodeKind::Doc => 4.2 + (node.total_degree as f64).ln_1p() * 2.2,
    };
    (base * node_scale * zoom.powf(0.62)).clamp(2.2, 26.0)
}

#[derive(Clone, Copy)]
struct AnimCamera {
    target_x: f64,
    target_y: f64,
    target_zoom: f64,
}

struct CanvasState {
    data: GraphData,
    sim: GraphSim,
    active: Vec<bool>,
    timelapse_visible: Vec<bool>,
    filter: GraphFilterState,
    display: GraphDisplayState,
    local: LocalGraphState,
    forces: ForceParams,
    cam_x: f64,
    cam_y: f64,
    zoom: f64,
    anim: Option<AnimCamera>,
    needs_fit: bool,
    hovered: Option<usize>,
    selected: Option<usize>,
    sim_running: bool,
    dragging_node: Option<usize>,
    panning: bool,
    drag_start_x: f64,
    drag_start_y: f64,
    pan_start_cam_x: f64,
    pan_start_cam_y: f64,
    drag_moved: bool,
    pinch_start_zoom: f64,
    min_ts: f64,
    max_ts: f64,
    timelapse_playing: bool,
    timelapse_cutoff: Option<f64>,
    tick_active: bool,
    visible_nodes_count: usize,
    visible_edges_count: usize,
    on_select: Option<Rc<dyn Fn(Option<String>)>>,
    on_activate: Option<Rc<dyn Fn(String)>>,
    on_state_change: Option<Rc<dyn Fn()>>,
}

impl Default for CanvasState {
    fn default() -> Self {
        let data = GraphData::default();
        let sim = GraphSim::new(&data);
        Self {
            data,
            sim,
            active: Vec::new(),
            timelapse_visible: Vec::new(),
            filter: GraphFilterState::default(),
            display: GraphDisplayState::default(),
            local: LocalGraphState::default(),
            forces: ForceParams::default(),
            cam_x: 0.0,
            cam_y: 0.0,
            zoom: 1.0,
            anim: None,
            needs_fit: true,
            hovered: None,
            selected: None,
            sim_running: false,
            dragging_node: None,
            panning: false,
            drag_start_x: 0.0,
            drag_start_y: 0.0,
            pan_start_cam_x: 0.0,
            pan_start_cam_y: 0.0,
            drag_moved: false,
            pinch_start_zoom: 1.0,
            min_ts: 0.0,
            max_ts: 0.0,
            timelapse_playing: false,
            timelapse_cutoff: None,
            tick_active: false,
            visible_nodes_count: 0,
            visible_edges_count: 0,
            on_select: None,
            on_activate: None,
            on_state_change: None,
        }
    }
}

impl CanvasState {
    fn edge_allowed(&self, e: &GraphEdge) -> bool {
        match e.kind {
            EdgeKind::Related => self.filter.show_related,
            EdgeKind::Project => self.filter.show_projects,
            _ => self.filter.show_explicit,
        }
    }

    fn world_to_screen(&self, wx: f64, wy: f64, w: f64, h: f64) -> (f64, f64) {
        (
            (wx - self.cam_x) * self.zoom + w * 0.5,
            (wy - self.cam_y) * self.zoom + h * 0.5,
        )
    }

    fn screen_to_world(&self, sx: f64, sy: f64, w: f64, h: f64) -> (f64, f64) {
        (
            (sx - w * 0.5) / self.zoom + self.cam_x,
            (sy - h * 0.5) / self.zoom + self.cam_y,
        )
    }

    fn hit_test(&self, sx: f64, sy: f64, w: f64, h: f64) -> Option<usize> {
        let mut best: Option<(usize, f64)> = None;
        for (i, node) in self.data.nodes.iter().enumerate() {
            if !self.is_node_visible(i) {
                continue;
            }
            let Some(sn) = self.sim.nodes.get(i) else {
                continue;
            };
            let (nx, ny) = self.world_to_screen(sn.x, sn.y, w, h);
            let r = node_screen_radius(node, self.display.node_scale, self.zoom);
            let hit_r = (r + 4.5).max(9.0);
            let dx = sx - nx;
            let dy = sy - ny;
            let d2 = dx * dx + dy * dy;
            if d2 <= hit_r * hit_r {
                let better = match best {
                    None => true,
                    Some((_, best_d2)) => d2 < best_d2,
                };
                if better {
                    best = Some((i, d2));
                }
            }
        }
        best.map(|(i, _)| i)
    }

    fn is_node_visible(&self, idx: usize) -> bool {
        self.active.get(idx).copied().unwrap_or(false)
            && self.timelapse_visible.get(idx).copied().unwrap_or(true)
    }

    fn recompute_masks(&mut self) {
        let n = self.data.nodes.len();
        self.active.resize(n, false);
        let q_nonempty = !self.filter.query.trim().is_empty();

        for (i, node) in self.data.nodes.iter().enumerate() {
            let ok = match node.node_kind {
                NodeKind::Doc => {
                    let src_ok = self
                        .filter
                        .sources
                        .get(node.source.as_str())
                        .copied()
                        .unwrap_or(true);
                    let kind_ok = self
                        .filter
                        .kinds
                        .get(node.kind.as_str())
                        .copied()
                        .unwrap_or(true);
                    src_ok && kind_ok && (!q_nonempty || matches_query(node, &self.filter.query))
                }
                NodeKind::Unresolved => {
                    self.filter.show_unresolved
                        && (!q_nonempty || matches_query(node, &self.filter.query))
                }
                NodeKind::Project => {
                    self.filter.show_projects
                        && (!q_nonempty || matches_query(node, &self.filter.query))
                }
            };
            self.active[i] = ok;
        }

        let center_idx = self
            .local
            .center_id
            .as_deref()
            .and_then(|cid| self.data.index_of(cid));
        if let Some(cidx) = center_idx {
            let sub = self.data.local_subgraph(
                cidx,
                self.local.depth,
                self.local.incoming,
                self.local.outgoing,
                |e| self.edge_allowed(e),
            );
            for (i, slot) in self.active.iter_mut().enumerate() {
                if i == cidx {
                    *slot = true;
                } else if !sub.contains(&i) {
                    *slot = false;
                }
            }
        }

        if !self.filter.show_orphans {
            let mut deg = vec![0usize; n];
            for e in &self.data.edges {
                if !self.edge_allowed(e) {
                    continue;
                }
                if self.active[e.source] && self.active[e.target] {
                    deg[e.source] += 1;
                    deg[e.target] += 1;
                }
            }
            for i in 0..n {
                if Some(i) != center_idx && deg[i] == 0 {
                    self.active[i] = false;
                }
            }
        }

        self.recompute_timelapse_mask();
    }

    fn recompute_timelapse_mask(&mut self) {
        let n = self.data.nodes.len();
        self.timelapse_visible.resize(n, true);
        if let Some(cutoff) = self.timelapse_cutoff {
            for (i, node) in self.data.nodes.iter().enumerate() {
                if !self.active[i] {
                    self.timelapse_visible[i] = false;
                    continue;
                }
                self.timelapse_visible[i] = match node.node_kind {
                    NodeKind::Doc => node.updated <= 0.0 || node.updated <= cutoff,
                    NodeKind::Unresolved | NodeKind::Project => false,
                };
            }
            // 未解決・プロジェクトハブは表示対象ノードと繋がっていれば表示
            for e in &self.data.edges {
                if !self.edge_allowed(e) {
                    continue;
                }
                if self.active[e.source] && self.active[e.target] {
                    if self.timelapse_visible[e.source]
                        && self.data.nodes[e.target].node_kind != NodeKind::Doc
                    {
                        self.timelapse_visible[e.target] = true;
                    }
                    if self.timelapse_visible[e.target]
                        && self.data.nodes[e.source].node_kind != NodeKind::Doc
                    {
                        self.timelapse_visible[e.source] = true;
                    }
                }
            }
        } else {
            for i in 0..n {
                self.timelapse_visible[i] = self.active[i];
            }
        }

        self.visible_nodes_count = (0..n).filter(|&i| self.is_node_visible(i)).count();
        self.visible_edges_count = self
            .data
            .edges
            .iter()
            .filter(|e| {
                self.edge_allowed(e)
                    && self.is_node_visible(e.source)
                    && self.is_node_visible(e.target)
            })
            .count();

        if let Some(sel) = self.selected {
            if !self.is_node_visible(sel) {
                self.selected = None;
            }
        }
        if let Some(hov) = self.hovered {
            if !self.is_node_visible(hov) {
                self.hovered = None;
            }
        }
    }

    fn fit_target(&self, w: f64, h: f64) -> Option<AnimCamera> {
        let mut mask = vec![false; self.data.nodes.len()];
        for (i, m) in mask.iter_mut().enumerate() {
            *m = self.is_node_visible(i);
        }
        let (x0, y0, x1, y1) = self.sim.compute_bounds(&mask)?;
        let bw = (x1 - x0).max(80.0);
        let bh = (y1 - y0).max(80.0);
        let pad_w = (w - 110.0).max(160.0);
        let pad_h = (h - 110.0).max(160.0);
        let z = (pad_w / bw).min(pad_h / bh).clamp(0.14, 1.85);
        Some(AnimCamera {
            target_x: 0.5 * (x0 + x1),
            target_y: 0.5 * (y0 + y1),
            target_zoom: z,
        })
    }

    fn fit_instant(&mut self, w: f64, h: f64) {
        if let Some(cam) = self.fit_target(w, h) {
            self.cam_x = cam.target_x;
            self.cam_y = cam.target_y;
            self.zoom = cam.target_zoom;
            self.anim = None;
        }
    }
}

mod imp {
    use super::*;

    pub struct GraphCanvasPriv {
        pub state: RefCell<CanvasState>,
    }

    impl Default for GraphCanvasPriv {
        fn default() -> Self {
            Self {
                state: RefCell::new(CanvasState::default()),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GraphCanvasPriv {
        const NAME: &'static str = "RingoMemoryGraphCanvas";
        type Type = super::GraphCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GraphCanvasPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.set_can_focus(true);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.add_css_class("mm-graph-canvas");
        }
    }

    impl WidgetImpl for GraphCanvasPriv {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (280, 720, -1, -1),
                gtk::Orientation::Vertical => (220, 520, -1, -1),
                _ => (280, 720, -1, -1),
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

            {
                let mut st = self.state.borrow_mut();
                if st.needs_fit {
                    st.needs_fit = false;
                    st.fit_instant(w, h);
                }
            }

            let st = self.state.borrow();
            let dark = adw::StyleManager::default().is_dark();

            let focus_idx = st.hovered.or(st.selected);
            let local_center_idx = st
                .local
                .center_id
                .as_deref()
                .and_then(|cid| st.data.index_of(cid));

            let mut focus_adj: HashSet<usize> = HashSet::new();
            if let Some(fidx) = focus_idx {
                focus_adj.insert(fidx);
                for e in &st.data.edges {
                    if !st.edge_allowed(e)
                        || !st.is_node_visible(e.source)
                        || !st.is_node_visible(e.target)
                    {
                        continue;
                    }
                    if e.source == fidx {
                        focus_adj.insert(e.target);
                    } else if e.target == fidx {
                        focus_adj.insert(e.source);
                    }
                }
            }

            let rect = graphene::Rect::new(0.0, 0.0, wi as f32, hi as f32);
            {
                let cr = snapshot.append_cairo(&rect);

                // 1. 背景と微細なドットグリッド
                if dark {
                    cr.set_source_rgb(28.0 / 255.0, 29.0 / 255.0, 33.0 / 255.0);
                } else {
                    cr.set_source_rgb(1.0, 1.0, 1.0);
                }
                let _ = cr.paint();

                let grid_world = if st.zoom < 0.35 {
                    200.0
                } else if st.zoom < 0.75 {
                    100.0
                } else {
                    50.0
                };
                let grid_px = grid_world * st.zoom;
                if grid_px >= 18.0 {
                    let dot_alpha = ((grid_px - 18.0) / 28.0).clamp(0.0, 1.0)
                        * if dark { 0.10 } else { 0.08 };
                    if dark {
                        cr.set_source_rgba(1.0, 1.0, 1.0, dot_alpha);
                    } else {
                        cr.set_source_rgba(0.0, 0.0, 0.0, dot_alpha);
                    }
                    let (wx0, wy0) = st.screen_to_world(0.0, 0.0, w, h);
                    let (wx1, wy1) = st.screen_to_world(w, h, w, h);
                    let gx0 = (wx0 / grid_world).floor() as i64;
                    let gx1 = (wx1 / grid_world).ceil() as i64;
                    let gy0 = (wy0 / grid_world).floor() as i64;
                    let gy1 = (wy1 / grid_world).ceil() as i64;
                    if (gx1 - gx0) * (gy1 - gy0) < 4000 {
                        for gx in gx0..=gx1 {
                            for gy in gy0..=gy1 {
                                let (sx, sy) = st.world_to_screen(
                                    gx as f64 * grid_world,
                                    gy as f64 * grid_world,
                                    w,
                                    h,
                                );
                                cr.rectangle(sx - 0.7, sy - 0.7, 1.4, 1.4);
                            }
                        }
                        let _ = cr.fill();
                    }
                }

                // 2. エッジ描画
                let margin = 48.0;
                cr.set_line_cap(gtk::cairo::LineCap::Round);
                for e in &st.data.edges {
                    if !st.edge_allowed(e)
                        || !st.is_node_visible(e.source)
                        || !st.is_node_visible(e.target)
                    {
                        continue;
                    }
                    let (Some(sa), Some(sb)) =
                        (st.sim.nodes.get(e.source), st.sim.nodes.get(e.target))
                    else {
                        continue;
                    };
                    let (x0, y0) = st.world_to_screen(sa.x, sa.y, w, h);
                    let (x1, y1) = st.world_to_screen(sb.x, sb.y, w, h);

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
                        EdgeKind::Correction => 0.72,
                        EdgeKind::Related => 0.34,
                        EdgeKind::Project => 0.26,
                        _ => 0.48,
                    };
                    let alpha = if incident {
                        0.92
                    } else if dimmed {
                        base_alpha * 0.14
                    } else {
                        base_alpha
                    };

                    let lw = match e.kind {
                        EdgeKind::Correction => st.display.link_thickness * 1.35,
                        EdgeKind::Project => st.display.link_thickness * 0.75,
                        _ => st.display.link_thickness,
                    } * if incident { 1.45 } else { 1.0 };

                    match e.kind {
                        EdgeKind::Correction => {
                            if dark {
                                cr.set_source_rgba(1.0, 0.56, 0.16, alpha);
                            } else {
                                cr.set_source_rgba(0.84, 0.31, 0.05, alpha);
                            }
                            cr.set_dash(&[], 0.0);
                        }
                        EdgeKind::Related => {
                            if incident {
                                if dark {
                                    cr.set_source_rgba(0.55, 0.80, 1.0, alpha);
                                } else {
                                    cr.set_source_rgba(0.15, 0.45, 0.88, alpha);
                                }
                            } else if dark {
                                cr.set_source_rgba(0.75, 0.78, 0.88, alpha);
                            } else {
                                cr.set_source_rgba(0.28, 0.32, 0.42, alpha);
                            }
                            cr.set_dash(&[3.5, 4.5], 0.0);
                        }
                        _ => {
                            if incident {
                                let (ar, ag, ab) =
                                    source_rgb(&st.data.nodes[e.source].source, dark);
                                cr.set_source_rgba(ar, ag, ab, alpha);
                            } else if dark {
                                cr.set_source_rgba(0.72, 0.75, 0.82, alpha);
                            } else {
                                cr.set_source_rgba(0.32, 0.35, 0.42, alpha);
                            }
                            cr.set_dash(&[], 0.0);
                        }
                    }

                    cr.set_line_width(lw.max(0.4));
                    cr.move_to(x0, y0);
                    cr.line_to(x1, y1);
                    let _ = cr.stroke();
                    cr.set_dash(&[], 0.0);

                    let want_arrow = (st.display.show_arrows && e.kind != EdgeKind::Related)
                        || (e.kind == EdgeKind::Correction && incident);
                    if want_arrow && !dimmed {
                        let dx = x1 - x0;
                        let dy = y1 - y0;
                        let len = (dx * dx + dy * dy).sqrt();
                        let dst_r = node_screen_radius(
                            &st.data.nodes[e.target],
                            st.display.node_scale,
                            st.zoom,
                        );
                        if len > dst_r + 8.0 {
                            let ux = dx / len;
                            let uy = dy / len;
                            let tip_x = x1 - ux * (dst_r + 2.0);
                            let tip_y = y1 - uy * (dst_r + 2.0);
                            let arrow_len = (5.0 + lw * 2.2).clamp(5.0, 11.0);
                            let arrow_w = arrow_len * 0.52;
                            let bx = tip_x - ux * arrow_len;
                            let by = tip_y - uy * arrow_len;
                            cr.move_to(tip_x, tip_y);
                            cr.line_to(bx - uy * arrow_w, by + ux * arrow_w);
                            cr.line_to(bx + uy * arrow_w, by - ux * arrow_w);
                            cr.close_path();
                            let _ = cr.fill();
                        }
                    }
                }

                // 3. ノード描画
                for (i, node) in st.data.nodes.iter().enumerate() {
                    if !st.is_node_visible(i) {
                        continue;
                    }
                    let Some(sn) = st.sim.nodes.get(i) else {
                        continue;
                    };
                    let (nx, ny) = st.world_to_screen(sn.x, sn.y, w, h);
                    let r = node_screen_radius(node, st.display.node_scale, st.zoom);
                    if nx + r < -20.0 || nx - r > w + 20.0 || ny + r < -20.0 || ny - r > h + 20.0
                    {
                        continue;
                    }

                    let (cr_r, cr_g, cr_b) =
                        node_color(node, &st.display, dark, st.min_ts, st.max_ts);
                    let is_hovered = st.hovered == Some(i);
                    let is_selected = st.selected == Some(i);
                    let is_center = local_center_idx == Some(i);
                    let dimmed = focus_idx.is_some() && !focus_adj.contains(&i);
                    let alpha = if dimmed { 0.18 } else { 0.96 };

                    if is_hovered || is_selected || is_center {
                        cr.set_source_rgba(cr_r, cr_g, cr_b, 0.24);
                        cr.arc(nx, ny, r + 5.5, 0.0, TAU);
                        let _ = cr.fill();
                    }

                    match node.node_kind {
                        NodeKind::Doc => {
                            cr.set_source_rgba(cr_r, cr_g, cr_b, alpha);
                            cr.arc(nx, ny, r, 0.0, TAU);
                            let _ = cr.fill();

                            if is_selected || is_hovered || is_center {
                                if dark {
                                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
                                } else {
                                    cr.set_source_rgba(0.10, 0.12, 0.16, 0.85);
                                }
                                cr.set_line_width(if is_selected { 2.0 } else { 1.4 });
                                cr.arc(nx, ny, r + 1.5, 0.0, TAU);
                                let _ = cr.stroke();
                            } else if !dimmed {
                                if dark {
                                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
                                } else {
                                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
                                }
                                cr.set_line_width(0.8);
                                cr.arc(nx, ny, r, 0.0, TAU);
                                let _ = cr.stroke();
                            }
                        }
                        NodeKind::Unresolved => {
                            cr.set_source_rgba(cr_r, cr_g, cr_b, alpha * 0.22);
                            cr.arc(nx, ny, r, 0.0, TAU);
                            let _ = cr.fill();
                            cr.set_source_rgba(cr_r, cr_g, cr_b, alpha * 0.85);
                            cr.set_line_width(1.2);
                            cr.set_dash(&[2.4, 2.2], 0.0);
                            cr.arc(nx, ny, r, 0.0, TAU);
                            let _ = cr.stroke();
                            cr.set_dash(&[], 0.0);
                        }
                        NodeKind::Project => {
                            let d = r * 1.15;
                            cr.move_to(nx, ny - d);
                            cr.line_to(nx + d, ny);
                            cr.line_to(nx, ny + d);
                            cr.line_to(nx - d, ny);
                            cr.close_path();
                            cr.set_source_rgba(cr_r, cr_g, cr_b, alpha);
                            let _ = cr.fill_preserve();
                            if dark {
                                cr.set_source_rgba(1.0, 1.0, 1.0, alpha * 0.7);
                            } else {
                                cr.set_source_rgba(1.0, 1.0, 1.0, alpha * 0.9);
                            }
                            cr.set_line_width(1.1);
                            let _ = cr.stroke();
                        }
                    }
                }
            } // Cairo コンテキスト終了

            // 4. Pango ラベル描画（日本語・HiDPI 対応・重なり回避）
            if st.visible_nodes_count == 0 {
                let msg = if st.data.nodes.is_empty() {
                    "グラフに表示する記憶がありません"
                } else {
                    "フィルター条件に一致するノードがありません"
                };
                let mut empty_desc = pango::FontDescription::new();
                empty_desc.set_family("Geist, IBM Plex Sans JP, sans-serif");
                empty_desc.set_size(13 * pango::SCALE);
                let layout = obj.create_pango_layout(Some(msg));
                layout.set_font_description(Some(&empty_desc));
                let (_, logical) = layout.pixel_extents();
                let ex = (w - logical.width() as f64) * 0.5;
                let ey = (h - logical.height() as f64) * 0.5;
                let fg = if dark {
                    gdk::RGBA::new(0.85, 0.87, 0.92, 0.55)
                } else {
                    gdk::RGBA::new(0.10, 0.12, 0.16, 0.45)
                };
                snapshot.save();
                snapshot.translate(&graphene::Point::new(ex as f32, ey as f32));
                snapshot.append_layout(&layout, &fg);
                snapshot.restore();
                return;
            }

            let global_label_alpha =
                ((st.zoom - st.display.text_fade_threshold) / 0.45).clamp(0.0, 1.0);

            let mut candidates: Vec<(usize, u8, usize)> = Vec::new();
            for (i, node) in st.data.nodes.iter().enumerate() {
                if !st.is_node_visible(i) {
                    continue;
                }
                let prio = if st.hovered == Some(i) {
                    4
                } else if st.selected == Some(i) {
                    3
                } else if local_center_idx == Some(i) {
                    3
                } else if focus_idx.is_some() && focus_adj.contains(&i) {
                    2
                } else if global_label_alpha > 0.04 {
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
            font_desc.set_family("Geist, IBM Plex Sans JP, sans-serif");
            let font_pt = (10.5 * st.zoom.powf(0.15)).clamp(9.5, 13.0);
            font_desc.set_size((font_pt * pango::SCALE as f64) as i32);

            let mut placed_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
            let mut labels_drawn = 0usize;

            for (i, prio, _) in candidates {
                if prio == 1 && labels_drawn >= 110 {
                    break;
                }
                let node = &st.data.nodes[i];
                let Some(sn) = st.sim.nodes.get(i) else {
                    continue;
                };
                let (nx, ny) = st.world_to_screen(sn.x, sn.y, w, h);
                let r = node_screen_radius(node, st.display.node_scale, st.zoom);
                if nx < -80.0 || nx > w + 80.0 || ny < -40.0 || ny > h + 40.0 {
                    continue;
                }

                let layout = obj.create_pango_layout(Some(&node.title));
                layout.set_font_description(Some(&font_desc));
                layout.set_width(180 * pango::SCALE);
                layout.set_ellipsize(pango::EllipsizeMode::End);
                let (_, logical) = layout.pixel_extents();
                let lw = logical.width() as f64;
                let lh = logical.height() as f64;
                let lx = nx - lw * 0.5;
                let ly = ny + r + 4.0;

                if prio < 3 {
                    let bx0 = lx - 4.0;
                    let by0 = ly - 2.0;
                    let bx1 = lx + lw + 4.0;
                    let by1 = ly + lh + 2.0;
                    let overlaps = placed_boxes
                        .iter()
                        .any(|&(px0, py0, px1, py1)| bx0 < px1 && bx1 > px0 && by0 < py1 && by1 > py0);
                    if overlaps {
                        continue;
                    }
                    placed_boxes.push((bx0, by0, bx1, by1));
                } else {
                    placed_boxes.push((lx - 4.0, ly - 2.0, lx + lw + 4.0, ly + lh + 2.0));
                }

                let alpha = if prio >= 3 {
                    1.0
                } else if prio == 2 {
                    0.94
                } else {
                    global_label_alpha * if focus_idx.is_some() { 0.25 } else { 0.88 }
                };

                if prio >= 3 {
                    let pill = graphene::Rect::new(
                        (lx - 6.0) as f32,
                        (ly - 2.0) as f32,
                        (lw + 12.0) as f32,
                        (lh + 4.0) as f32,
                    );
                    let rr = gsk::RoundedRect::from_rect(pill, 6.0);
                    let bg = if dark {
                        gdk::RGBA::new(0.14, 0.15, 0.18, 0.86)
                    } else {
                        gdk::RGBA::new(0.97, 0.97, 0.99, 0.90)
                    };
                    let border = if dark {
                        gdk::RGBA::new(1.0, 1.0, 1.0, 0.14)
                    } else {
                        gdk::RGBA::new(0.0, 0.0, 0.0, 0.10)
                    };
                    snapshot.push_rounded_clip(&rr);
                    snapshot.append_color(&bg, &pill);
                    snapshot.pop();
                    snapshot.append_border(&rr, &[1.0; 4], &[border; 4]);
                }

                let fg = if dark {
                    gdk::RGBA::new(0.95, 0.96, 0.99, alpha as f32)
                } else {
                    gdk::RGBA::new(0.08, 0.09, 0.12, alpha as f32)
                };
                snapshot.save();
                snapshot.translate(&graphene::Point::new(lx as f32, ly as f32));
                snapshot.append_layout(&layout, &fg);
                snapshot.restore();
                labels_drawn += 1;
            }
        }
    }
}

glib::wrapper! {
    pub struct GraphCanvas(ObjectSubclass<imp::GraphCanvasPriv>)
        @extends gtk::Widget;
}

impl GraphCanvas {
    pub fn new() -> Self {
        let canvas: Self = glib::Object::new();
        canvas.setup_controllers();
        canvas
    }

    fn setup_controllers(&self) {
        // ダーク/ライト切替で即座に再描画
        let dark_id = {
            let weak = self.downgrade();
            adw::StyleManager::default().connect_dark_notify(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.queue_draw();
                }
            })
        };
        let dark_cell = Cell::new(Some(dark_id));
        self.connect_destroy(move |_| {
            if let Some(id) = dark_cell.take() {
                adw::StyleManager::default().disconnect(id);
            }
        });

        // マップされたとき未収束ならティックを再開
        self.connect_map(|w| {
            let need = {
                let st = w.imp().state.borrow();
                st.sim_running || st.anim.is_some() || st.timelapse_playing
            };
            if need {
                w.ensure_tick();
            }
        });

        // ホバー移動
        let motion = gtk::EventControllerMotion::new();
        {
            let weak = self.downgrade();
            motion.connect_motion(move |_, sx, sy| {
                let Some(w) = weak.upgrade() else { return };
                let width = w.width() as f64;
                let height = w.height() as f64;
                let mut changed = false;
                let is_dragging;
                let hit_is_some;
                {
                    let mut st = w.imp().state.borrow_mut();
                    is_dragging = st.dragging_node.is_some() || st.panning;
                    if !is_dragging {
                        let hit = st.hit_test(sx, sy, width, height);
                        if hit != st.hovered {
                            st.hovered = hit;
                            changed = true;
                        }
                        hit_is_some = hit.is_some();
                    } else {
                        hit_is_some = st.dragging_node.is_some();
                    }
                }
                if is_dragging {
                    w.set_cursor_from_name(Some("grabbing"));
                } else if hit_is_some {
                    w.set_cursor_from_name(Some("pointer"));
                } else {
                    w.set_cursor_from_name(Some("default"));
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
                let changed = w.imp().state.borrow_mut().hovered.take().is_some();
                w.set_cursor_from_name(Some("default"));
                if changed {
                    w.queue_draw();
                }
            });
        }
        self.add_controller(motion);

        // ドラッグ（ノード移動 / パン）＋ クリック選択
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        {
            let weak = self.downgrade();
            drag.connect_drag_begin(move |_, sx, sy| {
                let Some(w) = weak.upgrade() else { return };
                w.grab_focus();
                let width = w.width() as f64;
                let height = w.height() as f64;
                let mut need_tick = false;
                {
                    let mut st = w.imp().state.borrow_mut();
                    st.anim = None;
                    st.drag_start_x = sx;
                    st.drag_start_y = sy;
                    st.drag_moved = false;
                    if let Some(hit) = st.hit_test(sx, sy, width, height) {
                        let (wx, wy) = st.screen_to_world(sx, sy, width, height);
                        st.dragging_node = Some(hit);
                        st.panning = false;
                        st.sim.pin_node(hit, wx, wy);
                        st.sim.reheat(0.45);
                        st.sim_running = true;
                        need_tick = true;
                    } else {
                        st.dragging_node = None;
                        st.panning = true;
                        st.pan_start_cam_x = st.cam_x;
                        st.pan_start_cam_y = st.cam_y;
                    }
                }
                w.set_cursor_from_name(Some("grabbing"));
                if need_tick {
                    w.ensure_tick();
                }
                w.queue_draw();
            });
        }
        {
            let weak = self.downgrade();
            drag.connect_drag_update(move |_, off_x, off_y| {
                let Some(w) = weak.upgrade() else { return };
                let width = w.width() as f64;
                let height = w.height() as f64;
                let mut need_tick = false;
                {
                    let mut st = w.imp().state.borrow_mut();
                    if off_x.hypot(off_y) >= 4.0 {
                        st.drag_moved = true;
                    }
                    if st.dragging_node.is_some() {
                        let (wx, wy) = st.screen_to_world(
                            st.drag_start_x + off_x,
                            st.drag_start_y + off_y,
                            width,
                            height,
                        );
                        st.sim.move_pinned(wx, wy);
                        st.sim.reheat(0.35);
                        st.sim_running = true;
                        need_tick = true;
                    } else if st.panning {
                        st.cam_x = st.pan_start_cam_x - off_x / st.zoom;
                        st.cam_y = st.pan_start_cam_y - off_y / st.zoom;
                    }
                }
                if need_tick {
                    w.ensure_tick();
                }
                w.queue_draw();
            });
        }
        {
            let weak = self.downgrade();
            drag.connect_drag_end(move |_, off_x, off_y| {
                let Some(w) = weak.upgrade() else { return };
                let width = w.width() as f64;
                let height = w.height() as f64;
                let mut select_cb_arg: Option<(Rc<dyn Fn(Option<String>)>, Option<String>)> = None;
                let mut state_cb: Option<Rc<dyn Fn()>> = None;
                let was_click = off_x.hypot(off_y) < 4.0;
                {
                    let mut st = w.imp().state.borrow_mut();
                    let sx = st.drag_start_x;
                    let sy = st.drag_start_y;
                    let moved = st.drag_moved || !was_click;
                    st.dragging_node = None;
                    st.panning = false;
                    st.sim.unpin();
                    if !moved {
                        let hit = st.hit_test(sx, sy, width, height);
                        st.selected = hit;
                        let sel_id = hit.map(|i| st.data.nodes[i].id.clone());
                        if let Some(ref cb) = st.on_select {
                            select_cb_arg = Some((Rc::clone(cb), sel_id));
                        }
                        if let Some(ref cb) = st.on_state_change {
                            state_cb = Some(Rc::clone(cb));
                        }
                    }
                }
                w.set_cursor_from_name(Some("default"));
                w.queue_draw();
                if let Some((cb, arg)) = select_cb_arg {
                    cb(arg);
                }
                if let Some(cb) = state_cb {
                    cb();
                }
            });
        }
        self.add_controller(drag);

        // ダブルクリックで元画面を開く
        let click = gtk::GestureClick::new();
        click.set_button(1);
        {
            let weak = self.downgrade();
            click.connect_pressed(move |_, n_press, sx, sy| {
                let Some(w) = weak.upgrade() else { return };
                if n_press != 2 {
                    return;
                }
                let width = w.width() as f64;
                let height = w.height() as f64;
                let activate_pair: Option<(Rc<dyn Fn(String)>, String)> = {
                    let mut st = w.imp().state.borrow_mut();
                    let hit = st.hit_test(sx, sy, width, height);
                    if let Some(idx) = hit {
                        st.selected = Some(idx);
                        let id = st.data.nodes[idx].id.clone();
                        st.on_activate.as_ref().map(|cb| (Rc::clone(cb), id))
                    } else {
                        None
                    }
                };
                w.queue_draw();
                if let Some((cb, id)) = activate_pair {
                    cb(id);
                }
            });
        }
        self.add_controller(click);

        // ホイールズーム（カーソル中心）
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        {
            let weak = self.downgrade();
            scroll.connect_scroll(move |ctrl, _dx, dy| {
                let Some(w) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let width = w.width() as f64;
                let height = w.height() as f64;
                let (cx, cy) = ctrl
                    .current_event()
                    .and_then(|ev| ev.position())
                    .unwrap_or((width * 0.5, height * 0.5));
                {
                    let mut st = w.imp().state.borrow_mut();
                    st.anim = None;
                    let (wx_before, wy_before) = st.screen_to_world(cx, cy, width, height);
                    let factor = 1.14_f64.powf(-dy.clamp(-3.0, 3.0));
                    st.zoom = (st.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                    st.cam_x = wx_before - (cx - width * 0.5) / st.zoom;
                    st.cam_y = wy_before - (cy - height * 0.5) / st.zoom;
                }
                w.queue_draw();
                glib::Propagation::Stop
            });
        }
        self.add_controller(scroll);

        // タッチパッドピンチズーム
        let pinch = gtk::GestureZoom::new();
        {
            let weak = self.downgrade();
            pinch.connect_begin(move |_, _| {
                let Some(w) = weak.upgrade() else { return };
                let mut st = w.imp().state.borrow_mut();
                st.anim = None;
                st.pinch_start_zoom = st.zoom;
            });
        }
        {
            let weak = self.downgrade();
            pinch.connect_scale_changed(move |g, scale| {
                let Some(w) = weak.upgrade() else { return };
                let width = w.width() as f64;
                let height = w.height() as f64;
                let (cx, cy) = g
                    .bounding_box_center()
                    .unwrap_or((width * 0.5, height * 0.5));
                {
                    let mut st = w.imp().state.borrow_mut();
                    let (wx_before, wy_before) = st.screen_to_world(cx, cy, width, height);
                    st.zoom = (st.pinch_start_zoom * scale).clamp(MIN_ZOOM, MAX_ZOOM);
                    st.cam_x = wx_before - (cx - width * 0.5) / st.zoom;
                    st.cam_y = wy_before - (cy - height * 0.5) / st.zoom;
                }
                w.queue_draw();
            });
        }
        self.add_controller(pinch);

        // キーボード操作 (+, -, 0, Esc, Space)
        let keys = gtk::EventControllerKey::new();
        {
            let weak = self.downgrade();
            keys.connect_key_pressed(move |_, key, _, _| {
                let Some(w) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                match key {
                    gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => {
                        w.zoom_by(1.25);
                        glib::Propagation::Stop
                    }
                    gdk::Key::minus | gdk::Key::KP_Subtract => {
                        w.zoom_by(0.8);
                        glib::Propagation::Stop
                    }
                    gdk::Key::_0 | gdk::Key::KP_0 => {
                        w.fit_to_screen();
                        glib::Propagation::Stop
                    }
                    gdk::Key::Escape => {
                        w.handle_escape();
                        glib::Propagation::Stop
                    }
                    gdk::Key::space => {
                        w.toggle_timelapse();
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }
        self.add_controller(keys);
    }

    fn ensure_tick(&self) {
        {
            let mut st = self.imp().state.borrow_mut();
            if st.tick_active {
                return;
            }
            st.tick_active = true;
        }
        self.add_tick_callback(|w, _| {
            let mut notify_cb: Option<Rc<dyn Fn()>> = None;
            let keep_going = {
                let mut st = w.imp().state.borrow_mut();
                if !w.is_mapped() {
                    st.tick_active = false;
                    return glib::ControlFlow::Break;
                }

                if st.sim_running {
                    let data_edges = std::mem::take(&mut st.data.edges);
                    let active = st.active.clone();
                    let forces = st.forces.clone();
                    let show_rel = st.filter.show_related;
                    let show_proj = st.filter.show_projects;
                    let show_exp = st.filter.show_explicit;
                    let edge_ok = |e: &GraphEdge| match e.kind {
                        EdgeKind::Related => show_rel,
                        EdgeKind::Project => show_proj,
                        _ => show_exp,
                    };
                    let steps = if st.sim.nodes.len() < 300 && st.sim.alpha > 0.6 {
                        2
                    } else {
                        1
                    };
                    let mut still = true;
                    for _ in 0..steps {
                        still = st.sim.step(&active, &data_edges, edge_ok, &forces);
                        if !still {
                            break;
                        }
                    }
                    st.data.edges = data_edges;
                    st.sim_running = still;
                }

                if let Some(anim) = st.anim {
                    let dx = anim.target_x - st.cam_x;
                    let dy = anim.target_y - st.cam_y;
                    let dz = anim.target_zoom - st.zoom;
                    if dx.abs() < 0.4 && dy.abs() < 0.4 && dz.abs() < 0.002 {
                        st.cam_x = anim.target_x;
                        st.cam_y = anim.target_y;
                        st.zoom = anim.target_zoom;
                        st.anim = None;
                    } else {
                        st.cam_x += dx * 0.22;
                        st.cam_y += dy * 0.22;
                        st.zoom += dz * 0.22;
                    }
                }

                if st.timelapse_playing {
                    if st.max_ts > st.min_ts {
                        let span = st.max_ts - st.min_ts;
                        let step_dt = span / (14.0 * 60.0);
                        let cur = st.timelapse_cutoff.unwrap_or(st.min_ts) + step_dt;
                        if cur >= st.max_ts {
                            st.timelapse_cutoff = None;
                            st.timelapse_playing = false;
                        } else {
                            st.timelapse_cutoff = Some(cur);
                        }
                        st.recompute_timelapse_mask();
                        notify_cb = st.on_state_change.clone();
                    } else {
                        st.timelapse_playing = false;
                        st.timelapse_cutoff = None;
                    }
                }

                let active = st.sim_running || st.anim.is_some() || st.timelapse_playing;
                if !active {
                    st.tick_active = false;
                }
                active
            };

            w.queue_draw();
            if let Some(cb) = notify_cb {
                cb();
            }
            if keep_going {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }

    pub fn set_callbacks(
        &self,
        on_select: Rc<dyn Fn(Option<String>)>,
        on_activate: Rc<dyn Fn(String)>,
        on_state_change: Rc<dyn Fn()>,
    ) {
        let mut st = self.imp().state.borrow_mut();
        st.on_select = Some(on_select);
        st.on_activate = Some(on_activate);
        st.on_state_change = Some(on_state_change);
    }

    pub fn set_graph(&self, data: GraphData, preserve_selection_id: Option<&str>) {
        let (state_cb, sel_cb, sel_id) = {
            let mut st = self.imp().state.borrow_mut();
            let mut min_ts = f64::INFINITY;
            let mut max_ts = f64::NEG_INFINITY;
            for n in &data.nodes {
                if n.node_kind == NodeKind::Doc && n.updated > 0.0 {
                    min_ts = min_ts.min(n.updated);
                    max_ts = max_ts.max(n.updated);
                }
            }
            st.min_ts = if min_ts.is_finite() { min_ts } else { 0.0 };
            st.max_ts = if max_ts.is_finite() { max_ts } else { 0.0 };
            st.sim = GraphSim::new(&data);
            st.data = data;
            st.hovered = None;
            st.timelapse_playing = false;
            st.timelapse_cutoff = None;
            st.selected = preserve_selection_id.and_then(|id| st.data.index_of(id));
            st.recompute_masks();

            // ロード直後に 45 ステップ同期ウォームアップ
            let edges = std::mem::take(&mut st.data.edges);
            let active = st.active.clone();
            let forces = st.forces.clone();
            let show_rel = st.filter.show_related;
            let show_proj = st.filter.show_projects;
            let show_exp = st.filter.show_explicit;
            st.sim.prewarm(
                &active,
                &edges,
                |e| match e.kind {
                    EdgeKind::Related => show_rel,
                    EdgeKind::Project => show_proj,
                    _ => show_exp,
                },
                &forces,
                45,
            );
            st.data.edges = edges;
            st.sim_running = true;
            st.needs_fit = true;

            let sel_id = st.selected.map(|i| st.data.nodes[i].id.clone());
            (st.on_state_change.clone(), st.on_select.clone(), sel_id)
        };
        if self.width() > 0 && self.height() > 0 {
            let mut st = self.imp().state.borrow_mut();
            let w = self.width() as f64;
            let h = self.height() as f64;
            st.needs_fit = false;
            st.fit_instant(w, h);
        }
        self.ensure_tick();
        self.queue_draw();
        if let Some(cb) = sel_cb {
            cb(sel_id);
        }
        if let Some(cb) = state_cb {
            cb();
        }
    }

    pub fn update_filter(&self, mutate: impl FnOnce(&mut GraphFilterState)) {
        let (sel_cb, sel_id, state_cb) = {
            let mut st = self.imp().state.borrow_mut();
            let prev_sel = st.selected;
            mutate(&mut st.filter);
            st.recompute_masks();
            st.sim.reheat(0.5);
            st.sim_running = true;
            let sel_cb = if st.selected != prev_sel {
                st.on_select.clone()
            } else {
                None
            };
            let sel_id = st.selected.map(|i| st.data.nodes[i].id.clone());
            (sel_cb, sel_id, st.on_state_change.clone())
        };
        self.ensure_tick();
        self.queue_draw();
        if let Some(cb) = sel_cb {
            cb(sel_id);
        }
        if let Some(cb) = state_cb {
            cb();
        }
    }

    pub fn update_display(&self, mutate: impl FnOnce(&mut GraphDisplayState)) {
        let state_cb = {
            let mut st = self.imp().state.borrow_mut();
            mutate(&mut st.display);
            st.on_state_change.clone()
        };
        self.queue_draw();
        if let Some(cb) = state_cb {
            cb();
        }
    }

    pub fn update_forces(&self, mutate: impl FnOnce(&mut ForceParams)) {
        {
            let mut st = self.imp().state.borrow_mut();
            mutate(&mut st.forces);
            st.sim.reheat(0.75);
            st.sim_running = true;
        }
        self.ensure_tick();
        self.queue_draw();
    }

    pub fn reheat_layout(&self) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.sim.reheat(1.0);
            st.sim_running = true;
        }
        self.ensure_tick();
        self.queue_draw();
    }

    pub fn set_local_graph(&self, center_id: Option<String>, depth: Option<usize>) {
        let (sel_cb, sel_id, state_cb) = {
            let mut st = self.imp().state.borrow_mut();
            st.local.center_id = center_id.clone();
            if let Some(d) = depth {
                st.local.depth = d.clamp(1, 4);
            }
            st.recompute_masks();
            if let Some(cid) = center_id.as_deref() {
                if let Some(cidx) = st.data.index_of(cid) {
                    st.selected = Some(cidx);
                }
            }
            // ローカル時は見やすくするために即時ウォームアップ & フィット
            let edges = std::mem::take(&mut st.data.edges);
            let active = st.active.clone();
            let forces = st.forces.clone();
            let show_rel = st.filter.show_related;
            let show_proj = st.filter.show_projects;
            let show_exp = st.filter.show_explicit;
            st.sim.reheat(0.85);
            st.sim.prewarm(
                &active,
                &edges,
                |e| match e.kind {
                    EdgeKind::Related => show_rel,
                    EdgeKind::Project => show_proj,
                    _ => show_exp,
                },
                &forces,
                30,
            );
            st.data.edges = edges;
            st.sim_running = true;
            let w = self.width() as f64;
            let h = self.height() as f64;
            if w > 10.0 && h > 10.0 {
                let target = st.fit_target(w, h);
                st.anim = target;
            } else {
                st.needs_fit = true;
            }
            let sel_id = st.selected.map(|i| st.data.nodes[i].id.clone());
            (st.on_select.clone(), sel_id, st.on_state_change.clone())
        };
        self.ensure_tick();
        self.queue_draw();
        if let Some(cb) = sel_cb {
            cb(sel_id);
        }
        if let Some(cb) = state_cb {
            cb();
        }
    }

    pub fn update_local_options(&self, mutate: impl FnOnce(&mut LocalGraphState)) {
        let (sel_cb, sel_id, state_cb) = {
            let mut st = self.imp().state.borrow_mut();
            mutate(&mut st.local);
            st.local.depth = st.local.depth.clamp(1, 4);
            st.recompute_masks();
            st.sim.reheat(0.55);
            st.sim_running = true;
            let w = self.width() as f64;
            let h = self.height() as f64;
            if w > 10.0 && h > 10.0 {
                st.anim = st.fit_target(w, h);
            }
            let sel_id = st.selected.map(|i| st.data.nodes[i].id.clone());
            (st.on_select.clone(), sel_id, st.on_state_change.clone())
        };
        self.ensure_tick();
        self.queue_draw();
        if let Some(cb) = sel_cb {
            cb(sel_id);
        }
        if let Some(cb) = state_cb {
            cb();
        }
    }

    pub fn select_and_focus_node(&self, doc_id: &str) {
        let (sel_cb, sel_id, state_cb) = {
            let mut st = self.imp().state.borrow_mut();
            let Some(idx) = st.data.index_of(doc_id) else {
                return;
            };
            if !st.is_node_visible(idx) {
                return;
            }
            st.needs_fit = false;
            st.selected = Some(idx);
            if let Some(sn) = st.sim.nodes.get(idx) {
                let target_zoom = st.zoom.max(0.85);
                st.anim = Some(AnimCamera {
                    target_x: sn.x,
                    target_y: sn.y,
                    target_zoom,
                });
            }
            (
                st.on_select.clone(),
                Some(doc_id.to_string()),
                st.on_state_change.clone(),
            )
        };
        self.ensure_tick();
        self.queue_draw();
        if let Some(cb) = sel_cb {
            cb(sel_id);
        }
        if let Some(cb) = state_cb {
            cb();
        }
    }

    pub fn zoom_by(&self, factor: f64) {
        {
            let mut st = self.imp().state.borrow_mut();
            let target_zoom = (st.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
            st.anim = Some(AnimCamera {
                target_x: st.cam_x,
                target_y: st.cam_y,
                target_zoom,
            });
        }
        self.ensure_tick();
        self.queue_draw();
    }

    pub fn fit_to_screen(&self) {
        let w = self.width() as f64;
        let h = self.height() as f64;
        if w <= 10.0 || h <= 10.0 {
            self.imp().state.borrow_mut().needs_fit = true;
            return;
        }
        {
            let mut st = self.imp().state.borrow_mut();
            st.anim = st.fit_target(w, h);
        }
        self.ensure_tick();
        self.queue_draw();
    }

    pub fn toggle_timelapse(&self) {
        let state_cb = {
            let mut st = self.imp().state.borrow_mut();
            if st.timelapse_playing {
                st.timelapse_playing = false;
                st.timelapse_cutoff = None;
                st.recompute_timelapse_mask();
            } else if st.max_ts > st.min_ts {
                st.timelapse_playing = true;
                st.timelapse_cutoff = Some(st.min_ts);
                st.recompute_timelapse_mask();
            }
            st.on_state_change.clone()
        };
        self.ensure_tick();
        self.queue_draw();
        if let Some(cb) = state_cb {
            cb();
        }
    }

    pub fn handle_escape(&self) {
        let (has_sel, is_local) = {
            let st = self.imp().state.borrow();
            (st.selected.is_some(), st.local.center_id.is_some())
        };
        if has_sel {
            let (sel_cb, state_cb) = {
                let mut st = self.imp().state.borrow_mut();
                st.selected = None;
                (st.on_select.clone(), st.on_state_change.clone())
            };
            self.queue_draw();
            if let Some(cb) = sel_cb {
                cb(None);
            }
            if let Some(cb) = state_cb {
                cb();
            }
        } else if is_local {
            self.set_local_graph(None, None);
        }
    }

    pub fn build_options(&self) -> GraphBuildOptions {
        let st = self.imp().state.borrow();
        GraphBuildOptions {
            include_explicit: true,
            include_related: true,
            include_unresolved: st.filter.show_unresolved,
            include_projects: st.filter.show_projects,
            ..Default::default()
        }
    }

    pub fn snapshot_summary(&self) -> (usize, usize, Option<f64>, bool, LocalGraphState, Option<GraphNode>, ColorMode, Vec<ColorGroup>) {
        let st = self.imp().state.borrow();
        let sel_node = st.selected.and_then(|i| st.data.nodes.get(i).cloned());
        (
            st.visible_nodes_count,
            st.visible_edges_count,
            st.timelapse_cutoff,
            st.timelapse_playing,
            st.local.clone(),
            sel_node,
            st.display.color_mode,
            st.display.color_groups.clone(),
        )
    }

    pub fn selected_neighbors(
        &self,
        doc_id: &str,
    ) -> Option<(
        GraphNode,
        Vec<(GraphNode, EdgeKind, f32)>,
        Vec<(GraphNode, EdgeKind, f32)>,
    )> {
        let st = self.imp().state.borrow();
        let idx = st.data.index_of(doc_id)?;
        let node = st.data.nodes[idx].clone();
        let (out_raw, in_raw) = st.data.neighbors(idx);
        let outgoing = out_raw
            .into_iter()
            .filter_map(|(i, k, w)| st.data.nodes.get(i).map(|n| (n.clone(), k, w)))
            .collect();
        let incoming = in_raw
            .into_iter()
            .filter_map(|(i, k, w)| st.data.nodes.get(i).map(|n| (n.clone(), k, w)))
            .collect();
        Some((node, outgoing, incoming))
    }

    pub fn node_title(&self, doc_id: &str) -> Option<String> {
        let st = self.imp().state.borrow();
        let idx = st.data.index_of(doc_id)?;
        Some(st.data.nodes[idx].title.clone())
    }
}

pub struct GraphWidgets {
    pub canvas: GraphCanvas,
    pub dirty: Cell<bool>,
    pub loaded: Cell<bool>,
    pub filter_entry: gtk::SearchEntry,
    pub settings_toggle: gtk::ToggleButton,
    pub settings_revealer: gtk::Revealer,
    pub local_banner: gtk::Box,
    pub local_title: gtk::Label,
    pub local_depth_lbl: gtk::Label,
    pub local_in_btn: gtk::ToggleButton,
    pub local_out_btn: gtk::ToggleButton,
    pub local_exit_btn: gtk::Button,
    pub stats_label: gtk::Label,
    pub legend_box: gtk::Box,
    pub timelapse_btn: gtk::Button,
    pub hud_timelapse_btn: gtk::Button,
    pub inspector_toggle: gtk::ToggleButton,
    pub inspector_revealer: gtk::Revealer,
    pub insp_title: gtk::Label,
    pub insp_badges: gtk::Box,
    pub insp_meta: gtk::Label,
    pub insp_local_btn: gtk::ToggleButton,
    pub insp_open_btn: gtk::Button,
    pub insp_correct_btn: gtk::Button,
    pub insp_links_box: gtk::Box,
    pub insp_preview_tv: gtk::TextView,
    pub selected_id: RefCell<Option<String>>,
    pub syncing_ui: Cell<bool>,
}

const GROUP_PRESETS: &[(&str, &str, &str)] = &[
    ("ピンク", "#ff375f", "swatch-pink"),
    ("オレンジ", "#ff9500", "swatch-orange"),
    ("イエロー", "#ffcc00", "swatch-yellow"),
    ("グリーン", "#34c759", "swatch-green"),
    ("ブルー", "#007aff", "swatch-blue"),
    ("パープル", "#af52de", "swatch-purple"),
];

pub fn build_graph_page(
    on_rebuild_graph: Rc<dyn Fn(GraphBuildOptions) -> GraphData>,
    on_fetch_doc: Rc<dyn Fn(&str) -> Option<DocDetail>>,
    on_open_native: Rc<dyn Fn(&str)>,
    on_create_correction: Rc<dyn Fn(&str)>,
) -> (gtk::Widget, Rc<GraphWidgets>) {
    let root = make_box(false, 0, "mm-graph-page");
    root.set_hexpand(true);
    root.set_vexpand(true);

    let overlay = gtk::Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);

    let canvas = GraphCanvas::new();
    overlay.set_child(Some(&canvas));

    // 1. 左上: ローカルグラフバナー
    let local_banner = make_box(false, 6, "mm-graph-hud mm-graph-local-banner");
    local_banner.set_halign(gtk::Align::Start);
    local_banner.set_valign(gtk::Align::Start);
    local_banner.set_margin_start(12);
    local_banner.set_margin_top(12);
    local_banner.set_visible(false);

    let local_title = make_label("ローカルグラフ", "mm-graph-local-title", false, false, true);
    local_title.set_max_width_chars(24);
    local_banner.append(&local_title);

    local_banner.append(&make_label("深さ", "mm-muted", false, false, false));
    let depth_minus = gtk::Button::with_label("-");
    depth_minus.add_css_class("mm-action");
    depth_minus.add_css_class("mm-graph-mini-btn");
    local_banner.append(&depth_minus);
    let local_depth_lbl = make_label("2", "mm-mono", false, false, false);
    local_banner.append(&local_depth_lbl);
    let depth_plus = gtk::Button::with_label("+");
    depth_plus.add_css_class("mm-action");
    depth_plus.add_css_class("mm-graph-mini-btn");
    local_banner.append(&depth_plus);

    let local_in_btn = gtk::ToggleButton::with_label("被");
    local_in_btn.set_active(true);
    local_in_btn.set_tooltip_text(Some("被リンク（バックリンク）を含める"));
    local_in_btn.add_css_class("mm-action");
    local_in_btn.add_css_class("mm-graph-mini-btn");
    local_banner.append(&local_in_btn);

    let local_out_btn = gtk::ToggleButton::with_label("発");
    local_out_btn.set_active(true);
    local_out_btn.set_tooltip_text(Some("発リンク（アウトリンク）を含める"));
    local_out_btn.add_css_class("mm-action");
    local_out_btn.add_css_class("mm-graph-mini-btn");
    local_banner.append(&local_out_btn);

    let local_exit_btn = gtk::Button::with_label("全体へ戻る");
    local_exit_btn.add_css_class("mm-action");
    local_banner.append(&local_exit_btn);
    overlay.add_overlay(&local_banner);

    // 2. 右上: 設定パネル＆詳細インスペクタートグル
    let top_right = make_box(true, 8, "");
    top_right.set_halign(gtk::Align::End);
    top_right.set_valign(gtk::Align::Start);
    top_right.set_margin_end(12);
    top_right.set_margin_top(12);

    let top_btns = make_box(false, 6, "");
    top_btns.set_halign(gtk::Align::End);

    let settings_toggle = gtk::ToggleButton::new();
    let st_box = make_box(false, 6, "");
    st_box.append(&gtk::Image::from_icon_name("preferences-system-symbolic"));
    st_box.append(&make_label("グラフ設定", "", false, false, false));
    settings_toggle.set_child(Some(&st_box));
    settings_toggle.add_css_class("mm-action");
    settings_toggle.add_css_class("mm-graph-hud-btn");
    top_btns.append(&settings_toggle);

    let inspector_toggle = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-right-symbolic")
        .tooltip_text("詳細＆バックリンクパネルを切り替え")
        .build();
    inspector_toggle.add_css_class("mm-action");
    inspector_toggle.add_css_class("mm-graph-hud-btn");
    top_btns.append(&inspector_toggle);
    top_right.append(&top_btns);

    let settings_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(150)
        .reveal_child(false)
        .halign(gtk::Align::End)
        .build();

    let panel_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(520)
        .propagate_natural_height(true)
        .build();
    panel_scroll.add_css_class("mm-graph-panel");
    panel_scroll.set_size_request(292, -1);

    let panel_box = make_box(true, 10, "mm-graph-panel-inner");

    // -- Expander 1: フィルター --
    let exp_filter = gtk::Expander::builder()
        .label("フィルター")
        .expanded(true)
        .build();
    exp_filter.add_css_class("mm-graph-expander");
    let f_box = make_box(true, 8, "");

    let filter_entry = gtk::SearchEntry::new();
    filter_entry.set_placeholder_text(Some("検索 (source:claude -session)…"));
    filter_entry.add_css_class("mm-search-entry");
    f_box.append(&filter_entry);

    f_box.append(&make_label("ソース", "mm-field-label", false, false, false));
    let mut source_checks: Vec<(&'static str, gtk::CheckButton)> = Vec::new();
    let src_grid = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(2)
        .min_children_per_line(2)
        .column_spacing(6)
        .row_spacing(4)
        .build();
    for &src in &SOURCE_ORDER {
        let chk = gtk::CheckButton::new();
        chk.set_active(true);
        let row = make_box(false, 5, "");
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("mm-dot");
        dot.add_css_class(src);
        dot.set_valign(gtk::Align::Center);
        row.append(&dot);
        row.append(&make_label(
            source_label(src),
            "mm-muted",
            false,
            false,
            true,
        ));
        chk.set_child(Some(&row));
        src_grid.insert(&chk, -1);
        source_checks.push((src, chk));
    }
    f_box.append(&src_grid);

    f_box.append(&make_label("種別", "mm-field-label", false, false, false));
    let mut kind_checks: Vec<(&'static str, gtk::CheckButton)> = Vec::new();
    let kind_grid = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(2)
        .min_children_per_line(2)
        .column_spacing(6)
        .row_spacing(4)
        .build();
    for k in ["note", "memory", "summary", "session"] {
        let chk = gtk::CheckButton::with_label(kind_label(k));
        chk.set_active(true);
        kind_grid.insert(&chk, -1);
        kind_checks.push((k, chk));
    }
    f_box.append(&kind_grid);

    let make_switch_row = |title: &str, active: bool| -> (gtk::Box, gtk::Switch) {
        let r = make_box(false, 8, "");
        let lbl = make_label(title, "", false, false, true);
        lbl.set_hexpand(true);
        lbl.set_valign(gtk::Align::Center);
        let sw = gtk::Switch::builder()
            .active(active)
            .valign(gtk::Align::Center)
            .build();
        r.append(&lbl);
        r.append(&sw);
        (r, sw)
    };
    let (r_exp, sw_explicit) = make_switch_row("明示リンク", true);
    let (r_rel, sw_related) = make_switch_row("関連リンク (自動推定)", true);
    let (r_orp, sw_orphans) = make_switch_row("孤立ノード", true);
    let (r_unr, sw_unresolved) = make_switch_row("未解決リンク", false);
    let (r_prj, sw_projects) = make_switch_row("プロジェクトハブ", false);
    f_box.append(&r_exp);
    f_box.append(&r_rel);
    f_box.append(&r_orp);
    f_box.append(&r_unr);
    f_box.append(&r_prj);
    exp_filter.set_child(Some(&f_box));
    panel_box.append(&exp_filter);

    // -- Expander 2: グループ --
    let exp_groups = gtk::Expander::builder()
        .label("グループ")
        .expanded(false)
        .build();
    exp_groups.add_css_class("mm-graph-expander");
    let g_box = make_box(true, 8, "");
    let color_mode_dd =
        gtk::DropDown::from_strings(&["ソース別", "プロジェクト別", "種別別", "更新時期"]);
    color_mode_dd.add_css_class("mm-filter-dd");
    g_box.append(&make_label("色分け基準", "mm-field-label", false, false, false));
    g_box.append(&color_mode_dd);

    let groups_list_box = make_box(true, 4, "");
    g_box.append(&groups_list_box);

    let add_grp_row = make_box(false, 4, "");
    let grp_entry = gtk::Entry::new();
    grp_entry.set_placeholder_text(Some("クエリ (例: vfio)"));
    grp_entry.set_hexpand(true);
    grp_entry.add_css_class("mm-input");
    let preset_names: Vec<&str> = GROUP_PRESETS.iter().map(|(n, _, _)| *n).collect();
    let grp_color_dd = gtk::DropDown::from_strings(&preset_names);
    grp_color_dd.add_css_class("mm-filter-dd");
    let grp_add_btn = gtk::Button::with_label("追加");
    grp_add_btn.add_css_class("mm-action");
    add_grp_row.append(&grp_entry);
    add_grp_row.append(&grp_color_dd);
    add_grp_row.append(&grp_add_btn);
    g_box.append(&add_grp_row);
    exp_groups.set_child(Some(&g_box));
    panel_box.append(&exp_groups);

    // -- Expander 3: 表示 --
    let exp_display = gtk::Expander::builder()
        .label("表示")
        .expanded(false)
        .build();
    exp_display.add_css_class("mm-graph-expander");
    let d_box = make_box(true, 6, "");
    let (r_arr, sw_arrows) = make_switch_row("矢印を表示", false);
    d_box.append(&r_arr);

    let make_slider = |label: &str, min: f64, max: f64, step: f64, val: f64| -> (gtk::Box, gtk::Scale) {
        let bx = make_box(true, 2, "");
        bx.append(&make_label(label, "mm-muted", false, false, false));
        let sc = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, step);
        sc.set_value(val);
        sc.set_draw_value(true);
        sc.set_value_pos(gtk::PositionType::Right);
        bx.append(&sc);
        (bx, sc)
    };

    let (b_fade, sc_fade) = make_slider("テキストフェードしきい値", 0.1, 2.2, 0.05, 0.55);
    let (b_nsize, sc_node_size) = make_slider("ノードサイズ", 0.5, 2.2, 0.05, 1.0);
    let (b_lthick, sc_link_thick) = make_slider("リンクの太さ", 0.4, 3.0, 0.1, 1.2);
    d_box.append(&b_fade);
    d_box.append(&b_nsize);
    d_box.append(&b_lthick);

    let timelapse_btn = gtk::Button::with_label("タイムラプス再生");
    timelapse_btn.add_css_class("mm-action");
    d_box.append(&timelapse_btn);
    exp_display.set_child(Some(&d_box));
    panel_box.append(&exp_display);

    // -- Expander 4: 物理演算 --
    let exp_forces = gtk::Expander::builder()
        .label("物理演算")
        .expanded(false)
        .build();
    exp_forces.add_css_class("mm-graph-expander");
    let p_box = make_box(true, 6, "");
    let defaults = ForceParams::default();
    let (b_cf, sc_center) = make_slider("中心力", 0.0, 0.25, 0.01, defaults.center_strength);
    let (b_rf, sc_repel) = make_slider("反発力", 20.0, 800.0, 10.0, defaults.repel_strength);
    let (b_lf, sc_link_f) = make_slider("リンク力", 0.05, 1.0, 0.05, defaults.link_strength);
    let (b_ld, sc_link_d) = make_slider("リンク距離", 25.0, 180.0, 5.0, defaults.link_distance);
    p_box.append(&b_cf);
    p_box.append(&b_rf);
    p_box.append(&b_lf);
    p_box.append(&b_ld);

    let p_btns = make_box(false, 6, "");
    let force_reset_btn = gtk::Button::with_label("既定に戻す");
    force_reset_btn.add_css_class("mm-action");
    force_reset_btn.set_hexpand(true);
    let force_reheat_btn = gtk::Button::with_label("再配置");
    force_reheat_btn.add_css_class("mm-primary");
    force_reheat_btn.set_hexpand(true);
    p_btns.append(&force_reset_btn);
    p_btns.append(&force_reheat_btn);
    p_box.append(&p_btns);
    exp_forces.set_child(Some(&p_box));
    panel_box.append(&exp_forces);

    panel_scroll.set_child(Some(&panel_box));
    settings_revealer.set_child(Some(&panel_scroll));
    top_right.append(&settings_revealer);
    overlay.add_overlay(&top_right);

    // 3. 左下: ステータス＆色凡例ピル
    let status_pill = make_box(false, 8, "mm-graph-hud mm-graph-status-pill");
    status_pill.set_halign(gtk::Align::Start);
    status_pill.set_valign(gtk::Align::End);
    status_pill.set_margin_start(12);
    status_pill.set_margin_bottom(12);

    let stats_label = make_label("ノード 0 · リンク 0", "mm-muted mm-mono", false, false, false);
    status_pill.append(&stats_label);
    let legend_box = make_box(false, 8, "");
    status_pill.append(&legend_box);
    overlay.add_overlay(&status_pill);

    // 4. 右下: ズーム・フィット・再配置・タイムラプス HUD カプセル
    let hud_capsule = make_box(false, 0, "mm-toolbar-capsule mm-graph-hud-capsule");
    hud_capsule.set_halign(gtk::Align::End);
    hud_capsule.set_valign(gtk::Align::End);
    hud_capsule.set_margin_end(12);
    hud_capsule.set_margin_bottom(12);

    let hud_zoom_out = gtk::Button::builder()
        .icon_name("zoom-out-symbolic")
        .tooltip_text("縮小 (-)")
        .build();
    hud_zoom_out.add_css_class("mm-toolbar-capsule-btn");
    hud_zoom_out.add_css_class("left");

    let hud_fit = gtk::Button::builder()
        .icon_name("zoom-fit-best-symbolic")
        .tooltip_text("全体表示 (0)")
        .build();
    hud_fit.add_css_class("mm-toolbar-capsule-btn");

    let hud_zoom_in = gtk::Button::builder()
        .icon_name("zoom-in-symbolic")
        .tooltip_text("拡大 (+)")
        .build();
    hud_zoom_in.add_css_class("mm-toolbar-capsule-btn");

    let hud_sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
    hud_sep.add_css_class("mm-toolbar-capsule-sep");

    let hud_reheat = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("物理演算を再配置")
        .build();
    hud_reheat.add_css_class("mm-toolbar-capsule-btn");

    let hud_timelapse_btn = gtk::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .tooltip_text("タイムラプス再生 / 停止 (Space)")
        .build();
    hud_timelapse_btn.add_css_class("mm-toolbar-capsule-btn");
    hud_timelapse_btn.add_css_class("right");

    hud_capsule.append(&hud_zoom_out);
    hud_capsule.append(&hud_fit);
    hud_capsule.append(&hud_zoom_in);
    hud_capsule.append(&hud_sep);
    hud_capsule.append(&hud_reheat);
    hud_capsule.append(&hud_timelapse_btn);
    overlay.add_overlay(&hud_capsule);

    root.append(&overlay);

    // 5. 右側: スライド詳細＆バックリンクインスペクター
    let inspector_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideLeft)
        .transition_duration(160)
        .reveal_child(false)
        .build();

    let insp_box = make_box(true, 0, "mm-detail-pane mm-graph-inspector");
    insp_box.set_size_request(340, -1);

    let insp_head = make_box(true, 6, "mm-detail-header");
    let insp_hbar = make_box(false, 6, "");
    let insp_title = make_label(
        "ノードを選択してください",
        "mm-detail-title",
        false,
        false,
        true,
    );
    insp_title.set_hexpand(true);
    insp_title.set_valign(gtk::Align::Center);
    insp_hbar.append(&insp_title);

    let insp_close_btn = gtk::Button::builder()
        .icon_name("window-close-symbolic")
        .tooltip_text("詳細パネルを閉じる")
        .build();
    insp_close_btn.add_css_class("mm-toolbar-btn");
    insp_hbar.append(&insp_close_btn);
    insp_head.append(&insp_hbar);

    let insp_badges = make_box(false, 5, "");
    insp_head.append(&insp_badges);
    let insp_meta = make_label("", "mm-muted mm-mono", true, true, false);
    insp_head.append(&insp_meta);

    let insp_actions = make_box(false, 6, "");
    let insp_local_btn = gtk::ToggleButton::with_label("ローカルグラフ");
    insp_local_btn.add_css_class("mm-action");
    let insp_open_btn = gtk::Button::with_label("開く");
    insp_open_btn.add_css_class("mm-primary");
    insp_open_btn.set_sensitive(false);
    let insp_correct_btn = gtk::Button::with_label("訂正ノート");
    insp_correct_btn.add_css_class("mm-action");
    insp_correct_btn.set_sensitive(false);
    insp_actions.append(&insp_local_btn);
    insp_actions.append(&insp_open_btn);
    insp_actions.append(&insp_correct_btn);
    insp_head.append(&insp_actions);
    insp_box.append(&insp_head);

    let insp_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let insp_body = make_box(true, 10, "mm-graph-insp-body");
    let insp_links_box = make_box(true, 8, "");
    insp_body.append(&insp_links_box);

    let (prev_sc, insp_preview_tv) = make_text_editor(false, 180);
    insp_preview_tv.set_left_margin(10);
    insp_preview_tv.set_right_margin(10);
    insp_preview_tv.set_top_margin(8);
    insp_preview_tv.set_bottom_margin(10);
    insp_body.append(&make_label("内容プレビュー", "mm-field-label", false, false, false));
    insp_body.append(&prev_sc);
    insp_scroll.set_child(Some(&insp_body));
    insp_box.append(&insp_scroll);

    inspector_revealer.set_child(Some(&insp_box));
    root.append(&inspector_revealer);

    let widgets = Rc::new(GraphWidgets {
        canvas: canvas.clone(),
        dirty: Cell::new(true),
        loaded: Cell::new(false),
        filter_entry,
        settings_toggle,
        settings_revealer,
        local_banner,
        local_title,
        local_depth_lbl,
        local_in_btn,
        local_out_btn,
        local_exit_btn,
        stats_label,
        legend_box,
        timelapse_btn,
        hud_timelapse_btn,
        inspector_toggle,
        inspector_revealer,
        insp_title,
        insp_badges,
        insp_meta,
        insp_local_btn,
        insp_open_btn,
        insp_correct_btn,
        insp_links_box,
        insp_preview_tv,
        selected_id: RefCell::new(None),
        syncing_ui: Cell::new(false),
    });

    // ---- 状態同期・コールバック配線 ----
    let sync_hud_and_legend = {
        let w = widgets.clone();
        Rc::new(move || {
            let (n_cnt, e_cnt, cutoff, playing, local, _sel, mode, groups) =
                w.canvas.snapshot_summary();
            if let Some(ts) = cutoff {
                let d = format_timestamp(ts);
                let short = d.get(0..10).unwrap_or(&d);
                w.stats_label
                    .set_text(&format!("タイムラプス {short} · ノード {n_cnt} · リンク {e_cnt}"));
            } else {
                w.stats_label
                    .set_text(&format!("ノード {n_cnt} · リンク {e_cnt}"));
            }
            w.timelapse_btn.set_label(if playing {
                "タイムラプス停止"
            } else {
                "タイムラプス再生"
            });
            w.hud_timelapse_btn.set_icon_name(if playing {
                "media-playback-pause-symbolic"
            } else {
                "media-playback-start-symbolic"
            });

            if let Some(ref cid) = local.center_id {
                w.local_banner.set_visible(true);
                let t = w
                    .canvas
                    .node_title(cid)
                    .unwrap_or_else(|| cid.clone());
                w.local_title.set_text(&format!("ローカル: {t}"));
                w.local_depth_lbl.set_text(&local.depth.to_string());
                w.syncing_ui.set(true);
                w.local_in_btn.set_active(local.incoming);
                w.local_out_btn.set_active(local.outgoing);
                w.syncing_ui.set(false);
            } else {
                w.local_banner.set_visible(false);
            }

            clear_box(&w.legend_box);
            match mode {
                ColorMode::Source => {
                    for &src in &SOURCE_ORDER {
                        let item = make_box(false, 4, "");
                        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                        dot.add_css_class("mm-dot");
                        dot.add_css_class(src);
                        dot.set_valign(gtk::Align::Center);
                        item.append(&dot);
                        item.append(&make_label(
                            source_label(src),
                            "mm-muted",
                            false,
                            false,
                            false,
                        ));
                        w.legend_box.append(&item);
                    }
                }
                ColorMode::Kind => {
                    let pairs = [
                        ("note", "shared"),
                        ("memory", "claude"),
                        ("summary", "codex"),
                        ("session", "opencode"),
                    ];
                    for (k, dot_cls) in pairs {
                        let item = make_box(false, 4, "");
                        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                        dot.add_css_class("mm-dot");
                        dot.add_css_class(dot_cls);
                        dot.set_valign(gtk::Align::Center);
                        item.append(&dot);
                        item.append(&make_label(
                            kind_label(k),
                            "mm-muted",
                            false,
                            false,
                            false,
                        ));
                        w.legend_box.append(&item);
                    }
                }
                ColorMode::Project => {
                    w.legend_box.append(&make_label(
                        "色分け: プロジェクト別",
                        "mm-muted",
                        false,
                        false,
                        false,
                    ));
                }
                ColorMode::Recency => {
                    w.legend_box.append(&make_label(
                        "古い (青) → 新しい (緑)",
                        "mm-muted",
                        false,
                        false,
                        false,
                    ));
                }
            }
            if !groups.is_empty() {
                w.legend_box.append(&make_label(
                    &format!("· グループ {}", groups.len()),
                    "mm-muted",
                    false,
                    false,
                    false,
                ));
            }
        })
    };

    let populate_inspector = {
        let w = widgets.clone();
        let fetch_doc = on_fetch_doc.clone();
        Rc::new(move |sel: Option<String>| {
            *w.selected_id.borrow_mut() = sel.clone();
            let Some(doc_id) = sel else {
                w.insp_title.set_text("ノードを選択してください");
                clear_box(&w.insp_badges);
                w.insp_meta.set_text("");
                w.insp_open_btn.set_sensitive(false);
                w.insp_correct_btn.set_sensitive(false);
                w.syncing_ui.set(true);
                w.insp_local_btn.set_active(false);
                w.syncing_ui.set(false);
                w.insp_local_btn.set_sensitive(false);
                clear_box(&w.insp_links_box);
                set_textview_text(&w.insp_preview_tv, "");
                return;
            };

            let Some((node, outgoing, incoming)) = w.canvas.selected_neighbors(&doc_id) else {
                return;
            };
            w.insp_title.set_text(&node.title);
            clear_box(&w.insp_badges);
            w.insp_badges.append(&make_label(
                match node.node_kind {
                    NodeKind::Doc => source_label(&node.source),
                    NodeKind::Unresolved => "未作成リンク",
                    NodeKind::Project => "プロジェクト",
                },
                &format!("mm-badge {}", node.source),
                false,
                false,
                false,
            ));
            if !node.kind.is_empty() {
                w.insp_badges.append(&make_label(
                    kind_label(&node.kind),
                    "mm-badge",
                    false,
                    false,
                    false,
                ));
            }
            if !node.note_type.is_empty() {
                w.insp_badges.append(&make_label(
                    &node.note_type,
                    "mm-badge",
                    false,
                    false,
                    false,
                ));
            }

            let mut meta_parts = vec![node.id.clone()];
            if !node.project.is_empty() {
                meta_parts.push(node.project.clone());
            }
            if node.updated > 0.0 {
                meta_parts.push(format!("更新: {}", format_timestamp(node.updated)));
            }
            meta_parts.push(format!(
                "発 {} / 被 {}",
                outgoing.len(),
                incoming.len()
            ));
            w.insp_meta.set_text(&meta_parts.join("  ·  "));

            let can_open = node.node_kind != NodeKind::Project;
            w.insp_open_btn.set_sensitive(can_open);
            w.insp_correct_btn
                .set_sensitive(node.node_kind == NodeKind::Doc);
            w.insp_local_btn.set_sensitive(true);
            let (_, _, _, _, local, _, _, _) = w.canvas.snapshot_summary();
            w.syncing_ui.set(true);
            w.insp_local_btn
                .set_active(local.center_id.as_deref() == Some(doc_id.as_str()));
            w.syncing_ui.set(false);

            clear_box(&w.insp_links_box);
            let mut corrections = Vec::new();
            let mut out_explicit = Vec::new();
            let mut related = Vec::new();
            for (target, kind, weight) in outgoing {
                match kind {
                    EdgeKind::Correction => corrections.push((target, kind, weight, "訂正先")),
                    EdgeKind::Related => related.push((target, kind, weight, "関連")),
                    _ => out_explicit.push((target, kind, weight, "参照先")),
                }
            }
            let mut in_explicit = Vec::new();
            for (src_node, kind, weight) in incoming {
                match kind {
                    EdgeKind::Correction => corrections.push((src_node, kind, weight, "訂正元")),
                    EdgeKind::Related => related.push((src_node, kind, weight, "関連")),
                    _ => in_explicit.push((src_node, kind, weight, "被リンク")),
                }
            }

            let add_group = |title: &str, items: Vec<(GraphNode, EdgeKind, f32, &str)>| {
                if items.is_empty() {
                    return;
                }
                let sec = make_box(true, 4, "");
                sec.append(&make_label(
                    &format!("{title} ({})", items.len()),
                    "mm-field-label",
                    false,
                    false,
                    false,
                ));
                for (target_node, kind, weight, _) in items.into_iter().take(40) {
                    let btn = gtk::Button::new();
                    btn.add_css_class("mm-graph-link-btn");
                    let row = make_box(false, 6, "");
                    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    dot.add_css_class("mm-dot");
                    dot.add_css_class(&target_node.source);
                    dot.set_valign(gtk::Align::Center);
                    row.append(&dot);

                    let tl = make_label(&target_node.title, "", false, false, true);
                    tl.set_hexpand(true);
                    row.append(&tl);

                    let badge_txt = if kind == EdgeKind::Related {
                        format!("{} {:.2}", kind.label_ja(), weight)
                    } else {
                        kind.label_ja().to_string()
                    };
                    row.append(&make_label(&badge_txt, "mm-badge", false, false, false));
                    btn.set_child(Some(&row));

                    let canvas_c = w.canvas.clone();
                    let tid = target_node.id.clone();
                    btn.connect_clicked(move |_| {
                        canvas_c.select_and_focus_node(&tid);
                    });
                    sec.append(&btn);
                }
                w.insp_links_box.append(&sec);
            };

            add_group("訂正関係", corrections);
            add_group("アウトリンク", out_explicit);
            add_group("バックリンク", in_explicit);
            add_group("関連する記憶 (TF-IDF)", related);

            if node.node_kind == NodeKind::Doc {
                if let Some(doc) = fetch_doc(&doc_id) {
                    let head = if doc.description.is_empty() {
                        String::new()
                    } else {
                        format!("【説明】 {}\n\n", doc.description)
                    };
                    let body_snip: String = doc.body.chars().take(2400).collect();
                    set_textview_text(&w.insp_preview_tv, &format!("{head}{body_snip}"));
                } else {
                    set_textview_text(&w.insp_preview_tv, &node.description);
                }
            } else {
                set_textview_text(&w.insp_preview_tv, &node.description);
            }

            w.syncing_ui.set(true);
            w.inspector_revealer.set_reveal_child(true);
            w.inspector_toggle.set_active(true);
            w.syncing_ui.set(false);
        })
    };

    {
        let pop = populate_inspector.clone();
        let sync = sync_hud_and_legend.clone();
        let act_cb = Rc::new({
            let on_open = on_open_native.clone();
            move |id: String| on_open(&id)
        });
        widgets.canvas.set_callbacks(pop, act_cb, sync);
    }

    // UI コントロール -> GraphCanvas シグナル配線
    {
        let w = widgets.clone();
        widgets.settings_toggle.connect_toggled(move |btn| {
            w.settings_revealer.set_reveal_child(btn.is_active());
        });
    }
    {
        let w = widgets.clone();
        widgets.inspector_toggle.connect_toggled(move |btn| {
            if w.syncing_ui.get() {
                return;
            }
            w.inspector_revealer.set_reveal_child(btn.is_active());
        });
    }
    {
        let w = widgets.clone();
        insp_close_btn.connect_clicked(move |_| {
            w.syncing_ui.set(true);
            w.inspector_revealer.set_reveal_child(false);
            w.inspector_toggle.set_active(false);
            w.syncing_ui.set(false);
        });
    }
    {
        let w = widgets.clone();
        widgets.filter_entry.connect_search_changed(move |e| {
            let txt = e.text().to_string();
            w.canvas.update_filter(|f| f.query = txt);
        });
    }
    for (src, chk) in source_checks {
        let w = widgets.clone();
        chk.connect_toggled(move |b| {
            let on = b.is_active();
            w.canvas.update_filter(|f| {
                f.sources.insert(src, on);
            });
        });
    }
    for (kind, chk) in kind_checks {
        let w = widgets.clone();
        chk.connect_toggled(move |b| {
            let on = b.is_active();
            w.canvas.update_filter(|f| {
                f.kinds.insert(kind, on);
            });
        });
    }
    {
        let w = widgets.clone();
        sw_explicit.connect_active_notify(move |sw| {
            let on = sw.is_active();
            w.canvas.update_filter(|f| f.show_explicit = on);
        });
    }
    {
        let w = widgets.clone();
        sw_related.connect_active_notify(move |sw| {
            let on = sw.is_active();
            w.canvas.update_filter(|f| f.show_related = on);
        });
    }
    {
        let w = widgets.clone();
        sw_orphans.connect_active_notify(move |sw| {
            let on = sw.is_active();
            w.canvas.update_filter(|f| f.show_orphans = on);
        });
    }
    {
        let w = widgets.clone();
        let rebuild = on_rebuild_graph.clone();
        sw_unresolved.connect_active_notify(move |sw| {
            let on = sw.is_active();
            let sel = w.selected_id.borrow().clone();
            w.canvas.update_filter(|f| f.show_unresolved = on);
            let opts = w.canvas.build_options();
            let data = rebuild(opts);
            w.canvas.set_graph(data, sel.as_deref());
        });
    }
    {
        let w = widgets.clone();
        let rebuild = on_rebuild_graph.clone();
        sw_projects.connect_active_notify(move |sw| {
            let on = sw.is_active();
            let sel = w.selected_id.borrow().clone();
            w.canvas.update_filter(|f| f.show_projects = on);
            let opts = w.canvas.build_options();
            let data = rebuild(opts);
            w.canvas.set_graph(data, sel.as_deref());
        });
    }
    {
        let w = widgets.clone();
        color_mode_dd.connect_selected_notify(move |dd| {
            let mode = match dd.selected() {
                1 => ColorMode::Project,
                2 => ColorMode::Kind,
                3 => ColorMode::Recency,
                _ => ColorMode::Source,
            };
            w.canvas.update_display(|d| d.color_mode = mode);
        });
    }

    let refresh_groups_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let refresh_groups_ui: Rc<dyn Fn()> = {
        let w = widgets.clone();
        let box_c = groups_list_box.clone();
        let slot_weak = Rc::downgrade(&refresh_groups_slot);
        Rc::new(move || {
            clear_box(&box_c);
            let (_, _, _, _, _, _, _, groups) = w.canvas.snapshot_summary();
            for (idx, grp) in groups.iter().enumerate() {
                let row = make_box(false, 6, "mm-graph-group-row");
                let sw_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                sw_box.add_css_class("mm-dot");
                sw_box.add_css_class(grp.css_class);
                sw_box.set_valign(gtk::Align::Center);
                row.append(&sw_box);

                let qlbl = make_label(&grp.query, "mm-mono", false, false, true);
                qlbl.set_hexpand(true);
                row.append(&qlbl);

                let del = gtk::Button::builder()
                    .icon_name("window-close-symbolic")
                    .tooltip_text("グループを削除")
                    .build();
                del.add_css_class("mm-toolbar-btn");
                let wc = w.clone();
                let slot_w = slot_weak.clone();
                del.connect_clicked(move |_| {
                    wc.canvas.update_display(|d| {
                        if idx < d.color_groups.len() {
                            d.color_groups.remove(idx);
                        }
                    });
                    if let Some(slot_rc) = slot_w.upgrade() {
                        if let Some(cb) = slot_rc.borrow().clone() {
                            cb();
                        }
                    }
                });
                row.append(&del);
                box_c.append(&row);
            }
        })
    };
    *refresh_groups_slot.borrow_mut() = Some(refresh_groups_ui.clone());

    {
        let w = widgets.clone();
        let ref_ui = refresh_groups_ui.clone();
        grp_add_btn.connect_clicked(move |_| {
            let q = grp_entry.text().trim().to_string();
            if q.is_empty() {
                return;
            }
            let idx = grp_color_dd.selected() as usize;
            let (_, hex, css_class) = GROUP_PRESETS.get(idx).copied().unwrap_or(GROUP_PRESETS[0]);
            let rgb = parse_hex_rgb(hex);
            w.canvas.update_display(|d| {
                d.color_groups.push(ColorGroup {
                    query: q,
                    rgb,
                    css_class,
                });
            });
            grp_entry.set_text("");
            ref_ui();
        });
    }
    // refresh_groups_slot はウィジェット破棄まで生存させる
    root.connect_destroy(move |_| {
        *refresh_groups_slot.borrow_mut() = None;
    });

    {
        let w = widgets.clone();
        sw_arrows.connect_active_notify(move |sw| {
            let on = sw.is_active();
            w.canvas.update_display(|d| d.show_arrows = on);
        });
    }
    {
        let w = widgets.clone();
        sc_fade.connect_value_changed(move |sc| {
            let v = sc.value();
            w.canvas.update_display(|d| d.text_fade_threshold = v);
        });
    }
    {
        let w = widgets.clone();
        sc_node_size.connect_value_changed(move |sc| {
            let v = sc.value();
            w.canvas.update_display(|d| d.node_scale = v);
        });
    }
    {
        let w = widgets.clone();
        sc_link_thick.connect_value_changed(move |sc| {
            let v = sc.value();
            w.canvas.update_display(|d| d.link_thickness = v);
        });
    }
    {
        let w = widgets.clone();
        widgets.timelapse_btn.connect_clicked(move |_| {
            w.canvas.toggle_timelapse();
        });
    }
    {
        let w = widgets.clone();
        widgets.hud_timelapse_btn.connect_clicked(move |_| {
            w.canvas.toggle_timelapse();
        });
    }

    {
        let w = widgets.clone();
        sc_center.connect_value_changed(move |sc| {
            if w.syncing_ui.get() {
                return;
            }
            let v = sc.value();
            w.canvas.update_forces(|f| f.center_strength = v);
        });
    }
    {
        let w = widgets.clone();
        sc_repel.connect_value_changed(move |sc| {
            if w.syncing_ui.get() {
                return;
            }
            let v = sc.value();
            w.canvas.update_forces(|f| f.repel_strength = v);
        });
    }
    {
        let w = widgets.clone();
        sc_link_f.connect_value_changed(move |sc| {
            if w.syncing_ui.get() {
                return;
            }
            let v = sc.value();
            w.canvas.update_forces(|f| f.link_strength = v);
        });
    }
    {
        let w = widgets.clone();
        sc_link_d.connect_value_changed(move |sc| {
            if w.syncing_ui.get() {
                return;
            }
            let v = sc.value();
            w.canvas.update_forces(|f| f.link_distance = v);
        });
    }
    {
        let w = widgets.clone();
        force_reset_btn.connect_clicked(move |_| {
            let def = ForceParams::default();
            w.syncing_ui.set(true);
            sc_center.set_value(def.center_strength);
            sc_repel.set_value(def.repel_strength);
            sc_link_f.set_value(def.link_strength);
            sc_link_d.set_value(def.link_distance);
            w.syncing_ui.set(false);
            w.canvas.update_forces(|f| *f = def);
        });
    }
    {
        let w = widgets.clone();
        force_reheat_btn.connect_clicked(move |_| {
            w.canvas.reheat_layout();
        });
    }

    // HUD ボタン群
    {
        let w = widgets.clone();
        hud_zoom_out.connect_clicked(move |_| w.canvas.zoom_by(0.8));
    }
    {
        let w = widgets.clone();
        hud_fit.connect_clicked(move |_| w.canvas.fit_to_screen());
    }
    {
        let w = widgets.clone();
        hud_zoom_in.connect_clicked(move |_| w.canvas.zoom_by(1.25));
    }
    {
        let w = widgets.clone();
        hud_reheat.connect_clicked(move |_| w.canvas.reheat_layout());
    }

    // ローカルグラフバナー操作
    {
        let w = widgets.clone();
        depth_minus.connect_clicked(move |_| {
            w.canvas.update_local_options(|l| l.depth = l.depth.saturating_sub(1).max(1));
        });
    }
    {
        let w = widgets.clone();
        depth_plus.connect_clicked(move |_| {
            w.canvas.update_local_options(|l| l.depth = (l.depth + 1).min(4));
        });
    }
    {
        let w = widgets.clone();
        widgets.local_in_btn.connect_toggled(move |b| {
            if w.syncing_ui.get() {
                return;
            }
            let on = b.is_active();
            w.canvas.update_local_options(|l| l.incoming = on);
        });
    }
    {
        let w = widgets.clone();
        widgets.local_out_btn.connect_toggled(move |b| {
            if w.syncing_ui.get() {
                return;
            }
            let on = b.is_active();
            w.canvas.update_local_options(|l| l.outgoing = on);
        });
    }
    {
        let w = widgets.clone();
        widgets.local_exit_btn.connect_clicked(move |_| {
            w.canvas.set_local_graph(None, None);
        });
    }

    // インスペクターボタン群
    {
        let w = widgets.clone();
        widgets.insp_local_btn.connect_toggled(move |b| {
            if w.syncing_ui.get() {
                return;
            }
            if b.is_active() {
                if let Some(id) = w.selected_id.borrow().clone() {
                    w.canvas.set_local_graph(Some(id), None);
                }
            } else {
                w.canvas.set_local_graph(None, None);
            }
        });
    }
    {
        let w = widgets.clone();
        let open_cb = on_open_native;
        widgets.insp_open_btn.connect_clicked(move |_| {
            if let Some(id) = w.selected_id.borrow().clone() {
                open_cb(&id);
            }
        });
    }
    {
        let w = widgets.clone();
        let corr_cb = on_create_correction;
        widgets.insp_correct_btn.connect_clicked(move |_| {
            if let Some(id) = w.selected_id.borrow().clone() {
                corr_cb(&id);
            }
        });
    }

    (root.upcast(), widgets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_node(src: &str, kind: &str, title: &str, project: &str) -> GraphNode {
        GraphNode {
            id: format!("{src}:{title}"),
            node_kind: NodeKind::Doc,
            source: src.into(),
            kind: kind.into(),
            note_type: "project".into(),
            title: title.into(),
            description: "GPU passthrough note".into(),
            project: project.into(),
            project_key: "-etc-nixos".into(),
            updated: 100.0,
            path: String::new(),
            out_degree: 1,
            in_degree: 1,
            total_degree: 2,
        }
    }

    #[test]
    fn query_matcher_handles_prefixes_negations_and_text() {
        let n = test_node("claude", "memory", "vfio-setup", "/etc/nixos");
        assert!(matches_query(&n, ""));
        assert!(matches_query(&n, "source:claude vfio"));
        assert!(matches_query(&n, "kind:memory project:nixos -session"));
        assert!(matches_query(&n, "type:project passthrough"));
        assert!(!matches_query(&n, "source:codex"));
        assert!(!matches_query(&n, "vfio -passthrough"));
    }

    #[test]
    fn parse_hex_rgb_converts_valid_colors() {
        let (r, g, b) = parse_hex_rgb("#ff9500");
        assert!((r - 1.0).abs() < 1e-6);
        assert!((g - 149.0 / 255.0).abs() < 1e-6);
        assert!(b.abs() < 1e-6);
    }
}
