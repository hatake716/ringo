//! Floating macOS Liquid Glass desktop panels & dialogs (`Layer::Overlay`):
//! - `ViewOptionsPanel`: 「デスクトップ」表示オプション (live icon size, grid spacing,
//!   text size, label position, item info, previews, stacks, sort order, special icons).
//! - `WidgetEditorOverlay`: 「ウィジェットを編集…」 gallery + active widget manager
//!   (add/remove/resize/reposition widgets, persist to dconf, live-refresh `WidgetsWindow`).
//! - `RenameDialog`: inline macOS Liquid Glass file/folder rename modal.
//! - `GetInfoDialog`: fallback macOS Get Info inspector if `files-rs --properties` is unavailable.

use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use crate::desktop::state::{
    find_free_widget_slot, format_bytes_ja, format_timestamp_ja, rename_item, save_widget_layout,
    save_world_zones, split_name_ext, summarize_directory, DesktopViewSettings, LabelPosition,
    SortMode, StackGroupBy, StartCorner,
};
use crate::glass::{make_dynamic_glass_backdrop, GlassBackdropCache};
use crate::panel::PANEL_HEIGHT;
use crate::widgets::{
    load_widget_layout, load_world_zones, move_widget_freely, resize_widget_in_layout,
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

/// Interactive macOS **ウィジェットを編集** Gallery & Layout Editor (`Layer::Overlay`).
#[derive(Clone)]
pub struct WidgetEditorOverlay {
    window: gtk::ApplicationWindow,
    content_slot: gtk::Box,
    backdrop: gtk::DrawingArea,
    mon_dims: Rc<Cell<(f64, f64)>>,
    bottom_inset: Rc<Cell<f64>>,
    active_monitor_idx: Rc<Cell<usize>>,
    dock_fixed: Rc<Cell<bool>>,
    auto_align: Rc<Cell<bool>>,
    on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>)>,
    on_align_now: Rc<dyn Fn(usize)>,
    on_toggle_auto_align: Rc<dyn Fn(bool)>,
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
        desc: "東京の現在の気温と天気コンディション",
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
        glass_cache: GlassBackdropCache,
        on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>)>,
        auto_align: Rc<Cell<bool>>,
        on_align_now: Rc<dyn Fn(usize)>,
        on_toggle_auto_align: Rc<dyn Fn(bool)>,
    ) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-widget-editor"));
        window.set_anchor(Edge::Bottom, true);
        window.set_exclusive_zone(-1);
        // Outer `.ringo-cc-outer` bottom shadow padding is 18px -> 72 + 18 = 90px visible bottom clearance above fixed Dock.
        window.set_margin(Edge::Bottom, 72);
        window.set_keyboard_mode(KeyboardMode::Exclusive);

        let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let bottom_inset = Rc::new(Cell::new(90.0_f64));
        let dims_bg = Rc::clone(&mon_dims);
        let inset_bg = Rc::clone(&bottom_inset);
        let backdrop = make_dynamic_glass_backdrop(glass_cache, 24.0, move |w, h| {
            let (mw, mh) = dims_bg.get();
            let sx = ((mw - w) * 0.5).max(0.0);
            let sy = (mh - h - inset_bg.get()).max(0.0);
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
            bottom_inset,
            active_monitor_idx: Rc::new(Cell::new(0)),
            dock_fixed: Rc::new(Cell::new(true)),
            auto_align,
            on_widgets_updated,
            on_align_now,
            on_toggle_auto_align,
        }
    }

    pub fn refresh_if_visible(&self) {
        if self.window.is_visible() {
            self.rebuild();
            self.backdrop.queue_draw();
        }
    }

    pub fn open(&self, monitor: &gdk::Monitor, monitor_idx: usize, mon_w: f64, mon_h: f64, dock_fixed: bool) {
        self.window.set_monitor(Some(monitor));
        self.mon_dims.set((mon_w.max(1.0), mon_h.max(1.0)));
        // Visible bottom clearance: 90px above fixed Dock (78px reserve + 12px gap) or 24px when auto-hiding.
        let visible_bottom = if dock_fixed { 90 } else { 24 };
        self.window.set_margin(Edge::Bottom, visible_bottom - 18);
        self.bottom_inset.set(visible_bottom as f64);
        self.active_monitor_idx.set(monitor_idx);
        self.dock_fixed.set(dock_fixed);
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

    fn commit_layout(&self, layout: Vec<WidgetItem>, zones: Vec<String>) {
        let _ = save_widget_layout(&layout);
        let _ = save_world_zones(&zones);
        (self.on_widgets_updated)(layout, zones);
        self.rebuild();
    }

    fn rebuild(&self) {
        while let Some(c) = self.content_slot.first_child() {
            self.content_slot.remove(&c);
        }

        let layout = load_widget_layout();
        let zones = load_world_zones();
        let mon_idx = self.active_monitor_idx.get();
        let on_mon: Vec<WidgetItem> = layout
            .iter()
            .filter(|w| w.monitor == mon_idx)
            .cloned()
            .collect();

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.add_css_class("ringo-desktop-panel");
        root.set_size_request(780, 420);

        // Header bar.
        let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let title = gtk::Label::new(Some(&format!(
            "ウィジェットを編集 (ディスプレイ {})",
            mon_idx + 1
        )));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        title.set_hexpand(true);

        let align_btn = gtk::Button::with_label("自動整列");
        align_btn.add_css_class("ringo-nc-clear-btn");
        align_btn.set_has_frame(false);
        align_btn.set_sensitive(!on_mon.is_empty());
        {
            let on_al = self.on_align_now.clone();
            align_btn.connect_clicked(move |_| on_al(mon_idx));
        }

        let done_btn = gtk::Button::with_label("完了");
        done_btn.add_css_class("ringo-accent-btn");
        done_btn.set_has_frame(false);
        let win_d = self.window.clone();
        done_btn.connect_clicked(move |_| win_d.set_visible(false));
        hdr.append(&title);
        hdr.append(&align_btn);
        hdr.append(&done_btn);
        root.append(&hdr);

        root.append(&make_sep());

        let columns = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        columns.set_vexpand(true);

        // --- Left column: Currently placed widgets on this monitor ---
        let left_col = gtk::Box::new(gtk::Orientation::Vertical, 8);
        left_col.set_size_request(300, -1);
        let left_hdr = gtk::Label::new(Some("配置中のウィジェット"));
        left_hdr.add_css_class("ringo-cc-section-title");
        left_hdr.set_xalign(0.0);
        left_col.append(&left_hdr);

        let auto_align_row = make_switch_row("グリッドに自動整列", self.auto_align.get(), {
            let on_tog = self.on_toggle_auto_align.clone();
            move |active| {
                let on_tog_idle = on_tog.clone();
                glib::idle_add_local_once(move || on_tog_idle(active));
            }
        });
        left_col.append(&auto_align_row);

        let drag_hint = gtk::Label::new(Some(
            "デスクトップ上で直接ドラッグ＆ドロップして自由に移動できます（Shift でグリッド吸着）",
        ));
        drag_hint.add_css_class("ringo-tile-sub");
        drag_hint.set_wrap(true);
        drag_hint.set_xalign(0.0);
        left_col.append(&drag_hint);

        let placed_scroll = gtk::ScrolledWindow::new();
        placed_scroll.set_vexpand(true);
        placed_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        let placed_list = gtk::Box::new(gtk::Orientation::Vertical, 6);

        if on_mon.is_empty() {
            let empty = gtk::Label::new(Some("このディスプレイにはウィジェットがありません"));
            empty.add_css_class("ringo-muted");
            empty.set_wrap(true);
            empty.set_xalign(0.0);
            placed_list.append(&empty);
        } else {
            for item in on_mon {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.add_css_class("ringo-tile");

                let meta = WIDGET_CATALOG
                    .iter()
                    .find(|c| c.kind == item.kind)
                    .map(|c| c.title)
                    .unwrap_or(&item.kind);
                let size_ja = if item.size == "medium" { "中" } else { "小" };
                let lbl = gtk::Label::new(Some(&format!("{meta} ({size_ja})")));
                lbl.add_css_class("ringo-tile-title");
                lbl.set_xalign(0.0);
                lbl.set_hexpand(true);
                row.append(&lbl);

                // Size toggle Small <-> Medium.
                let sz_btn = gtk::Button::with_label(if item.size == "medium" { "小へ" } else { "中へ" });
                sz_btn.add_css_class("ringo-nc-clear-btn");
                sz_btn.set_has_frame(false);
                {
                    let ed = self.clone();
                    let wid = item.id.clone();
                    sz_btn.connect_clicked(move |_| {
                        let mut next = load_widget_layout();
                        let zn = load_world_zones();
                        let Some(cur) = next.iter().find(|w| w.id == wid) else {
                            return;
                        };
                        let new_size = if cur.size == "medium" {
                            "small"
                        } else {
                            "medium"
                        };
                        let (cur_mw, cur_mh) = ed.mon_dims.get();
                        let cur_dock = ed.dock_fixed.get();
                        if resize_widget_in_layout(
                            &mut next,
                            &wid,
                            new_size,
                            ed.auto_align.get(),
                            cur_mw,
                            cur_mh,
                            cur_dock,
                        ) {
                            ed.commit_layout(next, zn);
                        }
                    });
                }
                row.append(&sz_btn);

                // Move up / down / left / right (grid step when auto-aligned, 32px step when free).
                for (sym, dir_x, dir_y) in [
                    ("←", -1.0_f64, 0.0),
                    ("→", 1.0, 0.0),
                    ("↑", 0.0, -1.0),
                    ("↓", 0.0, 1.0),
                ] {
                    let mv = gtk::Button::with_label(sym);
                    mv.add_css_class("ringo-desktop-nudge-btn");
                    mv.set_has_frame(false);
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
                        let area = WidgetWorkArea::compute(cur_mw, cur_mh, cur_dock);
                        let (px, py, _, _) = area.normalized_to_pixel(&cur.size, cur.x, cur.y);
                        let auto_align = ed.auto_align.get();
                        let step = if auto_align { CELL_STRIDE } else { 32.0 };
                        let target_px = px + dir_x * step;
                        let target_py = py + dir_y * step;
                        let changed = if auto_align {
                            snap_widget_drop(
                                &mut next,
                                cur.monitor,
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
                                cur.monitor,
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
                    row.append(&mv);
                }

                // Remove button.
                let rm_btn = gtk::Button::with_label("−");
                rm_btn.add_css_class("ringo-desktop-remove-btn");
                rm_btn.set_has_frame(false);
                rm_btn.set_tooltip_text(Some("ウィジェットを削除"));
                {
                    let ed = self.clone();
                    let wid = item.id.clone();
                    rm_btn.connect_clicked(move |_| {
                        let mut next = load_widget_layout();
                        let zn = load_world_zones();
                        next.retain(|w| w.id != wid);
                        ed.commit_layout(next, zn);
                    });
                }
                row.append(&rm_btn);
                placed_list.append(&row);
            }
        }
        placed_scroll.set_child(Some(&placed_list));
        left_col.append(&placed_scroll);

        // World clock cities quick selector.
        let wc_hdr = gtk::Label::new(Some("世界時計の都市 (最大3件)"));
        wc_hdr.add_css_class("ringo-cc-section-title");
        wc_hdr.set_xalign(0.0);
        left_col.append(&wc_hdr);

        let wc_wrap = gtk::FlowBox::new();
        wc_wrap.set_selection_mode(gtk::SelectionMode::None);
        wc_wrap.set_max_children_per_line(3);
        wc_wrap.set_row_spacing(4);
        wc_wrap.set_column_spacing(4);
        for &(tz, city) in WORLD_CITY_PRESETS {
            let active = zones.iter().any(|z| z == tz);
            let chip_lbl = if active {
                format!("✓ {city}")
            } else {
                city.to_string()
            };
            let chip = gtk::Button::with_label(&chip_lbl);
            chip.add_css_class("ringo-nc-clear-btn");
            if active {
                chip.add_css_class("ringo-chip-active");
            }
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
            wc_wrap.insert(&chip, -1);
        }
        left_col.append(&wc_wrap);
        columns.append(&left_col);

        let vsep = gtk::Separator::new(gtk::Orientation::Vertical);
        vsep.add_css_class("ringo-dock-sep");
        columns.append(&vsep);

        // --- Right column: Widget Gallery (add Small or Medium) ---
        let right_col = gtk::Box::new(gtk::Orientation::Vertical, 8);
        right_col.set_hexpand(true);
        let right_hdr = gtk::Label::new(Some("ギャラリーから追加"));
        right_hdr.add_css_class("ringo-cc-section-title");
        right_hdr.set_xalign(0.0);
        right_col.append(&right_hdr);

        let gal_scroll = gtk::ScrolledWindow::new();
        gal_scroll.set_vexpand(true);
        gal_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        let grid = gtk::Grid::new();
        grid.set_row_spacing(8);
        grid.set_column_spacing(8);
        grid.set_column_homogeneous(true);

        for (idx, entry) in WIDGET_CATALOG.iter().enumerate() {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
            card.add_css_class("ringo-tile");

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let img = gtk::Image::from_icon_name(entry.icon);
            img.set_pixel_size(20);
            let ttl = gtk::Label::new(Some(entry.title));
            ttl.add_css_class("ringo-tile-title");
            ttl.set_xalign(0.0);
            ttl.set_hexpand(true);
            top.append(&img);
            top.append(&ttl);

            let desc = gtk::Label::new(Some(entry.desc));
            desc.add_css_class("ringo-tile-sub");
            desc.set_xalign(0.0);
            desc.set_wrap(true);

            let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            for (size_id, size_lbl) in [("small", "小 ＋"), ("medium", "中 ＋")] {
                let add_btn = gtk::Button::with_label(size_lbl);
                add_btn.add_css_class("ringo-nc-clear-btn");
                add_btn.set_has_frame(false);
                let ed = self.clone();
                let kind = entry.kind.to_string();
                let size_s = size_id.to_string();
                add_btn.connect_clicked(move |_| {
                    let mut next = load_widget_layout();
                    let zn = load_world_zones();
                    let cur_mon = ed.active_monitor_idx.get();
                    let (cur_mw, cur_mh) = ed.mon_dims.get();
                    let cur_dock = ed.dock_fixed.get();
                    let (nx, ny) =
                        find_free_widget_slot(&next, cur_mon, &size_s, cur_mw, cur_mh, cur_dock);
                    let id = format!("{}-{}-{}", kind, cur_mon, glib::monotonic_time());
                    next.push(WidgetItem {
                        id,
                        kind: kind.clone(),
                        size: size_s.clone(),
                        monitor: cur_mon,
                        x: nx,
                        y: ny,
                    });
                    ed.commit_layout(next, zn);
                });
                btns.append(&add_btn);
            }

            card.append(&top);
            card.append(&desc);
            card.append(&btns);
            grid.attach(&card, (idx % 2) as i32, (idx / 2) as i32, 1, 1);
        }
        gal_scroll.set_child(Some(&grid));
        right_col.append(&gal_scroll);
        columns.append(&right_col);

        root.append(&columns);
        self.content_slot.append(&root);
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
