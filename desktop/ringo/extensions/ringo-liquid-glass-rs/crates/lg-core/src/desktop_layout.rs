//! Desktop widget placement, alignment/spacing snap guides, and launcher grid math.

use std::collections::HashMap;

pub const ANCHORS: &[&str] = &[
    "top-left",
    "top-right",
    "bottom-left",
    "bottom-right",
    "center",
];
pub const EDGE_MARGIN: f64 = 32.0;
pub const ITEM_GAP: f64 = 16.0;
const COLUMN_GAP: f64 = ITEM_GAP * 4.0;
const EXACT: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideKind {
    Align,
    Spacing,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Guide {
    pub vertical: bool,
    pub at: f64,
    pub from: f64,
    pub to: f64,
    pub kind: GuideKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapResult {
    pub dx: f64,
    pub dy: f64,
    pub guides: Vec<Guide>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovedColumnItem {
    pub saved: LayoutRect,
    pub size: [f64; 2],
    pub shown: bool,
}

pub fn sanitize_anchor<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if ANCHORS.contains(&value) {
        value
    } else {
        fallback
    }
}

/// Stacks items of `sizes` at `anchor` within `area`.
pub fn stack_at(anchor: &str, area: LayoutRect, sizes: &[[f64; 2]]) -> Vec<[i32; 2]> {
    let total: f64 = sizes.iter().map(|s| s[1]).sum::<f64>()
        + ITEM_GAP * (sizes.len().saturating_sub(1) as f64);
    let bottom = anchor == "bottom-left" || anchor == "bottom-right";
    let mut y = if anchor == "center" {
        area.y + (area.height - total) / 2.0
    } else if bottom {
        area.y + area.height - EDGE_MARGIN - total
    } else {
        area.y + EDGE_MARGIN
    };

    let mut order: Vec<usize> = (0..sizes.len()).collect();
    if bottom {
        order.reverse();
    }

    let mut out = vec![[0, 0]; sizes.len()];
    for i in order {
        let [w, h] = sizes[i];
        let x = if anchor == "center" {
            area.x + (area.width - w) / 2.0
        } else if anchor.ends_with("left") {
            area.x + EDGE_MARGIN
        } else {
            area.x + area.width - EDGE_MARGIN - w
        };
        out[i] = [x.round() as i32, y.round() as i32];
        y += h + ITEM_GAP;
    }
    out
}

pub fn place_at_fraction(fraction: [f64; 2], area: LayoutRect, size: [f64; 2]) -> [i32; 2] {
    let [w, h] = size;
    let x = area.x + fraction[0] * area.width - w / 2.0;
    let y = area.y + fraction[1] * area.height - h / 2.0;
    let cx = x.clamp(area.x, area.x + (area.width - w).max(0.0));
    let cy = y.clamp(area.y, area.y + (area.height - h).max(0.0));
    [cx.round() as i32, cy.round() as i32]
}

pub fn fraction_of(pos: [f64; 2], area: LayoutRect, size: [f64; 2]) -> [f64; 2] {
    let fx = ((pos[0] + size[0] / 2.0 - area.x) / area.width.max(1.0)).clamp(0.0, 1.0);
    let fy = ((pos[1] + size[1] / 2.0 - area.y) / area.height.max(1.0)).clamp(0.0, 1.0);
    [fx, fy]
}

pub fn resize_rect(
    rect: LayoutRect,
    hx: i32,
    hy: i32,
    dx: f64,
    dy: f64,
    min: f64,
) -> LayoutRect {
    let mut out = rect;
    if hx > 0 {
        out.width = (rect.width + dx).max(min);
    }
    if hx < 0 {
        out.width = (rect.width - dx).max(min);
        out.x = rect.x + rect.width - out.width;
    }
    if hy > 0 {
        out.height = (rect.height + dy).max(min);
    }
    if hy < 0 {
        out.height = (rect.height - dy).max(min);
        out.y = rect.y + rect.height - out.height;
    }
    out
}

pub fn parse_positions(json: &str) -> HashMap<String, Vec<f64>> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(json)
    else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (id, value) in map {
        if let Some(arr) = value.as_array() {
            if arr.len() == 2 || arr.len() == 3 {
                let nums: Option<Vec<f64>> = arr
                    .iter()
                    .map(|v| v.as_f64().filter(|n| n.is_finite()))
                    .collect();
                if let Some(nums) = nums {
                    out.insert(id, nums);
                }
            }
        }
    }
    out
}

pub fn parse_anchors(json: &str) -> HashMap<String, String> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(json)
    else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (id, value) in map {
        if let Some(s) = value.as_str() {
            if ANCHORS.contains(&s) {
                out.insert(id, s.to_string());
            }
        }
    }
    out
}

fn overlaps(a: LayoutRect, b: LayoutRect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

pub fn place_beside(
    frame: LayoutRect,
    size: [f64; 2],
    gap: f64,
    area: LayoutRect,
    obstacles: &[LayoutRect],
) -> [i32; 2] {
    let [w, h] = size;
    let clamp = |v: f64, lo: f64, span: f64| v.clamp(lo, lo + span.max(0.0));
    let cx = clamp(frame.x + (frame.width - w) / 2.0, area.x, area.width - w);
    let cy = clamp(frame.y + (frame.height - h) / 2.0, area.y, area.height - h);
    let candidates = [
        [cx, frame.y + frame.height + gap],
        [cx, frame.y - gap - h],
        [frame.x + frame.width + gap, cy],
        [frame.x - gap - w, cy],
    ];
    let fits = |&[x, y]: &[f64; 2]| {
        let r = LayoutRect {
            x,
            y,
            width: w,
            height: h,
        };
        x >= area.x
            && y >= area.y
            && x + w <= area.x + area.width
            && y + h <= area.y + area.height
            && !obstacles.iter().any(|&o| overlaps(r, o))
    };
    let [x, y] = candidates
        .iter()
        .copied()
        .find(fits)
        .unwrap_or([cx, clamp(candidates[0][1], area.y, area.height - h)]);
    [x.round() as i32, y.round() as i32]
}

fn share_column(a: LayoutRect, b: LayoutRect) -> bool {
    let overlap = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
    overlap >= a.width.min(b.width) / 2.0
}

pub fn stack_columns(items: &[MovedColumnItem], area: LayoutRect) -> Vec<[i32; 2]> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| items[a].saved.y.total_cmp(&items[b].saved.y));

    let mut columns: Vec<Vec<usize>> = Vec::new();
    for i in order {
        let r = items[i].saved;
        let mut best_col: Option<usize> = None;
        let mut best_y = f64::NEG_INFINITY;
        for (ci, col) in columns.iter().enumerate() {
            let last = items[*col.last().unwrap()].saved;
            if !share_column(last, r) || r.y - (last.y + last.height) > COLUMN_GAP {
                continue;
            }
            if best_col.is_none() || last.y > best_y {
                best_y = last.y;
                best_col = Some(ci);
            }
        }
        if let Some(ci) = best_col {
            columns[ci].push(i);
        } else {
            columns.push(vec![i]);
        }
    }

    let mut out = vec![[0, 0]; items.len()];
    for col in columns {
        let mut shown = Vec::new();
        for &i in &col {
            out[i] = [
                items[i].saved.x.round() as i32,
                items[i].saved.y.round() as i32,
            ];
            if items[i].shown {
                shown.push(i);
            }
        }
        if shown.is_empty() {
            continue;
        }
        let total: f64 = shown.iter().map(|&i| items[i].size[1]).sum::<f64>()
            + ITEM_GAP * (shown.len() - 1) as f64;
        let mut y = items[shown[0]]
            .saved
            .y
            .min(area.y + area.height - total)
            .max(area.y);
        for i in shown {
            out[i][1] = y.round() as i32;
            y += items[i].size[1] + ITEM_GAP;
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Span {
    lo: f64,
    hi: f64,
    mid: f64,
    across: [f64; 2],
}

fn make_span(r: LayoutRect, horizontal: bool) -> Span {
    let (lo, size, alo, asize) = if horizontal {
        (r.x, r.width, r.y, r.height)
    } else {
        (r.y, r.height, r.x, r.width)
    };
    Span {
        lo,
        hi: lo + size,
        mid: lo + size / 2.0,
        across: [alo, alo + asize],
    }
}

fn overlap_span(a: [f64; 2], b: [f64; 2]) -> Option<[f64; 2]> {
    let lo = a[0].max(b[0]);
    let hi = a[1].min(b[1]);
    if hi > lo {
        Some([lo, hi])
    } else {
        None
    }
}

struct Stop {
    lo: f64,
    guides: Vec<Guide>,
}

fn axis_stops(
    m: Span,
    others: &[Span],
    area: Option<Span>,
    horizontal: bool,
) -> Vec<Stop> {
    let size = m.hi - m.lo;
    let mut out = Vec::new();
    let line = |at: f64, a: [f64; 2], b: [f64; 2]| Guide {
        vertical: horizontal,
        at,
        from: a[0].min(b[0]),
        to: a[1].max(b[1]),
        kind: GuideKind::Align,
    };
    let gap = |from: f64, to: f64, a: [f64; 2], b: [f64; 2]| {
        let shared = overlap_span(a, b).unwrap_or(a);
        Guide {
            vertical: !horizontal,
            at: (shared[0] + shared[1]) / 2.0,
            from,
            to,
            kind: GuideKind::Spacing,
        }
    };
    let across = m.across;
    for &o in others {
        out.push(Stop {
            lo: o.lo,
            guides: vec![line(o.lo, across, o.across)],
        });
        out.push(Stop {
            lo: o.hi - size,
            guides: vec![line(o.hi, across, o.across)],
        });
        out.push(Stop {
            lo: o.mid - size / 2.0,
            guides: vec![line(o.mid, across, o.across)],
        });
    }
    if let Some(a) = area {
        out.push(Stop {
            lo: a.mid - size / 2.0,
            guides: vec![line(a.mid, a.across, a.across)],
        });
    }

    let in_line: Vec<Span> = others
        .iter()
        .copied()
        .filter(|o| overlap_span(o.across, across).is_some())
        .collect();
    for (pi, &p) in in_line.iter().enumerate() {
        for (qi, &q) in in_line.iter().enumerate() {
            if pi == qi || q.lo < p.hi {
                continue;
            }
            let g = q.lo - p.hi;
            let pq = gap(p.hi, q.lo, p.across, q.across);
            out.push(Stop {
                lo: q.hi + g,
                guides: vec![pq, gap(q.hi, q.hi + g, q.across, across)],
            });
            out.push(Stop {
                lo: p.lo - g - size,
                guides: vec![pq, gap(p.lo - g, p.lo, across, p.across)],
            });
            let half = (g - size) / 2.0;
            if half >= 0.0 {
                out.push(Stop {
                    lo: p.hi + half,
                    guides: vec![
                        gap(p.hi, p.hi + half, p.across, across),
                        gap(q.lo - half, q.lo, across, q.across),
                    ],
                });
            }
        }
    }
    out
}

fn merge_guides(guides: Vec<Guide>) -> Vec<Guide> {
    let mut out: Vec<Guide> = Vec::new();
    for g in guides {
        if let Some(same) = out.iter_mut().find(|o| {
            o.kind == g.kind
                && o.vertical == g.vertical
                && (o.at - g.at).abs() < EXACT
                && (g.kind == GuideKind::Align
                    || ((o.from - g.from).abs() < EXACT && (o.to - g.to).abs() < EXACT))
        }) {
            same.from = same.from.min(g.from);
            same.to = same.to.max(g.to);
        } else {
            out.push(g);
        }
    }
    out
}

pub fn snap_move(
    rect: LayoutRect,
    others: &[LayoutRect],
    area: Option<LayoutRect>,
    reach: f64,
) -> SnapResult {
    let best_delta = |horizontal: bool, at: LayoutRect| -> f64 {
        let m = make_span(at, horizontal);
        let other_spans: Vec<Span> = others.iter().map(|&o| make_span(o, horizontal)).collect();
        let area_span = area.map(|a| make_span(a, horizontal));
        let list = axis_stops(m, &other_spans, area_span, horizontal);
        let mut best: Option<f64> = None;
        for stop in list {
            let d = (stop.lo - m.lo).abs();
            if d <= reach && best.is_none_or(|prev| d < (prev - m.lo).abs()) {
                best = Some(stop.lo);
            }
        }
        best.map_or(0.0, |lo| lo - m.lo)
    };

    let dx = best_delta(true, rect);
    let dy = best_delta(false, rect);
    let placed = LayoutRect {
        x: rect.x + dx,
        y: rect.y + dy,
        ..rect
    };
    let mut guides = Vec::new();
    for horizontal in [true, false] {
        let m = make_span(placed, horizontal);
        let other_spans: Vec<Span> = others.iter().map(|&o| make_span(o, horizontal)).collect();
        let area_span = area.map(|a| make_span(a, horizontal));
        for stop in axis_stops(m, &other_spans, area_span, horizontal) {
            if (stop.lo - m.lo).abs() < EXACT {
                guides.extend(stop.guides);
            }
        }
    }

    SnapResult {
        dx,
        dy,
        guides: merge_guides(guides),
    }
}

/// Computes `(columns, tile_width)` for launcher's pinned page grid.
pub fn pinned_grid(width: f64, icon_size: f64, gap: f64, side_room: f64) -> (usize, i32) {
    let least = icon_size + side_room * 2.0;
    let columns = (((width + gap) / (least + gap)).floor() as i32).max(1) as usize;
    let tile = ((width - gap * (columns - 1) as f64) / columns as f64).floor() as i32;
    (columns, tile)
}

/// Derives `.desktop` ID for a GNOME Software search result id, if deterministic.
pub fn software_desktop_id(result_id: &str) -> Option<String> {
    let mut parts = result_id.split('/');
    let _scope = parts.next()?;
    let kind = parts.next()?;
    let _origin = parts.next()?;
    let app_id = parts.next()?;
    if app_id.is_empty() {
        return None;
    }
    if kind == "flatpak" {
        if app_id.ends_with(".desktop") {
            Some(app_id.to_string())
        } else {
            Some(format!("{app_id}.desktop"))
        }
    } else if kind == "package" && app_id.ends_with(".desktop") {
        Some(app_id.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_and_snap_work() {
        let area = LayoutRect {
            x: 0.0,
            y: 32.0,
            width: 1920.0,
            height: 1048.0,
        };
        let pos = stack_at("top-right", area, &[[300.0, 100.0], [300.0, 120.0]]);
        assert_eq!(pos[0], [1588, 64]);
        assert_eq!(pos[1], [1588, 180]);

        let other = LayoutRect {
            x: 100.0,
            y: 100.0,
            width: 200.0,
            height: 80.0,
        };
        let dragged = LayoutRect {
            x: 104.0,
            y: 220.0,
            width: 200.0,
            height: 80.0,
        };
        let snap = snap_move(dragged, &[other], Some(area), 6.0);
        assert_eq!(snap.dx, -4.0);
        assert!(!snap.guides.is_empty());
    }

    #[test]
    fn grid_and_software_id() {
        assert_eq!(pinned_grid(520.0, 48.0, 8.0, 28.0), (4, 124));
        assert_eq!(
            software_desktop_id("system/flatpak/flathub/org.gimp.GIMP/stable").as_deref(),
            Some("org.gimp.GIMP.desktop")
        );
        assert_eq!(
            software_desktop_id("system/package/arch/firefox.desktop/").as_deref(),
            Some("firefox.desktop")
        );
    }
}
