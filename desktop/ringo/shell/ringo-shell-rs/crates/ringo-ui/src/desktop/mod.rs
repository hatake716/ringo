//! Desktop Icons Surface + macOS Context Menus (Desktop, File/Folder, Stack, Widget)
//! + Floating View Options & Widget Editor for `ringo-shell-ui`.

pub mod dialogs;
pub mod menu;
pub mod state;
pub mod widget_preview;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use notchnux_core::calendar::CalendarStore;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::app_launcher_widget::{
    auto_arrange_now, collect_match_hints, compute_responsive_layout, delete_launcher_config,
    launch_desktop_app_from_rect, list_launcher_apps, load_launcher_config, load_usage_scores,
    save_launcher_config, sort_apps_once, LauncherAppScope, LauncherArrangeMode,
};
use crate::desktop::dialogs::{
    EditorMonitorInfo, GetInfoDialog, RenameDialog, ViewOptionsPanel, WidgetEditorOverlay,
};
use crate::desktop::menu::{ContextMenuOverlay, MenuEntry};
use crate::desktop::state::{
    apply_desktop_icon_drop, assign_dropped_file_positions, build_display_nodes, compress_paths,
    create_new_folder, create_unique_file, duplicate_item, extract_archive,
    format_gnome_copied_files, format_uri_list, is_archive_path, layout_nodes,
    migrate_custom_position_on_rename, parse_clipboard_file_uris, paste_paths,
    resolve_desktop_dir, save_stock_symbols, save_widget_auto_align, save_widget_layout,
    save_widget_style, scan_desktop_items, send_desktop_notification, sort_items, trash_paths,
    DesktopDisplayNode, DesktopGridMetrics, DesktopItem, DesktopViewSettings, LabelPosition,
    PlacedNode, SortMode, SpecialItemKind, StackGroupBy,
};
use crate::glass::GlassBackdropCache;
use crate::ipc_client::IpcClient;
use crate::pixel_widgets::WidgetRenderStyle;
use crate::memory_graph_widget::{
    delete_memory_graph_config, load_memory_graph_config, open_memory_manager_graph,
    request_camera_reset, request_refresh_now as request_mgraph_refresh_now,
    save_memory_graph_config, MemoryGraphColorMode,
};
use crate::ipod_music_widget::{
    cached_playlists, delete_ipod_config, load_ipod_config, open_music_app, play_playlist_now,
    request_refresh_playlists, save_ipod_config, IpodFinish,
};
use crate::widgets::{
    auto_arrange_monitor_widgets, compute_widget_geometry, load_stock_symbols,
    load_widget_auto_align, load_widget_layout, load_widget_style, load_world_zones,
    move_widget_freely, resize_widget_custom_in_layout, resize_widget_in_layout,
    resize_widget_rect_in_layout, snap_all_monitor_widgets_to_grid, snap_widget_drop, WidgetItem,
    WidgetWorkArea,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipboardPasteKind {
    Empty,
    Files,
    Image,
    Text,
}

#[derive(Clone, Copy)]
struct RubberBand {
    init_x: f64,
    init_y: f64,
    cur_x: f64,
    cur_y: f64,
}

struct ActiveIconDrag {
    item_id: String,
    orig_x: f64,
    orig_y: f64,
    widget: gtk::Widget,
    active: bool,
}

type RubberbandPainter = Box<dyn Fn() -> Option<(f64, f64, f64, f64, [f64; 3])>>;

mod rubberband_imp {
    use super::*;

    #[derive(Default)]
    pub struct GpuRubberbandOverlayPriv {
        pub(super) painter: RefCell<Option<RubberbandPainter>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuRubberbandOverlayPriv {
        const NAME: &'static str = "RingoGpuRubberbandOverlay";
        type Type = super::GpuRubberbandOverlay;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuRubberbandOverlayPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl WidgetImpl for GpuRubberbandOverlayPriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            self.snapshot_for_dims(snapshot, obj.width(), obj.height());
        }
    }

    impl GpuRubberbandOverlayPriv {
        pub(super) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
            if wi <= 0 || hi <= 0 {
                return;
            }
            let Ok(guard) = self.painter.try_borrow() else {
                return;
            };
            let Some(ref f) = *guard else {
                return;
            };
            let Some((x, y, w, h, [r, g, b])) = f() else {
                return;
            };
            if w <= 2.0 || h <= 2.0 {
                return;
            }
            let rect = gtk::graphene::Rect::new(
                (x + 0.5) as f32,
                (y + 0.5) as f32,
                w as f32,
                h as f32,
            );
            let rr = gtk::gsk::RoundedRect::from_rect(rect, 4.0);
            let fill = gdk::RGBA::new(r as f32, g as f32, b as f32, 0.22);
            let border = gdk::RGBA::new(r as f32, g as f32, b as f32, 0.85);
            snapshot.push_rounded_clip(&rr);
            snapshot.append_color(&fill, &rect);
            snapshot.pop();
            snapshot.append_border(&rr, &[1.0; 4], &[border; 4]);
        }
    }
}

glib::wrapper! {
    pub struct GpuRubberbandOverlay(ObjectSubclass<rubberband_imp::GpuRubberbandOverlayPriv>)
        @extends gtk::Widget;
}

impl Default for GpuRubberbandOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuRubberbandOverlay {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_painter<F>(&self, painter: F)
    where
        F: Fn() -> Option<(f64, f64, f64, f64, [f64; 3])> + 'static,
    {
        *self.imp().painter.borrow_mut() = Some(Box::new(painter));
    }

    pub(crate) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
        self.imp().snapshot_for_dims(snapshot, wi, hi);
    }
}

struct MonitorHost {
    monitor: gdk::Monitor,
    monitor_index: usize,
    is_primary: bool,
    _window: gtk::ApplicationWindow,
    canvas: gtk::Fixed,
    rubberband_area: GpuRubberbandOverlay,
    mon_w: Cell<f64>,
    mon_h: Cell<f64>,
    dock_fixed: Cell<bool>,
    widget_rects: RefCell<Vec<(f64, f64, f64, f64)>>,
    widget_meta: RefCell<Vec<(String, String, f64, f64, f64, f64)>>,
    icon_widgets: RefCell<Vec<gtk::Widget>>,
    widget_by_id: RefCell<HashMap<String, gtk::Widget>>,
    placed_nodes: RefCell<Vec<PlacedNode>>,
    rubberband: RefCell<Option<RubberBand>>,
    icon_drag: RefCell<Option<ActiveIconDrag>>,
}

/// Shared desktop controller wired into all `WidgetsWindow` surfaces.
#[derive(Clone)]
pub struct DesktopManager {
    inner: Rc<DesktopManagerInner>,
}

struct DesktopManagerInner {
    desktop_dir: Option<PathBuf>,
    settings: Rc<RefCell<DesktopViewSettings>>,
    hosts: RefCell<HashMap<String, Rc<MonitorHost>>>,
    selected_ids: RefCell<HashSet<String>>,
    expanded_stacks: RefCell<HashSet<String>>,
    items_cache: RefCell<Vec<DesktopItem>>,
    thumb_cache: RefCell<ringo_ipc::BoundedLruCache<(PathBuf, i64, i32), gdk::Texture>>,
    menu_overlay: ContextMenuOverlay,
    view_options: ViewOptionsPanel,
    widget_editor: WidgetEditorOverlay,
    rename_dialog: RenameDialog,
    get_info_dialog: GetInfoDialog,
    on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>, Vec<String>)>,
    widget_auto_align: Rc<Cell<bool>>,
    widget_style: Rc<RefCell<String>>,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    on_widget_style_changed: RefCell<Option<Rc<dyn Fn(String)>>>,
    on_weather_location_changed: Rc<RefCell<Option<Rc<dyn Fn(ringo_common::weather::WeatherLocation)>>>>,
    ipc: RefCell<IpcClient>,
    running_windows: RefCell<Vec<ringo_ipc::WindowSnapshot>>,
    reload_queued: Cell<bool>,
    accent_rgb: Cell<[f64; 3]>,
    calendar_store: CalendarStore,
    _dir_monitor: RefCell<Option<gio::FileMonitor>>,
}

impl DesktopManager {
    pub fn new(
        app: &gtk::Application,
        glass_cache: GlassBackdropCache,
        calendar_store: CalendarStore,
        on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>, Vec<String>)>,
    ) -> Self {
        let desktop_dir = match resolve_desktop_dir() {
            Ok(p) => Some(p),
            Err(err) => {
                tracing::warn!("desktop directory unavailable: {err}");
                None
            }
        };
        let settings = Rc::new(RefCell::new(DesktopViewSettings::load()));
        let menu_overlay = ContextMenuOverlay::new(app, glass_cache.clone());
        let widget_auto_align = Rc::new(Cell::new(load_widget_auto_align()));
        let widget_style = Rc::new(RefCell::new(load_widget_style()));
        let mut init_render_style = WidgetRenderStyle::default();
        init_render_style.pixel_art = ringo_common::widget_style::is_pixel_art(&widget_style.borrow());
        let render_style = Rc::new(Cell::new(init_render_style));
        let align_now_slot: Rc<RefCell<Option<Rc<dyn Fn(usize)>>>> = Rc::new(RefCell::new(None));
        let align_now_cb = align_now_slot.clone();
        let toggle_auto_slot: Rc<RefCell<Option<Rc<dyn Fn(bool)>>>> = Rc::new(RefCell::new(None));
        let toggle_auto_cb = toggle_auto_slot.clone();
        let change_style_slot: Rc<RefCell<Option<Rc<dyn Fn(String)>>>> =
            Rc::new(RefCell::new(None));
        let change_style_cb = change_style_slot.clone();
        let weather_loc_slot: Rc<RefCell<Option<Rc<dyn Fn(ringo_common::weather::WeatherLocation)>>>> =
            Rc::new(RefCell::new(None));
        let weather_loc_cb = weather_loc_slot.clone();
        let widget_editor = WidgetEditorOverlay::new(
            app,
            on_widgets_updated.clone(),
            widget_auto_align.clone(),
            widget_style.clone(),
            render_style.clone(),
            glass_cache.clone(),
            calendar_store.clone(),
            Rc::new(move |mon_idx| {
                let cb = align_now_cb.borrow().clone();
                if let Some(cb) = cb {
                    cb(mon_idx);
                }
            }),
            Rc::new(move |enabled| {
                let cb = toggle_auto_cb.borrow().clone();
                if let Some(cb) = cb {
                    cb(enabled);
                }
            }),
            Rc::new(move |style| {
                let cb = change_style_cb.borrow().clone();
                if let Some(cb) = cb {
                    cb(style);
                }
            }),
            Rc::new(move |loc| {
                let cb = weather_loc_cb.borrow().clone();
                if let Some(cb) = cb {
                    cb(loc);
                }
            }),
        );
        let rename_dialog = RenameDialog::new(app);
        let get_info_dialog = GetInfoDialog::new(app);

        let refresh_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
        let refresh_slot_vo = refresh_slot.clone();
        let view_options = ViewOptionsPanel::new(
            app,
            glass_cache,
            settings.clone(),
            Rc::new(move || {
                let cb = refresh_slot_vo.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            }),
        );

        let inner = Rc::new(DesktopManagerInner {
            desktop_dir,
            settings,
            hosts: RefCell::new(HashMap::new()),
            selected_ids: RefCell::new(HashSet::new()),
            expanded_stacks: RefCell::new(HashSet::new()),
            items_cache: RefCell::new(Vec::new()),
            thumb_cache: RefCell::new(ringo_ipc::BoundedLruCache::new(64, 8 * 1024 * 1024)),
            menu_overlay,
            view_options,
            widget_editor,
            rename_dialog,
            get_info_dialog,
            on_widgets_updated,
            widget_auto_align,
            widget_style,
            render_style,
            on_widget_style_changed: RefCell::new(None),
            on_weather_location_changed: weather_loc_slot,
            ipc: RefCell::new(IpcClient::noop()),
            running_windows: RefCell::new(Vec::new()),
            reload_queued: Cell::new(false),
            accent_rgb: Cell::new([0.12, 0.52, 0.98]),
            calendar_store,
            _dir_monitor: RefCell::new(None),
        });

        let mgr = Self { inner };
        {
            let m = mgr.clone();
            *refresh_slot.borrow_mut() = Some(Rc::new(move || {
                m.reload_and_render();
            }));
        }
        {
            let m = mgr.clone();
            *align_now_slot.borrow_mut() = Some(Rc::new(move |mon_idx| {
                m.align_widgets_on_monitor_index(mon_idx);
            }));
        }
        {
            let m = mgr.clone();
            *toggle_auto_slot.borrow_mut() = Some(Rc::new(move |enabled| {
                m.set_widget_auto_align(enabled);
            }));
        }
        {
            let m = mgr.clone();
            *change_style_slot.borrow_mut() = Some(Rc::new(move |style| {
                m.set_widget_style(&style);
            }));
        }
        mgr.start_file_monitor();
        mgr.reload_items_only();
        mgr
    }

    fn start_file_monitor(&self) {
        let Some(ref dir) = self.inner.desktop_dir else {
            return;
        };
        let gfile = gio::File::for_path(dir);
        if let Ok(mon) =
            gfile.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        {
            mon.set_rate_limit(250);
            let me = self.clone();
            mon.connect_changed(move |_, _, _, event| {
                if matches!(
                    event,
                    gio::FileMonitorEvent::Created
                        | gio::FileMonitorEvent::Deleted
                        | gio::FileMonitorEvent::MovedIn
                        | gio::FileMonitorEvent::MovedOut
                        | gio::FileMonitorEvent::Renamed
                        | gio::FileMonitorEvent::ChangesDoneHint
                ) {
                    me.queue_reload();
                }
            });
            *self.inner._dir_monitor.borrow_mut() = Some(mon);
        }
    }

    pub fn queue_reload(&self) {
        if self.inner.reload_queued.replace(true) {
            return;
        }
        let me = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(90), move || {
            me.inner.reload_queued.set(false);
            me.reload_and_render();
        });
    }

    fn reload_items_only(&self) {
        let Some(ref dir) = self.inner.desktop_dir else {
            return;
        };
        let st = self.inner.settings.borrow().clone();
        let items = scan_desktop_items(dir, &st);
        // Prune stale selection IDs.
        let valid_ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
        self.inner
            .selected_ids
            .borrow_mut()
            .retain(|id| valid_ids.contains(id));
        *self.inner.items_cache.borrow_mut() = items;
    }

    fn render_icons_on_all_hosts(&self) {
        let hosts: Vec<Rc<MonitorHost>> = self.inner.hosts.borrow().values().cloned().collect();
        for host in hosts {
            self.render_icons_on_host(&host);
        }
    }

    pub fn reload_and_render(&self) {
        self.reload_items_only();
        self.render_icons_on_all_hosts();
    }

    pub fn host_icon_ids_for_test(&self, monitor_name: &str) -> Option<Vec<String>> {
        let host = self.inner.hosts.borrow().get(monitor_name)?.clone();
        let ids = host
            .placed_nodes
            .borrow()
            .iter()
            .map(|p| p.node.id().to_string())
            .collect();
        Some(ids)
    }

    pub fn refresh_backdrop(&self) {
        self.inner.view_options.refresh_backdrop();
        self.inner.widget_editor.refresh_backdrop();
    }

    pub fn set_widget_editor_focus_handler(&self, cb: Rc<dyn Fn()>) {
        self.inner.widget_editor.set_focus_existing_handler(cb);
    }

    pub fn set_ipc(&self, ipc: IpcClient) {
        *self.inner.ipc.borrow_mut() = ipc;
    }

    fn collect_editor_monitors(&self) -> Vec<EditorMonitorInfo> {
        let mut mons: Vec<EditorMonitorInfo> = self
            .inner
            .hosts
            .borrow()
            .values()
            .map(|h| EditorMonitorInfo {
                index: h.monitor_index,
                width: h.mon_w.get(),
                height: h.mon_h.get(),
                dock_fixed: h.dock_fixed.get(),
            })
            .collect();
        mons.sort_by_key(|m| m.index);
        mons
    }

    pub fn open_widget_editor_on_monitor(&self, monitor_name: Option<&str>) {
        let host = {
            let hosts = self.inner.hosts.borrow();
            monitor_name
                .and_then(|n| hosts.get(n).cloned())
                .or_else(|| hosts.values().find(|h| h.is_primary).cloned())
                .or_else(|| hosts.values().next().cloned())
        };
        if let Some(h) = host {
            self.inner
                .widget_editor
                .open_with_monitors(h.monitor_index, self.collect_editor_monitors());
        }
    }

    #[allow(dead_code)]
    pub fn open_widget_editor_on_primary(&self) {
        self.open_widget_editor_on_monitor(None);
    }

    pub fn close_menu(&self) {
        self.inner.menu_overlay.close();
    }

    /// Exercises real GTK4 + layer-shell widget construction for all desktop menus and panels,
    /// including repeat open/close cycles with Wayland display sync and non-collapsed overlay measurement.
    pub fn run_gtk_smoke_check(&self, monitor: &gdk::Monitor) {
        let pump = || {
            let ctx = glib::MainContext::default();
            for _ in 0..8 {
                if !ctx.iteration(false) {
                    break;
                }
            }
            if let Some(d) = gdk::Display::default() {
                d.sync();
            }
        };

        let host = self.inner.hosts.borrow().values().next().cloned();
        if let Some(h) = host {
            // Two full open -> Wayland sync -> measure -> close -> Wayland sync cycles
            // to verify hide/re-show stability against ringo-shell compositor.
            for cycle in 0..2 {
                self.open_desktop_menu(&h, 640.0 + (cycle as f64) * 40.0, 360.0);
                pump();
                assert!(self.inner.menu_overlay.is_open(), "desktop menu should be open");
                let (min_w, min_h, nat_w, nat_h) = self
                    .inner
                    .menu_overlay
                    .primary_preferred_size()
                    .expect("primary context menu surface should exist");
                assert!(
                    nat_w >= 200 && nat_h >= 200,
                    "context menu overlay collapsed (min={}x{}, nat={}x{})",
                    min_w,
                    min_h,
                    nat_w,
                    nat_h
                );
                self.close_menu();
                pump();
                assert!(!self.inner.menu_overlay.is_open(), "desktop menu should close cleanly");
            }

            // Open -> sync -> measure -> close -> sync View Options & Widget Editor panels.
            self.inner.view_options.open(monitor, 1920.0, 1080.0);
            pump();
            let (vo_w, vo_h) = self.inner.view_options.preferred_size();
            assert!(
                vo_w >= 280 && vo_h >= 250,
                "view options panel collapsed ({}x{})",
                vo_w,
                vo_h
            );
            self.inner.view_options.close();
            pump();

            for cycle in 0..2 {
                self.inner.widget_editor.open(0, 1920.0, 1080.0, true);
                pump();
                assert!(
                    !self.inner.widget_editor.is_layer_window(),
                    "widget editor must be a movable xdg_toplevel window"
                );
                assert!(
                    self.inner.widget_editor.has_window_handle(),
                    "widget editor header must contain a draggable gtk::WindowHandle"
                );
                assert!(
                    self.inner.widget_editor.uses_non_overlay_scrollbars(),
                    "widget editor scrollbars must not overlay card actions"
                );
                let (def_w, def_h) = self.inner.widget_editor.window_default_size();
                assert!(
                    def_w >= 1100 && def_h >= 700,
                    "widget editor default size too small on 1080p ({def_w}x{def_h})"
                );
                let (we_w, we_h) = self.inner.widget_editor.preferred_size();
                assert!(
                    we_w >= 860 && we_h >= 520,
                    "widget editor window collapsed on cycle {cycle} ({we_w}x{we_h})"
                );
                if let Some(((lx, _ly, lw, lh), (rx, _ry, rw, rh))) =
                    self.inner.widget_editor.pane_bounds()
                {
                    assert!(
                        lw >= 400.0 && rw >= 450.0,
                        "widget editor panes too narrow (left={lw}, right={rw})"
                    );
                    assert!(
                        lh >= 300.0 && rh >= 300.0,
                        "widget editor panes too short (left={lh}, right={rh})"
                    );
                    assert!(
                        lx + lw <= rx + 1.0,
                        "widget editor panes overlapped (left_end={}, right_x={rx})",
                        lx + lw
                    );
                }
                assert_eq!(
                    self.inner.widget_editor.active_right_view(),
                    "gallery",
                    "widget editor should start on gallery view"
                );
                assert_eq!(
                    self.inner.widget_editor.gallery_card_count(),
                    13,
                    "widget editor gallery must expose all 13 widgets"
                );
                if let Some(wid) = self.inner.widget_editor.first_placed_widget_id() {
                    self.inner.widget_editor.select_widget_for_test(&wid);
                    pump();
                    assert_eq!(
                        self.inner.widget_editor.active_right_view(),
                        "detail",
                        "selecting a placed widget must switch to individual detail view"
                    );
                    if let Some(((lx, _ly, lw, lh), (rx, _ry, rw, rh))) =
                        self.inner.widget_editor.pane_bounds()
                    {
                        assert!(
                            lw >= 400.0 && rw >= 450.0,
                            "widget editor detail panes too narrow (left={lw}, right={rw})"
                        );
                        assert!(
                            lh >= 300.0 && rh >= 300.0,
                            "widget editor detail panes too short (left={lh}, right={rh})"
                        );
                        assert!(
                            lx + lw <= rx + 1.0,
                            "widget editor detail panes overlapped (left_end={}, right_x={rx})",
                            lx + lw
                        );
                    }
                    self.inner.widget_editor.clear_selection_for_test();
                    pump();
                    assert_eq!(
                        self.inner.widget_editor.active_right_view(),
                        "gallery",
                        "clearing selection must return widget editor to gallery view"
                    );
                }
                self.inner.widget_editor.close();
                pump();
            }

            if let Some(ref dir) = self.inner.desktop_dir {
                self.inner.get_info_dialog.open(monitor, dir);
                pump();
            }
        }
    }

    pub fn accent_rgb(&self) -> [f64; 3] {
        self.inner.accent_rgb.get()
    }

    pub fn widget_auto_align(&self) -> bool {
        self.inner.widget_auto_align.get()
    }

    pub fn sync_widget_auto_align(&self, enabled: bool) {
        if self.inner.widget_auto_align.get() != enabled {
            self.inner.widget_auto_align.set(enabled);
            self.inner.widget_editor.refresh_if_visible();
        }
    }

    pub fn refresh_widget_editor_if_visible(&self) {
        self.inner.widget_editor.refresh_if_visible();
    }

    pub fn set_widget_style_handler(&self, cb: Rc<dyn Fn(String)>) {
        *self.inner.on_widget_style_changed.borrow_mut() = Some(cb);
    }

    pub fn set_weather_location_handler(
        &self,
        cb: Rc<dyn Fn(ringo_common::weather::WeatherLocation)>,
    ) {
        *self.inner.on_weather_location_changed.borrow_mut() = Some(cb);
    }

    pub fn set_widget_render_style(&self, style: WidgetRenderStyle) {
        let norm = if style.pixel_art {
            ringo_common::widget_style::PIXEL_ART
        } else {
            ringo_common::widget_style::DEFAULT
        }
        .to_string();
        let style_str_changed = *self.inner.widget_style.borrow() != norm;
        if style_str_changed {
            *self.inner.widget_style.borrow_mut() = norm;
        }
        let render_changed = self.inner.render_style.get() != style;
        if render_changed {
            self.inner.render_style.set(style);
        }
        if style_str_changed || render_changed {
            self.inner.widget_editor.refresh_if_visible();
        }
    }

    pub fn widget_style(&self) -> String {
        self.inner.widget_style.borrow().clone()
    }

    pub fn sync_widget_style(&self, raw: &str) {
        let norm = ringo_common::widget_style::normalize(raw).to_string();
        let mut rs = self.inner.render_style.get();
        let next_px = ringo_common::widget_style::is_pixel_art(&norm);
        let rs_changed = rs.pixel_art != next_px;
        if rs_changed {
            rs.pixel_art = next_px;
            self.inner.render_style.set(rs);
        }
        if *self.inner.widget_style.borrow() != norm || rs_changed {
            *self.inner.widget_style.borrow_mut() = norm;
            self.inner.widget_editor.refresh_if_visible();
        }
    }

    pub fn set_widget_style(&self, raw: &str) {
        let norm = ringo_common::widget_style::normalize(raw).to_string();
        *self.inner.widget_style.borrow_mut() = norm.clone();
        let mut rs = self.inner.render_style.get();
        rs.pixel_art = ringo_common::widget_style::is_pixel_art(&norm);
        self.inner.render_style.set(rs);
        let _ = save_widget_style(&norm);
        let style_cb = self.inner.on_widget_style_changed.borrow().clone();
        if let Some(cb) = style_cb {
            cb(norm);
        }
        self.inner.widget_editor.refresh_if_visible();
    }

    pub fn set_widget_auto_align(&self, enabled: bool) {
        self.set_widget_auto_align_on(enabled, None);
    }

    pub fn set_widget_auto_align_on(&self, enabled: bool, preferred_monitor: Option<&str>) {
        self.inner.widget_auto_align.set(enabled);
        let _ = save_widget_auto_align(enabled);
        if enabled {
            let mut layout = load_widget_layout();
            let zones = load_world_zones();
            let (mw, mh, dock_fixed) = {
                let hosts = self.inner.hosts.borrow();
                let picked = preferred_monitor
                    .and_then(|name| hosts.get(name))
                    .or_else(|| hosts.values().find(|h| h.is_primary))
                    .or_else(|| hosts.values().min_by_key(|h| h.monitor_index));
                picked
                    .map(|h| (h.mon_w.get(), h.mon_h.get(), h.dock_fixed.get()))
                    .unwrap_or((1920.0, 1080.0, true))
            };
            if snap_all_monitor_widgets_to_grid(&mut layout, 0, mw, mh, dock_fixed, None) {
                let _ = save_widget_layout(&layout);
                (self.inner.on_widgets_updated)(layout, zones, load_stock_symbols());
            }
        }
        self.inner.widget_editor.refresh_if_visible();
    }

    pub fn align_widgets_on_monitor(&self, monitor_name: &str) {
        let host = self.inner.hosts.borrow().get(monitor_name).cloned();
        if let Some(h) = host {
            self.align_widgets_for_host(&h);
        }
    }

    pub fn align_widgets_on_monitor_index(&self, monitor_index: usize) {
        let host = {
            let hosts = self.inner.hosts.borrow();
            hosts
                .values()
                .find(|h| h.monitor_index == monitor_index)
                .cloned()
        };
        if let Some(h) = host {
            self.align_widgets_for_host(&h);
        } else {
            let mut layout = load_widget_layout();
            let zones = load_world_zones();
            if auto_arrange_monitor_widgets(&mut layout, monitor_index, 1920.0, 1080.0, true) {
                let _ = save_widget_layout(&layout);
                (self.inner.on_widgets_updated)(layout, zones, load_stock_symbols());
                self.inner.widget_editor.refresh_if_visible();
            }
        }
    }

    fn align_widgets_for_host(&self, host: &Rc<MonitorHost>) {
        let mut layout = load_widget_layout();
        let zones = load_world_zones();
        if auto_arrange_monitor_widgets(
            &mut layout,
            host.monitor_index,
            host.mon_w.get(),
            host.mon_h.get(),
            host.dock_fixed.get(),
        ) {
            let _ = save_widget_layout(&layout);
            (self.inner.on_widgets_updated)(layout, zones, load_stock_symbols());
            self.inner.widget_editor.refresh_if_visible();
        }
    }

    pub fn handle_widget_drag_finished(
        &self,
        monitor_name: &str,
        widget_id: &str,
        target_px: f64,
        target_py: f64,
        force_snap: bool,
    ) {
        let Some(host) = self.inner.hosts.borrow().get(monitor_name).cloned() else {
            return;
        };
        let mon_idx = host.monitor_index;
        let mw = host.mon_w.get();
        let mh = host.mon_h.get();
        let dock_fixed = host.dock_fixed.get();
        let mut layout = load_widget_layout();
        let zones = load_world_zones();
        let use_snap = force_snap || self.widget_auto_align();
        let changed = if use_snap {
            snap_widget_drop(&mut layout, mon_idx, widget_id, target_px, target_py, mw, mh, dock_fixed)
        } else {
            move_widget_freely(&mut layout, mon_idx, widget_id, target_px, target_py, mw, mh, dock_fixed)
        };
        if !changed {
            return;
        }
        let _ = save_widget_layout(&layout);
        let me = self.clone();
        glib::idle_add_local_once(move || {
            (me.inner.on_widgets_updated)(layout, zones, load_stock_symbols());
            me.inner.widget_editor.refresh_if_visible();
        });
    }

    pub fn handle_widget_resize_rect_finished(
        &self,
        monitor_name: &str,
        widget_id: &str,
        new_px: f64,
        new_py: f64,
        new_w: f64,
        new_h: f64,
    ) {
        let Some(host) = self.inner.hosts.borrow().get(monitor_name).cloned() else {
            return;
        };
        let mw = host.mon_w.get();
        let mh = host.mon_h.get();
        let dock_fixed = host.dock_fixed.get();
        let mut layout = load_widget_layout();
        let zones = load_world_zones();
        if !resize_widget_rect_in_layout(
            &mut layout,
            widget_id,
            new_px,
            new_py,
            new_w,
            new_h,
            self.widget_auto_align(),
            mw,
            mh,
            dock_fixed,
        ) {
            return;
        }
        let _ = save_widget_layout(&layout);
        let me = self.clone();
        glib::idle_add_local_once(move || {
            (me.inner.on_widgets_updated)(layout, zones, load_stock_symbols());
            me.inner.widget_editor.refresh_if_visible();
        });
    }

    pub fn set_accent_hex(&self, hex: &str) {
        let Some([r, g, b]) = ringo_common::color::parse_hex_rgb(hex) else {
            return;
        };
        let mut rs = self.inner.render_style.get();
        if rs.accent_rgb != [r, g, b] {
            rs.accent_rgb = [r, g, b];
            self.inner.render_style.set(rs);
            self.inner.widget_editor.refresh_if_visible();
        }
        let next = [r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0];
        if self.inner.accent_rgb.get() == next {
            return;
        }
        self.inner.accent_rgb.set(next);
        for host in self.inner.hosts.borrow().values() {
            host.rubberband_area.queue_draw();
        }
    }

    pub fn set_running_windows(&self, windows: &[ringo_ipc::WindowSnapshot]) {
        *self.inner.running_windows.borrow_mut() = windows.to_vec();
    }

    pub fn detach_monitor(&self, monitor_name: &str) {
        self.close_menu();
        self.inner.hosts.borrow_mut().remove(monitor_name);
    }

    /// Attaches desktop interaction (empty-desktop right-click, synced desktop icons,
    /// rubberband selection, DnD, keyboard shortcuts) onto a `WidgetsWindow` surface.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_monitor(
        &self,
        monitor_name: String,
        monitor: gdk::Monitor,
        monitor_index: usize,
        is_primary: bool,
        window: gtk::ApplicationWindow,
        canvas: gtk::Fixed,
        rubberband_area: GpuRubberbandOverlay,
        mon_w: f64,
        mon_h: f64,
        dock_fixed: bool,
        widget_rects: Vec<(f64, f64, f64, f64)>,
    ) {
        let host = Rc::new(MonitorHost {
            monitor,
            monitor_index,
            is_primary,
            _window: window.clone(),
            canvas: canvas.clone(),
            rubberband_area: rubberband_area.clone(),
            mon_w: Cell::new(mon_w),
            mon_h: Cell::new(mon_h),
            dock_fixed: Cell::new(dock_fixed),
            widget_rects: RefCell::new(widget_rects),
            widget_meta: RefCell::new(Vec::new()),
            icon_widgets: RefCell::new(Vec::new()),
            widget_by_id: RefCell::new(HashMap::new()),
            placed_nodes: RefCell::new(Vec::new()),
            rubberband: RefCell::new(None),
            icon_drag: RefCell::new(None),
        });

        // Draw rubberband marquee when dragging on empty desktop via GPU GSK.
        {
            let h_draw = Rc::downgrade(&host);
            let inner_draw = Rc::downgrade(&self.inner);
            let rb_widget = host.rubberband_area.clone();
            rb_widget.set_painter(move || {
                let h = h_draw.upgrade()?;
                let inner = inner_draw.upgrade()?;
                let rb = h.rubberband.try_borrow().ok().and_then(|g| *g)?;
                let x = rb.init_x.min(rb.cur_x);
                let y = rb.init_y.min(rb.cur_y);
                let w = (rb.cur_x - rb.init_x).abs();
                let h = (rb.cur_y - rb.init_y).abs();
                Some((x, y, w, h, inner.accent_rgb.get()))
            });
        }

        // Right-click on empty desktop opens the authentic macOS Desktop Context Menu.
        let rclick = gtk::GestureClick::builder().button(3).build();
        {
            let me = self.clone();
            let h = host.clone();
            rclick.connect_pressed(move |gesture, _, x, y| {
                if is_canvas_background(&h.canvas, x, y) {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    me.clear_selection_and_redraw();
                    me.open_desktop_menu(&h, x, y);
                }
            });
        }
        canvas.add_controller(rclick);

        // Left-click on empty desktop dismisses open context menu and clears selection.
        let lclick_bg = gtk::GestureClick::builder().button(1).build();
        {
            let me = self.clone();
            let h = host.clone();
            lclick_bg.connect_pressed(move |_, _, x, y| {
                if me.inner.menu_overlay.is_open() {
                    me.inner.menu_overlay.close();
                }
                if is_canvas_background(&h.canvas, x, y) {
                    me.clear_selection_and_redraw();
                }
            });
        }
        canvas.add_controller(lclick_bg);

        // Left-drag on empty desktop draws macOS marquee selection.
        {
            let drag = gtk::GestureDrag::builder().button(1).build();
            {
                let me = self.clone();
                let h = host.clone();
                drag.connect_drag_begin(move |gesture, sx, sy| {
                    if !is_canvas_background(&h.canvas, sx, sy) {
                        gesture.set_state(gtk::EventSequenceState::Denied);
                        return;
                    }
                    let mods = gesture.current_event_state();
                    if !mods.intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK) {
                        me.clear_selection_and_redraw();
                    }
                    if let Ok(mut rb) = h.rubberband.try_borrow_mut() {
                        *rb = Some(RubberBand {
                            init_x: sx,
                            init_y: sy,
                            cur_x: sx,
                            cur_y: sy,
                        });
                    }
                    h.rubberband_area.queue_draw();
                });
            }
            {
                let me = self.clone();
                let h = host.clone();
                drag.connect_drag_update(move |_, dx, dy| {
                    let rb = {
                        let Ok(mut guard) = h.rubberband.try_borrow_mut() else {
                            return;
                        };
                        let Some(r) = guard.as_mut() else { return };
                        r.cur_x = r.init_x + dx;
                        r.cur_y = r.init_y + dy;
                        *r
                    };
                    me.apply_rubberband_selection(&h, rb);
                    h.rubberband_area.queue_draw();
                });
            }
            {
                let h = host.clone();
                drag.connect_drag_end(move |_, _, _| {
                    let had = h
                        .rubberband
                        .try_borrow_mut()
                        .ok()
                        .and_then(|mut g| g.take())
                        .is_some();
                    if had {
                        h.rubberband_area.queue_draw();
                    }
                });
            }
            {
                let h = host.clone();
                drag.connect_cancel(move |_, _| {
                    let had = h
                        .rubberband
                        .try_borrow_mut()
                        .ok()
                        .and_then(|mut g| g.take())
                        .is_some();
                    if had {
                        h.rubberband_area.queue_draw();
                    }
                });
            }
            canvas.add_controller(drag);
        }

        // Stationary icon drag controller on `canvas` so moving icon widgets never shift local coordinates mid-drag.
        {
            let icon_drag = gtk::GestureDrag::builder().button(1).build();
            {
                let me = self.clone();
                let h = host.clone();
                icon_drag.connect_drag_begin(move |gesture, sx, sy| {
                    if me.inner.settings.borrow().use_stacks {
                        gesture.set_state(gtk::EventSequenceState::Denied);
                        return;
                    }
                    let Some(picked) = h.canvas.pick(sx, sy, gtk::PickFlags::DEFAULT) else {
                        gesture.set_state(gtk::EventSequenceState::Denied);
                        return;
                    };
                    let Some(icon_w) = find_draggable_desktop_icon(&picked, &h.canvas) else {
                        gesture.set_state(gtk::EventSequenceState::Denied);
                        return;
                    };
                    let item_id = h
                        .widget_by_id
                        .borrow()
                        .iter()
                        .find(|(_, w)| **w == icon_w)
                        .map(|(id, _)| id.clone());
                    let Some(item_id) = item_id else {
                        gesture.set_state(gtk::EventSequenceState::Denied);
                        return;
                    };
                    let orig = h
                        .placed_nodes
                        .borrow()
                        .iter()
                        .find(|p| p.node.id() == item_id)
                        .map(|p| (p.x, p.y));
                    let Some((orig_x, orig_y)) = orig else {
                        gesture.set_state(gtk::EventSequenceState::Denied);
                        return;
                    };
                    if let Ok(mut drag_mut) = h.icon_drag.try_borrow_mut() {
                        *drag_mut = Some(ActiveIconDrag {
                            item_id,
                            orig_x,
                            orig_y,
                            widget: icon_w,
                            active: false,
                        });
                    }
                });
            }
            {
                let me = self.clone();
                let h = host.clone();
                icon_drag.connect_drag_update(move |gesture, dx, dy| {
                    let step = {
                        let Ok(mut guard) = h.icon_drag.try_borrow_mut() else {
                            return;
                        };
                        let Some(st) = guard.as_mut() else {
                            return;
                        };
                        let mut just_activated = false;
                        if !st.active {
                            if dx.hypot(dy) < 6.0 {
                                return;
                            }
                            st.active = true;
                            just_activated = true;
                        }
                        (just_activated, st.widget.clone(), st.orig_x + dx, st.orig_y + dy)
                    };
                    let (just_activated, widget, nx, ny) = step;
                    if just_activated {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                        me.close_menu();
                        let still_active = h
                            .icon_drag
                            .try_borrow()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.active))
                            .unwrap_or(false);
                        if !still_active {
                            return;
                        }
                        widget.add_css_class("dragging");
                    }
                    h.canvas.move_(&widget, nx, ny);
                });
            }
            {
                let me = self.clone();
                let h = host.clone();
                icon_drag.connect_drag_end(move |_, dx, dy| {
                    let Some(st) = h.icon_drag.try_borrow_mut().ok().and_then(|mut g| g.take())
                    else {
                        return;
                    };
                    st.widget.remove_css_class("dragging");
                    if !st.active {
                        return;
                    }
                    let placed = h.placed_nodes.borrow().clone();
                    let widget_rects = h.widget_rects.borrow().clone();
                    let mw = h.mon_w.get();
                    let mh = h.mon_h.get();
                    let dock_fixed = h.dock_fixed.get();
                    let changed = {
                        let mut s = me.inner.settings.borrow_mut();
                        let metrics = DesktopGridMetrics::compute(mw, mh, dock_fixed, &s);
                        let center_x = st.orig_x + dx + metrics.cell_w * 0.5;
                        let center_y = st.orig_y + dy + metrics.cell_h * 0.5;
                        let target_cell = metrics.point_to_cell(center_x, center_y);
                        let ok = apply_desktop_icon_drop(
                            &mut s,
                            &placed,
                            metrics,
                            &widget_rects,
                            &st.item_id,
                            target_cell,
                        );
                        if ok {
                            s.save();
                        }
                        ok
                    };
                    if changed {
                        me.render_icons_on_all_hosts();
                    } else {
                        h.canvas.move_(&st.widget, st.orig_x, st.orig_y);
                    }
                });
            }
            {
                let h = host.clone();
                icon_drag.connect_cancel(move |_, _| {
                    let Some(st) = h.icon_drag.try_borrow_mut().ok().and_then(|mut g| g.take())
                    else {
                        return;
                    };
                    st.widget.remove_css_class("dragging");
                    if st.active {
                        h.canvas.move_(&st.widget, st.orig_x, st.orig_y);
                    }
                });
            }
            canvas.add_controller(icon_drag);
        }

        // External file DropTarget (e.g., dragging from Files(RS) onto desktop).
        {
            let drop_target = gtk::DropTarget::new(
                glib::Type::INVALID,
                gdk::DragAction::COPY | gdk::DragAction::MOVE,
            );
            drop_target.set_types(&[gdk::FileList::static_type(), String::static_type()]);
            {
                let me = self.clone();
                let h = host.clone();
                drop_target.connect_drop(move |target, val, x, y| {
                    let is_move = target
                        .current_drop()
                        .is_some_and(|d| d.actions() == gdk::DragAction::MOVE);
                    me.handle_external_drop(&h, val, is_move, x, y)
                });
            }
            canvas.add_controller(drop_target);
        }

        // Desktop keyboard shortcuts (Escape, Ctrl+A, Ctrl+C, Ctrl+V, Ctrl+Shift+N, Delete, F2, Space).
        let key_ctrl = gtk::EventControllerKey::new();
        {
            let me = self.clone();
            let h = host.clone();
            key_ctrl.connect_key_pressed(move |_, keyval, _, mods| {
                me.handle_desktop_key(&h, keyval, mods)
            });
        }
        window.add_controller(key_ctrl);

        self.inner.hosts.borrow_mut().insert(monitor_name, host.clone());
        self.render_icons_on_host(&host);
    }

    pub fn update_monitor_layout(
        &self,
        monitor_name: &str,
        mon_w: f64,
        mon_h: f64,
        dock_fixed: bool,
        widget_rects: Vec<(f64, f64, f64, f64)>,
        widget_meta: Vec<(String, String, f64, f64, f64, f64)>,
    ) {
        let host = self.inner.hosts.borrow().get(monitor_name).cloned();
        if let Some(h) = host {
            let dims_same = (h.mon_w.get() - mon_w).abs() < 0.5
                && (h.mon_h.get() - mon_h).abs() < 0.5
                && h.dock_fixed.get() == dock_fixed;
            let rects_same = *h.widget_rects.borrow() == widget_rects;
            h.mon_w.set(mon_w);
            h.mon_h.set(mon_h);
            h.dock_fixed.set(dock_fixed);
            *h.widget_rects.borrow_mut() = widget_rects;
            *h.widget_meta.borrow_mut() = widget_meta;
            if !dims_same || !rects_same {
                self.render_icons_on_host(&h);
            }
        }
    }

    pub fn calendar_store(&self) -> &CalendarStore {
        &self.inner.calendar_store
    }

    /// Opens the macOS Widget Context Menu when right-clicking a widget card.
    pub fn open_widget_context_menu(
        &self,
        monitor_name: &str,
        widget_id: String,
        current_size: String,
        click_x: f64,
        click_y: f64,
    ) {
        let layout_now = load_widget_layout();
        let widget_kind = layout_now
            .iter()
            .find(|w| w.id == widget_id)
            .map(|w| w.kind.as_str())
            .unwrap_or("");
        if widget_kind == "app-launcher" {
            self.open_app_launcher_context_menu(monitor_name, widget_id, None, None, click_x, click_y);
            return;
        }
        if widget_kind == "memory-graph" {
            self.open_memory_graph_context_menu(monitor_name, widget_id, click_x, click_y);
            return;
        }
        let is_stocks = widget_kind == "stocks";
        let is_calendar = widget_kind == "calendar";
        let is_ai_quota = widget_kind == "ai-quota";
        let is_screen_time = widget_kind == "screen-time";
        let is_ipod = widget_kind == "ipod";
        let Some(host) = self.inner.hosts.borrow().get(monitor_name).cloned() else {
            return;
        };
        let is_small = current_size != "medium"
            && (!(is_stocks || is_calendar || is_ai_quota || is_screen_time || is_ipod)
                || current_size != "large");

        let set_size = |new_size: &'static str| {
            let me = self.clone();
            let wid = widget_id.clone();
            let mw = host.mon_w.get();
            let mh = host.mon_h.get();
            let dock_fixed = host.dock_fixed.get();
            move || {
                let mut layout = load_widget_layout();
                let zones = load_world_zones();
                let auto_align = me.widget_auto_align();
                if resize_widget_in_layout(&mut layout, &wid, new_size, auto_align, mw, mh, dock_fixed)
                {
                    let _ = save_widget_layout(&layout);
                    (me.inner.on_widgets_updated)(layout, zones, load_stock_symbols());
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let mut entries = if is_stocks {
            let cur_stocks = load_stock_symbols();
            let mut list = vec![
                MenuEntry::action_with_opts(
                    "小 (最大2件)",
                    None,
                    is_small,
                    true,
                    false,
                    set_size("small"),
                ),
                MenuEntry::action_with_opts(
                    "中 (最大3件)",
                    None,
                    current_size == "medium",
                    true,
                    false,
                    set_size("medium"),
                ),
                MenuEntry::action_with_opts(
                    "大 (最大6件)",
                    None,
                    current_size == "large",
                    true,
                    false,
                    set_size("large"),
                ),
                MenuEntry::Separator,
            ];
            for cat in [
                crate::market::MarketCategory::Index,
                crate::market::MarketCategory::Forex,
                crate::market::MarketCategory::Crypto,
            ] {
                let children: Vec<MenuEntry> = crate::market::presets_for_category(cat)
                    .into_iter()
                    .map(|inst| {
                        let checked = cur_stocks
                            .iter()
                            .any(|s| s.eq_ignore_ascii_case(inst.symbol));
                        let me = self.clone();
                        let sym = inst.symbol.to_string();
                        MenuEntry::action_with_opts(
                            inst.chip_label,
                            None,
                            checked,
                            true,
                            false,
                            move || {
                                let layout = load_widget_layout();
                                let zones = load_world_zones();
                                let next = crate::market::toggle_symbol_selection(
                                    &load_stock_symbols(),
                                    &sym,
                                );
                                let _ = save_stock_symbols(&next);
                                (me.inner.on_widgets_updated)(layout, zones, next);
                                me.inner.widget_editor.refresh_if_visible();
                            },
                        )
                    })
                    .collect();
                list.push(MenuEntry::submenu(cat.label_ja(), true, children));
            }
            list.push(MenuEntry::Separator);
            list.push(MenuEntry::action("今すぐ市況を更新", || {
                crate::market::request_refresh_now();
            }));
            list.push(MenuEntry::Separator);
            list
        } else if is_calendar {
            let cal_sync = self.inner.calendar_store.clone();
            vec![
                MenuEntry::action_with_opts("小", None, is_small, true, false, set_size("small")),
                MenuEntry::action_with_opts(
                    "中",
                    None,
                    current_size == "medium",
                    true,
                    false,
                    set_size("medium"),
                ),
                MenuEntry::action_with_opts(
                    "大",
                    None,
                    current_size == "large",
                    true,
                    false,
                    set_size("large"),
                ),
                MenuEntry::Separator,
                MenuEntry::action("Google カレンダーを開く", || {
                    crate::calendar_widget::open_google_calendar();
                }),
                MenuEntry::action("予定を今すぐ同期", move || {
                    cal_sync.force_refresh();
                }),
                MenuEntry::action("Google アカウント設定…", || {
                    crate::calendar_widget::open_online_accounts_settings();
                }),
                MenuEntry::Separator,
            ]
        } else if is_ai_quota {
            let cur_agents = crate::ai_quota::load_selected_agents();
            let agent_items: Vec<MenuEntry> = crate::ai_quota::AI_AGENTS
                .iter()
                .map(|spec| {
                    let checked = cur_agents.iter().any(|s| s == spec.id);
                    let me = self.clone();
                    let aid = spec.id.to_string();
                    MenuEntry::action_with_opts(
                        spec.chip_label,
                        None,
                        checked,
                        true,
                        false,
                        move || {
                            let next = crate::ai_quota::toggle_agent_selection(
                                &crate::ai_quota::load_selected_agents(),
                                &aid,
                            );
                            let _ = crate::ai_quota::save_selected_agents(&next);
                            me.inner.widget_editor.refresh_if_visible();
                        },
                    )
                })
                .collect();
            vec![
                MenuEntry::action_with_opts(
                    "小 (最大2件)",
                    None,
                    is_small,
                    true,
                    false,
                    set_size("small"),
                ),
                MenuEntry::action_with_opts(
                    "中 (最大3件)",
                    None,
                    current_size == "medium",
                    true,
                    false,
                    set_size("medium"),
                ),
                MenuEntry::action_with_opts(
                    "大 (最大5件・詳細)",
                    None,
                    current_size == "large",
                    true,
                    false,
                    set_size("large"),
                ),
                MenuEntry::Separator,
                MenuEntry::submenu("表示エージェント", true, agent_items),
                MenuEntry::Separator,
                MenuEntry::action("今すぐ利用枠を更新", || {
                    crate::ai_quota::request_refresh_now();
                }),
                MenuEntry::Separator,
            ]
        } else if is_screen_time {
            vec![
                MenuEntry::action_with_opts(
                    "小 (リング＋上位2件)",
                    None,
                    is_small,
                    true,
                    false,
                    set_size("small"),
                ),
                MenuEntry::action_with_opts(
                    "中 (グラフ＋上位3件)",
                    None,
                    current_size == "medium",
                    true,
                    false,
                    set_size("medium"),
                ),
                MenuEntry::action_with_opts(
                    "大 (時間帯グラフ＋上位5件)",
                    None,
                    current_size == "large",
                    true,
                    false,
                    set_size("large"),
                ),
                MenuEntry::Separator,
                MenuEntry::action("システム設定で詳細を開く…", || {
                    crate::screen_time_widget::open_screen_time_settings();
                }),
                MenuEntry::action("今日のデータをリセット", || {
                    crate::screen_time::reset_today();
                }),
                MenuEntry::Separator,
            ]
        } else if is_ipod {
            request_refresh_playlists();
            let ipod_cfg = load_ipod_config(&widget_id);
            let finish_items: Vec<MenuEntry> = IpodFinish::ALL
                .iter()
                .map(|&finish| {
                    let wid_fin = widget_id.clone();
                    let me_fin = self.clone();
                    MenuEntry::action_with_opts(
                        finish.label_ja(),
                        None,
                        ipod_cfg.finish == finish,
                        true,
                        false,
                        move || {
                            let mut next = load_ipod_config(&wid_fin);
                            next.finish = finish;
                            save_ipod_config(&wid_fin, &next);
                            me_fin.inner.widget_editor.refresh_if_visible();
                        },
                    )
                })
                .collect();
            let pls = cached_playlists();
            let playlist_items: Vec<MenuEntry> = if pls.is_empty() {
                vec![MenuEntry::action("プレイリストを読み込み", || {
                    request_refresh_playlists();
                })]
            } else {
                pls.into_iter()
                    .take(24)
                    .map(|pl| {
                        let label = if pl.track_count > 0 {
                            format!("{} ({}曲 · {})", pl.name, pl.track_count, pl.source_label)
                        } else {
                            format!("{} ({})", pl.name, pl.source_label)
                        };
                        let prov = pl.provider;
                        let pid = pl.id;
                        let pname = pl.name;
                        MenuEntry::action(label, move || {
                            play_playlist_now(prov.clone(), pid.clone(), pname.clone(), 0, None);
                        })
                    })
                    .collect()
            };
            vec![
                MenuEntry::action_with_opts(
                    "小 (ミニプレイヤー)",
                    None,
                    is_small,
                    true,
                    false,
                    set_size("small"),
                ),
                MenuEntry::action_with_opts(
                    "中 (横型デッキ)",
                    None,
                    current_size == "medium",
                    true,
                    false,
                    set_size("medium"),
                ),
                MenuEntry::action_with_opts(
                    "大 (クラシック)",
                    None,
                    current_size == "large",
                    true,
                    false,
                    set_size("large"),
                ),
                MenuEntry::Separator,
                MenuEntry::submenu("外観カラー", true, finish_items),
                MenuEntry::submenu("プレイリストを再生", true, playlist_items),
                MenuEntry::Separator,
                MenuEntry::action("Music アプリを開く", || {
                    open_music_app();
                }),
                MenuEntry::action("プレイリスト一覧を更新", || {
                    request_refresh_playlists();
                }),
                MenuEntry::Separator,
            ]
        } else {
            vec![
                MenuEntry::action_with_opts("小", None, is_small, true, false, set_size("small")),
                MenuEntry::action_with_opts("中", None, !is_small, true, false, set_size("medium")),
            ]
        };
        self.append_common_widget_menu_entries(&host, monitor_name, &widget_id, &mut entries);

        let me_reopen = self.clone();
        let h_reopen = host.clone();
        self.inner.menu_overlay.open(
            &host.monitor,
            host.mon_w.get(),
            host.mon_h.get(),
            click_x,
            click_y,
            entries,
            Some(Rc::new(move |nx, ny| {
                me_reopen.open_context_menu_at(&h_reopen, nx, ny);
            })),
        );
    }

    pub fn open_memory_graph_context_menu(
        &self,
        monitor_name: &str,
        widget_id: String,
        click_x: f64,
        click_y: f64,
    ) {
        let Some(host) = self.inner.hosts.borrow().get(monitor_name).cloned() else {
            return;
        };
        let layout = load_widget_layout();
        let cur_item = layout.iter().find(|w| w.id == widget_id).cloned();
        let cur_size = cur_item
            .as_ref()
            .map(|w| w.size.as_str())
            .unwrap_or("large");
        let mw = host.mon_w.get();
        let mh = host.mon_h.get();
        let dock_fixed = host.dock_fixed.get();
        let area = WidgetWorkArea::compute(mw, mh, dock_fixed);
        let (cur_px, cur_py, card_w, card_h) = cur_item
            .as_ref()
            .map(|w| compute_widget_geometry(w, mw, mh, dock_fixed))
            .unwrap_or((area.left, area.top, 352.0, 352.0));
        let cfg = load_memory_graph_config(&widget_id);

        let mut entries: Vec<MenuEntry> = vec![
            MenuEntry::action("「AI 共有記憶」でグラフを開く", || {
                open_memory_manager_graph(None);
            }),
            MenuEntry::action("今すぐ更新", || {
                request_mgraph_refresh_now();
            }),
            {
                let wid = widget_id.clone();
                MenuEntry::action("全体表示にリセット", move || {
                    request_camera_reset(&wid);
                })
            },
            MenuEntry::Separator,
        ];

        let set_size = |new_size: &'static str| {
            let me = self.clone();
            let wid = widget_id.clone();
            move || {
                let mut lay = load_widget_layout();
                let zones = load_world_zones();
                let auto_align = me.widget_auto_align();
                if resize_widget_in_layout(&mut lay, &wid, new_size, auto_align, mw, mh, dock_fixed)
                {
                    let _ = save_widget_layout(&lay);
                    (me.inner.on_widgets_updated)(lay, zones, load_stock_symbols());
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let set_custom_size = |target_w: f64, target_h: f64| {
            let me = self.clone();
            let wid = widget_id.clone();
            move || {
                let mut lay = load_widget_layout();
                let zones = load_world_zones();
                let auto_align = me.widget_auto_align();
                if resize_widget_custom_in_layout(
                    &mut lay, &wid, target_w, target_h, auto_align, mw, mh, dock_fixed,
                ) {
                    let _ = save_widget_layout(&lay);
                    (me.inner.on_widgets_updated)(lay, zones, load_stock_symbols());
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let set_rect_preset = |target_px: f64, target_py: f64, target_w: f64, target_h: f64| {
            let me = self.clone();
            let wid = widget_id.clone();
            move || {
                let mut lay = load_widget_layout();
                let zones = load_world_zones();
                let auto_align = me.widget_auto_align();
                if resize_widget_rect_in_layout(
                    &mut lay, &wid, target_px, target_py, target_w, target_h, auto_align, mw, mh,
                    dock_fixed,
                ) {
                    let _ = save_widget_layout(&lay);
                    (me.inner.on_widgets_updated)(lay, zones, load_stock_symbols());
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let is_custom_near = |tw: f64, th: f64| {
            cur_size == "custom" && (card_w - tw).abs() < 2.0 && (card_h - th).abs() < 2.0
        };
        let mut size_items = vec![
            MenuEntry::action_with_opts("小 (168×168)", None, cur_size == "small", true, false, set_size("small")),
            MenuEntry::action_with_opts("中・横長 (352×168)", None, cur_size == "medium", true, false, set_size("medium")),
            MenuEntry::action_with_opts("大 (352×352)", None, cur_size == "large", true, false, set_size("large")),
            MenuEntry::action_with_opts("ワイド (640×360)", None, is_custom_near(640.0, 360.0), true, false, set_custom_size(640.0, 360.0)),
            MenuEntry::action_with_opts("大スクエア (536×536)", None, is_custom_near(536.0, 536.0), true, false, set_custom_size(536.0, 536.0)),
            MenuEntry::Separator,
            MenuEntry::action(
                "画面の幅いっぱいに広げる",
                set_rect_preset(area.left, cur_py, area.usable_w, card_h),
            ),
            MenuEntry::action(
                "画面の高さいっぱいに広げる",
                set_rect_preset(cur_px, area.top, card_w, area.usable_h),
            ),
            MenuEntry::action_with_opts("全範囲 (最大)", None, cur_size == "full", true, false, set_size("full")),
        ];
        if cur_size == "custom" {
            size_items.push(MenuEntry::Separator);
            size_items.push(MenuEntry::action_with_opts(
                format!("カスタム ({}×{})", card_w.round() as i32, card_h.round() as i32),
                None,
                true,
                false,
                false,
                || {},
            ));
        }
        {
            let me_ed = self.clone();
            let mon_idx_ed = host.monitor_index;
            let wid_ed = widget_id.clone();
            size_items.push(MenuEntry::Separator);
            size_items.push(MenuEntry::action("サイズを数値・スライダーで調整…", move || {
                me_ed.inner.widget_editor.open_with_monitors_focusing(
                    mon_idx_ed,
                    me_ed.collect_editor_monitors(),
                    Some(&wid_ed),
                );
            }));
        }
        entries.push(MenuEntry::submenu("枠のサイズ", true, size_items));

        // Filter submenu
        let mut filter_items: Vec<MenuEntry> = Vec::new();
        for (src, label) in [
            ("shared", "共有ノート"),
            ("claude", "Claude Code"),
            ("codex", "Codex"),
            ("opencode", "OpenCode"),
            ("antigravity", "Antigravity"),
        ] {
            let wid = widget_id.clone();
            let checked = cfg.source_enabled(src);
            let me = self.clone();
            filter_items.push(MenuEntry::action_with_opts(
                label,
                None,
                checked,
                true,
                false,
                move || {
                    let mut next = load_memory_graph_config(&wid);
                    next.set_source_enabled(src, !checked);
                    save_memory_graph_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }
        filter_items.push(MenuEntry::Separator);
        {
            let wid = widget_id.clone();
            let checked = cfg.show_related;
            let me = self.clone();
            filter_items.push(MenuEntry::action_with_opts(
                "関連推定リンク (TF-IDF)",
                None,
                checked,
                true,
                false,
                move || {
                    let mut next = load_memory_graph_config(&wid);
                    next.show_related = !checked;
                    save_memory_graph_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }
        {
            let wid = widget_id.clone();
            let checked = cfg.show_orphans;
            let me = self.clone();
            filter_items.push(MenuEntry::action_with_opts(
                "孤立ノードを表示",
                None,
                checked,
                true,
                false,
                move || {
                    let mut next = load_memory_graph_config(&wid);
                    next.show_orphans = !checked;
                    save_memory_graph_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }
        {
            let wid = widget_id.clone();
            let checked = cfg.show_labels;
            let me = self.clone();
            filter_items.push(MenuEntry::action_with_opts(
                "ラベルを表示",
                None,
                checked,
                true,
                false,
                move || {
                    let mut next = load_memory_graph_config(&wid);
                    next.show_labels = !checked;
                    save_memory_graph_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }
        entries.push(MenuEntry::submenu("表示フィルター", true, filter_items));

        // Color mode submenu
        let mut color_items: Vec<MenuEntry> = Vec::new();
        for mode in [
            MemoryGraphColorMode::Source,
            MemoryGraphColorMode::Project,
            MemoryGraphColorMode::Recency,
        ] {
            let wid = widget_id.clone();
            let me = self.clone();
            color_items.push(MenuEntry::action_with_opts(
                mode.label_ja(),
                None,
                cfg.color_mode == mode,
                true,
                false,
                move || {
                    let mut next = load_memory_graph_config(&wid);
                    next.color_mode = mode;
                    save_memory_graph_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }
        entries.push(MenuEntry::submenu("色分け", true, color_items));

        self.append_common_widget_menu_entries(&host, monitor_name, &widget_id, &mut entries);

        let me_reopen = self.clone();
        let h_reopen = host.clone();
        self.inner.menu_overlay.open(
            &host.monitor,
            host.mon_w.get(),
            host.mon_h.get(),
            click_x,
            click_y,
            entries,
            Some(Rc::new(move |nx, ny| {
                me_reopen.open_context_menu_at(&h_reopen, nx, ny);
            })),
        );
    }

    pub fn open_app_launcher_context_menu(
        &self,
        monitor_name: &str,
        widget_id: String,
        clicked_app_id: Option<String>,
        clicked_icon_rect: Option<ringo_ipc::RectI32>,
        click_x: f64,
        click_y: f64,
    ) {
        let Some(host) = self.inner.hosts.borrow().get(monitor_name).cloned() else {
            return;
        };
        let layout = load_widget_layout();
        let cur_item = layout.iter().find(|w| w.id == widget_id).cloned();
        let cur_size = cur_item
            .as_ref()
            .map(|w| w.size.as_str())
            .unwrap_or("large");
        let mw = host.mon_w.get();
        let mh = host.mon_h.get();
        let dock_fixed = host.dock_fixed.get();
        let area = WidgetWorkArea::compute(mw, mh, dock_fixed);
        let (cur_px, cur_py, card_w, card_h) = cur_item
            .as_ref()
            .map(|w| compute_widget_geometry(w, mw, mh, dock_fixed))
            .unwrap_or((area.left, area.top, 352.0, 352.0));
        let cfg = load_launcher_config(&widget_id);

        let mut entries: Vec<MenuEntry> = Vec::new();

        if let Some(app_id) = clicked_app_id {
            let app_name = crate::app_resolver::resolve_desktop_display_name(&app_id);
            let app_rec = crate::app_resolver::desktop_record(&app_id);
            let mon_str = monitor_name.to_string();
            let app_stem = app_id.strip_suffix(".desktop").unwrap_or(&app_id);
            let is_running = self.inner.running_windows.borrow().iter().any(|w| {
                crate::app_resolver::resolve_window_record(w, &[])
                    .is_some_and(|r| r.desktop_id.eq_ignore_ascii_case(&app_id))
                    || w.app_id.eq_ignore_ascii_case(app_stem)
                    || w.app_id
                        .strip_suffix(".desktop")
                        .unwrap_or(&w.app_id)
                        .eq_ignore_ascii_case(app_stem)
            });
            {
                let me = self.clone();
                let aid = app_id.clone();
                let rec = app_rec.clone();
                let mon = mon_str.clone();
                entries.push(MenuEntry::action(format!("{app_name} を起動"), move || {
                    launch_desktop_app_from_rect(
                        &me.inner.ipc.borrow(),
                        &aid,
                        rec.as_ref(),
                        false,
                        clicked_icon_rect,
                        Some(mon.clone()),
                    );
                }));
            }
            {
                let canonical_id = crate::app_resolver::canonical_desktop_id(&app_id)
                    .unwrap_or_else(|| app_id.clone());
                let current_favs = crate::dock::read_favorite_apps_dconf();
                if crate::dock::is_pinned_favorite(&current_favs, &canonical_id) {
                    let aid = canonical_id;
                    entries.push(MenuEntry::action("Dock から削除", move || {
                        let latest = crate::dock::read_favorite_apps_dconf();
                        if let Some(next) = crate::dock::remove_pinned_favorite(&latest, &aid) {
                            crate::dock::write_favorite_apps_dconf(&next);
                        }
                    }));
                } else {
                    let aid = canonical_id;
                    entries.push(MenuEntry::action("Dock に追加", move || {
                        let latest = crate::dock::read_favorite_apps_dconf();
                        if let Some(next) = crate::dock::append_pinned_favorite(&latest, &aid) {
                            crate::dock::write_favorite_apps_dconf(&next);
                        }
                    }));
                }
            }
            if is_running {
                let me = self.clone();
                let aid = app_id.clone();
                let hints = collect_match_hints(&aid, app_rec.as_ref());
                let mon = mon_str;
                entries.push(MenuEntry::action(format!("{app_name} を終了"), move || {
                    if let Some(rect) = clicked_icon_rect {
                        me.inner
                            .ipc
                            .borrow()
                            .send(ringo_ipc::CompositorCommand::QuitAppFromLauncher {
                                desktop_id: aid.clone(),
                                match_hints: hints.clone(),
                                origin_rect: rect,
                                origin_monitor: mon.clone(),
                            });
                    } else {
                        me.inner
                            .ipc
                            .borrow()
                            .send(ringo_ipc::CompositorCommand::QuitApp(aid.clone()));
                    }
                }));
            }
            {
                let wid = widget_id.clone();
                let aid = app_id;
                let me = self.clone();
                entries.push(MenuEntry::action("このランチャーから非表示", move || {
                    let mut next = load_launcher_config(&wid);
                    if !next.hidden_apps.iter().any(|h| h.eq_ignore_ascii_case(&aid)) {
                        next.hidden_apps.push(aid.clone());
                    }
                    save_launcher_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                }));
            }
            entries.push(MenuEntry::Separator);
        }

        let set_size = |new_size: &'static str| {
            let me = self.clone();
            let wid = widget_id.clone();
            move || {
                let mut lay = load_widget_layout();
                let zones = load_world_zones();
                let auto_align = me.widget_auto_align();
                if resize_widget_in_layout(&mut lay, &wid, new_size, auto_align, mw, mh, dock_fixed)
                {
                    let _ = save_widget_layout(&lay);
                    (me.inner.on_widgets_updated)(lay, zones, load_stock_symbols());
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let set_custom_size = |target_w: f64, target_h: f64| {
            let me = self.clone();
            let wid = widget_id.clone();
            move || {
                let mut lay = load_widget_layout();
                let zones = load_world_zones();
                let auto_align = me.widget_auto_align();
                if resize_widget_custom_in_layout(
                    &mut lay, &wid, target_w, target_h, auto_align, mw, mh, dock_fixed,
                ) {
                    let _ = save_widget_layout(&lay);
                    (me.inner.on_widgets_updated)(lay, zones, load_stock_symbols());
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let set_rect_preset = |target_px: f64, target_py: f64, target_w: f64, target_h: f64| {
            let me = self.clone();
            let wid = widget_id.clone();
            move || {
                let mut lay = load_widget_layout();
                let zones = load_world_zones();
                let auto_align = me.widget_auto_align();
                if resize_widget_rect_in_layout(
                    &mut lay, &wid, target_px, target_py, target_w, target_h, auto_align, mw, mh,
                    dock_fixed,
                ) {
                    let _ = save_widget_layout(&lay);
                    (me.inner.on_widgets_updated)(lay, zones, load_stock_symbols());
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let is_custom_near = |tw: f64, th: f64| {
            cur_size == "custom" && (card_w - tw).abs() < 2.0 && (card_h - th).abs() < 2.0
        };
        let mut size_items = vec![
            MenuEntry::action_with_opts("小 (168×168)", None, cur_size == "small", true, false, set_size("small")),
            MenuEntry::action_with_opts("中・横長 (352×168)", None, cur_size == "medium", true, false, set_size("medium")),
            MenuEntry::action_with_opts("大 (352×352)", None, cur_size == "large", true, false, set_size("large")),
            MenuEntry::action_with_opts("ワイド (640×360)", None, is_custom_near(640.0, 360.0), true, false, set_custom_size(640.0, 360.0)),
            MenuEntry::action_with_opts("縦長バー (184×536)", None, is_custom_near(184.0, 536.0), true, false, set_custom_size(184.0, 536.0)),
            MenuEntry::action_with_opts("横長バー (720×120)", None, is_custom_near(720.0, 120.0), true, false, set_custom_size(720.0, 120.0)),
            MenuEntry::Separator,
            MenuEntry::action(
                "画面の幅いっぱいに広げる",
                set_rect_preset(area.left, cur_py, area.usable_w, card_h),
            ),
            MenuEntry::action(
                "画面の高さいっぱいに広げる",
                set_rect_preset(cur_px, area.top, card_w, area.usable_h),
            ),
            MenuEntry::action_with_opts("全範囲 (最大)", None, cur_size == "full", true, false, set_size("full")),
        ];
        if cur_size == "custom" {
            size_items.push(MenuEntry::Separator);
            size_items.push(MenuEntry::action_with_opts(
                format!("カスタム ({}×{})", card_w.round() as i32, card_h.round() as i32),
                None,
                true,
                false,
                false,
                || {},
            ));
        }
        {
            let me_ed = self.clone();
            let mon_idx_ed = host.monitor_index;
            let wid_ed = widget_id.clone();
            size_items.push(MenuEntry::Separator);
            size_items.push(MenuEntry::action("サイズを数値・スライダーで調整…", move || {
                me_ed.inner.widget_editor.open_with_monitors_focusing(
                    mon_idx_ed,
                    me_ed.collect_editor_monitors(),
                    Some(&wid_ed),
                );
            }));
        }
        entries.push(MenuEntry::submenu("枠のサイズ", true, size_items));

        // Frequently used auto-ordering toggle
        {
            let wid = widget_id.clone();
            let is_freq = cfg.arrange_mode == LauncherArrangeMode::FrequentlyUsed;
            let me = self.clone();
            entries.push(MenuEntry::action_with_opts(
                "よく使うアプリを自動配列",
                None,
                is_freq,
                true,
                false,
                move || {
                    let mut next = load_launcher_config(&wid);
                    next.arrange_mode = if is_freq {
                        LauncherArrangeMode::Manual
                    } else {
                        LauncherArrangeMode::FrequentlyUsed
                    };
                    next.current_page = 0;
                    save_launcher_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }

        // Alphabetical / Japanese gojuon auto-ordering toggle
        {
            let wid = widget_id.clone();
            let is_alpha = cfg.arrange_mode == LauncherArrangeMode::Alphabetical;
            let me = self.clone();
            entries.push(MenuEntry::action_with_opts(
                "アルファベット・あいうえお順で自動配列",
                None,
                is_alpha,
                true,
                false,
                move || {
                    let mut next = load_launcher_config(&wid);
                    next.arrange_mode = if is_alpha {
                        LauncherArrangeMode::Manual
                    } else {
                        LauncherArrangeMode::Alphabetical
                    };
                    next.current_page = 0;
                    save_launcher_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }

        // Continuous auto-arrange toggle (pack vs free cells)
        {
            let wid = widget_id.clone();
            let auto_arr = cfg.auto_arrange;
            let me = self.clone();
            entries.push(MenuEntry::action_with_opts(
                "アイコンを自動整列モード",
                None,
                auto_arr,
                true,
                false,
                move || {
                    let mut next = load_launcher_config(&wid);
                    next.auto_arrange = !auto_arr;
                    if next.auto_arrange {
                        next.custom_slots.clear();
                    }
                    save_launcher_config(&wid, &next);
                    me.inner.widget_editor.refresh_if_visible();
                },
            ));
        }

        // One-shot auto-arrange
        {
            let wid = widget_id.clone();
            let me = self.clone();
            entries.push(MenuEntry::action("今すぐ自動整列", move || {
                let mut next = load_launcher_config(&wid);
                let apps = list_launcher_apps();
                let scores = load_usage_scores();
                let (_, placed) =
                    compute_responsive_layout(&apps, &next, card_w, card_h, &scores, &[]);
                auto_arrange_now(&mut next, &placed);
                save_launcher_config(&wid, &next);
                me.inner.widget_editor.refresh_if_visible();
            }));
        }

        // Sort submenu
        {
            let wid_n = widget_id.clone();
            let me_n = self.clone();
            let wid_u = widget_id.clone();
            let me_u = self.clone();
            let wid_a = widget_id.clone();
            let me_a = self.clone();
            let wid_f = widget_id.clone();
            let me_f = self.clone();
            let wid_m = widget_id.clone();
            let me_m = self.clone();
            let is_alpha = cfg.arrange_mode == LauncherArrangeMode::Alphabetical;
            let is_freq = cfg.arrange_mode == LauncherArrangeMode::FrequentlyUsed;
            let is_manual = cfg.arrange_mode == LauncherArrangeMode::Manual;
            entries.push(MenuEntry::submenu(
                "並び替え",
                true,
                vec![
                    MenuEntry::action("アルファベット・あいうえお順 (1回整列)", move || {
                        let mut next = load_launcher_config(&wid_n);
                        let apps = list_launcher_apps();
                        let scores = load_usage_scores();
                        sort_apps_once(&mut next, &apps, &scores, &[], false);
                        save_launcher_config(&wid_n, &next);
                        me_n.inner.widget_editor.refresh_if_visible();
                    }),
                    MenuEntry::action("よく使う順 (1回整列)", move || {
                        let mut next = load_launcher_config(&wid_u);
                        let apps = list_launcher_apps();
                        let scores = load_usage_scores();
                        let favs = ringo_ipc::read_ringo_settings().favorite_apps;
                        sort_apps_once(&mut next, &apps, &scores, &favs, true);
                        save_launcher_config(&wid_u, &next);
                        me_u.inner.widget_editor.refresh_if_visible();
                    }),
                    MenuEntry::Separator,
                    MenuEntry::action_with_opts(
                        "アルファベット・あいうえお順 (自動)",
                        None,
                        is_alpha,
                        true,
                        false,
                        move || {
                            let mut next = load_launcher_config(&wid_a);
                            next.arrange_mode = if is_alpha {
                                LauncherArrangeMode::Manual
                            } else {
                                LauncherArrangeMode::Alphabetical
                            };
                            next.current_page = 0;
                            save_launcher_config(&wid_a, &next);
                            me_a.inner.widget_editor.refresh_if_visible();
                        },
                    ),
                    MenuEntry::action_with_opts(
                        "よく使う順 (自動)",
                        None,
                        is_freq,
                        true,
                        false,
                        move || {
                            let mut next = load_launcher_config(&wid_f);
                            next.arrange_mode = if is_freq {
                                LauncherArrangeMode::Manual
                            } else {
                                LauncherArrangeMode::FrequentlyUsed
                            };
                            next.current_page = 0;
                            save_launcher_config(&wid_f, &next);
                            me_f.inner.widget_editor.refresh_if_visible();
                        },
                    ),
                    MenuEntry::action_with_opts(
                        "手動配列",
                        None,
                        is_manual,
                        true,
                        false,
                        move || {
                            let mut next = load_launcher_config(&wid_m);
                            next.arrange_mode = LauncherArrangeMode::Manual;
                            save_launcher_config(&wid_m, &next);
                            me_m.inner.widget_editor.refresh_if_visible();
                        },
                    ),
                ],
            ));
        }

        // Scope submenu
        {
            let is_top = cfg.scope == LauncherAppScope::TopFitOnly;
            let hidden_count = cfg.hidden_apps.len();
            let wid_all = widget_id.clone();
            let me_all = self.clone();
            let wid_top = widget_id.clone();
            let me_top = self.clone();
            let wid_res = widget_id.clone();
            let me_res = self.clone();
            entries.push(MenuEntry::submenu(
                "表示範囲",
                true,
                vec![
                    MenuEntry::action_with_opts(
                        "すべてのアプリ (ページ送り)",
                        None,
                        !is_top,
                        true,
                        false,
                        move || {
                            let mut next = load_launcher_config(&wid_all);
                            next.scope = LauncherAppScope::AllApps;
                            save_launcher_config(&wid_all, &next);
                            me_all.inner.widget_editor.refresh_if_visible();
                        },
                    ),
                    MenuEntry::action_with_opts(
                        "枠内に収まる上位のみ",
                        None,
                        is_top,
                        true,
                        false,
                        move || {
                            let mut next = load_launcher_config(&wid_top);
                            next.scope = LauncherAppScope::TopFitOnly;
                            next.current_page = 0;
                            save_launcher_config(&wid_top, &next);
                            me_top.inner.widget_editor.refresh_if_visible();
                        },
                    ),
                    MenuEntry::Separator,
                    MenuEntry::action_with_opts(
                        if hidden_count > 0 {
                            format!("非表示アプリをすべて復元 ({hidden_count})")
                        } else {
                            "非表示アプリをすべて復元".to_string()
                        },
                        None,
                        false,
                        hidden_count > 0,
                        false,
                        move || {
                            let mut next = load_launcher_config(&wid_res);
                            next.hidden_apps.clear();
                            save_launcher_config(&wid_res, &next);
                            me_res.inner.widget_editor.refresh_if_visible();
                        },
                    ),
                ],
            ));
        }

        self.append_common_widget_menu_entries(&host, monitor_name, &widget_id, &mut entries);

        let me_reopen = self.clone();
        let h_reopen = host.clone();
        self.inner.menu_overlay.open(
            &host.monitor,
            host.mon_w.get(),
            host.mon_h.get(),
            click_x,
            click_y,
            entries,
            Some(Rc::new(move |nx, ny| {
                me_reopen.open_context_menu_at(&h_reopen, nx, ny);
            })),
        );
    }

    fn append_common_widget_menu_entries(
        &self,
        host: &Rc<MonitorHost>,
        monitor_name: &str,
        widget_id: &str,
        entries: &mut Vec<MenuEntry>,
    ) {
        let me_edit = self.clone();
        let h_edit = host.clone();
        let me_align = self.clone();
        let mon_align = monitor_name.to_string();
        let auto_align_checked = self.widget_auto_align();
        let me_tog = self.clone();
        let mon_tog = monitor_name.to_string();
        let me_rm = self.clone();
        let wid_rm = widget_id.to_string();
        let cur_style = self.widget_style();
        let is_pixel_style = ringo_common::widget_style::is_pixel_art(&cur_style);
        let me_style_def = self.clone();
        let me_style_pix = self.clone();

        entries.extend([
            MenuEntry::submenu(
                "デザイン",
                true,
                vec![
                    MenuEntry::action_with_opts(
                        "デフォルト",
                        None,
                        !is_pixel_style,
                        true,
                        false,
                        move || me_style_def.set_widget_style(ringo_common::widget_style::DEFAULT),
                    ),
                    MenuEntry::action_with_opts(
                        "ピクセルアート",
                        None,
                        is_pixel_style,
                        true,
                        false,
                        move || {
                            me_style_pix.set_widget_style(ringo_common::widget_style::PIXEL_ART)
                        },
                    ),
                ],
            ),
            MenuEntry::Separator,
            {
                let me_this = self.clone();
                let h_this = host.clone();
                let wid_this = widget_id.to_string();
                MenuEntry::action("このウィジェットを設定…", move || {
                    me_this.inner.widget_editor.open_with_monitors_focusing(
                        h_this.monitor_index,
                        me_this.collect_editor_monitors(),
                        Some(&wid_this),
                    );
                })
            },
            MenuEntry::action("ウィジェットを編集…", move || {
                me_edit.inner.widget_editor.open_with_monitors(
                    h_edit.monitor_index,
                    me_edit.collect_editor_monitors(),
                );
            }),
            MenuEntry::action("ウィジェットを自動整列", move || {
                me_align.align_widgets_on_monitor(&mon_align);
            }),
            MenuEntry::action_with_opts(
                "グリッドに自動整列",
                None,
                auto_align_checked,
                true,
                false,
                move || {
                    me_tog.set_widget_auto_align_on(!auto_align_checked, Some(&mon_tog));
                },
            ),
        ]);

        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::action_with_opts(
            "ウィジェットを削除",
            None,
            false,
            true,
            true,
            move || {
                let mut layout = load_widget_layout();
                let zones = load_world_zones();
                layout.retain(|w| w.id != wid_rm);
                delete_launcher_config(&wid_rm);
                delete_memory_graph_config(&wid_rm);
                delete_ipod_config(&wid_rm);
                let _ = save_widget_layout(&layout);
                (me_rm.inner.on_widgets_updated)(layout, zones, load_stock_symbols());
                me_rm.inner.widget_editor.refresh_if_visible();
            },
        ));
    }

    fn open_context_menu_at(&self, host: &Rc<MonitorHost>, x: f64, y: f64) {
        // Check desktop widget cards first (they sit visually above desktop icons).
        let wmeta = host.widget_meta.borrow().clone();
        for (wid, wsz, wx, wy, ww, wh) in &wmeta {
            if x >= *wx && x <= *wx + *ww && y >= *wy && y <= *wy + *wh {
                let mon_name = self
                    .inner
                    .hosts
                    .borrow()
                    .iter()
                    .find(|(_, h)| Rc::ptr_eq(h, host))
                    .map(|(k, _)| k.clone());
                if let Some(mname) = mon_name {
                    self.open_widget_context_menu(&mname, wid.clone(), wsz.clone(), x, y);
                    return;
                }
            }
        }
        {
            let placed = host.placed_nodes.borrow().clone();
            for p in &placed {
                if x >= p.x && x <= p.x + p.width && y >= p.y && y <= p.y + p.height {
                    match &p.node {
                        DesktopDisplayNode::Single(item) => {
                            if !self.inner.selected_ids.borrow().contains(&item.id) {
                                self.inner.selected_ids.borrow_mut().clear();
                                self.inner.selected_ids.borrow_mut().insert(item.id.clone());
                                self.sync_selection_css();
                            }
                            self.open_item_menu(host, item.clone(), x, y);
                            return;
                        }
                        DesktopDisplayNode::Stack { id, title, expanded, .. } => {
                            self.open_stack_menu(host, id.clone(), title.clone(), *expanded, x, y);
                            return;
                        }
                    }
                }
            }
        }
        self.open_desktop_menu(host, x, y);
    }

    /// Builds and opens the authentic macOS Desktop Right-Click Context Menu.
    fn open_desktop_menu(&self, host: &Rc<MonitorHost>, x: f64, y: f64) {
        let st = self.inner.settings.borrow().clone();
        let paste_kind = detect_clipboard_paste_kind();
        let mut entries: Vec<MenuEntry> = Vec::new();

        // 1. 新規フォルダ (New Folder)
        {
            let me = self.clone();
            let h = host.clone();
            entries.push(MenuEntry::action_with_opts(
                "新規フォルダ",
                Some("⇧⌘N"),
                false,
                true,
                false,
                move || me.do_new_folder(&h),
            ));
        }

        entries.push(MenuEntry::Separator);

        // 2. 情報を見る (Get Info for Desktop)
        {
            let me = self.clone();
            let h = host.clone();
            entries.push(MenuEntry::action_with_opts(
                "情報を見る",
                Some("⌘I"),
                false,
                true,
                false,
                move || {
                    if let Some(ref dir) = me.inner.desktop_dir {
                        me.do_get_info(&h, dir);
                    }
                },
            ));
        }

        // 3. 壁紙を変更… (Change Wallpaper…)
        entries.push(MenuEntry::action("壁紙を変更…", || {
            launch_system_settings_panel("appearance");
        }));

        // 4. ウィジェットを編集… (Edit Widgets…)
        {
            let me = self.clone();
            let h = host.clone();
            entries.push(MenuEntry::action("ウィジェットを編集…", move || {
                me.inner
                    .widget_editor
                    .open_with_monitors(h.monitor_index, me.collect_editor_monitors());
            }));
        }

        // 4b. ウィジェットを自動整列 (Auto-Arrange Widgets)
        {
            let me = self.clone();
            let mon_name = self
                .inner
                .hosts
                .borrow()
                .iter()
                .find(|(_, h)| Rc::ptr_eq(h, host))
                .map(|(k, _)| k.clone());
            let has_widgets = !host.widget_meta.borrow().is_empty();
            entries.push(MenuEntry::action_with_opts(
                "ウィジェットを自動整列",
                None,
                false,
                has_widgets && mon_name.is_some(),
                false,
                move || {
                    if let Some(ref mname) = mon_name {
                        me.align_widgets_on_monitor(mname);
                    }
                },
            ));
        }

        // 4c. ウィジェットをグリッドに自動整列 (Auto-Align Widgets to Grid)
        {
            let me = self.clone();
            let checked = self.widget_auto_align();
            let mon_name = self
                .inner
                .hosts
                .borrow()
                .iter()
                .find(|(_, h)| Rc::ptr_eq(h, host))
                .map(|(k, _)| k.clone());
            entries.push(MenuEntry::action_with_opts(
                "ウィジェットをグリッドに自動整列",
                None,
                checked,
                true,
                false,
                move || {
                    me.set_widget_auto_align_on(!checked, mon_name.as_deref());
                },
            ));
        }

        entries.push(MenuEntry::Separator);

        // 5. スタックを使用 (Use Stacks)
        {
            let me = self.clone();
            entries.push(MenuEntry::action_with_opts(
                "スタックを使用",
                None,
                st.use_stacks,
                true,
                false,
                move || {
                    {
                        let mut s = me.inner.settings.borrow_mut();
                        s.use_stacks = !s.use_stacks;
                        s.save();
                    }
                    me.reload_and_render();
                },
            ));
        }

        // 6. スタックのグループ分け ▸ (Group Stacks By ▸)
        entries.push(self.build_stack_group_submenu(&st));

        // 7. 表示順序 ▸ (Sort By ▸)
        entries.push(self.build_sort_by_submenu(&st));

        // 8. 整頓 (Clean Up) — snaps icons cleanly to the grid
        {
            let me = self.clone();
            let h = host.clone();
            entries.push(MenuEntry::action_with_opts(
                "整頓",
                None,
                false,
                !st.use_stacks,
                false,
                move || me.do_clean_up(&h, None),
            ));
        }

        // 9. 整頓の順序 ▸ (Clean Up By ▸)
        {
            let clean_modes = [
                SortMode::Name,
                SortMode::Kind,
                SortMode::DateModified,
                SortMode::DateCreated,
                SortMode::Size,
            ];
            let sub_items: Vec<MenuEntry> = clean_modes
                .iter()
                .map(|&mode| {
                    let me = self.clone();
                    let h = host.clone();
                    MenuEntry::action(mode.label_ja(), move || me.do_clean_up(&h, Some(mode)))
                })
                .collect();
            entries.push(MenuEntry::submenu("整頓の順序", !st.use_stacks, sub_items));
        }

        // 10. 表示オプションを表示 (Show View Options)
        {
            let me = self.clone();
            let h = host.clone();
            entries.push(MenuEntry::action_with_opts(
                "表示オプションを表示",
                Some("⌘J"),
                false,
                true,
                false,
                move || {
                    me.inner
                        .view_options
                        .open(&h.monitor, h.mon_w.get(), h.mon_h.get());
                },
            ));
        }

        entries.push(MenuEntry::Separator);

        // 11. 項目をペースト (Paste Item)
        {
            let (paste_label, paste_enabled) = match paste_kind {
                ClipboardPasteKind::Files => ("項目をペースト", true),
                ClipboardPasteKind::Image => ("画像をペースト", true),
                ClipboardPasteKind::Text => ("テキストをペースト", true),
                ClipboardPasteKind::Empty => ("項目をペースト", false),
            };
            let me = self.clone();
            entries.push(MenuEntry::action_with_opts(
                paste_label,
                Some("⌘V"),
                false,
                paste_enabled,
                false,
                move || me.do_paste(),
            ));
        }

        entries.push(MenuEntry::Separator);

        // 12. Ringo Desktop power shortcuts (Open Spotlight, New Text File, Open in Files(RS), Open in Terminal, Display Settings)
        entries.push(build_spotlight_menu_entry(launch_spotlight));
        {
            let me = self.clone();
            let h = host.clone();
            entries.push(MenuEntry::action("新規テキストファイル", move || {
                me.do_new_text_file(&h);
            }));
        }
        {
            let dir_opt = self.inner.desktop_dir.clone();
            entries.push(MenuEntry::action("Files(RS)で開く", move || {
                if let Some(ref dir) = dir_opt {
                    let s = dir.to_string_lossy();
                    crate::sysinfo::spawn_detached_app("files-rs", &[s.as_ref()]);
                }
            }));
        }
        {
            let dir_opt = self.inner.desktop_dir.clone();
            entries.push(MenuEntry::action("ターミナルで開く", move || {
                if let Some(ref dir) = dir_opt {
                    launch_terminal_in(dir);
                }
            }));
        }
        entries.push(MenuEntry::action("ディスプレイ設定…", || {
            launch_system_settings_panel("display");
        }));

        let me_reopen = self.clone();
        let h_reopen = host.clone();
        self.inner.menu_overlay.open(
            &host.monitor,
            host.mon_w.get(),
            host.mon_h.get(),
            x,
            y,
            entries,
            Some(Rc::new(move |nx, ny| {
                me_reopen.open_context_menu_at(&h_reopen, nx, ny);
            })),
        );
    }

    fn build_stack_group_submenu(&self, st: &DesktopViewSettings) -> MenuEntry {
        let children: Vec<MenuEntry> = StackGroupBy::ALL
            .iter()
            .map(|&group| {
                let me = self.clone();
                let checked = st.use_stacks && st.stack_group_by == group;
                MenuEntry::action_with_opts(group.label_ja(), None, checked, true, false, move || {
                    {
                        let mut s = me.inner.settings.borrow_mut();
                        s.stack_group_by = group;
                        s.use_stacks = true;
                        s.save();
                    }
                    me.reload_and_render();
                })
            })
            .collect();
        MenuEntry::submenu("スタックのグループ分け", true, children)
    }

    fn build_sort_by_submenu(&self, st: &DesktopViewSettings) -> MenuEntry {
        let make_mode = |mode: SortMode| {
            let me = self.clone();
            let checked = !st.use_stacks && st.sort_by == mode;
            MenuEntry::action_with_opts(mode.label_ja(), None, checked, true, false, move || {
                {
                    let mut s = me.inner.settings.borrow_mut();
                    s.sort_by = mode;
                    s.use_stacks = false;
                    s.save();
                }
                me.reload_and_render();
            })
        };

        let children = vec![
            make_mode(SortMode::None),
            make_mode(SortMode::SnapToGrid),
            MenuEntry::Separator,
            make_mode(SortMode::Name),
            make_mode(SortMode::Kind),
            make_mode(SortMode::DateLastOpened),
            make_mode(SortMode::DateAdded),
            make_mode(SortMode::DateModified),
            make_mode(SortMode::DateCreated),
            make_mode(SortMode::Size),
        ];
        MenuEntry::submenu("表示順序", true, children)
    }

    /// Builds and opens the macOS File / Folder Context Menu when right-clicking a desktop item.
    fn open_item_menu(&self, host: &Rc<MonitorHost>, item: DesktopItem, x: f64, y: f64) {
        let selected_items = self.selected_items();
        let sel_count = selected_items.len().max(1);
        let normal_paths: Vec<PathBuf> = selected_items
            .iter()
            .filter(|i| !i.is_special())
            .filter_map(|i| i.path.clone())
            .collect();

        let mut entries: Vec<MenuEntry> = Vec::new();

        // 1. 開く (Open)
        {
            let to_open = if selected_items.is_empty() {
                vec![item.clone()]
            } else {
                selected_items.clone()
            };
            entries.push(MenuEntry::action_with_opts(
                if sel_count > 1 { "すべて開く" } else { "開く" },
                Some("⌘O"),
                false,
                true,
                false,
                move || {
                    for it in &to_open {
                        open_desktop_item(it);
                    }
                },
            ));
        }

        // 2. このアプリケーションで開く ▸ (Open With ▸)
        if !item.is_special() && !item.is_dir {
            let apps = gio::AppInfo::all_for_type(&item.mime_type);
            let default_id = gio::AppInfo::default_for_type(&item.mime_type, false)
                .and_then(|a| a.id().map(|s| s.to_string()));
            let mut app_entries: Vec<MenuEntry> = Vec::new();
            for app_info in apps.into_iter().take(10) {
                let is_def = default_id.as_deref() == app_info.id().as_deref();
                let name = if is_def {
                    format!("{} (デフォルト)", app_info.display_name())
                } else {
                    app_info.display_name().to_string()
                };
                let uri = item.uri.clone();
                app_entries.push(MenuEntry::action(name, move || {
                    let _ = app_info.launch_uris(&[uri.as_str()], gio::AppLaunchContext::NONE);
                }));
            }
            if !app_entries.is_empty() {
                entries.push(MenuEntry::submenu("このアプリケーションで開く", true, app_entries));
            }
        }

        entries.push(MenuEntry::Separator);

        // 3. Special Trash action: Empty Trash (runs on background thread)
        if item.special == SpecialItemKind::Trash {
            let me = self.clone();
            entries.push(MenuEntry::action_with_opts(
                "ゴミ箱を空にする",
                None,
                false,
                true,
                true,
                move || {
                    let (tx, rx) = std::sync::mpsc::channel::<()>();
                    std::thread::Builder::new()
                        .name("ringo-empty-trash".to_string())
                        .spawn(move || {
                            empty_trash_now();
                            let _ = tx.send(());
                        })
                        .ok();
                    let me_done = me.clone();
                    glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                        Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            me_done.queue_reload();
                            glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    });
                },
            ));
            entries.push(MenuEntry::Separator);
        }

        // 4. ゴミ箱に入れる (Move to Trash)
        if !normal_paths.is_empty() {
            let me = self.clone();
            let paths = normal_paths.clone();
            entries.push(MenuEntry::action_with_opts(
                "ゴミ箱に入れる",
                Some("⌘⌫"),
                false,
                true,
                true,
                move || {
                    if let Err(err) = trash_paths(&paths) {
                        send_desktop_notification("ゴミ箱へ移動できませんでした", &err);
                    }
                    me.clear_selection_and_redraw();
                    me.queue_reload();
                },
            ));
            entries.push(MenuEntry::Separator);
        }

        // 5. 情報を見る (Get Info)
        if let Some(ref p) = item.path {
            let me = self.clone();
            let h = host.clone();
            let p_info = p.clone();
            entries.push(MenuEntry::action_with_opts(
                "情報を見る",
                Some("⌘I"),
                false,
                true,
                false,
                move || me.do_get_info(&h, &p_info),
            ));
        }

        // 6. 名称変更 (Rename)
        if !item.is_special() && sel_count == 1 {
            if let Some(ref p) = item.path {
                let me = self.clone();
                let h = host.clone();
                let p_ren = p.clone();
                entries.push(MenuEntry::action_with_opts(
                    "名称変更",
                    Some("Return"),
                    false,
                    true,
                    false,
                    move || me.do_rename(&h, p_ren.clone()),
                ));
            }
        }

        // 7. 圧縮 / 展開 / 複製 / クイックルック
        if !normal_paths.is_empty() {
            let compress_lbl = if normal_paths.len() == 1 {
                format!("「{}」を圧縮", item.display_name)
            } else {
                format!("{} 項目を圧縮", normal_paths.len())
            };
            let me_cmp = self.clone();
            let p_cmp = normal_paths.clone();
            entries.push(MenuEntry::action(compress_lbl, move || {
                if let Some(dir) = me_cmp.inner.desktop_dir.clone() {
                    let paths = p_cmp.clone();
                    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
                    std::thread::Builder::new()
                        .name("ringo-desktop-compress".to_string())
                        .spawn(move || {
                            let res = compress_paths(&dir, &paths).map(|_| ());
                            let _ = tx.send(res);
                        })
                        .ok();
                    let me_done = me_cmp.clone();
                    glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                        Ok(Ok(())) => {
                            me_done.queue_reload();
                            glib::ControlFlow::Break
                        }
                        Ok(Err(err)) => {
                            send_desktop_notification("圧縮に失敗しました", &err);
                            glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                        Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    });
                }
            }));

            if normal_paths.len() == 1 && is_archive_path(&normal_paths[0]) {
                let me_ext = self.clone();
                let arch = normal_paths[0].clone();
                entries.push(MenuEntry::action("ここに展開", move || {
                    if let Some(dir) = me_ext.inner.desktop_dir.clone() {
                        let arch_bg = arch.clone();
                        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
                        std::thread::Builder::new()
                            .name("ringo-desktop-extract".to_string())
                            .spawn(move || {
                                let res = extract_archive(&dir, &arch_bg).map(|_| ());
                                let _ = tx.send(res);
                            })
                            .ok();
                        let me_done = me_ext.clone();
                        glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                            Ok(Ok(())) => {
                                me_done.queue_reload();
                                glib::ControlFlow::Break
                            }
                            Ok(Err(err)) => {
                                send_desktop_notification("展開に失敗しました", &err);
                                glib::ControlFlow::Break
                            }
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                        });
                    }
                }));
            }

            let me_dup = self.clone();
            let p_dup = normal_paths.clone();
            entries.push(MenuEntry::action_with_opts(
                "複製",
                Some("⌘D"),
                false,
                true,
                false,
                move || {
                    let paths = p_dup.clone();
                    let (tx, rx) = std::sync::mpsc::channel::<Vec<String>>();
                    std::thread::Builder::new()
                        .name("ringo-desktop-dup".to_string())
                        .spawn(move || {
                            let mut errs = Vec::new();
                            for p in &paths {
                                if let Err(err) = duplicate_item(p) {
                                    errs.push(err);
                                }
                            }
                            let _ = tx.send(errs);
                        })
                        .ok();
                    let me_done = me_dup.clone();
                    glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                        Ok(errs) => {
                            for err in errs {
                                send_desktop_notification("複製に失敗しました", &err);
                            }
                            me_done.queue_reload();
                            glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                        Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    });
                },
            ));

            if sel_count == 1 && !item.is_dir {
                let uri_ql = item.uri.clone();
                entries.push(MenuEntry::action_with_opts(
                    "クイックルック",
                    Some("Space"),
                    false,
                    true,
                    false,
                    move || trigger_quick_look(&uri_ql),
                ));
            }

            entries.push(MenuEntry::Separator);

            // 8. コピー / パス名をコピー / Files(RS)で表示 / フォルダをターミナルで開く
            let p_copy = normal_paths.clone();
            entries.push(MenuEntry::action_with_opts(
                "コピー",
                Some("⌘C"),
                false,
                true,
                false,
                move || copy_paths_to_clipboard(&p_copy, false),
            ));

            if let Some(ref p) = item.path {
                let path_str = p.display().to_string();
                entries.push(MenuEntry::action("パス名をコピー", move || {
                    if let Some(d) = gdk::Display::default() {
                        d.clipboard().set_text(&path_str);
                    }
                }));

                let p_sel = p.clone();
                entries.push(MenuEntry::action("Files(RS)で表示", move || {
                    let s = p_sel.to_string_lossy();
                    crate::sysinfo::spawn_detached_app("files-rs", &["--select", s.as_ref()]);
                }));

                if item.is_dir {
                    let p_term = p.clone();
                    entries.push(MenuEntry::action("フォルダをターミナルで開く", move || {
                        launch_terminal_in(&p_term);
                    }));
                }
            }
        }

        let me_reopen = self.clone();
        let h_reopen = host.clone();
        self.inner.menu_overlay.open(
            &host.monitor,
            host.mon_w.get(),
            host.mon_h.get(),
            x,
            y,
            entries,
            Some(Rc::new(move |nx, ny| {
                me_reopen.open_context_menu_at(&h_reopen, nx, ny);
            })),
        );
    }

    fn open_stack_menu(
        &self,
        host: &Rc<MonitorHost>,
        stack_id: String,
        title: String,
        expanded: bool,
        x: f64,
        y: f64,
    ) {
        let st = self.inner.settings.borrow().clone();
        let me_tog = self.clone();
        let sid = stack_id.clone();
        let me_off = self.clone();

        let entries = vec![
            MenuEntry::action(
                if expanded {
                    format!("「{title}」スタックを折りたたむ")
                } else {
                    format!("「{title}」スタックを展開")
                },
                move || {
                    let mut exp = me_tog.inner.expanded_stacks.borrow_mut();
                    if !exp.remove(&sid) {
                        exp.insert(sid.clone());
                    }
                    drop(exp);
                    me_tog.reload_and_render();
                },
            ),
            MenuEntry::Separator,
            self.build_stack_group_submenu(&st),
            MenuEntry::action_with_opts("スタックを使用", None, st.use_stacks, true, false, move || {
                {
                    let mut s = me_off.inner.settings.borrow_mut();
                    s.use_stacks = false;
                    s.save();
                }
                me_off.reload_and_render();
            }),
        ];

        let me_reopen = self.clone();
        let h_reopen = host.clone();
        self.inner.menu_overlay.open(
            &host.monitor,
            host.mon_w.get(),
            host.mon_h.get(),
            x,
            y,
            entries,
            Some(Rc::new(move |nx, ny| {
                me_reopen.open_context_menu_at(&h_reopen, nx, ny);
            })),
        );
    }

    fn do_new_folder(&self, host: &Rc<MonitorHost>) {
        let Some(ref dir) = self.inner.desktop_dir else {
            send_desktop_notification("新規フォルダを作成できません", "デスクトップディレクトリが未設定です");
            return;
        };
        match create_new_folder(dir) {
            Ok(created) => {
                self.reload_and_render();
                if let Some(fname) = created.file_name().and_then(|s| s.to_str()) {
                    self.inner.selected_ids.borrow_mut().clear();
                    self.inner
                        .selected_ids
                        .borrow_mut()
                        .insert(format!("file:{fname}"));
                    self.sync_selection_css();
                }
                self.do_rename(host, created);
            }
            Err(err) => {
                send_desktop_notification("新規フォルダを作成できませんでした", &err.to_string());
            }
        }
    }

    fn do_new_text_file(&self, host: &Rc<MonitorHost>) {
        let Some(ref dir) = self.inner.desktop_dir else {
            send_desktop_notification("ファイルを作成できません", "デスクトップディレクトリが未設定です");
            return;
        };
        match create_unique_file(dir, "名称未設定", "txt", b"") {
            Ok(created) => {
                self.reload_and_render();
                self.do_rename(host, created);
            }
            Err(err) => {
                send_desktop_notification("ファイルを作成できませんでした", &err.to_string());
            }
        }
    }

    fn do_rename(&self, host: &Rc<MonitorHost>, path: PathBuf) {
        let me = self.clone();
        let old_id = path
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| format!("file:{s}"));
        self.inner.rename_dialog.open(
            &host.monitor,
            path,
            Rc::new(move |new_path| {
                if let Some(fname) = new_path.file_name().and_then(|s| s.to_str()) {
                    let new_id = format!("file:{fname}");
                    if let Some(ref oid) = old_id {
                        let mut s = me.inner.settings.borrow_mut();
                        if migrate_custom_position_on_rename(&mut s, oid, &new_id) {
                            s.save();
                        }
                    }
                    me.inner.selected_ids.borrow_mut().clear();
                    me.inner
                        .selected_ids
                        .borrow_mut()
                        .insert(new_id);
                }
                me.reload_and_render();
            }),
        );
    }

    fn do_get_info(&self, host: &Rc<MonitorHost>, path: &Path) {
        let s = path.to_string_lossy();
        if crate::sysinfo::spawn_detached_app("files-rs", &["--properties", s.as_ref()]) {
            return;
        }
        self.inner.get_info_dialog.open(&host.monitor, path);
    }

    fn do_clean_up(&self, host: &Rc<MonitorHost>, by_mode: Option<SortMode>) {
        let mut items = self.inner.items_cache.borrow().clone();
        let metrics = DesktopGridMetrics::compute(
            host.mon_w.get(),
            host.mon_h.get(),
            host.dock_fixed.get(),
            &self.inner.settings.borrow(),
        );
        if let Some(mode) = by_mode {
            sort_items(&mut items, mode);
        }
        let nodes: Vec<DesktopDisplayNode> = items.into_iter().map(DesktopDisplayNode::Single).collect();
        let mut st = self.inner.settings.borrow().clone();
        st.use_stacks = false;
        st.custom_cells.clear();
        st.custom_positions.clear();
        // Temporarily lay out sequentially, then save each snapped cell as custom position.
        let placed = layout_nodes(nodes, metrics, &st, &host.widget_rects.borrow());
        {
            let mut s = self.inner.settings.borrow_mut();
            s.use_stacks = false;
            // Clean Up / Clean Up By applies a one-shot snapped grid arrangement, switching
            // out of auto-sort so the chosen arrangement visibly persists.
            s.sort_by = SortMode::SnapToGrid;
            s.custom_cells.clear();
            s.custom_positions.clear();
            for p in &placed {
                let id = p.node.id().to_string();
                s.custom_cells.insert(id.clone(), (p.col, p.row));
                s.custom_positions
                    .insert(id, metrics.cell_to_normalized(p.col, p.row));
            }
            s.save();
        }
        self.reload_and_render();
    }

    fn do_paste(&self) {
        let Some(desktop_dir) = self.inner.desktop_dir.clone() else {
            return;
        };
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let clipboard = display.clipboard();
        let formats = clipboard.formats();
        let me = self.clone();

        if formats.contain_mime_type("x-special/gnome-copied-files") {
            clipboard.read_async(
                &["x-special/gnome-copied-files"],
                glib::Priority::DEFAULT,
                gio::Cancellable::NONE,
                move |res| {
                    if let Ok((stream, _)) = res {
                        let text = read_stream_utf8(&stream);
                        if let Some((is_cut, paths)) = parse_clipboard_file_uris(&text) {
                            match paste_paths(&desktop_dir, &paths, is_cut) {
                                Ok(_) => me.queue_reload(),
                                Err(err) => send_desktop_notification("ペーストに失敗しました", &err),
                            }
                        }
                    }
                },
            );
        } else if formats.contain_mime_type("text/uri-list") {
            clipboard.read_async(
                &["text/uri-list"],
                glib::Priority::DEFAULT,
                gio::Cancellable::NONE,
                move |res| {
                    if let Ok((stream, _)) = res {
                        let text = read_stream_utf8(&stream);
                        if let Some((is_cut, paths)) = parse_clipboard_file_uris(&text) {
                            match paste_paths(&desktop_dir, &paths, is_cut) {
                                Ok(_) => me.queue_reload(),
                                Err(err) => send_desktop_notification("ペーストに失敗しました", &err),
                            }
                        }
                    }
                },
            );
        } else if formats.contains_type(gdk::Texture::static_type())
            || formats.contain_mime_type("image/png")
            || formats.contain_mime_type("image/jpeg")
        {
            clipboard.read_texture_async(gio::Cancellable::NONE, move |res| {
                if let Ok(Some(tex)) = res {
                    match create_unique_file(&desktop_dir, "クリップボード画像", "png", b"") {
                        Ok(path) => {
                            if let Err(err) = tex.save_to_png(&path) {
                                let _ = std::fs::remove_file(&path);
                                send_desktop_notification("画像の保存に失敗しました", &err.to_string());
                            } else {
                                me.queue_reload();
                            }
                        }
                        Err(err) => send_desktop_notification("画像の作成に失敗しました", &err.to_string()),
                    }
                }
            });
        } else {
            clipboard.read_text_async(gio::Cancellable::NONE, move |res| {
                if let Ok(Some(text)) = res {
                    let s = text.to_string();
                    if let Some((is_cut, paths)) = parse_clipboard_file_uris(&s) {
                        if let Err(err) = paste_paths(&desktop_dir, &paths, is_cut) {
                            send_desktop_notification("ペーストに失敗しました", &err);
                        } else {
                            me.queue_reload();
                        }
                    } else if !s.is_empty() {
                        match create_unique_file(&desktop_dir, "クリップボード", "txt", s.as_bytes()) {
                            Ok(_) => me.queue_reload(),
                            Err(err) => send_desktop_notification("ペーストに失敗しました", &err.to_string()),
                        }
                    }
                }
            });
        }
    }

    fn handle_external_drop(
        &self,
        host: &Rc<MonitorHost>,
        val: &glib::Value,
        is_move: bool,
        drop_x: f64,
        drop_y: f64,
    ) -> bool {
        let Some(ref desktop_dir) = self.inner.desktop_dir else {
            return false;
        };
        let created_paths: Vec<PathBuf> = if let Ok(fl) = val.get::<gdk::FileList>() {
            let paths: Vec<PathBuf> = fl.files().iter().filter_map(|f| f.path()).collect();
            if paths.is_empty() {
                return false;
            }
            match paste_paths(desktop_dir, &paths, is_move) {
                Ok(p) => p,
                Err(err) => {
                    send_desktop_notification("ドロップに失敗しました", &err);
                    return false;
                }
            }
        } else if let Ok(text) = val.get::<String>() {
            if let Some((_, paths)) = parse_clipboard_file_uris(&text) {
                match paste_paths(desktop_dir, &paths, is_move) {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else if !text.trim().is_empty() {
                match create_unique_file(desktop_dir, "ドロップテキスト", "txt", text.as_bytes()) {
                    Ok(p) => vec![p],
                    Err(_) => return false,
                }
            } else {
                return false;
            }
        } else {
            return false;
        };

        let new_ids: Vec<String> = created_paths
            .iter()
            .filter_map(|p| p.file_name().and_then(|s| s.to_str()))
            .map(|name| format!("file:{name}"))
            .collect();
        let assigned = if !new_ids.is_empty() {
            let placed = host.placed_nodes.borrow().clone();
            let widget_rects = host.widget_rects.borrow().clone();
            let mw = host.mon_w.get();
            let mh = host.mon_h.get();
            let dock_fixed = host.dock_fixed.get();
            let mut s = self.inner.settings.borrow_mut();
            let metrics = DesktopGridMetrics::compute(mw, mh, dock_fixed, &s);
            let ok = assign_dropped_file_positions(
                &mut s,
                &placed,
                metrics,
                &widget_rects,
                &new_ids,
                drop_x,
                drop_y,
            );
            if ok {
                s.save();
            }
            ok
        } else {
            false
        };

        if assigned {
            self.reload_and_render();
        } else {
            self.queue_reload();
        }
        true
    }

    fn handle_desktop_key(
        &self,
        host: &Rc<MonitorHost>,
        keyval: gdk::Key,
        mods: gdk::ModifierType,
    ) -> glib::Propagation {
        if keyval == gdk::Key::Escape {
            if self.inner.menu_overlay.is_open() {
                self.inner.menu_overlay.close();
                return glib::Propagation::Stop;
            }
            if !self.inner.selected_ids.borrow().is_empty() {
                self.clear_selection_and_redraw();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }

        let ctrl = mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SUPER_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);

        if ctrl && shift && (keyval == gdk::Key::n || keyval == gdk::Key::N) {
            self.do_new_folder(host);
            return glib::Propagation::Stop;
        }
        if ctrl && (keyval == gdk::Key::a || keyval == gdk::Key::A) {
            let ids: HashSet<String> = self
                .inner
                .items_cache
                .borrow()
                .iter()
                .map(|i| i.id.clone())
                .collect();
            *self.inner.selected_ids.borrow_mut() = ids;
            self.sync_selection_css();
            return glib::Propagation::Stop;
        }
        if ctrl && (keyval == gdk::Key::c || keyval == gdk::Key::C) {
            let paths: Vec<PathBuf> = self
                .selected_items()
                .into_iter()
                .filter(|i| !i.is_special())
                .filter_map(|i| i.path)
                .collect();
            if !paths.is_empty() {
                copy_paths_to_clipboard(&paths, false);
                return glib::Propagation::Stop;
            }
        }
        if ctrl && (keyval == gdk::Key::x || keyval == gdk::Key::X) {
            let paths: Vec<PathBuf> = self
                .selected_items()
                .into_iter()
                .filter(|i| !i.is_special())
                .filter_map(|i| i.path)
                .collect();
            if !paths.is_empty() {
                copy_paths_to_clipboard(&paths, true);
                return glib::Propagation::Stop;
            }
        }
        if ctrl && (keyval == gdk::Key::d || keyval == gdk::Key::D) {
            let paths: Vec<PathBuf> = self
                .selected_items()
                .into_iter()
                .filter(|i| !i.is_special())
                .filter_map(|i| i.path)
                .collect();
            if !paths.is_empty() {
                let (tx, rx) = std::sync::mpsc::channel::<Vec<String>>();
                std::thread::Builder::new()
                    .name("ringo-desktop-dup-key".to_string())
                    .spawn(move || {
                        let mut errs = Vec::new();
                        for p in &paths {
                            if let Err(err) = duplicate_item(p) {
                                errs.push(err);
                            }
                        }
                        let _ = tx.send(errs);
                    })
                    .ok();
                let me_done = self.clone();
                glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                    Ok(errs) => {
                        for err in errs {
                            send_desktop_notification("複製に失敗しました", &err);
                        }
                        me_done.queue_reload();
                        glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                    Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                });
                return glib::Propagation::Stop;
            }
        }
        if ctrl && (keyval == gdk::Key::o || keyval == gdk::Key::O) {
            let sel = self.selected_items();
            if !sel.is_empty() {
                for it in &sel {
                    open_desktop_item(it);
                }
                return glib::Propagation::Stop;
            }
        }
        if ctrl && (keyval == gdk::Key::v || keyval == gdk::Key::V) {
            self.do_paste();
            return glib::Propagation::Stop;
        }
        if ctrl && (keyval == gdk::Key::i || keyval == gdk::Key::I) {
            let sel = self.selected_items();
            if let Some(first) = sel.first().and_then(|i| i.path.as_ref()) {
                self.do_get_info(host, first);
            } else if let Some(ref dir) = self.inner.desktop_dir {
                self.do_get_info(host, dir);
            }
            return glib::Propagation::Stop;
        }
        if ctrl && (keyval == gdk::Key::j || keyval == gdk::Key::J) {
            self.inner
                .view_options
                .open(&host.monitor, host.mon_w.get(), host.mon_h.get());
            return glib::Propagation::Stop;
        }
        if keyval == gdk::Key::Delete || keyval == gdk::Key::BackSpace {
            let paths: Vec<PathBuf> = self
                .selected_items()
                .into_iter()
                .filter(|i| !i.is_special())
                .filter_map(|i| i.path)
                .collect();
            if !paths.is_empty() {
                let _ = trash_paths(&paths);
                self.clear_selection_and_redraw();
                self.queue_reload();
                return glib::Propagation::Stop;
            }
        }
        if keyval == gdk::Key::F2 || keyval == gdk::Key::Return {
            let sel = self.selected_items();
            if sel.len() == 1 && !sel[0].is_special() {
                if let Some(ref p) = sel[0].path {
                    self.do_rename(host, p.clone());
                    return glib::Propagation::Stop;
                }
            }
        }
        if keyval == gdk::Key::space {
            let sel = self.selected_items();
            if sel.len() == 1 && !sel[0].is_special() {
                trigger_quick_look(&sel[0].uri);
                return glib::Propagation::Stop;
            }
        }

        glib::Propagation::Proceed
    }

    fn selected_items(&self) -> Vec<DesktopItem> {
        let sel = self.inner.selected_ids.borrow();
        self.inner
            .items_cache
            .borrow()
            .iter()
            .filter(|i| sel.contains(&i.id))
            .cloned()
            .collect()
    }

    fn clear_selection_and_redraw(&self) {
        if self.inner.selected_ids.borrow().is_empty() {
            return;
        }
        self.inner.selected_ids.borrow_mut().clear();
        self.sync_selection_css();
    }

    /// Updates `.selected` CSS class in-place without recreating icon widgets
    /// (preserves double-click sequences and in-progress drag gestures).
    fn sync_selection_css(&self) {
        let sel = self.inner.selected_ids.borrow();
        for host in self.inner.hosts.borrow().values() {
            for (id, widget) in host.widget_by_id.borrow().iter() {
                if sel.contains(id) {
                    widget.add_css_class("selected");
                } else {
                    widget.remove_css_class("selected");
                }
            }
        }
    }

    fn apply_rubberband_selection(&self, host: &Rc<MonitorHost>, rb: RubberBand) {
        let rx1 = rb.init_x.min(rb.cur_x);
        let ry1 = rb.init_y.min(rb.cur_y);
        let rx2 = rb.init_x.max(rb.cur_x);
        let ry2 = rb.init_y.max(rb.cur_y);

        let mut next_sel = HashSet::new();
        for p in host.placed_nodes.borrow().iter() {
            if let DesktopDisplayNode::Single(item) = &p.node {
                let intersects = p.x < rx2 && p.x + p.width > rx1 && p.y < ry2 && p.y + p.height > ry1;
                if intersects {
                    next_sel.insert(item.id.clone());
                }
            }
        }
        if *self.inner.selected_ids.borrow() != next_sel {
            *self.inner.selected_ids.borrow_mut() = next_sel;
            self.sync_selection_css();
        }
    }

    fn render_icons_on_host(&self, host: &Rc<MonitorHost>) {
        *host.icon_drag.borrow_mut() = None;
        // Remove previous desktop icon widgets only (widget cards remain untouched on canvas!).
        let old_icons: Vec<_> = host.icon_widgets.borrow_mut().drain(..).collect();
        for old in old_icons {
            if old.parent().is_some() {
                host.canvas.remove(&old);
            }
        }
        host.widget_by_id.borrow_mut().clear();

        let settings = self.inner.settings.borrow().clone();
        let items = self.inner.items_cache.borrow().clone();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let nodes = build_display_nodes(items, &settings, &self.inner.expanded_stacks.borrow(), now_secs);
        let metrics = DesktopGridMetrics::compute(
            host.mon_w.get(),
            host.mon_h.get(),
            host.dock_fixed.get(),
            &settings,
        );
        let placed = layout_nodes(nodes, metrics, &settings, &host.widget_rects.borrow());

        let selected = self.inner.selected_ids.borrow().clone();
        let mut new_widgets = Vec::with_capacity(placed.len());
        let mut by_id = HashMap::with_capacity(placed.len());

        // Capture first existing widget card so desktop icons always stay BELOW widget cards.
        let first_widget_card = host.canvas.first_child();

        for p in &placed {
            let widget = match &p.node {
                DesktopDisplayNode::Single(item) => {
                    self.build_single_icon_widget(host, item, p, &settings, selected.contains(&item.id))
                }
                DesktopDisplayNode::Stack {
                    id,
                    title,
                    items,
                    expanded,
                } => self.build_stack_icon_widget(host, id, title, items, *expanded, p, &settings),
            };
            host.canvas.put(&widget, p.x, p.y);
            if let Some(ref anchor) = first_widget_card {
                if anchor.parent().is_some() && *anchor != widget {
                    widget.insert_before(&host.canvas, Some(anchor));
                }
            }
            by_id.insert(p.node.id().to_string(), widget.clone());
            new_widgets.push(widget);
        }

        *host.placed_nodes.borrow_mut() = placed;
        *host.icon_widgets.borrow_mut() = new_widgets;
        *host.widget_by_id.borrow_mut() = by_id;
    }

    fn build_single_icon_widget(
        &self,
        host: &Rc<MonitorHost>,
        item: &DesktopItem,
        placed: &PlacedNode,
        settings: &DesktopViewSettings,
        is_selected: bool,
    ) -> gtk::Widget {
        let orient = match settings.label_position {
            LabelPosition::Bottom => gtk::Orientation::Vertical,
            LabelPosition::Right => gtk::Orientation::Horizontal,
        };
        let box_root = gtk::Box::new(orient, 4);
        box_root.add_css_class("ringo-desktop-icon");
        if is_selected {
            box_root.add_css_class("selected");
        }
        if settings.dark_text_labels {
            box_root.add_css_class("dark-label");
        }
        box_root.set_size_request(placed.width.round() as i32, placed.height.round() as i32);
        box_root.set_halign(gtk::Align::Center);
        box_root.set_valign(gtk::Align::Start);

        let icon_img = self.make_icon_image(item, settings);
        icon_img.set_halign(gtk::Align::Center);
        icon_img.set_valign(gtk::Align::Center);
        if item.is_symlink {
            let sym_overlay = gtk::Overlay::new();
            sym_overlay.set_halign(gtk::Align::Center);
            sym_overlay.set_child(Some(&icon_img));
            let arrow = gtk::Label::new(Some("↗"));
            arrow.add_css_class("ringo-stack-badge");
            arrow.set_halign(gtk::Align::Start);
            arrow.set_valign(gtk::Align::End);
            sym_overlay.add_overlay(&arrow);
            box_root.append(&sym_overlay);
        } else {
            box_root.append(&icon_img);
        }

        let label_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        label_col.set_valign(gtk::Align::Center);
        label_col.set_halign(if settings.label_position == LabelPosition::Right {
            gtk::Align::Start
        } else {
            gtk::Align::Center
        });

        let name_lbl = gtk::Label::new(Some(&item.display_name));
        name_lbl.add_css_class("ringo-desktop-icon-label");
        name_lbl.set_wrap(true);
        name_lbl.set_wrap_mode(pango::WrapMode::WordChar);
        name_lbl.set_lines(2);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        name_lbl.set_justify(if settings.label_position == LabelPosition::Right {
            gtk::Justification::Left
        } else {
            gtk::Justification::Center
        });
        name_lbl.set_xalign(if settings.label_position == LabelPosition::Right {
            0.0
        } else {
            0.5
        });
        // Apply live text size from View Options.
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrSize::new(settings.text_size * pango::SCALE));
        name_lbl.set_attributes(Some(&attrs));
        label_col.append(&name_lbl);

        if settings.show_item_info {
            let info_lbl = gtk::Label::new(Some(&item.info_subtitle()));
            info_lbl.add_css_class("ringo-desktop-icon-info");
            info_lbl.set_xalign(if settings.label_position == LabelPosition::Right {
                0.0
            } else {
                0.5
            });
            label_col.append(&info_lbl);
        }
        box_root.append(&label_col);

        // Left-click: select in-place (preserving double-click and drag); Double-click: open.
        let lclick = gtk::GestureClick::builder().button(1).build();
        {
            let me = self.clone();
            let it = item.clone();
            lclick.connect_pressed(move |gesture, n_press, _, _| {
                if me.inner.menu_overlay.is_open() {
                    me.inner.menu_overlay.close();
                }
                let mods = gesture.current_event_state();
                if n_press >= 2 {
                    open_desktop_item(&it);
                    return;
                }
                {
                    let mut sel = me.inner.selected_ids.borrow_mut();
                    if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK) {
                        if !sel.remove(&it.id) {
                            sel.insert(it.id.clone());
                        }
                    } else {
                        sel.clear();
                        sel.insert(it.id.clone());
                    }
                }
                me.sync_selection_css();
            });
        }
        box_root.add_controller(lclick);

        // Right-click on icon: select & open authentic macOS Item Context Menu.
        let rclick = gtk::GestureClick::builder().button(3).build();
        {
            let me = self.clone();
            let h = host.clone();
            let it = item.clone();
            let base_x = placed.x;
            let base_y = placed.y;
            rclick.connect_pressed(move |gesture, _, lx, ly| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if me.inner.selected_ids.try_borrow().is_ok_and(|s| !s.contains(&it.id)) {
                    if let Ok(mut sel) = me.inner.selected_ids.try_borrow_mut() {
                        sel.clear();
                        sel.insert(it.id.clone());
                    }
                    me.sync_selection_css();
                }
                me.open_item_menu(&h, it.clone(), base_x + lx, base_y + ly);
            });
        }
        box_root.add_controller(rclick);

        box_root.upcast()
    }

    fn build_stack_icon_widget(
        &self,
        host: &Rc<MonitorHost>,
        stack_id: &str,
        title: &str,
        items: &[DesktopItem],
        expanded: bool,
        placed: &PlacedNode,
        settings: &DesktopViewSettings,
    ) -> gtk::Widget {
        let box_root = gtk::Box::new(gtk::Orientation::Vertical, 4);
        box_root.add_css_class("ringo-desktop-icon");
        box_root.add_css_class("ringo-desktop-stack");
        if expanded {
            box_root.add_css_class("expanded");
        }
        if settings.dark_text_labels {
            box_root.add_css_class("dark-label");
        }
        box_root.set_size_request(placed.width.round() as i32, placed.height.round() as i32);

        let stack_overlay = gtk::Overlay::new();
        let icon_name = items
            .first()
            .map(|i| i.icon_name.as_str())
            .unwrap_or("folder");
        let img = gtk::Image::from_icon_name(icon_name);
        img.set_pixel_size(settings.icon_size_px);
        stack_overlay.set_child(Some(&img));

        let badge = gtk::Label::new(Some(&items.len().to_string()));
        badge.add_css_class("ringo-stack-badge");
        badge.set_halign(gtk::Align::End);
        badge.set_valign(gtk::Align::Start);
        stack_overlay.add_overlay(&badge);
        box_root.append(&stack_overlay);

        let lbl_text = if expanded {
            format!("▾ {title}")
        } else {
            title.to_string()
        };
        let lbl = gtk::Label::new(Some(&lbl_text));
        lbl.add_css_class("ringo-desktop-icon-label");
        lbl.set_justify(gtk::Justification::Center);
        box_root.append(&lbl);

        // Left-click toggles stack expansion (exact macOS behavior).
        let lclick = gtk::GestureClick::builder().button(1).build();
        {
            let me = self.clone();
            let sid = stack_id.to_string();
            lclick.connect_pressed(move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if let Ok(mut exp) = me.inner.expanded_stacks.try_borrow_mut() {
                    if !exp.remove(&sid) {
                        exp.insert(sid.clone());
                    }
                } else {
                    return;
                }
                me.reload_and_render();
            });
        }
        box_root.add_controller(lclick);

        // Right-click opens Stack context menu.
        let rclick = gtk::GestureClick::builder().button(3).build();
        {
            let me = self.clone();
            let h = host.clone();
            let sid = stack_id.to_string();
            let ttl = title.to_string();
            let base_x = placed.x;
            let base_y = placed.y;
            rclick.connect_pressed(move |gesture, _, lx, ly| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                me.open_stack_menu(&h, sid.clone(), ttl.clone(), expanded, base_x + lx, base_y + ly);
            });
        }
        box_root.add_controller(rclick);

        box_root.upcast()
    }

    pub fn trim_thumb_cache(&self, level: ringo_ipc::PressureLevel) {
        let mut cache = self.inner.thumb_cache.borrow_mut();
        match level {
            ringo_ipc::PressureLevel::Normal => {}
            ringo_ipc::PressureLevel::Elevated => {
                cache.trim_to(32, 4 * 1024 * 1024);
            }
            ringo_ipc::PressureLevel::Critical => {
                cache.trim_to(8, 1024 * 1024);
            }
        }
    }

    fn make_icon_image(&self, item: &DesktopItem, settings: &DesktopViewSettings) -> gtk::Image {
        if settings.show_icon_preview && item.is_image_previewable() {
            if let Some(ref path) = item.path {
                let key = (path.clone(), item.modified_secs, settings.icon_size_px);
                if let Some(tex) = self.inner.thumb_cache.borrow_mut().get(&key).cloned() {
                    let img = gtk::Image::from_paintable(Some(&tex));
                    img.set_pixel_size(settings.icon_size_px);
                    return img;
                }
                if let Ok(pb) = gdk_pixbuf::Pixbuf::from_file_at_scale(
                    path,
                    settings.icon_size_px,
                    settings.icon_size_px,
                    true,
                ) {
                    let tex = gdk::Texture::for_pixbuf(&pb);
                    let est_bytes = (tex.width().max(1) as usize)
                        .saturating_mul(tex.height().max(1) as usize)
                        .saturating_mul(4);
                    self.inner
                        .thumb_cache
                        .borrow_mut()
                        .insert(key, tex.clone(), est_bytes);
                    let img = gtk::Image::from_paintable(Some(&tex));
                    img.set_pixel_size(settings.icon_size_px);
                    return img;
                }
            }
        }
        let img = gtk::Image::from_icon_name(&item.icon_name);
        img.set_pixel_size(settings.icon_size_px);
        img
    }
}

fn find_draggable_desktop_icon(picked: &gtk::Widget, canvas: &gtk::Fixed) -> Option<gtk::Widget> {
    let canvas_w = canvas.upcast_ref::<gtk::Widget>();
    let mut cur = Some(picked.clone());
    while let Some(w) = cur {
        if w == *canvas_w {
            return None;
        }
        if w.has_css_class("ringo-widget-frame") {
            return None;
        }
        if w.has_css_class("ringo-desktop-icon")
            && !w.has_css_class("ringo-desktop-stack")
            && w.parent().as_ref() == Some(canvas_w)
        {
            return Some(w);
        }
        cur = w.parent();
    }
    None
}

fn is_canvas_background(canvas: &gtk::Fixed, x: f64, y: f64) -> bool {
    match canvas.pick(x, y, gtk::PickFlags::DEFAULT) {
        None => true,
        Some(w) => w == *canvas.upcast_ref::<gtk::Widget>(),
    }
}

fn detect_clipboard_paste_kind() -> ClipboardPasteKind {
    let Some(display) = gdk::Display::default() else {
        return ClipboardPasteKind::Empty;
    };
    let formats = display.clipboard().formats();
    if formats.contain_mime_type("x-special/gnome-copied-files")
        || formats.contain_mime_type("text/uri-list")
        || formats.contains_type(gdk::FileList::static_type())
    {
        return ClipboardPasteKind::Files;
    }
    if formats.contains_type(gdk::Texture::static_type())
        || formats.contain_mime_type("image/png")
        || formats.contain_mime_type("image/jpeg")
    {
        return ClipboardPasteKind::Image;
    }
    if formats.contain_mime_type("text/plain;charset=utf-8")
        || formats.contain_mime_type("text/plain")
        || formats.contains_type(String::static_type())
    {
        return ClipboardPasteKind::Text;
    }
    ClipboardPasteKind::Empty
}

fn copy_paths_to_clipboard(paths: &[PathBuf], is_cut: bool) {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let gnome_str = format_gnome_copied_files(is_cut, paths);
    let uri_str = format_uri_list(paths);
    let plain_str = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");

    let p1 = gdk::ContentProvider::for_bytes(
        "x-special/gnome-copied-files",
        &glib::Bytes::from_owned(gnome_str.into_bytes()),
    );
    let p2 = gdk::ContentProvider::for_bytes(
        "text/uri-list",
        &glib::Bytes::from_owned(uri_str.into_bytes()),
    );
    let p3 = gdk::ContentProvider::for_bytes(
        "text/plain;charset=utf-8",
        &glib::Bytes::from_owned(plain_str.into_bytes()),
    );
    let union = gdk::ContentProvider::new_union(&[p1, p2, p3]);
    let _ = display.clipboard().set_content(Some(&union));
}

fn read_stream_utf8(stream: &gio::InputStream) -> String {
    let mut buf = Vec::new();
    while let Ok(bytes) = stream.read_bytes(8192, gio::Cancellable::NONE) {
        if bytes.is_empty() {
            break;
        }
        buf.extend_from_slice(&bytes);
        if buf.len() > 2 * 1024 * 1024 {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn open_desktop_item(item: &DesktopItem) {
    if item.is_broken_symlink {
        send_desktop_notification("壊れたエイリアス", "リンク先が存在しないため開けません");
        return;
    }
    if item.special == SpecialItemKind::Trash {
        crate::sysinfo::spawn_detached_app("files-rs", &["trash:///"]);
        return;
    }
    if item.is_dir {
        if let Some(ref p) = item.path {
            let s = p.to_string_lossy();
            if crate::sysinfo::spawn_detached_app("files-rs", &[s.as_ref()]) {
                return;
            }
        }
    }
    if let Some(ref p) = item.path {
        if item.name.ends_with(".desktop") {
            if let Some(app_info) = gio::DesktopAppInfo::from_filename(p) {
                let _ = app_info.launch(&[], gio::AppLaunchContext::NONE);
                return;
            }
        }
    }
    let _ = gio::AppInfo::launch_default_for_uri(&item.uri, gio::AppLaunchContext::NONE);
}

fn trigger_quick_look(uri: &str) {
    if gio::AppInfo::launch_default_for_uri(uri, gio::AppLaunchContext::NONE).is_err() {
        crate::sysinfo::spawn_detached_app("xdg-open", &[uri]);
    }
}

fn empty_trash_now() {
    let trash = gio::File::for_uri("trash:///");
    if let Ok(enumerator) = trash.enumerate_children(
        "standard::name",
        gio::FileQueryInfoFlags::NONE,
        gio::Cancellable::NONE,
    ) {
        while let Ok(Some(info)) = enumerator.next_file(gio::Cancellable::NONE) {
            let child = trash.child(info.name());
            let _ = child.delete(gio::Cancellable::NONE);
        }
    }
}

fn launch_system_settings_panel(panel: &str) {
    crate::sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", panel]);
}

fn launch_terminal_in(dir: &Path) {
    let dir_arg = format!("--working-directory={}", dir.display());
    for bin in ["ringo-terminal", "ghostty", "xdg-terminal-exec", "kgx", "gnome-console", "gnome-terminal"] {
        let args: &[&str] = if bin == "ringo-terminal" || bin == "ghostty" {
            &[dir_arg.as_str()]
        } else {
            &[]
        };
        if crate::sysinfo::spawn_detached_app_in_dir(bin, args, Some(dir)) {
            return;
        }
    }
}

const DESKTOP_MENU_SPOTLIGHT_LABEL: &str = "Spotlight を開く";
const DESKTOP_MENU_SPOTLIGHT_SHORTCUT: &str = "⌘Space";

fn build_spotlight_menu_entry(on_activate: impl Fn() + 'static) -> MenuEntry {
    MenuEntry::action_with_opts(
        DESKTOP_MENU_SPOTLIGHT_LABEL,
        Some(DESKTOP_MENU_SPOTLIGHT_SHORTCUT),
        false,
        true,
        false,
        on_activate,
    )
}

fn launch_spotlight() {
    // Flush the just-closed `ringo-desktop-menu` layer surface (`KeyboardMode::None` /
    // unmap) to `ringo-shell` before activating Spotlight so a resident Spotlight
    // instance does not lose `is_active` and auto-dismiss during focus handover.
    if let Some(display) = gdk::Display::default() {
        display.flush();
    }
    glib::idle_add_local_once(|| {
        if !crate::sysinfo::spawn_detached_app("nix-spotlight", &[]) {
            crate::sysinfo::spawn_detached_app("/run/current-system/sw/bin/nix-spotlight", &[]);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn spotlight_menu_entry_has_expected_label_shortcut_and_callback() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let entry = build_spotlight_menu_entry(move || {
            hits_cb.fetch_add(1, Ordering::SeqCst);
        });
        match &entry {
            MenuEntry::Action {
                label,
                shortcut,
                checked,
                enabled,
                destructive,
                on_activate,
            } => {
                assert_eq!(label, DESKTOP_MENU_SPOTLIGHT_LABEL);
                assert_eq!(shortcut.as_deref(), Some(DESKTOP_MENU_SPOTLIGHT_SHORTCUT));
                assert!(!*checked);
                assert!(*enabled);
                assert!(!*destructive);
                on_activate();
            }
            _ => panic!("Spotlight menu entry must be a MenuEntry::Action"),
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let (w, h) = crate::desktop::menu::estimate_menu_size(&[entry]);
        assert!(w >= 224.0, "expected menu width >= 224, got {w}");
        assert_eq!(h, 41.0);
    }
}
