use crate::types::{DockPosition, Rect};

pub const MAX_DIRECT_IMAGE_PREVIEW_BYTES: u64 = 25 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadFileKind {
    Directory,
    Archive,
    Audio,
    Code,
    Document,
    Image,
    Pdf,
    Video,
    Other,
}

impl DownloadFileKind {
    pub fn from_filename(name: &str) -> Self {
        let ext = name
            .rsplit('.')
            .next()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        match ext.as_str() {
            "zip" | "tar" | "gz" | "xz" | "zst" | "bz2" | "7z" | "rar" => Self::Archive,
            "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" => Self::Audio,
            "rs" | "nix" | "py" | "js" | "ts" | "c" | "h" | "json" | "toml" | "sh" => Self::Code,
            "txt" | "md" | "doc" | "docx" | "odt" | "csv" | "xlsx" => Self::Document,
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "avif" | "bmp" | "ico"
            | "tif" | "tiff" | "heic" | "heif" | "jxl" => Self::Image,
            "pdf" => Self::Pdf,
            "mp4" | "mkv" | "webm" | "mov" | "avi" => Self::Video,
            _ => Self::Other,
        }
    }

    pub fn from_file_metadata(name: &str, content_type: Option<&str>, is_dir: bool) -> Self {
        if is_dir {
            return Self::Directory;
        }
        if let Some(ct) = content_type {
            let lower = ct.to_ascii_lowercase();
            if lower.starts_with("image/") {
                return Self::Image;
            }
            if lower.starts_with("video/") {
                return Self::Video;
            }
            if lower.starts_with("audio/") {
                return Self::Audio;
            }
            if lower == "application/pdf" {
                return Self::Pdf;
            }
        }
        Self::from_filename(name)
    }

    pub fn fallback_icon_name(&self) -> &'static str {
        match self {
            Self::Directory => "folder",
            Self::Archive => "package-x-generic",
            Self::Audio => "audio-x-generic",
            Self::Code => "text-x-script",
            Self::Document => "x-office-document",
            Self::Image => "image-x-generic",
            Self::Pdf => "application-pdf",
            Self::Video => "video-x-generic",
            Self::Other => "text-x-generic",
        }
    }
}

/// Return whether a non-directory download file can fall back to direct image loading via `GFileIcon`
/// when a cached freedesktop thumbnail is not yet present.
pub fn is_direct_image_preview_eligible(
    content_type: Option<&str>,
    kind: &DownloadFileKind,
    file_size_bytes: u64,
) -> bool {
    if file_size_bytes == 0 || file_size_bytes > MAX_DIRECT_IMAGE_PREVIEW_BYTES {
        return false;
    }
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("image/") {
            return !matches!(
                lower.as_str(),
                "image/vnd.adobe.photoshop" | "image/x-xcf" | "image/x-dcraw"
            );
        }
    }
    matches!(kind, DownloadFileKind::Image)
}

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadFanSlot {
    pub index: usize,
    pub x: f64,
    pub y: f64,
    pub rotation_deg: f64,
    pub scale: f64,
    pub opacity: f64,
}

/// Compute macOS-style curved Downloads arc fan tile positions relative to stage workarea.
pub fn compute_fan_arc_positions(
    item_count: usize,
    anchor_x: f64,
    anchor_y: f64,
    position: DockPosition,
    tile_size: f64,
    workarea: Rect,
) -> Vec<DownloadFanSlot> {
    if item_count == 0 {
        return Vec::new();
    }
    let step = (tile_size + 8.0).max(52.0);
    let avail_span = match position {
        DockPosition::Bottom => (anchor_y - f64::from(workarea.y) - 12.0).max(step),
        DockPosition::Top => (f64::from(workarea.y2()) - anchor_y - 12.0).max(step),
        DockPosition::Left => (f64::from(workarea.x2()) - anchor_x - 12.0).max(step),
        DockPosition::Right => (anchor_x - f64::from(workarea.x) - 12.0).max(step),
    };
    let max_slots = ((avail_span / step).floor() as usize).clamp(1, 10);
    let count = item_count.min(max_slots);

    // Direction out into desktop from anchor edge.
    let (out_dx, out_dy, bend_sign) = match position {
        DockPosition::Bottom => (-0.18_f64, -1.0_f64, -1.0_f64),
        DockPosition::Top => (-0.18_f64, 1.0_f64, -1.0_f64),
        DockPosition::Left => (1.0_f64, -0.22_f64, -1.0_f64),
        DockPosition::Right => (-1.0_f64, -0.22_f64, 1.0_f64),
    };

    let min_x = f64::from(workarea.x) + 12.0;
    let max_x = f64::from(workarea.x2()) - tile_size - 12.0;
    let min_y = f64::from(workarea.y) + 12.0;
    let max_y = f64::from(workarea.y2()) - tile_size - 12.0;

    let mut slots = Vec::with_capacity(count);
    for i in 0..count {
        let t = (i + 1) as f64;
        let curve = (t * 0.08).powi(2) * 110.0 * bend_sign;
        let raw_x = match position {
            DockPosition::Bottom | DockPosition::Top => anchor_x - tile_size * 0.5 + curve + out_dx * step * t * 0.35,
            DockPosition::Left | DockPosition::Right => anchor_x - tile_size * 0.5 + out_dx * step * t,
        };
        let raw_y = match position {
            DockPosition::Bottom | DockPosition::Top => anchor_y - tile_size * 0.5 + out_dy * step * t,
            DockPosition::Left | DockPosition::Right => anchor_y - tile_size * 0.5 + curve + out_dy * step * t * 0.35,
        };

        let x = raw_x.clamp(min_x, max_x.max(min_x));
        let y = raw_y.clamp(min_y, max_y.max(min_y));
        slots.push(DownloadFanSlot {
            index: i,
            x,
            y,
            rotation_deg: 0.0,
            scale: 1.0,
            opacity: 1.0,
        });
    }
    slots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_fan_curves_upward_inside_workarea() {
        let wa = Rect::new(0, 32, 1920, 1000);
        let slots = compute_fan_arc_positions(6, 1700.0, 1020.0, DockPosition::Bottom, 56.0, wa);
        assert_eq!(slots.len(), 6);
        assert!(slots[0].y > slots[5].y);
        for s in &slots {
            assert!(s.x >= f64::from(wa.x));
            assert!(s.y >= f64::from(wa.y));
            assert!(s.x + 56.0 <= f64::from(wa.x2()));
            assert!(s.y + 56.0 <= f64::from(wa.y2()));
        }
        for pair in slots.windows(2) {
            assert!(pair[0].y - pair[1].y >= 56.0);
        }
    }

    #[test]
    fn metadata_classification_prefers_dir_and_mime_then_extension() {
        assert_eq!(
            DownloadFileKind::from_file_metadata("AirDrop", Some("inode/directory"), true),
            DownloadFileKind::Directory
        );
        assert_eq!(
            DownloadFileKind::from_file_metadata("photo_no_ext", Some("image/webp"), false),
            DownloadFileKind::Image
        );
        assert_eq!(
            DownloadFileKind::from_file_metadata("clip", Some("video/mp4"), false),
            DownloadFileKind::Video
        );
        assert_eq!(
            DownloadFileKind::from_file_metadata("song", Some("audio/flac"), false),
            DownloadFileKind::Audio
        );
        assert_eq!(
            DownloadFileKind::from_file_metadata("manual", Some("application/pdf"), false),
            DownloadFileKind::Pdf
        );
        assert_eq!(
            DownloadFileKind::from_file_metadata("pic.heic", None, false),
            DownloadFileKind::Image
        );
        assert_eq!(DownloadFileKind::Directory.fallback_icon_name(), "folder");
    }

    #[test]
    fn direct_image_preview_eligibility_checks_type_and_size() {
        assert!(is_direct_image_preview_eligible(
            Some("image/png"),
            &DownloadFileKind::Image,
            1024
        ));
        assert!(is_direct_image_preview_eligible(
            None,
            &DownloadFileKind::Image,
            4096
        ));
        assert!(!is_direct_image_preview_eligible(
            Some("image/png"),
            &DownloadFileKind::Image,
            0
        ));
        assert!(!is_direct_image_preview_eligible(
            Some("image/png"),
            &DownloadFileKind::Image,
            MAX_DIRECT_IMAGE_PREVIEW_BYTES + 1
        ));
        assert!(!is_direct_image_preview_eligible(
            Some("image/vnd.adobe.photoshop"),
            &DownloadFileKind::Image,
            2048
        ));
        assert!(!is_direct_image_preview_eligible(
            Some("application/pdf"),
            &DownloadFileKind::Pdf,
            2048
        ));
    }
}
