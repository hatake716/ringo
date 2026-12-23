//! Sibling image scanning, natural sort, rotation and zoom math.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "svg", "bmp", "tif", "tiff", "jxl", "ico", "avif",
];

pub fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let si = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na: u128 = std::str::from_utf8(&ab[si..i])
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let nb: u128 = std::str::from_utf8(&bb[sj..j])
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            match na.cmp(&nb) {
                Ordering::Equal => match (i - si).cmp(&(j - sj)) {
                    Ordering::Equal => continue,
                    other => return other,
                },
                other => return other,
            }
        } else {
            let ca = ab[i].to_ascii_lowercase();
            let cb = bb[j].to_ascii_lowercase();
            match ca.cmp(&cb) {
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                other => return other,
            }
        }
    }
    ab.len().cmp(&bb.len())
}

pub fn scan_siblings(target: &Path) -> Vec<PathBuf> {
    let Some(dir) = target.parent() else {
        return vec![target.to_path_buf()];
    };
    let Ok(rd) = fs::read_dir(dir) else {
        return vec![target.to_path_buf()];
    };
    let mut items: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_supported_image(p))
        .collect();
    items.sort_by(|a, b| {
        let an = a.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|s| s.to_str()).unwrap_or("");
        natural_cmp(an, bn)
    });
    if items.is_empty() {
        vec![target.to_path_buf()]
    } else {
        items
    }
}

pub fn rotated_dimensions(w: f64, h: f64, quarter_turns: u8) -> (f64, f64) {
    if quarter_turns % 2 == 1 {
        (h, w)
    } else {
        (w, h)
    }
}

pub fn fit_scale(img_w: f64, img_h: f64, view_w: f64, view_h: f64) -> f64 {
    if img_w <= 0.0 || img_h <= 0.0 || view_w <= 0.0 || view_h <= 0.0 {
        return 1.0;
    }
    let sx = (view_w - 24.0).max(16.0) / img_w;
    let sy = (view_h - 24.0).max(16.0) / img_h;
    sx.min(sy).clamp(0.02, 16.0)
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sorting_and_extensions() {
        assert!(is_supported_image(Path::new("photo.WEBP")));
        assert!(is_supported_image(Path::new("art.jxl")));
        assert!(!is_supported_image(Path::new("doc.pdf")));

        let mut names = vec!["img10.png", "img2.png", "img1.png", "img20.png"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["img1.png", "img2.png", "img10.png", "img20.png"]);
    }

    #[test]
    fn rotation_and_fit_math() {
        assert_eq!(rotated_dimensions(800.0, 600.0, 0), (800.0, 600.0));
        assert_eq!(rotated_dimensions(800.0, 600.0, 1), (600.0, 800.0));
        let s = fit_scale(1000.0, 500.0, 524.0, 524.0);
        assert!((s - 0.5).abs() < 1e-6);
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
    }
}
