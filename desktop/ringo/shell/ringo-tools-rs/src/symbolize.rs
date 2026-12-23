//! Native Rust replacement for `desktop/ringo/themes/tray-icons/symbolize.py`.
//!
//! Converts `*-dark.svg` tray icons into fill-only `*-symbolic.svg` icons that
//! St can recolour via CSS (`fill: <fg> !important` / `.warning { fill: <warn> !important }`),
//! using `resvg::usvg` + `tiny_skia::Path::stroke` + an exact 2D planar boolean engine,
//! and verifies visual parity against the originals using `rsvg-convert` + `image`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use resvg::{tiny_skia, usvg};

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const GLYPH: &str = "#f5f5f7";
const ACCENT: &str = "#ff9f0a";
const GAP: &str = "#252529";
const VIEWBOX: &str = "0 0 16 16";

const FLATNESS: f64 = 0.004;
const STROKE_RESOLUTION_SCALE: f32 = 64.0;
const GRID: f64 = 1_000_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pt {
    x: f64,
    y: f64,
}

type VKey = (i64, i64);
type Loop = Vec<Pt>;

#[derive(Clone, Debug)]
struct OutlineItem {
    color: String,
    opacity: f32,
    loops: Vec<Loop>,
    /// Exact `M/L/Q/C/Z` path data from `tiny_skia` (avoids Cairo polyline alpha inflation).
    /// Set to `None` whenever `boolean_op` modifies `loops`.
    exact_d: Option<String>,
}

#[derive(Clone, Copy, Debug)]
enum Seg {
    Line(Pt, Pt),
}

impl Seg {
    fn a(self) -> Pt {
        match self {
            Seg::Line(a, _) => a,
        }
    }
    fn b(self) -> Pt {
        match self {
            Seg::Line(_, b) => b,
        }
    }
}

fn snap(p: Pt) -> VKey {
    (
        (p.x * GRID).round() as i64,
        (p.y * GRID).round() as i64,
    )
}

fn unsnap(k: VKey) -> Pt {
    Pt {
        x: (k.0 as f64) / GRID,
        y: (k.1 as f64) / GRID,
    }
}

fn hex_color(c: usvg::Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.red, c.green, c.blue)
}

fn is_allowed_element(tag: &str) -> bool {
    matches!(
        tag,
        "svg" | "g" | "path" | "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline"
    )
}

fn validate_input_xml(name: &str, text: &str) -> Result<(), String> {
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("{name}: XML parse error: {e}"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return Err(format!("{name}: ルート要素が <svg> でない"));
    }
    if root.attribute("viewBox") != Some(VIEWBOX) {
        return Err(format!("{name}: viewBox が {VIEWBOX} でない"));
    }
    for node in doc.descendants() {
        if !node.is_element() {
            continue;
        }
        let tag = node.tag_name().name();
        if !is_allowed_element(tag) {
            return Err(format!("{name}: 扱えない要素 <{tag}>"));
        }
        for attr in ["transform", "style"] {
            if node.attribute(attr).is_some() {
                return Err(format!("{name}: 扱えない属性 {attr} (<{tag}>)"));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Path flattening (de Casteljau subdivision)
// ---------------------------------------------------------------------------

fn dist_point_to_line_sq(p: Pt, a: Pt, b: Pt) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-24 {
        let ex = p.x - a.x;
        let ey = p.y - a.y;
        return ex * ex + ey * ey;
    }
    let cross = (p.x - a.x) * dy - (p.y - a.y) * dx;
    (cross * cross) / len_sq
}

fn flatten_quad(p0: Pt, p1: Pt, p2: Pt, tol_sq: f64, depth: u32, out: &mut Loop) {
    if depth >= 16 || dist_point_to_line_sq(p1, p0, p2) <= tol_sq {
        out.push(p2);
        return;
    }
    let m01 = Pt { x: 0.5 * (p0.x + p1.x), y: 0.5 * (p0.y + p1.y) };
    let m12 = Pt { x: 0.5 * (p1.x + p2.x), y: 0.5 * (p1.y + p2.y) };
    let m012 = Pt { x: 0.5 * (m01.x + m12.x), y: 0.5 * (m01.y + m12.y) };
    flatten_quad(p0, m01, m012, tol_sq, depth + 1, out);
    flatten_quad(m012, m12, p2, tol_sq, depth + 1, out);
}

fn flatten_cubic(p0: Pt, p1: Pt, p2: Pt, p3: Pt, tol_sq: f64, depth: u32, out: &mut Loop) {
    if depth >= 16
        || (dist_point_to_line_sq(p1, p0, p3) <= tol_sq
            && dist_point_to_line_sq(p2, p0, p3) <= tol_sq)
    {
        out.push(p3);
        return;
    }
    let m01 = Pt { x: 0.5 * (p0.x + p1.x), y: 0.5 * (p0.y + p1.y) };
    let m12 = Pt { x: 0.5 * (p1.x + p2.x), y: 0.5 * (p1.y + p2.y) };
    let m23 = Pt { x: 0.5 * (p2.x + p3.x), y: 0.5 * (p2.y + p3.y) };
    let m012 = Pt { x: 0.5 * (m01.x + m12.x), y: 0.5 * (m01.y + m12.y) };
    let m123 = Pt { x: 0.5 * (m12.x + m23.x), y: 0.5 * (m12.y + m23.y) };
    let m0123 = Pt { x: 0.5 * (m012.x + m123.x), y: 0.5 * (m012.y + m123.y) };
    flatten_cubic(p0, m01, m012, m0123, tol_sq, depth + 1, out);
    flatten_cubic(m0123, m123, m23, p3, tol_sq, depth + 1, out);
}

fn flatten_path(path: &tiny_skia::Path) -> Vec<Loop> {
    let tol_sq = FLATNESS * FLATNESS;
    let mut loops = Vec::new();
    let mut cur = Loop::new();
    let mut last = Pt { x: 0.0, y: 0.0 };
    let mut start = last;

    let finish_loop = |cur: &mut Loop, loops: &mut Vec<Loop>| {
        if cur.len() >= 2 {
            // Remove duplicate closing point if present.
            if let (Some(&f), Some(&l)) = (cur.first(), cur.last()) {
                if (f.x - l.x).abs() < 1e-9 && (f.y - l.y).abs() < 1e-9 {
                    cur.pop();
                }
            }
            if cur.len() >= 3 {
                loops.push(std::mem::take(cur));
            } else {
                cur.clear();
            }
        } else {
            cur.clear();
        }
    };

    for seg in path.segments() {
        match seg {
            tiny_skia::PathSegment::MoveTo(p) => {
                finish_loop(&mut cur, &mut loops);
                let pt = Pt { x: p.x as f64, y: p.y as f64 };
                cur.push(pt);
                last = pt;
                start = pt;
            }
            tiny_skia::PathSegment::LineTo(p) => {
                let pt = Pt { x: p.x as f64, y: p.y as f64 };
                if (pt.x - last.x).abs() > 1e-9 || (pt.y - last.y).abs() > 1e-9 {
                    cur.push(pt);
                    last = pt;
                }
            }
            tiny_skia::PathSegment::QuadTo(p1, p2) => {
                let c1 = Pt { x: p1.x as f64, y: p1.y as f64 };
                let c2 = Pt { x: p2.x as f64, y: p2.y as f64 };
                flatten_quad(last, c1, c2, tol_sq, 0, &mut cur);
                last = c2;
            }
            tiny_skia::PathSegment::CubicTo(p1, p2, p3) => {
                let c1 = Pt { x: p1.x as f64, y: p1.y as f64 };
                let c2 = Pt { x: p2.x as f64, y: p2.y as f64 };
                let c3 = Pt { x: p3.x as f64, y: p3.y as f64 };
                flatten_cubic(last, c1, c2, c3, tol_sq, 0, &mut cur);
                last = c3;
            }
            tiny_skia::PathSegment::Close => {
                finish_loop(&mut cur, &mut loops);
                last = start;
            }
        }
    }
    finish_loop(&mut cur, &mut loops);
    loops
}

// ---------------------------------------------------------------------------
// 2D planar boolean engine (Dan Sunday winding number + arrangement)
// ---------------------------------------------------------------------------

fn loops_to_segments(loops: &[Loop]) -> Vec<Seg> {
    let mut segs = Vec::new();
    for lp in loops {
        if lp.len() < 3 {
            continue;
        }
        for i in 0..lp.len() {
            let a = lp[i];
            let b = lp[(i + 1) % lp.len()];
            if snap(a) != snap(b) {
                segs.push(Seg::Line(a, b));
            }
        }
    }
    segs
}

fn is_left(a: Pt, b: Pt, p: Pt) -> f64 {
    (b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y)
}

fn winding_number(loops: &[Loop], p: Pt) -> i32 {
    let mut wn = 0i32;
    for lp in loops {
        let n = lp.len();
        if n < 3 {
            continue;
        }
        for i in 0..n {
            let a = lp[i];
            let b = lp[(i + 1) % n];
            if a.y <= p.y {
                if b.y > p.y && is_left(a, b, p) > 0.0 {
                    wn += 1;
                }
            } else if b.y <= p.y && is_left(a, b, p) < 0.0 {
                wn -= 1;
            }
        }
    }
    wn
}

fn cross(ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    ax * by - ay * bx
}

fn bbox_overlaps(s1: Seg, s2: Seg, margin: f64) -> bool {
    let (a, b) = (s1.a(), s1.b());
    let (c, d) = (s2.a(), s2.b());
    a.x.max(b.x) + margin >= c.x.min(d.x)
        && c.x.max(d.x) + margin >= a.x.min(b.x)
        && a.y.max(b.y) + margin >= c.y.min(d.y)
        && c.y.max(d.y) + margin >= a.y.min(b.y)
}

fn point_to_seg_dist(p: Pt, a: Pt, b: Pt) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-24 {
        return ((p.x - a.x).powi(2) + (p.y - a.y).powi(2)).sqrt();
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len_sq).clamp(0.0, 1.0);
    let px = a.x + t * dx;
    let py = a.y + t * dy;
    ((p.x - px).powi(2) + (p.y - py).powi(2)).sqrt()
}

fn collect_split_params(s1: Seg, s2: Seg, t1: &mut Vec<f64>, t2: &mut Vec<f64>) {
    if !bbox_overlaps(s1, s2, 1e-6) {
        return;
    }
    let (a, b) = (s1.a(), s1.b());
    let (c, d) = (s2.a(), s2.b());
    let rx = b.x - a.x;
    let ry = b.y - a.y;
    let sx = d.x - c.x;
    let sy = d.y - c.y;
    let denom = cross(rx, ry, sx, sy);
    let r_len = (rx * rx + ry * ry).sqrt();
    let s_len = (sx * sx + sy * sy).sqrt();
    if r_len <= 1e-12 || s_len <= 1e-12 {
        return;
    }
    let eps = 1e-9;

    if denom.abs() > 1e-12 * r_len * s_len {
        let qpx = c.x - a.x;
        let qpy = c.y - a.y;
        let t = cross(qpx, qpy, sx, sy) / denom;
        let u = cross(qpx, qpy, rx, ry) / denom;
        if t >= -eps && t <= 1.0 + eps && u >= -eps && u <= 1.0 + eps {
            if t > eps && t < 1.0 - eps {
                t1.push(t);
            }
            if u > eps && u < 1.0 - eps {
                t2.push(u);
            }
        }
    } else {
        // Parallel / collinear check: project endpoints if within distance tolerance.
        let dist_c = cross(c.x - a.x, c.y - a.y, rx, ry).abs() / r_len;
        if dist_c <= 1e-6 {
            let r_sq = r_len * r_len;
            let s_sq = s_len * s_len;
            for p in [c, d] {
                let t = ((p.x - a.x) * rx + (p.y - a.y) * ry) / r_sq;
                if t > eps && t < 1.0 - eps {
                    t1.push(t);
                }
            }
            for p in [a, b] {
                let u = ((p.x - c.x) * sx + (p.y - c.y) * sy) / s_sq;
                if u > eps && u < 1.0 - eps {
                    t2.push(u);
                }
            }
        }
    }
}

fn prune_collinear(lp: &mut Loop) {
    if lp.len() <= 3 {
        return;
    }
    let mut changed = true;
    while changed && lp.len() > 3 {
        changed = false;
        let mut next = Vec::with_capacity(lp.len());
        let n = lp.len();
        for i in 0..n {
            let prev = lp[(i + n - 1) % n];
            let curr = lp[i];
            let nxt = lp[(i + 1) % n];
            let dist = dist_point_to_line_sq(curr, prev, nxt).sqrt();
            // Ensure curr lies between prev and nxt before pruning.
            let vx = nxt.x - prev.x;
            let vy = nxt.y - prev.y;
            let v_sq = vx * vx + vy * vy;
            let dot = (curr.x - prev.x) * vx + (curr.y - prev.y) * vy;
            if dist < 1e-4 && v_sq > 1e-12 && dot >= -1e-9 && dot <= v_sq + 1e-9 {
                changed = true;
            } else {
                next.push(curr);
            }
        }
        *lp = next;
    }
}

enum BoolMode<'a> {
    Simplify { even_odd: bool },
    DifferenceMulti { hole_groups: &'a [Vec<Loop>] },
}

fn boolean_op(subj: &[Loop], mode: BoolMode<'_>) -> Vec<Loop> {
    let mut all_segs = loops_to_segments(subj);
    if let BoolMode::DifferenceMulti { hole_groups } = mode {
        for hg in hole_groups {
            all_segs.extend(loops_to_segments(hg));
        }
    }
    let n = all_segs.len();
    if n == 0 {
        return Vec::new();
    }

    let mut splits: Vec<Vec<f64>> = vec![vec![0.0, 1.0]; n];
    for i in 0..n {
        for j in (i + 1)..n {
            let (mut ti, mut tj) = (Vec::new(), Vec::new());
            collect_split_params(all_segs[i], all_segs[j], &mut ti, &mut tj);
            splits[i].extend(ti);
            splits[j].extend(tj);
        }
    }

    // Deduplicate undirected snapped edges.
    let mut undirected: BTreeSet<(VKey, VKey)> = BTreeSet::new();
    for (i, seg) in all_segs.iter().enumerate() {
        let ts = &mut splits[i];
        ts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let (a, b) = (seg.a(), seg.b());
        let mut prev_t = ts[0];
        for &t in &ts[1..] {
            if t - prev_t < 1e-9 {
                continue;
            }
            let p0 = Pt {
                x: a.x + prev_t * (b.x - a.x),
                y: a.y + prev_t * (b.y - a.y),
            };
            let p1 = Pt {
                x: a.x + t * (b.x - a.x),
                y: a.y + t * (b.y - a.y),
            };
            let k0 = snap(p0);
            let k1 = snap(p1);
            if k0 != k1 {
                if k0 < k1 {
                    undirected.insert((k0, k1));
                } else {
                    undirected.insert((k1, k0));
                }
            }
            prev_t = t;
        }
    }

    if undirected.is_empty() {
        return Vec::new();
    }

    let inside = |p: Pt| -> bool {
        let w = winding_number(subj, p);
        match mode {
            BoolMode::Simplify { even_odd } => {
                if even_odd {
                    w & 1 != 0
                } else {
                    w != 0
                }
            }
            BoolMode::DifferenceMulti { hole_groups } => {
                w != 0 && !hole_groups.iter().any(|hg| winding_number(hg, p) != 0)
            }
        }
    };

    // Keep directed half-edges with interior strictly on the LEFT (CCW outer, CW hole).
    let edge_list: Vec<(VKey, VKey)> = undirected.into_iter().collect();
    let edge_pts: Vec<(Pt, Pt)> = edge_list.iter().map(|&(a, b)| (unsnap(a), unsnap(b))).collect();

    let mut outgoing: BTreeMap<VKey, Vec<VKey>> = BTreeMap::new();
    for (idx, &(ka, kb)) in edge_list.iter().enumerate() {
        let (a, b) = edge_pts[idx];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = (dx * dx + dy * dy).sqrt();
        if len <= 1e-12 {
            continue;
        }
        let mid = Pt {
            x: 0.5 * (a.x + b.x),
            y: 0.5 * (a.y + b.y),
        };
        let mut min_dist = 4e-4_f64;
        for (j, &(ca, cb)) in edge_pts.iter().enumerate() {
            if j == idx {
                continue;
            }
            // Fast bbox reject around midpoint.
            if mid.x + min_dist < ca.x.min(cb.x)
                || mid.x - min_dist > ca.x.max(cb.x)
                || mid.y + min_dist < ca.y.min(cb.y)
                || mid.y - min_dist > ca.y.max(cb.y)
            {
                continue;
            }
            let d = point_to_seg_dist(mid, ca, cb);
            if d > 1e-8 && d < min_dist {
                min_dist = d;
            }
        }
        let eps = (0.25 * min_dist).clamp(1e-7, 1e-4);
        let nx = -dy / len;
        let ny = dx / len;
        let p_left = Pt { x: mid.x + eps * nx, y: mid.y + eps * ny };
        let p_right = Pt { x: mid.x - eps * nx, y: mid.y - eps * ny };
        let in_left = inside(p_left);
        let in_right = inside(p_right);
        if in_left && !in_right {
            outgoing.entry(ka).or_default().push(kb);
        } else if !in_left && in_right {
            outgoing.entry(kb).or_default().push(ka);
        }
    }

    // Stitch directed half-edges into closed simple loops.
    let mut visited: BTreeSet<(VKey, VKey)> = BTreeSet::new();
    let all_directed: Vec<(VKey, VKey)> = outgoing
        .iter()
        .flat_map(|(&u, vs)| vs.iter().map(move |&v| (u, v)))
        .collect();

    let mut result = Vec::new();
    for (start_u, start_v) in all_directed {
        if visited.contains(&(start_u, start_v)) {
            continue;
        }
        let mut loop_keys = vec![start_u];
        let (mut prev, mut curr) = (start_u, start_v);
        visited.insert((prev, curr));
        let mut closed = false;

        for _ in 0..100_000 {
            if curr == start_u {
                closed = true;
                break;
            }
            loop_keys.push(curr);
            let Some(cands) = outgoing.get(&curr) else {
                break;
            };
            let available: Vec<VKey> = cands
                .iter()
                .copied()
                .filter(|&w| !visited.contains(&(curr, w)))
                .collect();
            if available.is_empty() {
                break;
            }
            let nxt = if available.len() == 1 {
                available[0]
            } else {
                // Keep interior on the left by picking the outgoing edge with the
                // smallest positive CCW turn from the incoming reverse vector (prev - curr).
                let p_prev = unsnap(prev);
                let p_curr = unsnap(curr);
                let back_angle = (p_prev.y - p_curr.y).atan2(p_prev.x - p_curr.x);
                let tau = std::f64::consts::TAU;
                available
                    .into_iter()
                    .min_by(|&wa, &wb| {
                        let pa = unsnap(wa);
                        let pb = unsnap(wb);
                        let mut da = (pa.y - p_curr.y).atan2(pa.x - p_curr.x) - back_angle;
                        while da <= 0.0 {
                            da += tau;
                        }
                        let mut db = (pb.y - p_curr.y).atan2(pb.x - p_curr.x) - back_angle;
                        while db <= 0.0 {
                            db += tau;
                        }
                        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .unwrap()
            };
            visited.insert((curr, nxt));
            prev = curr;
            curr = nxt;
        }

        if closed && loop_keys.len() >= 3 {
            let mut lp: Loop = loop_keys.into_iter().map(unsnap).collect();
            prune_collinear(&mut lp);
            if lp.len() >= 3 {
                result.push(lp);
            }
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

fn fmt_num(v: f64) -> String {
    let rounded = (v * 1000.0).round() / 1000.0;
    let clean = if rounded.abs() < 0.0005 { 0.0 } else { rounded };
    let s = format!("{clean:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

fn fmt_opacity(v: f32) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".to_string() } else { s.to_string() }
}

fn format_tiny_skia_path_d(path: &tiny_skia::Path) -> String {
    let mut parts = Vec::new();
    for seg in path.segments() {
        match seg {
            tiny_skia::PathSegment::MoveTo(p) => {
                parts.push(format!("M {} {}", fmt_num(p.x as f64), fmt_num(p.y as f64)));
            }
            tiny_skia::PathSegment::LineTo(p) => {
                parts.push(format!("L {} {}", fmt_num(p.x as f64), fmt_num(p.y as f64)));
            }
            tiny_skia::PathSegment::QuadTo(p1, p2) => {
                parts.push(format!(
                    "Q {} {} {} {}",
                    fmt_num(p1.x as f64),
                    fmt_num(p1.y as f64),
                    fmt_num(p2.x as f64),
                    fmt_num(p2.y as f64)
                ));
            }
            tiny_skia::PathSegment::CubicTo(p1, p2, p3) => {
                parts.push(format!(
                    "C {} {} {} {} {} {}",
                    fmt_num(p1.x as f64),
                    fmt_num(p1.y as f64),
                    fmt_num(p2.x as f64),
                    fmt_num(p2.y as f64),
                    fmt_num(p3.x as f64),
                    fmt_num(p3.y as f64)
                ));
            }
            tiny_skia::PathSegment::Close => {
                parts.push("Z".to_string());
            }
        }
    }
    parts.join(" ")
}

fn vec_norm(x: f64, y: f64) -> (f64, f64) {
    let l = (x * x + y * y).sqrt();
    if l <= 1e-12 { (0.0, 0.0) } else { (x / l, y / l) }
}

fn fit_cubic_chain(pts: &[Pt], t_start: (f64, f64), t_end: (f64, f64), tol: f64, out: &mut Vec<String>) {
    let n = pts.len();
    if n <= 1 {
        return;
    }
    let p0 = pts[0];
    let p3 = pts[n - 1];
    if n == 2 {
        out.push(format!("L {} {}", fmt_num(p3.x), fmt_num(p3.y)));
        return;
    }

    // Chord-length parameterization.
    let mut u = vec![0.0_f64; n];
    for i in 1..n {
        let d = ((pts[i].x - pts[i - 1].x).powi(2) + (pts[i].y - pts[i - 1].y).powi(2)).sqrt();
        u[i] = u[i - 1] + d;
    }
    let total = u[n - 1];
    if total <= 1e-9 {
        return;
    }
    for v in &mut u {
        *v /= total;
    }

    // Schneider least-squares fit for alpha1, alpha2.
    let (mut c00, mut c01, mut c11, mut x0, mut x1) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for i in 0..n {
        let t = u[i];
        let mt = 1.0 - t;
        let b0 = mt * mt * mt;
        let b1 = 3.0 * mt * mt * t;
        let b2 = 3.0 * mt * t * t;
        let b3 = t * t * t;
        let a1x = t_start.0 * b1;
        let a1y = t_start.1 * b1;
        let a2x = t_end.0 * b2;
        let a2y = t_end.1 * b2;
        c00 += a1x * a1x + a1y * a1y;
        c01 += a1x * a2x + a1y * a2y;
        c11 += a2x * a2x + a2y * a2y;
        let tmpx = pts[i].x - (p0.x * (b0 + b1) + p3.x * (b2 + b3));
        let tmpy = pts[i].y - (p0.y * (b0 + b1) + p3.y * (b2 + b3));
        x0 += a1x * tmpx + a1y * tmpy;
        x1 += a2x * tmpx + a2y * tmpy;
    }
    let det = c00 * c11 - c01 * c01;
    let chord = ((p3.x - p0.x).powi(2) + (p3.y - p0.y).powi(2)).sqrt();
    let (mut alpha1, mut alpha2) = if det.abs() > 1e-12 {
        ((x0 * c11 - x1 * c01) / det, (c00 * x1 - c01 * x0) / det)
    } else {
        (chord / 3.0, chord / 3.0)
    };
    if alpha1 < 1e-6 * chord || alpha2 < 1e-6 * chord {
        alpha1 = chord / 3.0;
        alpha2 = chord / 3.0;
    }

    let p1 = Pt { x: p0.x + t_start.0 * alpha1, y: p0.y + t_start.1 * alpha1 };
    let p2 = Pt { x: p3.x + t_end.0 * alpha2, y: p3.y + t_end.1 * alpha2 };

    // Measure max error against the fitted cubic.
    let mut max_err = 0.0_f64;
    let mut split_idx = n / 2;
    for i in 1..(n - 1) {
        let t = u[i];
        let mt = 1.0 - t;
        let bx = mt * mt * mt * p0.x + 3.0 * mt * mt * t * p1.x + 3.0 * mt * t * t * p2.x + t * t * t * p3.x;
        let by = mt * mt * mt * p0.y + 3.0 * mt * mt * t * p1.y + 3.0 * mt * t * t * p2.y + t * t * t * p3.y;
        let err = ((pts[i].x - bx).powi(2) + (pts[i].y - by).powi(2)).sqrt();
        if err > max_err {
            max_err = err;
            split_idx = i;
        }
    }

    // Check if a straight line already satisfies tolerance.
    let line_err = pts[1..(n - 1)]
        .iter()
        .map(|&p| dist_point_to_line_sq(p, p0, p3).sqrt())
        .fold(0.0_f64, f64::max);
    if line_err <= tol {
        out.push(format!("L {} {}", fmt_num(p3.x), fmt_num(p3.y)));
        return;
    }

    if max_err <= tol || n <= 4 {
        out.push(format!(
            "C {} {} {} {} {} {}",
            fmt_num(p1.x),
            fmt_num(p1.y),
            fmt_num(p2.x),
            fmt_num(p2.y),
            fmt_num(p3.x),
            fmt_num(p3.y)
        ));
        return;
    }

    let t_mid = vec_norm(
        pts[split_idx + 1].x - pts[split_idx - 1].x,
        pts[split_idx + 1].y - pts[split_idx - 1].y,
    );
    let t_mid_rev = (-t_mid.0, -t_mid.1);
    fit_cubic_chain(&pts[..=split_idx], t_start, t_mid_rev, tol, out);
    fit_cubic_chain(&pts[split_idx..], t_mid, t_end, tol, out);
}

fn format_loops_d(loops: &[Loop]) -> String {
    let mut all_parts = Vec::new();
    let cos_corner = (20.0_f64.to_radians()).cos();
    let tol = 0.006_f64;

    for lp in loops {
        let n = lp.len();
        if n < 3 {
            continue;
        }
        // Identify sharp corner vertices.
        let mut corners = Vec::new();
        for i in 0..n {
            let prev = lp[(i + n - 1) % n];
            let curr = lp[i];
            let nxt = lp[(i + 1) % n];
            let (ux, uy) = vec_norm(curr.x - prev.x, curr.y - prev.y);
            let (vx, vy) = vec_norm(nxt.x - curr.x, nxt.y - curr.y);
            let dot = ux * vx + uy * vy;
            if dot < cos_corner {
                corners.push(i);
            }
        }

        let mut parts = Vec::new();
        if corners.is_empty() {
            // Smooth closed loop (e.g., circle): split at 4 cardinal extremes.
            let mut split_pts = [0usize; 4];
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for (i, p) in lp.iter().enumerate() {
                if p.x < min_x { min_x = p.x; split_pts[0] = i; }
                if p.y < min_y { min_y = p.y; split_pts[1] = i; }
                if p.x > max_x { max_x = p.x; split_pts[2] = i; }
                if p.y > max_y { max_y = p.y; split_pts[3] = i; }
            }
            let mut uniq: Vec<usize> = split_pts.into_iter().collect();
            uniq.sort_unstable();
            uniq.dedup();
            corners = uniq;
        }

        let start = corners[0];
        parts.push(format!("M {} {}", fmt_num(lp[start].x), fmt_num(lp[start].y)));
        for c_idx in 0..corners.len() {
            let a = corners[c_idx];
            let b = corners[(c_idx + 1) % corners.len()];
            let mut chain = Vec::new();
            let mut i = a;
            loop {
                chain.push(lp[i]);
                if i == b && chain.len() > 1 {
                    break;
                }
                i = (i + 1) % n;
                if chain.len() > n + 1 {
                    break;
                }
            }
            if chain.len() >= 2 {
                let t0 = vec_norm(chain[1].x - chain[0].x, chain[1].y - chain[0].y);
                let last = chain.len() - 1;
                let t1 = vec_norm(chain[last - 1].x - chain[last].x, chain[last - 1].y - chain[last].y);
                fit_cubic_chain(&chain, t0, t1, tol, &mut parts);
            }
        }
        parts.push("Z".to_string());
        all_parts.push(parts.join(" "));
    }
    all_parts.join(" ")
}

fn loops_bbox(loops: &[Loop]) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for lp in loops {
        for p in lp {
            any = true;
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
    }
    any.then_some((min_x, min_y, max_x, max_y))
}

fn bbox_pair_overlaps(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    a.2 >= b.0 && b.2 >= a.0 && a.3 >= b.1 && b.3 >= a.1
}

fn collect_items(group: &usvg::Group, parent_opacity: f32, name: &str, out: &mut Vec<OutlineItem>) -> Result<(), String> {
    let g_opacity = parent_opacity * group.opacity().get();
    for node in group.children() {
        match node {
            usvg::Node::Group(sub) => collect_items(sub, g_opacity, name, out)?,
            usvg::Node::Path(p) => {
                if let Some(fill) = p.fill() {
                    let usvg::Paint::Color(c) = fill.paint() else {
                        return Err(format!("{name}: 扱えない fill paint"));
                    };
                    let color = hex_color(*c);
                    let raw_loops = flatten_path(p.data());
                    let even_odd = fill.rule() == usvg::FillRule::EvenOdd;
                    let (loops, exact_d) = if even_odd {
                        (boolean_op(&raw_loops, BoolMode::Simplify { even_odd: true }), None)
                    } else {
                        (raw_loops, Some(format_tiny_skia_path_d(p.data())))
                    };
                    if !loops.is_empty() {
                        out.push(OutlineItem {
                            color,
                            opacity: g_opacity * fill.opacity().get(),
                            loops,
                            exact_d,
                        });
                    }
                }
                if let Some(stroke) = p.stroke() {
                    let usvg::Paint::Color(c) = stroke.paint() else {
                        return Err(format!("{name}: 扱えない stroke paint"));
                    };
                    if stroke.dasharray().is_some() {
                        return Err(format!("{name}: 扱えない stroke-dasharray"));
                    }
                    let line_cap = match stroke.linecap() {
                        usvg::LineCap::Butt => tiny_skia::LineCap::Butt,
                        usvg::LineCap::Round => tiny_skia::LineCap::Round,
                        usvg::LineCap::Square => tiny_skia::LineCap::Square,
                    };
                    let line_join = match stroke.linejoin() {
                        usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => {
                            tiny_skia::LineJoin::Miter
                        }
                        usvg::LineJoin::Round => tiny_skia::LineJoin::Round,
                        usvg::LineJoin::Bevel => tiny_skia::LineJoin::Bevel,
                    };
                    let ts_stroke = tiny_skia::Stroke {
                        width: stroke.width().get(),
                        miter_limit: stroke.miterlimit().get(),
                        line_cap,
                        line_join,
                        dash: None,
                    };
                    if let Some(stroked) = p.data().stroke(&ts_stroke, STROKE_RESOLUTION_SCALE) {
                        let raw_loops = flatten_path(&stroked);
                        let exact_d = Some(format_tiny_skia_path_d(&stroked));
                        if !raw_loops.is_empty() {
                            out.push(OutlineItem {
                                color: hex_color(*c),
                                opacity: g_opacity * stroke.opacity().get(),
                                loops: raw_loops,
                                exact_d,
                            });
                        }
                    }
                }
            }
            _ => return Err(format!("{name}: 扱えない usvg ノード")),
        }
    }
    Ok(())
}

/// Convert a `*-dark.svg` tray icon to a fill-only `*-symbolic.svg`.
pub fn convert_symbol(src: &Path, dst: &Path) -> Result<(), String> {
    let src_name = src
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| src.display().to_string());
    let text = fs::read_to_string(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    validate_input_xml(&src_name, &text)?;

    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_data(text.as_bytes(), &opt)
        .map_err(|e| format!("{src_name}: SVG parse error: {e}"))?;

    let mut items = Vec::new();
    collect_items(tree.root(), 1.0, &src_name, &mut items)?;

    let mut glyph_idx = Vec::new();
    let mut accent_idx = Vec::new();
    let mut gap_idx = Vec::new();
    let mut unknown = BTreeSet::new();

    for (i, item) in items.iter().enumerate() {
        match item.color.as_str() {
            GLYPH => glyph_idx.push(i),
            ACCENT => accent_idx.push(i),
            GAP => gap_idx.push(i),
            other => {
                unknown.insert(other.to_string());
            }
        }
    }

    if !unknown.is_empty() {
        let list: Vec<String> = unknown.into_iter().collect();
        return Err(format!("{src_name}: 役割の分からない色 {list:?}"));
    }
    if glyph_idx.is_empty() {
        return Err(format!("{src_name}: 記号本体 ({GLYPH}) が無い"));
    }
    if !gap_idx.is_empty() && accent_idx.is_empty() {
        return Err(format!(
            "{src_name}: 縁取り ({GAP}) があるのに注意の印 ({ACCENT}) が無い"
        ));
    }

    if !accent_idx.is_empty() {
        let max_g = *glyph_idx.iter().max().unwrap();
        let min_a = *accent_idx.iter().min().unwrap();
        if max_g > min_a {
            return Err(format!("{src_name}: 注意の印より後に記号がある"));
        }
    }
    if !gap_idx.is_empty() {
        let max_a = *accent_idx.iter().max().unwrap();
        let min_gap = *gap_idx.iter().min().unwrap();
        if max_a > min_gap {
            return Err(format!("{src_name}: 縁取りより後に注意の印がある"));
        }
    }

    if !gap_idx.is_empty() {
        let gap_groups: Vec<Vec<Loop>> = gap_idx.iter().map(|&i| items[i].loops.clone()).collect();
        let mut glyph_holes = gap_groups.clone();
        for &i in &accent_idx {
            glyph_holes.push(items[i].loops.clone());
        }
        let glyph_hole_bboxes: Vec<_> = glyph_holes.iter().filter_map(|g| loops_bbox(g)).collect();
        let gap_bboxes: Vec<_> = gap_groups.iter().filter_map(|g| loops_bbox(g)).collect();
        for &i in &glyph_idx {
            if let Some(ib) = loops_bbox(&items[i].loops) {
                if glyph_hole_bboxes.iter().any(|&hb| bbox_pair_overlaps(ib, hb)) {
                    items[i].loops = boolean_op(
                        &items[i].loops,
                        BoolMode::DifferenceMulti {
                            hole_groups: &glyph_holes,
                        },
                    );
                    items[i].exact_d = None;
                }
            }
        }
        for &i in &accent_idx {
            if let Some(ib) = loops_bbox(&items[i].loops) {
                if gap_bboxes.iter().any(|&hb| bbox_pair_overlaps(ib, hb)) {
                    items[i].loops = boolean_op(
                        &items[i].loops,
                        BoolMode::DifferenceMulti {
                            hole_groups: &gap_groups,
                        },
                    );
                    items[i].exact_d = None;
                }
            }
        }
    }

    let mut xml = String::new();
    xml.push_str("<?xml version='1.0' encoding='UTF-8'?>\n");
    xml.push_str(&format!(
        "<svg xmlns=\"{SVG_NS}\" width=\"16\" height=\"16\" viewBox=\"{VIEWBOX}\">\n"
    ));
    xml.push_str(&format!(
        "  <!-- {src_name} から ringo-build-tool symbolize が作った。手で直さず元の絵を直すこと。 -->\n"
    ));
    xml.push_str("  <defs/>\n");
    xml.push_str("  <g>\n");

    for item in &items {
        if item.color == GAP || item.loops.is_empty() {
            continue;
        }
        let d = item
            .exact_d
            .clone()
            .unwrap_or_else(|| format_loops_d(&item.loops));
        if d.is_empty() {
            continue;
        }
        xml.push_str(&format!("    <path d=\"{d}\" fill=\"{}\"", item.color));
        if item.opacity < 0.999 {
            xml.push_str(&format!(" opacity=\"{}\"", fmt_opacity(item.opacity)));
        }
        if item.color == ACCENT {
            xml.push_str(" class=\"warning\"");
        }
        xml.push_str("/>\n");
    }

    xml.push_str("  </g>\n");
    xml.push_str("</svg>\n");

    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
        }
    }
    fs::write(dst, xml).map_err(|e| format!("write {}: {e}", dst.display()))
}

// ---------------------------------------------------------------------------
// St symbolic wrapper & visual comparison
// ---------------------------------------------------------------------------

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn st_wrap(svg_bytes: &[u8], fg: &str, warning: &str, size: u32) -> Vec<u8> {
    let data = base64_encode(svg_bytes);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n\
<svg version=\"1.1\"\n\
     xmlns=\"http://www.w3.org/2000/svg\"\n\
     xmlns:xi=\"http://www.w3.org/2001/XInclude\"\n\
     width=\"{size}\"\n\
     height=\"{size}\">\n\
  <style type=\"text/css\">\n\
    rect,path,ellipse,circle,polygon {{\n\
      fill: {fg} !important;\n\
    }}\n\
    .warning {{\n\
      fill: {warning} !important;\n\
    }}\n\
    .error {{\n\
      fill: #cc0000 !important;\n\
    }}\n\
    .success {{\n\
      fill: #4e9a06 !important;\n\
    }}\n\
  </style>\n\
  <g opacity=\"1\" ><xi:include href=\"data:text/xml;base64,{data}\"/></g>\n\
</svg>"
    )
    .into_bytes()
}

fn render_rgb(svg_bytes: &[u8], size: u32, background: &str) -> Result<image::RgbImage, String> {
    let mut child = Command::new("rsvg-convert")
        .args([
            "--width",
            &size.to_string(),
            "--height",
            &size.to_string(),
            "--background-color",
            background,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn rsvg-convert: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(svg_bytes)
            .map_err(|e| format!("write rsvg-convert stdin: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("wait rsvg-convert: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "rsvg-convert failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let img = image::load_from_memory(&output.stdout)
        .map_err(|e| format!("decode rsvg-convert png: {e}"))?;
    Ok(img.into_rgb8())
}

/// Compare an original `*-dark.svg` against its St-wrapped `*-symbolic.svg`
/// at 16, 32, and 64 px on the `#252529` background.
pub fn compare_symbol(orig: &Path, symbolic: &Path) -> Result<(), String> {
    let sym_name = symbolic
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| symbolic.display().to_string());
    let orig_bytes = fs::read(orig).map_err(|e| format!("read {}: {e}", orig.display()))?;
    let sym_bytes = fs::read(symbolic).map_err(|e| format!("read {}: {e}", symbolic.display()))?;
    let wrapped = st_wrap(&sym_bytes, GLYPH, ACCENT, 16);

    for size in [16u32, 32, 64] {
        let a = render_rgb(&orig_bytes, size, GAP)?;
        let b = render_rgb(&wrapped, size, GAP)?;
        if a.dimensions() != b.dimensions() {
            return Err(format!(
                "{sym_name}: {size}px dimension mismatch {:?} vs {:?}",
                a.dimensions(),
                b.dimensions()
            ));
        }
        let mut sum: u64 = 0;
        let mut worst: u8 = 0;
        for (pa, pb) in a.pixels().zip(b.pixels()) {
            let d = pa[0]
                .abs_diff(pb[0])
                .max(pa[1].abs_diff(pb[1]))
                .max(pa[2].abs_diff(pb[2]));
            sum += d as u64;
            if d > worst {
                worst = d;
            }
        }
        let mean = (sum as f64) / ((size * size) as f64);
        if mean > 1.0 || worst > 64 {
            return Err(format!(
                "{sym_name}: {size}px で元の絵と違う (平均の差 {mean:.2}、最大 {worst})"
            ));
        }
        println!("{sym_name}: {size}px 平均の差 {mean:.2} 最大 {worst}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_loop(x0: f64, y0: f64, x1: f64, y1: f64) -> Loop {
        vec![
            Pt { x: x0, y: y0 },
            Pt { x: x1, y: y0 },
            Pt { x: x1, y: y1 },
            Pt { x: x0, y: y1 },
        ]
    }

    fn signed_area(lp: &[Pt]) -> f64 {
        let mut a = 0.0;
        for i in 0..lp.len() {
            let p0 = lp[i];
            let p1 = lp[(i + 1) % lp.len()];
            a += p0.x * p1.y - p1.x * p0.y;
        }
        0.5 * a
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn boolean_difference_cuts_inner_hole() {
        let outer = vec![rect_loop(0.0, 0.0, 10.0, 10.0)];
        let inner = vec![rect_loop(3.0, 3.0, 7.0, 7.0)];
        let out = boolean_op(
            &outer,
            BoolMode::DifferenceMulti {
                hole_groups: &[inner],
            },
        );
        assert_eq!(out.len(), 2);
        let total_area: f64 = out.iter().map(|lp| signed_area(lp)).sum();
        assert!((total_area - 84.0).abs() < 0.01, "area={total_area}");
    }

    #[test]
    fn boolean_difference_multi_unions_overlapping_holes() {
        let subj = vec![rect_loop(0.0, 0.0, 10.0, 10.0)];
        let h1 = vec![rect_loop(2.0, 2.0, 6.0, 6.0)];
        // Opposite winding on second overlapping hole should still cut out properly.
        let h2 = vec![vec![
            Pt { x: 4.0, y: 2.0 },
            Pt { x: 4.0, y: 6.0 },
            Pt { x: 8.0, y: 6.0 },
            Pt { x: 8.0, y: 2.0 },
        ]];
        let out = boolean_op(
            &subj,
            BoolMode::DifferenceMulti {
                hole_groups: &[h1, h2],
            },
        );
        let total_area: f64 = out.iter().map(|lp| signed_area(lp)).sum();
        // 100 - (6 * 4) = 76
        assert!((total_area - 76.0).abs() < 0.01, "area={total_area}");
    }

    #[test]
    fn convert_validates_viewbox_colors_and_paint_order() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("bad-dark.svg");
        let dst = td.path().join("bad-symbolic.svg");

        fs::write(
            &src,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><rect width=\"10\" height=\"10\" fill=\"#f5f5f7\"/></svg>",
        )
        .unwrap();
        assert!(convert_symbol(&src, &dst).unwrap_err().contains("viewBox"));

        fs::write(
            &src,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"><rect width=\"10\" height=\"10\" fill=\"#123456\"/></svg>",
        )
        .unwrap();
        assert!(convert_symbol(&src, &dst).unwrap_err().contains("#123456"));

        fs::write(
            &src,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"><circle cx=\"5\" cy=\"5\" r=\"2\" fill=\"#ff9f0a\"/><rect x=\"1\" y=\"1\" width=\"4\" height=\"4\" fill=\"#f5f5f7\"/></svg>",
        )
        .unwrap();
        assert!(convert_symbol(&src, &dst).unwrap_err().contains("注意の印より後"));

        fs::write(
            &src,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"><rect x=\"2\" y=\"2\" width=\"10\" height=\"10\" fill=\"none\" stroke=\"#f5f5f7\" stroke-width=\"1.2\"/><circle cx=\"12\" cy=\"4\" r=\"1.45\" fill=\"#ff9f0a\" stroke=\"#252529\" stroke-width=\".55\"/></svg>",
        )
        .unwrap();
        convert_symbol(&src, &dst).unwrap();
        let out_xml = fs::read_to_string(&dst).unwrap();
        assert!(out_xml.contains("<defs/>"));
        assert!(out_xml.contains("class=\"warning\""));
        assert!(!out_xml.contains("stroke"));
        assert!(!out_xml.contains("fill=\"none\""));
    }
}
