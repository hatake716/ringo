//! Crisp Cairo vector illustrations for each slide of Ringo Welcome Tour.
//! Adapts automatically to Light / Dark appearance mode.

use std::f64::consts::PI;

use gtk::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeroScene {
    Welcome,
    DesktopLayout,
    InstallApps,
    FirstBootUpdate,
    AiMaintenance,
    ManualMaintenance,
    ReadyToStart,
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI * 0.5, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI * 0.5);
    cr.arc(x + r, y + h - r, r, PI * 0.5, PI);
    cr.arc(x + r, y + r, r, PI, PI * 1.5);
    cr.close_path();
}

fn draw_backdrop(cr: &cairo::Context, w: f64, h: f64, dark: bool, accent_rgb: (f64, f64, f64)) {
    rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, 16.0);
    let bg = cairo::LinearGradient::new(0.0, 0.0, w, h);
    if dark {
        bg.add_color_stop_rgba(0.0, 0.07, 0.11, 0.20, 0.96);
        bg.add_color_stop_rgba(0.55, 0.08, 0.12, 0.22, 0.96);
        bg.add_color_stop_rgba(1.0, 0.12, 0.09, 0.22, 0.96);
    } else {
        bg.add_color_stop_rgba(0.0, 0.93, 0.96, 1.00, 0.98);
        bg.add_color_stop_rgba(0.55, 0.95, 0.96, 0.99, 0.98);
        bg.add_color_stop_rgba(1.0, 0.92, 0.94, 0.99, 0.98);
    }
    let _ = cr.set_source(&bg);
    let _ = cr.fill_preserve();

    // Soft prism radial glow
    let glow = cairo::RadialGradient::new(w * 0.28, h * 0.35, 8.0, w * 0.28, h * 0.35, w * 0.45);
    glow.add_color_stop_rgba(0.0, accent_rgb.0, accent_rgb.1, accent_rgb.2, if dark { 0.26 } else { 0.16 });
    glow.add_color_stop_rgba(1.0, accent_rgb.0, accent_rgb.1, accent_rgb.2, 0.0);
    let _ = cr.set_source(&glow);
    let _ = cr.fill_preserve();

    let glow2 = cairo::RadialGradient::new(w * 0.78, h * 0.70, 6.0, w * 0.78, h * 0.70, w * 0.38);
    glow2.add_color_stop_rgba(0.0, 0.16, 0.84, 0.92, if dark { 0.20 } else { 0.14 });
    glow2.add_color_stop_rgba(1.0, 0.16, 0.84, 0.92, 0.0);
    let _ = cr.set_source(&glow2);
    let _ = cr.fill_preserve();

    if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
    } else {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.09);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

fn draw_ringo_emblem(cr: &cairo::Context, cx: f64, cy: f64, size: f64) {
    let (cols, rows, spans) = ringo_common::emblem::silhouette_spans();
    if cols == 0 || rows == 0 {
        return;
    }
    let cell = size / (cols.max(rows) as f64);
    let x0 = cx - (cols as f64 * cell) * 0.5;
    let y0 = cy - (rows as f64 * cell) * 0.5;

    // 5-band Ringo prism gradient
    let grad = cairo::LinearGradient::new(x0, y0, x0 + size, y0 + size);
    grad.add_color_stop_rgb(0.00, 0.16, 1.00, 0.89); // mint cyan
    grad.add_color_stop_rgb(0.28, 0.10, 0.82, 1.00); // sky
    grad.add_color_stop_rgb(0.55, 0.04, 0.52, 1.00); // ringo blue
    grad.add_color_stop_rgb(0.78, 0.36, 0.46, 1.00); // indigo
    grad.add_color_stop_rgb(1.00, 0.54, 0.40, 1.00); // violet
    let _ = cr.set_source(&grad);

    for (row, start, end) in spans {
        let rx = x0 + start as f64 * cell;
        let ry = y0 + row as f64 * cell;
        let rw = (end - start) as f64 * cell;
        let rh = cell + 0.35;
        rounded_rect(cr, rx, ry, rw, rh, cell * 0.24);
        let _ = cr.fill();
    }
}

fn draw_text_centered(cr: &cairo::Context, cx: f64, cy: f64, text: &str, size: f64, bold: bool) {
    cr.select_font_face(
        "Noto Sans CJK JP",
        cairo::FontSlant::Normal,
        if bold {
            cairo::FontWeight::Bold
        } else {
            cairo::FontWeight::Normal
        },
    );
    cr.set_font_size(size);
    if let Ok(ext) = cr.text_extents(text) {
        cr.move_to(cx - ext.width() * 0.5 - ext.x_bearing(), cy + ext.height() * 0.5 - (ext.height() + ext.y_bearing()));
        let _ = cr.show_text(text);
    }
}

fn draw_glass_card(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64, dark: bool) {
    rounded_rect(cr, x, y, w, h, r);
    if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.78);
    }
    let _ = cr.fill_preserve();
    if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
    } else {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.11);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

fn draw_arrow(cr: &cairo::Context, x1: f64, y1: f64, x2: f64, y2: f64, dark: bool) {
    if dark {
        cr.set_source_rgba(0.60, 0.82, 1.0, 0.85);
    } else {
        cr.set_source_rgba(0.05, 0.42, 0.88, 0.85);
    }
    cr.set_line_width(2.0);
    cr.move_to(x1, y1);
    cr.line_to(x2, y2);
    let _ = cr.stroke();

    let angle = (y2 - y1).atan2(x2 - x1);
    let head = 7.0;
    cr.move_to(x2, y2);
    cr.line_to(x2 - head * (angle - 0.5).cos(), y2 - head * (angle - 0.5).sin());
    cr.line_to(x2 - head * (angle + 0.5).cos(), y2 - head * (angle + 0.5).sin());
    cr.close_path();
    let _ = cr.fill();
}

fn draw_scene(cr: &cairo::Context, w: f64, h: f64, scene: HeroScene, dark: bool) {
    let fg = if dark { (0.95, 0.96, 0.99) } else { (0.11, 0.13, 0.18) };
    let dim = if dark { (0.72, 0.77, 0.86) } else { (0.34, 0.39, 0.48) };

    match scene {
        HeroScene::Welcome => {
            draw_backdrop(cr, w, h, dark, (0.04, 0.52, 1.0));
            // Left: glowing Ringo emblem badge
            let ex = w * 0.23;
            let ey = h * 0.50;
            let glow = cairo::RadialGradient::new(ex, ey, 6.0, ex, ey, h * 0.42);
            glow.add_color_stop_rgba(0.0, 0.10, 0.78, 1.0, if dark { 0.34 } else { 0.22 });
            glow.add_color_stop_rgba(1.0, 0.10, 0.78, 1.0, 0.0);
            cr.arc(ex, ey, h * 0.42, 0.0, 2.0 * PI);
            let _ = cr.set_source(&glow);
            let _ = cr.fill();
            draw_ringo_emblem(cr, ex, ey, (h * 0.58).min(96.0));

            // Right: mini Ringo Liquid Glass desktop preview
            let dx = w * 0.44;
            let dy = h * 0.14;
            let dw = w * 0.48;
            let dh = h * 0.72;
            draw_glass_card(cr, dx, dy, dw, dh, 12.0, dark);
            // Menu bar + notch
            rounded_rect(cr, dx + 6.0, dy + 6.0, dw - 12.0, 12.0, 5.0);
            cr.set_source_rgba(0.04, 0.52, 1.0, if dark { 0.22 } else { 0.14 });
            let _ = cr.fill();
            rounded_rect(cr, dx + dw * 0.36, dy + 5.0, dw * 0.28, 14.0, 7.0);
            cr.set_source_rgba(0.05, 0.06, 0.09, 0.90);
            let _ = cr.fill();
            // Two auto-tiled windows
            draw_glass_card(cr, dx + 12.0, dy + 26.0, dw * 0.45, dh - 56.0, 8.0, dark);
            draw_glass_card(cr, dx + 18.0 + dw * 0.45, dy + 26.0, dw * 0.46 - 12.0, dh - 56.0, 8.0, dark);
            // Mini Dock with 5 colored icons
            let dock_w = dw * 0.48;
            let dock_x = dx + (dw - dock_w) * 0.5;
            let dock_y = dy + dh - 22.0;
            draw_glass_card(cr, dock_x, dock_y, dock_w, 16.0, 8.0, dark);
            let icon_colors = [
                (0.10, 0.80, 1.0),
                (0.20, 0.85, 0.55),
                (0.45, 0.52, 0.98),
                (0.96, 0.62, 0.18),
                (0.22, 0.62, 1.0),
            ];
            let step = dock_w / 6.0;
            for (i, (r, g, b)) in icon_colors.iter().enumerate() {
                rounded_rect(cr, dock_x + step * (i as f64 + 0.65), dock_y + 3.5, 9.0, 9.0, 3.0);
                cr.set_source_rgb(*r, *g, *b);
                let _ = cr.fill();
            }
        }
        HeroScene::DesktopLayout => {
            draw_backdrop(cr, w, h, dark, (0.34, 0.48, 1.0));
            let mx = w * 0.08;
            let my = h * 0.12;
            let mw = w * 0.84;
            let mh = h * 0.76;
            draw_glass_card(cr, mx, my, mw, mh, 12.0, dark);

            // Top bar + Notch callout
            rounded_rect(cr, mx + 8.0, my + 6.0, mw - 16.0, 16.0, 6.0);
            cr.set_source_rgba(0.04, 0.52, 1.0, if dark { 0.18 } else { 0.12 });
            let _ = cr.fill();
            rounded_rect(cr, mx + mw * 0.37, my + 5.0, mw * 0.26, 18.0, 9.0);
            cr.set_source_rgba(0.05, 0.06, 0.09, 0.92);
            let _ = cr.fill();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            draw_text_centered(cr, mx + mw * 0.5, my + 14.0, "ノッチ (メディア・時計)", 9.0, true);

            // Auto-tiled workspace + Spotlight pill
            let wx = mx + 14.0;
            let wy = my + 30.0;
            let ww = (mw - 36.0) * 0.5;
            let wh = mh - 68.0;
            draw_glass_card(cr, wx, wy, ww, wh, 8.0, dark);
            draw_glass_card(cr, wx + ww + 8.0, wy, ww, wh, 8.0, dark);
            cr.set_source_rgb(dim.0, dim.1, dim.2);
            draw_text_centered(cr, wx + ww * 0.5, wy + wh * 0.5, "自動タイリング (左)", 10.5, false);
            draw_text_centered(cr, wx + ww * 1.5 + 8.0, wy + wh * 0.5, "自動タイリング (右)", 10.5, false);

            // Spotlight pill overlay
            let sp_w = mw * 0.42;
            let sp_x = mx + (mw - sp_w) * 0.5;
            let sp_y = wy + wh * 0.18;
            rounded_rect(cr, sp_x, sp_y, sp_w, 22.0, 11.0);
            cr.set_source_rgba(0.04, 0.52, 1.0, if dark { 0.85 } else { 0.90 });
            let _ = cr.fill();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            draw_text_centered(cr, sp_x + sp_w * 0.5, sp_y + 11.0, "Spotlight — アプリ / ファイル / AI 質問", 9.5, true);

            // Bottom Dock with 5 labeled pills
            let dock_w = mw * 0.84;
            let dock_x = mx + (mw - dock_w) * 0.5;
            let dock_y = my + mh - 30.0;
            draw_glass_card(cr, dock_x, dock_y, dock_w, 24.0, 12.0, dark);
            let dock_labels = ["Spotlight", "端末", "システム設定", "システム管理", "Files"];
            let seg = dock_w / dock_labels.len() as f64;
            for (i, label) in dock_labels.iter().enumerate() {
                let cx = dock_x + seg * (i as f64 + 0.5);
                cr.set_source_rgb(fg.0, fg.1, fg.2);
                draw_text_centered(cr, cx, dock_y + 12.0, label, 9.5, true);
            }
        }
        HeroScene::InstallApps => {
            draw_backdrop(cr, w, h, dark, (0.04, 0.52, 1.0));
            let pillars = [
                ("Ringo ソフトウェア", "flatpak-apps.json 自動宣言", (0.08, 0.62, 1.00)),
                ("AI エージェント", "local.nix / Flatpak を最適判断", (0.42, 0.46, 1.00)),
                ("手動 Flake 編集", "check → build → switch", (0.20, 0.82, 0.52)),
            ];
            let margin = w * 0.06;
            let gap = w * 0.05;
            let cw = (w - margin * 2.0 - gap * 2.0) / 3.0;
            let ch = h * 0.62;
            let y = (h - ch) * 0.5;
            for (i, (title, sub, (r, g, b))) in pillars.iter().enumerate() {
                let x = margin + i as f64 * (cw + gap);
                draw_glass_card(cr, x, y, cw, ch, 12.0, dark);
                rounded_rect(cr, x + 12.0, y + 12.0, cw - 24.0, 6.0, 3.0);
                cr.set_source_rgb(*r, *g, *b);
                let _ = cr.fill();
                cr.set_source_rgb(fg.0, fg.1, fg.2);
                draw_text_centered(cr, x + cw * 0.5, y + ch * 0.44, title, 11.5, true);
                cr.set_source_rgb(dim.0, dim.1, dim.2);
                draw_text_centered(cr, x + cw * 0.5, y + ch * 0.68, sub, 9.5, false);
            }
        }
        HeroScene::FirstBootUpdate => {
            draw_backdrop(cr, w, h, dark, (0.16, 0.80, 0.45));
            let cards = [
                ("検証済み stable", 0.20, 0.72, 0.96),
                ("署名付きキャッシュ", 0.34, 0.52, 0.98),
                ("Flatpak 同時更新", 0.58, 0.42, 0.98),
            ];
            let lx = w * 0.08;
            let cw = w * 0.30;
            let ch = h * 0.21;
            let gap = h * 0.07;
            let start_y = (h - (ch * 3.0 + gap * 2.0)) * 0.5;

            let target_x = w * 0.67;
            let target_y = h * 0.50;
            for (i, (label, r, g, b)) in cards.iter().enumerate() {
                let cy = start_y + i as f64 * (ch + gap);
                draw_glass_card(cr, lx, cy, cw, ch, 9.0, dark);
                rounded_rect(cr, lx + 8.0, cy + ch * 0.25, 6.0, ch * 0.50, 3.0);
                cr.set_source_rgb(*r, *g, *b);
                let _ = cr.fill();
                cr.set_source_rgb(fg.0, fg.1, fg.2);
                draw_text_centered(cr, lx + cw * 0.54, cy + ch * 0.50, label, 10.5, true);
                draw_arrow(cr, lx + cw + 8.0, cy + ch * 0.5, target_x - 52.0, target_y, dark);
            }

            // Right: glowing update completion ring
            let radius = (h * 0.31).min(48.0);
            cr.arc(target_x, target_y, radius, 0.0, 2.0 * PI);
            cr.set_source_rgba(0.18, 0.82, 0.42, if dark { 0.20 } else { 0.14 });
            let _ = cr.fill_preserve();
            cr.set_source_rgb(0.18, 0.82, 0.42);
            cr.set_line_width(4.0);
            let _ = cr.stroke();

            // Checkmark
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.move_to(target_x - 14.0, target_y + 1.0);
            cr.line_to(target_x - 3.0, target_y + 12.0);
            cr.line_to(target_x + 17.0, target_y - 11.0);
            cr.set_line_width(4.5);
            let _ = cr.stroke();

            cr.set_source_rgb(fg.0, fg.1, fg.2);
            draw_text_centered(cr, target_x, target_y + radius + 16.0, "システムアップデート（推奨）", 11.0, true);
        }
        HeroScene::AiMaintenance => {
            draw_backdrop(cr, w, h, dark, (0.42, 0.44, 1.0));
            let stages = [
                ("1. プロンプト入力", "保守・アプリ追加を相談", (0.10, 0.78, 0.96)),
                ("2. AI エージェント", "Claude / Codex / Antigravity", (0.38, 0.48, 1.0)),
                ("3. 宣言的に安全検証", "/etc/nixos 編集 → ビルド確認", (0.20, 0.82, 0.48)),
            ];
            let margin = w * 0.06;
            let gap = w * 0.055;
            let cw = (w - margin * 2.0 - gap * 2.0) / 3.0;
            let ch = h * 0.62;
            let y = (h - ch) * 0.5;
            for (i, (title, sub, (r, g, b))) in stages.iter().enumerate() {
                let x = margin + i as f64 * (cw + gap);
                draw_glass_card(cr, x, y, cw, ch, 12.0, dark);
                rounded_rect(cr, x + 12.0, y + 12.0, cw - 24.0, 6.0, 3.0);
                cr.set_source_rgb(*r, *g, *b);
                let _ = cr.fill();
                cr.set_source_rgb(fg.0, fg.1, fg.2);
                draw_text_centered(cr, x + cw * 0.5, y + ch * 0.44, title, 11.5, true);
                cr.set_source_rgb(dim.0, dim.1, dim.2);
                draw_text_centered(cr, x + cw * 0.5, y + ch * 0.68, sub, 9.5, false);
                if i < 2 {
                    draw_arrow(cr, x + cw + 4.0, y + ch * 0.5, x + cw + gap - 4.0, y + ch * 0.5, dark);
                }
            }
        }
        HeroScene::ManualMaintenance => {
            draw_backdrop(cr, w, h, dark, (0.94, 0.64, 0.14));
            // Left: amber caution badge
            let bx = w * 0.07;
            let by = h * 0.22;
            let bw = w * 0.30;
            let bh = h * 0.56;
            rounded_rect(cr, bx, by, bw, bh, 12.0);
            cr.set_source_rgba(0.95, 0.62, 0.12, if dark { 0.20 } else { 0.16 });
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.95, 0.62, 0.12, 0.72);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
            cr.set_source_rgb(0.96, 0.64, 0.12);
            draw_text_centered(cr, bx + bw * 0.5, by + bh * 0.36, "⚠ 上級者向け", 13.0, true);
            cr.set_source_rgb(fg.0, fg.1, fg.2);
            draw_text_centered(cr, bx + bw * 0.5, by + bh * 0.66, "通常は AI 保守を推奨", 10.0, false);

            // Right: declarative NixOS tree card
            let tx = w * 0.42;
            let ty = h * 0.14;
            let tw = w * 0.51;
            let th = h * 0.72;
            draw_glass_card(cr, tx, ty, tw, th, 12.0, dark);
            let lines = [
                "/etc/nixos/ (薄いホスト構成)",
                "  ├── flake.nix              (ringo/stable 参照)",
                "  ├── local.nix              (Nix パッケージ・設定)",
                "  ├── flatpak-apps.json      (Flatpak 宣言管理)",
                "  └── nix flake check → nixos-rebuild switch / --rollback",
            ];
            cr.select_font_face("Fira Mono", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
            cr.set_font_size(10.5);
            for (idx, line) in lines.iter().enumerate() {
                if idx == 0 {
                    cr.set_source_rgb(0.95, 0.66, 0.16);
                } else {
                    cr.set_source_rgb(fg.0, fg.1, fg.2);
                }
                cr.move_to(tx + 16.0, ty + 24.0 + idx as f64 * 19.0);
                let _ = cr.show_text(line);
            }
        }
        HeroScene::ReadyToStart => {
            draw_backdrop(cr, w, h, dark, (0.14, 0.78, 0.68));
            let ex = w * 0.24;
            let ey = h * 0.50;
            draw_ringo_emblem(cr, ex, ey, (h * 0.56).min(92.0));

            let badges = [
                ("1. 一括アップデート", (0.18, 0.80, 0.44)),
                ("2. AI エージェントで保守・拡張", (0.10, 0.64, 1.00)),
                ("3. Ringo SPモードで実機最適化", (0.52, 0.42, 1.00)),
            ];
            let bx = w * 0.44;
            let bw = w * 0.48;
            let bh = h * 0.22;
            let gap = h * 0.07;
            let sy = (h - (bh * 3.0 + gap * 2.0)) * 0.5;
            for (i, (text, (r, g, b))) in badges.iter().enumerate() {
                let y = sy + i as f64 * (bh + gap);
                draw_glass_card(cr, bx, y, bw, bh, 10.0, dark);
                cr.arc(bx + 18.0, y + bh * 0.5, 6.0, 0.0, 2.0 * PI);
                cr.set_source_rgb(*r, *g, *b);
                let _ = cr.fill();
                cr.set_source_rgb(fg.0, fg.1, fg.2);
                draw_text_centered(cr, bx + bw * 0.54, y + bh * 0.5, text, 11.0, true);
            }
        }
    }
}

pub fn build_hero_canvas(scene: HeroScene) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_height(156);
    area.set_hexpand(true);
    area.add_css_class("tour-hero-canvas");
    area.set_draw_func(move |_area, cr, width, height| {
        if width <= 2 || height <= 2 {
            return;
        }
        let dark = adw::StyleManager::default().is_dark();
        draw_scene(cr, width as f64, height as f64, scene, dark);
    });
    area
}
