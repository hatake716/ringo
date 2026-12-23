//! Native Rust replacement for `desktop/ringo/themes/ringo-app-store/make-icons.py`.

use std::f64::consts::PI;
use std::fs;
use std::path::Path;

const W: f64 = 1.4;

fn fmt(v: f64) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0');
    let s = s.trim_end_matches('.');
    if s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

fn area(poly: &[(f64, f64)]) -> f64 {
    let n = poly.len();
    let mut sum = 0.0;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        sum += a.0 * b.1 - b.0 * a.1;
    }
    sum / 2.0
}

fn polygon(poly: &[(f64, f64)]) -> String {
    let pts: Vec<(f64, f64)> = if area(poly) < 0.0 {
        poly.iter().copied().rev().collect()
    } else {
        poly.to_vec()
    };
    let coords: Vec<String> = pts
        .iter()
        .map(|(x, y)| format!("{} {}", fmt(*x), fmt(*y)))
        .collect();
    format!("M{} Z", coords.join(" L"))
}

fn circle(cx: f64, cy: f64, r: f64) -> String {
    format!(
        "M{} {} A{} {} 0 1 1 {} {} A{} {} 0 1 1 {} {} Z",
        fmt(cx + r),
        fmt(cy),
        fmt(r),
        fmt(r),
        fmt(cx - r),
        fmt(cy),
        fmt(r),
        fmt(r),
        fmt(cx + r),
        fmt(cy)
    )
}

fn stroke(points: &[(f64, f64)], w: f64, closed: bool, caps: bool) -> String {
    let mut parts = Vec::new();
    let seg_count = if closed {
        points.len()
    } else {
        points.len().saturating_sub(1)
    };
    for i in 0..seg_count {
        let (x0, y0) = points[i];
        let (x1, y1) = points[(i + 1) % points.len()];
        let dx = x1 - x0;
        let dy = y1 - y0;
        let length = dx.hypot(dy);
        if length < 1e-6 {
            continue;
        }
        let nx = -dy / length * w / 2.0;
        let ny = dx / length * w / 2.0;
        parts.push(polygon(&[
            (x0 + nx, y0 + ny),
            (x1 + nx, y1 + ny),
            (x1 - nx, y1 - ny),
            (x0 - nx, y0 - ny),
        ]));
    }
    let joints = if closed || caps {
        points
    } else if points.len() > 2 {
        &points[1..points.len() - 1]
    } else {
        &[]
    };
    for &(x, y) in joints {
        parts.push(circle(x, y, w / 2.0));
    }
    parts.join(" ")
}

fn arc(cx: f64, cy: f64, r: f64, a0: f64, a1: f64, n: Option<usize>) -> Vec<(f64, f64)> {
    let steps = n.unwrap_or_else(|| ((a1 - a0).abs() / 12.0).floor().max(4.0) as usize);
    (0..=steps)
        .map(|i| {
            let deg = a0 + (a1 - a0) * (i as f64) / (steps as f64);
            let rad = deg * PI / 180.0;
            (cx + r * rad.cos(), cy + r * rad.sin())
        })
        .collect()
}

fn rrect(x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> Vec<(f64, f64)> {
    let mut pts = Vec::new();
    pts.extend(arc(x1 - r, y0 + r, r, -90.0, 0.0, None));
    pts.extend(arc(x1 - r, y1 - r, r, 0.0, 90.0, None));
    pts.extend(arc(x0 + r, y1 - r, r, 90.0, 180.0, None));
    pts.extend(arc(x0 + r, y0 + r, r, 180.0, 270.0, None));
    pts
}

fn bezier(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    n: usize,
) -> Vec<(f64, f64)> {
    (0..=n)
        .map(|i| {
            let t = (i as f64) / (n as f64);
            let mt = 1.0 - t;
            (
                mt.powi(3) * p0.0
                    + 3.0 * mt.powi(2) * t * p1.0
                    + 3.0 * mt * t.powi(2) * p2.0
                    + t.powi(3) * p3.0,
                mt.powi(3) * p0.1
                    + 3.0 * mt.powi(2) * t * p1.1
                    + 3.0 * mt * t.powi(2) * p2.1
                    + t.powi(3) * p3.1,
            )
        })
        .collect()
}

fn rotate(points: &[(f64, f64)], deg: f64) -> Vec<(f64, f64)> {
    let (cx, cy) = (8.0, 8.0);
    let a = deg * PI / 180.0;
    let (c, s) = (a.cos(), a.sin());
    points
        .iter()
        .map(|&(x, y)| (cx + (x - cx) * c - (y - cy) * s, cy + (x - cx) * s + (y - cy) * c))
        .collect()
}

fn svg(paths: &[String]) -> String {
    let body: String = paths
        .iter()
        .filter(|d| !d.is_empty())
        .map(|d| format!("<path d=\"{d}\" fill=\"#2e3436\"/>"))
        .collect();
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\" viewBox=\"0 0 16 16\">{body}</svg>\n"
    )
}

pub fn generate_app_store_icons(out_dir: &Path) -> Result<usize, String> {
    let mut icons: Vec<(&str, String)> = Vec::new();

    // discover
    let star: Vec<(f64, f64)> = (0..10)
        .map(|i| {
            let r = if i % 2 == 0 { 6.9 } else { 2.85 };
            let a = (-90.0 + (i as f64) * 36.0) * PI / 180.0;
            (8.0 + r * a.cos(), 8.55 + r * a.sin())
        })
        .collect();
    icons.push(("discover", svg(&[stroke(&star, W, true, true)])));

    // create
    let handle = rotate(&[(8.0, 0.9), (8.0, 7.2)], 45.0);
    let ferrule = rotate(&[(6.35, 7.4), (9.65, 7.4), (9.65, 9.6), (6.35, 9.6)], 45.0);
    let mut tip_raw = vec![(6.35, 9.9)];
    tip_raw.extend_from_slice(&bezier((6.35, 9.9), (6.2, 12.6), (7.2, 14.2), (8.0, 15.2), 8)[1..]);
    tip_raw.extend_from_slice(&bezier((8.0, 15.2), (8.8, 14.2), (9.8, 12.6), (9.65, 9.9), 8)[1..]);
    let tip = rotate(&tip_raw, 45.0);
    icons.push((
        "create",
        svg(&[
            stroke(&handle, 1.9, false, true),
            polygon(&ferrule),
            stroke(&tip, W, true, true),
        ]),
    ));

    // work
    let plane = [(1.3, 7.1), (14.6, 1.4), (9.1, 14.7), (7.0, 9.0)];
    icons.push((
        "work",
        svg(&[
            stroke(&plane, W, true, true),
            stroke(&[(7.0, 9.0), (14.6, 1.4)], W, false, true),
        ]),
    ));

    // play
    let mut body = bezier((8.0, 1.0), (10.6, 2.7), (11.2, 6.2), (10.2, 10.6), 10);
    body.push((5.8, 10.6));
    body.extend_from_slice(&bezier((5.8, 10.6), (4.8, 6.2), (5.4, 2.7), (8.0, 1.0), 10)[1..]);
    let fin_l = [(5.9, 7.6), (3.4, 10.0), (3.6, 12.4), (6.2, 10.6)];
    let fin_r = [(10.1, 7.6), (12.6, 10.0), (12.4, 12.4), (9.8, 10.6)];
    let flame = [(6.9, 12.2), (9.1, 12.2), (8.0, 15.0)];
    let window = rotate(&[(8.0, 5.6)], 45.0)[0];
    icons.push((
        "play",
        svg(&[
            stroke(&rotate(&body, 45.0), W, true, true),
            stroke(&rotate(&fin_l, 45.0), W, true, true),
            stroke(&rotate(&fin_r, 45.0), W, true, true),
            polygon(&rotate(&flame, 45.0)),
            circle(window.0, window.1, 1.25),
        ]),
    ));

    // socialize
    let front = rrect(1.0, 5.2, 10.6, 12.2, 3.0);
    let front_tail = [(2.6, 11.6), (1.9, 14.6), (5.4, 12.2)];
    let mut back = arc(8.4, 4.6, 3.0, 196.0, 270.0, None);
    back.extend_from_slice(&arc(12.0, 4.6, 3.0, 270.0, 360.0, None)[1..]);
    back.extend_from_slice(&arc(12.0, 6.0, 3.0, 0.0, 90.0, None)[1..]);
    icons.push((
        "socialize",
        svg(&[
            stroke(&front, W, true, true),
            stroke(&front_tail, W, false, true),
            stroke(&back, W, false, true),
        ]),
    ));

    // learn
    let board = [(8.0, 2.2), (15.2, 5.8), (8.0, 9.4), (0.8, 5.8)];
    let mut cap = vec![(3.8, 7.7), (3.8, 11.0)];
    cap.extend_from_slice(&bezier((3.8, 11.0), (5.5, 13.3), (10.5, 13.3), (12.2, 11.0), 8)[1..]);
    cap.push((12.2, 7.7));
    let tassel = [(14.2, 6.3), (14.2, 11.2)];
    icons.push((
        "learn",
        svg(&[
            stroke(&board, W, true, true),
            stroke(&cap, W, false, true),
            stroke(&tassel, 1.2, false, true),
            circle(14.2, 11.8, 1.1),
        ]),
    ));

    // develop
    let head = rotate(
        &[(3.2, 3.4), (11.4, 3.4), (12.8, 4.8), (12.8, 6.8), (3.2, 6.8)],
        -45.0,
    );
    let grip = rotate(&[(8.2, 6.8), (8.2, 15.0)], -45.0);
    icons.push((
        "develop",
        svg(&[
            stroke(&head, W, true, true),
            stroke(&grip, 2.0, false, true),
        ]),
    ));

    // installed
    icons.push((
        "installed",
        svg(&[
            stroke(&rrect(1.6, 1.6, 14.4, 14.4, 3.6), W, true, true),
            stroke(&[(4.9, 8.3), (7.1, 10.5), (11.2, 5.6)], W, false, true),
        ]),
    ));

    // updates
    icons.push((
        "updates",
        svg(&[
            stroke(&rrect(1.6, 1.6, 14.4, 14.4, 3.6), W, true, true),
            stroke(&[(8.0, 4.2), (8.0, 11.2)], W, false, true),
            stroke(&[(4.9, 8.4), (8.0, 11.4), (11.1, 8.4)], W, false, true),
        ]),
    ));

    // search
    icons.push((
        "search",
        svg(&[
            stroke(&arc(6.6, 6.6, 4.6, 0.0, 360.0, Some(36)), W, true, true),
            stroke(&[(10.0, 10.0), (14.2, 14.2)], 1.7, false, true),
        ]),
    ));

    fs::create_dir_all(out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    for (name, data) in &icons {
        let p = out_dir.join(format!("app-store-{name}-symbolic.svg"));
        fs::write(&p, data).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    println!("{} icons", icons.len());
    Ok(icons.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_ten_valid_svgs() {
        let td = tempfile::tempdir().unwrap();
        let n = generate_app_store_icons(td.path()).unwrap();
        assert_eq!(n, 10);
        for name in [
            "discover",
            "create",
            "work",
            "play",
            "socialize",
            "learn",
            "develop",
            "installed",
            "updates",
            "search",
        ] {
            let p = td.path().join(format!("app-store-{name}-symbolic.svg"));
            let text = fs::read_to_string(&p).unwrap();
            assert!(text.starts_with("<svg ") && text.trim_end().ends_with("</svg>"));
        }
    }
}
