//! Floating macOS Liquid Glass desktop panels & dialogs (`Layer::Overlay`) and
//! movable `WidgetEditorOverlay` (`xdg_toplevel`):
//! - `ViewOptionsPanel`: 「デスクトップ」表示オプション (live icon size, grid spacing,
//!   text size, label position, item info, previews, stacks, sort order, special icons).
//! - `WidgetEditorOverlay`: 「ウィジェットを編集…」 movable gallery + active widget manager
//!   (add/remove/resize/reposition widgets, persist to dconf, live-refresh `WidgetsWindow`).
//! - `RenameDialog`: inline macOS Liquid Glass file/folder rename modal.
//! - `GetInfoDialog`: fallback macOS Get Info inspector if `files-rs --properties` is unavailable.

use chrono::Datelike;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use notchnux_core::calendar::{CalendarStore, CalendarSyncState};
use ringo_common::weather::{
    format_location_summary, preset_index_for, WeatherLocation, WEATHER_PRESETS,
};

use crate::app_launcher_widget::{
    auto_arrange_now, compute_responsive_layout, delete_launcher_config, list_launcher_apps,
    load_launcher_config, load_usage_scores, save_launcher_config, sort_apps_once,
    LauncherAppScope, LauncherArrangeMode, LauncherGridMetrics, LAUNCHER_MIN_H, LAUNCHER_MIN_W,
};
use crate::desktop::state::{
    find_free_widget_slot, format_bytes_ja, format_timestamp_ja, rename_item,
    save_photos_directory, save_stock_symbols, save_widget_layout, save_world_zones,
    split_name_ext, summarize_directory, DesktopViewSettings, LabelPosition, SortMode,
    StackGroupBy, StartCorner,
};
use crate::desktop::widget_preview::{build_widget_preview, WidgetPreviewSpec};
use crate::glass::{make_dynamic_glass_backdrop, GlassBackdropCache, GpuGlassBackdrop};
use crate::ipod_music_widget::{
    cached_playlists, delete_ipod_config, load_ipod_config, open_music_app, play_playlist_now,
    request_refresh_playlists, save_ipod_config, IpodFinish,
};
use crate::market::{MarketCategory, MAX_SELECTED_SYMBOLS};
use crate::memory_graph_widget::{
    delete_memory_graph_config, load_memory_graph_config, open_memory_manager_graph,
    request_refresh_now as request_mgraph_refresh_now, save_memory_graph_config,
    source_short_label, MemoryGraphColorMode, MEMORY_GRAPH_MIN_H, MEMORY_GRAPH_MIN_W,
    SOURCE_KEYS,
};
use crate::panel::PANEL_HEIGHT;
use crate::pixel_widgets::WidgetRenderStyle;
use crate::sysinfo::{
    format_time_in_zone, resolve_iana_zone, snapshot as sysinfo_snapshot, spawn_detached_app,
};
use crate::widgets::{
    compute_widget_geometry, is_freely_resizable_widget, load_photos_dir, load_photos_dir_raw,
    load_reminders, load_stock_symbols, load_widget_layout, load_world_zones,
    move_widget_freely, resize_widget_custom_in_layout, resize_widget_in_layout,
    resize_widget_rect_in_layout, save_reminders, snap_widget_drop, ReminderEntry, WidgetItem,
    WidgetWorkArea, CELL_STRIDE,
};

const PANEL_RADIUS: f64 = 20.0;

/// Floating macOS **「デスクトップ」表示オプション** inspector (`Layer::Overlay`).
#[derive(Clone)]
pub struct ViewOptionsPanel {
    window: gtk::ApplicationWindow,
    content_slot: gtk::Box,
    backdrop: GpuGlassBackdrop,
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
        scroll.set_kinetic_scrolling(true);
        scroll.set_overlay_scrolling(true);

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
                let old_id = slot.borrow_mut().take();
                if let Some(id) = old_id {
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
    ((panel_w as f64 * 0.35).round() as i32).clamp(420, 448)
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

fn is_three_size_catalog_kind(kind: &str) -> bool {
    matches!(
        kind,
        "stocks" | "calendar" | "ai-quota" | "ipod" | "screen-time"
    )
}

fn world_city_display_name(tz: &str) -> String {
    if let Some(&(_, city)) = WORLD_CITY_PRESETS.iter().find(|&&(z, _)| z == tz) {
        return city.to_string();
    }
    resolve_iana_zone(tz, chrono::Utc::now()).1
}

#[allow(clippy::too_many_arguments)]
fn widget_placed_summary_ja(
    item: &WidgetItem,
    zones: &[String],
    stocks: &[String],
    ai_agents: &[String],
    weather_city: &str,
    reminders: &[ReminderEntry],
    photos_dir: &Path,
    launcher_mode: LauncherArrangeMode,
    mgraph_color: MemoryGraphColorMode,
    ipod_finish: IpodFinish,
) -> String {
    match item.kind.as_str() {
        "clock" => {
            if item.size == "medium" {
                "デジタル時計と日付".to_string()
            } else {
                "アナログ文字盤".to_string()
            }
        }
        "world-clock" => {
            if zones.is_empty() {
                "都市未選択".to_string()
            } else {
                let names: Vec<String> =
                    zones.iter().take(3).map(|z| world_city_display_name(z)).collect();
                names.join(" ・ ")
            }
        }
        "calendar" => "月間 + Google カレンダー".to_string(),
        "weather" => {
            let city = if weather_city.trim().is_empty() {
                "東京"
            } else {
                weather_city.trim()
            };
            format!("地域: {city}")
        }
        "reminders" => {
            let open_cnt = reminders.iter().filter(|r| !r.done).count();
            format!("未完了 {open_cnt} / 全 {} 件", reminders.len())
        }
        "photos" => {
            let folder = photos_dir
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Pictures");
            format!("フォルダ: {folder}")
        }
        "battery" => "本体・周辺機器の残量".to_string(),
        "stocks" => {
            if let Some(first) = stocks.first() {
                let (name, _, _) = crate::market::display_labels_for(first);
                format!("{} ほか計 {} 件", name, stocks.len())
            } else {
                "銘柄未選択".to_string()
            }
        }
        "ai-quota" => format!("{} エージェント監視中", ai_agents.len()),
        "app-launcher" => match launcher_mode {
            LauncherArrangeMode::Manual => "並び順: 手動".to_string(),
            LauncherArrangeMode::Alphabetical => "並び順: A-Z・あ順".to_string(),
            LauncherArrangeMode::FrequentlyUsed => "並び順: よく使う順".to_string(),
        },
        "memory-graph" => format!("色分け: {}", mgraph_color.label_ja()),
        "ipod" => format!("外観: {}", ipod_finish.label_ja()),
        "screen-time" => "アプリ別使用時間・グラフ".to_string(),
        _ => format!("サイズ: {}", format_widget_size_ja(item)),
    }
}

fn build_preview_spec_for_item(
    item: &WidgetItem,
    zones: &[String],
    stocks: &[String],
    ai_agents: &[String],
    weather_city: &str,
    reminders: &[ReminderEntry],
    photos_dir: &Path,
) -> WidgetPreviewSpec {
    let custom_dims = if item.size == "custom" {
        Some((item.width.unwrap_or(320.0), item.height.unwrap_or(320.0)))
    } else {
        None
    };
    let (launcher_mode_label, launcher_arrange_mode) = if item.kind == "app-launcher" {
        let mode = load_launcher_config(&item.id).arrange_mode;
        let lbl = match mode {
            LauncherArrangeMode::Manual => "手動",
            LauncherArrangeMode::Alphabetical => "A-Z・あ順",
            LauncherArrangeMode::FrequentlyUsed => "よく使う",
        };
        (lbl.to_string(), mode)
    } else {
        ("よく使う".to_string(), LauncherArrangeMode::FrequentlyUsed)
    };
    let memory_graph_color_mode = if item.kind == "memory-graph" {
        load_memory_graph_config(&item.id).color_mode
    } else {
        MemoryGraphColorMode::Source
    };
    let ipod_finish = if item.kind == "ipod" {
        load_ipod_config(&item.id).finish
    } else {
        IpodFinish::default()
    };
    let photos_label = photos_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Pictures")
        .to_string();
    let reminder_items = if reminders.is_empty() {
        vec![("リマインダーなし".to_string(), false)]
    } else {
        reminders
            .iter()
            .take(4)
            .map(|r| (r.text.clone(), r.done))
            .collect()
    };

    WidgetPreviewSpec {
        kind: item.kind.clone(),
        size: item.size.clone(),
        custom_dims,
        world_zones: zones.to_vec(),
        stock_symbols: stocks.to_vec(),
        ai_agents: ai_agents.to_vec(),
        weather_city: if weather_city.trim().is_empty() {
            "東京".to_string()
        } else {
            weather_city.to_string()
        },
        reminder_items,
        photos_label,
        launcher_mode_label,
        memory_graph_color_mode,
        ipod_finish,
        launcher_arrange_mode,
        photos_dir: Some(photos_dir.to_path_buf()),
        is_gallery: false,
    }
}

#[derive(Clone, PartialEq)]
struct WidgetGalleryKey {
    kind_counts: Vec<usize>,
    cur_style: String,
    render_style: WidgetRenderStyle,
    glass_gen: u64,
    zones: Vec<String>,
    stocks: Vec<String>,
    ai_agents: Vec<String>,
    weather_loc_name: String,
    reminders: Vec<ReminderEntry>,
    photos_dir: std::path::PathBuf,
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
    right_stack: gtk::Stack,
    right_scroll: gtk::ScrolledWindow,
    right_flow: gtk::FlowBox,
    detail_scroll: gtk::ScrolledWindow,
    detail_box: gtk::Box,
    mon_dims: Rc<Cell<(f64, f64)>>,
    active_monitor_idx: Rc<Cell<usize>>,
    dock_fixed: Rc<Cell<bool>>,
    monitors: Rc<RefCell<Vec<EditorMonitorInfo>>>,
    auto_align: Rc<Cell<bool>>,
    widget_style: Rc<RefCell<String>>,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    glass_cache: GlassBackdropCache,
    calendar_store: CalendarStore,
    syncing_controls: Rc<Cell<bool>>,
    selected_widget_id: Rc<RefCell<Option<String>>>,
    last_detail_widget_id: Rc<RefCell<Option<String>>>,
    last_gallery_key: Rc<RefCell<Option<WidgetGalleryKey>>>,
    pending_save: Rc<RefCell<Option<(glib::SourceId, Vec<WidgetItem>)>>>,
    cached_layout: Rc<RefCell<Vec<WidgetItem>>>,
    cached_zones: Rc<RefCell<Vec<String>>>,
    cached_stocks: Rc<RefCell<Vec<String>>>,
    active_market_category: Rc<Cell<MarketCategory>>,
    on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>, Vec<String>)>,
    on_align_now: Rc<dyn Fn(usize)>,
    on_toggle_auto_align: Rc<dyn Fn(bool)>,
    on_change_widget_style: Rc<dyn Fn(String)>,
    on_weather_location_changed: Rc<dyn Fn(WeatherLocation)>,
    on_focus_existing: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
}

fn flush_save_slot(slot: &Rc<RefCell<Option<(glib::SourceId, Vec<WidgetItem>)>>>) {
    let pending = slot.borrow_mut().take();
    if let Some((src, layout)) = pending {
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
        size_badges: &[gtk::Label],
        size_btns: &[gtk::Button],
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

        let det_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        det_box.set_margin_top(2);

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
                    ed.commit_layout(next, zn, load_stock_symbols());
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
                        ed.commit_layout(next, zn, load_stock_symbols());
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
            let badges_c = size_badges.to_vec();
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
                let badge_txt = format!("{nw_i}×{nh_i}");
                for b in &badges_c {
                    b.set_text(&badge_txt);
                }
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
                        let st = {
                            let cached = ed2.cached_stocks.borrow();
                            if cached.is_empty() {
                                drop(cached);
                                load_stock_symbols()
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
                            ed2.commit_layout_live(next, zn, st);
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
        card.append(&det_box);
    }

    fn append_inline_memory_graph_settings(
        &self,
        card: &gtk::Box,
        item: &WidgetItem,
        size_badges: &[gtk::Label],
        size_btns: &[gtk::Button],
    ) {
        let (cur_mw, cur_mh) = self.mon_dims.get();
        let cur_dock = self.dock_fixed.get();
        let area = WidgetWorkArea::compute(cur_mw, cur_mh, cur_dock);
        let min_w = MEMORY_GRAPH_MIN_W.min(area.usable_w).max(1.0);
        let min_h = MEMORY_GRAPH_MIN_H.min(area.usable_h).max(1.0);
        let max_w = area.usable_w.max(min_w);
        let max_h = area.usable_h.max(min_h);
        let (cur_px, cur_py, cur_w, cur_h) = compute_widget_geometry(item, cur_mw, cur_mh, cur_dock);
        let wid = item.id.clone();

        let det_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        det_box.set_margin_top(2);

        let cur_w_rc = Rc::new(Cell::new(cur_w));
        let cur_h_rc = Rc::new(Cell::new(cur_h));

        let format_readout = |w: f64, h: f64| {
            format!(
                "現在 {}×{} px（最大 {}×{} px）",
                w.round() as i32,
                h.round() as i32,
                max_w.round() as i32,
                max_h.round() as i32
            )
        };

        let top_info_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let size_readout = gtk::Label::new(Some(&format_readout(cur_w, cur_h)));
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
                    ed.commit_layout(next, zn, load_stock_symbols());
                }
            });
        }
        top_info_row.append(&size_readout);
        top_info_row.append(&max_btn);
        det_box.append(&top_info_row);

        // Quick shape preset buttons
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
                ("ワイド", QuickShape::Custom(640.0, 360.0)),
                ("大スクエア", QuickShape::Custom(536.0, 536.0)),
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
                        ed.commit_layout(next, zn, load_stock_symbols());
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
            let badges_c = size_badges.to_vec();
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
                ro.set_text(&format!(
                    "現在 {nw_i}×{nh_i} px（最大 {}×{} px）",
                    max_w.round() as i32,
                    max_h.round() as i32
                ));
                let badge_txt = format!("{nw_i}×{nh_i}");
                for b in &badges_c {
                    b.set_text(&badge_txt);
                }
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
                        let stocks = {
                            let cached = ed2.cached_stocks.borrow();
                            if cached.is_empty() {
                                drop(cached);
                                load_stock_symbols()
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
                            ed2.commit_layout_live(next, zn, stocks);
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

        let gcfg = load_memory_graph_config(&wid);

        // Color mode selector
        let color_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let color_lbl = gtk::Label::new(Some("色分け"));
        color_lbl.set_xalign(0.0);
        color_lbl.set_hexpand(true);
        let color_seg = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        color_seg.add_css_class("ringo-we-seg-group");
        let color_btns: Rc<RefCell<Vec<(MemoryGraphColorMode, gtk::Button)>>> =
            Rc::new(RefCell::new(Vec::new()));
        for (target_mode, label) in [
            (MemoryGraphColorMode::Source, "エージェント"),
            (MemoryGraphColorMode::Project, "プロジェクト"),
            (MemoryGraphColorMode::Recency, "更新順"),
        ] {
            let btn = gtk::Button::with_label(label);
            btn.add_css_class("ringo-we-seg-btn");
            btn.set_has_frame(false);
            set_active_classes(&btn, gcfg.color_mode == target_mode);
            color_seg.append(&btn);
            color_btns.borrow_mut().push((target_mode, btn));
        }
        {
            let btns_all = Rc::clone(&color_btns);
            for (target_mode, btn) in color_btns.borrow().iter() {
                let wid_m = wid.clone();
                let target = *target_mode;
                let btns_c = Rc::clone(&btns_all);
                btn.connect_clicked(move |_| {
                    let mut cfg = load_memory_graph_config(&wid_m);
                    if cfg.color_mode != target {
                        cfg.color_mode = target;
                        save_memory_graph_config(&wid_m, &cfg);
                    }
                    for (m, b) in btns_c.borrow().iter() {
                        set_active_classes(b, *m == target);
                    }
                });
            }
        }
        color_row.append(&color_lbl);
        color_row.append(&color_seg);
        det_box.append(&color_row);

        // Source visibility toggle chips
        let src_flow = gtk::FlowBox::new();
        src_flow.set_selection_mode(gtk::SelectionMode::None);
        src_flow.set_min_children_per_line(3);
        src_flow.set_max_children_per_line(5);
        src_flow.set_row_spacing(4);
        src_flow.set_column_spacing(4);
        for &src in &SOURCE_KEYS {
            let active = gcfg.source_enabled(src);
            let lbl = source_short_label(src);
            let chip_lbl = if active {
                format!("✓ {lbl}")
            } else {
                lbl.to_string()
            };
            let chip = gtk::Button::with_label(&chip_lbl);
            chip.add_css_class("ringo-we-chip");
            set_active_classes(&chip, active);
            chip.set_has_frame(false);
            let wid_s = wid.clone();
            let src_s = src.to_string();
            let lbl_s = lbl.to_string();
            chip.connect_clicked(move |b| {
                let mut cfg = load_memory_graph_config(&wid_s);
                let next_active = !cfg.source_enabled(&src_s);
                cfg.set_source_enabled(&src_s, next_active);
                save_memory_graph_config(&wid_s, &cfg);
                let next_lbl = if next_active {
                    format!("✓ {lbl_s}")
                } else {
                    lbl_s.clone()
                };
                b.set_label(&next_lbl);
                set_active_classes(b, next_active);
            });
            let fc = gtk::FlowBoxChild::new();
            fc.set_focusable(false);
            fc.set_child(Some(&chip));
            src_flow.insert(&fc, -1);
        }
        det_box.append(&src_flow);

        det_box.append(&make_switch_row(
            "関連推定リンクを表示 (TF-IDF)",
            gcfg.show_related,
            {
                let wid_r = wid.clone();
                move |active| {
                    let mut cfg = load_memory_graph_config(&wid_r);
                    cfg.show_related = active;
                    save_memory_graph_config(&wid_r, &cfg);
                }
            },
        ));
        det_box.append(&make_switch_row("孤立ノードを表示", gcfg.show_orphans, {
            let wid_o = wid.clone();
            move |active| {
                let mut cfg = load_memory_graph_config(&wid_o);
                cfg.show_orphans = active;
                save_memory_graph_config(&wid_o, &cfg);
            }
        }));
        det_box.append(&make_switch_row("ノードラベルを表示", gcfg.show_labels, {
            let wid_l = wid;
            move |active| {
                let mut cfg = load_memory_graph_config(&wid_l);
                cfg.show_labels = active;
                save_memory_graph_config(&wid_l, &cfg);
            }
        }));

        let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let refresh_btn = gtk::Button::with_label("今すぐ再読み込み");
        refresh_btn.add_css_class("ringo-we-action-btn");
        refresh_btn.set_has_frame(false);
        refresh_btn.connect_clicked(|_| {
            request_mgraph_refresh_now();
        });
        let open_btn = gtk::Button::with_label("AI 共有記憶を開く");
        open_btn.add_css_class("ringo-we-action-btn");
        open_btn.set_has_frame(false);
        open_btn.connect_clicked(|_| {
            open_memory_manager_graph(None);
        });
        act_row.append(&refresh_btn);
        act_row.append(&open_btn);
        det_box.append(&act_row);
        card.append(&det_box);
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
        desc: "月間カレンダーと Google カレンダーの予定を表示",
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
        title: "株価・市況",
        desc: "代表的な株式指数・為替・暗号資産をリアルタイム表示",
        icon: "office-chart-line-symbolic",
    },
    WidgetCatalogEntry {
        kind: "ai-quota",
        title: "AI 残り利用枠",
        desc: "Antigravity・Codex・Claude Code 等の残り利用枠とリセット時刻をリアルタイム表示",
        icon: "utilities-system-monitor-symbolic",
    },
    WidgetCatalogEntry {
        kind: "app-launcher",
        title: "アプリランチャー",
        desc: "枠内にアプリアイコンをiPhone風に整列・起動",
        icon: "view-grid-symbolic",
    },
    WidgetCatalogEntry {
        kind: "memory-graph",
        title: "AI 共有記憶グラフ",
        desc: "AI 共有記憶の関連グラフをリアルタイム表示",
        icon: "network-workgroup-symbolic",
    },
    WidgetCatalogEntry {
        kind: "ipod",
        title: "音楽プレイヤー",
        desc: "Musicアプリのプレイリストを選んでクリックホイールで操作できる音楽プレイヤー",
        icon: "multimedia-player-symbolic",
    },
    WidgetCatalogEntry {
        kind: "screen-time",
        title: "スクリーンタイム",
        desc: "各アプリごとの使用時間をリアルタイムにグラフ表示",
        icon: "alarm-symbolic",
    },
];

const WORLD_CITY_PRESETS: &[(&str, &str)] = &[
    ("Asia/Tokyo", "東京"),
    ("Asia/Singapore", "シンガポール"),
    ("Asia/Seoul", "ソウル"),
    ("Europe/London", "ロンドン"),
    ("Europe/Paris", "パリ"),
    ("America/New_York", "ニューヨーク"),
    ("America/Los_Angeles", "ロサンゼルス"),
    ("Pacific/Honolulu", "ホノルル"),
    ("Australia/Sydney", "シドニー"),
];

impl WidgetEditorOverlay {
    pub fn new(
        app: &gtk::Application,
        on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>, Vec<String>)>,
        auto_align: Rc<Cell<bool>>,
        widget_style: Rc<RefCell<String>>,
        render_style: Rc<Cell<WidgetRenderStyle>>,
        glass_cache: GlassBackdropCache,
        calendar_store: CalendarStore,
        on_align_now: Rc<dyn Fn(usize)>,
        on_toggle_auto_align: Rc<dyn Fn(bool)>,
        on_change_widget_style: Rc<dyn Fn(String)>,
        on_weather_location_changed: Rc<dyn Fn(WeatherLocation)>,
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
        let selected_widget_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let last_detail_widget_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let last_gallery_key: Rc<RefCell<Option<WidgetGalleryKey>>> = Rc::new(RefCell::new(None));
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

        let left_hint = gtk::Label::new(Some("クリックして個別設定を表示"));
        left_hint.add_css_class("ringo-we-pane-hint");
        left_hint.set_xalign(0.0);
        left_pane.append(&left_hint);

        let left_scroll = gtk::ScrolledWindow::new();
        left_scroll.add_css_class("ringo-we-scroll");
        left_scroll.set_overlay_scrolling(false);
        left_scroll.set_kinetic_scrolling(true);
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

        // Right pane: Master-detail gtk::Stack switching between Gallery ("gallery") and Individual Settings ("detail").
        let right_pane = gtk::Box::new(gtk::Orientation::Vertical, 8);
        right_pane.add_css_class("ringo-we-pane");
        right_pane.add_css_class("ringo-we-right-pane");
        right_pane.set_hexpand(true);
        right_pane.set_vexpand(true);

        let right_stack = gtk::Stack::new();
        right_stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        right_stack.set_transition_duration(180);
        right_stack.set_hhomogeneous(false);
        right_stack.set_vhomogeneous(false);
        right_stack.set_hexpand(true);
        right_stack.set_vexpand(true);

        // Page 1: Gallery ("gallery")
        let gallery_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        gallery_page.set_hexpand(true);
        gallery_page.set_vexpand(true);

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
        gallery_page.append(&right_hdr_row);

        let right_scroll = gtk::ScrolledWindow::new();
        right_scroll.add_css_class("ringo-we-scroll");
        right_scroll.set_overlay_scrolling(false);
        right_scroll.set_kinetic_scrolling(true);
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
        gallery_page.append(&right_scroll);
        right_stack.add_named(&gallery_page, Some("gallery"));

        // Page 2: Dedicated Individual Settings ("detail")
        let detail_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        detail_page.set_hexpand(true);
        detail_page.set_vexpand(true);

        let back_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
        let delete_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));

        let detail_hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        detail_hdr_row.add_css_class("ringo-we-detail-header");

        let back_btn = gtk::Button::with_label("← ギャラリーに戻る");
        back_btn.add_css_class("ringo-we-back-btn");
        back_btn.set_has_frame(false);
        {
            let slot = Rc::clone(&back_slot);
            back_btn.connect_clicked(move |_| {
                let cb = slot.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            });
        }

        let detail_hdr_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        detail_hdr_spacer.set_hexpand(true);

        let detail_del_btn = gtk::Button::with_label("このウィジェットを削除");
        detail_del_btn.add_css_class("ringo-we-danger-btn");
        detail_del_btn.set_has_frame(false);
        {
            let slot = Rc::clone(&delete_slot);
            detail_del_btn.connect_clicked(move |_| {
                let cb = slot.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            });
        }

        detail_hdr_row.append(&back_btn);
        detail_hdr_row.append(&detail_hdr_spacer);
        detail_hdr_row.append(&detail_del_btn);
        detail_page.append(&detail_hdr_row);
        detail_page.append(&make_sep());

        let detail_scroll = gtk::ScrolledWindow::new();
        detail_scroll.add_css_class("ringo-we-scroll");
        detail_scroll.set_overlay_scrolling(false);
        detail_scroll.set_kinetic_scrolling(true);
        detail_scroll.set_vexpand(true);
        detail_scroll.set_hexpand(true);
        detail_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

        let detail_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        detail_box.set_margin_end(6);
        detail_box.set_margin_bottom(8);
        detail_scroll.set_child(Some(&detail_box));
        detail_page.append(&detail_scroll);
        right_stack.add_named(&detail_page, Some("detail"));
        right_stack.set_visible_child_name("gallery");

        right_pane.append(&right_stack);
        body.append(&right_pane);

        root.append(&body);
        root.append(&make_sep());

        // --- Persistent footer hint bar ---
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("ringo-we-footer");
        let hint_icon = gtk::Image::from_icon_name("dialog-information-symbolic");
        hint_icon.set_pixel_size(14);
        let hint_lbl = gtk::Label::new(Some(
            "配置中ウィジェットをクリックすると個別設定を表示 ・ ドラッグ移動／四辺四隅ドラッグでリサイズ（Shift でグリッド吸着）",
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
        let sel_esc = selected_widget_id.clone();
        let back_esc = Rc::clone(&back_slot);
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                flush_save_slot(&ps_esc);
                let has_sel = sel_esc.borrow().is_some();
                if has_sel {
                    let cb = back_esc.borrow().clone();
                    if let Some(cb) = cb {
                        cb();
                        return glib::Propagation::Stop;
                    }
                }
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

        let ed = Self {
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
            right_stack,
            right_scroll,
            right_flow,
            detail_scroll,
            detail_box,
            mon_dims,
            active_monitor_idx,
            dock_fixed,
            monitors,
            auto_align,
            widget_style,
            render_style,
            glass_cache,
            calendar_store,
            syncing_controls,
            selected_widget_id,
            last_detail_widget_id,
            last_gallery_key,
            pending_save,
            cached_layout: Rc::new(RefCell::new(Vec::new())),
            cached_zones: Rc::new(RefCell::new(Vec::new())),
            cached_stocks: Rc::new(RefCell::new(Vec::new())),
            active_market_category: Rc::new(Cell::new(MarketCategory::Index)),
            on_widgets_updated,
            on_align_now,
            on_toggle_auto_align,
            on_change_widget_style,
            on_weather_location_changed,
            on_focus_existing: Rc::new(RefCell::new(None)),
        };

        {
            let ed_b = ed.clone();
            *back_slot.borrow_mut() = Some(Rc::new(move || {
                ed_b.flush_pending_save();
                *ed_b.selected_widget_id.borrow_mut() = None;
                ed_b.rebuild();
            }));
        }
        {
            let ed_d = ed.clone();
            *delete_slot.borrow_mut() = Some(Rc::new(move || {
                let wid_opt = ed_d.selected_widget_id.borrow().clone();
                if let Some(wid) = wid_opt {
                    ed_d.delete_widget_by_id(&wid);
                }
            }));
        }
        ed
    }

    pub fn set_focus_existing_handler(&self, cb: Rc<dyn Fn()>) {
        *self.on_focus_existing.borrow_mut() = Some(cb);
    }

    pub fn refresh_if_visible(&self) {
        if self.window.is_visible() {
            self.rebuild();
        }
    }

    pub fn refresh_backdrop(&self) {
        if !self.window.is_visible() {
            return;
        }
        fn queue_draw_recursive(widget: &gtk::Widget) {
            widget.queue_draw();
            let mut child = widget.first_child();
            while let Some(c) = child {
                let next = c.next_sibling();
                queue_draw_recursive(&c);
                child = next;
            }
        }
        queue_draw_recursive(self.right_stack.upcast_ref());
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
        self.open_with_monitors_inner(monitor_idx, monitors, focus_widget_id);
    }

    pub fn open_with_monitors(&self, monitor_idx: usize, monitors: Vec<EditorMonitorInfo>) {
        self.open_with_monitors_inner(monitor_idx, monitors, None);
    }

    fn open_with_monitors_inner(
        &self,
        monitor_idx: usize,
        mut monitors: Vec<EditorMonitorInfo>,
        focus_widget_id: Option<&str>,
    ) {
        let was_visible = self.window.is_visible();
        let prev_monitor = self.active_monitor_idx.get();
        *self.selected_widget_id.borrow_mut() = focus_widget_id.map(str::to_string);
        if focus_widget_id.is_some() {
            *self.last_detail_widget_id.borrow_mut() = None;
        }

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
            .unwrap_or(EditorMonitorInfo {
                index: monitor_idx,
                width: 1920.0,
                height: 1080.0,
                dock_fixed: true,
            });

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
            self.detail_scroll.vadjustment().set_value(0.0);
        }

        self.rebuild();
        if !was_visible {
            self.window.set_visible(true);
        }
        self.window.present();
        if was_visible {
            let cb = self.on_focus_existing.borrow().clone();
            if let Some(cb) = cb {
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
        !self.left_scroll.is_overlay_scrolling()
            && !self.right_scroll.is_overlay_scrolling()
            && !self.detail_scroll.is_overlay_scrolling()
    }

    pub fn active_right_view(&self) -> String {
        self.right_stack
            .visible_child_name()
            .map(|g| g.to_string())
            .unwrap_or_default()
    }

    pub fn gallery_card_count(&self) -> usize {
        let mut count = 0;
        let mut child = self.right_flow.first_child();
        while let Some(c) = child {
            count += 1;
            child = c.next_sibling();
        }
        count
    }

    pub fn first_placed_widget_id(&self) -> Option<String> {
        load_widget_layout().into_iter().next().map(|w| w.id)
    }

    pub fn select_widget_for_test(&self, wid: &str) {
        self.flush_pending_save();
        *self.selected_widget_id.borrow_mut() = Some(wid.to_string());
        *self.last_detail_widget_id.borrow_mut() = None;
        self.rebuild();
    }

    pub fn clear_selection_for_test(&self) {
        self.flush_pending_save();
        *self.selected_widget_id.borrow_mut() = None;
        self.rebuild();
    }

    fn delete_widget_by_id(&self, wid: &str) {
        self.flush_pending_save();
        let mut next = load_widget_layout();
        let zn = load_world_zones();
        if next.iter().any(|w| w.id == wid && w.kind == "app-launcher") {
            delete_launcher_config(wid);
        }
        if next.iter().any(|w| w.id == wid && w.kind == "memory-graph") {
            delete_memory_graph_config(wid);
        }
        if next.iter().any(|w| w.id == wid && w.kind == "ipod") {
            delete_ipod_config(wid);
        }
        next.retain(|w| w.id != wid);
        if self.selected_widget_id.borrow().as_deref() == Some(wid) {
            *self.selected_widget_id.borrow_mut() = None;
        }
        if self.last_detail_widget_id.borrow().as_deref() == Some(wid) {
            *self.last_detail_widget_id.borrow_mut() = None;
        }
        self.commit_layout(next, zn, load_stock_symbols());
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

    fn commit_layout(&self, layout: Vec<WidgetItem>, zones: Vec<String>, stocks: Vec<String>) {
        self.flush_pending_save();
        let clean_stocks = crate::market::sanitize_symbol_list(&stocks);
        *self.cached_layout.borrow_mut() = layout.clone();
        *self.cached_zones.borrow_mut() = zones.clone();
        *self.cached_stocks.borrow_mut() = clean_stocks.clone();
        let _ = save_widget_layout(&layout);
        let _ = save_world_zones(&zones);
        (self.on_widgets_updated)(layout, zones, clean_stocks);
        self.rebuild();
    }

    fn commit_stock_symbols(&self, stocks: Vec<String>) {
        self.flush_pending_save();
        let layout = load_widget_layout();
        let zones = load_world_zones();
        let clean_stocks = crate::market::sanitize_symbol_list(&stocks);
        *self.cached_layout.borrow_mut() = layout.clone();
        *self.cached_zones.borrow_mut() = zones.clone();
        *self.cached_stocks.borrow_mut() = clean_stocks.clone();
        let _ = save_stock_symbols(&clean_stocks);
        (self.on_widgets_updated)(layout, zones, clean_stocks);
        self.rebuild();
    }

    fn commit_layout_live(&self, layout: Vec<WidgetItem>, zones: Vec<String>, stocks: Vec<String>) {
        *self.cached_layout.borrow_mut() = layout.clone();
        *self.cached_zones.borrow_mut() = zones.clone();
        *self.cached_stocks.borrow_mut() = stocks.clone();
        (self.on_widgets_updated)(layout.clone(), zones, stocks);
        let old_pending = self.pending_save.borrow_mut().take();
        if let Some((old_src, _)) = old_pending {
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
        let detail_v = self.detail_scroll.vadjustment().value();

        let layout = load_widget_layout();
        let zones = load_world_zones();
        let stocks = load_stock_symbols();
        let ai_agents = crate::ai_quota::load_selected_agents();
        let weather_loc = notchnux_core::config::ConfigStore::new().weather_location();
        let reminders = load_reminders();
        let photos_dir = load_photos_dir();

        *self.cached_layout.borrow_mut() = layout.clone();
        *self.cached_zones.borrow_mut() = zones.clone();
        *self.cached_stocks.borrow_mut() = stocks.clone();
        let on_mon = layout.clone();

        // Clear stale selection if the widget was removed.
        {
            let mut sel_mut = self.selected_widget_id.borrow_mut();
            if let Some(ref wid) = *sel_mut {
                if !on_mon.iter().any(|w| &w.id == wid) {
                    *sel_mut = None;
                }
            }
        }
        let selected_id = self.selected_widget_id.borrow().clone();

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

        // Rebuild left pane master list of placed widgets.
        self.left_count_badge
            .set_text(&format!("{} 個", on_mon.len()));
        while let Some(c) = self.left_list_box.first_child() {
            self.left_list_box.remove(&c);
        }

        let mut kind_counts: HashMap<String, usize> = HashMap::new();
        for w in &on_mon {
            *kind_counts.entry(w.kind.clone()).or_insert(0) += 1;
        }
        let mut left_badges: HashMap<String, gtk::Label> = HashMap::new();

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
                "右側のギャラリーから追加し、配置中ウィジェットをクリックすると個別の設定画面が開きます",
            ));
            empty_sub.add_css_class("ringo-tile-sub");
            empty_sub.set_wrap(true);
            empty_sub.set_justify(gtk::Justification::Center);
            empty_card.append(&empty_icon);
            empty_card.append(&empty_ttl);
            empty_card.append(&empty_sub);
            self.left_list_box.append(&empty_card);
        } else {
            for item in &on_mon {
                let is_sel = selected_id.as_deref() == Some(item.id.as_str());
                let card = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                card.add_css_class("ringo-we-placed-card");
                if is_sel {
                    card.add_css_class("selected");
                }

                let entry = WIDGET_CATALOG.iter().find(|c| c.kind == item.kind);
                let meta_title = entry.map(|c| c.title).unwrap_or(&item.kind);
                let icon_name = entry.map(|c| c.icon).unwrap_or("view-grid-symbolic");
                let launcher_mode = if item.kind == "app-launcher" {
                    load_launcher_config(&item.id).arrange_mode
                } else {
                    LauncherArrangeMode::FrequentlyUsed
                };
                let mgraph_color = if item.kind == "memory-graph" {
                    load_memory_graph_config(&item.id).color_mode
                } else {
                    MemoryGraphColorMode::Source
                };
                let ipod_finish = if item.kind == "ipod" {
                    load_ipod_config(&item.id).finish
                } else {
                    IpodFinish::default()
                };
                let summary_str = widget_placed_summary_ja(
                    item,
                    &zones,
                    &stocks,
                    &ai_agents,
                    &weather_loc.name,
                    &reminders,
                    &photos_dir,
                    launcher_mode,
                    mgraph_color,
                    ipod_finish,
                );

                let select_btn = gtk::Button::new();
                select_btn.add_css_class("ringo-we-placed-btn");
                select_btn.set_has_frame(false);
                select_btn.set_hexpand(true);
                select_btn.set_tooltip_text(Some("クリックしてこのウィジェットの個別設定を開く"));

                let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let icon_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                icon_box.add_css_class("ringo-we-placed-icon-box");
                icon_box.set_valign(gtk::Align::Center);
                let card_icon = gtk::Image::from_icon_name(icon_name);
                card_icon.set_pixel_size(15);
                card_icon.set_halign(gtk::Align::Center);
                card_icon.set_valign(gtk::Align::Center);
                card_icon.set_hexpand(true);
                icon_box.append(&card_icon);

                let text_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
                text_col.set_hexpand(true);
                text_col.set_valign(gtk::Align::Center);
                let lbl = gtk::Label::new(Some(meta_title));
                lbl.add_css_class("ringo-we-card-title");
                lbl.set_xalign(0.0);
                lbl.set_ellipsize(pango::EllipsizeMode::End);

                let summary_lbl = gtk::Label::new(Some(&summary_str));
                summary_lbl.add_css_class("ringo-we-placed-summary");
                summary_lbl.set_xalign(0.0);
                summary_lbl.set_ellipsize(pango::EllipsizeMode::End);
                text_col.append(&lbl);
                text_col.append(&summary_lbl);

                let size_badge = gtk::Label::new(Some(&format_widget_size_ja(item)));
                size_badge.add_css_class("ringo-we-size-badge");
                size_badge.set_valign(gtk::Align::Center);
                left_badges.insert(item.id.clone(), size_badge.clone());

                let chev = gtk::Image::from_icon_name("go-next-symbolic");
                chev.set_pixel_size(14);
                chev.add_css_class("ringo-we-chevron");
                chev.set_valign(gtk::Align::Center);

                btn_row.append(&icon_box);
                btn_row.append(&text_col);
                btn_row.append(&size_badge);
                btn_row.append(&chev);
                select_btn.set_child(Some(&btn_row));

                {
                    let ed = self.clone();
                    let wid = item.id.clone();
                    select_btn.connect_clicked(move |_| {
                        ed.flush_pending_save();
                        *ed.selected_widget_id.borrow_mut() = Some(wid.clone());
                        ed.rebuild();
                    });
                }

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
                        ed.delete_widget_by_id(&wid);
                    });
                }

                card.append(&select_btn);
                card.append(&rm_btn);
                self.left_list_box.append(&card);
            }
        }

        // Right view: Individual settings screen when selected, otherwise Gallery ("gallery").
        let same_detail_widget = selected_id.is_some()
            && *self.last_detail_widget_id.borrow() == selected_id;
        let showing_detail = if let Some(item) = selected_id
            .as_deref()
            .and_then(|wid| on_mon.iter().find(|w| w.id == wid))
        {
            if !same_detail_widget {
                self.detail_scroll.vadjustment().set_value(0.0);
            }
            *self.last_detail_widget_id.borrow_mut() = Some(item.id.clone());
            self.rebuild_detail_view(
                item,
                &zones,
                &stocks,
                &ai_agents,
                &weather_loc,
                &reminders,
                &photos_dir,
                &left_badges,
            );
            self.right_stack.set_visible_child_name("detail");
            true
        } else {
            *self.last_detail_widget_id.borrow_mut() = None;
            self.right_stack.set_visible_child_name("gallery");
            false
        };

        // Keep gallery cards fresh without rebuilding 13 previews unnecessarily when
        // staying in detail view or when gallery inputs and counts have not changed.
        let need_gallery_rebuild = !showing_detail || self.last_gallery_key.borrow().is_none();
        if need_gallery_rebuild {
            let gallery_key = WidgetGalleryKey {
                kind_counts: WIDGET_CATALOG
                    .iter()
                    .map(|e| *kind_counts.get(e.kind).unwrap_or(&0))
                    .collect(),
                cur_style: cur_style.to_string(),
                render_style: self.render_style.get(),
                glass_gen: self.glass_cache.generation(),
                zones: zones.clone(),
                stocks: stocks.clone(),
                ai_agents: ai_agents.clone(),
                weather_loc_name: weather_loc.name.clone(),
                reminders: reminders.clone(),
                photos_dir: photos_dir.clone(),
            };
            let matches_existing = self
                .last_gallery_key
                .borrow()
                .as_ref()
                == Some(&gallery_key);
            if !matches_existing {
                while let Some(c) = self.right_flow.first_child() {
                    self.right_flow.remove(&c);
                }
                for entry in WIDGET_CATALOG {
                    let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
                    card.add_css_class("ringo-we-gallery-card");
                    card.set_size_request(276, -1);
                    card.set_vexpand(true);

                    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    let icon_badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    icon_badge.add_css_class("ringo-we-icon-badge");
                    icon_badge.set_valign(gtk::Align::Center);
                    let img = gtk::Image::from_icon_name(entry.icon);
                    img.set_pixel_size(16);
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
                            let placed_badge =
                                gtk::Label::new(Some(&format!("配置中 {cnt}")));
                            placed_badge.add_css_class("ringo-we-placed-badge");
                            placed_badge.set_valign(gtk::Align::Center);
                            top.append(&placed_badge);
                        }
                    }

                    let gal_spec = WidgetPreviewSpec::for_gallery_with_context(
                        entry.kind,
                        &zones,
                        &stocks,
                        &ai_agents,
                        &weather_loc.name,
                        &reminders,
                        &photos_dir,
                    );
                    let preview = build_widget_preview(
                        &gal_spec,
                        self.render_style.clone(),
                        self.glass_cache.clone(),
                        &self.calendar_store,
                        162,
                        true,
                    );

                    let desc = gtk::Label::new(Some(entry.desc));
                    desc.add_css_class("ringo-we-gallery-desc");
                    desc.set_xalign(0.0);
                    desc.set_yalign(0.0);
                    desc.set_wrap(true);
                    desc.set_wrap_mode(pango::WrapMode::WordChar);
                    desc.set_vexpand(true);

                    let size_choices: &[(&str, &str)] =
                        if is_freely_resizable_widget(entry.kind) {
                            &[
                                ("small", "＋ 小"),
                                ("medium", "＋ 中"),
                                ("large", "＋ 大"),
                                ("full", "＋ 全範囲"),
                            ]
                        } else if is_three_size_catalog_kind(entry.kind) {
                            &[("small", "＋ 小"), ("medium", "＋ 中"), ("large", "＋ 大")]
                        } else {
                            &[("small", "＋ 小"), ("medium", "＋ 中")]
                        };
                    let btns = gtk::Box::new(gtk::Orientation::Vertical, 6);
                    let chunk_size = if is_three_size_catalog_kind(entry.kind) {
                        3
                    } else {
                        2
                    };
                    for chunk in size_choices.chunks(chunk_size) {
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
                                let (nx, ny) = find_free_widget_slot(
                                    &next,
                                    0,
                                    &size_s,
                                    cur_mw,
                                    cur_mh,
                                    cur_dock,
                                );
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
                                ed.commit_layout(next, zn, load_stock_symbols());
                            });
                            row_btns.append(&add_btn);
                        }
                        btns.append(&row_btns);
                    }

                    card.append(&top);
                    card.append(&preview);
                    card.append(&desc);
                    card.append(&btns);
                    let fc = gtk::FlowBoxChild::new();
                    fc.set_focusable(false);
                    fc.set_child(Some(&card));
                    self.right_flow.insert(&fc, -1);
                }
                *self.last_gallery_key.borrow_mut() = Some(gallery_key);
            }
        }

        // Preserve scroll positions across rebuilds.
        let l_adj = self.left_scroll.vadjustment();
        let r_adj = self.right_scroll.vadjustment();
        let d_adj = self.detail_scroll.vadjustment();
        let restore_detail_scroll = same_detail_widget;
        glib::idle_add_local_once(move || {
            let l_max = (l_adj.upper() - l_adj.page_size()).max(0.0);
            l_adj.set_value(left_v.clamp(0.0, l_max));
            let r_max = (r_adj.upper() - r_adj.page_size()).max(0.0);
            r_adj.set_value(right_v.clamp(0.0, r_max));
            if restore_detail_scroll {
                let d_max = (d_adj.upper() - d_adj.page_size()).max(0.0);
                d_adj.set_value(detail_v.clamp(0.0, d_max));
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_detail_view(
        &self,
        item: &WidgetItem,
        zones: &[String],
        stocks: &[String],
        ai_agents: &[String],
        weather_loc: &WeatherLocation,
        reminders: &[ReminderEntry],
        photos_dir: &Path,
        left_badges: &HashMap<String, gtk::Label>,
    ) {
        while let Some(c) = self.detail_box.first_child() {
            self.detail_box.remove(&c);
        }

        let entry = WIDGET_CATALOG.iter().find(|c| c.kind == item.kind);
        let meta_title = entry.map(|c| c.title).unwrap_or(&item.kind);
        let meta_desc = entry
            .map(|c| c.desc)
            .unwrap_or("デスクトップに配置されたウィジェット");
        let icon_name = entry.map(|c| c.icon).unwrap_or("view-grid-symbolic");

        // Card 1: Hero summary & live size/config-aware visual preview.
        let hero_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        hero_card.add_css_class("ringo-we-detail-hero");

        let hero_top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let icon_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        icon_box.add_css_class("ringo-we-placed-icon-box");
        icon_box.set_valign(gtk::Align::Center);
        let img = gtk::Image::from_icon_name(icon_name);
        img.set_pixel_size(16);
        img.set_halign(gtk::Align::Center);
        img.set_valign(gtk::Align::Center);
        img.set_hexpand(true);
        icon_box.append(&img);

        let hero_ttl = gtk::Label::new(Some(meta_title));
        hero_ttl.add_css_class("ringo-we-detail-title");
        hero_ttl.set_xalign(0.0);
        hero_ttl.set_hexpand(true);
        hero_ttl.set_ellipsize(pango::EllipsizeMode::End);

        let detail_size_badge = gtk::Label::new(Some(&format_widget_size_ja(item)));
        detail_size_badge.add_css_class("ringo-we-size-badge");
        detail_size_badge.set_valign(gtk::Align::Center);

        hero_top.append(&icon_box);
        hero_top.append(&hero_ttl);
        hero_top.append(&detail_size_badge);
        hero_card.append(&hero_top);

        let hero_desc = gtk::Label::new(Some(meta_desc));
        hero_desc.add_css_class("ringo-tile-sub");
        hero_desc.set_xalign(0.0);
        hero_desc.set_wrap(true);
        hero_card.append(&hero_desc);

        let preview_spec = build_preview_spec_for_item(
            item,
            zones,
            stocks,
            ai_agents,
            &weather_loc.name,
            reminders,
            photos_dir,
        );
        let hero_preview = build_widget_preview(
            &preview_spec,
            self.render_style.clone(),
            self.glass_cache.clone(),
            &self.calendar_store,
            200,
            false,
        );
        hero_card.append(&hero_preview);
        self.detail_box.append(&hero_card);

        // Card 2: Basic placement, preset size, and directional nudge controls.
        let basic_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        basic_card.add_css_class("ringo-we-card");

        let (cur_mw, cur_mh) = self.mon_dims.get();
        let cur_dock = self.dock_fixed.get();
        let (px, py, pw, ph) = compute_widget_geometry(item, cur_mw, cur_mh, cur_dock);

        let basic_hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let basic_hdr = gtk::Label::new(Some("配置とサイズ"));
        basic_hdr.add_css_class("ringo-we-card-title");
        basic_hdr.set_xalign(0.0);
        basic_hdr.set_hexpand(true);
        let pos_lbl = gtk::Label::new(Some(&format!(
            "X: {} / Y: {} ・ {}×{} px",
            px.round() as i32,
            py.round() as i32,
            pw.round() as i32,
            ph.round() as i32
        )));
        pos_lbl.add_css_class("ringo-we-mono-val");
        basic_hdr_row.append(&basic_hdr);
        basic_hdr_row.append(&pos_lbl);
        basic_card.append(&basic_hdr_row);

        let ctrl_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let size_seg = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        size_seg.add_css_class("ringo-we-seg-group");

        let size_choices: &[(&str, &str)] = if is_freely_resizable_widget(&item.kind) {
            &[
                ("small", "小"),
                ("medium", "中"),
                ("large", "大"),
                ("full", "全範囲"),
            ]
        } else if is_three_size_catalog_kind(&item.kind) {
            &[("small", "小"), ("medium", "中"), ("large", "大")]
        } else {
            &[("small", "小"), ("medium", "中")]
        };

        let mut size_btns: Vec<gtk::Button> = Vec::with_capacity(size_choices.len());
        for &(sz_id, sz_lbl) in size_choices {
            let sz_btn = gtk::Button::with_label(sz_lbl);
            sz_btn.add_css_class("ringo-we-seg-btn");
            sz_btn.set_has_frame(false);
            let is_cur = if is_freely_resizable_widget(&item.kind) {
                item.size == sz_id
            } else if is_three_size_catalog_kind(&item.kind) {
                if sz_id == "small" {
                    item.size != "medium" && item.size != "large"
                } else {
                    item.size == sz_id
                }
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
                        ed.commit_layout(next, zn, load_stock_symbols());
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
                let (cpx, cpy, _, _) = compute_widget_geometry(&cur, cur_mw, cur_mh, cur_dock);
                let auto_align = ed.auto_align.get();
                let step = if auto_align { CELL_STRIDE } else { 32.0 };
                let target_px = cpx + dir_x * step;
                let target_py = cpy + dir_y * step;
                let changed = if auto_align {
                    snap_widget_drop(
                        &mut next, 0, &wid, target_px, target_py, cur_mw, cur_mh, cur_dock,
                    )
                } else {
                    move_widget_freely(
                        &mut next, 0, &wid, target_px, target_py, cur_mw, cur_mh, cur_dock,
                    )
                };
                if changed {
                    ed.commit_layout(next, zn, load_stock_symbols());
                }
            });
            nudge_box.append(&mv);
        }

        ctrl_row.append(&size_seg);
        ctrl_row.append(&ctrl_spacer);
        ctrl_row.append(&nudge_box);
        basic_card.append(&ctrl_row);
        self.detail_box.append(&basic_card);

        // Card 3: Dedicated widget-specific configuration card tailored to each of the 13 kinds.
        let spec_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        spec_card.add_css_class("ringo-we-card");
        spec_card.add_css_class("ringo-we-subcard");

        let badges_for_slider = if let Some(lb) = left_badges.get(&item.id) {
            vec![detail_size_badge.clone(), lb.clone()]
        } else {
            vec![detail_size_badge.clone()]
        };

        match item.kind.as_str() {
            "app-launcher" => {
                let hdr = gtk::Label::new(Some("ランチャーの詳細設定"));
                hdr.add_css_class("ringo-we-card-title");
                hdr.set_xalign(0.0);
                spec_card.append(&hdr);
                self.append_inline_launcher_settings(
                    &spec_card,
                    item,
                    &badges_for_slider,
                    &size_btns,
                );
            }
            "memory-graph" => {
                let hdr = gtk::Label::new(Some("AI 共有記憶グラフの詳細設定"));
                hdr.add_css_class("ringo-we-card-title");
                hdr.set_xalign(0.0);
                spec_card.append(&hdr);
                self.append_inline_memory_graph_settings(
                    &spec_card,
                    item,
                    &badges_for_slider,
                    &size_btns,
                );
            }
            "ai-quota" => {
                self.append_ai_quota_detail(&spec_card, ai_agents);
            }
            "stocks" => {
                self.append_stocks_detail(&spec_card, stocks);
            }
            "world-clock" => {
                self.append_world_clock_detail(&spec_card, zones);
            }
            "weather" => {
                self.append_weather_detail(&spec_card, weather_loc);
            }
            "calendar" => {
                self.append_calendar_detail(&spec_card);
            }
            "photos" => {
                self.append_photos_detail(&spec_card, photos_dir);
            }
            "reminders" => {
                self.append_reminders_detail(&spec_card, reminders);
            }
            "clock" => {
                self.append_clock_detail(&spec_card, item);
            }
            "battery" => {
                self.append_battery_detail(&spec_card);
            }
            "ipod" => {
                self.append_ipod_detail(&spec_card, &item.id);
            }
            "screen-time" => {
                self.append_screen_time_detail(&spec_card);
            }
            _ => {
                let lbl = gtk::Label::new(Some("このウィジェットには固有の追加設定がありません"));
                lbl.add_css_class("ringo-tile-sub");
                lbl.set_xalign(0.0);
                spec_card.append(&lbl);
            }
        }
        self.detail_box.append(&spec_card);
    }

    fn append_ai_quota_detail(&self, card: &gtk::Box, ai_agents: &[String]) {
        let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let hdr = gtk::Label::new(Some("表示する AI エージェント"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        hdr.set_hexpand(true);
        let badge = gtk::Label::new(Some(&format!(
            "{} / {} 件",
            ai_agents.len(),
            crate::ai_quota::MAX_SELECTED_AGENTS
        )));
        badge.add_css_class("ringo-we-count-badge");
        let refresh_btn = gtk::Button::with_label("今すぐ更新");
        refresh_btn.add_css_class("ringo-we-action-btn");
        refresh_btn.add_css_class("compact");
        refresh_btn.set_has_frame(false);
        refresh_btn.connect_clicked(|_| {
            crate::ai_quota::request_refresh_now();
        });
        let reset_btn = gtk::Button::with_label("既定に戻す");
        reset_btn.add_css_class("ringo-we-action-btn");
        reset_btn.add_css_class("compact");
        reset_btn.set_has_frame(false);
        {
            let ed = self.clone();
            reset_btn.connect_clicked(move |_| {
                let _ = crate::ai_quota::save_selected_agents(&crate::ai_quota::default_agents());
                ed.rebuild();
            });
        }
        hdr_row.append(&hdr);
        hdr_row.append(&badge);
        hdr_row.append(&refresh_btn);
        hdr_row.append(&reset_btn);
        card.append(&hdr_row);

        let sub = gtk::Label::new(Some(
            "監視する AI エージェントと表示順を選択できます（小:2件 / 中:3件 / 大:5件をリアルタイム表示）",
        ));
        sub.add_css_class("ringo-tile-sub");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        card.append(&sub);

        let sel_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        for (idx, aid) in ai_agents.iter().enumerate() {
            let (agent_name, sub_name, cat_tag) = crate::ai_quota::display_labels_for(aid);
            let sel_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            sel_row.add_css_class("ringo-we-market-selected-row");

            let num_lbl = gtk::Label::new(Some(&format!("{}.", idx + 1)));
            num_lbl.add_css_class("ringo-we-mono-val");
            num_lbl.set_width_chars(2);
            num_lbl.set_xalign(1.0);

            let name_lbl = gtk::Label::new(Some(&format!("{agent_name} ({sub_name})")));
            name_lbl.add_css_class("ringo-we-market-sel-name");
            name_lbl.set_xalign(0.0);
            name_lbl.set_hexpand(true);
            name_lbl.set_ellipsize(pango::EllipsizeMode::End);

            let tag_lbl = gtk::Label::new(Some(cat_tag));
            tag_lbl.add_css_class("ringo-we-cat-tag");
            tag_lbl.set_valign(gtk::Align::Center);

            let up_btn = gtk::Button::with_label("↑");
            up_btn.add_css_class("ringo-we-mini-btn");
            up_btn.set_has_frame(false);
            up_btn.set_sensitive(idx > 0);
            up_btn.set_tooltip_text(Some("上へ移動"));
            {
                let ed = self.clone();
                up_btn.connect_clicked(move |_| {
                    let next = crate::ai_quota::move_agent(
                        &crate::ai_quota::load_selected_agents(),
                        idx,
                        -1,
                    );
                    let _ = crate::ai_quota::save_selected_agents(&next);
                    ed.rebuild();
                });
            }

            let dn_btn = gtk::Button::with_label("↓");
            dn_btn.add_css_class("ringo-we-mini-btn");
            dn_btn.set_has_frame(false);
            dn_btn.set_sensitive(idx + 1 < ai_agents.len());
            dn_btn.set_tooltip_text(Some("下へ移動"));
            {
                let ed = self.clone();
                dn_btn.connect_clicked(move |_| {
                    let next = crate::ai_quota::move_agent(
                        &crate::ai_quota::load_selected_agents(),
                        idx,
                        1,
                    );
                    let _ = crate::ai_quota::save_selected_agents(&next);
                    ed.rebuild();
                });
            }

            let rm_btn = gtk::Button::with_label("×");
            rm_btn.add_css_class("ringo-we-mini-btn");
            rm_btn.add_css_class("destructive");
            rm_btn.set_has_frame(false);
            rm_btn.set_sensitive(ai_agents.len() > 1);
            rm_btn.set_tooltip_text(Some("選択を解除"));
            {
                let ed = self.clone();
                let aid_rm = aid.clone();
                rm_btn.connect_clicked(move |_| {
                    let next = crate::ai_quota::remove_agent(
                        &crate::ai_quota::load_selected_agents(),
                        &aid_rm,
                    );
                    let _ = crate::ai_quota::save_selected_agents(&next);
                    ed.rebuild();
                });
            }

            sel_row.append(&num_lbl);
            sel_row.append(&name_lbl);
            sel_row.append(&tag_lbl);
            sel_row.append(&up_btn);
            sel_row.append(&dn_btn);
            sel_row.append(&rm_btn);
            sel_box.append(&sel_row);
        }
        card.append(&sel_box);

        let wrap = gtk::FlowBox::new();
        wrap.add_css_class("ringo-we-city-flow");
        wrap.set_selection_mode(gtk::SelectionMode::None);
        wrap.set_homogeneous(true);
        wrap.set_min_children_per_line(2);
        wrap.set_max_children_per_line(2);
        wrap.set_row_spacing(6);
        wrap.set_column_spacing(6);
        for spec in crate::ai_quota::AI_AGENTS {
            let active = ai_agents.iter().any(|s| s == spec.id);
            let chip_lbl = if active {
                format!("✓ {}", spec.chip_label)
            } else {
                spec.chip_label.to_string()
            };
            let chip = gtk::Button::with_label(&chip_lbl);
            chip.add_css_class("ringo-we-chip");
            if let Some(lbl) = chip
                .child()
                .and_then(|c| c.downcast::<gtk::Label>().ok())
            {
                lbl.set_ellipsize(pango::EllipsizeMode::End);
            }
            set_active_classes(&chip, active);
            chip.set_has_frame(false);
            chip.set_tooltip_text(Some(spec.id));
            let ed = self.clone();
            let aid_s = spec.id.to_string();
            chip.connect_clicked(move |_| {
                let next = crate::ai_quota::toggle_agent_selection(
                    &crate::ai_quota::load_selected_agents(),
                    &aid_s,
                );
                let _ = crate::ai_quota::save_selected_agents(&next);
                ed.rebuild();
            });
            let fc = gtk::FlowBoxChild::new();
            fc.set_focusable(false);
            fc.set_child(Some(&chip));
            wrap.insert(&fc, -1);
        }
        card.append(&wrap);
    }

    fn append_stocks_detail(&self, card: &gtk::Box, stocks: &[String]) {
        let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let hdr = gtk::Label::new(Some("株価・市況の表示銘柄"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        hdr.set_hexpand(true);
        let badge = gtk::Label::new(Some(&format!(
            "{} / {} 件",
            stocks.len(),
            MAX_SELECTED_SYMBOLS
        )));
        badge.add_css_class("ringo-we-count-badge");
        let refresh_btn = gtk::Button::with_label("今すぐ更新");
        refresh_btn.add_css_class("ringo-we-action-btn");
        refresh_btn.add_css_class("compact");
        refresh_btn.set_has_frame(false);
        refresh_btn.connect_clicked(|_| {
            crate::market::request_refresh_now();
        });
        let reset_btn = gtk::Button::with_label("既定に戻す");
        reset_btn.add_css_class("ringo-we-action-btn");
        reset_btn.add_css_class("compact");
        reset_btn.set_has_frame(false);
        {
            let ed = self.clone();
            reset_btn.connect_clicked(move |_| {
                ed.commit_stock_symbols(crate::market::default_symbols());
            });
        }
        hdr_row.append(&hdr);
        hdr_row.append(&badge);
        hdr_row.append(&refresh_btn);
        hdr_row.append(&reset_btn);
        card.append(&hdr_row);

        let sub = gtk::Label::new(Some(
            "株式指数・為替相場・暗号資産から最大6件を選択できます（小:2件 / 中:3件 / 大:6件をリアルタイム表示）",
        ));
        sub.add_css_class("ringo-tile-sub");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        card.append(&sub);

        let sel_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        for (idx, sym) in stocks.iter().enumerate() {
            let (card_name, sub_name, cat) = crate::market::display_labels_for(sym);
            let sel_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            sel_row.add_css_class("ringo-we-market-selected-row");

            let num_lbl = gtk::Label::new(Some(&format!("{}.", idx + 1)));
            num_lbl.add_css_class("ringo-we-mono-val");
            num_lbl.set_width_chars(2);
            num_lbl.set_xalign(1.0);

            let label_text = if cat == MarketCategory::Custom {
                card_name
            } else {
                format!("{card_name} ({sub_name})")
            };
            let name_lbl = gtk::Label::new(Some(&label_text));
            name_lbl.add_css_class("ringo-we-market-sel-name");
            name_lbl.set_xalign(0.0);
            name_lbl.set_hexpand(true);
            name_lbl.set_ellipsize(pango::EllipsizeMode::End);

            let tag_lbl = gtk::Label::new(Some(cat.short_tag()));
            tag_lbl.add_css_class("ringo-we-cat-tag");
            tag_lbl.set_valign(gtk::Align::Center);

            let up_btn = gtk::Button::with_label("↑");
            up_btn.add_css_class("ringo-we-mini-btn");
            up_btn.set_has_frame(false);
            up_btn.set_sensitive(idx > 0);
            up_btn.set_tooltip_text(Some("上へ移動"));
            {
                let ed = self.clone();
                up_btn.connect_clicked(move |_| {
                    let next = crate::market::move_symbol(&load_stock_symbols(), idx, -1);
                    ed.commit_stock_symbols(next);
                });
            }

            let dn_btn = gtk::Button::with_label("↓");
            dn_btn.add_css_class("ringo-we-mini-btn");
            dn_btn.set_has_frame(false);
            dn_btn.set_sensitive(idx + 1 < stocks.len());
            dn_btn.set_tooltip_text(Some("下へ移動"));
            {
                let ed = self.clone();
                dn_btn.connect_clicked(move |_| {
                    let next = crate::market::move_symbol(&load_stock_symbols(), idx, 1);
                    ed.commit_stock_symbols(next);
                });
            }

            let rm_btn = gtk::Button::with_label("×");
            rm_btn.add_css_class("ringo-we-mini-btn");
            rm_btn.add_css_class("destructive");
            rm_btn.set_has_frame(false);
            rm_btn.set_sensitive(stocks.len() > 1);
            rm_btn.set_tooltip_text(Some("選択を解除"));
            {
                let ed = self.clone();
                let sym_rm = sym.clone();
                rm_btn.connect_clicked(move |_| {
                    let next = crate::market::remove_symbol(&load_stock_symbols(), &sym_rm);
                    ed.commit_stock_symbols(next);
                });
            }

            sel_row.append(&num_lbl);
            sel_row.append(&name_lbl);
            sel_row.append(&tag_lbl);
            sel_row.append(&up_btn);
            sel_row.append(&dn_btn);
            sel_row.append(&rm_btn);
            sel_box.append(&sel_row);
        }
        card.append(&sel_box);

        let cat_seg = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        cat_seg.add_css_class("ringo-we-seg-group");
        let active_cat = self.active_market_category.get();
        for cat in [
            MarketCategory::Index,
            MarketCategory::Forex,
            MarketCategory::Crypto,
        ] {
            let cat_btn = gtk::Button::with_label(cat.label_ja());
            cat_btn.add_css_class("ringo-we-seg-btn");
            cat_btn.set_has_frame(false);
            cat_btn.set_hexpand(true);
            set_active_classes(&cat_btn, active_cat == cat);
            let ed = self.clone();
            cat_btn.connect_clicked(move |_| {
                ed.active_market_category.set(cat);
                ed.rebuild();
            });
            cat_seg.append(&cat_btn);
        }
        card.append(&cat_seg);

        let mkt_wrap = gtk::FlowBox::new();
        mkt_wrap.add_css_class("ringo-we-city-flow");
        mkt_wrap.set_selection_mode(gtk::SelectionMode::None);
        mkt_wrap.set_homogeneous(true);
        mkt_wrap.set_min_children_per_line(2);
        mkt_wrap.set_max_children_per_line(2);
        mkt_wrap.set_row_spacing(6);
        mkt_wrap.set_column_spacing(6);
        for inst in crate::market::presets_for_category(active_cat) {
            let active = stocks
                .iter()
                .any(|s| s.eq_ignore_ascii_case(inst.symbol));
            let chip_lbl = if active {
                format!("✓ {}", inst.chip_label)
            } else {
                inst.chip_label.to_string()
            };
            let chip = gtk::Button::with_label(&chip_lbl);
            chip.add_css_class("ringo-we-chip");
            if let Some(lbl) = chip
                .child()
                .and_then(|c| c.downcast::<gtk::Label>().ok())
            {
                lbl.set_ellipsize(pango::EllipsizeMode::End);
            }
            set_active_classes(&chip, active);
            chip.set_has_frame(false);
            chip.set_tooltip_text(Some(inst.symbol));
            let ed = self.clone();
            let sym_s = inst.symbol.to_string();
            chip.connect_clicked(move |_| {
                let next = crate::market::toggle_symbol_selection(&load_stock_symbols(), &sym_s);
                ed.commit_stock_symbols(next);
            });
            let fc = gtk::FlowBoxChild::new();
            fc.set_focusable(false);
            fc.set_child(Some(&chip));
            mkt_wrap.insert(&fc, -1);
        }
        card.append(&mkt_wrap);

        let custom_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let custom_entry = gtk::Entry::new();
        custom_entry.add_css_class("ringo-we-market-entry");
        custom_entry.set_width_chars(12);
        custom_entry.set_placeholder_text(Some("任意ティッカー追加 (例: AAPL, 7203.T)"));
        custom_entry.set_hexpand(true);
        let add_custom_btn = gtk::Button::with_label("追加");
        add_custom_btn.add_css_class("ringo-we-action-btn");
        add_custom_btn.set_has_frame(false);
        {
            let ed = self.clone();
            let entry_c = custom_entry.clone();
            let submit = Rc::new(move || {
                let raw = entry_c.text().to_string();
                if let Some(next) = crate::market::add_custom_symbol(&load_stock_symbols(), &raw) {
                    entry_c.set_text("");
                    ed.commit_stock_symbols(next);
                }
            });
            let submit_e = Rc::clone(&submit);
            custom_entry.connect_activate(move |_| submit_e());
            add_custom_btn.connect_clicked(move |_| submit());
        }
        custom_row.append(&custom_entry);
        custom_row.append(&add_custom_btn);
        card.append(&custom_row);
    }

    fn append_world_clock_detail(&self, card: &gtk::Box, zones: &[String]) {
        let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let hdr = gtk::Label::new(Some("表示する都市（最大 3 都市）"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        hdr.set_hexpand(true);
        let badge = gtk::Label::new(Some(&format!("{} / 3 都市", zones.len())));
        badge.add_css_class("ringo-we-count-badge");
        let reset_btn = gtk::Button::with_label("既定に戻す");
        reset_btn.add_css_class("ringo-we-action-btn");
        reset_btn.add_css_class("compact");
        reset_btn.set_has_frame(false);
        {
            let ed = self.clone();
            reset_btn.connect_clicked(move |_| {
                ed.commit_layout(
                    load_widget_layout(),
                    vec![
                        "Asia/Tokyo".to_string(),
                        "Europe/London".to_string(),
                        "America/New_York".to_string(),
                    ],
                    load_stock_symbols(),
                );
            });
        }
        hdr_row.append(&hdr);
        hdr_row.append(&badge);
        hdr_row.append(&reset_btn);
        card.append(&hdr_row);

        let sub = gtk::Label::new(Some("世界時計に表示する都市を最大3つまで選択できます"));
        sub.add_css_class("ringo-tile-sub");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        card.append(&sub);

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
                ed.commit_layout(lay, next, load_stock_symbols());
            });
            let fc = gtk::FlowBoxChild::new();
            fc.set_focusable(false);
            fc.set_child(Some(&chip));
            wc_wrap.insert(&fc, -1);
        }
        card.append(&wc_wrap);

        // Live current-time preview rows for selected zones.
        let now_utc = chrono::Utc::now();
        let now_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        for (idx, tz) in zones.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("ringo-we-market-selected-row");
            let num_lbl = gtk::Label::new(Some(&format!("{}.", idx + 1)));
            num_lbl.add_css_class("ringo-we-mono-val");
            let city_lbl = gtk::Label::new(Some(&world_city_display_name(tz)));
            city_lbl.add_css_class("ringo-we-market-sel-name");
            city_lbl.set_xalign(0.0);
            city_lbl.set_hexpand(true);
            let tm_lbl = gtk::Label::new(Some(&format_time_in_zone(tz, now_utc)));
            tm_lbl.add_css_class("ringo-we-mono-val");
            row.append(&num_lbl);
            row.append(&city_lbl);
            row.append(&tm_lbl);
            now_box.append(&row);
        }
        card.append(&now_box);
    }

    fn append_weather_detail(&self, card: &gtk::Box, weather_loc: &WeatherLocation) {
        let hdr = gtk::Label::new(Some("天気の地域設定"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        card.append(&hdr);

        let sub = gtk::Label::new(Some(
            "選択した地域はデスクトップの天気ウィジェットとノッチの天気予報に自動同期されます",
        ));
        sub.add_css_class("ringo-tile-sub");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        card.append(&sub);

        let cur_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        cur_row.add_css_class("ringo-we-setting-row");
        let cur_lbl = gtk::Label::new(Some("現在の地域"));
        cur_lbl.add_css_class("ringo-muted");
        let cur_val = gtk::Label::new(Some(&format_location_summary(weather_loc)));
        cur_val.set_xalign(1.0);
        cur_val.set_hexpand(true);
        cur_val.set_ellipsize(pango::EllipsizeMode::End);
        cur_row.append(&cur_lbl);
        cur_row.append(&cur_val);
        card.append(&cur_row);

        let preset_idx = preset_index_for(weather_loc);
        let has_custom = preset_idx.is_none();
        let mut labels: Vec<String> = Vec::with_capacity(WEATHER_PRESETS.len() + 1);
        if has_custom {
            labels.push(format!("カスタム: {}", format_location_summary(weather_loc)));
        }
        for p in WEATHER_PRESETS {
            labels.push(p.label.to_string());
        }
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let dropdown = gtk::DropDown::from_strings(&label_refs);
        dropdown.add_css_class("ringo-we-dropdown");
        dropdown.set_enable_search(true);
        let init_sel = match preset_idx {
            Some(i) => i as u32,
            None => 0,
        };
        dropdown.set_selected(init_sel);
        {
            let ed = self.clone();
            dropdown.connect_selected_notify(move |dd| {
                let sel = dd.selected() as usize;
                let preset_pos = if has_custom {
                    if sel == 0 {
                        return;
                    }
                    sel - 1
                } else {
                    sel
                };
                if let Some(p) = WEATHER_PRESETS.get(preset_pos) {
                    let next = p.to_location();
                    let cur = notchnux_core::config::ConfigStore::new().weather_location();
                    if next != cur {
                        (ed.on_weather_location_changed)(next);
                        ed.rebuild();
                    }
                }
            });
        }
        card.append(&dropdown);

        let custom_hdr = gtk::Label::new(Some("カスタム座標を指定"));
        custom_hdr.add_css_class("ringo-muted");
        custom_hdr.set_xalign(0.0);
        card.append(&custom_hdr);

        let custom_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let city_entry = gtk::Entry::new();
        city_entry.add_css_class("ringo-we-market-entry");
        city_entry.set_placeholder_text(Some("都市名"));
        city_entry.set_text(&weather_loc.name);
        city_entry.set_hexpand(true);

        let lat_entry = gtk::Entry::new();
        lat_entry.add_css_class("ringo-we-market-entry");
        lat_entry.set_width_chars(7);
        lat_entry.set_placeholder_text(Some("緯度"));
        lat_entry.set_text(&format!("{:.4}", weather_loc.latitude));

        let lon_entry = gtk::Entry::new();
        lon_entry.add_css_class("ringo-we-market-entry");
        lon_entry.set_width_chars(8);
        lon_entry.set_placeholder_text(Some("経度"));
        lon_entry.set_text(&format!("{:.4}", weather_loc.longitude));

        let apply_btn = gtk::Button::with_label("適用");
        apply_btn.add_css_class("ringo-we-action-btn");
        apply_btn.set_has_frame(false);

        let err_lbl = gtk::Label::new(None);
        err_lbl.add_css_class("ringo-muted");
        err_lbl.set_xalign(0.0);
        err_lbl.set_visible(false);

        {
            let ed = self.clone();
            let ce = city_entry.clone();
            let la = lat_entry.clone();
            let lo = lon_entry.clone();
            let el = err_lbl.clone();
            apply_btn.connect_clicked(move |_| {
                let name = ce.text().trim().to_string();
                let lat = la.text().trim().parse::<f64>();
                let lon = lo.text().trim().parse::<f64>();
                if let (false, Ok(lat_v), Ok(lon_v)) = (name.is_empty(), lat, lon) {
                    if lat_v.is_finite()
                        && lon_v.is_finite()
                        && (-90.0..=90.0).contains(&lat_v)
                        && (-180.0..=180.0).contains(&lon_v)
                    {
                        el.set_visible(false);
                        let next = WeatherLocation {
                            name,
                            latitude: lat_v,
                            longitude: lon_v,
                            timezone: "auto".to_string(),
                        }
                        .sanitized();
                        let cur = notchnux_core::config::ConfigStore::new().weather_location();
                        if next != cur {
                            (ed.on_weather_location_changed)(next);
                            ed.rebuild();
                        }
                        return;
                    }
                }
                el.set_text("都市名と有効な座標（緯度 -90〜90 / 経度 -180〜180）を入力してください");
                el.set_visible(true);
            });
        }

        custom_row.append(&city_entry);
        custom_row.append(&lat_entry);
        custom_row.append(&lon_entry);
        custom_row.append(&apply_btn);
        card.append(&custom_row);
        card.append(&err_lbl);
    }

    fn append_calendar_detail(&self, card: &gtk::Box) {
        let sync_state = self.calendar_store.sync_state();
        let status_text = match &sync_state {
            CalendarSyncState::Synced { account_count } => {
                format!("同期済み ({account_count} アカウント)")
            }
            CalendarSyncState::Loading => "同期中…".to_string(),
            CalendarSyncState::GoaUnavailable => "GOA 利用不可".to_string(),
            CalendarSyncState::NoGoogleAccount => "Google アカウント未登録".to_string(),
            CalendarSyncState::CalendarDisabled => "カレンダー無効".to_string(),
            CalendarSyncState::AttentionNeeded => "要再認証".to_string(),
            CalendarSyncState::Error(msg) => format!("エラー: {msg}"),
        };

        let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let hdr = gtk::Label::new(Some("Google カレンダー連携"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        hdr.set_hexpand(true);
        let pill = gtk::Label::new(Some(&status_text));
        pill.add_css_class("ringo-we-status-pill");
        hdr_row.append(&hdr);
        hdr_row.append(&pill);
        card.append(&hdr_row);

        let upcoming = self
            .calendar_store
            .collect_upcoming_events(7, chrono::Local::now());
        let info_lbl = gtk::Label::new(Some(&format!(
            "今後 7 日間の予定: {} 件（ウィジェット内で日付クリックや予定起動も可能です）",
            upcoming.len()
        )));
        info_lbl.add_css_class("ringo-tile-sub");
        info_lbl.set_xalign(0.0);
        info_lbl.set_wrap(true);
        card.append(&info_lbl);

        let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let sync_btn = gtk::Button::with_label("今すぐ同期");
        sync_btn.add_css_class("ringo-we-action-btn");
        sync_btn.set_has_frame(false);
        {
            let ed = self.clone();
            sync_btn.connect_clicked(move |_| {
                ed.calendar_store.force_refresh();
                ed.rebuild();
            });
        }
        let gcal_btn = gtk::Button::with_label("Google カレンダーを開く");
        gcal_btn.add_css_class("ringo-we-action-btn");
        gcal_btn.set_has_frame(false);
        gcal_btn.connect_clicked(|_| {
            crate::calendar_widget::open_google_calendar();
        });
        let acct_btn = gtk::Button::with_label("オンラインアカウント設定");
        acct_btn.add_css_class("ringo-we-action-btn");
        acct_btn.set_has_frame(false);
        acct_btn.connect_clicked(|_| {
            crate::calendar_widget::open_online_accounts_settings();
        });

        act_row.append(&sync_btn);
        act_row.append(&gcal_btn);
        act_row.append(&acct_btn);
        card.append(&act_row);
    }

    fn append_photos_detail(&self, card: &gtk::Box, photos_dir: &Path) {
        let hdr = gtk::Label::new(Some("写真スライドショーのフォルダ"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        card.append(&hdr);

        let raw_dir = load_photos_dir_raw();
        let effective_str = photos_dir.to_string_lossy().to_string();
        let sub = gtk::Label::new(Some(&format!(
            "現在の表示元: {effective_str}（画像を 30 秒ごとに切り替え）"
        )));
        sub.add_css_class("ringo-tile-sub");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        card.append(&sub);

        let input_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let dir_entry = gtk::Entry::new();
        dir_entry.add_css_class("ringo-we-market-entry");
        dir_entry.set_placeholder_text(Some("フォルダの絶対パス（空欄で既定 Pictures）"));
        dir_entry.set_text(if raw_dir.is_empty() {
            &effective_str
        } else {
            &raw_dir
        });
        dir_entry.set_hexpand(true);

        let save_btn = gtk::Button::with_label("保存");
        save_btn.add_css_class("ringo-we-action-btn");
        save_btn.set_has_frame(false);

        let err_lbl = gtk::Label::new(None);
        err_lbl.add_css_class("ringo-muted");
        err_lbl.set_xalign(0.0);
        err_lbl.set_visible(false);

        {
            let ed = self.clone();
            let de = dir_entry.clone();
            let el = err_lbl.clone();
            let commit_dir = Rc::new(move || {
                let txt = de.text().trim().to_string();
                if !txt.is_empty() && !Path::new(&txt).is_dir() {
                    el.set_text("指定されたディレクトリが見つかりません");
                    el.set_visible(true);
                    return;
                }
                el.set_visible(false);
                if save_photos_directory(&txt).is_ok() {
                    (ed.on_widgets_updated)(
                        load_widget_layout(),
                        load_world_zones(),
                        load_stock_symbols(),
                    );
                    ed.rebuild();
                }
            });
            let c1 = Rc::clone(&commit_dir);
            dir_entry.connect_activate(move |_| c1());
            save_btn.connect_clicked(move |_| commit_dir());
        }

        input_row.append(&dir_entry);
        input_row.append(&save_btn);
        card.append(&input_row);
        card.append(&err_lbl);

        let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let choose_btn = gtk::Button::with_label("フォルダを選択…");
        choose_btn.add_css_class("ringo-we-action-btn");
        choose_btn.set_has_frame(false);
        {
            let ed = self.clone();
            let cur_p = photos_dir.to_path_buf();
            choose_btn.connect_clicked(move |_| {
                let fd = gtk::FileDialog::builder()
                    .title("写真フォルダを選択")
                    .modal(true)
                    .build();
                if cur_p.is_dir() {
                    fd.set_initial_folder(Some(&gio::File::for_path(&cur_p)));
                }
                let ed2 = ed.clone();
                fd.select_folder(Some(&ed.window), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(p) = file.path() {
                            let ps = p.to_string_lossy().to_string();
                            if save_photos_directory(&ps).is_ok() {
                                (ed2.on_widgets_updated)(
                                    load_widget_layout(),
                                    load_world_zones(),
                                    load_stock_symbols(),
                                );
                                ed2.rebuild();
                            }
                        }
                    }
                });
            });
        }

        let reset_btn = gtk::Button::with_label("既定の Pictures に戻す");
        reset_btn.add_css_class("ringo-we-action-btn");
        reset_btn.set_has_frame(false);
        {
            let ed = self.clone();
            reset_btn.connect_clicked(move |_| {
                if save_photos_directory("").is_ok() {
                    (ed.on_widgets_updated)(
                        load_widget_layout(),
                        load_world_zones(),
                        load_stock_symbols(),
                    );
                    ed.rebuild();
                }
            });
        }

        act_row.append(&choose_btn);
        act_row.append(&reset_btn);
        card.append(&act_row);
    }

    fn append_reminders_detail(&self, card: &gtk::Box, reminders: &[ReminderEntry]) {
        let open_cnt = reminders.iter().filter(|r| !r.done).count();
        let done_cnt = reminders.iter().filter(|r| r.done).count();

        let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let hdr = gtk::Label::new(Some("リマインダー項目"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        hdr.set_hexpand(true);
        let badge = gtk::Label::new(Some(&format!("未完了 {open_cnt} / 全 {} 件", reminders.len())));
        badge.add_css_class("ringo-we-count-badge");
        let clear_done_btn = gtk::Button::with_label("完了済みを削除");
        clear_done_btn.add_css_class("ringo-we-action-btn");
        clear_done_btn.add_css_class("compact");
        clear_done_btn.set_has_frame(false);
        clear_done_btn.set_sensitive(done_cnt > 0);
        {
            let ed = self.clone();
            clear_done_btn.connect_clicked(move |_| {
                let mut next = load_reminders();
                next.retain(|r| !r.done);
                save_reminders(&next);
                ed.rebuild();
            });
        }
        hdr_row.append(&hdr);
        hdr_row.append(&badge);
        hdr_row.append(&clear_done_btn);
        card.append(&hdr_row);

        let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let add_entry = gtk::Entry::new();
        add_entry.add_css_class("ringo-we-market-entry");
        add_entry.set_placeholder_text(Some("新しいリマインダーを追加…"));
        add_entry.set_hexpand(true);
        let add_btn = gtk::Button::with_label("追加");
        add_btn.add_css_class("ringo-we-action-btn");
        add_btn.set_has_frame(false);
        {
            let ed = self.clone();
            let ae = add_entry.clone();
            let submit = Rc::new(move || {
                let text = ae.text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                let mut next = load_reminders();
                next.push(ReminderEntry { text, done: false });
                ae.set_text("");
                save_reminders(&next);
                ed.rebuild();
            });
            let s1 = Rc::clone(&submit);
            add_entry.connect_activate(move |_| s1());
            add_btn.connect_clicked(move |_| submit());
        }
        add_row.append(&add_entry);
        add_row.append(&add_btn);
        card.append(&add_row);

        let list_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        if reminders.is_empty() {
            let empty_lbl = gtk::Label::new(Some("リマインダーはまだありません"));
            empty_lbl.add_css_class("ringo-tile-sub");
            empty_lbl.set_xalign(0.0);
            list_box.append(&empty_lbl);
        } else {
            for (idx, r) in reminders.iter().enumerate() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.add_css_class("ringo-we-market-selected-row");

                let chk = gtk::CheckButton::new();
                chk.set_active(r.done);
                chk.set_valign(gtk::Align::Center);
                {
                    let ed = self.clone();
                    chk.connect_toggled(move |c| {
                        let mut next = load_reminders();
                        if let Some(entry) = next.get_mut(idx) {
                            entry.done = c.is_active();
                            save_reminders(&next);
                            ed.rebuild();
                        }
                    });
                }

                let text_lbl = gtk::Label::new(Some(&r.text));
                text_lbl.add_css_class("ringo-we-market-sel-name");
                text_lbl.set_xalign(0.0);
                text_lbl.set_hexpand(true);
                text_lbl.set_ellipsize(pango::EllipsizeMode::End);

                let rm_btn = gtk::Button::with_label("×");
                rm_btn.add_css_class("ringo-we-mini-btn");
                rm_btn.add_css_class("destructive");
                rm_btn.set_has_frame(false);
                rm_btn.set_tooltip_text(Some("項目を削除"));
                {
                    let ed = self.clone();
                    rm_btn.connect_clicked(move |_| {
                        let mut next = load_reminders();
                        if idx < next.len() {
                            next.remove(idx);
                            save_reminders(&next);
                            ed.rebuild();
                        }
                    });
                }

                row.append(&chk);
                row.append(&text_lbl);
                row.append(&rm_btn);
                list_box.append(&row);
            }
        }
        card.append(&list_box);
    }

    fn append_clock_detail(&self, card: &gtk::Box, item: &WidgetItem) {
        let hdr = gtk::Label::new(Some("時計の表示と時刻設定"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        card.append(&hdr);

        let now_str = chrono::Local::now()
            .format("%Y年%m月%d日 %H:%M (%Z %:z)")
            .to_string();
        let mode_note = if item.size == "medium" {
            "中サイズではアナログ時計とデジタル時刻・日付を並べて表示します"
        } else {
            "小サイズではアナログ時計の文字盤を大きく表示します"
        };

        let info = gtk::Label::new(Some(&format!("システム時刻: {now_str}\n{mode_note}")));
        info.add_css_class("ringo-tile-sub");
        info.set_xalign(0.0);
        info.set_wrap(true);
        card.append(&info);

        let btn = gtk::Button::with_label("システム設定を開く");
        btn.add_css_class("ringo-we-action-btn");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Start);
        btn.connect_clicked(|_| {
            let _ = spawn_detached_app("ringo-settings", &[]);
        });
        card.append(&btn);
    }

    fn append_battery_detail(&self, card: &gtk::Box) {
        let hdr = gtk::Label::new(Some("バッテリー状態"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        card.append(&hdr);

        let tel = sysinfo_snapshot();
        if tel.batteries.is_empty() {
            let empty_lbl = gtk::Label::new(Some(
                "現在検出されているバッテリーはありません（UPower 情報に自動連動します）",
            ));
            empty_lbl.add_css_class("ringo-tile-sub");
            empty_lbl.set_xalign(0.0);
            empty_lbl.set_wrap(true);
            card.append(&empty_lbl);
        } else {
            let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
            for bat in &tel.batteries {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.add_css_class("ringo-we-market-selected-row");
                let icon = gtk::Image::from_icon_name(&bat.icon_name);
                icon.set_pixel_size(14);
                let name = gtk::Label::new(Some(&bat.name));
                name.add_css_class("ringo-we-market-sel-name");
                name.set_xalign(0.0);
                name.set_hexpand(true);
                name.set_ellipsize(pango::EllipsizeMode::End);
                let status = gtk::Label::new(Some(if bat.charging {
                    "充電中"
                } else {
                    "放電中"
                }));
                status.add_css_class("ringo-we-cat-tag");
                let pct = gtk::Label::new(Some(&format!(
                    "{:.0}%",
                    bat.percentage.clamp(0.0, 100.0)
                )));
                pct.add_css_class("ringo-we-mono-val");
                row.append(&icon);
                row.append(&name);
                row.append(&status);
                row.append(&pct);
                list.append(&row);
            }
            card.append(&list);
        }

        let btn = gtk::Button::with_label("電源設定を開く");
        btn.add_css_class("ringo-we-action-btn");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Start);
        btn.connect_clicked(|_| {
            let _ = spawn_detached_app("ringo-settings", &[]);
        });
        card.append(&btn);
    }

    fn append_ipod_detail(&self, card: &gtk::Box, widget_id: &str) {
        request_refresh_playlists();
        let cfg = load_ipod_config(widget_id);

        let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let hdr = gtk::Label::new(Some("音楽プレイヤーの設定"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        hdr.set_hexpand(true);
        let finish_badge = gtk::Label::new(Some(cfg.finish.label_ja()));
        finish_badge.add_css_class("ringo-we-status-pill");
        hdr_row.append(&hdr);
        hdr_row.append(&finish_badge);
        card.append(&hdr_row);

        let sub = gtk::Label::new(Some(
            "筐体フィニッシュの切替や Music アプリに登録されたプレイリストの即時再生を行えます",
        ));
        sub.add_css_class("ringo-tile-sub");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        card.append(&sub);

        let finish_lbl = gtk::Label::new(Some("外観カラー"));
        finish_lbl.add_css_class("ringo-muted");
        finish_lbl.set_xalign(0.0);
        card.append(&finish_lbl);

        let finish_flow = gtk::FlowBox::new();
        finish_flow.add_css_class("ringo-we-city-flow");
        finish_flow.set_selection_mode(gtk::SelectionMode::None);
        finish_flow.set_homogeneous(true);
        finish_flow.set_min_children_per_line(2);
        finish_flow.set_max_children_per_line(2);
        finish_flow.set_row_spacing(6);
        finish_flow.set_column_spacing(6);
        for finish in IpodFinish::ALL {
            let active = cfg.finish == finish;
            let lbl = if active {
                format!("✓ {}", finish.label_ja())
            } else {
                finish.label_ja().to_string()
            };
            let chip = gtk::Button::with_label(&lbl);
            chip.add_css_class("ringo-we-chip");
            set_active_classes(&chip, active);
            chip.set_has_frame(false);
            let ed = self.clone();
            let wid = widget_id.to_string();
            chip.connect_clicked(move |_| {
                let mut next = load_ipod_config(&wid);
                next.finish = finish;
                save_ipod_config(&wid, &next);
                ed.rebuild();
            });
            let fc = gtk::FlowBoxChild::new();
            fc.set_focusable(false);
            fc.set_child(Some(&chip));
            finish_flow.insert(&fc, -1);
        }
        card.append(&finish_flow);

        let pls = cached_playlists();
        let pl_hdr = gtk::Label::new(Some("プレイリストを再生"));
        pl_hdr.add_css_class("ringo-muted");
        pl_hdr.set_xalign(0.0);
        card.append(&pl_hdr);

        if pls.is_empty() {
            let empty_lbl = gtk::Label::new(Some(
                "Music アプリに保存されたプレイリストはまだ読み込まれていません",
            ));
            empty_lbl.add_css_class("ringo-tile-sub");
            empty_lbl.set_xalign(0.0);
            empty_lbl.set_wrap(true);
            card.append(&empty_lbl);
        } else {
            let pl_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
            for pl in pls.into_iter().take(8) {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.add_css_class("ringo-we-market-selected-row");
                let name_lbl = gtk::Label::new(Some(&pl.name));
                name_lbl.add_css_class("ringo-we-market-sel-name");
                name_lbl.set_xalign(0.0);
                name_lbl.set_hexpand(true);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);

                let sub_txt = if pl.track_count > 0 {
                    format!("{} · {}曲", pl.source_label, pl.track_count)
                } else {
                    pl.source_label.clone()
                };
                let src_lbl = gtk::Label::new(Some(&sub_txt));
                src_lbl.add_css_class("ringo-we-cat-tag");
                src_lbl.set_valign(gtk::Align::Center);

                let play_btn = gtk::Button::with_label("再生");
                play_btn.add_css_class("ringo-we-action-btn");
                play_btn.add_css_class("compact");
                play_btn.set_has_frame(false);
                let prov = pl.provider;
                let pid = pl.id;
                let pname = pl.name;
                play_btn.connect_clicked(move |_| {
                    play_playlist_now(prov.clone(), pid.clone(), pname.clone(), 0, None);
                });

                row.append(&name_lbl);
                row.append(&src_lbl);
                row.append(&play_btn);
                pl_box.append(&row);
            }
            card.append(&pl_box);
        }

        let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let refresh_btn = gtk::Button::with_label("プレイリストを更新");
        refresh_btn.add_css_class("ringo-we-action-btn");
        refresh_btn.set_has_frame(false);
        {
            let ed = self.clone();
            refresh_btn.connect_clicked(move |_| {
                request_refresh_playlists();
                ed.rebuild();
            });
        }
        let open_btn = gtk::Button::with_label("Music アプリを開く");
        open_btn.add_css_class("ringo-we-action-btn");
        open_btn.set_has_frame(false);
        open_btn.connect_clicked(|_| {
            open_music_app();
        });
        act_row.append(&refresh_btn);
        act_row.append(&open_btn);
        card.append(&act_row);
    }

    fn append_screen_time_detail(&self, card: &gtk::Box) {
        let now = chrono::Local::now();
        let today_key =
            ringo_common::screen_time::date_key_from_ymd(now.year(), now.month(), now.day());
        let store = crate::screen_time::snapshot();
        let ranked = store.ranked_apps_for_dates(&[today_key]);
        let total_secs: u64 = ranked.iter().map(|a| a.seconds).sum();

        let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let hdr = gtk::Label::new(Some("スクリーンタイムの設定"));
        hdr.add_css_class("ringo-we-card-title");
        hdr.set_xalign(0.0);
        hdr.set_hexpand(true);
        let total_pill = gtk::Label::new(Some(&format!(
            "本日 {}",
            ringo_common::screen_time::format_duration_ja(total_secs)
        )));
        total_pill.add_css_class("ringo-we-status-pill");
        hdr_row.append(&hdr);
        hdr_row.append(&total_pill);
        card.append(&hdr_row);

        let sub = gtk::Label::new(Some(
            "フォーカス中のウィンドウ単位で 1 秒精度のアプリ別使用時間を計測します",
        ));
        sub.add_css_class("ringo-tile-sub");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        card.append(&sub);

        if ranked.is_empty() {
            let empty_lbl = gtk::Label::new(Some("本日の計測データはまだありません"));
            empty_lbl.add_css_class("ringo-tile-sub");
            empty_lbl.set_xalign(0.0);
            card.append(&empty_lbl);
        } else {
            let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
            for (idx, app_entry) in ranked.iter().take(5).enumerate() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.add_css_class("ringo-we-market-selected-row");

                let num_lbl = gtk::Label::new(Some(&format!("{}.", idx + 1)));
                num_lbl.add_css_class("ringo-we-mono-val");
                num_lbl.set_width_chars(2);
                num_lbl.set_xalign(1.0);

                let name_lbl = gtk::Label::new(Some(&app_entry.display_name));
                name_lbl.add_css_class("ringo-we-market-sel-name");
                name_lbl.set_xalign(0.0);
                name_lbl.set_hexpand(true);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);

                let dur_lbl = gtk::Label::new(Some(&ringo_common::screen_time::format_duration_ja(
                    app_entry.seconds,
                )));
                dur_lbl.add_css_class("ringo-we-mono-val");

                row.append(&num_lbl);
                row.append(&name_lbl);
                row.append(&dur_lbl);
                list.append(&row);
            }
            card.append(&list);
        }

        let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let settings_btn = gtk::Button::with_label("システム設定で詳細を開く…");
        settings_btn.add_css_class("ringo-we-action-btn");
        settings_btn.set_has_frame(false);
        settings_btn.connect_clicked(|_| {
            crate::screen_time_widget::open_screen_time_settings();
        });

        let reset_today_btn = gtk::Button::with_label("今日のデータをリセット");
        reset_today_btn.add_css_class("ringo-we-action-btn");
        reset_today_btn.set_has_frame(false);
        {
            let ed = self.clone();
            reset_today_btn.connect_clicked(move |_| {
                crate::screen_time::reset_today();
                ed.rebuild();
            });
        }

        let reset_all_btn = gtk::Button::with_label("すべての履歴をリセット");
        reset_all_btn.add_css_class("ringo-we-danger-btn");
        reset_all_btn.set_has_frame(false);
        {
            let ed = self.clone();
            reset_all_btn.connect_clicked(move |_| {
                crate::screen_time::reset_all();
                ed.rebuild();
            });
        }

        act_row.append(&settings_btn);
        act_row.append(&reset_today_btn);
        act_row.append(&reset_all_btn);
        card.append(&act_row);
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

    #[test]
    fn widget_catalog_summaries_and_preview_specs_cover_all_13_kinds() {
        assert_eq!(WIDGET_CATALOG.len(), 13);
        assert_eq!(WORLD_CITY_PRESETS.len(), 9);
        let reminders = vec![
            ReminderEntry {
                text: "買うもの".into(),
                done: false,
            },
            ReminderEntry {
                text: "提出".into(),
                done: true,
            },
        ];
        let photos_dir = Path::new("/home/takeshi/Pictures");
        let zones = vec!["Asia/Tokyo".to_string(), "Asia/Seoul".to_string()];
        let stocks = vec!["^N225".to_string(), "USDJPY=X".to_string()];
        let agents = vec!["codex".to_string(), "claude-code".to_string()];

        for entry in WIDGET_CATALOG {
            assert!(
                !entry.title.to_ascii_lowercase().contains("ipod")
                    && !entry.desc.to_ascii_lowercase().contains("ipod"),
                "catalog entry {} must not expose iPod wording: {} / {}",
                entry.kind,
                entry.title,
                entry.desc
            );
            if entry.kind == "ipod" {
                assert_eq!(entry.title, "音楽プレイヤー");
            }
            let gal_spec = WidgetPreviewSpec::for_gallery_with_context(
                entry.kind,
                &zones,
                &stocks,
                &agents,
                "東京",
                &reminders,
                photos_dir,
            );
            assert_eq!(gal_spec.kind, entry.kind);
            assert!(gal_spec.is_gallery);

            let item = WidgetItem {
                id: format!("{}-1", entry.kind),
                kind: entry.kind.to_string(),
                size: "medium".to_string(),
                monitor: 0,
                x: 16.0,
                y: 16.0,
                width: None,
                height: None,
            };
            let summary = widget_placed_summary_ja(
                &item,
                &zones,
                &stocks,
                &agents,
                "東京",
                &reminders,
                photos_dir,
                LauncherArrangeMode::FrequentlyUsed,
                MemoryGraphColorMode::Source,
                IpodFinish::Silver,
            );
            assert!(
                !summary.is_empty(),
                "empty placed summary for {}",
                entry.kind
            );

            let item_spec = build_preview_spec_for_item(
                &item,
                &zones,
                &stocks,
                &agents,
                "東京",
                &reminders,
                photos_dir,
            );
            assert_eq!(item_spec.kind, entry.kind);
            assert_eq!(item_spec.size, "medium");
            assert!(!item_spec.is_gallery);
        }
    }
}
