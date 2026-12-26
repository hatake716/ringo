//! Desktop Icons Surface + macOS Context Menus (Desktop, File/Folder, Stack, Widget)
//! + Floating View Options & Widget Editor for `ringo-shell-ui`.

pub mod dialogs;
pub mod menu;
pub mod state;

use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::desktop::dialogs::{GetInfoDialog, RenameDialog, ViewOptionsPanel, WidgetEditorOverlay};
use crate::desktop::menu::{ContextMenuOverlay, MenuEntry};
use crate::desktop::state::{
    build_display_nodes, compress_paths, create_new_folder, create_unique_file, duplicate_item,
    extract_archive, find_free_widget_slot, format_gnome_copied_files, format_uri_list,
    is_archive_path, layout_nodes, parse_clipboard_file_uris, paste_paths, resolve_desktop_dir,
    save_widget_auto_align, save_widget_layout, scan_desktop_items, send_desktop_notification,
    sort_items, trash_paths, DesktopDisplayNode, DesktopGridMetrics, DesktopItem,
    DesktopViewSettings, LabelPosition, PlacedNode, SortMode, SpecialItemKind, StackGroupBy,
};
use crate::glass::GlassBackdropCache;
use crate::widgets::{
    auto_arrange_monitor_widgets, load_widget_auto_align, load_widget_layout, load_world_zones,
    move_widget_freely, resize_widget_in_layout, snap_all_monitor_widgets_to_grid, snap_widget_drop,
    WidgetItem,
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

struct MonitorHost {
    monitor: gdk::Monitor,
    monitor_index: usize,
    is_primary: bool,
    _window: gtk::ApplicationWindow,
    canvas: gtk::Fixed,
    rubberband_area: gtk::DrawingArea,
    mon_w: Cell<f64>,
    mon_h: Cell<f64>,
    dock_fixed: Cell<bool>,
    widget_rects: RefCell<Vec<(f64, f64, f64, f64)>>,
    widget_meta: RefCell<Vec<(String, String, f64, f64, f64, f64)>>,
    icon_widgets: RefCell<Vec<gtk::Widget>>,
    widget_by_id: RefCell<HashMap<String, gtk::Widget>>,
    placed_nodes: RefCell<Vec<PlacedNode>>,
    rubberband: RefCell<Option<RubberBand>>,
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
    thumb_cache: RefCell<HashMap<(PathBuf, i64, i32), gdk::Texture>>,
    menu_overlay: ContextMenuOverlay,
    view_options: ViewOptionsPanel,
    widget_editor: WidgetEditorOverlay,
    rename_dialog: RenameDialog,
    get_info_dialog: GetInfoDialog,
    on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>)>,
    widget_auto_align: Rc<Cell<bool>>,
    reload_queued: Cell<bool>,
    accent_rgb: Cell<[f64; 3]>,
    _dir_monitor: RefCell<Option<gio::FileMonitor>>,
}

impl DesktopManager {
    pub fn new(
        app: &gtk::Application,
        glass_cache: GlassBackdropCache,
        on_widgets_updated: Rc<dyn Fn(Vec<WidgetItem>, Vec<String>)>,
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
        let align_now_slot: Rc<RefCell<Option<Rc<dyn Fn(usize)>>>> = Rc::new(RefCell::new(None));
        let align_now_cb = align_now_slot.clone();
        let toggle_auto_slot: Rc<RefCell<Option<Rc<dyn Fn(bool)>>>> = Rc::new(RefCell::new(None));
        let toggle_auto_cb = toggle_auto_slot.clone();
        let widget_editor = WidgetEditorOverlay::new(
            app,
            glass_cache.clone(),
            on_widgets_updated.clone(),
            widget_auto_align.clone(),
            Rc::new(move |mon_idx| {
                if let Some(cb) = align_now_cb.borrow().as_ref() {
                    cb(mon_idx);
                }
            }),
            Rc::new(move |enabled| {
                if let Some(cb) = toggle_auto_cb.borrow().as_ref() {
                    cb(enabled);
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
                if let Some(cb) = refresh_slot_vo.borrow().as_ref() {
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
            thumb_cache: RefCell::new(HashMap::new()),
            menu_overlay,
            view_options,
            widget_editor,
            rename_dialog,
            get_info_dialog,
            on_widgets_updated,
            widget_auto_align,
            reload_queued: Cell::new(false),
            accent_rgb: Cell::new([0.12, 0.52, 0.98]),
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

    pub fn reload_and_render(&self) {
        self.reload_items_only();
        let hosts: Vec<Rc<MonitorHost>> = self.inner.hosts.borrow().values().cloned().collect();
        for host in hosts {
            if host.is_primary {
                self.render_icons_on_host(&host);
            }
        }
    }

    pub fn refresh_backdrop(&self) {
        self.inner.view_options.refresh_backdrop();
        self.inner.widget_editor.refresh_backdrop();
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
            self.inner.widget_editor.open(
                &h.monitor,
                h.monitor_index,
                h.mon_w.get(),
                h.mon_h.get(),
                h.dock_fixed.get(),
            );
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

            self.inner.widget_editor.open(monitor, 0, 1920.0, 1080.0, true);
            pump();
            let (we_w, we_h) = self.inner.widget_editor.preferred_size();
            assert!(
                we_w >= 700 && we_h >= 380,
                "widget editor overlay collapsed ({}x{})",
                we_w,
                we_h
            );
            self.inner.widget_editor.close();
            pump();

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

    pub fn set_widget_auto_align(&self, enabled: bool) {
        self.inner.widget_auto_align.set(enabled);
        let _ = save_widget_auto_align(enabled);
        if enabled {
            let mut layout = load_widget_layout();
            let zones = load_world_zones();
            let hosts: Vec<(usize, f64, f64, bool)> = self
                .inner
                .hosts
                .borrow()
                .values()
                .map(|h| (h.monitor_index, h.mon_w.get(), h.mon_h.get(), h.dock_fixed.get()))
                .collect();
            let mut changed = false;
            for (mon_idx, mw, mh, dock_fixed) in hosts {
                if snap_all_monitor_widgets_to_grid(&mut layout, mon_idx, mw, mh, dock_fixed, None)
                {
                    changed = true;
                }
            }
            if changed {
                let _ = save_widget_layout(&layout);
                (self.inner.on_widgets_updated)(layout, zones);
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
                (self.inner.on_widgets_updated)(layout, zones);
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
            (self.inner.on_widgets_updated)(layout, zones);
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
            (me.inner.on_widgets_updated)(layout, zones);
            me.inner.widget_editor.refresh_if_visible();
        });
    }

    pub fn set_accent_hex(&self, hex: &str) {
        let Some([r, g, b]) = ringo_common::color::parse_hex_rgb(hex) else {
            return;
        };
        let next = [r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0];
        if self.inner.accent_rgb.get() == next {
            return;
        }
        self.inner.accent_rgb.set(next);
        for host in self.inner.hosts.borrow().values() {
            host.rubberband_area.queue_draw();
        }
    }

    pub fn detach_monitor(&self, monitor_name: &str) {
        self.inner.hosts.borrow_mut().remove(monitor_name);
    }

    /// Attaches desktop interaction (empty-desktop right-click, desktop icons on primary,
    /// rubberband selection, DnD, keyboard shortcuts) onto a `WidgetsWindow` surface.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_monitor(
        &self,
        monitor_name: String,
        monitor: gdk::Monitor,
        monitor_index: usize,
        window: gtk::ApplicationWindow,
        canvas: gtk::Fixed,
        rubberband_area: gtk::DrawingArea,
        mon_w: f64,
        mon_h: f64,
        dock_fixed: bool,
        widget_rects: Vec<(f64, f64, f64, f64)>,
    ) {
        let is_primary = monitor_index == 0;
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
        });

        // Draw rubberband marquee when dragging on empty desktop.
        {
            let h_draw = host.clone();
            let inner_draw = self.inner.clone();
            rubberband_area.set_draw_func(move |_, cr, _w, _h| {
                if let Some(rb) = *h_draw.rubberband.borrow() {
                    let x = rb.init_x.min(rb.cur_x);
                    let y = rb.init_y.min(rb.cur_y);
                    let w = (rb.cur_x - rb.init_x).abs();
                    let h = (rb.cur_y - rb.init_y).abs();
                    if w > 2.0 && h > 2.0 {
                        let [r, g, b] = inner_draw.accent_rgb.get();
                        crate::glass::rounded_rect_path(cr, x + 0.5, y + 0.5, w, h, 4.0);
                        cr.set_source_rgba(r, g, b, 0.22);
                        let _ = cr.fill_preserve();
                        cr.set_line_width(1.0);
                        cr.set_source_rgba(r, g, b, 0.85);
                        let _ = cr.stroke();
                    }
                }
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
        if is_primary {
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
                    *h.rubberband.borrow_mut() = Some(RubberBand {
                        init_x: sx,
                        init_y: sy,
                        cur_x: sx,
                        cur_y: sy,
                    });
                    h.rubberband_area.queue_draw();
                });
            }
            {
                let me = self.clone();
                let h = host.clone();
                drag.connect_drag_update(move |_, dx, dy| {
                    let rb = {
                        let mut guard = h.rubberband.borrow_mut();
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
                    if h.rubberband.borrow_mut().take().is_some() {
                        h.rubberband_area.queue_draw();
                    }
                });
            }
            canvas.add_controller(drag);

            // External file DropTarget (e.g., dragging from Files(RS) onto desktop).
            let drop_target = gtk::DropTarget::new(
                glib::Type::INVALID,
                gdk::DragAction::COPY | gdk::DragAction::MOVE,
            );
            drop_target.set_types(&[gdk::FileList::static_type(), String::static_type()]);
            {
                let me = self.clone();
                drop_target.connect_drop(move |target, val, _x, _y| {
                    let is_move = target
                        .current_drop()
                        .is_some_and(|d| d.actions() == gdk::DragAction::MOVE);
                    me.handle_external_drop(val, is_move)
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
        if is_primary {
            self.render_icons_on_host(&host);
        }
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
            h.mon_w.set(mon_w);
            h.mon_h.set(mon_h);
            h.dock_fixed.set(dock_fixed);
            *h.widget_rects.borrow_mut() = widget_rects;
            *h.widget_meta.borrow_mut() = widget_meta;
            if h.is_primary {
                self.render_icons_on_host(&h);
            }
        }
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
        let Some(host) = self.inner.hosts.borrow().get(monitor_name).cloned() else {
            return;
        };
        let is_small = current_size != "medium";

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
                    (me.inner.on_widgets_updated)(layout, zones);
                    me.inner.widget_editor.refresh_if_visible();
                }
            }
        };

        let me_edit = self.clone();
        let h_edit = host.clone();
        let me_align = self.clone();
        let mon_align = monitor_name.to_string();
        let auto_align_checked = self.widget_auto_align();
        let me_tog = self.clone();
        let me_rm = self.clone();
        let wid_rm = widget_id.clone();

        let mut entries = vec![
            MenuEntry::action_with_opts("小", None, is_small, true, false, set_size("small")),
            MenuEntry::action_with_opts("中", None, !is_small, true, false, set_size("medium")),
            MenuEntry::Separator,
            MenuEntry::action("ウィジェットを編集…", move || {
                me_edit.inner.widget_editor.open(
                    &h_edit.monitor,
                    h_edit.monitor_index,
                    h_edit.mon_w.get(),
                    h_edit.mon_h.get(),
                    h_edit.dock_fixed.get(),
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
                    me_tog.set_widget_auto_align(!auto_align_checked);
                },
            ),
        ];

        let mut other_monitors: Vec<(usize, f64, f64, bool)> = self
            .inner
            .hosts
            .borrow()
            .values()
            .filter(|h| h.monitor_index != host.monitor_index)
            .map(|h| (h.monitor_index, h.mon_w.get(), h.mon_h.get(), h.dock_fixed.get()))
            .collect();
        other_monitors.sort_by_key(|&(idx, _, _, _)| idx);
        if !other_monitors.is_empty() {
            let move_entries: Vec<MenuEntry> = other_monitors
                .into_iter()
                .map(|(target_idx, target_w, target_h, target_dock)| {
                    let me_mv = self.clone();
                    let wid_mv = widget_id.clone();
                    MenuEntry::action(format!("ディスプレイ {}", target_idx + 1), move || {
                        let mut layout = load_widget_layout();
                        let zones = load_world_zones();
                        if let Some(pos) = layout.iter().position(|w| w.id == wid_mv) {
                            let size = layout[pos].size.clone();
                            let (nx, ny) = find_free_widget_slot(
                                &layout,
                                target_idx,
                                &size,
                                target_w,
                                target_h,
                                target_dock,
                            );
                            layout[pos].monitor = target_idx;
                            layout[pos].x = nx;
                            layout[pos].y = ny;
                            if me_mv.widget_auto_align() {
                                snap_all_monitor_widgets_to_grid(
                                    &mut layout,
                                    target_idx,
                                    target_w,
                                    target_h,
                                    target_dock,
                                    Some(&wid_mv),
                                );
                            }
                            let _ = save_widget_layout(&layout);
                            (me_mv.inner.on_widgets_updated)(layout, zones);
                            me_mv.inner.widget_editor.refresh_if_visible();
                        }
                    })
                })
                .collect();
            entries.push(MenuEntry::submenu("別のディスプレイへ移動", true, move_entries));
        }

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
                let _ = save_widget_layout(&layout);
                (me_rm.inner.on_widgets_updated)(layout, zones);
                me_rm.inner.widget_editor.refresh_if_visible();
            },
        ));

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
        if host.is_primary {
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
                me.inner.widget_editor.open(
                    &h.monitor,
                    h.monitor_index,
                    h.mon_w.get(),
                    h.mon_h.get(),
                    h.dock_fixed.get(),
                );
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
            entries.push(MenuEntry::action_with_opts(
                "ウィジェットをグリッドに自動整列",
                None,
                checked,
                true,
                false,
                move || {
                    me.set_widget_auto_align(!checked);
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

        // 12. Ringo Desktop power shortcuts (New Text File, Open in Files(RS), Open in Terminal, Display Settings)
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
                    self.render_icons_on_host(host);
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
        self.inner.rename_dialog.open(
            &host.monitor,
            path,
            Rc::new(move |new_path| {
                if let Some(fname) = new_path.file_name().and_then(|s| s.to_str()) {
                    me.inner.selected_ids.borrow_mut().clear();
                    me.inner
                        .selected_ids
                        .borrow_mut()
                        .insert(format!("file:{fname}"));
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
        // Temporarily lay out sequentially, then save each snapped cell as custom position.
        let placed = layout_nodes(nodes, metrics, &st, &host.widget_rects.borrow());
        {
            let mut s = self.inner.settings.borrow_mut();
            s.use_stacks = false;
            // Clean Up / Clean Up By applies a one-shot snapped grid arrangement, switching
            // out of auto-sort so the chosen arrangement visibly persists.
            s.sort_by = SortMode::SnapToGrid;
            s.custom_cells.clear();
            for p in &placed {
                s.custom_cells.insert(p.node.id().to_string(), (p.col, p.row));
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

    fn handle_external_drop(&self, val: &glib::Value, is_move: bool) -> bool {
        let Some(ref desktop_dir) = self.inner.desktop_dir else {
            return false;
        };
        if let Ok(fl) = val.get::<gdk::FileList>() {
            let paths: Vec<PathBuf> = fl.files().iter().filter_map(|f| f.path()).collect();
            if paths.is_empty() {
                return false;
            }
            if let Err(err) = paste_paths(desktop_dir, &paths, is_move) {
                send_desktop_notification("ドロップに失敗しました", &err);
                return false;
            }
            self.queue_reload();
            return true;
        }
        if let Ok(text) = val.get::<String>() {
            if let Some((_, paths)) = parse_clipboard_file_uris(&text) {
                if paste_paths(desktop_dir, &paths, is_move).is_ok() {
                    self.queue_reload();
                    return true;
                }
            } else if !text.trim().is_empty() {
                if create_unique_file(desktop_dir, "ドロップテキスト", "txt", text.as_bytes()).is_ok() {
                    self.queue_reload();
                    return true;
                }
            }
        }
        false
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
        // Remove previous desktop icon widgets only (widget cards remain untouched on canvas!).
        for old in host.icon_widgets.borrow_mut().drain(..) {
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
                    self.build_single_icon_widget(host, item, p, &settings, selected.contains(&item.id), metrics)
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
        metrics: DesktopGridMetrics,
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
                if !me.inner.selected_ids.borrow().contains(&it.id) {
                    let mut sel = me.inner.selected_ids.borrow_mut();
                    sel.clear();
                    sel.insert(it.id.clone());
                    drop(sel);
                    me.sync_selection_css();
                }
                me.open_item_menu(&h, it.clone(), base_x + lx, base_y + ly);
            });
        }
        box_root.add_controller(rclick);

        // Drag icon to reposition when not auto-sorted (free positioning / Snap to Grid).
        let drag = gtk::GestureDrag::builder().button(1).build();
        {
            let me = self.clone();
            let h = host.clone();
            let item_id = item.id.clone();
            let start_x = placed.x;
            let start_y = placed.y;
            let widget_ref = box_root.clone();
            drag.connect_drag_update(move |_, dx, dy| {
                if dx.hypot(dy) < 6.0 {
                    return;
                }
                if !me.inner.settings.borrow().use_stacks {
                    h.canvas.move_(&widget_ref, start_x + dx, start_y + dy);
                }
            });
            let me_end = self.clone();
            let h_end = host.clone();
            drag.connect_drag_end(move |_, dx, dy| {
                if dx.hypot(dy) < 6.0 {
                    return;
                }
                if me_end.inner.settings.borrow().use_stacks {
                    return;
                }
                let center_x = start_x + dx + metrics.cell_w * 0.5;
                let center_y = start_y + dy + metrics.cell_h * 0.5;
                let cell = metrics.point_to_cell(center_x, center_y);
                {
                    let mut s = me_end.inner.settings.borrow_mut();
                    if s.sort_by.is_auto_sorted() {
                        s.sort_by = SortMode::None;
                    }
                    s.custom_cells.insert(item_id.clone(), cell);
                    s.save();
                }
                me_end.render_icons_on_host(&h_end);
            });
        }
        box_root.add_controller(drag);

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
                let mut exp = me.inner.expanded_stacks.borrow_mut();
                if !exp.remove(&sid) {
                    exp.insert(sid.clone());
                }
                drop(exp);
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

    fn make_icon_image(&self, item: &DesktopItem, settings: &DesktopViewSettings) -> gtk::Image {
        if settings.show_icon_preview && item.is_image_previewable() {
            if let Some(ref path) = item.path {
                let key = (path.clone(), item.modified_secs, settings.icon_size_px);
                if let Some(tex) = self.inner.thumb_cache.borrow().get(&key) {
                    let img = gtk::Image::from_paintable(Some(tex));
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
                    {
                        let mut cache = self.inner.thumb_cache.borrow_mut();
                        if cache.len() >= 64 {
                            cache.clear();
                        }
                        cache.insert(key, tex.clone());
                    }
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
