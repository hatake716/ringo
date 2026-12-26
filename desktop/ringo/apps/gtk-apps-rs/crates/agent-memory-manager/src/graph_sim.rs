//! Barnes-Hut 空間分割を用いた 2D 力学シミュレーションエンジン (非 GTK)。

use std::f64::consts::TAU;

use crate::graph::{EdgeKind, GraphData, GraphEdge};

const THETA: f64 = 0.7;
const MAX_DEPTH: usize = 16;
const SOFTENING_D2: f64 = 16.0;
const MAX_SPEED: f64 = 40.0;
const ALPHA_DECAY: f64 = 0.988;

#[derive(Debug, Clone)]
pub struct ForceParams {
    pub center_strength: f64,
    pub repel_strength: f64,
    pub link_strength: f64,
    pub link_distance: f64,
    pub damping: f64,
}

impl Default for ForceParams {
    fn default() -> Self {
        Self {
            center_strength: 0.06,
            repel_strength: 260.0,
            link_strength: 0.35,
            link_distance: 65.0,
            damping: 0.86,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SimNode {
    pub x: f64,
    pub y: f64,
    pub vx: f64,
    pub vy: f64,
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
    fn build(nodes: &[SimNode], active: &[bool], masses: &[f64]) -> Self {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut count = 0usize;

        for (i, n) in nodes.iter().enumerate() {
            if !active.get(i).copied().unwrap_or(false) {
                continue;
            }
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
            coords: nodes.iter().map(|n| (n.x, n.y)).collect(),
        };
        tree.cells.push(QuadCell::new(cx, cy, half));

        for (i, n) in nodes.iter().enumerate() {
            if active.get(i).copied().unwrap_or(false) && n.x.is_finite() && n.y.is_finite() {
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
                    if depth >= MAX_DEPTH {
                        // 同一・極近座標の深さ超過時は集約ノードとして扱う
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

            if cell.is_leaf() || (size * size) < (THETA * THETA * d2) {
                if d2 < 1e-8 {
                    let angle = ((body_idx as f64) * 2.399963) % TAU;
                    let scale = k_repel * cell.mass / (SOFTENING_D2 * SOFTENING_D2.sqrt());
                    fx += angle.cos() * scale;
                    fy += angle.sin() * scale;
                } else {
                    let soft = d2.max(SOFTENING_D2);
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

pub struct GraphSim {
    pub nodes: Vec<SimNode>,
    pub alpha: f64,
    pub pinned: Option<usize>,
    masses: Vec<f64>,
}

impl GraphSim {
    pub fn new(graph: &GraphData) -> Self {
        let n = graph.nodes.len();
        let mut nodes = Vec::with_capacity(n);
        let mut masses = Vec::with_capacity(n);
        let scale = (n as f64).sqrt().max(2.0);

        for (i, node) in graph.nodes.iter().enumerate() {
            let sec = source_sector(&node.source);
            let base_angle = (sec as f64 / 6.0) * TAU;
            let r1 = unit_rand((i as u64).wrapping_mul(17) ^ 0xA5A5_5A5A);
            let r2 = unit_rand((i as u64).wrapping_mul(31) ^ 0x1234_5678);
            let angle = base_angle + (r1 - 0.5) * 0.95;

            let radius = if node.total_degree == 0 {
                (75.0 + scale * 16.0) * (0.82 + 0.36 * r2)
            } else {
                let hub_factor = 1.0 / (1.0 + (node.total_degree as f64).ln());
                (28.0 + scale * 12.0) * hub_factor * (0.45 + 0.85 * r2)
            };

            nodes.push(SimNode {
                x: angle.cos() * radius,
                y: angle.sin() * radius,
                vx: 0.0,
                vy: 0.0,
            });
            masses.push(1.0 + (node.total_degree as f64).ln_1p() * 0.15);
        }

        Self {
            nodes,
            alpha: 1.0,
            pinned: None,
            masses,
        }
    }

    pub fn reheat(&mut self, target_alpha: f64) {
        self.alpha = self.alpha.max(target_alpha.clamp(0.05, 1.0));
    }

    pub fn pin_node(&mut self, idx: usize, x: f64, y: f64) {
        if let Some(n) = self.nodes.get_mut(idx) {
            if x.is_finite() && y.is_finite() {
                n.x = x;
                n.y = y;
                n.vx = 0.0;
                n.vy = 0.0;
                self.pinned = Some(idx);
            }
        }
    }

    pub fn move_pinned(&mut self, x: f64, y: f64) {
        if let Some(idx) = self.pinned {
            if let Some(n) = self.nodes.get_mut(idx) {
                if x.is_finite() && y.is_finite() {
                    n.x = x;
                    n.y = y;
                    n.vx = 0.0;
                    n.vy = 0.0;
                }
            }
        }
    }

    pub fn unpin(&mut self) {
        self.pinned = None;
    }

    pub fn prewarm(
        &mut self,
        active: &[bool],
        edges: &[GraphEdge],
        active_edge: impl Fn(&GraphEdge) -> bool,
        params: &ForceParams,
        steps: usize,
    ) {
        for _ in 0..steps {
            if !self.step(active, edges, &active_edge, params) {
                break;
            }
        }
    }

    pub fn step(
        &mut self,
        active: &[bool],
        edges: &[GraphEdge],
        active_edge: impl Fn(&GraphEdge) -> bool,
        params: &ForceParams,
    ) -> bool {
        let n = self.nodes.len();
        if n == 0 {
            self.alpha = 0.0;
            return false;
        }

        let tree = QuadTree::build(&self.nodes, active, &self.masses);
        let k_repel = params.repel_strength * 35.0 * self.alpha;

        let mut fx = vec![0.0f64; n];
        let mut fy = vec![0.0f64; n];

        // 1. 中心引力 + 反発力
        for i in 0..n {
            if !active.get(i).copied().unwrap_or(false) {
                continue;
            }
            let node = &self.nodes[i];
            if !node.x.is_finite() || !node.y.is_finite() {
                continue;
            }
            let (rx, ry) = tree.repel_force(i, node.x, node.y, k_repel);
            fx[i] += rx - node.x * params.center_strength * self.alpha;
            fy[i] += ry - node.y * params.center_strength * self.alpha;
        }

        // 2. バネ引力 (エッジ)
        for e in edges {
            if !active_edge(e) {
                continue;
            }
            if !active.get(e.source).copied().unwrap_or(false)
                || !active.get(e.target).copied().unwrap_or(false)
            {
                continue;
            }
            if e.source == e.target {
                continue;
            }
            let a = &self.nodes[e.source];
            let b = &self.nodes[e.target];
            let mut dx = b.x - a.x;
            let mut dy = b.y - a.y;
            let mut dist = (dx * dx + dy * dy).sqrt();
            if dist < 1e-4 {
                let ang = ((e.source as f64) * 1.618 + (e.target as f64) * 0.73) % TAU;
                dx = ang.cos() * 0.1;
                dy = ang.sin() * 0.1;
                dist = 0.1;
            }
            let kind_mult = match e.kind {
                EdgeKind::Correction => 1.15,
                EdgeKind::Related => 0.55 * (e.weight as f64).clamp(0.3, 1.0),
                EdgeKind::Project => 0.45,
                _ => 1.0,
            };
            let target_len = match e.kind {
                EdgeKind::Project => params.link_distance * 1.45,
                EdgeKind::Related => params.link_distance * 1.15,
                _ => params.link_distance,
            };
            let force = params.link_strength * kind_mult * (dist - target_len) * self.alpha;
            let ux = dx / dist;
            let uy = dy / dist;
            let px = ux * force * 0.5;
            let py = uy * force * 0.5;
            fx[e.source] += px;
            fy[e.source] += py;
            fx[e.target] -= px;
            fy[e.target] -= py;
        }

        // 3. 速度積分と減衰
        let damping = params.damping.clamp(0.2, 0.98);
        let mut max_speed = 0.0f64;
        for i in 0..n {
            if !active.get(i).copied().unwrap_or(false) {
                continue;
            }
            if self.pinned == Some(i) {
                self.nodes[i].vx = 0.0;
                self.nodes[i].vy = 0.0;
                continue;
            }
            let node = &mut self.nodes[i];
            let mut vx = (node.vx + fx[i]) * damping;
            let mut vy = (node.vy + fy[i]) * damping;
            if !vx.is_finite() || !vy.is_finite() {
                vx = 0.0;
                vy = 0.0;
            }
            let sp = (vx * vx + vy * vy).sqrt();
            if sp > MAX_SPEED {
                let s = MAX_SPEED / sp;
                vx *= s;
                vy *= s;
            }
            max_speed = max_speed.max(sp.min(MAX_SPEED));
            node.vx = vx;
            node.vy = vy;
            node.x += vx;
            node.y += vy;
            if !node.x.is_finite() || !node.y.is_finite() {
                node.x = 0.0;
                node.y = 0.0;
                node.vx = 0.0;
                node.vy = 0.0;
            }
        }

        self.alpha *= ALPHA_DECAY;
        !(self.alpha < 0.008 && self.pinned.is_none() && max_speed < 0.08)
    }

    pub fn compute_bounds(&self, active: &[bool]) -> Option<(f64, f64, f64, f64)> {
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for (i, n) in self.nodes.iter().enumerate() {
            if active.get(i).copied().unwrap_or(false) && n.x.is_finite() && n.y.is_finite() {
                xs.push(n.x);
                ys.push(n.y);
            }
        }
        if xs.is_empty() {
            return None;
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        ys.sort_by(|a, b| a.total_cmp(b));
        if xs.len() > 20 {
            let lo = (xs.len() * 2) / 100;
            let hi = ((xs.len() * 98) / 100).min(xs.len() - 1);
            Some((xs[lo], ys[lo], xs[hi], ys[hi]))
        } else {
            Some((xs[0], ys[0], *xs.last().unwrap(), *ys.last().unwrap()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{GraphData, GraphNode, NodeKind};

    fn dummy_node(id: &str, src: &str, deg: usize) -> GraphNode {
        GraphNode {
            id: id.into(),
            node_kind: NodeKind::Doc,
            source: src.into(),
            kind: "note".into(),
            note_type: "project".into(),
            title: id.into(),
            description: String::new(),
            project: "/etc/nixos".into(),
            project_key: "-etc-nixos".into(),
            updated: 0.0,
            path: String::new(),
            out_degree: deg,
            in_degree: 0,
            total_degree: deg,
        }
    }

    #[test]
    fn zero_and_single_node_steps_are_safe() {
        let empty = GraphData::default();
        let mut sim0 = GraphSim::new(&empty);
        assert!(!sim0.step(&[], &[], |_| true, &ForceParams::default()));
        assert!(sim0.compute_bounds(&[]).is_none());

        let single = GraphData {
            nodes: vec![dummy_node("a", "shared", 0)],
            edges: Vec::new(),
        };
        let mut sim1 = GraphSim::new(&single);
        let active = [true];
        sim1.prewarm(&active, &[], |_| true, &ForceParams::default(), 50);
        assert!(sim1.nodes[0].x.is_finite());
        assert!(sim1.nodes[0].y.is_finite());
        assert!(sim1.compute_bounds(&active).is_some());
    }

    #[test]
    fn connected_pair_converges_near_link_distance() {
        let data = GraphData {
            nodes: vec![dummy_node("a", "shared", 1), dummy_node("b", "claude", 1)],
            edges: vec![GraphEdge {
                source: 0,
                target: 1,
                kind: EdgeKind::Wikilink,
                weight: 1.0,
            }],
        };
        let mut sim = GraphSim::new(&data);
        let params = ForceParams::default();
        let active = [true, true];
        sim.prewarm(&active, &data.edges, |_| true, &params, 350);
        let dx = sim.nodes[0].x - sim.nodes[1].x;
        let dy = sim.nodes[0].y - sim.nodes[1].y;
        let dist = (dx * dx + dy * dy).sqrt();
        assert!(dist.is_finite());
        assert!(
            dist > 35.0 && dist < 130.0,
            "unexpected equilibrium distance: {dist}"
        );
    }

    #[test]
    fn large_graph_barnes_hut_stays_finite_and_converges() {
        let n = 1500usize;
        let mut nodes = Vec::with_capacity(n);
        let mut edges = Vec::with_capacity(n);
        let srcs = ["shared", "claude", "codex", "opencode", "antigravity"];
        for i in 0..n {
            nodes.push(dummy_node(&format!("n{i}"), srcs[i % srcs.len()], 2));
        }
        for i in 0..n {
            edges.push(GraphEdge {
                source: i,
                target: (i * 7 + 3) % n,
                kind: if i % 4 == 0 {
                    EdgeKind::Related
                } else {
                    EdgeKind::Wikilink
                },
                weight: 0.7,
            });
        }
        let data = GraphData { nodes, edges };
        let mut sim = GraphSim::new(&data);
        let active = vec![true; n];
        let params = ForceParams::default();
        sim.prewarm(&active, &data.edges, |_| true, &params, 60);
        for nd in &sim.nodes {
            assert!(nd.x.is_finite() && nd.y.is_finite());
            assert!(nd.x.abs() < 50_000.0 && nd.y.abs() < 50_000.0);
        }
        let bounds = sim.compute_bounds(&active).unwrap();
        assert!(bounds.2 >= bounds.0 && bounds.3 >= bounds.1);
    }

    #[test]
    fn pin_move_and_unpin_hold_node_position() {
        let data = GraphData {
            nodes: vec![dummy_node("a", "shared", 1), dummy_node("b", "shared", 1)],
            edges: vec![GraphEdge {
                source: 0,
                target: 1,
                kind: EdgeKind::Wikilink,
                weight: 1.0,
            }],
        };
        let mut sim = GraphSim::new(&data);
        let active = [true, true];
        sim.pin_node(0, 123.0, -45.0);
        sim.move_pinned(200.0, -80.0);
        sim.step(&active, &data.edges, |_| true, &ForceParams::default());
        assert_eq!(sim.nodes[0].x, 200.0);
        assert_eq!(sim.nodes[0].y, -80.0);
        sim.unpin();
        assert!(sim.pinned.is_none());
    }
}
