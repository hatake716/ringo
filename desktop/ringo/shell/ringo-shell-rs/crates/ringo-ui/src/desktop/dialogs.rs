//! Floating macOS Liquid Glass desktop panels & dialogs (`Layer::Overlay`) and
//! movable `WidgetEditorOverlay` (`xdg_toplevel`):
//! - `ViewOptionsPanel`: 「デスクトップ」表示オプション (live icon size, grid spacing,
//!   text size, label position, item info, previews, stacks, sort order, special icons).
//! - `WidgetEditorOverlay`: 「ウィジェットを編集…」 movable gallery + active widget manager
//!   (add/remove/resize/reposition widgets, persist to dconf, live-refresh `WidgetsWindow`).
//! - `RenameDialog`: inline macOS Liquid Glass file/folder rename modal.
//! - `GetInfoDialog`: fallback macOS Get Info inspector if `files-rs --properties` is unavailable.

use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::app_launcher_widget::{
    auto_arrange_now, compute_responsive_layout, delete_launcher_config, list_launcher_apps,
    load_launcher_config, load_usage_scores, save_launcher_config, sort_apps_once,
    LauncherAppScope, LauncherArrangeMode, LauncherGridMetrics, LAUNCHER_MIN_H, LAUNCHER_MIN_W,
};
use crate::desktop::state::{
    find_free_widget_slot, format_bytes_ja, format_timestamp_ja, rename_item, save_widget_layout,
    save_world_zones, split_name_ext, summarize_directory, DesktopViewSettings, LabelPosition,
    SortMode, StackGroupBy, StartCorner,
};
use crate::glass::{make_dynamic_glass_backdrop, GlassBackdropCache};
use crate::panel::PANEL_HEIGHT;
use crate::widgets::{
    compute_widget_geometry, load_widget_layout, load_world_zones, move_widget_freely,
    resize_widget_custom_in_layout, resize_widget_in_layout, resize_widget_rect_in_layout,
    snap_widget_drop, WidgetItem, WidgetWorkArea, CELL_STRIDE,
};

const PANEL_RADIUS: f64 = 20.0;

/// Floating macOS **「デスクトップ」表示オプション** inspector (`Layer::Overlay`).
#[derive(Clone)]
pub struct ViewOptionsPanel {
    window: gtk::ApplicationWindow,
    content_slot: gtk::Box,
    backdrop: gtk::DrawingArea,
    mon_dims: Rc<Cell<(f64, f64)>>,
    settings: Rc<RefCell<DesktopViewSettings>>,
    on_changed: Rc<dyn Fn()>,
}

impl ViewOptionsPanel {
    pub fn new(
        app: &gtk::Application,
        glass_cache: GlassBackdropCache,
        settings: Rc<RefCell<DesktopViewSettings>>,
        on_changed: Rc<dyn Fn()>,
    ) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-desktop-view-options"));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        // Outer `.ringo-cc-outer` shadow padding is 4px top, 10px right -> visible card at y=PANEL_HEIGHT+12, right=16.
        window.set_margin(Edge::Top, PANEL_HEIGHT + 12 - 4);
        window.set_margin(Edge::Right, 16 - 10);
        window.set_keyboard_mode(KeyboardMode::OnDemand);

        let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let dims_bg = Rc::clone(&mon_dims);
        let backdrop = make_dynamic_glass_backdrop(glass_cache, PANEL_RADIUS, move |w, _h| {
            let (mw, mh) = dims_bg.get();
            let sx = (mw - w - 16.0).max(0.0);
            let sy = PANEL_HEIGHT as f64 + 12.0;
            (sx, sy, mw, mh)
        });

        let content_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let frame = gtk::Overlay::new();
        frame.add_css_class("ringo-desktop-panel-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.set_child(Some(&backdrop));
        frame.add_overlay(&content_slot);
        frame.set_measure_overlay(&content_slot, true);

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.add_css_class("ringo-cc-outer");
        outer.append(&frame);
        window.set_child(Some(&outer));
        window.set_visible(false);

        let win_esc = window.clone();
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                win_esc.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key);

        Self {
            window,
            content_slot,
            backdrop,
            mon_dims,
            settings,
            on_changed,
        }
    }

    pub fn open(&self, monitor: &gdk::Monitor, mon_w: f64, mon_h: f64) {
        self.window.set_monitor(Some(monitor));
        self.mon_dims.set((mon_w.max(1.0), mon_h.max(1.0)));
        self.rebuild();
        self.window.set_visible(true);
        self.window.present();
        self.backdrop.queue_draw();
    }

    pub fn close(&self) {
        self.window.set_visible(false);
    }

    pub fn preferred_size(&self) -> (i32, i32) {
        let (_min, nat) = self.content_slot.preferred_size();
        (nat.width(), nat.height())
    }

    pub fn refresh_backdrop(&self) {
        self.backdrop.queue_draw();
    }

    fn rebuild(&self) {
        while let Some(c) = self.content_slot.first_child() {
            self.content_slot.remove(&c);
        }

        let cur = self.settings.borrow().clone();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
        root.add_css_class("ringo-desktop-panel");
        root.set_size_request(308, -1);

        // Header bar with title and macOS close pill.
        let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::new(Some("デスクトップ"));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        let close_btn = gtk::Button::from_icon_name("window-close-symbolic");
        close_btn.add_css_class("ringo-desktop-close-btn");
        close_btn.set_has_frame(false);
        let win_c = self.window.clone();
        close_btn.connect_clicked(move |_| win_c.set_visible(false));
        hdr.append(&title);
        hdr.append(&close_btn);
        root.append(&hdr);

        let sep0 = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep0.add_css_class("ringo-menu-sep");
        root.append(&sep0);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_max_content_height(560);
        scroll.set_propagate_natural_height(true);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 10);

        // --- Stacks & Sort section ---
        let (stack_row, stack_switch) = make_switch_row_with_widget("スタックを使用", cur.use_stacks, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |active| {
                let changed = {
                    let mut s = st.borrow_mut();
                    if s.use_stacks != active {
                        s.use_stacks = active;
                        s.save();
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    cb();
                }
            }
        });
        body.append(&stack_row);

        let group_labels: Vec<&str> = StackGroupBy::ALL.iter().map(|g| g.label_ja()).collect();
        let group_idx = StackGroupBy::ALL
            .iter()
            .position(|g| *g == cur.stack_group_by)
            .unwrap_or(0) as u32;
        body.append(&make_dropdown_row(
            "スタックのグループ分け",
            &group_labels,
            group_idx,
            {
                let st = self.settings.clone();
                let cb = self.on_changed.clone();
                let sw_sync = stack_switch.clone();
                move |idx| {
                    if let Some(&g) = StackGroupBy::ALL.get(idx as usize) {
                        {
                            let mut s = st.borrow_mut();
                            s.stack_group_by = g;
                            s.use_stacks = true;
                            s.save();
                        }
                        if !sw_sync.is_active() {
                            sw_sync.set_active(true);
                        }
                        cb();
                    }
                }
            },
        ));

        let sort_modes = [
            SortMode::None,
            SortMode::SnapToGrid,
            SortMode::Name,
            SortMode::Kind,
            SortMode::DateLastOpened,
            SortMode::DateAdded,
            SortMode::DateModified,
            SortMode::DateCreated,
            SortMode::Size,
        ];
        let sort_labels: Vec<&str> = sort_modes.iter().map(|m| m.label_ja()).collect();
        let sort_idx = sort_modes.iter().position(|m| *m == cur.sort_by).unwrap_or(2) as u32;
        body.append(&make_dropdown_row("表示順序", &sort_labels, sort_idx, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            let sw_sync = stack_switch;
            move |idx| {
                if let Some(&m) = sort_modes.get(idx as usize) {
                    let turned_off_stacks = {
                        let mut s = st.borrow_mut();
                        s.sort_by = m;
                        let off = m != SortMode::None && s.use_stacks;
                        if m != SortMode::None {
                            s.use_stacks = false;
                        }
                        s.save();
                        off
                    };
                    if turned_off_stacks && sw_sync.is_active() {
                        sw_sync.set_active(false);
                    }
                    cb();
                }
            }
        }));

        body.append(&make_sep());

        // Debounced disk + dconf persistence for continuous slider drags (avoids spawning dconf per pixel).
        let save_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let schedule_save: Rc<dyn Fn()> = {
            let st = self.settings.clone();
            let slot = Rc::clone(&save_timer);
            Rc::new(move || {
                if let Some(id) = slot.borrow_mut().take() {
                    notchnux_core::remove_source_if_present(id);
                }
                let st_s = st.clone();
                let slot_s = Rc::clone(&slot);
                let id = glib::timeout_add_local_once(Duration::from_millis(180), move || {
                    *slot_s.borrow_mut() = None;
                    st_s.borrow().save();
                });
                *slot.borrow_mut() = Some(id);
            })
        };

        // --- Icon size slider ---
        body.append(&make_slider_row(
            "アイコンサイズ",
            32.0,
            128.0,
            4.0,
            cur.icon_size_px as f64,
            "px",
            {
                let st = self.settings.clone();
                let cb = self.on_changed.clone();
                let sched = schedule_save.clone();
                move |val| {
                    {
                        let mut s = st.borrow_mut();
                        s.icon_size_px = (val.round() as i32).clamp(32, 128);
                    }
                    cb();
                    sched();
                }
            },
        ));

        // --- Grid spacing slider ---
        body.append(&make_slider_row(
            "グリッド間隔",
            16.0,
            100.0,
            4.0,
            cur.grid_spacing as f64,
            "",
            {
                let st = self.settings.clone();
                let cb = self.on_changed.clone();
                let sched = schedule_save;
                move |val| {
                    {
                        let mut s = st.borrow_mut();
                        s.grid_spacing = (val.round() as i32).clamp(16, 100);
                    }
                    cb();
                    sched();
                }
            },
        ));

        // --- Text size dropdown ---
        let text_sizes = [10, 11, 12, 13, 14, 15, 16];
        let text_labels: Vec<&str> = vec!["10 pt", "11 pt", "12 pt", "13 pt", "14 pt", "15 pt", "16 pt"];
        let text_idx = text_sizes.iter().position(|&t| t == cur.text_size).unwrap_or(2) as u32;
        body.append(&make_dropdown_row("テキストサイズ", &text_labels, text_idx, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |idx| {
                if let Some(&sz) = text_sizes.get(idx as usize) {
                    {
                        let mut s = st.borrow_mut();
                        s.text_size = sz;
                        s.save();
                    }
                    cb();
                }
            }
        }));

        // --- Label position (Bottom / Right) ---
        let lp_idx = if cur.label_position == LabelPosition::Right { 1 } else { 0 };
        body.append(&make_dropdown_row("ラベルの位置", &["下", "右"], lp_idx, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |idx| {
                {
                    let mut s = st.borrow_mut();
                    s.label_position = if idx == 1 {
                        LabelPosition::Right
                    } else {
                        LabelPosition::Bottom
                    };
                    s.save();
                }
                cb();
            }
        }));

        body.append(&make_sep());

        // --- Item info & icon preview toggles ---
        body.append(&make_switch_row("項目の情報を表示", cur.show_item_info, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |v| {
                {
                    let mut s = st.borrow_mut();
                    s.show_item_info = v;
                    s.save();
                }
                cb();
            }
        }));
        body.append(&make_switch_row("アイコンのプレビューを表示", cur.show_icon_preview, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |v| {
                {
                    let mut s = st.borrow_mut();
                    s.show_icon_preview = v;
                    s.save();
                }
                cb();
            }
        }));

        body.append(&make_sep());

        // --- Start corner & special icons ---
        let corners = [
            StartCorner::TopRight,
            StartCorner::TopLeft,
            StartCorner::BottomRight,
            StartCorner::BottomLeft,
        ];
        let corner_labels: Vec<&str> = corners.iter().map(|c| c.label_ja()).collect();
        let corner_idx = corners.iter().position(|c| *c == cur.start_corner).unwrap_or(0) as u32;
        body.append(&make_dropdown_row("開始位置", &corner_labels, corner_idx, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |idx| {
                if let Some(&c) = corners.get(idx as usize) {
                    {
                        let mut s = st.borrow_mut();
                        s.start_corner = c;
                        s.save();
                    }
                    cb();
                }
            }
        }));

        body.append(&make_switch_row("ホームフォルダを表示", cur.show_home, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |v| {
                {
                    let mut s = st.borrow_mut();
                    s.show_home = v;
                    s.save();
                }
                cb();
            }
        }));
        body.append(&make_switch_row("ゴミ箱を表示", cur.show_trash, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |v| {
                {
                    let mut s = st.borrow_mut();
                    s.show_trash = v;
                    s.save();
                }
                cb();
            }
        }));
        body.append(&make_switch_row("外付けドライブを表示", cur.show_volumes, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |v| {
                {
                    let mut s = st.borrow_mut();
                    s.show_volumes = v;
                    s.save();
                }
                cb();
            }
        }));
        body.append(&make_switch_row("隠しファイルを表示", cur.show_hidden, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |v| {
                {
                    let mut s = st.borrow_mut();
                    s.show_hidden = v;
                    s.save();
                }
                cb();
            }
        }));
        body.append(&make_switch_row("暗いラベル文字を使う", cur.dark_text_labels, {
            let st = self.settings.clone();
            let cb = self.on_changed.clone();
            move |v| {
                {
                    let mut s = st.borrow_mut();
                    s.dark_text_labels = v;
                    s.save();
                }
                cb();
            }
        }));

        scroll.set_child(Some(&body));
        root.append(&scroll);
        self.content_slot.append(&root);
    }
}

/// Monitor metadata passed to `WidgetEditorOverlay` for multi-monitor switching and sizing.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorMonitorInfo {
    pub index: usize,
    pub width: f64,
    pub height: f64,
    pub dock_fixed: bool,
}

/// Computes an appropriately spacious default `(width, height)` for the Widget Editor
/// scaled to the target monitor dimensions.
pub fn compute_widget_editor_size(mon_w: f64, mon_h: f64) -> (i32, i32) {
    let mw = mon_w.max(800.0);
    let mh = mon_h.max(600.0);
    let avail_w = (mw - 80.0).max(760.0);
    let avail_h = (mh - 120.0).max(520.0);
    let target_w = (mw * 0.65).round().clamp(980.0, 1360.0).min(avail_w);
    let target_h = (mh * 0.74).round().clamp(640.0, 880.0).min(avail_h);
    (target_w as i32, target_h as i32)
}

/// Computes the minimum root content `(width, height)` for the Widget Editor.
pub fn compute_widget_editor_min_size(mon_w: f64, mon_h: f64) -> (i32, i32) {
    let (win_w, win_h) = compute_widget_editor_size(mon_w, mon_h);
    ((win_w - 28).clamp(740, 940), (win_h - 26).clamp(480, 580))
}

/// Computes the left pane width (active widgets list) proportional to the editor window width.
pub fn compute_widget_editor_left_pane_width(win_w: i32) -> i32 {
    let panel_w = (win_w - 28).max(740);
    ((panel_w as f64 * 0.40).round() as i32).clamp(420, 510)
}

fn set_active_classes(widget: &impl IsA<gtk::Widget>, active: bool) {
    if active {
        widget.add_css_class("active");
        widget.add_css_class("ringo-chip-active");
    } else {
        widget.remove_css_class("active");
        widget.remove_css_class("ringo-chip-active");
    }
}

fn format_widget_size_ja(item: &WidgetItem) -> String {
    match item.size.as_str() {
        "medium" => "中".to_string(),
        "large" => "大".to_string(),
        "full" => "全範囲".to_string(),
        "custom" => format!(
            "{}×{}",
            item.width.unwrap_or(320.0).round() as i32,
            item.height.unwrap_or(320.0).round() as i32
        ),
        _ => "小".to_string(),
    }
}

/// Movable macOS **ウィジェットを編集** Gallery & Layout Editor (`xdg_toplevel`).
#[derive(Clone)]
pub struct WidgetEditorOverlay {
    window: gtk::ApplicationWindow,
    content_slot: gtk::Box,
    root: gtk::Box,
    monitor_bar: gtk::Box,
    align_btn: gtk::Button,
    auto_align_switch: gtk::Switch,
    style_btn_default: gtk::Button,
    style_btn_pixel: gtk::Button,
    left_pane: gtk::Box,
    left_count_badge: gtk::Label,
    left_scroll: gtk::ScrolledWindow,
    left_list_box: gtk::Box,
    right_pane: gtk::Box,
    right_scroll: gtk::ScrolledWindow,
    right_flow: gtk::FlowBox,
    mon_dims: Rc<Cell<(f64, f64)>>,
    active_monitor_idx: Rc<Cell<usize>>,
    dock_fixed: Rc<Cell<bool>>,
    monitors: Rc<RefCell<Vec<EditorMonitorInfo>>>,
    auto_align: Rc<Cell<bool>>,
    widget_style: Rc<RefCell<String>>,
    syncing_controls: Rc<Cell<bool>>,
    expanded_launchers: Rc<RefCell<HashSet<String>>>,
    auto_expanded_once: Rc<RefCell<HashSet<String>>>,
    pending_save: Rc<RefCell<Option<(glib::SourceId, Vec<WidgetItem>)>>>,
    cached_layout: Rc<RefCell<Vec<WidgetItem>>>,
    cached_zones: Rc<RefCell<Vec<String>>>,
    on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>)>,
    on_align_now: Rc<dyn Fn(usize)>,
    on_toggle_auto_align: Rc<dyn Fn(bool)>,
    on_change_widget_style: Rc<dyn Fn(String)>,
    on_focus_existing: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
}

fn flush_save_slot(slot: &Rc<RefCell<Option<(glib::SourceId, Vec<WidgetItem>)>>>) {
    if let Some((src, layout)) = slot.borrow_mut().take() {
        src.remove();
        let _ = save_widget_layout(&layout);
    }
}

fn format_launcher_size_readout(w: f64, h: f64, max_w: f64, max_h: f64) -> String {
    let m = LauncherGridMetrics::compute(w, h, false);
    format!(
        "現在 {}×{} px（{}列×{}行・最大 {}×{} px）",
        w.round() as i32,
        h.round() as i32,
        m.cols,
        m.rows,
        max_w.round() as i32,
        max_h.round() as i32
    )
}

impl WidgetEditorOverlay {
    fn flush_pending_save(&self) {
        flush_save_slot(&self.pending_save);
    }

    fn append_inline_launcher_settings(
        &self,
        card: &gtk::Box,
        item: &WidgetItem,
        size_badge: &gtk::Label,
        size_btns: &[gtk::Button],
        auto_expand_this: bool,
    ) {
        let (cur_mw, cur_mh) = self.mon_dims.get();
        let cur_dock = self.dock_fixed.get();
        let area = WidgetWorkArea::compute(cur_mw, cur_mh, cur_dock);
        let min_w = LAUNCHER_MIN_W.min(area.usable_w).max(1.0);
        let min_h = LAUNCHER_MIN_H.min(area.usable_h).max(1.0);
        let max_w = area.usable_w.max(min_w);
        let max_h = area.usable_h.max(min_h);
        let (cur_px, cur_py, cur_w, cur_h) = compute_widget_geometry(item, cur_mw, cur_mh, cur_dock);
        let wid = item.id.clone();

        if auto_expand_this {
            self.expanded_launchers.borrow_mut().insert(wid.clone());
        }
        let is_expanded = self.expanded_launchers.borrow().contains(&wid);

        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep.add_css_class("ringo-we-card-sep");
        card.append(&sep);

        let exp_btn = gtk::Button::new();
        exp_btn.add_css_class("ringo-we-expander-btn");
        exp_btn.set_has_frame(false);
        let exp_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let exp_lbl = gtk::Label::new(Some("ランチャーの詳細設定"));
        exp_lbl.set_xalign(0.0);
        exp_lbl.set_hexpand(true);
        let exp_chev = gtk::Image::from_icon_name(if is_expanded {
            "pan-down-symbolic"
        } else {
            "pan-end-symbolic"
        });
        exp_chev.set_pixel_size(14);
        exp_row.append(&exp_lbl);
        exp_row.append(&exp_chev);
        exp_btn.set_child(Some(&exp_row));
        card.append(&exp_btn);

        let revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(160)
            .reveal_child(is_expanded)
            .build();

        {
            let exp_set = self.expanded_launchers.clone();
            let wid_e = wid.clone();
            let rev_c = revealer.clone();
            let chev_c = exp_chev.clone();
            exp_btn.connect_clicked(move |_| {
                let mut guard = exp_set.borrow_mut();
                let next_open = if guard.contains(&wid_e) {
                    guard.remove(&wid_e);
                    false
                } else {
                    guard.insert(wid_e.clone());
                    true
                };
                rev_c.set_reveal_child(next_open);
                chev_c.set_icon_name(Some(if next_open {
                    "pan-down-symbolic"
                } else {
                    "pan-end-symbolic"
                }));
            });
        }

        let det_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        det_box.set_margin_top(6);

        let cur_w_rc = Rc::new(Cell::new(cur_w));
        let cur_h_rc = Rc::new(Cell::new(cur_h));

        let top_info_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let size_readout = gtk::Label::new(Some(&format_launcher_size_readout(
            cur_w, cur_h, max_w, max_h,
        )));
        size_readout.add_css_class("ringo-muted");
        size_readout.set_xalign(0.0);
        size_readout.set_hexpand(true);
        size_readout.set_ellipsize(pango::EllipsizeMode::End);

        let max_btn = gtk::Button::with_label("全範囲に最大化");
        max_btn.add_css_class("ringo-we-action-btn");
        max_btn.set_has_frame(false);
        {
            let ed = self.clone();
            let wid_m = wid.clone();
            max_btn.connect_clicked(move |_| {
                ed.flush_pending_save();
                let mut next = load_widget_layout();
                let zn = load_world_zones();
                let (mw, mh) = ed.mon_dims.get();
                let dock = ed.dock_fixed.get();
                if resize_widget_in_layout(
                    &mut next,
                    &wid_m,
                    "full",
                    ed.auto_align.get(),
                    mw,
                    mh,
                    dock,
                ) {
                    ed.commit_layout(next, zn);
                }
            });
        }
        top_info_row.append(&size_readout);
        top_info_row.append(&max_btn);
        det_box.append(&top_info_row);

        // Quick shape preset buttons (full width, full height, wide bar, vertical bar, full area).
        let quick_flow = gtk::FlowBox::new();
        quick_flow.set_selection_mode(gtk::SelectionMode::None);
        quick_flow.set_min_children_per_line(2);
        quick_flow.set_max_children_per_line(5);
        quick_flow.set_row_spacing(4);
        quick_flow.set_column_spacing(4);
        {
            enum QuickShape {
                FullWidth,
                FullHeight,
                Custom(f64, f64),
                FullArea,
            }
            for (lbl, shape) in [
                ("横いっぱい", QuickShape::FullWidth),
                ("縦いっぱい", QuickShape::FullHeight),
                ("横長バー", QuickShape::Custom(720.0, 120.0)),
                ("縦長バー", QuickShape::Custom(184.0, 536.0)),
                ("全範囲", QuickShape::FullArea),
            ] {
                let btn = gtk::Button::with_label(lbl);
                btn.add_css_class("ringo-we-action-btn");
                btn.add_css_class("compact");
                btn.set_has_frame(false);
                let ed = self.clone();
                let wid_q = wid.clone();
                let cw_q = cur_w_rc.clone();
                let ch_q = cur_h_rc.clone();
                btn.connect_clicked(move |_| {
                    ed.flush_pending_save();
                    let mut next = load_widget_layout();
                    let zn = load_world_zones();
                    let (mw, mh) = ed.mon_dims.get();
                    let dock = ed.dock_fixed.get();
                    let q_area = WidgetWorkArea::compute(mw, mh, dock);
                    let (latest_px, latest_py) = next
                        .iter()
                        .find(|w| w.id == wid_q)
                        .map(|w| {
                            let (px, py, _, _) = compute_widget_geometry(w, mw, mh, dock);
                            (px, py)
                        })
                        .unwrap_or((cur_px, cur_py));
                    let changed = match shape {
                        QuickShape::FullWidth => resize_widget_rect_in_layout(
                            &mut next,
                            &wid_q,
                            q_area.left,
                            latest_py,
                            q_area.usable_w,
                            ch_q.get(),
                            ed.auto_align.get(),
                            mw,
                            mh,
                            dock,
                        ),
                        QuickShape::FullHeight => resize_widget_rect_in_layout(
                            &mut next,
                            &wid_q,
                            latest_px,
                            q_area.top,
                            cw_q.get(),
                            q_area.usable_h,
                            ed.auto_align.get(),
                            mw,
                            mh,
                            dock,
                        ),
                        QuickShape::Custom(tw, th) => resize_widget_custom_in_layout(
                            &mut next,
                            &wid_q,
                            tw,
                            th,
                            ed.auto_align.get(),
                            mw,
                            mh,
                            dock,
                        ),
                        QuickShape::FullArea => resize_widget_in_layout(
                            &mut next,
                            &wid_q,
                            "full",
                            ed.auto_align.get(),
                            mw,
                            mh,
                            dock,
                        ),
                    };
                    if changed {
                        ed.commit_layout(next, zn);
                    }
                });
                let fc = gtk::FlowBoxChild::new();
                fc.set_focusable(false);
                fc.set_child(Some(&btn));
                quick_flow.insert(&fc, -1);
            }
        }
        det_box.append(&quick_flow);

        let pending_resize: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let last_dispatch: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
        let syncing_size = Rc::new(Cell::new(false));

        let w_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min_w, max_w, 4.0);
        w_scale.add_css_class("ringo-mac-slider");
        w_scale.set_hexpand(true);
        w_scale.set_draw_value(false);
        w_scale.set_value(cur_w.clamp(min_w, max_w));

        let w_spin = gtk::SpinButton::with_range(min_w, max_w, 1.0);
        w_spin.add_css_class("ringo-we-spin");
        w_spin.set_digits(0);
        w_spin.set_numeric(true);
        w_spin.set_width_chars(4);
        w_spin.set_value(cur_w.clamp(min_w, max_w));

        let h_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min_h, max_h, 4.0);
        h_scale.add_css_class("ringo-mac-slider");
        h_scale.set_hexpand(true);
        h_scale.set_draw_value(false);
        h_scale.set_value(cur_h.clamp(min_h, max_h));

        let h_spin = gtk::SpinButton::with_range(min_h, max_h, 1.0);
        h_spin.add_css_class("ringo-we-spin");
        h_spin.set_digits(0);
        h_spin.set_numeric(true);
        h_spin.set_width_chars(4);
        h_spin.set_value(cur_h.clamp(min_h, max_h));

        let schedule_live_resize: Rc<dyn Fn(f64, f64)> = {
            let ed = self.clone();
            let wid_c = wid.clone();
            let cw_rc = cur_w_rc.clone();
            let ch_rc = cur_h_rc.clone();
            let ro = size_readout.clone();
            let badge_c = size_badge.clone();
            let btns_c = size_btns.to_vec();
            let pend = pending_resize.clone();
            let last_disp = last_dispatch.clone();
            Rc::new(move |nw_raw: f64, nh_raw: f64| {
                let nw = nw_raw.clamp(min_w, max_w).round();
                let nh = nh_raw.clamp(min_h, max_h).round();
                cw_rc.set(nw);
                ch_rc.set(nh);
                let nw_i = nw as i32;
                let nh_i = nh as i32;
                ro.set_text(&format_launcher_size_readout(nw, nh, max_w, max_h));
                badge_c.set_text(&format!("{nw_i}×{nh_i}"));
                for b in &btns_c {
                    set_active_classes(b, false);
                }

                let dispatch_live: Rc<dyn Fn()> = {
                    let ed2 = ed.clone();
                    let wid2 = wid_c.clone();
                    let cw_t = cw_rc.clone();
                    let ch_t = ch_rc.clone();
                    let ld_c = last_disp.clone();
                    Rc::new(move || {
                        ld_c.set(Some(Instant::now()));
                        let mut next = {
                            let cached = ed2.cached_layout.borrow();
                            if cached.is_empty() {
                                drop(cached);
                                load_widget_layout()
                            } else {
                                cached.clone()
                            }
                        };
                        let zn = {
                            let cached = ed2.cached_zones.borrow();
                            if cached.is_empty() {
                                drop(cached);
                                load_world_zones()
                            } else {
                                cached.clone()
                            }
                        };
                        let (mw, mh) = ed2.mon_dims.get();
                        let dock = ed2.dock_fixed.get();
                        if resize_widget_custom_in_layout(
                            &mut next,
                            &wid2,
                            cw_t.get(),
                            ch_t.get(),
                            ed2.auto_align.get(),
                            mw,
                            mh,
                            dock,
                        ) {
                            ed2.commit_layout_live(next, zn);
                        }
                    })
                };

                const THROTTLE_MS: u64 = 24;
                let elapsed = last_disp.get().map(|t| t.elapsed());
                if elapsed.is_none_or(|d| d >= Duration::from_millis(THROTTLE_MS))
                    && pend.borrow().is_none()
                {
                    dispatch_live();
                } else if pend.borrow().is_none() {
                    let rem_ms = elapsed
                        .map(|d| THROTTLE_MS.saturating_sub(d.as_millis() as u64).max(1))
                        .unwrap_or(THROTTLE_MS);
                    let pend2 = pend.clone();
                    let d2 = Rc::clone(&dispatch_live);
                    let src = glib::timeout_add_local_once(
                        Duration::from_millis(rem_ms),
                        move || {
                            *pend2.borrow_mut() = None;
                            d2();
                        },
                    );
                    *pend.borrow_mut() = Some(src);
                }
            })
        };

        // Width row.
        let w_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let w_lbl = gtk::Label::new(Some("枠の幅"));
        w_lbl.set_width_chars(6);
        w_lbl.set_xalign(0.0);
        {
            let sync_f = syncing_size.clone();
            let spin_c = w_spin.clone();
            let ch_c = cur_h_rc.clone();
            let apply = schedule_live_resize.clone();
            w_scale.connect_value_changed(move |sc| {
                if sync_f.get() {
                    return;
                }
                let nw = sc.value().clamp(min_w, max_w).round();
                sync_f.set(true);
                spin_c.set_value(nw);
                sync_f.set(false);
                apply(nw, ch_c.get());
            });
        }
        {
            let sync_f = syncing_size.clone();
            let scale_c = w_scale.clone();
            let ch_c = cur_h_rc.clone();
            let apply = schedule_live_resize.clone();
            w_spin.connect_value_changed(move |sp| {
                if sync_f.get() {
                    return;
                }
                let nw = sp.value().clamp(min_w, max_w).round();
                sync_f.set(true);
                scale_c.set_value(nw);
                sync_f.set(false);
                apply(nw, ch_c.get());
            });
        }
        let w_px_lbl = gtk::Label::new(Some("px"));
        w_px_lbl.add_css_class("ringo-we-mono-val");
        w_row.append(&w_lbl);
        w_row.append(&w_scale);
        w_row.append(&w_spin);
        w_row.append(&w_px_lbl);
        det_box.append(&w_row);

        // Height row.
        let h_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let h_lbl = gtk::Label::new(Some("枠の高さ"));
        h_lbl.set_width_chars(6);
        h_lbl.set_xalign(0.0);
        {
            let sync_f = syncing_size.clone();
            let spin_c = h_spin.clone();
            let cw_c = cur_w_rc.clone();
            let apply = schedule_live_resize.clone();
            h_scale.connect_value_changed(move |sc| {
                if sync_f.get() {
                    return;
                }
                let nh = sc.value().clamp(min_h, max_h).round();
                sync_f.set(true);
                spin_c.set_value(nh);
                sync_f.set(false);
                apply(cw_c.get(), nh);
            });
        }
        {
            let sync_f = syncing_size;
            let scale_c = h_scale.clone();
            let cw_c = cur_w_rc.clone();
            let apply = schedule_live_resize;
            h_spin.connect_value_changed(move |sp| {
                if sync_f.get() {
                    return;
                }
                let nh = sp.value().clamp(min_h, max_h).round();
                sync_f.set(true);
                scale_c.set_value(nh);
                sync_f.set(false);
                apply(cw_c.get(), nh);
            });
        }
        let h_px_lbl = gtk::Label::new(Some("px"));
        h_px_lbl.add_css_class("ringo-we-mono-val");
        h_row.append(&h_lbl);
        h_row.append(&h_scale);
        h_row.append(&h_spin);
        h_row.append(&h_px_lbl);
        det_box.append(&h_row);

        let lcfg = load_launcher_config(&wid);

        let mode_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let mode_lbl = gtk::Label::new(Some("並び順"));
        mode_lbl.set_xalign(0.0);
        mode_lbl.set_hexpand(true);
        let mode_seg = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        mode_seg.add_css_class("ringo-we-seg-group");
        let mode_btns: Rc<RefCell<Vec<(LauncherArrangeMode, gtk::Button)>>> =
            Rc::new(RefCell::new(Vec::new()));
        for (target_mode, label, tip) in [
            (
                LauncherArrangeMode::FrequentlyUsed,
                "よく使う順",
                "使用頻度順に自動で並び替えます",
            ),
            (
                LauncherArrangeMode::Alphabetical,
                "A-Z・あいうえお",
                "アルファベット順（あいうえお順）に自動で並び替えます",
            ),
            (
                LauncherArrangeMode::Manual,
                "手動",
                "ドラッグした並び順をそのまま維持します",
            ),
        ] {
            let btn = gtk::Button::with_label(label);
            btn.add_css_class("ringo-we-seg-btn");
            btn.set_has_frame(false);
            btn.set_tooltip_text(Some(tip));
            set_active_classes(&btn, lcfg.arrange_mode == target_mode);
            mode_seg.append(&btn);
            mode_btns.borrow_mut().push((target_mode, btn));
        }
        {
            let btns_all = Rc::clone(&mode_btns);
            for (target_mode, btn) in mode_btns.borrow().iter() {
                let wid_m = wid.clone();
                let target = *target_mode;
                let btns_c = Rc::clone(&btns_all);
                btn.connect_clicked(move |_| {
                    let mut cfg = load_launcher_config(&wid_m);
                    if cfg.arrange_mode != target {
                        cfg.arrange_mode = target;
                        cfg.current_page = 0;
                        save_launcher_config(&wid_m, &cfg);
                    }
                    for (m, b) in btns_c.borrow().iter() {
                        set_active_classes(b, *m == target);
                    }
                });
            }
        }
        mode_row.append(&mode_lbl);
        mode_row.append(&mode_seg);
        det_box.append(&mode_row);

        det_box.append(&make_switch_row(
            "アイコンを自動で隙間詰め",
            lcfg.auto_arrange,
            {
                let wid_a = wid.clone();
                let cw_a = cur_w_rc.clone();
                let ch_a = cur_h_rc.clone();
                move |active| {
                    let mut cfg = load_launcher_config(&wid_a);
                    cfg.auto_arrange = active;
                    if cfg.auto_arrange {
                        let apps = list_launcher_apps();
                        let scores = load_usage_scores();
                        let favs = ringo_ipc::read_ringo_settings().favorite_apps;
                        let (_, placed) = compute_responsive_layout(
                            &apps,
                            &cfg,
                            cw_a.get(),
                            ch_a.get(),
                            &scores,
                            &favs,
                        );
                        auto_arrange_now(&mut cfg, &placed);
                    }
                    save_launcher_config(&wid_a, &cfg);
                }
            },
        ));

        det_box.append(&make_switch_row(
            "枠内に収まる上位のみ表示",
            lcfg.scope == LauncherAppScope::TopFitOnly,
            {
                let wid_s = wid.clone();
                move |active| {
                    let mut cfg = load_launcher_config(&wid_s);
                    cfg.scope = if active {
                        LauncherAppScope::TopFitOnly
                    } else {
                        LauncherAppScope::AllApps
                    };
                    cfg.current_page = 0;
                    save_launcher_config(&wid_s, &cfg);
                }
            },
        ));

        let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let pack_btn = gtk::Button::with_label("今すぐアイコンを整列");
        pack_btn.add_css_class("ringo-we-action-btn");
        pack_btn.set_has_frame(false);
        {
            let wid_p = wid.clone();
            let cur_w_p = cur_w_rc;
            let cur_h_p = cur_h_rc;
            pack_btn.connect_clicked(move |_| {
                let mut cfg = load_launcher_config(&wid_p);
                let apps = list_launcher_apps();
                let scores = load_usage_scores();
                let favs = ringo_ipc::read_ringo_settings().favorite_apps;
                let (_, placed) = compute_responsive_layout(
                    &apps,
                    &cfg,
                    cur_w_p.get(),
                    cur_h_p.get(),
                    &scores,
                    &favs,
                );
                auto_arrange_now(&mut cfg, &placed);
                save_launcher_config(&wid_p, &cfg);
            });
        }
        let sort_alpha_once_btn = gtk::Button::with_label("A-Z・あで1回整列");
        sort_alpha_once_btn.add_css_class("ringo-we-action-btn");
        sort_alpha_once_btn.set_has_frame(false);
        sort_alpha_once_btn.set_tooltip_text(Some(
            "現在のアプリをアルファベット順（あいうえお順）に並び替えて手動モードにします",
        ));
        {
            let wid_sa = wid;
            let btns_sa = Rc::clone(&mode_btns);
            sort_alpha_once_btn.connect_clicked(move |_| {
                let mut cfg = load_launcher_config(&wid_sa);
                let apps = list_launcher_apps();
                let scores = load_usage_scores();
                sort_apps_once(&mut cfg, &apps, &scores, &[], false);
                save_launcher_config(&wid_sa, &cfg);
                for (m, b) in btns_sa.borrow().iter() {
                    set_active_classes(b, *m == LauncherArrangeMode::Manual);
                }
            });
        }
        act_row.append(&pack_btn);
        act_row.append(&sort_alpha_once_btn);
        det_box.append(&act_row);

        revealer.set_child(Some(&det_box));
        card.append(&revealer);
    }
}

struct WidgetCatalogEntry {
    kind: &'static str,
    title: &'static str,
    desc: &'static str,
    icon: &'static str,
}

const WIDGET_CATALOG: &[WidgetCatalogEntry] = &[
    WidgetCatalogEntry {
        kind: "clock",
        title: "時計",
        desc: "現在時刻のアナログ時計と日付",
        icon: "preferences-system-time-symbolic",
    },
    WidgetCatalogEntry {
        kind: "world-clock",
        title: "世界時計",
        desc: "最大3都市の現在時刻を一覧表示",
        icon: "globe-symbolic",
    },
    WidgetCatalogEntry {
        kind: "calendar",
        title: "カレンダー",
        desc: "今月の月間カレンダーと今日の日付",
        icon: "x-office-calendar-symbolic",
    },
    WidgetCatalogEntry {
        kind: "weather",
        title: "天気",
        desc: "設定した地域の現在の気温と天気コンディション",
        icon: "weather-few-clouds-symbolic",
    },
    WidgetCatalogEntry {
        kind: "reminders",
        title: "リマインダー",
        desc: "ローカルチェックリスト",
        icon: "view-list-symbolic",
    },
    WidgetCatalogEntry {
        kind: "photos",
        title: "写真",
        desc: "写真フォルダのスライド表示",
        icon: "emblem-photos-symbolic",
    },
    WidgetCatalogEntry {
        kind: "battery",
        title: "バッテリー",
        desc: "本体および周辺機器のバッテリー残量",
        icon: "battery-good-symbolic",
    },
    WidgetCatalogEntry {
        kind: "stocks",
        title: "株価",
        desc: "設定銘柄の市況チャート",
        icon: "office-chart-line-symbolic",
    },
    WidgetCatalogEntry {
        kind: "app-launcher",
        title: "アプリランチャー",
        desc: "枠内にアプリアイコンをiPhone風に整列・起動",
        icon: "view-grid-symbolic",
    },
];

const WORLD_CITY_PRESETS: &[(&str, &str)] = &[
    ("Asia/Tokyo", "東京"),
    ("Europe/London", "ロンドン"),
    ("America/New_York", "ニューヨーク"),
    ("America/Los_Angeles", "ロサンゼルス"),
    ("Europe/Paris", "パリ"),
    ("Australia/Sydney", "シドニー"),
];

impl WidgetEditorOverlay {
    pub fn new(
        app: &gtk::Application,
        on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>)>,
        auto_align: Rc<Cell<bool>>,
        widget_style: Rc<RefCell<String>>,
        on_align_now: Rc<dyn Fn(usize)>,
        on_toggle_auto_align: Rc<dyn Fn(bool)>,
        on_change_widget_style: Rc<dyn Fn(String)>,
    ) -> Self {
        let (init_w, init_h) = compute_widget_editor_size(1920.0, 1080.0);
        let (init_min_w, init_min_h) = compute_widget_editor_min_size(1920.0, 1080.0);
        let init_left_w = compute_widget_editor_left_pane_width(init_w);

        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("ウィジェットを編集")
            .decorated(false)
            .resizable(true)
            .default_width(init_w)
            .default_height(init_h)
            .hide_on_close(true)
            .css_classes(["ringo-layer", "ringo-widget-editor-window"])
            .build();
        window.remove_css_class("background");

        let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let active_monitor_idx = Rc::new(Cell::new(0));
        let dock_fixed = Rc::new(Cell::new(true));
        let monitors = Rc::new(RefCell::new(Vec::new()));
        let syncing_controls = Rc::new(Cell::new(false));
        let expanded_launchers = Rc::new(RefCell::new(HashSet::new()));
        let auto_expanded_once = Rc::new(RefCell::new(HashSet::new()));
        let pending_save: Rc<RefCell<Option<(glib::SourceId, Vec<WidgetItem>)>>> =
            Rc::new(RefCell::new(None));

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("ringo-desktop-panel");
        root.add_css_class("ringo-widget-editor-panel");
        root.set_size_request(init_min_w, init_min_h);
        root.set_hexpand(true);
        root.set_vexpand(true);

        // --- Persistent draggable header bar ---
        let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        hdr.add_css_class("ringo-widget-editor-header");

        let hdr_badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        hdr_badge.add_css_class("ringo-we-icon-badge");
        hdr_badge.set_valign(gtk::Align::Center);
        let hdr_icon = gtk::Image::from_icon_name("view-grid-symbolic");
        hdr_icon.set_pixel_size(18);
        hdr_icon.set_halign(gtk::Align::Center);
        hdr_icon.set_valign(gtk::Align::Center);
        hdr_icon.set_hexpand(true);
        hdr_badge.append(&hdr_icon);

        let title = gtk::Label::new(Some("ウィジェットを編集"));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);

        let monitor_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        monitor_bar.set_valign(gtk::Align::Center);

        let hdr_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        hdr_spacer.set_hexpand(true);

        let max_btn = gtk::Button::from_icon_name("window-maximize-symbolic");
        max_btn.add_css_class("ringo-desktop-close-btn");
        max_btn.set_has_frame(false);
        max_btn.set_valign(gtk::Align::Center);
        max_btn.set_tooltip_text(Some("ウィンドウを最大化"));
        {
            let win_m = window.clone();
            max_btn.connect_clicked(move |_| {
                if win_m.is_maximized() {
                    win_m.unmaximize();
                } else {
                    win_m.maximize();
                }
            });
        }
        {
            let mb = max_btn.clone();
            window.connect_maximized_notify(move |w| {
                if w.is_maximized() {
                    mb.set_icon_name("window-restore-symbolic");
                    mb.set_tooltip_text(Some("元のサイズに戻す"));
                } else {
                    mb.set_icon_name("window-maximize-symbolic");
                    mb.set_tooltip_text(Some("ウィンドウを最大化"));
                }
            });
        }

        let done_btn = gtk::Button::with_label("完了");
        done_btn.add_css_class("ringo-accent-btn");
        done_btn.set_has_frame(false);
        done_btn.set_valign(gtk::Align::Center);
        {
            let win_d = window.clone();
            let ps_d = pending_save.clone();
            done_btn.connect_clicked(move |_| {
                flush_save_slot(&ps_d);
                win_d.set_visible(false);
            });
        }

        hdr.append(&hdr_badge);
        hdr.append(&title);
        hdr.append(&monitor_bar);
        hdr.append(&hdr_spacer);
        hdr.append(&max_btn);
        hdr.append(&done_btn);

        let hdr_handle = gtk::WindowHandle::new();
        hdr_handle.add_css_class("ringo-widget-editor-handle");
        hdr_handle.set_child(Some(&hdr));
        root.append(&hdr_handle);
        root.append(&make_sep());

        // --- Persistent sub-toolbar (Style segmented toggle + Auto-align controls) ---
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        toolbar.add_css_class("ringo-we-toolbar");

        let style_lbl = gtk::Label::new(Some("デザイン"));
        style_lbl.add_css_class("ringo-muted");
        style_lbl.set_xalign(0.0);

        let style_group = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        style_group.add_css_class("ringo-we-seg-group");
        let style_btn_default = gtk::Button::with_label("デフォルト");
        style_btn_default.add_css_class("ringo-we-seg-btn");
        style_btn_default.set_has_frame(false);
        let style_btn_pixel = gtk::Button::with_label("ピクセルアート");
        style_btn_pixel.add_css_class("ringo-we-seg-btn");
        style_btn_pixel.set_has_frame(false);
        style_group.append(&style_btn_default);
        style_group.append(&style_btn_pixel);

        for (btn, val) in [
            (&style_btn_default, ringo_common::widget_style::DEFAULT),
            (&style_btn_pixel, ringo_common::widget_style::PIXEL_ART),
        ] {
            let on_style = on_change_widget_style.clone();
            let ws_ref = widget_style.clone();
            let target = val.to_string();
            btn.connect_clicked(move |_| {
                if ringo_common::widget_style::normalize(&ws_ref.borrow()) == target {
                    return;
                }
                let cb = on_style.clone();
                let next_val = target.clone();
                glib::idle_add_local_once(move || cb(next_val));
            });
        }

        let tb_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tb_spacer.set_hexpand(true);

        let aa_lbl = gtk::Label::new(Some("グリッドに自動整列"));
        aa_lbl.set_xalign(0.0);
        let auto_align_switch = gtk::Switch::new();
        auto_align_switch.set_valign(gtk::Align::Center);
        auto_align_switch.set_active(auto_align.get());
        {
            let syncing = syncing_controls.clone();
            let on_tog = on_toggle_auto_align.clone();
            auto_align_switch.connect_state_set(move |_, active| {
                if syncing.get() {
                    return glib::Propagation::Proceed;
                }
                let on_tog_idle = on_tog.clone();
                glib::idle_add_local_once(move || on_tog_idle(active));
                glib::Propagation::Proceed
            });
        }

        let align_btn = gtk::Button::with_label("今すぐ自動整列");
        align_btn.add_css_class("ringo-we-action-btn");
        align_btn.set_has_frame(false);
        {
            let on_al = on_align_now.clone();
            let active_mon = active_monitor_idx.clone();
            align_btn.connect_clicked(move |_| on_al(active_mon.get()));
        }

        toolbar.append(&style_lbl);
        toolbar.append(&style_group);
        toolbar.append(&tb_spacer);
        toolbar.append(&aa_lbl);
        toolbar.append(&auto_align_switch);
        toolbar.append(&align_btn);
        root.append(&toolbar);
        root.append(&make_sep());

        // --- Persistent 2-pane body ---
        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        body.add_css_class("ringo-widget-editor-body");
        body.set_hexpand(true);
        body.set_vexpand(true);

        // Left pane: Placed widgets + World clock cities inside one non-overlay scroll area.
        let left_pane = gtk::Box::new(gtk::Orientation::Vertical, 10);
        left_pane.add_css_class("ringo-we-pane");
        left_pane.add_css_class("ringo-we-left-pane");
        left_pane.set_size_request(init_left_w, -1);
        left_pane.set_vexpand(true);

        let left_hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let left_hdr = gtk::Label::new(Some("配置中のウィジェット"));
        left_hdr.add_css_class("ringo-we-section-title");
        left_hdr.set_xalign(0.0);
        left_hdr.set_hexpand(true);
        let left_count_badge = gtk::Label::new(Some("0 個"));
        left_count_badge.add_css_class("ringo-we-count-badge");
        left_hdr_row.append(&left_hdr);
        left_hdr_row.append(&left_count_badge);
        left_pane.append(&left_hdr_row);

        let left_scroll = gtk::ScrolledWindow::new();
        left_scroll.add_css_class("ringo-we-scroll");
        left_scroll.set_overlay_scrolling(false);
        left_scroll.set_vexpand(true);
        left_scroll.set_hexpand(true);
        left_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

        let left_list_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
        left_list_box.set_margin_end(6);
        left_list_box.set_margin_bottom(8);
        left_scroll.set_child(Some(&left_list_box));
        left_pane.append(&left_scroll);
        body.append(&left_pane);

        let vsep = gtk::Separator::new(gtk::Orientation::Vertical);
        vsep.add_css_class("ringo-we-vsep");
        body.append(&vsep);

        // Right pane: Responsive gallery FlowBox inside a non-overlay scroll area.
        let right_pane = gtk::Box::new(gtk::Orientation::Vertical, 10);
        right_pane.add_css_class("ringo-we-pane");
        right_pane.add_css_class("ringo-we-right-pane");
        right_pane.set_hexpand(true);
        right_pane.set_vexpand(true);

        let right_hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let right_hdr = gtk::Label::new(Some("ギャラリーから追加"));
        right_hdr.add_css_class("ringo-we-section-title");
        right_hdr.set_xalign(0.0);
        right_hdr.set_hexpand(true);
        let right_count_badge =
            gtk::Label::new(Some(&format!("全 {} 種類", WIDGET_CATALOG.len())));
        right_count_badge.add_css_class("ringo-we-count-badge");
        right_hdr_row.append(&right_hdr);
        right_hdr_row.append(&right_count_badge);
        right_pane.append(&right_hdr_row);

        let right_scroll = gtk::ScrolledWindow::new();
        right_scroll.add_css_class("ringo-we-scroll");
        right_scroll.set_overlay_scrolling(false);
        right_scroll.set_vexpand(true);
        right_scroll.set_hexpand(true);
        right_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

        let right_flow = gtk::FlowBox::new();
        right_flow.add_css_class("ringo-we-gallery-flow");
        right_flow.set_selection_mode(gtk::SelectionMode::None);
        right_flow.set_homogeneous(true);
        right_flow.set_min_children_per_line(1);
        right_flow.set_max_children_per_line(3);
        right_flow.set_row_spacing(12);
        right_flow.set_column_spacing(12);
        right_flow.set_margin_end(6);
        right_flow.set_margin_bottom(8);
        right_flow.set_valign(gtk::Align::Start);
        right_scroll.set_child(Some(&right_flow));
        right_pane.append(&right_scroll);
        body.append(&right_pane);

        root.append(&body);
        root.append(&make_sep());

        // --- Persistent footer hint bar ---
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("ringo-we-footer");
        let hint_icon = gtk::Image::from_icon_name("dialog-information-symbolic");
        hint_icon.set_pixel_size(14);
        let hint_lbl = gtk::Label::new(Some(
            "ウィジェットはドラッグで移動・アプリランチャーは四辺や四隅のドラッグで自由にサイズ変更（Shift でグリッド吸着）",
        ));
        hint_lbl.add_css_class("ringo-we-footer-hint");
        hint_lbl.set_xalign(0.0);
        hint_lbl.set_hexpand(true);
        hint_lbl.set_ellipsize(pango::EllipsizeMode::End);
        footer.append(&hint_icon);
        footer.append(&hint_lbl);
        root.append(&footer);

        let content_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content_slot.set_hexpand(true);
        content_slot.set_vexpand(true);
        content_slot.append(&root);

        let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
        frame.add_css_class("ringo-desktop-panel-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.set_hexpand(true);
        frame.set_vexpand(true);
        frame.append(&content_slot);

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.add_css_class("ringo-widget-editor-outer");
        outer.set_hexpand(true);
        outer.set_vexpand(true);
        outer.append(&frame);
        window.set_child(Some(&outer));
        window.set_visible(false);

        let win_esc = window.clone();
        let ps_esc = pending_save.clone();
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                flush_save_slot(&ps_esc);
                win_esc.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key);

        {
            let ps_hide = pending_save.clone();
            window.connect_hide(move |_| {
                flush_save_slot(&ps_hide);
            });
        }

        Self {
            window,
            content_slot,
            root,
            monitor_bar,
            align_btn,
            auto_align_switch,
            style_btn_default,
            style_btn_pixel,
            left_pane,
            left_count_badge,
            left_scroll,
            left_list_box,
            right_pane,
            right_scroll,
            right_flow,
            mon_dims,
            active_monitor_idx,
            dock_fixed,
            monitors,
            auto_align,
            widget_style,
            syncing_controls,
            expanded_launchers,
            auto_expanded_once,
            pending_save,
            cached_layout: Rc::new(RefCell::new(Vec::new())),
            cached_zones: Rc::new(RefCell::new(Vec::new())),
            on_widgets_updated,
            on_align_now,
            on_toggle_auto_align,
            on_change_widget_style,
            on_focus_existing: Rc::new(RefCell::new(None)),
        }
    }

    pub fn set_focus_existing_handler(&self, cb: Rc<dyn Fn()>) {
        *self.on_focus_existing.borrow_mut() = Some(cb);
    }

    pub fn refresh_if_visible(&self) {
        if self.window.is_visible() {
            self.rebuild();
        }
    }

    pub fn open(&self, monitor_idx: usize, mon_w: f64, mon_h: f64, dock_fixed: bool) {
        self.open_with_monitors(
            monitor_idx,
            vec![EditorMonitorInfo {
                index: monitor_idx,
                width: mon_w,
                height: mon_h,
                dock_fixed,
            }],
        );
    }

    pub fn open_with_monitors_focusing(
        &self,
        monitor_idx: usize,
        monitors: Vec<EditorMonitorInfo>,
        focus_widget_id: Option<&str>,
    ) {
        if let Some(wid) = focus_widget_id {
            self.expanded_launchers.borrow_mut().insert(wid.to_string());
        }
        self.open_with_monitors(monitor_idx, monitors);
    }

    pub fn open_with_monitors(&self, monitor_idx: usize, mut monitors: Vec<EditorMonitorInfo>) {
        let was_visible = self.window.is_visible();
        let prev_monitor = self.active_monitor_idx.get();

        if monitors.is_empty() {
            monitors.push(EditorMonitorInfo {
                index: monitor_idx,
                width: 1920.0,
                height: 1080.0,
                dock_fixed: true,
            });
        }
        monitors.sort_by_key(|m| m.index);
        let target = monitors
            .iter()
            .find(|m| m.index == monitor_idx)
            .or_else(|| monitors.first())
            .cloned()
            .unwrap();

        *self.monitors.borrow_mut() = monitors;
        let mon_w = target.width.max(1.0);
        let mon_h = target.height.max(1.0);
        self.mon_dims.set((mon_w, mon_h));
        self.active_monitor_idx.set(target.index);
        self.dock_fixed.set(target.dock_fixed);
        self.window.set_title(Some("ウィジェットを編集"));

        let (win_w, win_h) = compute_widget_editor_size(mon_w, mon_h);
        let (min_w, min_h) = compute_widget_editor_min_size(mon_w, mon_h);
        let left_w = compute_widget_editor_left_pane_width(win_w);
        self.root.set_size_request(min_w, min_h);
        self.left_pane.set_size_request(left_w, -1);
        if !was_visible && !self.window.is_maximized() {
            self.window.set_default_size(win_w, win_h);
        }
        if !was_visible || prev_monitor != target.index {
            self.left_scroll.vadjustment().set_value(0.0);
        }
        if !was_visible {
            self.right_scroll.vadjustment().set_value(0.0);
        }

        self.rebuild();
        if !was_visible {
            self.window.set_visible(true);
        }
        self.window.present();
        if was_visible {
            if let Some(cb) = self.on_focus_existing.borrow().as_ref().cloned() {
                cb();
            }
        }
    }

    pub fn close(&self) {
        self.flush_pending_save();
        self.window.set_visible(false);
    }

    pub fn preferred_size(&self) -> (i32, i32) {
        let (_min, nat) = self.content_slot.preferred_size();
        (nat.width(), nat.height())
    }

    pub fn window_default_size(&self) -> (i32, i32) {
        self.window.default_size()
    }

    pub fn uses_non_overlay_scrollbars(&self) -> bool {
        !self.left_scroll.is_overlay_scrolling() && !self.right_scroll.is_overlay_scrolling()
    }

    pub fn pane_bounds(&self) -> Option<((f32, f32, f32, f32), (f32, f32, f32, f32))> {
        if !self.window.is_mapped()
            || self.root.width() <= 0
            || self.left_pane.width() <= 0
            || self.right_pane.width() <= 0
        {
            return None;
        }
        let lb = self.left_pane.compute_bounds(&self.root)?;
        let rb = self.right_pane.compute_bounds(&self.root)?;
        Some((
            (lb.x(), lb.y(), lb.width(), lb.height()),
            (rb.x(), rb.y(), rb.width(), rb.height()),
        ))
    }

    pub fn is_layer_window(&self) -> bool {
        self.window.is_layer_window()
    }

    pub fn has_window_handle(&self) -> bool {
        fn find_handle(widget: &gtk::Widget) -> bool {
            if widget.is::<gtk::WindowHandle>() {
                return true;
            }
            let mut child = widget.first_child();
            while let Some(c) = child {
                if find_handle(&c) {
                    return true;
                }
                child = c.next_sibling();
            }
            false
        }
        find_handle(self.content_slot.upcast_ref())
    }

    fn commit_layout(&self, layout: Vec<WidgetItem>, zones: Vec<String>) {
        self.flush_pending_save();
        *self.cached_layout.borrow_mut() = layout.clone();
        *self.cached_zones.borrow_mut() = zones.clone();
        let _ = save_widget_layout(&layout);
        let _ = save_world_zones(&zones);
        (self.on_widgets_updated)(layout, zones);
        self.rebuild();
    }

    fn commit_layout_live(&self, layout: Vec<WidgetItem>, zones: Vec<String>) {
        *self.cached_layout.borrow_mut() = layout.clone();
        *self.cached_zones.borrow_mut() = zones.clone();
        (self.on_widgets_updated)(layout.clone(), zones);
        if let Some((old_src, _)) = self.pending_save.borrow_mut().take() {
            old_src.remove();
        }
        let ps = Rc::clone(&self.pending_save);
        let layout_save = layout.clone();
        let src = glib::timeout_add_local_once(Duration::from_millis(200), move || {
            *ps.borrow_mut() = None;
            let _ = save_widget_layout(&layout_save);
        });
        *self.pending_save.borrow_mut() = Some((src, layout));
    }

    fn rebuild(&self) {
        self.flush_pending_save();
        let left_v = self.left_scroll.vadjustment().value();
        let right_v = self.right_scroll.vadjustment().value();

        let layout = load_widget_layout();
        let zones = load_world_zones();
        *self.cached_layout.borrow_mut() = layout.clone();
        *self.cached_zones.borrow_mut() = zones.clone();
        let on_mon = layout.clone();

        let all_ids: HashSet<String> = layout.iter().map(|w| w.id.clone()).collect();
        self.expanded_launchers
            .borrow_mut()
            .retain(|id| all_ids.contains(id));
        self.auto_expanded_once
            .borrow_mut()
            .retain(|id| all_ids.contains(id));

        // Update persistent header sync badge.
        while let Some(c) = self.monitor_bar.first_child() {
            self.monitor_bar.remove(&c);
        }
        let mons = self.monitors.borrow().clone();
        let sync_label = if mons.len() > 1 {
            format!("全ディスプレイ同期 ({} 台)", mons.len())
        } else {
            "全ディスプレイ同期".to_string()
        };
        let mon_badge = gtk::Label::new(Some(&sync_label));
        mon_badge.add_css_class("ringo-we-mon-badge");
        self.monitor_bar.append(&mon_badge);

        // Update persistent toolbar state.
        self.align_btn.set_sensitive(!on_mon.is_empty());
        self.syncing_controls.set(true);
        let aa = self.auto_align.get();
        if self.auto_align_switch.is_active() != aa {
            self.auto_align_switch.set_active(aa);
        }
        if self.auto_align_switch.state() != aa {
            self.auto_align_switch.set_state(aa);
        }
        self.syncing_controls.set(false);

        let cur_style = ringo_common::widget_style::normalize(&self.widget_style.borrow());
        let is_pixel = cur_style == ringo_common::widget_style::PIXEL_ART;
        set_active_classes(&self.style_btn_default, !is_pixel);
        set_active_classes(&self.style_btn_pixel, is_pixel);

        // Rebuild left pane list contents.
        self.left_count_badge
            .set_text(&format!("{} 個", on_mon.len()));
        while let Some(c) = self.left_list_box.first_child() {
            self.left_list_box.remove(&c);
        }

        let mut kind_counts: HashMap<String, usize> = HashMap::new();
        for w in &on_mon {
            *kind_counts.entry(w.kind.clone()).or_insert(0) += 1;
        }

        if on_mon.is_empty() {
            let empty_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
            empty_card.add_css_class("ringo-we-empty-card");
            let empty_icon = gtk::Image::from_icon_name("view-grid-symbolic");
            empty_icon.set_pixel_size(24);
            empty_icon.set_halign(gtk::Align::Center);
            let empty_ttl =
                gtk::Label::new(Some("デスクトップにまだウィジェットがありません"));
            empty_ttl.add_css_class("ringo-we-card-title");
            empty_ttl.set_wrap(true);
            empty_ttl.set_justify(gtk::Justification::Center);
            let empty_sub = gtk::Label::new(Some(
                "右側のギャラリーから追加すると、ここからサイズ調整や位置移動を行えます",
            ));
            empty_sub.add_css_class("ringo-tile-sub");
            empty_sub.set_wrap(true);
            empty_sub.set_justify(gtk::Justification::Center);
            empty_card.append(&empty_icon);
            empty_card.append(&empty_ttl);
            empty_card.append(&empty_sub);
            self.left_list_box.append(&empty_card);
        } else {
            let mut did_auto_expand_this_pass = false;
            for item in &on_mon {
                let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
                card.add_css_class("ringo-we-card");

                let entry = WIDGET_CATALOG.iter().find(|c| c.kind == item.kind);
                let meta_title = entry.map(|c| c.title).unwrap_or(&item.kind);
                let icon_name = entry.map(|c| c.icon).unwrap_or("view-grid-symbolic");

                // Row 1: Icon + Title + Current Size Badge + Remove Button.
                let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let card_icon = gtk::Image::from_icon_name(icon_name);
                card_icon.set_pixel_size(16);
                card_icon.add_css_class("ringo-we-card-icon");

                let lbl = gtk::Label::new(Some(meta_title));
                lbl.add_css_class("ringo-we-card-title");
                lbl.set_xalign(0.0);
                lbl.set_hexpand(true);
                lbl.set_ellipsize(pango::EllipsizeMode::End);

                let size_badge = gtk::Label::new(Some(&format_widget_size_ja(item)));
                size_badge.add_css_class("ringo-we-size-badge");
                size_badge.set_valign(gtk::Align::Center);

                let rm_btn = gtk::Button::from_icon_name("user-trash-symbolic");
                rm_btn.add_css_class("ringo-desktop-remove-btn");
                rm_btn.add_css_class("ringo-we-remove-btn");
                rm_btn.set_has_frame(false);
                rm_btn.set_valign(gtk::Align::Center);
                rm_btn.set_tooltip_text(Some("ウィジェットを削除"));
                {
                    let ed = self.clone();
                    let wid = item.id.clone();
                    rm_btn.connect_clicked(move |_| {
                        let mut next = load_widget_layout();
                        let zn = load_world_zones();
                        if next.iter().any(|w| w.id == wid && w.kind == "app-launcher") {
                            delete_launcher_config(&wid);
                        }
                        next.retain(|w| w.id != wid);
                        ed.commit_layout(next, zn);
                    });
                }

                top_row.append(&card_icon);
                top_row.append(&lbl);
                top_row.append(&size_badge);
                top_row.append(&rm_btn);
                card.append(&top_row);

                // Row 2: Direct size segmented buttons + Directional nudge controls.
                let ctrl_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let size_seg = gtk::Box::new(gtk::Orientation::Horizontal, 2);
                size_seg.add_css_class("ringo-we-seg-group");

                let size_choices: &[(&str, &str)] = if item.kind == "app-launcher" {
                    &[
                        ("small", "小"),
                        ("medium", "中"),
                        ("large", "大"),
                        ("full", "全範囲"),
                    ]
                } else {
                    &[("small", "小"), ("medium", "中")]
                };

                let mut size_btns: Vec<gtk::Button> = Vec::with_capacity(size_choices.len());
                for &(sz_id, sz_lbl) in size_choices {
                    let sz_btn = gtk::Button::with_label(sz_lbl);
                    sz_btn.add_css_class("ringo-we-seg-btn");
                    sz_btn.set_has_frame(false);
                    let is_cur = if item.kind == "app-launcher" {
                        item.size == sz_id
                    } else if sz_id == "medium" {
                        item.size == "medium"
                    } else {
                        item.size != "medium"
                    };
                    set_active_classes(&sz_btn, is_cur);
                    {
                        let ed = self.clone();
                        let wid = item.id.clone();
                        let target_sz = sz_id.to_string();
                        sz_btn.connect_clicked(move |_| {
                            let mut next = load_widget_layout();
                            let zn = load_world_zones();
                            let Some(cur) = next.iter().find(|w| w.id == wid) else {
                                return;
                            };
                            if cur.size == target_sz {
                                return;
                            }
                            let (cur_mw, cur_mh) = ed.mon_dims.get();
                            let cur_dock = ed.dock_fixed.get();
                            if resize_widget_in_layout(
                                &mut next,
                                &wid,
                                &target_sz,
                                ed.auto_align.get(),
                                cur_mw,
                                cur_mh,
                                cur_dock,
                            ) {
                                ed.commit_layout(next, zn);
                            }
                        });
                    }
                    size_seg.append(&sz_btn);
                    size_btns.push(sz_btn);
                }

                let ctrl_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                ctrl_spacer.set_hexpand(true);

                let nudge_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                for (sym, dir_x, dir_y, tip) in [
                    ("←", -1.0_f64, 0.0, "左へ移動"),
                    ("↑", 0.0, -1.0, "上へ移動"),
                    ("↓", 0.0, 1.0, "下へ移動"),
                    ("→", 1.0, 0.0, "右へ移動"),
                ] {
                    let mv = gtk::Button::with_label(sym);
                    mv.add_css_class("ringo-desktop-nudge-btn");
                    mv.add_css_class("ringo-we-nudge-btn");
                    mv.set_has_frame(false);
                    mv.set_tooltip_text(Some(tip));
                    let ed = self.clone();
                    let wid = item.id.clone();
                    mv.connect_clicked(move |_| {
                        let mut next = load_widget_layout();
                        let zn = load_world_zones();
                        let Some(cur) = next.iter().find(|w| w.id == wid).cloned() else {
                            return;
                        };
                        let (cur_mw, cur_mh) = ed.mon_dims.get();
                        let cur_dock = ed.dock_fixed.get();
                        let (px, py, _, _) =
                            compute_widget_geometry(&cur, cur_mw, cur_mh, cur_dock);
                        let auto_align = ed.auto_align.get();
                        let step = if auto_align { CELL_STRIDE } else { 32.0 };
                        let target_px = px + dir_x * step;
                        let target_py = py + dir_y * step;
                        let changed = if auto_align {
                            snap_widget_drop(
                                &mut next,
                                0,
                                &wid,
                                target_px,
                                target_py,
                                cur_mw,
                                cur_mh,
                                cur_dock,
                            )
                        } else {
                            move_widget_freely(
                                &mut next,
                                0,
                                &wid,
                                target_px,
                                target_py,
                                cur_mw,
                                cur_mh,
                                cur_dock,
                            )
                        };
                        if changed {
                            ed.commit_layout(next, zn);
                        }
                    });
                    nudge_box.append(&mv);
                }

                ctrl_row.append(&size_seg);
                ctrl_row.append(&ctrl_spacer);
                ctrl_row.append(&nudge_box);
                card.append(&ctrl_row);

                // Row 3: Collapsible inline launcher settings (for app-launcher only).
                if item.kind == "app-launcher" {
                    let mut auto_expand_this = false;
                    if !self.auto_expanded_once.borrow().contains(&item.id) {
                        self.auto_expanded_once.borrow_mut().insert(item.id.clone());
                        if !did_auto_expand_this_pass {
                            auto_expand_this = true;
                            did_auto_expand_this_pass = true;
                        }
                    }
                    self.append_inline_launcher_settings(
                        &card,
                        item,
                        &size_badge,
                        &size_btns,
                        auto_expand_this,
                    );
                }

                self.left_list_box.append(&card);
            }
        }

        // World clock cities card placed inside the scrollable left list.
        let wc_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        wc_card.add_css_class("ringo-we-card");
        wc_card.add_css_class("ringo-we-subcard");

        let wc_hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let wc_hdr = gtk::Label::new(Some("世界時計の都市"));
        wc_hdr.add_css_class("ringo-we-card-title");
        wc_hdr.set_xalign(0.0);
        wc_hdr.set_hexpand(true);
        let wc_badge = gtk::Label::new(Some(&format!("{} / 3 都市", zones.len())));
        wc_badge.add_css_class("ringo-we-count-badge");
        wc_hdr_row.append(&wc_hdr);
        wc_hdr_row.append(&wc_badge);
        wc_card.append(&wc_hdr_row);

        let wc_sub = gtk::Label::new(Some(
            "世界時計ウィジェットに表示する都市を最大3つまで選択できます",
        ));
        wc_sub.add_css_class("ringo-tile-sub");
        wc_sub.set_xalign(0.0);
        wc_sub.set_wrap(true);
        wc_card.append(&wc_sub);

        let wc_wrap = gtk::FlowBox::new();
        wc_wrap.add_css_class("ringo-we-city-flow");
        wc_wrap.set_selection_mode(gtk::SelectionMode::None);
        wc_wrap.set_homogeneous(true);
        wc_wrap.set_min_children_per_line(2);
        wc_wrap.set_max_children_per_line(3);
        wc_wrap.set_row_spacing(6);
        wc_wrap.set_column_spacing(6);
        for &(tz, city) in WORLD_CITY_PRESETS {
            let active = zones.iter().any(|z| z == tz);
            let chip_lbl = if active {
                format!("✓ {city}")
            } else {
                city.to_string()
            };
            let chip = gtk::Button::with_label(&chip_lbl);
            chip.add_css_class("ringo-we-chip");
            set_active_classes(&chip, active);
            chip.set_has_frame(false);
            let ed = self.clone();
            let tz_s = tz.to_string();
            chip.connect_clicked(move |_| {
                let lay = load_widget_layout();
                let mut next = load_world_zones();
                if let Some(pos) = next.iter().position(|z| z == &tz_s) {
                    if next.len() > 1 {
                        next.remove(pos);
                    }
                } else {
                    if next.len() >= 3 {
                        next.remove(0);
                    }
                    next.push(tz_s.clone());
                }
                ed.commit_layout(lay, next);
            });
            let fc = gtk::FlowBoxChild::new();
            fc.set_focusable(false);
            fc.set_child(Some(&chip));
            wc_wrap.insert(&fc, -1);
        }
        wc_card.append(&wc_wrap);
        self.left_list_box.append(&wc_card);

        // Rebuild right pane gallery cards.
        while let Some(c) = self.right_flow.first_child() {
            self.right_flow.remove(&c);
        }
        for entry in WIDGET_CATALOG {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
            card.add_css_class("ringo-we-gallery-card");
            card.set_size_request(230, -1);
            card.set_vexpand(true);

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let icon_badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            icon_badge.add_css_class("ringo-we-icon-badge");
            icon_badge.set_valign(gtk::Align::Center);
            let img = gtk::Image::from_icon_name(entry.icon);
            img.set_pixel_size(18);
            img.set_halign(gtk::Align::Center);
            img.set_valign(gtk::Align::Center);
            img.set_hexpand(true);
            icon_badge.append(&img);

            let ttl = gtk::Label::new(Some(entry.title));
            ttl.add_css_class("ringo-we-gallery-title");
            ttl.set_xalign(0.0);
            ttl.set_hexpand(true);
            ttl.set_ellipsize(pango::EllipsizeMode::End);

            top.append(&icon_badge);
            top.append(&ttl);
            if let Some(&cnt) = kind_counts.get(entry.kind) {
                if cnt > 0 {
                    let placed_badge = gtk::Label::new(Some(&format!("配置中 {cnt}")));
                    placed_badge.add_css_class("ringo-we-placed-badge");
                    placed_badge.set_valign(gtk::Align::Center);
                    top.append(&placed_badge);
                }
            }

            let desc = gtk::Label::new(Some(entry.desc));
            desc.add_css_class("ringo-we-gallery-desc");
            desc.set_xalign(0.0);
            desc.set_yalign(0.0);
            desc.set_wrap(true);
            desc.set_wrap_mode(pango::WrapMode::WordChar);
            desc.set_vexpand(true);

            let size_choices: &[(&str, &str)] = if entry.kind == "app-launcher" {
                &[
                    ("small", "＋ 小"),
                    ("medium", "＋ 中"),
                    ("large", "＋ 大"),
                    ("full", "＋ 全範囲"),
                ]
            } else {
                &[("small", "＋ 小"), ("medium", "＋ 中")]
            };
            let btns = gtk::Box::new(gtk::Orientation::Vertical, 6);
            for chunk in size_choices.chunks(2) {
                let row_btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row_btns.set_homogeneous(true);
                for &(size_id, size_lbl) in chunk {
                    let add_btn = gtk::Button::with_label(size_lbl);
                    add_btn.add_css_class("ringo-we-add-btn");
                    add_btn.set_has_frame(false);
                    add_btn.set_hexpand(true);
                    let ed = self.clone();
                    let kind = entry.kind.to_string();
                    let size_s = size_id.to_string();
                    add_btn.connect_clicked(move |_| {
                        let mut next = load_widget_layout();
                        let zn = load_world_zones();
                        let (cur_mw, cur_mh) = ed.mon_dims.get();
                        let cur_dock = ed.dock_fixed.get();
                        let (nx, ny) =
                            find_free_widget_slot(&next, 0, &size_s, cur_mw, cur_mh, cur_dock);
                        let id = format!("{}-{}", kind, glib::monotonic_time());
                        next.push(WidgetItem {
                            id,
                            kind: kind.clone(),
                            size: size_s.clone(),
                            monitor: 0,
                            x: nx,
                            y: ny,
                            width: None,
                            height: None,
                        });
                        ed.commit_layout(next, zn);
                    });
                    row_btns.append(&add_btn);
                }
                btns.append(&row_btns);
            }

            card.append(&top);
            card.append(&desc);
            card.append(&btns);
            let fc = gtk::FlowBoxChild::new();
            fc.set_focusable(false);
            fc.set_child(Some(&card));
            self.right_flow.insert(&fc, -1);
        }

        // Preserve scroll positions across rebuilds.
        let l_adj = self.left_scroll.vadjustment();
        let r_adj = self.right_scroll.vadjustment();
        glib::idle_add_local_once(move || {
            let l_max = (l_adj.upper() - l_adj.page_size()).max(0.0);
            l_adj.set_value(left_v.clamp(0.0, l_max));
            let r_max = (r_adj.upper() - r_adj.page_size()).max(0.0);
            r_adj.set_value(right_v.clamp(0.0, r_max));
        });
    }
}

/// Centered Liquid Glass Rename Dialog for desktop files and folders.
#[derive(Clone)]
pub struct RenameDialog {
    window: gtk::ApplicationWindow,
    content_slot: gtk::Box,
}

impl RenameDialog {
    pub fn new(app: &gtk::Application) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-desktop-rename"));
        window.set_keyboard_mode(KeyboardMode::Exclusive);

        let content_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.set_child(Some(&content_slot));
        window.set_visible(false);

        let win_esc = window.clone();
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                win_esc.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key);

        Self {
            window,
            content_slot,
        }
    }

    pub fn open(
        &self,
        monitor: &gdk::Monitor,
        target: PathBuf,
        on_done: Rc<dyn Fn(PathBuf)>,
    ) {
        while let Some(c) = self.content_slot.first_child() {
            self.content_slot.remove(&c);
        }

        let current_name = target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let is_dir = target.is_dir();
        let (stem, _) = split_name_ext(&current_name, is_dir);
        let stem_chars = stem.chars().count() as i32;

        let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        card.add_css_class("ringo-dialog");
        card.set_size_request(360, -1);

        let title = gtk::Label::new(Some("名称変更"));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);

        let entry = gtk::Entry::new();
        entry.set_text(&current_name);

        let err_lbl = gtk::Label::new(None);
        err_lbl.add_css_class("ringo-desktop-error");
        err_lbl.set_xalign(0.0);
        err_lbl.set_visible(false);

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_halign(gtk::Align::End);
        let cancel_btn = gtk::Button::with_label("キャンセル");
        cancel_btn.set_has_frame(false);
        let win_c = self.window.clone();
        cancel_btn.connect_clicked(move |_| win_c.set_visible(false));

        let ok_btn = gtk::Button::with_label("変更");
        ok_btn.add_css_class("ringo-accent-btn");
        ok_btn.set_has_frame(false);

        let submit: Rc<dyn Fn()> = {
            let win_ok = self.window.clone();
            let entry_ok = entry.clone();
            let err_ok = err_lbl.clone();
            let tgt = target.clone();
            Rc::new(move || {
                let text = entry_ok.text().to_string();
                match rename_item(&tgt, &text) {
                    Ok(new_path) => {
                        win_ok.set_visible(false);
                        on_done(new_path);
                    }
                    Err(msg) => {
                        err_ok.set_text(&msg);
                        err_ok.set_visible(true);
                    }
                }
            })
        };

        let sub_btn = submit.clone();
        ok_btn.connect_clicked(move |_| sub_btn());
        let sub_ent = submit;
        entry.connect_activate(move |_| sub_ent());

        row.append(&cancel_btn);
        row.append(&ok_btn);

        card.append(&title);
        card.append(&entry);
        card.append(&err_lbl);
        card.append(&row);
        self.content_slot.append(&card);

        self.window.set_monitor(Some(monitor));
        self.window.set_visible(true);
        self.window.present();

        let entry_focus = entry;
        glib::idle_add_local_once(move || {
            entry_focus.grab_focus();
            entry_focus.select_region(0, stem_chars);
        });
    }
}

/// Built-in macOS Get Info fallback dialog (used if `files-rs --properties` fails to launch).
#[derive(Clone)]
pub struct GetInfoDialog {
    window: gtk::ApplicationWindow,
    content_slot: gtk::Box,
}

impl GetInfoDialog {
    pub fn new(app: &gtk::Application) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-desktop-info"));
        window.set_keyboard_mode(KeyboardMode::OnDemand);

        let content_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.set_child(Some(&content_slot));
        window.set_visible(false);

        let win_esc = window.clone();
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                win_esc.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key);

        Self {
            window,
            content_slot,
        }
    }

    pub fn open(&self, monitor: &gdk::Monitor, path: &Path) {
        while let Some(c) = self.content_slot.first_child() {
            self.content_slot.remove(&c);
        }

        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("デスクトップ")
            .to_string();
        let meta = fs::metadata(path).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let kind_str = if is_dir { "フォルダ" } else { "ファイル" };
        let location = path
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/".to_string());
        let modified_str = meta
            .as_ref()
            .map(|m| format_timestamp_ja(m.mtime()))
            .unwrap_or_else(|| "—".to_string());
        let created_str = meta
            .as_ref()
            .and_then(|m| m.created().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| format_timestamp_ja(d.as_secs() as i64))
            .unwrap_or_else(|| modified_str.clone());
        let initial_size = if is_dir {
            "計算中…".to_string()
        } else {
            meta.as_ref()
                .map(|m| format_bytes_ja(m.len()))
                .unwrap_or_else(|| "—".to_string())
        };

        let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        card.add_css_class("ringo-dialog");
        card.set_size_request(340, -1);

        let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let icon = gtk::Image::from_icon_name(if is_dir { "folder" } else { "text-x-generic" });
        icon.set_pixel_size(36);
        let ttl_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
        ttl_col.set_hexpand(true);
        let ttl = gtk::Label::new(Some(&format!("{name} の情報")));
        ttl.add_css_class("ringo-tile-title");
        ttl.set_xalign(0.0);
        let sub = gtk::Label::new(Some(&initial_size));
        sub.add_css_class("ringo-muted");
        sub.set_xalign(0.0);
        ttl_col.append(&ttl);
        ttl_col.append(&sub);

        let close_btn = gtk::Button::from_icon_name("window-close-symbolic");
        close_btn.add_css_class("ringo-desktop-close-btn");
        close_btn.set_has_frame(false);
        let win_c = self.window.clone();
        close_btn.connect_clicked(move |_| win_c.set_visible(false));

        hdr.append(&icon);
        hdr.append(&ttl_col);
        hdr.append(&close_btn);
        card.append(&hdr);
        card.append(&make_sep());

        let grid = gtk::Grid::new();
        grid.set_row_spacing(6);
        grid.set_column_spacing(12);
        let size_val_lbl = gtk::Label::new(Some(&initial_size));
        size_val_lbl.set_xalign(0.0);

        let rows: Vec<(&str, String)> = vec![
            ("種類:", kind_str.to_string()),
            ("場所:", location),
            ("作成日:", created_str),
            ("変更日:", modified_str),
        ];
        let mut r = 0i32;
        for (k, v) in rows {
            let kl = gtk::Label::new(Some(k));
            kl.add_css_class("ringo-muted");
            kl.set_xalign(1.0);
            let vl = gtk::Label::new(Some(&v));
            vl.set_xalign(0.0);
            vl.set_selectable(true);
            vl.set_wrap(true);
            grid.attach(&kl, 0, r, 1, 1);
            grid.attach(&vl, 1, r, 1, 1);
            r += 1;
        }
        let sk = gtk::Label::new(Some("サイズ:"));
        sk.add_css_class("ringo-muted");
        sk.set_xalign(1.0);
        grid.attach(&sk, 0, r, 1, 1);
        grid.attach(&size_val_lbl, 1, r, 1, 1);
        card.append(&grid);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let open_finder = gtk::Button::with_label("Files(RS)で開く");
        open_finder.add_css_class("ringo-accent-btn");
        open_finder.set_has_frame(false);
        let p_open = path.to_path_buf();
        let win_f = self.window.clone();
        open_finder.connect_clicked(move |_| {
            win_f.set_visible(false);
            let p_str = p_open.to_string_lossy();
            crate::sysinfo::spawn_detached_app("files-rs", &[p_str.as_ref()]);
        });
        footer.append(&open_finder);
        card.append(&footer);

        self.content_slot.append(&card);
        self.window.set_monitor(Some(monitor));
        self.window.set_visible(true);
        self.window.present();

        if is_dir {
            let p_bg = path.to_path_buf();
            let (tx, rx) = mpsc::channel::<(u64, usize)>();
            std::thread::Builder::new()
                .name("ringo-desktop-info".to_string())
                .spawn(move || {
                    let _ = tx.send(summarize_directory(&p_bg));
                })
                .ok();
            let ws = size_val_lbl.downgrade();
            let wsub = sub.downgrade();
            glib::timeout_add_local(Duration::from_millis(120), move || {
                let (Some(sl), Some(sb)) = (ws.upgrade(), wsub.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                match rx.try_recv() {
                    Ok((bytes, items)) => {
                        let text = format!("{} ({items} 項目)", format_bytes_ja(bytes));
                        sl.set_text(&text);
                        sb.set_text(&text);
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                }
            });
        }
    }
}

fn make_sep() -> gtk::Separator {
    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.add_css_class("ringo-menu-sep");
    sep
}

fn make_switch_row_with_widget(
    label: &str,
    active: bool,
    on_toggle: impl Fn(bool) + 'static,
) -> (gtk::Box, gtk::Switch) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let lbl = gtk::Label::new(Some(label));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    let sw = gtk::Switch::new();
    sw.set_active(active);
    sw.set_valign(gtk::Align::Center);
    sw.connect_state_set(move |_, state| {
        on_toggle(state);
        glib::Propagation::Proceed
    });
    row.append(&lbl);
    row.append(&sw);
    (row, sw)
}

fn make_switch_row(label: &str, active: bool, on_toggle: impl Fn(bool) + 'static) -> gtk::Box {
    make_switch_row_with_widget(label, active, on_toggle).0
}

fn make_dropdown_row(
    label: &str,
    items: &[&str],
    selected: u32,
    on_select: impl Fn(u32) + 'static,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let lbl = gtk::Label::new(Some(label));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    let dd = gtk::DropDown::from_strings(items);
    dd.set_selected(selected);
    dd.connect_selected_notify(move |d| {
        on_select(d.selected());
    });
    row.append(&lbl);
    row.append(&dd);
    row
}

fn make_slider_row(
    label: &str,
    min: f64,
    max: f64,
    step: f64,
    value: f64,
    unit: &'static str,
    on_change: impl Fn(f64) + 'static,
) -> gtk::Box {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let lbl = gtk::Label::new(Some(label));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    let val_lbl = gtk::Label::new(Some(&format!("{}{unit}", value.round() as i32)));
    val_lbl.add_css_class("ringo-muted");
    hdr.append(&lbl);
    hdr.append(&val_lbl);

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, step);
    scale.add_css_class("ringo-mac-slider");
    scale.set_draw_value(false);
    scale.set_value(value);
    scale.set_hexpand(true);
    scale.connect_value_changed(move |s| {
        let v = s.value();
        val_lbl.set_text(&format!("{}{unit}", v.round() as i32));
        on_change(v);
    });

    col.append(&hdr);
    col.append(&scale);
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_editor_sizing_scales_generously_and_fits_monitor() {
        for (mw, mh) in [
            (1920.0, 1080.0),
            (2560.0, 1440.0),
            (1366.0, 768.0),
            (1280.0, 720.0),
            (1024.0, 768.0),
        ] {
            let (win_w, win_h) = compute_widget_editor_size(mw, mh);
            let (min_w, min_h) = compute_widget_editor_min_size(mw, mh);
            let left_w = compute_widget_editor_left_pane_width(win_w);

            assert!(
                (win_w as f64) <= mw - 80.0 && (win_h as f64) <= mh - 120.0,
                "editor {win_w}x{win_h} exceeds safe area for {mw}x{mh}"
            );
            assert!(
                win_w >= 944 && win_h >= 600,
                "editor {win_w}x{win_h} is too cramped for {mw}x{mh}"
            );
            assert!(
                min_w <= win_w - 28 && min_h <= win_h - 26,
                "minimum root size {min_w}x{min_h} exceeds outer-padded window {win_w}x{win_h}"
            );
            let panel_w = win_w - 28;
            let right_w = panel_w - left_w - 1;
            assert!(
                left_w >= 420 && right_w >= 480,
                "insufficient pane widths left={left_w} right={right_w} at {mw}x{mh}"
            );
        }

        assert_eq!(compute_widget_editor_size(1920.0, 1080.0), (1248, 799));
        assert_eq!(compute_widget_editor_size(2560.0, 1440.0), (1360, 880));
        assert_eq!(compute_widget_editor_size(1366.0, 768.0), (980, 640));
        assert_eq!(compute_widget_editor_size(1280.0, 720.0), (980, 600));
    }
}
