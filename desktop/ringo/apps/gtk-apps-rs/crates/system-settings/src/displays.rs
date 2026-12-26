//! Display resolution, refresh rate, rotation, primary, and multi-monitor layout
//! via `org.gnome.Mutter.DisplayConfig`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::f64::consts::PI;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use glib::clone;

use crate::helpers;

const BUS_NAME: &str = "org.gnome.Mutter.DisplayConfig";
const BUS_PATH: &str = "/org/gnome/Mutter/DisplayConfig";

pub const PERSISTENT: u32 = 2;
pub const MAX_SUPPORTED_MONITORS: usize = 4;

const TRANSFORMS: &[(u32, &str)] = &[
    (0, "標準"),
    (1, "90° 回転"),
    (2, "180° 回転"),
    (3, "270° 回転"),
];

pub type MonitorSpec = (String, String, String, String);
pub type ModeTuple = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, glib::Variant>,
);
pub type RawMonitor = (MonitorSpec, Vec<ModeTuple>, HashMap<String, glib::Variant>);
pub type RawLogical = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<MonitorSpec>,
    HashMap<String, glib::Variant>,
);
pub type DisplayState = (
    u32,
    Vec<RawMonitor>,
    Vec<RawLogical>,
    HashMap<String, glib::Variant>,
);

pub type ApplyLogicalItem = (i32, i32, f64, u32, bool, Vec<(String, String)>);

#[derive(Clone, Debug)]
pub struct PreviewRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub name: String,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutMonitor {
    pub connector: String,
    pub display_name: String,
    pub index: usize,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
    pub mode_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapGuide {
    Vertical(i32),
    Horizontal(i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapResult {
    pub x: i32,
    pub y: i32,
    pub guides: Vec<SnapGuide>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportTransform {
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub min_x: f64,
    pub min_y: f64,
}

fn session_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()
}

pub fn get_state() -> Option<DisplayState> {
    let bus = session_bus()?;
    let res = bus
        .call_sync(
            Some(BUS_NAME),
            BUS_PATH,
            BUS_NAME,
            "GetCurrentState",
            None,
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
        )
        .ok()?;
    res.get::<DisplayState>()
}

fn modes_of<'a>(monitors: &'a [RawMonitor], connector: &str) -> &'a [ModeTuple] {
    monitors
        .iter()
        .find(|(spec, _, _)| spec.0 == connector)
        .map(|(_, modes, _)| modes.as_slice())
        .unwrap_or(&[])
}

fn current_mode(modes: &[ModeTuple]) -> Option<&ModeTuple> {
    modes.iter().find(|mode| {
        mode.6
            .get("is-current")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
    })
}

pub fn resolutions(modes: &[ModeTuple]) -> Vec<(i32, i32)> {
    let mut seen: BTreeSet<(i32, i32)> = BTreeSet::new();
    for m in modes {
        seen.insert((m.1, m.2));
    }
    let mut out: Vec<(i32, i32)> = seen.into_iter().collect();
    out.sort_by(|a, b| (b.0 as i64 * b.1 as i64).cmp(&(a.0 as i64 * a.1 as i64)));
    out
}

pub fn rates_for(modes: &[ModeTuple], width: i32, height: i32) -> Vec<f64> {
    let mut seen: HashMap<i64, f64> = HashMap::new();
    for m in modes {
        if m.1 == width && m.2 == height {
            let key = (m.3 * 100.0).round() as i64;
            seen.entry(key).or_insert(m.3);
        }
    }
    let mut keys: Vec<(i64, f64)> = seen.into_iter().collect();
    keys.sort_by(|a, b| b.0.cmp(&a.0));
    keys.into_iter().map(|(_, v)| v).collect()
}

pub fn find_mode(modes: &[ModeTuple], width: i32, height: i32, rate: f64) -> Option<String> {
    let mut best: Option<&str> = None;
    for m in modes {
        if m.1 == width && m.2 == height {
            if (m.3 - rate).abs() < 0.01 {
                return Some(m.0.clone());
            }
            if best.is_none() {
                best = Some(m.0.as_str());
            }
        }
    }
    best.map(|s| s.to_string())
}

pub fn apply_config(logical: &[ApplyLogicalItem], method: u32) -> Option<String> {
    let state = get_state()?;
    let serial = state.0;
    let payload: Vec<(
        i32,
        i32,
        f64,
        u32,
        bool,
        Vec<(String, String, HashMap<String, glib::Variant>)>,
    )> = logical
        .iter()
        .map(|(x, y, scale, transform, primary, mons)| {
            let infos = mons
                .iter()
                .map(|(conn, mode_id)| (conn.clone(), mode_id.clone(), HashMap::new()))
                .collect();
            (*x, *y, *scale, *transform, *primary, infos)
        })
        .collect();

    let Some(bus) = session_bus() else {
        return Some("コンポジタ (ringo-shell) に接続できない".to_string());
    };
    let params = (
        serial,
        method,
        payload,
        HashMap::<String, glib::Variant>::new(),
    )
        .to_variant();
    if let Err(err) = bus.call_sync(
        Some(BUS_NAME),
        BUS_PATH,
        BUS_NAME,
        "ApplyMonitorsConfig",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
    ) {
        return Some(helpers::dbus_short_error(&err));
    }
    None
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, radius: f64) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = radius.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

struct DragSession {
    idx: usize,
    start_mon_x: i32,
    start_mon_y: i32,
    locked_vp: ViewportTransform,
    moved: bool,
}

fn label_of(connector: &str, monitors: &[RawMonitor]) -> String {
    for (spec, _, props) in monitors {
        if spec.0 == connector {
            if let Some(name) = props
                .get("display-name")
                .and_then(|v| v.get::<String>())
                .filter(|s| !s.is_empty())
            {
                return name;
            }
            if !spec.2.trim().is_empty() && spec.2 != "Unknown" {
                return spec.2.clone();
            }
            return connector.to_string();
        }
    }
    connector.to_string()
}

pub fn logical_size_scaled(
    connector: &str,
    scale: f64,
    transform: u32,
    monitors: &[RawMonitor],
) -> (i32, i32) {
    let (pw, ph) = current_mode(modes_of(monitors, connector))
        .map(|cur| (cur.1, cur.2))
        .unwrap_or((1920, 1080));
    let swapped = matches!(transform, 1 | 3 | 5 | 7);
    let (rw, rh) = if swapped { (ph, pw) } else { (pw, ph) };
    let sc = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (
        ((f64::from(rw)) / sc).round().max(1.0) as i32,
        ((f64::from(rh)) / sc).round().max(1.0) as i32,
    )
}

#[allow(dead_code)]
fn logical_size(connector: &str, transform: u32, monitors: &[RawMonitor]) -> (i32, i32) {
    logical_size_scaled(connector, 1.0, transform, monitors)
}

pub fn rects_overlap(
    ax: i32,
    ay: i32,
    aw: i32,
    ah: i32,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
) -> bool {
    ax < bx + bw && ax + aw > bx && ay < by + bh && ay + ah > by
}

pub fn rects_touch_edge(
    ax: i32,
    ay: i32,
    aw: i32,
    ah: i32,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
) -> bool {
    if rects_overlap(ax, ay, aw, ah, bx, by, bw, bh) {
        return false;
    }
    let touch_v = (ax + aw == bx || bx + bw == ax) && ay.max(by) < (ay + ah).min(by + bh);
    let touch_h = (ay + ah == by || by + bh == ay) && ax.max(bx) < (ax + aw).min(bx + bw);
    touch_v || touch_h
}

pub fn is_layout_connected(monitors: &[LayoutMonitor]) -> bool {
    if monitors.len() <= 1 {
        return true;
    }
    let mut visited = vec![false; monitors.len()];
    let mut queue = VecDeque::new();
    visited[0] = true;
    queue.push_back(0);
    let mut count = 1usize;
    while let Some(cur) = queue.pop_front() {
        let a = &monitors[cur];
        for (idx, b) in monitors.iter().enumerate() {
            if !visited[idx] && rects_touch_edge(a.x, a.y, a.w, a.h, b.x, b.y, b.w, b.h) {
                visited[idx] = true;
                count += 1;
                queue.push_back(idx);
            }
        }
    }
    count == monitors.len()
}

pub fn is_layout_valid(monitors: &[LayoutMonitor]) -> bool {
    for i in 0..monitors.len() {
        for j in (i + 1)..monitors.len() {
            let a = &monitors[i];
            let b = &monitors[j];
            if rects_overlap(a.x, a.y, a.w, a.h, b.x, b.y, b.w, b.h) {
                return false;
            }
        }
    }
    is_layout_connected(monitors)
}

pub fn normalize_layout(monitors: &mut [LayoutMonitor]) {
    if monitors.is_empty() {
        return;
    }
    let min_x = monitors.iter().map(|m| m.x).min().unwrap_or(0);
    let min_y = monitors.iter().map(|m| m.y).min().unwrap_or(0);
    for m in monitors {
        m.x -= min_x;
        m.y -= min_y;
    }
}

fn candidate_overlaps_others(
    monitors: &[LayoutMonitor],
    skip_idx: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> bool {
    monitors
        .iter()
        .enumerate()
        .any(|(i, o)| i != skip_idx && rects_overlap(x, y, w, h, o.x, o.y, o.w, o.h))
}

fn candidate_touches_any(
    monitors: &[LayoutMonitor],
    skip_idx: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> bool {
    monitors
        .iter()
        .enumerate()
        .any(|(i, o)| i != skip_idx && rects_touch_edge(x, y, w, h, o.x, o.y, o.w, o.h))
}

pub fn snap_dragged_monitor(
    monitors: &[LayoutMonitor],
    drag_idx: usize,
    raw_x: i32,
    raw_y: i32,
    align_threshold: i32,
) -> SnapResult {
    let Some(dragged) = monitors.get(drag_idx) else {
        return SnapResult {
            x: raw_x,
            y: raw_y,
            guides: Vec::new(),
        };
    };
    if monitors.len() <= 1 {
        return SnapResult {
            x: raw_x,
            y: raw_y,
            guides: Vec::new(),
        };
    }

    let dw = dragged.w;
    let dh = dragged.h;
    let others: Vec<(usize, &LayoutMonitor)> = monitors
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != drag_idx)
        .collect();

    let mut x_targets: Vec<i32> = Vec::with_capacity(others.len() * 5);
    let mut y_targets: Vec<i32> = Vec::with_capacity(others.len() * 5);
    for &(_, t) in &others {
        x_targets.push(t.x);
        x_targets.push(t.x + t.w - dw);
        x_targets.push(t.x + (t.w - dw) / 2);
        x_targets.push(t.x - dw);
        x_targets.push(t.x + t.w);

        y_targets.push(t.y);
        y_targets.push(t.y + t.h - dh);
        y_targets.push(t.y + (t.h - dh) / 2);
        y_targets.push(t.y - dh);
        y_targets.push(t.y + t.h);
    }

    let mut candidates: Vec<(i32, i32, bool)> = Vec::new();

    for &(_, o) in &others {
        let min_cy = 32.min(dh).min(o.h).max(1);
        let y_min = o.y - dh + min_cy;
        let y_max = o.y + o.h - min_cy;
        let clamped_y = raw_y.clamp(y_min, y_max);

        let mut ys_for_x = vec![(clamped_y, false)];
        if align_threshold > 0 {
            if let Some(&best_ty) = y_targets
                .iter()
                .filter(|&&ty| ty >= y_min && ty <= y_max && (ty - clamped_y).abs() <= align_threshold)
                .min_by_key(|&&ty| (ty - clamped_y).abs())
            {
                ys_for_x.push((best_ty, true));
            }
        }
        for fixed_x in [o.x - dw, o.x + o.w] {
            for &(cy, aligned) in &ys_for_x {
                candidates.push((fixed_x, cy, aligned));
            }
        }

        let min_cx = 32.min(dw).min(o.w).max(1);
        let x_min = o.x - dw + min_cx;
        let x_max = o.x + o.w - min_cx;
        let clamped_x = raw_x.clamp(x_min, x_max);

        let mut xs_for_y = vec![(clamped_x, false)];
        if align_threshold > 0 {
            if let Some(&best_tx) = x_targets
                .iter()
                .filter(|&&tx| tx >= x_min && tx <= x_max && (tx - clamped_x).abs() <= align_threshold)
                .min_by_key(|&&tx| (tx - clamped_x).abs())
            {
                xs_for_y.push((best_tx, true));
            }
        }
        for fixed_y in [o.y - dh, o.y + o.h] {
            for &(cx, aligned) in &xs_for_y {
                candidates.push((cx, fixed_y, aligned));
            }
        }
    }

    // 2-edge corner/pocket candidates across distinct monitor pairs (for 2x2 / L-corners).
    for i in 0..others.len() {
        for j in (i + 1)..others.len() {
            let o1 = others[i].1;
            let o2 = others[j].1;
            for cx in [o1.x - dw, o1.x + o1.w] {
                for cy in [o2.y - dh, o2.y + o2.h] {
                    if candidate_touches_any(monitors, drag_idx, cx, cy, dw, dh) {
                        candidates.push((cx, cy, true));
                    }
                }
            }
            for cx in [o2.x - dw, o2.x + o2.w] {
                for cy in [o1.y - dh, o1.y + o1.h] {
                    if candidate_touches_any(monitors, drag_idx, cx, cy, dw, dh) {
                        candidates.push((cx, cy, true));
                    }
                }
            }
        }
    }

    let mut best: Option<(i32, i32, i64, bool)> = None;
    for (cx, cy, aligned) in candidates {
        if candidate_overlaps_others(monitors, drag_idx, cx, cy, dw, dh) {
            continue;
        }
        if !candidate_touches_any(monitors, drag_idx, cx, cy, dw, dh) {
            continue;
        }
        let dx = i64::from(cx - raw_x);
        let dy = i64::from(cy - raw_y);
        let dist2 = dx * dx + dy * dy;
        // Slightly prefer magnet-aligned candidates when they are within threshold of raw cursor.
        let score = if aligned {
            dist2.saturating_sub(i64::from(align_threshold) * i64::from(align_threshold) / 2)
        } else {
            dist2
        };
        let replace = match best {
            None => true,
            Some((_, _, best_score, best_aligned)) => {
                score < best_score || (score == best_score && aligned && !best_aligned)
            }
        };
        if replace {
            best = Some((cx, cy, score, aligned));
        }
    }

    let (best_x, best_y) = best
        .map(|(x, y, _, _)| (x, y))
        .unwrap_or((dragged.x, dragged.y));

    let mut guides: Vec<SnapGuide> = Vec::new();
    let push_unique = |list: &mut Vec<SnapGuide>, g: SnapGuide| {
        if !list.contains(&g) {
            list.push(g);
        }
    };
    for &(_, t) in &others {
        if best_x == t.x || best_x + dw == t.x {
            push_unique(&mut guides, SnapGuide::Vertical(t.x));
        }
        if best_x == t.x + t.w || best_x + dw == t.x + t.w {
            push_unique(&mut guides, SnapGuide::Vertical(t.x + t.w));
        }
        if best_x == t.x + (t.w - dw) / 2 {
            push_unique(&mut guides, SnapGuide::Vertical(t.x + t.w / 2));
        }
        if best_y == t.y || best_y + dh == t.y {
            push_unique(&mut guides, SnapGuide::Horizontal(t.y));
        }
        if best_y == t.y + t.h || best_y + dh == t.y + t.h {
            push_unique(&mut guides, SnapGuide::Horizontal(t.y + t.h));
        }
        if best_y == t.y + (t.h - dh) / 2 {
            push_unique(&mut guides, SnapGuide::Horizontal(t.y + t.h / 2));
        }
    }

    SnapResult {
        x: best_x,
        y: best_y,
        guides,
    }
}

pub fn repair_connectivity(monitors: &mut [LayoutMonitor], anchor_idx: usize) {
    let n = monitors.len();
    if n <= 1 {
        return;
    }
    let anchor = anchor_idx.min(n - 1);

    for _ in 0..n {
        let mut comp_a = vec![false; n];
        let mut queue = VecDeque::new();
        comp_a[anchor] = true;
        queue.push_back(anchor);
        let mut visited_count = 1usize;

        while let Some(cur) = queue.pop_front() {
            let a = &monitors[cur];
            for idx in 0..n {
                if !comp_a[idx] {
                    let b = &monitors[idx];
                    if rects_touch_edge(a.x, a.y, a.w, a.h, b.x, b.y, b.w, b.h) {
                        comp_a[idx] = true;
                        visited_count += 1;
                        queue.push_back(idx);
                    }
                }
            }
        }

        if visited_count == n {
            break;
        }

        let a_indices: Vec<usize> = (0..n).filter(|&i| comp_a[i]).collect();
        let b_indices: Vec<usize> = (0..n).filter(|&i| !comp_a[i]).collect();
        let mut best_shift: Option<(i32, i32, i64)> = None;

        for &bi in &b_indices {
            let b = &monitors[bi];
            for &ai in &a_indices {
                let a = &monitors[ai];
                let min_cy = 32.min(b.h).min(a.h).max(1);
                let y_min = a.y - b.h + min_cy;
                let y_max = a.y + a.h - min_cy;
                let clamped_by = b.y.clamp(y_min, y_max);

                let mut dy_opts = vec![clamped_by - b.y, a.y - b.y, a.y + a.h - b.h - b.y];
                if b.y >= y_min && b.y <= y_max {
                    dy_opts.push(0);
                }
                for dx in [a.x - (b.x + b.w), (a.x + a.w) - b.x] {
                    for &dy in &dy_opts {
                        if !shift_valid_between_groups(monitors, &a_indices, &b_indices, dx, dy) {
                            continue;
                        }
                        let dist2 = i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy);
                        if best_shift.is_none_or(|(_, _, bd)| dist2 < bd) {
                            best_shift = Some((dx, dy, dist2));
                        }
                    }
                }

                let min_cx = 32.min(b.w).min(a.w).max(1);
                let x_min = a.x - b.w + min_cx;
                let x_max = a.x + a.w - min_cx;
                let clamped_bx = b.x.clamp(x_min, x_max);

                let mut dx_opts = vec![clamped_bx - b.x, a.x - b.x, a.x + a.w - b.w - b.x];
                if b.x >= x_min && b.x <= x_max {
                    dx_opts.push(0);
                }
                for dy in [a.y - (b.y + b.h), (a.y + a.h) - b.y] {
                    for &dx in &dx_opts {
                        if !shift_valid_between_groups(monitors, &a_indices, &b_indices, dx, dy) {
                            continue;
                        }
                        let dist2 = i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy);
                        if best_shift.is_none_or(|(_, _, bd)| dist2 < bd) {
                            best_shift = Some((dx, dy, dist2));
                        }
                    }
                }
            }
        }

        if let Some((dx, dy, _)) = best_shift {
            for &bi in &b_indices {
                monitors[bi].x += dx;
                monitors[bi].y += dy;
            }
        } else {
            break;
        }
    }
}

fn shift_valid_between_groups(
    monitors: &[LayoutMonitor],
    a_indices: &[usize],
    b_indices: &[usize],
    dx: i32,
    dy: i32,
) -> bool {
    let mut touches = false;
    for &bi in b_indices {
        let b = &monitors[bi];
        let bx = b.x + dx;
        let by = b.y + dy;
        for &ai in a_indices {
            let a = &monitors[ai];
            if rects_overlap(bx, by, b.w, b.h, a.x, a.y, a.w, a.h) {
                return false;
            }
            if rects_touch_edge(bx, by, b.w, b.h, a.x, a.y, a.w, a.h) {
                touches = true;
            }
        }
    }
    touches
}

pub fn resolve_layout_after_resize(monitors: &mut [LayoutMonitor], resized_idx: usize) {
    if monitors.len() <= 1 || resized_idx >= monitors.len() {
        normalize_layout(monitors);
        return;
    }

    let anchor_cx = monitors[resized_idx].x + monitors[resized_idx].w / 2;
    let anchor_cy = monitors[resized_idx].y + monitors[resized_idx].h / 2;
    let mut others: Vec<usize> = (0..monitors.len()).filter(|&i| i != resized_idx).collect();
    others.sort_by_key(|&i| {
        let m = &monitors[i];
        let dx = i64::from(m.x + m.w / 2 - anchor_cx);
        let dy = i64::from(m.y + m.h / 2 - anchor_cy);
        (dx * dx + dy * dy, i)
    });

    let mut placed = vec![resized_idx];
    for k in others {
        let cur = monitors[k].clone();
        let overlaps_placed = placed.iter().any(|&p| {
            let pm = &monitors[p];
            rects_overlap(cur.x, cur.y, cur.w, cur.h, pm.x, pm.y, pm.w, pm.h)
        });
        if overlaps_placed {
            let mut best: Option<(i32, i32, i64)> = None;
            for &p in &placed {
                let pm = &monitors[p];
                let min_cy = 32.min(cur.h).min(pm.h).max(1);
                let cy_clamped = cur.y.clamp(pm.y - cur.h + min_cy, pm.y + pm.h - min_cy);
                let min_cx = 32.min(cur.w).min(pm.w).max(1);
                let cx_clamped = cur.x.clamp(pm.x - cur.w + min_cx, pm.x + pm.w - min_cx);
                let cands = [
                    (pm.x - cur.w, cy_clamped),
                    (pm.x + pm.w, cy_clamped),
                    (cx_clamped, pm.y - cur.h),
                    (cx_clamped, pm.y + pm.h),
                ];
                for (nx, ny) in cands {
                    let conflict = placed.iter().any(|&p2| {
                        let pm2 = &monitors[p2];
                        rects_overlap(nx, ny, cur.w, cur.h, pm2.x, pm2.y, pm2.w, pm2.h)
                    });
                    if conflict {
                        continue;
                    }
                    let dx = i64::from(nx - cur.x);
                    let dy = i64::from(ny - cur.y);
                    let dist2 = dx * dx + dy * dy;
                    if best.is_none_or(|(_, _, bd)| dist2 < bd) {
                        best = Some((nx, ny, dist2));
                    }
                }
            }
            if let Some((nx, ny, _)) = best {
                monitors[k].x = nx;
                monitors[k].y = ny;
            }
        }
        placed.push(k);
    }

    repair_connectivity(monitors, resized_idx);
    normalize_layout(monitors);
}

pub fn align_monitors_horizontally(monitors: &mut [LayoutMonitor]) {
    if monitors.is_empty() {
        return;
    }
    let mut order: Vec<usize> = (0..monitors.len()).collect();
    order.sort_by_key(|&i| (monitors[i].x, monitors[i].y, monitors[i].index));
    let max_h = monitors.iter().map(|m| m.h).max().unwrap_or(1080);
    let mut cur_x = 0;
    for idx in order {
        monitors[idx].x = cur_x;
        monitors[idx].y = (max_h - monitors[idx].h) / 2;
        cur_x += monitors[idx].w;
    }
    normalize_layout(monitors);
}

pub fn center_selected_monitor(monitors: &mut [LayoutMonitor], selected_idx: usize) -> bool {
    if monitors.len() < 2 || selected_idx >= monitors.len() {
        return false;
    }
    let sel = monitors[selected_idx].clone();
    let neighbor_idx = (0..monitors.len())
        .filter(|&i| i != selected_idx)
        .find(|&i| {
            let a = &monitors[i];
            rects_touch_edge(sel.x, sel.y, sel.w, sel.h, a.x, a.y, a.w, a.h)
        })
        .or_else(|| {
            (0..monitors.len())
                .filter(|&i| i != selected_idx)
                .min_by_key(|&i| {
                    let a = &monitors[i];
                    let dx = i64::from((sel.x + sel.w / 2) - (a.x + a.w / 2));
                    let dy = i64::from((sel.y + sel.h / 2) - (a.y + a.h / 2));
                    dx * dx + dy * dy
                })
        });
    let Some(n_idx) = neighbor_idx else {
        return false;
    };
    let anchor = monitors[n_idx].clone();
    let (target_x, target_y) = if sel.x + sel.w <= anchor.x {
        (anchor.x - sel.w, anchor.y + (anchor.h - sel.h) / 2)
    } else if sel.x >= anchor.x + anchor.w {
        (anchor.x + anchor.w, anchor.y + (anchor.h - sel.h) / 2)
    } else if sel.y + sel.h <= anchor.y {
        (anchor.x + (anchor.w - sel.w) / 2, anchor.y - sel.h)
    } else {
        (anchor.x + (anchor.w - sel.w) / 2, anchor.y + anchor.h)
    };

    let snapped = snap_dragged_monitor(monitors, selected_idx, target_x, target_y, 24);
    monitors[selected_idx].x = snapped.x;
    monitors[selected_idx].y = snapped.y;
    repair_connectivity(monitors, selected_idx);
    normalize_layout(monitors);
    true
}

pub fn compute_viewport(
    monitors: &[LayoutMonitor],
    canvas_w: f64,
    canvas_h: f64,
) -> ViewportTransform {
    if monitors.is_empty() || canvas_w <= 0.0 || canvas_h <= 0.0 {
        return ViewportTransform {
            scale: 0.1,
            offset_x: 16.0,
            offset_y: 16.0,
            min_x: 0.0,
            min_y: 0.0,
        };
    }
    let min_x = f64::from(monitors.iter().map(|m| m.x).min().unwrap_or(0));
    let min_y = f64::from(monitors.iter().map(|m| m.y).min().unwrap_or(0));
    let max_x = f64::from(monitors.iter().map(|m| m.x + m.w).max().unwrap_or(1));
    let max_y = f64::from(monitors.iter().map(|m| m.y + m.h).max().unwrap_or(1));
    let max_w = f64::from(monitors.iter().map(|m| m.w).max().unwrap_or(1920));
    let max_h = f64::from(monitors.iter().map(|m| m.h).max().unwrap_or(1080));
    let span_x = (max_x - min_x).max(1.0);
    let span_y = (max_y - min_y).max(1.0);

    let pad_w = max_w * 0.6;
    let pad_h = max_h * 0.8;
    let scale_x = (canvas_w - 24.0).max(16.0) / (span_x + pad_w).max(1.0);
    let scale_y = (canvas_h - 24.0).max(16.0) / (span_y + pad_h).max(1.0);
    let scale = scale_x.min(scale_y);
    let offset_x = (canvas_w - span_x * scale) / 2.0;
    let offset_y = (canvas_h - span_y * scale) / 2.0;
    ViewportTransform {
        scale,
        offset_x,
        offset_y,
        min_x,
        min_y,
    }
}

pub fn hit_test_monitor(
    monitors: &[LayoutMonitor],
    vp: &ViewportTransform,
    px: f64,
    py: f64,
    priority_idx: Option<usize>,
) -> Option<usize> {
    let contains = |m: &LayoutMonitor| -> bool {
        let rx = vp.offset_x + (f64::from(m.x) - vp.min_x) * vp.scale;
        let ry = vp.offset_y + (f64::from(m.y) - vp.min_y) * vp.scale;
        let rw = (f64::from(m.w) * vp.scale).max(16.0);
        let rh = (f64::from(m.h) * vp.scale).max(16.0);
        px >= rx - 2.0 && px <= rx + rw + 2.0 && py >= ry - 2.0 && py <= ry + rh + 2.0
    };
    if let Some(p) = priority_idx {
        if let Some(m) = monitors.get(p) {
            if contains(m) {
                return Some(p);
            }
        }
    }
    monitors.iter().enumerate().rev().find(|(_, m)| contains(m)).map(|(i, _)| i)
}

fn draw_monitor_tile(
    cr: &cairo::Context,
    m: &LayoutMonitor,
    vp: &ViewportTransform,
    dark: bool,
    selected: bool,
    hovered: bool,
    dragging: bool,
) {
    let rx = vp.offset_x + (f64::from(m.x) - vp.min_x) * vp.scale + 1.5;
    let ry = vp.offset_y + (f64::from(m.y) - vp.min_y) * vp.scale + 1.5;
    let rw = (f64::from(m.w) * vp.scale - 3.0).max(16.0);
    let rh = (f64::from(m.h) * vp.scale - 3.0).max(16.0);

    // Drop shadow
    let shadow_alpha = if dragging {
        if dark { 0.52 } else { 0.28 }
    } else if dark {
        0.34
    } else {
        0.14
    };
    let shadow_dy = if dragging { 4.0 } else { 1.5 };
    cr.set_source_rgba(0.0, 0.0, 0.0, shadow_alpha);
    rounded_rect(cr, rx, ry + shadow_dy, rw, rh, 7.0);
    let _ = cr.fill();

    // Display surface fill (clipped for top menu bar on primary)
    let _ = cr.save();
    rounded_rect(cr, rx, ry, rw, rh, 7.0);
    cr.clip();

    let grad = cairo::LinearGradient::new(rx, ry, rx, ry + rh);
    if m.primary {
        grad.add_color_stop_rgb(0.0, 0.28, 0.58, 0.96);
        grad.add_color_stop_rgb(1.0, 0.14, 0.41, 0.84);
    } else if dark {
        grad.add_color_stop_rgb(0.0, 0.30, 0.32, 0.38);
        grad.add_color_stop_rgb(1.0, 0.21, 0.23, 0.28);
    } else {
        grad.add_color_stop_rgb(0.0, 0.84, 0.86, 0.91);
        grad.add_color_stop_rgb(1.0, 0.74, 0.77, 0.83);
    }
    let _ = cr.set_source(&grad);
    cr.rectangle(rx, ry, rw, rh);
    let _ = cr.fill();

    if m.primary {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
        cr.rectangle(rx, ry, rw, 5.5_f64.min(rh * 0.16));
        let _ = cr.fill();
    }
    let _ = cr.restore();

    // Border rim (selection / hover highlight)
    rounded_rect(cr, rx + 0.5, ry + 0.5, rw - 1.0, rh - 1.0, 6.5);
    if selected || dragging {
        if m.primary {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
        } else {
            cr.set_source_rgba(0.26, 0.62, 0.98, 0.95);
        }
        cr.set_line_width(2.2);
    } else if hovered {
        if dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.48);
        } else {
            cr.set_source_rgba(0.15, 0.42, 0.86, 0.65);
        }
        cr.set_line_width(1.6);
    } else if m.primary {
        cr.set_source_rgba(1.0, 1.0, 1.0, if dark { 0.38 } else { 0.55 });
        cr.set_line_width(1.25);
    } else if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
        cr.set_line_width(1.25);
    } else {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.18);
        cr.set_line_width(1.25);
    }
    let _ = cr.stroke();

    // Number badge (1..N) in top-left corner
    let badge_top = ry + if m.primary { 8.0 } else { 5.0 };
    if rw > 32.0 && rh > 26.0 {
        let bx = rx + 6.0;
        let by = badge_top;
        let br = 8.0;
        cr.new_sub_path();
        cr.arc(bx + br, by + br, br, 0.0, 2.0 * PI);
        cr.close_path();
        if m.primary {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.26);
        } else if dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
        } else {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.16);
        }
        let _ = cr.fill();

        let num_str = format!("{}", m.index + 1);
        cr.select_font_face("sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        cr.set_font_size(10.0);
        if let Ok(ext) = cr.text_extents(&num_str) {
            if m.primary || dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.85);
            }
            cr.move_to(
                bx + br - ext.width() / 2.0 - ext.x_bearing(),
                by + br - ext.height() / 2.0 - ext.y_bearing(),
            );
            let _ = cr.show_text(&num_str);
        }
    }

    // Display name & logical dimensions
    if rh > 24.0 && rw > 36.0 {
        let text_color = if m.primary || dark {
            (1.0, 1.0, 1.0, 0.95)
        } else {
            (0.0, 0.0, 0.0, 0.84)
        };
        let sub_color = if m.primary || dark {
            (1.0, 1.0, 1.0, 0.72)
        } else {
            (0.0, 0.0, 0.0, 0.60)
        };

        cr.select_font_face("sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        cr.set_font_size(10.5);
        let max_text_w = (rw - 14.0).max(8.0);
        let mut label = m.display_name.clone();
        while !label.is_empty() {
            if let Ok(ext) = cr.text_extents(&label) {
                if ext.width() <= max_text_w {
                    break;
                }
            }
            label.pop();
        }
        if label.len() < m.display_name.len() && label.chars().count() > 2 {
            label.pop();
            label.push('…');
        }

        let show_sub = rh > 42.0 && rw > 56.0;
        let center_y_shift = if show_sub { -5.5 } else { 0.0 } + if m.primary { 2.5 } else { 0.0 };

        if !label.is_empty() {
            if let Ok(ext) = cr.text_extents(&label) {
                cr.set_source_rgba(text_color.0, text_color.1, text_color.2, text_color.3);
                cr.move_to(
                    rx + (rw - ext.width()) / 2.0 - ext.x_bearing(),
                    ry + rh / 2.0 - ext.height() / 2.0 - ext.y_bearing() + center_y_shift,
                );
                let _ = cr.show_text(&label);
            }
        }

        if show_sub {
            let sub = if dragging {
                format!("({}, {})", m.x, m.y)
            } else {
                format!("{} × {}", m.w, m.h)
            };
            cr.select_font_face("sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
            cr.set_font_size(9.0);
            if let Ok(ext) = cr.text_extents(&sub) {
                if ext.width() <= max_text_w {
                    cr.set_source_rgba(sub_color.0, sub_color.1, sub_color.2, sub_color.3);
                    cr.move_to(
                        rx + (rw - ext.width()) / 2.0 - ext.x_bearing(),
                        ry + rh / 2.0 - ext.height() / 2.0 - ext.y_bearing()
                            + 8.5
                            + if m.primary { 2.5 } else { 0.0 },
                    );
                    let _ = cr.show_text(&sub);
                }
            }
        }
    }
}

pub fn read_placement(
    bx: i32,
    by: i32,
    bw: i32,
    _bh: i32,
    ox: i32,
    oy: i32,
    ow: i32,
    oh: i32,
) -> (&'static str, i32) {
    if ox >= bx + bw {
        ("right", oy - by)
    } else if ox + ow <= bx {
        ("left", oy - by)
    } else if oy + oh <= by {
        ("top", ox - bx)
    } else {
        ("bottom", ox - bx)
    }
}

pub fn compute_placement_positions(
    side: &str,
    shift: i32,
    bw: i32,
    bh: i32,
    ow: i32,
    oh: i32,
) -> ((i32, i32), (i32, i32)) {
    let base_pos = (0, 0);
    let other_pos = match side {
        "right" => (bw, shift),
        "left" => (-ow, shift),
        "top" => (shift, -oh),
        _ => (shift, bh),
    };
    let min_x = base_pos.0.min(other_pos.0);
    let min_y = base_pos.1.min(other_pos.1);
    (
        (base_pos.0 - min_x, base_pos.1 - min_y),
        (other_pos.0 - min_x, other_pos.1 - min_y),
    )
}

struct DisplaysState {
    root: gtk::Box,
    page: RefCell<Option<adw::PreferencesPage>>,
    rebuilding: Cell<bool>,
}

fn night_light_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings("org.gnome.settings-daemon.plugins.color")?;
    let group = adw::PreferencesGroup::builder()
        .title("夜間モード")
        .description("夜間モード用の互換設定です（現在の Ringo 構成では gsd-color と位置情報サービスを無効化しているため色温度は変化しません）")
        .build();

    let enabled_row = adw::SwitchRow::builder().title("夜間モード").build();
    settings
        .bind("night-light-enabled", &enabled_row, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&enabled_row);

    let auto_row = adw::SwitchRow::builder()
        .title("日の入りから日の出まで自動")
        .build();
    settings
        .bind("night-light-schedule-automatic", &auto_row, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&auto_row);

    const TEMPS: &[(u32, &str)] = &[
        (2700, "とても暖かい (2700K)"),
        (3200, "暖かい (3200K)"),
        (3700, "標準 (3700K)"),
        (4200, "やや自然 (4200K)"),
        (4700, "自然 (4700K)"),
    ];
    let labels: Vec<&str> = TEMPS.iter().map(|(_, l)| *l).collect();
    let temp_row = adw::ComboRow::builder().title("色温度").build();
    temp_row.set_model(Some(&gtk::StringList::new(&labels)));
    let cur_temp = settings.uint("night-light-temperature");
    let nearest = TEMPS
        .iter()
        .enumerate()
        .min_by_key(|(_, (t, _))| (*t as i64 - cur_temp as i64).abs())
        .map(|(i, _)| i)
        .unwrap_or(2);
    temp_row.set_selected(nearest as u32);
    let settings_t = settings.clone();
    temp_row.connect_selected_notify(move |r| {
        if let Some(&(t, _)) = TEMPS.get(r.selected() as usize) {
            let _ = settings_t.set_uint("night-light-temperature", t);
        }
    });
    group.add(&temp_row);

    Some(group)
}

impl DisplaysState {
    fn rebuild(&self) {
        self.rebuilding.set(true);
        if let Some(old) = self.page.borrow_mut().take() {
            self.root.remove(&old);
        }

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        if let Some((_serial, monitors, logical, _props)) = get_state() {
            let mut placement: HashMap<String, (i32, i32, f64, u32, bool)> = HashMap::new();
            for (x, y, scale, transform, primary, mons, _) in &logical {
                for spec in mons {
                    placement.insert(spec.0.clone(), (*x, *y, *scale, *transform, *primary));
                }
            }

            let mut active_order: Vec<(String, i32, i32, bool)> = Vec::new();
            for (x, y, _scale, _transform, primary, mons, _) in &logical {
                if let Some(spec) = mons.first() {
                    active_order.push((spec.0.clone(), *x, *y, *primary));
                }
            }
            active_order.sort_by(|a, b| {
                b.3.cmp(&a.3)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
                    .then_with(|| a.0.cmp(&b.0))
            });
            let monitor_numbers: HashMap<String, usize> = active_order
                .iter()
                .enumerate()
                .map(|(i, (conn, _, _, _))| (conn.clone(), i + 1))
                .collect();

            if active_order.len() > 1 {
                page.add(&self.layout_group(&logical, &monitors, &monitor_numbers));
            }

            for (spec, modes, mprops) in &monitors {
                page.add(&self.monitor_group(
                    &spec.0,
                    spec,
                    modes,
                    mprops,
                    placement.get(&spec.0).copied(),
                    monitor_numbers.get(&spec.0).copied(),
                    &logical,
                    &monitors,
                ));
            }
        } else {
            page.add(&helpers::status_group(
                "画面の情報を取得できない",
                Some("コンポジタ (ringo-shell) が応答しない"),
            ));
        }

        if let Some(nl) = night_light_group() {
            page.add(&nl);
        }

        self.root.append(&page);
        *self.page.borrow_mut() = Some(page);
        self.rebuilding.set(false);
    }

    fn monitor_group(
        &self,
        connector: &str,
        spec: &MonitorSpec,
        modes: &[ModeTuple],
        mprops: &HashMap<String, glib::Variant>,
        place: Option<(i32, i32, f64, u32, bool)>,
        display_num: Option<usize>,
        logical: &[RawLogical],
        monitors: &[RawMonitor],
    ) -> adw::PreferencesGroup {
        let raw_name = mprops
            .get("display-name")
            .and_then(|v| v.get::<String>())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let m = spec.2.trim();
                (!m.is_empty() && m != "Unknown").then(|| m.to_string())
            })
            .unwrap_or_else(|| connector.to_string());
        let title = if let Some(num) = display_num {
            format!("{num}. {raw_name}")
        } else {
            raw_name
        };
        let group = adw::PreferencesGroup::builder()
            .title(&title)
            .description(format!("{connector} — {} {}", spec.1, spec.2))
            .build();

        let Some((_x, _y, scale, transform, primary)) = place else {
            group.add(&adw::ActionRow::builder().title("この画面は使われていない").build());
            return group;
        };
        let Some(cur) = current_mode(modes) else {
            group.add(&adw::ActionRow::builder().title("現在のモードが分からない").build());
            return group;
        };
        let (cur_w, cur_h, cur_rate) = (cur.1, cur.2, cur.3);

        let res_list = resolutions(modes);
        let res_labels: Vec<String> = res_list.iter().map(|(w, h)| format!("{w} × {h}")).collect();
        let res_refs: Vec<&str> = res_labels.iter().map(|s| s.as_str()).collect();
        let res_row = adw::ComboRow::builder().title("解像度").build();
        res_row.set_model(Some(&gtk::StringList::new(&res_refs)));
        if let Some(pos) = res_list.iter().position(|&(w, h)| w == cur_w && h == cur_h) {
            res_row.set_selected(pos as u32);
        }
        group.add(&res_row);

        let rate_row = adw::ComboRow::builder().title("リフレッシュレート").build();
        group.add(&rate_row);
        let rates_state: Rc<RefCell<Vec<f64>>> = Rc::new(RefCell::new(Vec::new()));

        let fill_rates = {
            let modes = modes.to_vec();
            let rate_row = rate_row.clone();
            let rates_state = Rc::clone(&rates_state);
            move |width: i32, height: i32, want: f64| {
                let rates = rates_for(&modes, width, height);
                let labels: Vec<String> = rates
                    .iter()
                    .map(|r| {
                        if (r % 1.0).abs() > f64::EPSILON {
                            format!("{r:.2} Hz")
                        } else {
                            format!("{r:.0} Hz")
                        }
                    })
                    .collect();
                let label_refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
                rate_row.set_model(Some(&gtk::StringList::new(&label_refs)));
                let nearest = rates
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| ((*a - want).abs()).total_cmp(&((*b - want).abs())))
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                rate_row.set_selected(nearest as u32);
                *rates_state.borrow_mut() = rates;
            }
        };
        fill_rates(cur_w, cur_h, cur_rate);

        let scale_values: Vec<f64> = if cur.5.is_empty() {
            vec![1.0, 2.0]
        } else {
            cur.5.clone()
        };
        let scale_labels: Vec<String> = scale_values
            .iter()
            .map(|s| format!("{}%", (s * 100.0).round() as i32))
            .collect();
        let scale_refs: Vec<&str> = scale_labels.iter().map(|s| s.as_str()).collect();
        let scale_row = adw::ComboRow::builder().title("拡大縮小").build();
        scale_row.set_model(Some(&gtk::StringList::new(&scale_refs)));
        let cur_scale_idx = scale_values
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| ((*a - scale).abs()).total_cmp(&((*b - scale).abs())))
            .map(|(i, _)| i)
            .unwrap_or(0);
        scale_row.set_selected(cur_scale_idx as u32);
        group.add(&scale_row);

        let rot_labels: Vec<&str> = TRANSFORMS.iter().map(|(_, l)| *l).collect();
        let rot_row = adw::ComboRow::builder().title("向き").build();
        rot_row.set_model(Some(&gtk::StringList::new(&rot_labels)));
        let rot_idx = TRANSFORMS
            .iter()
            .position(|(v, _)| *v == transform)
            .unwrap_or(0);
        rot_row.set_selected(rot_idx as u32);
        group.add(&rot_row);

        let primary_row = adw::SwitchRow::builder().title("メインの画面にする").build();
        primary_row.set_active(primary);
        primary_row.set_sensitive(!primary);
        group.add(&primary_row);

        let suppressing = Rc::new(Cell::new(false));
        let collect_and_apply = {
            let connector = connector.to_string();
            let modes = modes.to_vec();
            let logical = logical.to_vec();
            let monitors = monitors.to_vec();
            let res_list = res_list.clone();
            let res_row = res_row.clone();
            let rate_row = rate_row.clone();
            let scale_row = scale_row.clone();
            let scale_values = scale_values.clone();
            let rot_row = rot_row.clone();
            let primary_row = primary_row.clone();
            let rates_state = Rc::clone(&rates_state);
            let root = self.root.clone();
            let rebuilding_flag = &self.rebuilding;
            let _ = rebuilding_flag;
            let suppressing = Rc::clone(&suppressing);
            move || {
                if suppressing.get() {
                    return;
                }
                let res_i = res_row.selected() as usize;
                let Some(&(width, height)) = res_list.get(res_i) else {
                    return;
                };
                let rates = rates_state.borrow();
                let rate_i = rate_row.selected() as usize;
                let rate = rates.get(rate_i).copied().unwrap_or(cur_rate);
                let Some(mode_id) = find_mode(&modes, width, height, rate) else {
                    return;
                };
                let new_scale = scale_values
                    .get(scale_row.selected() as usize)
                    .copied()
                    .unwrap_or(scale);
                let new_transform = TRANSFORMS
                    .get(rot_row.selected() as usize)
                    .map(|(v, _)| *v)
                    .unwrap_or(0);
                let make_primary = primary_row.is_active();

                let mut layout_items: Vec<LayoutMonitor> = Vec::new();
                let mut changed_idx: Option<usize> = None;
                for (i, (lx, ly, lscale, ltrans, lprim, lmons, _)) in logical.iter().enumerate() {
                    let Some(first_m) = lmons.first() else {
                        continue;
                    };
                    let conn = &first_m.0;
                    let is_target = lmons.iter().any(|m| m.0 == connector);
                    if is_target {
                        changed_idx = Some(layout_items.len());
                        let (pw, ph) = (width, height);
                        let swapped = matches!(new_transform, 1 | 3 | 5 | 7);
                        let (rw, rh) = if swapped { (ph, pw) } else { (pw, ph) };
                        let sc = if new_scale.is_finite() && new_scale > 0.0 {
                            new_scale
                        } else {
                            1.0
                        };
                        layout_items.push(LayoutMonitor {
                            connector: connector.clone(),
                            display_name: label_of(&connector, &monitors),
                            index: i,
                            x: *lx,
                            y: *ly,
                            w: ((f64::from(rw)) / sc).round().max(1.0) as i32,
                            h: ((f64::from(rh)) / sc).round().max(1.0) as i32,
                            scale: new_scale,
                            transform: new_transform,
                            primary: make_primary || *lprim,
                            mode_id: mode_id.clone(),
                        });
                    } else {
                        let cur_mode_id = current_mode(modes_of(&monitors, conn))
                            .map(|m| m.0.clone())
                            .unwrap_or_default();
                        let (lw, lh) = logical_size_scaled(conn, *lscale, *ltrans, &monitors);
                        layout_items.push(LayoutMonitor {
                            connector: conn.clone(),
                            display_name: label_of(conn, &monitors),
                            index: i,
                            x: *lx,
                            y: *ly,
                            w: lw,
                            h: lh,
                            scale: *lscale,
                            transform: *ltrans,
                            primary: *lprim && !make_primary,
                            mode_id: cur_mode_id,
                        });
                    }
                }

                if let Some(ci) = changed_idx {
                    if layout_items.len() > 1 {
                        resolve_layout_after_resize(&mut layout_items, ci);
                    }
                }

                let payload: Vec<ApplyLogicalItem> = layout_items
                    .iter()
                    .map(|item| {
                        (
                            item.x,
                            item.y,
                            item.scale,
                            item.transform,
                            item.primary,
                            vec![(item.connector.clone(), item.mode_id.clone())],
                        )
                    })
                    .collect();
                if let Some(err) = apply_config(&payload, PERSISTENT) {
                    helpers::show_error_for(&root, "画面の設定を変えられなかった", &err);
                }
            }
        };

        let fill_on_res = fill_rates.clone();
        let apply_res = collect_and_apply.clone();
        let res_list_cb = res_list;
        let sup_res = Rc::clone(&suppressing);
        res_row.connect_selected_notify(move |r| {
            if let Some(&(w, h)) = res_list_cb.get(r.selected() as usize) {
                sup_res.set(true);
                fill_on_res(w, h, cur_rate);
                sup_res.set(false);
                apply_res();
            }
        });
        let apply_rate = collect_and_apply.clone();
        rate_row.connect_selected_notify(move |_| apply_rate());
        let apply_scale = collect_and_apply.clone();
        scale_row.connect_selected_notify(move |_| apply_scale());
        let apply_rot = collect_and_apply.clone();
        rot_row.connect_selected_notify(move |_| apply_rot());
        primary_row.connect_active_notify(move |_| collect_and_apply());

        group
    }

    fn layout_group(
        &self,
        logical: &[RawLogical],
        monitors: &[RawMonitor],
        monitor_numbers: &HashMap<String, usize>,
    ) -> adw::PreferencesGroup {
        let mut initial_items: Vec<LayoutMonitor> = Vec::new();
        for (x, y, scale, transform, primary, mons, _) in logical {
            let Some(m) = mons.first() else {
                continue;
            };
            let conn = &m.0;
            let (w, h) = logical_size_scaled(conn, *scale, *transform, monitors);
            let mode_id = current_mode(modes_of(monitors, conn))
                .map(|cm| cm.0.clone())
                .unwrap_or_default();
            let num = monitor_numbers
                .get(conn)
                .copied()
                .unwrap_or(initial_items.len() + 1);
            initial_items.push(LayoutMonitor {
                connector: conn.clone(),
                display_name: label_of(conn, monitors),
                index: num.saturating_sub(1),
                x: *x,
                y: *y,
                w,
                h,
                scale: *scale,
                transform: *transform,
                primary: *primary,
                mode_id,
            });
        }
        initial_items.sort_by_key(|m| m.index);

        let desc = if initial_items.len() > MAX_SUPPORTED_MONITORS {
            format!(
                "ディスプレイをドラッグして位置を調整できます（接続中: {} 台）",
                initial_items.len()
            )
        } else {
            format!(
                "ディスプレイをドラッグして位置を調整できます（接続中: {} 台 / 最大 {} 台対応）",
                initial_items.len(),
                MAX_SUPPORTED_MONITORS
            )
        };
        let group = adw::PreferencesGroup::builder()
            .title("画面配置")
            .description(&desc)
            .build();

        if initial_items.len() < 2 {
            group.add(&adw::ActionRow::builder().title("配置を変えるには 2 台以上が要る").build());
            return group;
        }

        let items_state: Rc<RefCell<Vec<LayoutMonitor>>> =
            Rc::new(RefCell::new(initial_items.clone()));
        let saved_items = initial_items;
        let guides_state: Rc<RefCell<Vec<SnapGuide>>> = Rc::new(RefCell::new(Vec::new()));
        let selected_idx: Rc<Cell<usize>> = Rc::new(Cell::new(0));
        let hovered_idx: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
        let drag_session: Rc<RefCell<Option<DragSession>>> = Rc::new(RefCell::new(None));
        let syncing = Rc::new(Cell::new(false));

        let area = gtk::DrawingArea::new();
        area.set_content_height(250);
        area.set_hexpand(true);
        area.set_focusable(true);

        {
            let items_draw = Rc::clone(&items_state);
            let guides_draw = Rc::clone(&guides_state);
            let sel_draw = Rc::clone(&selected_idx);
            let hover_draw = Rc::clone(&hovered_idx);
            let drag_draw = Rc::clone(&drag_session);
            area.set_draw_func(move |_area, cr, width, height| {
                let items = items_draw.borrow();
                if items.is_empty() {
                    return;
                }
                let w_f = f64::from(width);
                let h_f = f64::from(height);
                let drag_ref = drag_draw.borrow();
                let active_drag = drag_ref
                    .as_ref()
                    .filter(|s| s.moved)
                    .map(|s| (s.idx, s.locked_vp));
                let vp = active_drag
                    .map(|(_, lvp)| lvp)
                    .unwrap_or_else(|| compute_viewport(&items, w_f, h_f));
                let dark = adw::StyleManager::default().is_dark();

                // Arrangement stage background
                rounded_rect(cr, 2.0, 4.0, w_f - 4.0, h_f - 8.0, 10.0);
                if dark {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.04);
                } else {
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.03);
                }
                let _ = cr.fill();

                // Subtle dot grid inside stage
                let _ = cr.save();
                rounded_rect(cr, 2.0, 4.0, w_f - 4.0, h_f - 8.0, 10.0);
                cr.clip();
                if dark {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.06);
                } else {
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.06);
                }
                let mut gx = 16.0;
                while gx < w_f - 12.0 {
                    let mut gy = 16.0;
                    while gy < h_f - 12.0 {
                        cr.rectangle(gx, gy, 1.2, 1.2);
                        gy += 20.0;
                    }
                    gx += 20.0;
                }
                let _ = cr.fill();

                // Snap alignment guides while dragging
                let guides = guides_draw.borrow();
                if !guides.is_empty() {
                    cr.set_source_rgba(0.26, 0.62, 0.98, 0.85);
                    cr.set_line_width(1.2);
                    cr.set_dash(&[4.0, 4.0], 0.0);
                    for g in guides.iter() {
                        match *g {
                            SnapGuide::Vertical(wx) => {
                                let sx = vp.offset_x + (f64::from(wx) - vp.min_x) * vp.scale;
                                cr.move_to(sx, 8.0);
                                cr.line_to(sx, h_f - 8.0);
                                let _ = cr.stroke();
                            }
                            SnapGuide::Horizontal(wy) => {
                                let sy = vp.offset_y + (f64::from(wy) - vp.min_y) * vp.scale;
                                cr.move_to(8.0, sy);
                                cr.line_to(w_f - 8.0, sy);
                                let _ = cr.stroke();
                            }
                        }
                    }
                    cr.set_dash(&[], 0.0);
                }
                let _ = cr.restore();

                let sel = sel_draw.get();
                let hov = hover_draw.get();
                let drag_idx_opt = active_drag.map(|(i, _)| i);

                for (i, m) in items.iter().enumerate() {
                    if i == sel || drag_idx_opt == Some(i) {
                        continue;
                    }
                    draw_monitor_tile(cr, m, &vp, dark, false, hov == Some(i), false);
                }
                if let Some(m) = items.get(sel) {
                    if drag_idx_opt != Some(sel) {
                        draw_monitor_tile(cr, m, &vp, dark, true, hov == Some(sel), false);
                    }
                }
                if let Some(di) = drag_idx_opt {
                    if let Some(m) = items.get(di) {
                        draw_monitor_tile(cr, m, &vp, dark, true, true, true);
                    }
                }
            });
        }

        let dark_handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::new(RefCell::new(None));
        area.connect_map(clone!(
            #[strong]
            dark_handler,
            move |a| {
                let weak = a.downgrade();
                let id = adw::StyleManager::default().connect_dark_notify(move |_| {
                    if let Some(area) = weak.upgrade() {
                        area.queue_draw();
                    }
                });
                *dark_handler.borrow_mut() = Some(id);
            }
        ));
        area.connect_unmap(move |_| {
            if let Some(id) = dark_handler.borrow_mut().take() {
                adw::StyleManager::default().disconnect(id);
            }
        });

        let preview_row = adw::PreferencesRow::new();
        preview_row.set_activatable(false);
        preview_row.set_child(Some(&area));
        group.add(&preview_row);

        let select_labels: Vec<String> = saved_items
            .iter()
            .map(|m| {
                if m.primary {
                    format!("{}: {} (メイン)", m.index + 1, m.display_name)
                } else {
                    format!("{}: {}", m.index + 1, m.display_name)
                }
            })
            .collect();
        let select_refs: Vec<&str> = select_labels.iter().map(|s| s.as_str()).collect();
        let select_row = adw::ComboRow::builder().title("選択中のディスプレイ").build();
        select_row.set_model(Some(&gtk::StringList::new(&select_refs)));
        select_row.set_selected(0);
        group.add(&select_row);

        let center_btn = gtk::Button::with_label("中央に揃える");
        center_btn.set_valign(gtk::Align::Center);
        let row_btn = gtk::Button::with_label("横に並べる");
        row_btn.set_valign(gtk::Align::Center);
        let revert_btn = gtk::Button::with_label("元に戻す");
        revert_btn.set_valign(gtk::Align::Center);
        revert_btn.set_sensitive(false);

        let align_controls = app_common::make_box(false, 8, "settings-range-controls");
        align_controls.set_valign(gtk::Align::Center);
        align_controls.append(&center_btn);
        align_controls.append(&row_btn);
        align_controls.append(&revert_btn);
        let align_row = adw::ActionRow::builder()
            .title("整列")
            .subtitle("ドラッグまたは矢印キー（Shift で大きく移動）でも調整できます")
            .build();
        align_row.add_suffix(&align_controls);
        group.add(&align_row);

        let save = gtk::Button::with_label("この配置にする");
        save.set_valign(gtk::Align::Center);
        save.add_css_class("suggested-action");
        save.set_sensitive(false);
        let save_row = adw::ActionRow::builder()
            .title("配置を適用")
            .subtitle("図のとおりに変わる")
            .build();
        save_row.add_suffix(&save);
        group.add(&save_row);

        let refresh_selection_ui = {
            let items_state = Rc::clone(&items_state);
            let selected_idx = Rc::clone(&selected_idx);
            let select_row = select_row.clone();
            let syncing = Rc::clone(&syncing);
            let area = area.clone();
            move || {
                let idx = selected_idx.get();
                if let Some(m) = items_state.borrow().get(idx) {
                    select_row.set_subtitle(&format!(
                        "{} ・ 位置: ({}, {}) ・ {} × {}",
                        m.connector, m.x, m.y, m.w, m.h
                    ));
                }
                if select_row.selected() as usize != idx {
                    syncing.set(true);
                    select_row.set_selected(idx as u32);
                    syncing.set(false);
                }
                area.queue_draw();
            }
        };

        let mark_dirty = {
            let items_state = Rc::clone(&items_state);
            let saved_items = saved_items.clone();
            let save = save.clone();
            let save_row = save_row.clone();
            let revert_btn = revert_btn.clone();
            let refresh_selection_ui = refresh_selection_ui.clone();
            move || {
                let cur = items_state.borrow();
                let changed = *cur != saved_items;
                drop(cur);
                save.set_sensitive(changed);
                revert_btn.set_sensitive(changed);
                save_row.set_subtitle(if changed {
                    "まだ画面に反映していない"
                } else {
                    "図のとおりに変わる"
                });
                refresh_selection_ui();
            }
        };

        refresh_selection_ui();

        // ComboRow selection <-> Canvas selection
        {
            let syncing = Rc::clone(&syncing);
            let selected_idx = Rc::clone(&selected_idx);
            let refresh = refresh_selection_ui.clone();
            select_row.connect_selected_notify(move |r| {
                if syncing.get() {
                    return;
                }
                selected_idx.set(r.selected() as usize);
                refresh();
            });
        }

        // Hover cursor and highlight
        let motion_ctrl = gtk::EventControllerMotion::new();
        {
            let items_state = Rc::clone(&items_state);
            let selected_idx = Rc::clone(&selected_idx);
            let hovered_idx = Rc::clone(&hovered_idx);
            let drag_session = Rc::clone(&drag_session);
            let area_weak = area.downgrade();
            motion_ctrl.connect_motion(move |_, x, y| {
                let Some(area) = area_weak.upgrade() else {
                    return;
                };
                if drag_session.borrow().is_some() {
                    return;
                }
                let vp = compute_viewport(
                    &items_state.borrow(),
                    f64::from(area.width()),
                    f64::from(area.height()),
                );
                let hit = hit_test_monitor(
                    &items_state.borrow(),
                    &vp,
                    x,
                    y,
                    Some(selected_idx.get()),
                );
                if hovered_idx.get() != hit {
                    hovered_idx.set(hit);
                    if hit.is_some() {
                        area.set_cursor(gdk::Cursor::from_name("grab", None).as_ref());
                    } else {
                        area.set_cursor(None);
                    }
                    area.queue_draw();
                }
            });
        }
        {
            let hovered_idx = Rc::clone(&hovered_idx);
            let drag_session = Rc::clone(&drag_session);
            let area_weak = area.downgrade();
            motion_ctrl.connect_leave(move |_| {
                hovered_idx.set(None);
                if drag_session.borrow().is_none() {
                    if let Some(area) = area_weak.upgrade() {
                        area.set_cursor(None);
                        area.queue_draw();
                    }
                }
            });
        }
        area.add_controller(motion_ctrl);

        // Drag-and-drop gesture
        let drag_ctrl = gtk::GestureDrag::new();
        drag_ctrl.set_button(1);
        {
            let items_state = Rc::clone(&items_state);
            let selected_idx = Rc::clone(&selected_idx);
            let drag_session = Rc::clone(&drag_session);
            let guides_state = Rc::clone(&guides_state);
            let refresh = refresh_selection_ui.clone();
            let area_weak = area.downgrade();
            drag_ctrl.connect_drag_begin(move |gesture, start_x, start_y| {
                let Some(area) = area_weak.upgrade() else {
                    return;
                };
                area.grab_focus();
                let items = items_state.borrow();
                let vp = compute_viewport(&items, f64::from(area.width()), f64::from(area.height()));
                let Some(hit) = hit_test_monitor(&items, &vp, start_x, start_y, Some(selected_idx.get()))
                else {
                    drop(items);
                    *drag_session.borrow_mut() = None;
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                };
                let start_mon_x = items[hit].x;
                let start_mon_y = items[hit].y;
                drop(items);

                selected_idx.set(hit);
                guides_state.borrow_mut().clear();
                *drag_session.borrow_mut() = Some(DragSession {
                    idx: hit,
                    start_mon_x,
                    start_mon_y,
                    locked_vp: vp,
                    moved: false,
                });
                area.set_cursor(gdk::Cursor::from_name("grabbing", None).as_ref());
                refresh();
            });
        }
        {
            let items_state = Rc::clone(&items_state);
            let drag_session = Rc::clone(&drag_session);
            let guides_state = Rc::clone(&guides_state);
            let mark_dirty = mark_dirty.clone();
            drag_ctrl.connect_drag_update(move |_, dx, dy| {
                let (idx, start_x, start_y, vp) = {
                    let mut sess_ref = drag_session.borrow_mut();
                    let Some(sess) = sess_ref.as_mut() else {
                        return;
                    };
                    if !sess.moved {
                        if (dx * dx + dy * dy).sqrt() < 3.0 {
                            return;
                        }
                        sess.moved = true;
                    }
                    (sess.idx, sess.start_mon_x, sess.start_mon_y, sess.locked_vp)
                };
                let raw_x = start_x + (dx / vp.scale).round() as i32;
                let raw_y = start_y + (dy / vp.scale).round() as i32;
                let threshold = (12.0 / vp.scale).round().clamp(30.0, 180.0) as i32;
                let snap = {
                    let items = items_state.borrow();
                    snap_dragged_monitor(&items, idx, raw_x, raw_y, threshold)
                };
                if let Some(m) = items_state.borrow_mut().get_mut(idx) {
                    m.x = snap.x;
                    m.y = snap.y;
                }
                *guides_state.borrow_mut() = snap.guides;
                mark_dirty();
            });
        }
        {
            let items_state = Rc::clone(&items_state);
            let hovered_idx = Rc::clone(&hovered_idx);
            let drag_session = Rc::clone(&drag_session);
            let guides_state = Rc::clone(&guides_state);
            let mark_dirty = mark_dirty.clone();
            let area_weak = area.downgrade();
            drag_ctrl.connect_drag_end(move |_, _, _| {
                guides_state.borrow_mut().clear();
                let sess = drag_session.borrow_mut().take();
                if let Some(area) = area_weak.upgrade() {
                    if hovered_idx.get().is_some() {
                        area.set_cursor(gdk::Cursor::from_name("grab", None).as_ref());
                    } else {
                        area.set_cursor(None);
                    }
                }
                if let Some(s) = sess {
                    if s.moved {
                        {
                            let mut items = items_state.borrow_mut();
                            repair_connectivity(&mut items, s.idx);
                            normalize_layout(&mut items);
                        }
                        mark_dirty();
                    } else if let Some(area) = area_weak.upgrade() {
                        area.queue_draw();
                    }
                }
            });
        }
        area.add_controller(drag_ctrl);

        // Keyboard fine-tuning (Arrow keys, Shift for larger step)
        let key_ctrl = gtk::EventControllerKey::new();
        {
            let items_state = Rc::clone(&items_state);
            let selected_idx = Rc::clone(&selected_idx);
            let mark_dirty = mark_dirty.clone();
            key_ctrl.connect_key_pressed(move |_, key, _, mods| {
                let step = if mods.contains(gdk::ModifierType::SHIFT_MASK) {
                    16
                } else {
                    1
                };
                let (dx, dy) = match key {
                    gdk::Key::Left => (-step, 0),
                    gdk::Key::Right => (step, 0),
                    gdk::Key::Up => (0, -step),
                    gdk::Key::Down => (0, step),
                    _ => return glib::Propagation::Proceed,
                };
                let idx = selected_idx.get();
                let (raw_x, raw_y) = {
                    let items = items_state.borrow();
                    let Some(m) = items.get(idx) else {
                        return glib::Propagation::Proceed;
                    };
                    (m.x + dx, m.y + dy)
                };
                let snap = {
                    let items = items_state.borrow();
                    snap_dragged_monitor(&items, idx, raw_x, raw_y, 0)
                };
                {
                    let mut items = items_state.borrow_mut();
                    if let Some(m) = items.get_mut(idx) {
                        m.x = snap.x;
                        m.y = snap.y;
                    }
                    repair_connectivity(&mut items, idx);
                    normalize_layout(&mut items);
                }
                mark_dirty();
                glib::Propagation::Stop
            });
        }
        area.add_controller(key_ctrl);

        // Alignment & reset actions
        {
            let items_state = Rc::clone(&items_state);
            let selected_idx = Rc::clone(&selected_idx);
            let mark_dirty = mark_dirty.clone();
            center_btn.connect_clicked(move |_| {
                let changed = center_selected_monitor(&mut items_state.borrow_mut(), selected_idx.get());
                if changed {
                    mark_dirty();
                }
            });
        }
        {
            let items_state = Rc::clone(&items_state);
            let mark_dirty = mark_dirty.clone();
            row_btn.connect_clicked(move |_| {
                align_monitors_horizontally(&mut items_state.borrow_mut());
                mark_dirty();
            });
        }
        {
            let items_state = Rc::clone(&items_state);
            let guides_state = Rc::clone(&guides_state);
            let mark_dirty = mark_dirty.clone();
            revert_btn.connect_clicked(move |_| {
                guides_state.borrow_mut().clear();
                *items_state.borrow_mut() = saved_items.clone();
                mark_dirty();
            });
        }

        // Apply layout across all active displays (2..=4+)
        {
            let items_state = Rc::clone(&items_state);
            let root_save = self.root.clone();
            let save_btn_cb = save.clone();
            let revert_btn_cb = revert_btn;
            let save_row_cb = save_row;
            save.connect_clicked(move |_| {
                let mut items = items_state.borrow().clone();
                repair_connectivity(&mut items, 0);
                normalize_layout(&mut items);
                let payload: Vec<ApplyLogicalItem> = items
                    .iter()
                    .map(|m| {
                        (
                            m.x,
                            m.y,
                            m.scale,
                            m.transform,
                            m.primary,
                            vec![(m.connector.clone(), m.mode_id.clone())],
                        )
                    })
                    .collect();
                if let Some(err) = apply_config(&payload, PERSISTENT) {
                    helpers::show_error_for(&root_save, "画面の設定を変えられなかった", &err);
                    return;
                }
                save_btn_cb.set_sensitive(false);
                revert_btn_cb.set_sensitive(false);
                save_row_cb.set_subtitle("反映した");
            });
        }

        group
    }
}

pub fn build_displays_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let state = Rc::new(DisplaysState {
        root: root.clone(),
        page: RefCell::new(None),
        rebuilding: Cell::new(false),
    });
    state.rebuild();

    let sub_id: Rc<RefCell<Option<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(None));
    if let Some(bus) = session_bus() {
        let state_sig = Rc::clone(&state);
        let id = bus.signal_subscribe(
            None,
            Some(BUS_NAME),
            Some("MonitorsChanged"),
            Some(BUS_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| {
                let st = Rc::clone(&state_sig);
                glib::idle_add_local_once(move || st.rebuild());
            },
        );
        *sub_id.borrow_mut() = Some((bus, id));
    }

    root.connect_unrealize(move |_| {
        if let Some((bus, id)) = sub_id.borrow_mut().take() {
            bus.signal_unsubscribe(id);
        }
    });

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(idx: usize, conn: &str, x: i32, y: i32, w: i32, h: i32, primary: bool) -> LayoutMonitor {
        LayoutMonitor {
            connector: conn.to_string(),
            display_name: format!("Monitor {}", idx + 1),
            index: idx,
            x,
            y,
            w,
            h,
            scale: 1.0,
            transform: 0,
            primary,
            mode_id: "1920x1080@144.000".to_string(),
        }
    }

    #[test]
    fn dual_monitor_drag_snaps_all_four_sides_and_guides() {
        let mons = vec![
            mon(0, "DP-1", 0, 0, 1920, 1080, true),
            mon(1, "HDMI-A-1", 1920, 0, 1920, 1080, false),
        ];

        // Snap left of primary with magnetic top alignment
        let left_snap = snap_dragged_monitor(&mons, 1, -1890, 12, 48);
        assert_eq!((left_snap.x, left_snap.y), (-1920, 0));
        assert!(left_snap.guides.contains(&SnapGuide::Horizontal(0)));
        assert!(left_snap.guides.contains(&SnapGuide::Vertical(0)));

        // Snap above primary centered
        let top_snap = snap_dragged_monitor(&mons, 1, 15, -1060, 48);
        assert_eq!((top_snap.x, top_snap.y), (0, -1080));
        assert!(top_snap.guides.contains(&SnapGuide::Horizontal(0)));

        // Snap below primary
        let bot_snap = snap_dragged_monitor(&mons, 1, 10, 1095, 48);
        assert_eq!((bot_snap.x, bot_snap.y), (0, 1080));
        assert!(bot_snap.guides.contains(&SnapGuide::Horizontal(1080)));
    }

    #[test]
    fn three_monitor_middle_dragged_to_right_repairs_connectivity() {
        let mut mons = vec![
            mon(0, "DP-1", 0, 0, 1920, 1080, true),
            mon(1, "DP-2", 1920, 0, 1920, 1080, false),
            mon(2, "HDMI-A-1", 3840, 0, 1920, 1080, false),
        ];

        // Drag middle monitor (idx=1) to the right of monitor 3 (idx=2)
        let snap = snap_dragged_monitor(&mons, 1, 5770, 5, 48);
        assert_eq!((snap.x, snap.y), (5760, 0));
        mons[1].x = snap.x;
        mons[1].y = snap.y;
        assert!(!is_layout_connected(&mons));

        repair_connectivity(&mut mons, 1);
        normalize_layout(&mut mons);
        assert!(is_layout_valid(&mons));
        assert_eq!((mons[0].x, mons[0].y), (0, 0));
        assert_eq!((mons[2].x, mons[2].y), (1920, 0));
        assert_eq!((mons[1].x, mons[1].y), (3840, 0));
    }

    #[test]
    fn four_monitor_2x2_grid_pocket_snap_and_alignment() {
        let mut mons = vec![
            mon(0, "DP-1", 0, 0, 1920, 1080, true),
            mon(1, "DP-2", 1920, 0, 1920, 1080, false),
            mon(2, "HDMI-A-1", 0, 1080, 1920, 1080, false),
            mon(3, "HDMI-A-2", 3840, 0, 1920, 1080, false),
        ];

        // Drag 4th monitor into the bottom-right corner pocket
        let snap = snap_dragged_monitor(&mons, 3, 1930, 1090, 48);
        assert_eq!((snap.x, snap.y), (1920, 1080));
        mons[3].x = snap.x;
        mons[3].y = snap.y;
        assert!(is_layout_valid(&mons));

        align_monitors_horizontally(&mut mons);
        assert!(is_layout_valid(&mons));
        // Sorted left-to-right by (x, y, index): mons[0] (0,0), mons[2] (0,1080), mons[1] (1920,0), mons[3] (1920,1080).
        assert_eq!(
            mons.iter().map(|m| (m.x, m.y)).collect::<Vec<_>>(),
            vec![(0, 0), (3840, 0), (1920, 0), (5760, 0)]
        );
    }

    #[test]
    fn four_monitor_mixed_rotation_and_scale_resize_resolution() {
        let mut mode_props = HashMap::new();
        mode_props.insert("is-current".to_string(), true.to_variant());
        let raw_mons: Vec<RawMonitor> = ["DP-1", "DP-2", "HDMI-A-1", "HDMI-A-2"]
            .iter()
            .map(|c| {
                (
                    ((*c).into(), "RGO".into(), "M".into(), "1".into()),
                    vec![(
                        "2560x1440@144.000".into(),
                        2560,
                        1440,
                        144.0,
                        1.0,
                        vec![1.0, 1.25, 1.5, 2.0],
                        mode_props.clone(),
                    )],
                    HashMap::new(),
                )
            })
            .collect();

        // 2560x1440 rotated 90 deg at 1.25x scale -> 1152 x 2048
        assert_eq!(logical_size_scaled("DP-2", 1.25, 1, &raw_mons), (1152, 2048));
        // 2560x1440 normal at 1.5x scale -> 1707 x 960
        assert_eq!(logical_size_scaled("DP-1", 1.5, 0, &raw_mons), (1707, 960));

        // Simulate 4 monitors in 2x2 where monitor 0 changes from 1707x960 to 2560x1440 (overlap!)
        let mut layout = vec![
            mon(0, "DP-1", 0, 0, 2560, 1440, true),
            mon(1, "DP-2", 1707, 0, 1152, 2048, false),
            mon(2, "HDMI-A-1", 0, 960, 1920, 1080, false),
            mon(3, "HDMI-A-2", 1920, 1080, 1920, 1080, false),
        ];
        resolve_layout_after_resize(&mut layout, 0);
        assert!(is_layout_valid(&layout));
        assert!(layout.iter().all(|m| m.x >= 0 && m.y >= 0));
    }

    #[test]
    fn center_selected_viewport_and_hit_test_work_for_four_monitors() {
        let mut mons = vec![
            mon(0, "DP-1", 0, 0, 1920, 1080, true),
            mon(1, "DP-2", 1920, 0, 1280, 720, false),
            mon(2, "HDMI-A-1", 0, 1080, 1920, 1080, false),
            mon(3, "HDMI-A-2", 1920, 1080, 1920, 1080, false),
        ];
        assert!(center_selected_monitor(&mut mons, 1));
        assert!(is_layout_valid(&mons));
        assert_eq!(mons[1].y, 180);

        let vp = compute_viewport(&mons, 500.0, 250.0);
        let hit_x = vp.offset_x + (f64::from(mons[3].x) - vp.min_x + 500.0) * vp.scale;
        let hit_y = vp.offset_y + (f64::from(mons[3].y) - vp.min_y + 500.0) * vp.scale;
        assert_eq!(hit_test_monitor(&mons, &vp, hit_x, hit_y, Some(0)), Some(3));
    }
}
