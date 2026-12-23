use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use finder_model::{
    add_gtk_bookmark, build_sidebar_places, load_gtk_bookmarks, remove_gtk_bookmark,
    scan_cloud_drives, tr, user_dirs, user_trash_files_dir, PlaceItem, PlaceKind, SidebarSection,
    TagManager,
};
use finder_volumes::{connect_volume_monitor, list_volumes, VolumeDevice};
use gtk::prelude::*;

use crate::artwork::{self, VectorIcon};
use crate::glass;

#[derive(Clone)]
pub struct SidebarCallbacks {
    pub on_navigate: Rc<dyn Fn(PathBuf, Option<String>)>,
    pub on_open_new_tab: Rc<dyn Fn(PathBuf, Option<String>)>,
    pub on_launch_applications: Rc<dyn Fn()>,
    pub on_add_cloud_account: Rc<dyn Fn()>,
    pub on_open_trash: Rc<dyn Fn(PathBuf)>,
    pub on_empty_trash: Rc<dyn Fn()>,
    pub on_drop_files: Rc<dyn Fn(Vec<PathBuf>, PathBuf, bool)>,
    pub on_drop_trash: Rc<dyn Fn(Vec<PathBuf>)>,
    pub on_bookmarks_changed: Rc<dyn Fn()>,
    pub on_mount_volume: Rc<dyn Fn(VolumeDevice)>,
    pub on_eject_volume: Rc<dyn Fn(VolumeDevice)>,
    pub on_volumes_updated: Rc<dyn Fn(Vec<VolumeDevice>)>,
}

#[derive(Debug, Clone)]
pub struct SidebarRowData {
    pub row_id: String,
    pub section: SidebarSection,
    pub kind: PlaceKind,
    pub title: String,
    pub path: Option<PathBuf>,
    pub device: Option<VolumeDevice>,
    pub removable: bool,
    pub ejectable: bool,
}

pub struct Sidebar {
    root: gtk::Box,
    inner: Rc<SidebarInner>,
}

struct SidebarInner {
    header_strip: gtk::WindowHandle,
    list: gtk::ListBox,
    tags: Rc<RefCell<TagManager>>,
    callbacks: SidebarCallbacks,
    rows: RefCell<Vec<SidebarRowData>>,
    active_row_id: RefCell<Option<String>>,
    cached_volumes: RefCell<Vec<VolumeDevice>>,
    volume_refresh_gen: Cell<u64>,
    volume_debounce: RefCell<Option<glib::SourceId>>,
    suppress_activate: Cell<bool>,
    context_popover: RefCell<Option<gtk::PopoverMenu>>,
    _volume_monitor: RefCell<Option<gio::VolumeMonitor>>,
    _theme_handles: RefCell<Vec<gio::Settings>>,
}

pub(crate) fn split_button_layout(layout: &str) -> (&str, &str) {
    match layout.split_once(':') {
        Some((left, right)) => (left.trim(), right.trim()),
        None => (layout.trim(), ""),
    }
}

pub(crate) use crate::views::common::extract_dropped_paths;

fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(out.components().next_back(), Some(Component::RootDir) | None) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let a_str = a.to_string_lossy();
    let b_str = b.to_string_lossy();
    if a_str.starts_with("recents:")
        || a_str.starts_with("tag:")
        || b_str.starts_with("recents:")
        || b_str.starts_with("tag:")
    {
        return a_str == b_str;
    }
    normalize_path_lexical(a) == normalize_path_lexical(b)
}

fn vector_icon_for_place(item: &PlaceItem) -> VectorIcon {
    match item.kind {
        PlaceKind::Applications => VectorIcon::Folder,
        PlaceKind::Recents => VectorIcon::Clock,
        PlaceKind::Home => VectorIcon::House,
        PlaceKind::Desktop => VectorIcon::Display,
        PlaceKind::Documents => VectorIcon::Document,
        PlaceKind::Downloads => VectorIcon::ArrowDownCircle,
        PlaceKind::Pictures => VectorIcon::Photo,
        PlaceKind::Music => VectorIcon::MusicNote,
        PlaceKind::Videos => VectorIcon::Film,
        PlaceKind::Computer => VectorIcon::HardDrive,
        PlaceKind::Trash => VectorIcon::Trash,
        PlaceKind::Bookmark => item
            .path
            .as_deref()
            .map(artwork::place_vector_icon_for_path)
            .unwrap_or(VectorIcon::Folder),
        PlaceKind::CloudDrive => VectorIcon::Globe,
        PlaceKind::Tag => VectorIcon::Tag,
        PlaceKind::Device => VectorIcon::HardDrive,
    }
}

fn vector_icon_for_volume(dev: &VolumeDevice) -> VectorIcon {
    if dev.is_removable && !dev.is_optical {
        VectorIcon::UsbDrive
    } else {
        VectorIcon::HardDrive
    }
}

fn tag_dot_css_class(name: &str) -> &'static str {
    match name {
        "Red" => "tag-dot-red",
        "Orange" => "tag-dot-orange",
        "Yellow" => "tag-dot-yellow",
        "Green" => "tag-dot-green",
        "Blue" => "tag-dot-blue",
        "Purple" => "tag-dot-purple",
        _ => "tag-dot-gray",
    }
}

fn navigable_target(row: &SidebarRowData) -> Option<PathBuf> {
    match row.kind {
        PlaceKind::Recents => Some(PathBuf::from("recents:")),
        PlaceKind::Tag => Some(PathBuf::from(row.row_id.as_str())),
        PlaceKind::Applications => None,
        PlaceKind::Device => row.device.as_ref().and_then(|d| {
            if d.is_mounted {
                d.mount_point.clone()
            } else {
                None
            }
        }),
        _ => row.path.clone(),
    }
}

fn make_section_header_row(title: &str, trailing: Option<gtk::Widget>) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("finder-sidebar-section-row");
    row.set_selectable(false);
    row.set_activatable(false);
    row.set_can_focus(false);

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    hbox.set_valign(gtk::Align::Center);

    let lbl = gtk::Label::new(Some(title));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    lbl.add_css_class("finder-sidebar-section");
    hbox.append(&lbl);

    if let Some(extra) = trailing {
        hbox.append(&extra);
    }

    row.set_child(Some(&hbox));
    row
}

fn attach_favorites_bookmark_drop(widget: &impl IsA<gtk::Widget>, inner: &Rc<SidebarInner>) {
    let drop = gtk::DropTarget::new(
        glib::Type::INVALID,
        gdk::DragAction::COPY | gdk::DragAction::LINK | gdk::DragAction::MOVE,
    );
    drop.set_types(&[
        gdk::FileList::static_type(),
        gio::File::static_type(),
        glib::Type::STRING,
    ]);

    let w_enter = widget.as_ref().downgrade();
    drop.connect_enter(move |_, _, _| {
        if let Some(w) = w_enter.upgrade() {
            w.add_css_class("drop-target-active");
        }
        gdk::DragAction::COPY
    });

    let w_leave = widget.as_ref().downgrade();
    drop.connect_leave(move |_| {
        if let Some(w) = w_leave.upgrade() {
            w.remove_css_class("drop-target-active");
        }
    });

    let w_drop = widget.as_ref().downgrade();
    let inner_weak = Rc::downgrade(inner);
    drop.connect_drop(move |_, value, _, _| {
        if let Some(w) = w_drop.upgrade() {
            w.remove_css_class("drop-target-active");
        }
        let Some(inner) = inner_weak.upgrade() else {
            return false;
        };
        let paths = extract_dropped_paths(value);
        let dirs: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_dir()).collect();
        if dirs.is_empty() {
            return false;
        }
        let mut added = false;
        for dir in dirs {
            if add_gtk_bookmark(&dir, None).is_ok() {
                added = true;
            }
        }
        if added {
            inner.rebuild_rows();
            (inner.callbacks.on_bookmarks_changed)();
        }
        added
    });

    widget.add_controller(drop);
}

fn attach_folder_drop_target(
    row: &gtk::ListBoxRow,
    dest_dir: PathBuf,
    is_trash: bool,
    inner: &Rc<SidebarInner>,
) {
    let drop = gtk::DropTarget::new(
        glib::Type::INVALID,
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    drop.set_types(&[
        gdk::FileList::static_type(),
        gio::File::static_type(),
        glib::Type::STRING,
    ]);

    let pick_action = move |target: &gtk::DropTarget| -> gdk::DragAction {
        if is_trash {
            return gdk::DragAction::MOVE;
        }
        let actions = target
            .current_drop()
            .map(|d| d.actions())
            .unwrap_or(gdk::DragAction::MOVE);
        if actions == gdk::DragAction::COPY {
            gdk::DragAction::COPY
        } else {
            gdk::DragAction::MOVE
        }
    };

    let row_enter = row.downgrade();
    drop.connect_enter(move |target, _, _| {
        if let Some(r) = row_enter.upgrade() {
            r.add_css_class("drop-target-active");
        }
        pick_action(target)
    });

    let row_motion = row.downgrade();
    drop.connect_motion(move |target, _, _| {
        if let Some(r) = row_motion.upgrade() {
            r.add_css_class("drop-target-active");
        }
        pick_action(target)
    });

    let row_leave = row.downgrade();
    drop.connect_leave(move |_| {
        if let Some(r) = row_leave.upgrade() {
            r.remove_css_class("drop-target-active");
        }
    });

    let row_drop = row.downgrade();
    let inner_weak = Rc::downgrade(inner);
    drop.connect_drop(move |target, value, _, _| {
        if let Some(r) = row_drop.upgrade() {
            r.remove_css_class("drop-target-active");
        }
        let Some(inner) = inner_weak.upgrade() else {
            return false;
        };
        let paths = extract_dropped_paths(value);
        if paths.is_empty() {
            return false;
        }
        if is_trash {
            let trash_dir = user_trash_files_dir();
            let valid: Vec<PathBuf> = paths
                .into_iter()
                .filter(|p| !p.starts_with(&trash_dir))
                .collect();
            if valid.is_empty() {
                return false;
            }
            (inner.callbacks.on_drop_trash)(valid);
            return true;
        }
        let copy = target
            .current_drop()
            .map(|d| d.actions() == gdk::DragAction::COPY)
            .unwrap_or(false);
        (inner.callbacks.on_drop_files)(paths, dest_dir.clone(), copy);
        true
    });

    row.add_controller(drop);
}

impl Sidebar {
    pub fn new(
        window: &gtk::Window,
        tags: Rc<RefCell<TagManager>>,
        callbacks: SidebarCallbacks,
    ) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("finder-sidebar-shell");
        root.set_vexpand(true);
        root.set_hexpand(false);

        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.add_css_class("finder-sidebar");
        card.set_vexpand(true);
        card.set_hexpand(true);
        card.set_width_request(220);
        card.set_overflow(gtk::Overflow::Hidden);

        let theme = glass::read_theme_state();
        let header_strip = gtk::WindowHandle::new();
        header_strip.add_css_class("finder-sidebar-header");

        let header_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        header_box.set_valign(gtk::Align::Center);
        let traffic = artwork::build_traffic_lights(window);
        traffic.set_halign(gtk::Align::Start);
        traffic.set_valign(gtk::Align::Center);
        traffic.set_margin_bottom(4);
        header_box.append(&traffic);
        header_strip.set_child(Some(&header_box));

        let (left_layout, _) = split_button_layout(&theme.button_layout);
        header_strip.set_visible(!left_layout.is_empty());
        card.append(&header_strip);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_vexpand(true);
        scroll.set_hexpand(true);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);
        scroll.set_child(Some(&list));
        card.append(&scroll);
        root.append(&card);

        let inner = Rc::new(SidebarInner {
            header_strip,
            list: list.clone(),
            tags,
            callbacks,
            rows: RefCell::new(Vec::new()),
            active_row_id: RefCell::new(None),
            cached_volumes: RefCell::new(Vec::new()),
            volume_refresh_gen: Cell::new(0),
            volume_debounce: RefCell::new(None),
            suppress_activate: Cell::new(false),
            context_popover: RefCell::new(None),
            _volume_monitor: RefCell::new(None),
            _theme_handles: RefCell::new(Vec::new()),
        });

        // Row activation handler (single click or keyboard Enter)
        {
            let inner_weak = Rc::downgrade(&inner);
            list.connect_row_activated(move |_, row| {
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                if inner.suppress_activate.get() {
                    return;
                }
                let wname = row.widget_name();
                let Some(idx_str) = wname.as_str().strip_prefix("sb-row-") else {
                    return;
                };
                let Ok(idx) = idx_str.parse::<usize>() else {
                    return;
                };
                let row_data = inner.rows.borrow().get(idx).cloned();
                let Some(data) = row_data else {
                    return;
                };
                inner.handle_row_activated(&data);
            });
        }

        // Right-click context menu on sidebar rows
        {
            let gesture = gtk::GestureClick::new();
            gesture.set_button(3);
            let inner_weak = Rc::downgrade(&inner);
            gesture.connect_pressed(move |g, _n_press, x, y| {
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                let Some(row) = inner.list.row_at_y(y as i32) else {
                    return;
                };
                let wname = row.widget_name();
                let Some(idx_str) = wname.as_str().strip_prefix("sb-row-") else {
                    return;
                };
                let Ok(idx) = idx_str.parse::<usize>() else {
                    return;
                };
                let Some(data) = inner.rows.borrow().get(idx).cloned() else {
                    return;
                };
                g.set_state(gtk::EventSequenceState::Claimed);
                inner.show_context_menu(data, x, y);
            });
            list.add_controller(gesture);
        }

        // Watch live volume changes
        {
            let inner_weak = Rc::downgrade(&inner);
            let monitor = connect_volume_monitor(Box::new(move || {
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                inner.schedule_volume_refresh();
            }));
            *inner._volume_monitor.borrow_mut() = monitor;
        }

        // Redraw vector icons cleanly when theme or scale factor changes
        {
            let inner_weak = Rc::downgrade(&inner);
            let handles = glass::connect_theme_changed(move || {
                if let Some(inner) = inner_weak.upgrade() {
                    inner.rebuild_rows();
                }
            });
            *inner._theme_handles.borrow_mut() = handles;
        }
        {
            let inner_weak = Rc::downgrade(&inner);
            list.connect_scale_factor_notify(move |_| {
                if let Some(inner) = inner_weak.upgrade() {
                    inner.rebuild_rows();
                }
            });
        }

        inner.rebuild_rows();
        inner.refresh_volumes_async();

        Self { root, inner }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.root.upcast_ref()
    }

    pub fn update_button_layout(&self, button_layout: &str) {
        let (left, _) = split_button_layout(button_layout);
        self.inner.header_strip.set_visible(!left.is_empty());
    }

    pub fn has_left_window_controls(&self) -> bool {
        self.inner.header_strip.is_visible()
    }

    pub fn refresh(&self) {
        self.inner.rebuild_rows();
        self.inner.refresh_volumes_async();
    }

    pub fn refresh_sync_places(&self) {
        self.inner.rebuild_rows();
    }

    pub fn sync_selection(
        &self,
        location: &Path,
        preferred_row_id: Option<&str>,
    ) -> Option<String> {
        self.inner.sync_selection(location, preferred_row_id)
    }

    pub fn active_row_id(&self) -> Option<String> {
        self.inner.active_row_id.borrow().clone()
    }

    pub fn volumes(&self) -> Vec<VolumeDevice> {
        self.inner.cached_volumes.borrow().clone()
    }

    pub fn debug_row_titles(&self) -> Vec<String> {
        self.inner
            .rows
            .borrow()
            .iter()
            .map(|r| r.title.clone())
            .collect()
    }
}

impl SidebarInner {
    fn schedule_volume_refresh(self: &Rc<Self>) {
        if let Some(id) = self.volume_debounce.borrow_mut().take() {
            id.remove();
        }
        let inner_weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(160), move || {
            let Some(inner) = inner_weak.upgrade() else {
                return;
            };
            *inner.volume_debounce.borrow_mut() = None;
            inner.refresh_volumes_async();
        });
        *self.volume_debounce.borrow_mut() = Some(id);
    }

    fn refresh_volumes_async(self: &Rc<Self>) {
        let next_gen = self.volume_refresh_gen.get().wrapping_add(1);
        self.volume_refresh_gen.set(next_gen);

        let inner_weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(vols) = gio::spawn_blocking(list_volumes).await else {
                return;
            };
            let Some(inner) = inner_weak.upgrade() else {
                return;
            };
            if inner.volume_refresh_gen.get() != next_gen {
                return;
            }
            let filtered: Vec<VolumeDevice> = vols
                .into_iter()
                .filter(|v| v.mount_point.as_deref() != Some(Path::new("/")))
                .collect();
            *inner.cached_volumes.borrow_mut() = filtered.clone();
            inner.rebuild_rows();
            (inner.callbacks.on_volumes_updated)(filtered);
        });
    }

    fn rebuild_rows(self: &Rc<Self>) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }

        let dark = glass::read_theme_state().dark;
        let scale = self.list.scale_factor().max(1);
        let accent = artwork::accent_color(dark);
        let muted = glass::muted_color(dark);

        let dirs = user_dirs();
        let bookmarks = load_gtk_bookmarks();
        let cloud = scan_cloud_drives(&dirs.home);
        let places = {
            let tag_mgr = self.tags.borrow();
            build_sidebar_places(&dirs.home, &bookmarks, &cloud, &tag_mgr)
        };
        let volumes = self.cached_volumes.borrow().clone();

        let mut rows_meta = Vec::new();
        let mut add_item_row =
            |data: SidebarRowData, icon_widget: gtk::Widget, trailing: Option<gtk::Widget>| {
                let idx = rows_meta.len();
                let row = gtk::ListBoxRow::new();
                row.add_css_class("finder-sidebar-row");
                row.set_widget_name(&format!("sb-row-{idx}"));

                let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                hbox.set_valign(gtk::Align::Center);
                hbox.append(&icon_widget);

                let lbl = gtk::Label::new(Some(&data.title));
                lbl.set_xalign(0.0);
                lbl.set_hexpand(true);
                lbl.set_ellipsize(pango::EllipsizeMode::End);
                hbox.append(&lbl);

                if let Some(extra) = trailing {
                    hbox.append(&extra);
                }

                row.set_child(Some(&hbox));

                match data.kind {
                    PlaceKind::Recents => {
                        attach_favorites_bookmark_drop(&row, self);
                    }
                    PlaceKind::Trash => {
                        if let Some(ref path) = data.path {
                            attach_folder_drop_target(&row, path.clone(), true, self);
                        }
                    }
                    PlaceKind::Desktop
                    | PlaceKind::Documents
                    | PlaceKind::Downloads
                    | PlaceKind::Pictures
                    | PlaceKind::Music
                    | PlaceKind::Videos
                    | PlaceKind::Bookmark
                    | PlaceKind::CloudDrive
                    | PlaceKind::Home
                    | PlaceKind::Computer => {
                        if let Some(ref path) = data.path {
                            attach_folder_drop_target(&row, path.clone(), false, self);
                        }
                    }
                    PlaceKind::Device => {
                        if let Some(ref dev) = data.device {
                            if dev.is_mounted {
                                if let Some(ref mp) = dev.mount_point {
                                    attach_folder_drop_target(&row, mp.clone(), false, self);
                                }
                            }
                        }
                    }
                    PlaceKind::Applications | PlaceKind::Tag => {}
                }

                self.list.append(&row);
                rows_meta.push(data);
            };

        // 1. Favorites
        let fav_header = make_section_header_row(&tr("Favorites"), None);
        attach_favorites_bookmark_drop(&fav_header, self);
        self.list.append(&fav_header);

        for item in places
            .iter()
            .filter(|p| p.section == SidebarSection::Favorites)
        {
            let icon = glass::vector_icon_picture(vector_icon_for_place(item), accent, 16, scale);
            let data = SidebarRowData {
                row_id: item.row_id.clone(),
                section: item.section,
                kind: item.kind,
                title: item.title.clone(),
                path: item.path.clone(),
                device: None,
                removable: item.removable,
                ejectable: false,
            };
            add_item_row(data, icon.upcast(), None);
        }

        // Partition volumes cleanly into non-removable Locations vs External Devices
        let mut location_mounts = Vec::new();
        let mut external_devices = Vec::new();
        let mut seen_ids = HashSet::new();
        for dev in volumes {
            if !seen_ids.insert(dev.id.clone()) {
                continue;
            }
            if dev.is_removable || dev.is_ejectable {
                external_devices.push(dev);
            } else if dev.is_mounted
                && !dev.is_internal
                && dev
                    .mount_point
                    .as_deref()
                    .is_some_and(|mp| mp != Path::new("/") && mp != dirs.home.as_path())
            {
                location_mounts.push(dev);
            }
        }

        // 2. Locations (Computer -> non-removable mounts -> Trash)
        self.list
            .append(&make_section_header_row(&tr("Locations"), None));
        for item in places
            .iter()
            .filter(|p| p.section == SidebarSection::Locations && p.kind == PlaceKind::Computer)
        {
            let icon = glass::vector_icon_picture(vector_icon_for_place(item), accent, 16, scale);
            let data = SidebarRowData {
                row_id: item.row_id.clone(),
                section: item.section,
                kind: item.kind,
                title: item.title.clone(),
                path: item.path.clone(),
                device: None,
                removable: false,
                ejectable: false,
            };
            add_item_row(data, icon.upcast(), None);
        }
        for dev in location_mounts {
            let icon = glass::vector_icon_picture(VectorIcon::HardDrive, accent, 16, scale);
            let data = SidebarRowData {
                row_id: format!("device:{}", dev.id),
                section: SidebarSection::Locations,
                kind: PlaceKind::Device,
                title: dev.name.clone(),
                path: dev.mount_point.clone(),
                device: Some(dev),
                removable: false,
                ejectable: false,
            };
            add_item_row(data, icon.upcast(), None);
        }
        for item in places
            .iter()
            .filter(|p| p.section == SidebarSection::Locations && p.kind != PlaceKind::Computer)
        {
            let icon = glass::vector_icon_picture(vector_icon_for_place(item), accent, 16, scale);
            let data = SidebarRowData {
                row_id: item.row_id.clone(),
                section: item.section,
                kind: item.kind,
                title: item.title.clone(),
                path: item.path.clone(),
                device: None,
                removable: false,
                ejectable: false,
            };
            add_item_row(data, icon.upcast(), None);
        }

        // 3. External Devices (hidden completely when empty!)
        if !external_devices.is_empty() {
            self.list
                .append(&make_section_header_row(&tr("External Devices"), None));
            for dev in external_devices {
                let icon = glass::vector_icon_picture(vector_icon_for_volume(&dev), accent, 16, scale);
                if !dev.is_mounted {
                    icon.set_opacity(0.6);
                }

                let eject_btn = gtk::Button::new();
                eject_btn.set_child(Some(&glass::vector_icon_picture(
                    VectorIcon::Eject,
                    muted,
                    12,
                    scale,
                )));
                eject_btn.add_css_class("flat");
                eject_btn.add_css_class("circular");
                eject_btn.set_valign(gtk::Align::Center);
                eject_btn.set_tooltip_text(Some(&tr("Eject")));
                let dev_clone = dev.clone();
                let inner_weak = Rc::downgrade(self);
                eject_btn.connect_clicked(move |_| {
                    if let Some(inner) = inner_weak.upgrade() {
                        (inner.callbacks.on_eject_volume)(dev_clone.clone());
                    }
                });

                let title = if dev.is_mounted {
                    dev.name.clone()
                } else {
                    format!("{} ({})", dev.name, tr("Not mounted"))
                };

                let data = SidebarRowData {
                    row_id: format!("device:{}", dev.id),
                    section: SidebarSection::Devices,
                    kind: PlaceKind::Device,
                    title,
                    path: dev.mount_point.clone(),
                    ejectable: true,
                    device: Some(dev),
                    removable: false,
                };
                add_item_row(data, icon.upcast(), Some(eject_btn.upcast()));
            }
        }

        // 4. Cloud (with header + button)
        {
            let cloud_add_btn = gtk::Button::new();
            cloud_add_btn.add_css_class("finder-sidebar-header-action");
            cloud_add_btn.set_valign(gtk::Align::Center);
            cloud_add_btn.set_tooltip_text(Some(&tr("Add Cloud Account")));
            cloud_add_btn.set_child(Some(&glass::vector_icon_picture(
                VectorIcon::Plus,
                muted,
                12,
                scale,
            )));
            let inner_weak = Rc::downgrade(self);
            cloud_add_btn.connect_clicked(move |_| {
                if let Some(inner) = inner_weak.upgrade() {
                    (inner.callbacks.on_add_cloud_account)();
                }
            });
            self.list.append(&make_section_header_row(
                &tr("Cloud"),
                Some(cloud_add_btn.upcast()),
            ));
        }

        for item in places.iter().filter(|p| p.section == SidebarSection::Cloud) {
            let icon = glass::vector_icon_picture(VectorIcon::Globe, accent, 16, scale);
            let data = SidebarRowData {
                row_id: item.row_id.clone(),
                section: item.section,
                kind: item.kind,
                title: item.title.clone(),
                path: item.path.clone(),
                device: None,
                removable: false,
                ejectable: false,
            };
            add_item_row(data, icon.upcast(), None);
        }
        {
            let icon = glass::vector_icon_picture(VectorIcon::Plus, accent, 16, scale);
            let data = SidebarRowData {
                row_id: "cloud-add://".to_string(),
                section: SidebarSection::Cloud,
                kind: PlaceKind::CloudDrive,
                title: tr("Add Cloud Account…").into_owned(),
                path: None,
                device: None,
                removable: false,
                ejectable: false,
            };
            add_item_row(data, icon.upcast(), None);
        }

        // 5. Tags
        self.list.append(&make_section_header_row(&tr("Tags"), None));
        for item in places.iter().filter(|p| p.section == SidebarSection::Tags) {
            let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            slot.set_size_request(16, 16);
            slot.set_hexpand(false);
            slot.set_halign(gtk::Align::Center);
            slot.set_valign(gtk::Align::Center);

            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("tag-dot");
            let raw_name = item.tag_name.as_deref().unwrap_or("Gray");
            dot.add_css_class(tag_dot_css_class(raw_name));
            dot.set_valign(gtk::Align::Center);
            dot.set_halign(gtk::Align::Center);
            dot.set_margin_start(3);
            dot.set_margin_end(3);
            slot.append(&dot);

            let data = SidebarRowData {
                row_id: item.row_id.clone(),
                section: item.section,
                kind: item.kind,
                title: item.title.clone(),
                path: Some(PathBuf::from(item.row_id.as_str())),
                device: None,
                removable: false,
                ejectable: false,
            };
            add_item_row(data, slot.upcast(), None);
        }

        *self.rows.borrow_mut() = rows_meta;

        // Restore active visual selection if still present
        let cur_active = self.active_row_id.borrow().clone();
        if let Some(id) = cur_active {
            self.select_widget_by_row_id(Some(&id));
        }
    }

    fn handle_row_activated(&self, data: &SidebarRowData) {
        if data.row_id == "cloud-add://" {
            let prev = self.active_row_id.borrow().clone();
            self.select_widget_by_row_id(prev.as_deref());
            (self.callbacks.on_add_cloud_account)();
            return;
        }

        match data.kind {
            PlaceKind::Applications => {
                let prev = self.active_row_id.borrow().clone();
                self.select_widget_by_row_id(prev.as_deref());
                (self.callbacks.on_launch_applications)();
            }
            PlaceKind::Trash => {
                *self.active_row_id.borrow_mut() = Some(data.row_id.clone());
                let path = data.path.clone().unwrap_or_else(user_trash_files_dir);
                (self.callbacks.on_open_trash)(path);
            }
            PlaceKind::Device => {
                if let Some(ref dev) = data.device {
                    if dev.is_mounted {
                        if let Some(ref mp) = dev.mount_point {
                            *self.active_row_id.borrow_mut() = Some(data.row_id.clone());
                            (self.callbacks.on_navigate)(mp.clone(), Some(data.row_id.clone()));
                        }
                    } else {
                        let prev = self.active_row_id.borrow().clone();
                        self.select_widget_by_row_id(prev.as_deref());
                        (self.callbacks.on_mount_volume)(dev.clone());
                    }
                }
            }
            _ => {
                if let Some(target) = navigable_target(data) {
                    *self.active_row_id.borrow_mut() = Some(data.row_id.clone());
                    (self.callbacks.on_navigate)(target, Some(data.row_id.clone()));
                }
            }
        }
    }

    fn select_widget_by_row_id(&self, row_id: Option<&str>) {
        self.suppress_activate.set(true);
        let target_idx = row_id.and_then(|wanted| {
            self.rows
                .borrow()
                .iter()
                .position(|r| r.row_id == wanted)
        });
        if let Some(idx) = target_idx {
            let expected_name = format!("sb-row-{idx}");
            let mut child = self.list.first_child();
            while let Some(widget) = child {
                if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
                    if row.widget_name() == expected_name {
                        self.list.select_row(Some(row));
                        self.suppress_activate.set(false);
                        return;
                    }
                }
                child = widget.next_sibling();
            }
        }
        self.list.unselect_all();
        self.suppress_activate.set(false);
    }

    fn sync_selection(&self, location: &Path, preferred_row_id: Option<&str>) -> Option<String> {
        let active = self.active_row_id.borrow();
        let preferred = preferred_row_id.or(active.as_deref());
        let resolved = resolve_sidebar_selection(&self.rows.borrow(), location, preferred);
        drop(active);
        *self.active_row_id.borrow_mut() = resolved.clone();
        self.select_widget_by_row_id(resolved.as_deref());
        resolved
    }

    fn show_context_menu(self: &Rc<Self>, data: SidebarRowData, x: f64, y: f64) {
        if data.row_id == "cloud-add://" {
            return;
        }
        if let Some(prev) = self.context_popover.borrow_mut().take() {
            prev.popdown();
            if prev.parent().is_some() {
                prev.unparent();
            }
        }

        let menu = gio::Menu::new();
        let group = gio::SimpleActionGroup::new();

        // Open / Open in New Tab
        let nav_section = gio::Menu::new();
        if data.kind == PlaceKind::Applications {
            let act_open = gio::SimpleAction::new("open", None);
            let inner_weak = Rc::downgrade(self);
            act_open.connect_activate(move |_, _| {
                if let Some(inner) = inner_weak.upgrade() {
                    (inner.callbacks.on_launch_applications)();
                }
            });
            group.add_action(&act_open);
            nav_section.append(Some(&tr("Open")), Some("sb.open"));
        } else if data.kind == PlaceKind::Device {
            if let Some(ref dev) = data.device {
                if dev.is_mounted {
                    if let Some(ref mp) = dev.mount_point {
                        let act_open = gio::SimpleAction::new("open", None);
                        let mp_open = mp.clone();
                        let rid_open = data.row_id.clone();
                        let inner_weak = Rc::downgrade(self);
                        act_open.connect_activate(move |_, _| {
                            if let Some(inner) = inner_weak.upgrade() {
                                *inner.active_row_id.borrow_mut() = Some(rid_open.clone());
                                (inner.callbacks.on_navigate)(mp_open.clone(), Some(rid_open.clone()));
                            }
                        });
                        group.add_action(&act_open);
                        nav_section.append(Some(&tr("Open")), Some("sb.open"));

                        let act_tab = gio::SimpleAction::new("open-new-tab", None);
                        let mp_tab = mp.clone();
                        let rid_tab = data.row_id.clone();
                        let inner_weak = Rc::downgrade(self);
                        act_tab.connect_activate(move |_, _| {
                            if let Some(inner) = inner_weak.upgrade() {
                                (inner.callbacks.on_open_new_tab)(mp_tab.clone(), Some(rid_tab.clone()));
                            }
                        });
                        group.add_action(&act_tab);
                        nav_section.append(Some(&tr("Open in New Tab")), Some("sb.open-new-tab"));
                    }
                } else {
                    let act_mount = gio::SimpleAction::new("mount", None);
                    let dev_mount = dev.clone();
                    let inner_weak = Rc::downgrade(self);
                    act_mount.connect_activate(move |_, _| {
                        if let Some(inner) = inner_weak.upgrade() {
                            (inner.callbacks.on_mount_volume)(dev_mount.clone());
                        }
                    });
                    group.add_action(&act_mount);
                    nav_section.append(Some(&tr("Mount")), Some("sb.mount"));
                }
            }
        } else if let Some(target) = navigable_target(&data) {
            let act_open = gio::SimpleAction::new("open", None);
            let target_open = target.clone();
            let rid_open = data.row_id.clone();
            let kind = data.kind;
            let inner_weak = Rc::downgrade(self);
            act_open.connect_activate(move |_, _| {
                if let Some(inner) = inner_weak.upgrade() {
                    *inner.active_row_id.borrow_mut() = Some(rid_open.clone());
                    if kind == PlaceKind::Trash {
                        (inner.callbacks.on_open_trash)(target_open.clone());
                    } else {
                        (inner.callbacks.on_navigate)(target_open.clone(), Some(rid_open.clone()));
                    }
                }
            });
            group.add_action(&act_open);
            nav_section.append(Some(&tr("Open")), Some("sb.open"));

            let act_tab = gio::SimpleAction::new("open-new-tab", None);
            let target_tab = target;
            let rid_tab = data.row_id.clone();
            let inner_weak = Rc::downgrade(self);
            act_tab.connect_activate(move |_, _| {
                if let Some(inner) = inner_weak.upgrade() {
                    (inner.callbacks.on_open_new_tab)(target_tab.clone(), Some(rid_tab.clone()));
                }
            });
            group.add_action(&act_tab);
            nav_section.append(Some(&tr("Open in New Tab")), Some("sb.open-new-tab"));
        }

        if nav_section.n_items() > 0 {
            menu.append_section(None, &nav_section);
        }

        // Special item actions
        let extra_section = gio::Menu::new();
        if data.kind == PlaceKind::Bookmark && data.row_id.starts_with("bookmark:") {
            if let Some(bm_path) = data.path.clone() {
                let act_remove = gio::SimpleAction::new("remove-bookmark", None);
                let inner_weak = Rc::downgrade(self);
                act_remove.connect_activate(move |_, _| {
                    if let Some(inner) = inner_weak.upgrade() {
                        let _ = remove_gtk_bookmark(&bm_path);
                        inner.rebuild_rows();
                        (inner.callbacks.on_bookmarks_changed)();
                    }
                });
                group.add_action(&act_remove);
                extra_section.append(
                    Some(&tr("Remove from Sidebar")),
                    Some("sb.remove-bookmark"),
                );
            }
        }

        if data.kind == PlaceKind::Trash {
            let act_empty = gio::SimpleAction::new("empty-trash", None);
            let inner_weak = Rc::downgrade(self);
            act_empty.connect_activate(move |_, _| {
                if let Some(inner) = inner_weak.upgrade() {
                    (inner.callbacks.on_empty_trash)();
                }
            });
            group.add_action(&act_empty);
            extra_section.append(Some(&tr("Empty Trash")), Some("sb.empty-trash"));
        }

        if data.kind == PlaceKind::Device && data.ejectable {
            if let Some(dev) = data.device.clone() {
                let act_eject = gio::SimpleAction::new("eject", None);
                let inner_weak = Rc::downgrade(self);
                act_eject.connect_activate(move |_, _| {
                    if let Some(inner) = inner_weak.upgrade() {
                        (inner.callbacks.on_eject_volume)(dev.clone());
                    }
                });
                group.add_action(&act_eject);
                extra_section.append(Some(&tr("Eject")), Some("sb.eject"));
            }
        }

        if extra_section.n_items() > 0 {
            menu.append_section(None, &extra_section);
        }

        self.list.insert_action_group("sb", Some(&group));

        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&self.list);
        popover.set_has_arrow(false);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));

        let slot = self.context_popover.clone();
        popover.connect_closed(move |p| {
            let mut guard = slot.borrow_mut();
            if guard.as_ref() == Some(p) {
                guard.take();
            }
            let pop_weak = p.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(pop) = pop_weak.upgrade() {
                    if pop.parent().is_some() {
                        pop.unparent();
                    }
                }
            });
        });

        *self.context_popover.borrow_mut() = Some(popover.clone());
        popover.popup();
    }
}

pub(crate) fn resolve_sidebar_selection(
    rows: &[SidebarRowData],
    location: &Path,
    preferred_row_id: Option<&str>,
) -> Option<String> {
    let mut first_match: Option<String> = None;
    for row in rows {
        let Some(target) = navigable_target(row) else {
            continue;
        };
        if !paths_match(&target, location) {
            continue;
        }
        if first_match.is_none() {
            first_match = Some(row.row_id.clone());
        }
        if preferred_row_id == Some(row.row_id.as_str()) {
            return Some(row.row_id.clone());
        }
    }
    first_match
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_layout_splits_left_and_right() {
        assert_eq!(
            split_button_layout("close,minimize,maximize:"),
            ("close,minimize,maximize", "")
        );
        assert_eq!(
            split_button_layout(":minimize,maximize,close"),
            ("", "minimize,maximize,close")
        );
        assert_eq!(split_button_layout("close:maximize"), ("close", "maximize"));
        assert_eq!(split_button_layout("close"), ("close", ""));
    }

    #[test]
    fn bookmark_vs_cloud_disambiguation_matches_finder_rules() {
        let dropbox = PathBuf::from("/home/takeshi/Dropbox");
        let rows = vec![
            SidebarRowData {
                row_id: format!("bookmark:{}", dropbox.display()),
                section: SidebarSection::Favorites,
                kind: PlaceKind::Bookmark,
                title: "Dropbox".into(),
                path: Some(dropbox.clone()),
                device: None,
                removable: true,
                ejectable: false,
            },
            SidebarRowData {
                row_id: format!("cloud:{}", dropbox.display()),
                section: SidebarSection::Cloud,
                kind: PlaceKind::CloudDrive,
                title: "Dropbox".into(),
                path: Some(dropbox.clone()),
                device: None,
                removable: false,
                ejectable: false,
            },
            SidebarRowData {
                row_id: "tag:Red".into(),
                section: SidebarSection::Tags,
                kind: PlaceKind::Tag,
                title: "Red".into(),
                path: None,
                device: None,
                removable: false,
                ejectable: false,
            },
        ];

        // Clicking Cloud Dropbox keeps cloud: row highlighted
        assert_eq!(
            resolve_sidebar_selection(&rows, &dropbox, Some("cloud:/home/takeshi/Dropbox"))
                .as_deref(),
            Some("cloud:/home/takeshi/Dropbox")
        );
        // Direct navigation without preference picks Favorites bookmark: before Cloud
        assert_eq!(
            resolve_sidebar_selection(&rows, &dropbox, None).as_deref(),
            Some("bookmark:/home/takeshi/Dropbox")
        );
        // Virtual tag navigation selects tag:Red
        assert_eq!(
            resolve_sidebar_selection(&rows, Path::new("tag:Red"), None).as_deref(),
            Some("tag:Red")
        );
        // Unmatched directory clears selection
        assert_eq!(
            resolve_sidebar_selection(&rows, Path::new("/home/takeshi/Dropbox/Work"), None),
            None
        );
    }
}
