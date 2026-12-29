//! Dynamic proportional UI scaling and layout state for `system-manager`.

pub const MIN_WINDOW_W: i32 = 360;
pub const MIN_WINDOW_H: i32 = 360;
const REF_W: f64 = 1040.0;
const REF_H: f64 = 740.0;
pub const MIN_SCALE: f64 = 0.78;
pub const MAX_SCALE: f64 = 1.00;
const SCALE_STEP: f64 = 0.02;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutState {
    pub win_width: i32,
    pub win_height: i32,
    pub content_width: i32,
    pub scale: f64,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            win_width: 1120,
            win_height: 820,
            content_width: 900,
            scale: MAX_SCALE,
        }
    }
}

/// Compute quantized UI scale factor in `[MIN_SCALE, MAX_SCALE]` from window size.
pub fn compute_scale(win_w: i32, win_h: i32) -> f64 {
    if win_w <= 0 || win_h <= 0 {
        return MAX_SCALE;
    }
    let tw = ((win_w as f64 - MIN_WINDOW_W as f64) / (REF_W - MIN_WINDOW_W as f64)).clamp(0.0, 1.0);
    let th = ((win_h as f64 - MIN_WINDOW_H as f64) / (REF_H - MIN_WINDOW_H as f64)).clamp(0.0, 1.0);
    let raw = MIN_SCALE + (MAX_SCALE - MIN_SCALE) * tw.min(th);
    let quantized = (raw / SCALE_STEP).round() * SCALE_STEP;
    ((quantized * 100.0).round() / 100.0).clamp(MIN_SCALE, MAX_SCALE)
}

/// Map UI scale in `[MIN_SCALE, MAX_SCALE]` to spacing scale in `[0.50, 1.00]`.
pub fn space_scale(scale: f64) -> f64 {
    let s = sanitize_scale(scale);
    let t = ((s - MIN_SCALE) / (MAX_SCALE - MIN_SCALE)).clamp(0.0, 1.0);
    0.50 + 0.50 * t
}

fn sanitize_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        MAX_SCALE
    }
}

/// Scale a floating-point pixel value proportionally with a minimum floor, rounded to 0.1px.
pub fn scaled_px(base: f64, scale: f64, min_px: f64) -> f64 {
    let s = sanitize_scale(scale);
    let val = (base * s).max(min_px);
    (val * 10.0).round() / 10.0
}

/// Scale an integer pixel size proportionally with a minimum floor.
pub fn scaled_i32(base: i32, scale: f64, min_px: i32) -> i32 {
    let s = sanitize_scale(scale);
    ((base as f64 * s).round() as i32).max(min_px)
}

/// Scale container spacing / padding using `space_scale(scale)` with a minimum floor.
pub fn scaled_spacing(base: i32, scale: f64, min_px: i32) -> i32 {
    let sp = space_scale(scale);
    ((base as f64 * sp).round() as i32).max(min_px)
}

fn lerp_px(min_px: f64, base_px: f64, t: f64) -> f64 {
    let val = min_px + (base_px - min_px) * t.clamp(0.0, 1.0);
    (val * 10.0).round() / 10.0
}

fn lerp_i32(min_px: f64, base_px: f64, t: f64) -> i32 {
    (min_px + (base_px - min_px) * t.clamp(0.0, 1.0)).round() as i32
}

/// Build scoped GTK4 CSS overriding typography, padding, header/sidebar heights,
/// and compact controls proportionally for `scale`.
pub fn scale_css(scale: f64) -> String {
    let s = sanitize_scale(scale);
    let t = ((s - MIN_SCALE) / (MAX_SCALE - MIN_SCALE)).clamp(0.0, 1.0);
    let sp = space_scale(s);

    let base_font = scaled_px(13.0, s, 10.4);
    let hdr_h = lerp_i32(38.0, 52.0, t);
    let hdr_pad_x = lerp_i32(6.0, 12.0, t);
    let dlg_hdr_h = lerp_i32(38.0, 48.0, t);
    let dlg_hdr_pad_x = lerp_i32(6.0, 10.0, t);
    let hdr_title_font = lerp_px(11.5, 14.0, t);

    let sb_sec_top = lerp_i32(7.0, 14.0, t);
    let sb_sec_x = lerp_i32(8.0, 16.0, t);
    let sb_sec_bot = lerp_i32(2.0, 4.0, t);
    let sb_sec_font = lerp_px(9.5, 11.0, t);
    let sb_list_top = lerp_i32(1.0, 2.0, t);
    let sb_list_bot = lerp_i32(5.0, 10.0, t);
    let sb_row_h = lerp_i32(25.0, 30.0, t);
    let sb_row_mx = lerp_i32(4.0, 8.0, t);
    let sb_row_px = lerp_i32(6.0, 10.0, t);
    let sb_row_rad = lerp_i32(6.0, 8.0, t);
    let sb_icon_sz = lerp_i32(14.0, 16.0, t);
    let sb_icon_mw = lerp_i32(15.0, 18.0, t);
    let sb_lbl_font = lerp_px(11.0, 13.0, t);
    let sb_foot_py = lerp_i32(6.0, 10.0, t);
    let sb_foot_px = lerp_i32(8.0, 14.0, t);
    let sb_foot_font = lerp_px(10.0, 11.5, t);

    let tb_btn_sz = lerp_i32(24.0, 30.0, t);
    let hdr_act_h = lerp_i32(23.0, 28.0, t);
    let hdr_act_px = lerp_i32(7.0, 11.0, t);
    let hdr_act_font = lerp_px(10.5, 12.0, t);
    let pill_py = lerp_i32(2.0, 3.0, t);
    let pill_px = lerp_i32(7.0, 10.0, t);
    let pill_font = lerp_px(10.0, 11.5, t);

    let page_pt = lerp_i32(10.0, 20.0, t);
    let page_px = lerp_i32(12.0, 28.0, t);
    let page_pb = lerp_i32(14.0, 28.0, t);
    let page_title_font = lerp_px(16.0, 22.0, t);
    let page_sub_font = lerp_px(10.5, 12.5, t);
    let sec_title_font = lerp_px(11.5, 13.5, t);
    let card_title_font = lerp_px(11.5, 14.0, t);
    let metric_val_font = lerp_px(15.5, 22.0, t);
    let detail_font = lerp_px(10.5, 13.0, t);
    let muted_font = lerp_px(10.0, 12.0, t);
    let caption_font = lerp_px(9.5, 11.5, t);

    let card_py = lerp_i32(10.0, 16.0, t);
    let card_px = lerp_i32(11.0, 18.0, t);
    let card_rad = lerp_i32(9.0, 12.0, t);
    let mcard_py = lerp_i32(9.0, 14.0, t);
    let mcard_px = lerp_i32(10.0, 16.0, t);
    let fcard_pad = lerp_i32(10.0, 16.0, t);
    let badge_sz = lerp_i32(22.0, 28.0, t);
    let badge_rad = lerp_i32(6.0, 8.0, t);
    let badge_icon = lerp_i32(13.0, 16.0, t);
    let list_row_py = lerp_i32(7.0, 11.0, t);
    let list_row_px = lerp_i32(10.0, 16.0, t);
    let conn_row_py = lerp_i32(7.0, 12.0, t);
    let conn_row_px = lerp_i32(10.0, 16.0, t);
    let storage_py = lerp_i32(6.0, 10.0, t);

    let banner_py = lerp_i32(9.0, 14.0, t);
    let banner_px = lerp_i32(11.0, 18.0, t);
    let err_py = lerp_i32(7.0, 10.0, t);
    let err_px = lerp_i32(10.0, 14.0, t);
    let err_mt = lerp_i32(8.0, 12.0, t);
    let err_mx = lerp_i32(10.0, 16.0, t);
    let err_font = lerp_px(10.5, 12.5, t);
    let sm_badge_py = lerp_i32(1.0, 2.0, t);
    let sm_badge_px = lerp_i32(6.0, 8.0, t);
    let sm_badge_font = lerp_px(9.5, 11.0, t);

    let seg_btn_h = lerp_i32(20.0, 24.0, t);
    let seg_btn_py = lerp_i32(1.0, 2.0, t);
    let seg_btn_px = lerp_i32(8.0, 16.0, t);
    let seg_btn_font = lerp_px(10.5, 12.5, t);
    let seg_pad = ((3.0 * sp).round() as i32).max(2);
    let plot_pad = lerp_i32(3.0, 6.0, t);
    let inline_font = lerp_px(11.5, 14.0, t);
    let inline_h = lerp_i32(22.0, 26.0, t);
    let link_font = lerp_px(10.0, 12.0, t);
    let link_h = lerp_i32(20.0, 24.0, t);

    let strip_py = lerp_i32(8.0, 12.0, t);
    let strip_px = lerp_i32(11.0, 18.0, t);
    let proc_pt = lerp_i32(7.0, 14.0, t);
    let proc_px = lerp_i32(9.0, 18.0, t);
    let proc_pb = lerp_i32(8.0, 14.0, t);
    let htop_py = lerp_i32(7.0, 12.0, t);
    let htop_px = lerp_i32(10.0, 16.0, t);
    let drop_h = lerp_i32(22.0, 28.0, t);
    let drop_px = lerp_i32(6.0, 10.0, t);
    let drop_font = lerp_px(10.0, 12.0, t);
    let tpill_h = lerp_i32(21.0, 26.0, t);
    let tpill_px = lerp_i32(7.0, 10.0, t);
    let tpill_font = lerp_px(10.0, 11.5, t);
    let colview_font = lerp_px(10.0, 12.0, t);
    let colhdr_h = lerp_i32(23.0, 28.0, t);
    let colhdr_py = lerp_i32(1.0, 2.0, t);
    let colhdr_px = lerp_i32(4.0, 8.0, t);
    let colhdr_font = lerp_px(9.5, 11.0, t);
    let proc_row_h = lerp_i32(21.0, 26.0, t);
    let proc_cell_py = lerp_i32(1.0, 2.0, t);
    let proc_cell_px = lerp_i32(4.0, 6.0, t);
    let proc_cell_font = lerp_px(10.0, 12.0, t);
    let actbar_py = lerp_i32(5.0, 8.0, t);
    let actbar_px = lerp_i32(8.0, 12.0, t);
    let actbtn_h = lerp_i32(22.0, 28.0, t);
    let actbtn_px = lerp_i32(7.0, 11.0, t);
    let actbtn_font = lerp_px(10.0, 12.0, t);

    format!(
        "/* Adaptive proportional UI scale (scale={s:.2}, space={sp:.2}) */\n\
         window.system-manager:not(.system-manager-dialog),\n\
         window.system-manager.background:not(.system-manager-dialog),\n\
         window.system-manager:backdrop:not(.system-manager-dialog),\n\
         window.system-manager.background:backdrop:not(.system-manager-dialog),\n\
         dialog.system-manager-dialog,\n\
         window.system-manager-dialog,\n\
         window.system-manager-dialog:backdrop,\n\
         dialog.system-manager-dialog sheet {{\n\
           font-size: {base_font:.1}px;\n\
         }}\n\
         .system-manager .sm-sidebar > .top-bar,\n\
         .system-manager .sm-sidebar headerbar.sm-sidebar-header,\n\
         .system-manager .sm-sidebar headerbar.sm-sidebar-header:backdrop,\n\
         .system-manager headerbar.sm-content-header,\n\
         .system-manager headerbar.sm-content-header:backdrop {{\n\
           min-height: {hdr_h}px;\n\
           padding: 0 {hdr_pad_x}px;\n\
         }}\n\
         .system-manager-dialog headerbar.sm-dialog-header,\n\
         .system-manager-dialog headerbar.sm-dialog-header:backdrop {{\n\
           min-height: {dlg_hdr_h}px;\n\
           padding: 0 {dlg_hdr_pad_x}px;\n\
         }}\n\
         .system-manager .sm-header-title {{\n\
           font-size: {hdr_title_font:.1}px;\n\
         }}\n\
         .system-manager list.sm-sidebar-list,\n\
         .system-manager list.sm-sidebar-list:backdrop {{\n\
           padding: {sb_list_top}px 0 {sb_list_bot}px;\n\
         }}\n\
         .system-manager label.sm-sidebar-section {{\n\
           margin: {sb_sec_top}px {sb_sec_x}px {sb_sec_bot}px;\n\
           font-size: {sb_sec_font:.1}px;\n\
         }}\n\
         .system-manager label.sm-sidebar-section.first {{\n\
           margin-top: {sb_sec_bot}px;\n\
         }}\n\
         .system-manager list.sm-sidebar-list > row.sm-sidebar-row {{\n\
           min-height: {sb_row_h}px;\n\
           margin: 1px {sb_row_mx}px;\n\
           padding: 0 {sb_row_px}px;\n\
           border-radius: {sb_row_rad}px;\n\
         }}\n\
         .system-manager image.sm-sidebar-icon {{\n\
           -gtk-icon-size: {sb_icon_sz}px;\n\
           min-width: {sb_icon_mw}px;\n\
         }}\n\
         .system-manager label.sm-sidebar-label {{\n\
           font-size: {sb_lbl_font:.1}px;\n\
         }}\n\
         .system-manager .sm-sidebar-footer {{\n\
           padding: {sb_foot_py}px {sb_foot_px}px;\n\
         }}\n\
         .system-manager .sm-sidebar-footer label {{\n\
           font-size: {sb_foot_font:.1}px;\n\
         }}\n\
         .system-manager headerbar.sm-content-header button.flat.sm-toolbar-btn {{\n\
           min-width: {tb_btn_sz}px;\n\
           min-height: {tb_btn_sz}px;\n\
         }}\n\
         .system-manager headerbar.sm-content-header button.sm-header-action {{\n\
           min-height: {hdr_act_h}px;\n\
           padding: 0 {hdr_act_px}px;\n\
           font-size: {hdr_act_font:.1}px;\n\
         }}\n\
         .system-manager .sm-toolbar-pill {{\n\
           padding: {pill_py}px {pill_px}px;\n\
           font-size: {pill_font:.1}px;\n\
         }}\n\
         .system-manager .sm-page,\n\
         .system-manager-dialog .sm-page {{\n\
           padding: {page_pt}px {page_px}px {page_pb}px;\n\
         }}\n\
         .system-manager .sm-page-title {{\n\
           font-size: {page_title_font:.1}px;\n\
         }}\n\
         .system-manager .sm-page-subtitle {{\n\
           font-size: {page_sub_font:.1}px;\n\
         }}\n\
         .system-manager .sm-section-title,\n\
         .system-manager-dialog .sm-section-title {{\n\
           font-size: {sec_title_font:.1}px;\n\
         }}\n\
         .system-manager .sm-card-title,\n\
         .system-manager-dialog .sm-card-title {{\n\
           font-size: {card_title_font:.1}px;\n\
         }}\n\
         .system-manager .sm-metric-value {{\n\
           font-size: {metric_val_font:.1}px;\n\
         }}\n\
         .system-manager .sm-detail,\n\
         .system-manager-dialog .sm-detail {{\n\
           font-size: {detail_font:.1}px;\n\
         }}\n\
         .system-manager .sm-muted,\n\
         .system-manager-dialog .sm-muted {{\n\
           font-size: {muted_font:.1}px;\n\
         }}\n\
         .system-manager .sm-caption,\n\
         .system-manager-dialog .sm-caption {{\n\
           font-size: {caption_font:.1}px;\n\
         }}\n\
         .system-manager .sm-card,\n\
         .system-manager-dialog .sm-card {{\n\
           border-radius: {card_rad}px;\n\
           padding: {card_py}px {card_px}px;\n\
         }}\n\
         .system-manager .sm-metric-card {{\n\
           padding: {mcard_py}px {mcard_px}px;\n\
         }}\n\
         .system-manager .sm-fan-card {{\n\
           padding: {fcard_pad}px;\n\
         }}\n\
         .system-manager .sm-icon-badge {{\n\
           min-width: {badge_sz}px;\n\
           min-height: {badge_sz}px;\n\
           border-radius: {badge_rad}px;\n\
         }}\n\
         .system-manager .sm-icon-badge image {{\n\
           -gtk-icon-size: {badge_icon}px;\n\
         }}\n\
         .system-manager .sm-grouped-list,\n\
         .system-manager-dialog .sm-grouped-list {{\n\
           border-radius: {card_rad}px;\n\
         }}\n\
         .system-manager .sm-list-row,\n\
         .system-manager-dialog .sm-list-row {{\n\
           padding: {list_row_py}px {list_row_px}px;\n\
         }}\n\
         .system-manager .sm-conn-row {{\n\
           padding: {conn_row_py}px {conn_row_px}px;\n\
         }}\n\
         .system-manager .sm-storage-row {{\n\
           padding: {storage_py}px 0;\n\
         }}\n\
         .system-manager .sm-storage-row:last-child {{\n\
           padding-bottom: 0;\n\
         }}\n\
         .system-manager .sm-status-banner {{\n\
           padding: {banner_py}px {banner_px}px;\n\
           border-radius: {card_rad}px;\n\
         }}\n\
         .system-manager .sm-error-banner,\n\
         .system-manager-dialog .sm-error-banner {{\n\
           padding: {err_py}px {err_px}px;\n\
           margin: {err_mt}px {err_mx}px 0;\n\
           font-size: {err_font:.1}px;\n\
         }}\n\
         .system-manager .sm-badge,\n\
         .system-manager-dialog .sm-badge {{\n\
           padding: {sm_badge_py}px {sm_badge_px}px;\n\
           font-size: {sm_badge_font:.1}px;\n\
         }}\n\
         .system-manager stackswitcher.sm-segmented {{\n\
           padding: {seg_pad}px;\n\
         }}\n\
         .system-manager stackswitcher.sm-segmented > button {{\n\
           min-height: {seg_btn_h}px;\n\
           padding: {seg_btn_py}px {seg_btn_px}px;\n\
           font-size: {seg_btn_font:.1}px;\n\
         }}\n\
         .system-manager .sm-plot-frame,\n\
         .system-manager-dialog .sm-plot-frame {{\n\
           padding: {plot_pad}px;\n\
         }}\n\
         .system-manager entry.sm-inline-entry {{\n\
           font-size: {inline_font:.1}px;\n\
           min-height: {inline_h}px;\n\
         }}\n\
         .system-manager button.sm-link-btn,\n\
         .system-manager linkbutton.sm-link-btn,\n\
         .system-manager linkbutton.sm-link-btn > button {{\n\
           min-height: {link_h}px;\n\
           font-size: {link_font:.1}px;\n\
         }}\n\
         .system-manager .sm-summary-strip {{\n\
           padding: {strip_py}px {strip_px}px;\n\
         }}\n\
         .system-manager .sm-proc-page {{\n\
           padding: {proc_pt}px {proc_px}px {proc_pb}px;\n\
         }}\n\
         .system-manager .sm-htop-header {{\n\
           padding: {htop_py}px {htop_px}px;\n\
         }}\n\
         .system-manager dropdown.sm-interval-drop > button {{\n\
           min-height: {drop_h}px;\n\
           padding: 0 {drop_px}px;\n\
           font-size: {drop_font:.1}px;\n\
         }}\n\
         .system-manager button.sm-toggle-pill,\n\
         .system-manager-dialog button.sm-toggle-pill {{\n\
           min-height: {tpill_h}px;\n\
           padding: 0 {tpill_px}px;\n\
           font-size: {tpill_font:.1}px;\n\
         }}\n\
         .system-manager scrolledwindow.sm-proc-frame {{\n\
           border-radius: {card_rad}px;\n\
         }}\n\
         .system-manager columnview.sm-proc-view {{\n\
           font-size: {colview_font:.1}px;\n\
         }}\n\
         .system-manager columnview.sm-proc-view > header > button {{\n\
           min-height: {colhdr_h}px;\n\
           padding: {colhdr_py}px {colhdr_px}px;\n\
           font-size: {colhdr_font:.1}px;\n\
         }}\n\
         .system-manager columnview.sm-proc-view > listview > row {{\n\
           min-height: {proc_row_h}px;\n\
         }}\n\
         .system-manager .sm-proc-cell {{\n\
           padding: {proc_cell_py}px {proc_cell_px}px;\n\
           font-size: {proc_cell_font:.1}px;\n\
         }}\n\
         .system-manager .sm-proc-action-bar {{\n\
           padding: {actbar_py}px {actbar_px}px;\n\
         }}\n\
         .system-manager .sm-proc-action-bar button {{\n\
           min-height: {actbtn_h}px;\n\
           padding: 0 {actbtn_px}px;\n\
           font-size: {actbtn_font:.1}px;\n\
         }}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_scale_bounds_quantization_and_monotonicity() {
        assert_eq!(compute_scale(1120, 820), 1.0);
        assert_eq!(compute_scale(1920, 1080), 1.0);
        assert_eq!(compute_scale(360, 360), 0.78);
        assert_eq!(compute_scale(0, 0), 1.0);
        assert_eq!(compute_scale(-10, 500), 1.0);

        let mut prev_w = compute_scale(300, 820);
        for w in (300..=1400).step_by(20) {
            let s = compute_scale(w, 820);
            assert!(s >= MIN_SCALE && s <= MAX_SCALE);
            assert!(s >= prev_w - f64::EPSILON, "non-monotonic width at {w}: {s} < {prev_w}");
            let step_units = ((s - MIN_SCALE) / SCALE_STEP).round();
            assert!(((MIN_SCALE + step_units * SCALE_STEP) - s).abs() < 1e-9);
            prev_w = s;
        }

        let mut prev_h = compute_scale(1120, 300);
        for h in (300..=1000).step_by(20) {
            let s = compute_scale(1120, h);
            assert!(s >= MIN_SCALE && s <= MAX_SCALE);
            assert!(s >= prev_h - f64::EPSILON, "non-monotonic height at {h}: {s} < {prev_h}");
            prev_h = s;
        }
    }

    #[test]
    fn space_scale_bounds() {
        assert!((space_scale(MIN_SCALE) - 0.50).abs() < 1e-9);
        assert!((space_scale(MAX_SCALE) - 1.00).abs() < 1e-9);
        assert!((space_scale(0.89) - 0.75).abs() < 1e-9);
    }

    #[test]
    fn scale_css_handles_extremes_and_non_finite() {
        let low = scale_css(MIN_SCALE);
        let high = scale_css(MAX_SCALE);
        assert_ne!(low, high);
        assert!(low.contains("font-size: 10.4px;"));
        assert!(low.contains("font-size: 16.0px;"));
        assert!(low.contains("padding: 10px 12px 14px;"));
        assert!(high.contains("font-size: 13.0px;"));
        assert!(high.contains("font-size: 22.0px;"));
        assert!(high.contains("padding: 20px 28px 28px;"));

        assert_eq!(scale_css(0.1), low);
        assert_eq!(scale_css(2.0), high);
        assert_eq!(scale_css(f64::NAN), high);
        assert_eq!(scale_css(f64::INFINITY), high);
    }
}
