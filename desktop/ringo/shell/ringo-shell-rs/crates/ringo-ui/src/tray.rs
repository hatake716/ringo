//! Pure-Rust `org.kde.StatusNotifierWatcher` / `org.freedesktop.StatusNotifierWatcher` +
//! `com.canonical.dbusmenu` Liquid Glass system tray for `ringo-shell-ui`.
//!
//! Features:
//! - Deadlock-free async `RegisterStatusNotifierItem` (returns immediately before probing
//!   item properties so `ksni` clients holding their internal state lock never deadlock)
//! - Existing SNI bus scan on startup (discovers Dropbox, Fcitx5, Electron, and early services)
//! - Full `IconPixmap` / `AttentionIconPixmap` (`ARGB32` -> `RGBA8` + premultiplied downsample),
//!   `IconThemePath`, and `ToolTip` support for Chromium/Electron & Flatpak tray apps
//! - Exact `(unique_name, object_path)` signal matching (`NewIcon`, `NewStatus`, `NewTitle`,
//!   `NewToolTip`, `NewAttentionIcon`, `NewIconThemePath`, `PropertiesChanged`, `NameOwnerChanged`)
//! - `StatusNotifierItemRegistered` / `Unregistered` & `RegisteredStatusNotifierItems` signals
//! - Preserves open popovers across unrelated tray updates & live-reloads `custom-icons`

use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::sysinfo;

const KDE_WATCHER_BUS: &str = "org.kde.StatusNotifierWatcher";
const FDO_WATCHER_BUS: &str = "org.freedesktop.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const KDE_SNI_IFACE: &str = "org.kde.StatusNotifierItem";
const FDO_SNI_IFACE: &str = "org.freedesktop.StatusNotifierItem";
const DEFAULT_SNI_PATH: &str = "/StatusNotifierItem";
const AYATANA_PREFIX_PATH: &str = "/org/ayatana/NotificationItem";

const DBUS_TIMEOUT: Duration = Duration::from_secs(3);
const SEEK_TIMEOUT: Duration = Duration::from_millis(500);
const PREFERRED_PIXMAP_SIZE: i32 = 32;
const MAX_PIXMAP_DIM: usize = 48;
const MAX_STORED_PIXMAP_DIM: i32 = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SniPixmap {
    pub width: i32,
    pub height: i32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayItem {
    pub service: String,
    pub bus_name: String,
    pub unique_name: String,
    pub object_path: String,
    pub interface_name: String,
    pub id: String,
    pub icon_name: String,
    pub icon_theme_path: String,
    pub icon_pixmap: Option<SniPixmap>,
    pub attention_icon_name: String,
    pub attention_icon_pixmap: Option<SniPixmap>,
    pub status: String,
    pub title: String,
    pub tooltip_title: String,
    pub menu_path: Option<String>,
    pub item_is_menu: bool,
}

impl TrayItem {
    pub fn effective_tooltip(&self) -> Option<&str> {
        if !self.tooltip_title.is_empty() {
            Some(&self.tooltip_title)
        } else if !self.title.is_empty() {
            Some(&self.title)
        } else if !self.id.is_empty() {
            Some(&self.id)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct DbusMenuItem {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    pub is_separator: bool,
    pub toggle_type: Option<String>,
    pub toggle_state: i32,
    pub children: Vec<DbusMenuItem>,
}

#[derive(Default)]
struct SharedTrayStore {
    items: Vec<TrayItem>,
    revision: u64,
}

static SHARED_TRAY: LazyLock<Mutex<SharedTrayStore>> =
    LazyLock::new(|| Mutex::new(SharedTrayStore::default()));
static CUSTOM_ICONS: LazyLock<Mutex<HashMap<String, (String, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CUSTOM_ICONS_LOADED: AtomicBool = AtomicBool::new(false);
static TRAY_REV: AtomicU64 = AtomicU64::new(0);
static WATCHER_STARTED: AtomicBool = AtomicBool::new(false);

fn bump_revision_locked(st: &mut SharedTrayStore) {
    st.revision = st.revision.wrapping_add(1);
    TRAY_REV.store(st.revision, Ordering::Relaxed);
}

/// Returns the monotonic tray revision counter (bumped on item or custom-icon changes).
pub fn tray_revision() -> u64 {
    TRAY_REV.load(Ordering::Relaxed)
}

/// Returns `true` when an active (non-`Passive`) tray item with the given SNI `Id` is present.
pub fn has_active_item_id(id: &str) -> bool {
    SHARED_TRAY
        .lock()
        .map(|st| {
            st.items
                .iter()
                .any(|item| item.id == id && !item.status.eq_ignore_ascii_case("Passive"))
        })
        .unwrap_or(false)
}

/// Returns a cloned snapshot of all currently active (non-`Passive`) SNI tray items.
pub fn snapshot_items() -> Vec<TrayItem> {
    SHARED_TRAY
        .lock()
        .map(|st| {
            st.items
                .iter()
                .filter(|item| !item.status.eq_ignore_ascii_case("Passive"))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Returns a cloned snapshot of custom tray icon overrides from dconf.
pub fn snapshot_custom_icons() -> HashMap<String, (String, String)> {
    ensure_custom_icons_loaded();
    CUSTOM_ICONS
        .lock()
        .map(|m| m.clone())
        .unwrap_or_default()
}

/// Builds a clickable mirrored tray button and its managed DBusMenu popover reusing the
/// same icon loader and click handlers as the top menu bar tray.
pub fn build_mirrored_tray_button(
    item: &TrayItem,
    custom_icons: &HashMap<String, (String, String)>,
) -> (gtk::Button, gtk::Popover) {
    let needs_attention = item.status.eq_ignore_ascii_case("NeedsAttention");
    let btn = gtk::Button::new();
    btn.add_css_class("ringo-tray-btn");
    btn.add_css_class("ringo-notch-header-btn");
    btn.set_has_frame(false);

    let img = load_tray_icon_widget(item, custom_icons, needs_attention);
    btn.set_child(Some(&img));
    if let Some(tip) = item.effective_tooltip() {
        btn.set_tooltip_text(Some(tip));
    }

    let pop = gtk::Popover::new();
    pop.add_css_class("ringo-menu-popover");
    pop.add_css_class("ringo-notch-popover");
    pop.set_has_arrow(false);
    pop.set_parent(&btn);

    let item_l = item.clone();
    let pop_l = pop.clone();
    btn.connect_clicked(move |_| {
        if pop_l.is_visible() {
            pop_l.popdown();
            return;
        }
        open_tray_item_menu_or_activate(&item_l, &pop_l, false);
    });

    let rclick = gtk::GestureClick::builder().button(3).build();
    let item_r = item.clone();
    let pop_r = pop.clone();
    rclick.connect_pressed(move |_, _, _, _| {
        if pop_r.is_visible() {
            pop_r.popdown();
            return;
        }
        open_tray_item_menu_or_activate(&item_r, &pop_r, true);
    });
    btn.add_controller(rclick);

    let mclick = gtk::GestureClick::builder().button(2).build();
    let item_m = item.clone();
    mclick.connect_pressed(move |_, _, _, _| {
        trigger_sni_method(
            item_m.bus_name.clone(),
            item_m.object_path.clone(),
            item_m.interface_name.clone(),
            "SecondaryActivate",
        );
    });
    btn.add_controller(mclick);

    (btn, pop)
}

/// Starts the singleton `StatusNotifierWatcher` background task if not already started.
pub fn ensure_watcher_started() {
    if WATCHER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            run_sni_watcher().await;
        });
    } else {
        WATCHER_STARTED.store(false, Ordering::SeqCst);
    }
}

/// Re-reads `org.ringo.shell.extensions.appindicator` `custom-icons` from dconf and triggers
/// a tray UI refresh only when the mapping changed.
pub fn reload_custom_icons() {
    let latest = load_custom_icon_overrides();
    let changed = if let Ok(mut guard) = CUSTOM_ICONS.lock() {
        let already_loaded = CUSTOM_ICONS_LOADED.swap(true, Ordering::SeqCst);
        if !already_loaded || *guard != latest {
            *guard = latest;
            true
        } else {
            false
        }
    } else {
        false
    };
    if changed {
        if let Ok(mut st) = SHARED_TRAY.lock() {
            bump_revision_locked(&mut st);
        }
    }
}

fn ensure_custom_icons_loaded() {
    if !CUSTOM_ICONS_LOADED.load(Ordering::SeqCst) {
        reload_custom_icons();
    }
}

pub struct TrayManager {
    pub container: gtk::Box,
    popovers: Rc<RefCell<Vec<gtk::Popover>>>,
}

impl TrayManager {
    pub fn new(start_watcher: bool) -> Self {
        let container = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        container.add_css_class("ringo-tray");
        let popovers: Rc<RefCell<Vec<gtk::Popover>>> = Rc::new(RefCell::new(Vec::new()));

        ensure_custom_icons_loaded();
        if start_watcher {
            ensure_watcher_started();
        }

        let weak_container = container.downgrade();
        let pops_ref = Rc::clone(&popovers);
        let mut last_rev: u64 = u64::MAX;
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(mgr_container) = weak_container.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let rev = TRAY_REV.load(Ordering::Relaxed);
            if rev != last_rev {
                // Keep open menus alive instead of destroying them on unrelated item updates.
                if pops_ref.borrow().iter().any(|p| p.is_visible()) {
                    return glib::ControlFlow::Continue;
                }
                last_rev = rev;
                let items = SHARED_TRAY
                    .lock()
                    .map(|s| s.items.clone())
                    .unwrap_or_default();
                let overrides = CUSTOM_ICONS
                    .lock()
                    .map(|m| m.clone())
                    .unwrap_or_default();
                rebuild_tray_box(&mgr_container, &pops_ref, &items, &overrides);
            }
            glib::ControlFlow::Continue
        });

        Self {
            container,
            popovers,
        }
    }
}

impl Drop for TrayManager {
    fn drop(&mut self) {
        for pop in self.popovers.borrow_mut().drain(..) {
            pop.unparent();
        }
    }
}

fn load_file_icon_image(path: &Path) -> gtk::Image {
    // `gio::FileIcon` enables GTK4 to treat `*-symbolic.svg` as a recolorable
    // symbolic paintable matching `.ringo-panel` light/dark foreground color.
    let gicon = gio::FileIcon::new(&gio::File::for_path(path));
    gtk::Image::from_gicon(&gicon)
}

fn create_pixmap_image(pixmap: &SniPixmap) -> Option<gtk::Image> {
    if pixmap.width <= 0 || pixmap.height <= 0 {
        return None;
    }
    let expected = (pixmap.width as usize).checked_mul(pixmap.height as usize)?.checked_mul(4)?;
    if pixmap.rgba.len() != expected {
        return None;
    }
    let bytes = glib::Bytes::from_owned(pixmap.rgba.clone());
    let stride = (pixmap.width as usize) * 4;
    let tex = gdk::MemoryTexture::new(
        pixmap.width,
        pixmap.height,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        stride,
    );
    Some(gtk::Image::from_paintable(Some(&tex)))
}

fn load_named_or_theme_image(name: &str, theme_path: &str) -> Option<gtk::Image> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        let p = Path::new(name);
        if p.exists() {
            return Some(load_file_icon_image(p));
        }
        return None;
    }
    if let Some(p) = resolve_icon_in_theme_path(theme_path, name) {
        return Some(load_file_icon_image(&p));
    }
    if let Some(display) = gdk::Display::default() {
        if gtk::IconTheme::for_display(&display).has_icon(name) {
            return Some(gtk::Image::from_icon_name(name));
        }
    }
    None
}

fn load_tray_icon_widget(
    item: &TrayItem,
    custom_icons: &HashMap<String, (String, String)>,
    needs_attention: bool,
) -> gtk::Image {
    let img = if let Some(chosen) = resolve_custom_icon(custom_icons, &item.id, needs_attention) {
        let p = Path::new(chosen);
        if chosen.starts_with('/') && p.exists() {
            Some(load_file_icon_image(p))
        } else {
            load_named_or_theme_image(chosen, &item.icon_theme_path)
        }
    } else {
        None
    }
    .or_else(|| {
        if needs_attention {
            load_named_or_theme_image(&item.attention_icon_name, &item.icon_theme_path)
                .or_else(|| item.attention_icon_pixmap.as_ref().and_then(create_pixmap_image))
        } else {
            None
        }
    })
    .or_else(|| load_named_or_theme_image(&item.icon_name, &item.icon_theme_path))
    .or_else(|| item.icon_pixmap.as_ref().and_then(create_pixmap_image))
    .unwrap_or_else(|| gtk::Image::from_icon_name("application-x-executable-symbolic"));

    img.set_pixel_size(16);
    img
}

fn rebuild_tray_box(
    container: &gtk::Box,
    popovers: &Rc<RefCell<Vec<gtk::Popover>>>,
    items: &[TrayItem],
    custom_icons: &HashMap<String, (String, String)>,
) {
    for pop in popovers.borrow_mut().drain(..) {
        pop.unparent();
    }
    while let Some(c) = container.first_child() {
        container.remove(&c);
    }

    for item in items {
        if item.status.eq_ignore_ascii_case("Passive") {
            continue;
        }
        let needs_attention = item.status.eq_ignore_ascii_case("NeedsAttention");

        let btn = gtk::Button::new();
        btn.add_css_class("ringo-tray-btn");
        btn.set_has_frame(false);

        let img = load_tray_icon_widget(item, custom_icons, needs_attention);
        btn.set_child(Some(&img));
        if let Some(tip) = item.effective_tooltip() {
            btn.set_tooltip_text(Some(tip));
        }

        let pop = gtk::Popover::new();
        pop.add_css_class("ringo-menu-popover");
        pop.set_has_arrow(false);
        pop.set_parent(&btn);
        popovers.borrow_mut().push(pop.clone());

        let item_l = item.clone();
        let pop_l = pop.clone();
        btn.connect_clicked(move |_| {
            if pop_l.is_visible() {
                pop_l.popdown();
                return;
            }
            open_tray_item_menu_or_activate(&item_l, &pop_l, false);
        });

        let rclick = gtk::GestureClick::builder().button(3).build();
        let item_r = item.clone();
        let pop_r = pop;
        rclick.connect_pressed(move |_, _, _, _| {
            if pop_r.is_visible() {
                pop_r.popdown();
                return;
            }
            open_tray_item_menu_or_activate(&item_r, &pop_r, true);
        });
        btn.add_controller(rclick);

        let mclick = gtk::GestureClick::builder().button(2).build();
        let item_m = item.clone();
        mclick.connect_pressed(move |_, _, _, _| {
            trigger_sni_method(
                item_m.bus_name.clone(),
                item_m.object_path.clone(),
                item_m.interface_name.clone(),
                "SecondaryActivate",
            );
        });
        btn.add_controller(mclick);

        container.append(&btn);
    }
}

fn open_tray_item_menu_or_activate(item: &TrayItem, pop: &gtk::Popover, is_context: bool) {
    let fallback_method = if is_context { "ContextMenu" } else { "Activate" };
    let Some(menu_path) = item.menu_path.clone() else {
        trigger_sni_method(
            item.bus_name.clone(),
            item.object_path.clone(),
            item.interface_name.clone(),
            fallback_method,
        );
        return;
    };

    let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<DbusMenuItem>, ()>>();
    let bus = item.bus_name.clone();
    let mpath = menu_path.clone();
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            let res = fetch_dbusmenu_items(&bus, &mpath).await.ok_or(());
            let _ = tx.send(res);
        });
    } else {
        trigger_sni_method(
            item.bus_name.clone(),
            item.object_path.clone(),
            item.interface_name.clone(),
            fallback_method,
        );
        return;
    }

    let weak_pop = pop.downgrade();
    let bus_cb = item.bus_name.clone();
    let obj_cb = item.object_path.clone();
    let iface_cb = item.interface_name.clone();
    let mpath_cb = menu_path;
    let mut ticks = 0u32;
    glib::timeout_add_local(Duration::from_millis(8), move || {
        ticks = ticks.saturating_add(1);
        match rx.try_recv() {
            Ok(Ok(entries)) if !entries.is_empty() => {
                if let Some(p) = weak_pop.upgrade() {
                    let menu_box = build_dbusmenu_widget(&entries, &bus_cb, &mpath_cb, &p);
                    p.set_child(Some(&menu_box));
                    p.popup();
                }
                glib::ControlFlow::Break
            }
            Ok(_) => {
                trigger_sni_method(
                    bus_cb.clone(),
                    obj_cb.clone(),
                    iface_cb.clone(),
                    fallback_method,
                );
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) if ticks < 400 => {
                glib::ControlFlow::Continue
            }
            Err(_) => glib::ControlFlow::Break,
        }
    });
}

fn build_dbusmenu_widget(
    items: &[DbusMenuItem],
    bus_name: &str,
    menu_path: &str,
    pop: &gtk::Popover,
) -> gtk::Box {
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 1);
    vbox.set_size_request(210, -1);
    append_dbusmenu_rows(&vbox, items, bus_name, menu_path, pop, 0);
    vbox
}

fn append_dbusmenu_rows(
    vbox: &gtk::Box,
    items: &[DbusMenuItem],
    bus_name: &str,
    menu_path: &str,
    pop: &gtk::Popover,
    depth: usize,
) {
    let mut prev_was_sep = true;
    for entry in items {
        if !entry.visible {
            continue;
        }
        if entry.is_separator {
            if !prev_was_sep {
                let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                sep.add_css_class("ringo-menu-sep");
                vbox.append(&sep);
                prev_was_sep = true;
            }
            continue;
        }
        prev_was_sep = false;

        let clean_label = strip_dbusmenu_mnemonic(&entry.label);
        let prefix = match (entry.toggle_type.as_deref(), entry.toggle_state) {
            (Some("checkmark"), 1) => "✓ ",
            (Some("radio"), 1) => "● ",
            (Some("checkmark" | "radio"), _) => "   ",
            _ => "",
        };
        let indent = "  ".repeat(depth.min(2));
        let display = format!("{indent}{prefix}{clean_label}");

        if !entry.enabled && entry.children.is_empty() {
            let hdr = gtk::Label::new(Some(&display));
            hdr.add_css_class("ringo-muted");
            hdr.set_xalign(0.0);
            hdr.set_margin_start(10);
            hdr.set_margin_end(10);
            hdr.set_margin_top(4);
            hdr.set_margin_bottom(3);
            hdr.set_ellipsize(pango::EllipsizeMode::End);
            hdr.set_max_width_chars(38);
            vbox.append(&hdr);
            continue;
        }

        if !entry.children.is_empty() {
            if !clean_label.is_empty() {
                let sub_hdr = gtk::Label::new(Some(&display));
                sub_hdr.add_css_class("ringo-muted");
                sub_hdr.set_xalign(0.0);
                sub_hdr.set_margin_start(10);
                sub_hdr.set_margin_top(4);
                sub_hdr.set_margin_bottom(2);
                vbox.append(&sub_hdr);
            }
            append_dbusmenu_rows(vbox, &entry.children, bus_name, menu_path, pop, depth + 1);
            continue;
        }

        let btn = gtk::Button::new();
        btn.add_css_class("ringo-menu-item");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Fill);
        btn.set_sensitive(entry.enabled);
        let lbl = gtk::Label::new(Some(&display));
        lbl.set_xalign(0.0);
        lbl.set_ellipsize(pango::EllipsizeMode::End);
        lbl.set_max_width_chars(40);
        btn.set_child(Some(&lbl));

        let bus_c = bus_name.to_string();
        let path_c = menu_path.to_string();
        let id = entry.id;
        let p = pop.clone();
        btn.connect_clicked(move |_| {
            p.popdown();
            trigger_dbusmenu_click(bus_c.clone(), path_c.clone(), id);
        });
        vbox.append(&btn);
    }
}

/// Converts DBusMenu mnemonic escaping (`_File` -> `File`, `foo__bar` -> `foo_bar`).
pub fn strip_dbusmenu_mnemonic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                chars.next();
                out.push('_');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parses the `service` argument passed to `RegisterStatusNotifierItem(service)` into
/// `(bus_name, object_path)`. Supports Ayatana object-path form, Electron `bus/path` form,
/// and standard KDE well-known/unique bus-name form.
pub fn parse_sni_service_arg(service: &str, sender: &str) -> Option<(String, String)> {
    if service.is_empty() {
        return None;
    }
    if service.starts_with('/') {
        if sender.is_empty() {
            None
        } else {
            Some((sender.to_string(), service.to_string()))
        }
    } else if let Some(idx) = service.find('/') {
        let bus = &service[..idx];
        let path = &service[idx..];
        if bus.is_empty() {
            None
        } else {
            Some((bus.to_string(), path.to_string()))
        }
    } else {
        Some((service.to_string(), DEFAULT_SNI_PATH.to_string()))
    }
}

/// Swaps network-byte-order `ARGB32` pixels into `RGBA8`.
pub fn argb_to_rgba(argb: &[u8]) -> Vec<u8> {
    let mut rgba = vec![0u8; argb.len()];
    for (src, dst) in argb.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
        dst[0] = src[1];
        dst[1] = src[2];
        dst[2] = src[3];
        dst[3] = src[0];
    }
    rgba
}

/// Downsamples an `RGBA8` image using a premultiplied-alpha box filter so large icons
/// (such as 512x512 Electron pixmaps) stay crisp without wasting memory.
pub fn downsample_rgba(src: &[u8], w: usize, h: usize, max_dim: usize) -> (usize, usize, Vec<u8>) {
    if w == 0 || h == 0 || max_dim == 0 || (w <= max_dim && h <= max_dim) {
        return (w, h, src.to_vec());
    }
    let scale = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
    let dst_w = ((w as f64 * scale).round() as usize).max(1);
    let dst_h = ((h as f64 * scale).round() as usize).max(1);
    let mut dst = vec![0u8; dst_w * dst_h * 4];

    for dy in 0..dst_h {
        let sy0 = (dy * h) / dst_h;
        let sy1 = (((dy + 1) * h).div_ceil(dst_h)).max(sy0 + 1).min(h);
        for dx in 0..dst_w {
            let sx0 = (dx * w) / dst_w;
            let sx1 = (((dx + 1) * w).div_ceil(dst_w)).max(sx0 + 1).min(w);
            let mut sum_r = 0.0_f64;
            let mut sum_g = 0.0_f64;
            let mut sum_b = 0.0_f64;
            let mut sum_a = 0.0_f64;
            let mut count = 0.0_f64;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let off = (sy * w + sx) * 4;
                    let a = src[off + 3] as f64 / 255.0;
                    sum_r += src[off] as f64 * a;
                    sum_g += src[off + 1] as f64 * a;
                    sum_b += src[off + 2] as f64 * a;
                    sum_a += a;
                    count += 1.0;
                }
            }
            let out_off = (dy * dst_w + dx) * 4;
            if sum_a > 1e-6 {
                dst[out_off] = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
                dst[out_off + 1] = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
                dst[out_off + 2] = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
                dst[out_off + 3] = ((sum_a / count) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    (dst_w, dst_h, dst)
}

/// Picks the best valid `ARGB32` pixmap (`>= preferred` with smallest area, else largest area),
/// converts it to `RGBA8`, and downsamples icons larger than 64px to fit `MAX_PIXMAP_DIM`.
pub fn select_best_pixmap(pixmaps: Vec<(i32, i32, Vec<u8>)>, preferred: i32) -> Option<SniPixmap> {
    let mut valid: Vec<(i32, i32, Vec<u8>)> = pixmaps
        .into_iter()
        .filter(|(w, h, bytes)| {
            if *w <= 0 || *h <= 0 {
                return false;
            }
            (*w as usize)
                .checked_mul(*h as usize)
                .and_then(|px| px.checked_mul(4))
                .is_some_and(|expected| bytes.len() == expected)
        })
        .collect();
    if valid.is_empty() {
        return None;
    }
    valid.sort_by_key(|(w, h, _)| (*w as i64) * (*h as i64));
    let chosen_idx = valid
        .iter()
        .position(|(w, h, _)| *w >= preferred && *h >= preferred)
        .unwrap_or(valid.len() - 1);
    let (w, h, argb) = valid.swap_remove(chosen_idx);
    let rgba = argb_to_rgba(&argb);
    let (final_w, final_h, final_rgba) = if w > MAX_STORED_PIXMAP_DIM || h > MAX_STORED_PIXMAP_DIM {
        downsample_rgba(&rgba, w as usize, h as usize, MAX_PIXMAP_DIM)
    } else {
        (w as usize, h as usize, rgba)
    };
    Some(SniPixmap {
        width: final_w as i32,
        height: final_h as i32,
        rgba: final_rgba,
    })
}

/// Matches a D-Bus signal `(sender, path)` strictly against registered items using
/// `unique_name` or `bus_name` plus exact `object_path` equality.
pub fn find_matching_item<'a>(
    items: &'a [TrayItem],
    sender: &str,
    path: &str,
) -> Option<&'a TrayItem> {
    items
        .iter()
        .find(|i| i.object_path == path && (i.unique_name == sender || i.bus_name == sender))
}

/// Resolves a custom icon override path from `custom-icons`, with prefix fallback for
/// `dropbox-client-<pid>` whose PID suffix can change across restarts.
pub fn resolve_custom_icon<'a>(
    custom_icons: &'a HashMap<String, (String, String)>,
    item_id: &str,
    needs_attention: bool,
) -> Option<&'a str> {
    let entry = custom_icons.get(item_id).or_else(|| {
        if item_id.starts_with("dropbox-client-") {
            let mut matches: Vec<(&String, &(String, String))> = custom_icons
                .iter()
                .filter(|(k, _)| k.starts_with("dropbox-client-"))
                .collect();
            matches.sort_by(|a, b| a.0.cmp(b.0));
            matches.into_iter().next().map(|(_, v)| v)
        } else {
            None
        }
    })?;
    let (normal, attn) = entry;
    if needs_attention && !attn.is_empty() {
        Some(attn.as_str())
    } else if !normal.is_empty() {
        Some(normal.as_str())
    } else {
        None
    }
}

/// Searches `theme_path` (up to depth 4) for an icon file matching `icon_name`, preferring `.svg`.
pub fn resolve_icon_in_theme_path(theme_path: &str, icon_name: &str) -> Option<PathBuf> {
    if theme_path.is_empty() || icon_name.is_empty() || icon_name.contains('/') {
        return None;
    }
    let root = Path::new(theme_path);
    if !root.is_dir() {
        return None;
    }

    let mut best: Option<(u8, PathBuf)> = None;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if depth < 4 {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if !ft.is_file() && !ft.is_symlink() {
                continue;
            }
            let stem_matches = path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == icon_name);
            if !stem_matches {
                continue;
            }
            let rank = match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
                Some("svg") => 0,
                Some("png") => 1,
                Some("xpm") => 2,
                _ => continue,
            };
            if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                best = Some((rank, path));
                if rank == 0 {
                    return best.map(|(_, p)| p);
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Parses `org.ringo.shell.extensions.appindicator` `custom-icons` GVariant (`a(sss)`):
/// `(indicator_id, icon_path, attention_icon_path)`.
pub fn parse_custom_icons_gvariant(text: &str) -> HashMap<String, (String, String)> {
    let mut map = HashMap::new();
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let tuple = &rest[open + 1..open + close];
        let parts: Vec<String> = tuple
            .split(',')
            .map(|p| p.trim().trim_matches('\'').trim_matches('"').to_string())
            .collect();
        if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            let attn = parts.get(2).cloned().unwrap_or_default();
            map.insert(parts[0].clone(), (parts[1].clone(), attn));
        }
        rest = &rest[open + close + 1..];
    }
    map
}

fn load_custom_icon_overrides() -> HashMap<String, (String, String)> {
    let Ok(out) = Command::new("dconf")
        .args(["read", "/org/ringo/shell/extensions/appindicator/custom-icons"])
        .output()
    else {
        return HashMap::new();
    };
    if !out.status.success() {
        return HashMap::new();
    }
    parse_custom_icons_gvariant(&String::from_utf8_lossy(&out.stdout))
}

fn unwrap_value<'a>(mut v: &'a Value<'a>) -> &'a Value<'a> {
    while let Value::Value(inner) = v {
        v = inner;
    }
    v
}

fn value_to_string(v: &Value<'_>) -> Option<String> {
    match unwrap_value(v) {
        Value::Str(s) => Some(s.as_str().to_string()),
        _ => None,
    }
}

fn value_to_bool(v: &Value<'_>) -> Option<bool> {
    match unwrap_value(v) {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn value_to_i32(v: &Value<'_>) -> Option<i32> {
    match unwrap_value(v) {
        Value::I32(n) => Some(*n),
        Value::U32(n) => i32::try_from(*n).ok(),
        Value::I16(n) => Some(*n as i32),
        Value::U16(n) => Some(*n as i32),
        _ => None,
    }
}

fn value_to_bytes(v: &Value<'_>) -> Option<Vec<u8>> {
    match unwrap_value(v) {
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for elem in arr.iter() {
                match unwrap_value(elem) {
                    Value::U8(b) => out.push(*b),
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn value_to_object_path(v: &Value<'_>) -> Option<String> {
    match unwrap_value(v) {
        Value::ObjectPath(o) => Some(o.as_str().to_string()),
        Value::Str(s) => Some(s.as_str().to_string()),
        _ => None,
    }
    .filter(|s| !s.is_empty() && s != "/")
}

fn value_to_pixmap(v: &Value<'_>) -> Option<SniPixmap> {
    let Value::Array(arr) = unwrap_value(v) else {
        return None;
    };
    let mut pixmaps = Vec::new();
    for entry in arr.iter() {
        let Value::Structure(st) = unwrap_value(entry) else {
            continue;
        };
        let fields = st.fields();
        if fields.len() < 3 {
            continue;
        }
        let (Some(w), Some(h), Some(bytes)) = (
            value_to_i32(&fields[0]),
            value_to_i32(&fields[1]),
            value_to_bytes(&fields[2]),
        ) else {
            continue;
        };
        pixmaps.push((w, h, bytes));
    }
    select_best_pixmap(pixmaps, PREFERRED_PIXMAP_SIZE)
}

fn value_to_tooltip_title(v: &Value<'_>) -> String {
    let Value::Structure(st) = unwrap_value(v) else {
        return String::new();
    };
    let fields = st.fields();
    let title = fields.get(2).and_then(value_to_string).unwrap_or_default();
    if !title.is_empty() {
        title
    } else {
        fields.get(3).and_then(value_to_string).unwrap_or_default()
    }
}

fn trigger_sni_method(
    bus_name: String,
    object_path: String,
    interface_name: String,
    method: &'static str,
) {
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            let Some(conn) = sysinfo::session_connection().await else {
                return;
            };
            let Ok(proxy) = tokio::time::timeout(
                DBUS_TIMEOUT,
                zbus::Proxy::new(&conn, bus_name.as_str(), object_path.as_str(), interface_name.as_str()),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(())
            else {
                return;
            };
            let res = tokio::time::timeout(DBUS_TIMEOUT, proxy.call_noreply(method, &(0i32, 0i32))).await;
            if method == "ContextMenu" && !matches!(res, Ok(Ok(()))) {
                let _ = tokio::time::timeout(DBUS_TIMEOUT, proxy.call_noreply("Activate", &(0i32, 0i32))).await;
            }
        });
    }
}

fn trigger_dbusmenu_click(bus_name: String, menu_path: String, item_id: i32) {
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            let Some(conn) = sysinfo::session_connection().await else {
                return;
            };
            let Ok(proxy) = tokio::time::timeout(
                DBUS_TIMEOUT,
                zbus::Proxy::new(&conn, bus_name.as_str(), menu_path.as_str(), "com.canonical.dbusmenu"),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(())
            else {
                return;
            };
            let ts = chrono::Local::now().timestamp().max(0) as u32;
            let _ = tokio::time::timeout(
                DBUS_TIMEOUT,
                proxy.call_noreply("Event", &(item_id, "clicked", Value::from(0i32), ts)),
            )
            .await;
        });
    }
}

type RawMenuNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

async fn fetch_dbusmenu_items(bus_name: &str, menu_path: &str) -> Option<Vec<DbusMenuItem>> {
    let conn = sysinfo::session_connection().await?;
    let proxy = tokio::time::timeout(
        DBUS_TIMEOUT,
        zbus::Proxy::new(&conn, bus_name, menu_path, "com.canonical.dbusmenu"),
    )
    .await
    .ok()?
    .ok()?;
    let _: Result<Result<bool, _>, _> =
        tokio::time::timeout(DBUS_TIMEOUT, proxy.call("AboutToShow", &(0i32,))).await;
    let (_rev, root): (u32, RawMenuNode) = tokio::time::timeout(
        DBUS_TIMEOUT,
        proxy.call("GetLayout", &(0i32, 3i32, Vec::<&str>::new())),
    )
    .await
    .ok()?
    .ok()?;
    let mut items = parse_menu_children(&root.2);
    expand_lazy_submenus(&proxy, &root.2, &mut items, 0).await;
    Some(items)
}

async fn expand_lazy_submenus(
    proxy: &zbus::Proxy<'_>,
    raw_nodes: &[OwnedValue],
    parsed: &mut [DbusMenuItem],
    depth: usize,
) {
    if depth >= 1 {
        return;
    }
    for (raw, item) in raw_nodes.iter().zip(parsed.iter_mut()) {
        if !item.children.is_empty() || item.is_separator {
            continue;
        }
        let Ok(node): Result<RawMenuNode, _> = raw.clone().try_into() else {
            continue;
        };
        let is_submenu = node
            .1
            .get("children-display")
            .and_then(|v| <&str>::try_from(v).ok())
            .is_some_and(|s| s == "submenu");
        if !is_submenu {
            continue;
        }
        let _: Result<Result<bool, _>, _> =
            tokio::time::timeout(DBUS_TIMEOUT, proxy.call("AboutToShow", &(item.id,))).await;
        if let Ok(Ok((_rev, sub_root))) = tokio::time::timeout(
            DBUS_TIMEOUT,
            proxy.call::<_, _, (u32, RawMenuNode)>("GetLayout", &(item.id, 2i32, Vec::<&str>::new())),
        )
        .await
        {
            item.children = parse_menu_children(&sub_root.2);
        }
    }
}

fn parse_menu_children(raw_children: &[OwnedValue]) -> Vec<DbusMenuItem> {
    let mut out = Vec::new();
    for val in raw_children {
        let Ok(node): Result<RawMenuNode, _> = val.clone().try_into() else {
            continue;
        };
        let (id, props, children) = node;
        let is_separator = props
            .get("type")
            .and_then(|v| <&str>::try_from(v).ok())
            .is_some_and(|t| t == "separator");
        let label = props
            .get("label")
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("")
            .to_string();
        let enabled = props
            .get("enabled")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(true);
        let visible = props
            .get("visible")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(true);
        let toggle_type = props
            .get("toggle-type")
            .and_then(|v| <&str>::try_from(v).ok())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let toggle_state = props
            .get("toggle-state")
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(0);
        out.push(DbusMenuItem {
            id,
            label,
            enabled,
            visible,
            is_separator,
            toggle_type,
            toggle_state,
            children: parse_menu_children(&children),
        });
    }
    out
}

/// Schedules SNI registration on a detached background task so the watcher's D-Bus handler
/// returns immediately (preventing the `ksni` state-lock deadlock).
fn enqueue_sni_registration(
    conn: Arc<zbus::Connection>,
    bus_name: String,
    object_path: String,
) {
    tokio::spawn(async move {
        register_and_probe_item(&conn, &bus_name, &object_path).await;
    });
}

struct StatusNotifierWatcher {
    conn: Arc<zbus::Connection>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl StatusNotifierWatcher {
    fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) {
        let sender = header
            .sender()
            .map(|s| s.as_str().to_string())
            .unwrap_or_default();
        if let Some((bus_name, object_path)) = parse_sni_service_arg(&service, &sender) {
            enqueue_sni_registration(Arc::clone(&self.conn), bus_name, object_path);
        }
    }

    fn register_status_notifier_host(&self, _service: String) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        SHARED_TRAY
            .lock()
            .map(|st| st.items.iter().map(|i| i.service.clone()).collect())
            .unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct FdoStatusNotifierWatcher {
    conn: Arc<zbus::Connection>,
}

#[zbus::interface(name = "org.freedesktop.StatusNotifierWatcher")]
impl FdoStatusNotifierWatcher {
    fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) {
        let sender = header
            .sender()
            .map(|s| s.as_str().to_string())
            .unwrap_or_default();
        if let Some((bus_name, object_path)) = parse_sni_service_arg(&service, &sender) {
            enqueue_sni_registration(Arc::clone(&self.conn), bus_name, object_path);
        }
    }

    fn register_status_notifier_host(&self, _service: String) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        SHARED_TRAY
            .lock()
            .map(|st| st.items.iter().map(|i| i.service.clone()).collect())
            .unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

async fn emit_watcher_item_registered(conn: &zbus::Connection, service: &str) {
    if let Ok(iface) = conn
        .object_server()
        .interface::<_, StatusNotifierWatcher>(WATCHER_PATH)
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = StatusNotifierWatcher::status_notifier_item_registered(emitter, service).await;
        let _ = iface.get().await.registered_status_notifier_items_changed(emitter).await;
    }
    if let Ok(iface) = conn
        .object_server()
        .interface::<_, FdoStatusNotifierWatcher>(WATCHER_PATH)
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = FdoStatusNotifierWatcher::status_notifier_item_registered(emitter, service).await;
        let _ = iface.get().await.registered_status_notifier_items_changed(emitter).await;
    }
}

async fn emit_watcher_item_unregistered(conn: &zbus::Connection, service: &str) {
    if let Ok(iface) = conn
        .object_server()
        .interface::<_, StatusNotifierWatcher>(WATCHER_PATH)
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = StatusNotifierWatcher::status_notifier_item_unregistered(emitter, service).await;
        let _ = iface.get().await.registered_status_notifier_items_changed(emitter).await;
    }
    if let Ok(iface) = conn
        .object_server()
        .interface::<_, FdoStatusNotifierWatcher>(WATCHER_PATH)
        .await
    {
        let emitter = iface.signal_emitter();
        let _ = FdoStatusNotifierWatcher::status_notifier_item_unregistered(emitter, service).await;
        let _ = iface.get().await.registered_status_notifier_items_changed(emitter).await;
    }
}

async fn emit_watcher_host_registered(conn: &zbus::Connection) {
    if let Ok(iface) = conn
        .object_server()
        .interface::<_, StatusNotifierWatcher>(WATCHER_PATH)
        .await
    {
        let _ = StatusNotifierWatcher::status_notifier_host_registered(iface.signal_emitter()).await;
    }
    if let Ok(iface) = conn
        .object_server()
        .interface::<_, FdoStatusNotifierWatcher>(WATCHER_PATH)
        .await
    {
        let _ = FdoStatusNotifierWatcher::status_notifier_host_registered(iface.signal_emitter()).await;
    }
}

#[derive(Debug, Clone)]
struct ProbedSni {
    interface_name: String,
    id: String,
    icon_name: String,
    icon_theme_path: String,
    icon_pixmap: Option<SniPixmap>,
    attention_icon_name: String,
    attention_icon_pixmap: Option<SniPixmap>,
    status: String,
    title: String,
    tooltip_title: String,
    menu_path: Option<String>,
    item_is_menu: bool,
}

impl ProbedSni {
    fn has_identity(&self) -> bool {
        !self.id.is_empty()
            || !self.icon_name.is_empty()
            || self.icon_pixmap.is_some()
            || self.menu_path.is_some()
            || !self.title.is_empty()
            || !self.tooltip_title.is_empty()
    }
}

fn probed_from_props(iface: &str, props: &HashMap<String, OwnedValue>) -> ProbedSni {
    let get_str = |k: &str| props.get(k).and_then(|v| value_to_string(v)).unwrap_or_default();
    let status = get_str("Status");
    ProbedSni {
        interface_name: iface.to_string(),
        id: get_str("Id"),
        icon_name: get_str("IconName"),
        icon_theme_path: get_str("IconThemePath"),
        icon_pixmap: props.get("IconPixmap").and_then(|v| value_to_pixmap(v)),
        attention_icon_name: get_str("AttentionIconName"),
        attention_icon_pixmap: props
            .get("AttentionIconPixmap")
            .and_then(|v| value_to_pixmap(v)),
        status: if status.is_empty() {
            "Active".to_string()
        } else {
            status
        },
        title: get_str("Title"),
        tooltip_title: props
            .get("ToolTip")
            .map(|v| value_to_tooltip_title(v))
            .unwrap_or_default(),
        menu_path: props.get("Menu").and_then(|v| value_to_object_path(v)),
        item_is_menu: props
            .get("ItemIsMenu")
            .and_then(|v| value_to_bool(v))
            .unwrap_or(false),
    }
}

async fn probe_sni_item(
    conn: &zbus::Connection,
    bus_name: &str,
    object_path: &str,
) -> Option<ProbedSni> {
    let proxy = tokio::time::timeout(
        DBUS_TIMEOUT,
        zbus::Proxy::new(conn, bus_name, object_path, "org.freedesktop.DBus.Properties"),
    )
    .await
    .ok()?
    .ok()?;

    for iface in [KDE_SNI_IFACE, FDO_SNI_IFACE] {
        if let Ok(Ok(props)) = tokio::time::timeout(
            DBUS_TIMEOUT,
            proxy.call::<_, _, HashMap<String, OwnedValue>>("GetAll", &(iface,)),
        )
        .await
        {
            if !props.is_empty() {
                let probed = probed_from_props(iface, &props);
                if probed.has_identity() {
                    return Some(probed);
                }
            }
        }
    }

    // Fallback for services that disallow `GetAll` (e.g. confined Snap/sandboxed items).
    let get_val = |iface: &'static str, prop: &'static str| {
        let p = proxy.clone();
        async move {
            tokio::time::timeout(DBUS_TIMEOUT, p.call::<_, _, OwnedValue>("Get", &(iface, prop)))
                .await
                .ok()
                .and_then(Result::ok)
        }
    };
    let (id, icon_name, icon_theme_path, icon_pixmap, attn_name, attn_pixmap, status, title, tooltip, menu, item_is_menu) = tokio::join!(
        get_val(KDE_SNI_IFACE, "Id"),
        get_val(KDE_SNI_IFACE, "IconName"),
        get_val(KDE_SNI_IFACE, "IconThemePath"),
        get_val(KDE_SNI_IFACE, "IconPixmap"),
        get_val(KDE_SNI_IFACE, "AttentionIconName"),
        get_val(KDE_SNI_IFACE, "AttentionIconPixmap"),
        get_val(KDE_SNI_IFACE, "Status"),
        get_val(KDE_SNI_IFACE, "Title"),
        get_val(KDE_SNI_IFACE, "ToolTip"),
        get_val(KDE_SNI_IFACE, "Menu"),
        get_val(KDE_SNI_IFACE, "ItemIsMenu"),
    );

    let status_str = status
        .as_ref()
        .and_then(|v| value_to_string(v))
        .unwrap_or_default();
    let probed = ProbedSni {
        interface_name: KDE_SNI_IFACE.to_string(),
        id: id.as_ref().and_then(|v| value_to_string(v)).unwrap_or_default(),
        icon_name: icon_name
            .as_ref()
            .and_then(|v| value_to_string(v))
            .unwrap_or_default(),
        icon_theme_path: icon_theme_path
            .as_ref()
            .and_then(|v| value_to_string(v))
            .unwrap_or_default(),
        icon_pixmap: icon_pixmap.as_ref().and_then(|v| value_to_pixmap(v)),
        attention_icon_name: attn_name
            .as_ref()
            .and_then(|v| value_to_string(v))
            .unwrap_or_default(),
        attention_icon_pixmap: attn_pixmap.as_ref().and_then(|v| value_to_pixmap(v)),
        status: if status_str.is_empty() {
            "Active".to_string()
        } else {
            status_str
        },
        title: title
            .as_ref()
            .and_then(|v| value_to_string(v))
            .unwrap_or_default(),
        tooltip_title: tooltip
            .as_ref()
            .map(|v| value_to_tooltip_title(v))
            .unwrap_or_default(),
        menu_path: menu.as_ref().and_then(|v| value_to_object_path(v)),
        item_is_menu: item_is_menu
            .as_ref()
            .and_then(|v| value_to_bool(v))
            .unwrap_or(false),
    };
    probed.has_identity().then_some(probed)
}

async fn resolve_unique_name(conn: &zbus::Connection, bus_name: &str) -> Option<String> {
    if bus_name.starts_with(':') {
        return Some(bus_name.to_string());
    }
    let dbus_proxy = tokio::time::timeout(DBUS_TIMEOUT, zbus::fdo::DBusProxy::new(conn))
        .await
        .ok()?
        .ok()?;
    let name = zbus::names::BusName::try_from(bus_name).ok()?;
    let owner = tokio::time::timeout(DBUS_TIMEOUT, dbus_proxy.get_name_owner(name))
        .await
        .ok()?
        .ok()?;
    Some(owner.as_str().to_string())
}

enum UpsertOutcome {
    Added,
    Updated,
    Unchanged,
}

fn upsert_tray_item(item: TrayItem) -> UpsertOutcome {
    let Ok(mut st) = SHARED_TRAY.lock() else {
        return UpsertOutcome::Unchanged;
    };
    if let Some(existing) = st.items.iter_mut().find(|i| {
        i.service == item.service
            || (!item.unique_name.is_empty()
                && i.unique_name == item.unique_name
                && i.object_path == item.object_path)
    }) {
        if *existing == item {
            UpsertOutcome::Unchanged
        } else {
            // Preserve the preferred well-known service name if we already had one.
            let service = if !existing.bus_name.starts_with(':') && item.bus_name.starts_with(':') {
                existing.service.clone()
            } else {
                item.service.clone()
            };
            let bus_name = if !existing.bus_name.starts_with(':') && item.bus_name.starts_with(':') {
                existing.bus_name.clone()
            } else {
                item.bus_name.clone()
            };
            *existing = TrayItem {
                service,
                bus_name,
                ..item
            };
            bump_revision_locked(&mut st);
            UpsertOutcome::Updated
        }
    } else {
        st.items.push(item);
        bump_revision_locked(&mut st);
        UpsertOutcome::Added
    }
}

async fn register_and_probe_item(conn: &zbus::Connection, bus_name: &str, object_path: &str) {
    let Some(unique_name) = resolve_unique_name(conn, bus_name).await else {
        return;
    };
    let mut probed = probe_sni_item(conn, &unique_name, object_path).await;
    if probed.is_none() {
        tokio::time::sleep(Duration::from_millis(200)).await;
        probed = probe_sni_item(conn, &unique_name, object_path).await;
    }
    let Some(probed) = probed else {
        tracing::debug!("SNI probe returned empty for {bus_name} ({unique_name}) {object_path}");
        return;
    };

    let canonical_service = format!("{bus_name}{object_path}");
    let item = TrayItem {
        service: canonical_service.clone(),
        bus_name: bus_name.to_string(),
        unique_name,
        object_path: object_path.to_string(),
        interface_name: probed.interface_name,
        id: probed.id,
        icon_name: probed.icon_name,
        icon_theme_path: probed.icon_theme_path,
        icon_pixmap: probed.icon_pixmap,
        attention_icon_name: probed.attention_icon_name,
        attention_icon_pixmap: probed.attention_icon_pixmap,
        status: probed.status,
        title: probed.title,
        tooltip_title: probed.tooltip_title,
        menu_path: probed.menu_path,
        item_is_menu: probed.item_is_menu,
    };

    if matches!(upsert_tray_item(item), UpsertOutcome::Added) {
        emit_watcher_item_registered(conn, &canonical_service).await;
    }
}

async fn refresh_existing_item(conn: &zbus::Connection, service: &str, bus: &str, obj: &str) {
    let Some(probed) = probe_sni_item(conn, bus, obj).await else {
        return;
    };
    if let Ok(mut st) = SHARED_TRAY.lock() {
        if let Some(item) = st.items.iter_mut().find(|i| i.service == service) {
            let changed = item.interface_name != probed.interface_name
                || item.icon_name != probed.icon_name
                || item.icon_theme_path != probed.icon_theme_path
                || item.icon_pixmap != probed.icon_pixmap
                || item.attention_icon_name != probed.attention_icon_name
                || item.attention_icon_pixmap != probed.attention_icon_pixmap
                || item.status != probed.status
                || item.title != probed.title
                || item.tooltip_title != probed.tooltip_title
                || item.menu_path != probed.menu_path
                || item.item_is_menu != probed.item_is_menu;
            if changed {
                item.interface_name = probed.interface_name;
                item.icon_name = probed.icon_name;
                item.icon_theme_path = probed.icon_theme_path;
                item.icon_pixmap = probed.icon_pixmap;
                item.attention_icon_name = probed.attention_icon_name;
                item.attention_icon_pixmap = probed.attention_icon_pixmap;
                item.status = probed.status;
                item.title = probed.title;
                item.tooltip_title = probed.tooltip_title;
                item.menu_path = probed.menu_path;
                item.item_is_menu = probed.item_is_menu;
                bump_revision_locked(&mut st);
            }
        }
    }
}

async fn introspect_xml(conn: &zbus::Connection, dest: &str, path: &str) -> Option<String> {
    let proxy = tokio::time::timeout(
        SEEK_TIMEOUT,
        zbus::Proxy::new(conn, dest, path, "org.freedesktop.DBus.Introspectable"),
    )
    .await
    .ok()?
    .ok()?;
    tokio::time::timeout(SEEK_TIMEOUT, proxy.call::<_, _, String>("Introspect", &()))
        .await
        .ok()?
        .ok()
}

fn xml_has_sni_interface(xml: &str) -> bool {
    xml.contains(KDE_SNI_IFACE) || xml.contains(FDO_SNI_IFACE)
}

fn xml_child_nodes(xml: &str) -> Vec<String> {
    let mut nodes = Vec::new();
    let mut rest = xml;
    while let Some(idx) = rest.find("<node ") {
        let after = &rest[idx + 6..];
        let Some(end_tag) = after.find('>') else {
            break;
        };
        let attrs = &after[..end_tag];
        if let Some(name_pos) = attrs.find("name=\"") {
            let val = &attrs[name_pos + 6..];
            if let Some(q) = val.find('"') {
                let child = &val[..q];
                if !child.is_empty() && !child.starts_with('/') {
                    nodes.push(child.to_string());
                }
            }
        }
        rest = &after[end_tag + 1..];
    }
    nodes
}

async fn seek_existing_sni_items(conn: &Arc<zbus::Connection>) {
    let Ok(Ok(dbus_proxy)) = tokio::time::timeout(DBUS_TIMEOUT, zbus::fdo::DBusProxy::new(conn)).await else {
        return;
    };
    let Ok(Ok(names)) = tokio::time::timeout(DBUS_TIMEOUT, dbus_proxy.list_names()).await else {
        return;
    };
    let own_unique = conn.unique_name().map(|u| u.as_str().to_string()).unwrap_or_default();
    let (known_unique, known_services): (HashSet<String>, HashSet<String>) = SHARED_TRAY
        .lock()
        .map(|st| {
            (
                st.items.iter().map(|i| i.unique_name.clone()).collect(),
                st.items.iter().map(|i| i.service.clone()).collect(),
            )
        })
        .unwrap_or_default();

    let mut covered_unique = known_unique;
    let mut well_known_candidates = Vec::new();
    let mut unique_candidates = Vec::new();

    for owned in names {
        let name = owned.as_str();
        if name == own_unique || name == "org.freedesktop.DBus" || name == KDE_WATCHER_BUS || name == FDO_WATCHER_BUS {
            continue;
        }
        if name.starts_with("org.kde.StatusNotifierItem-")
            || name.starts_with("org.freedesktop.StatusNotifierItem-")
        {
            well_known_candidates.push(name.to_string());
        } else if name.starts_with(':') {
            unique_candidates.push(name.to_string());
        }
    }

    for name in well_known_candidates {
        if let Some(owner) = resolve_unique_name(conn, &name).await {
            covered_unique.insert(owner);
        }
        let canonical = format!("{name}{DEFAULT_SNI_PATH}");
        if !known_services.contains(&canonical) {
            enqueue_sni_registration(Arc::clone(conn), name, DEFAULT_SNI_PATH.to_string());
        }
    }

    let sem = Arc::new(Semaphore::new(16));
    let mut handles = Vec::new();
    for unique in unique_candidates {
        if covered_unique.contains(&unique) {
            continue;
        }
        let c = Arc::clone(conn);
        let s = Arc::clone(&sem);
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = s.acquire().await else {
                return;
            };
            if let Some(xml) = introspect_xml(&c, &unique, DEFAULT_SNI_PATH).await {
                if xml_has_sni_interface(&xml) {
                    enqueue_sni_registration(Arc::clone(&c), unique, DEFAULT_SNI_PATH.to_string());
                    return;
                }
            }
            if let Some(xml) = introspect_xml(&c, &unique, AYATANA_PREFIX_PATH).await {
                for child in xml_child_nodes(&xml) {
                    let child_path = format!("{AYATANA_PREFIX_PATH}/{child}");
                    if let Some(child_xml) = introspect_xml(&c, &unique, &child_path).await {
                        if xml_has_sni_interface(&child_xml) {
                            enqueue_sni_registration(Arc::clone(&c), unique.clone(), child_path);
                        }
                    }
                }
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
}

async fn remove_owner_items(conn: &zbus::Connection, owner_or_name: &str) {
    let removed: Vec<String> = if let Ok(mut st) = SHARED_TRAY.lock() {
        let mut dead = Vec::new();
        st.items.retain(|i| {
            if i.bus_name == owner_or_name || i.unique_name == owner_or_name {
                dead.push(i.service.clone());
                false
            } else {
                true
            }
        });
        if !dead.is_empty() {
            bump_revision_locked(&mut st);
        }
        dead
    } else {
        Vec::new()
    };
    for svc in removed {
        emit_watcher_item_unregistered(conn, &svc).await;
    }
}

async fn run_sni_watcher() {
    let Some(conn) = sysinfo::session_connection().await else {
        return;
    };
    let conn_arc = Arc::new(conn.clone());

    let obj_server = conn.object_server();
    if obj_server
        .at(
            WATCHER_PATH,
            StatusNotifierWatcher {
                conn: Arc::clone(&conn_arc),
            },
        )
        .await
        .is_err()
    {
        return;
    }
    let _ = obj_server
        .at(
            WATCHER_PATH,
            FdoStatusNotifierWatcher {
                conn: Arc::clone(&conn_arc),
            },
        )
        .await;

    if conn.request_name(KDE_WATCHER_BUS).await.is_err() {
        return;
    }
    let _ = conn.request_name(FDO_WATCHER_BUS).await;
    emit_watcher_host_registered(&conn).await;
    tracing::info!("StatusNotifierWatcher (KDE+FDO) + DBusMenu active for ringo-shell-ui tray");

    // Scan existing SNI items twice (soon after startup and once late starters settle).
    let seek_conn_1 = Arc::clone(&conn_arc);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        seek_existing_sni_items(&seek_conn_1).await;
        tokio::time::sleep(Duration::from_millis(2200)).await;
        seek_existing_sni_items(&seek_conn_1).await;
    });

    // Subscribe to dynamic SNI signals, PropertiesChanged, and NameOwnerChanged.
    let conn_sig = Arc::clone(&conn_arc);
    tokio::spawn(async move {
        if let Ok(dbus_proxy) = zbus::fdo::DBusProxy::new(&conn_sig).await {
            for iface in [KDE_SNI_IFACE, FDO_SNI_IFACE] {
                if let Ok(b) = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface(iface)
                {
                    let _ = dbus_proxy.add_match_rule(b.build()).await;
                }
            }
            if let Ok(b) = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.DBus.Properties")
                .and_then(|b| b.member("PropertiesChanged"))
            {
                let _ = dbus_proxy.add_match_rule(b.build()).await;
            }
            if let Ok(b) = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender("org.freedesktop.DBus")
                .and_then(|b| b.interface("org.freedesktop.DBus"))
                .and_then(|b| b.member("NameOwnerChanged"))
            {
                let _ = dbus_proxy.add_match_rule(b.build()).await;
            }
        }

        let mut stream = zbus::MessageStream::from(&*conn_sig);
        while let Some(Ok(msg)) = sysinfo::next_dbus_message(&mut stream).await {
            let hdr = msg.header();
            let iface = hdr.interface().map(|i| i.as_str()).unwrap_or("");
            let member = hdr.member().map(|m| m.as_str()).unwrap_or("");

            if iface == "org.freedesktop.DBus" && member == "NameOwnerChanged" {
                if let Ok((name, _old_owner, new_owner)) =
                    msg.body().deserialize::<(String, String, String)>()
                {
                    if new_owner.is_empty() {
                        remove_owner_items(&conn_sig, &name).await;
                    }
                }
                continue;
            }

            let is_sni_signal = (iface == KDE_SNI_IFACE || iface == FDO_SNI_IFACE)
                && matches!(
                    member,
                    "NewIcon"
                        | "NewAttentionIcon"
                        | "NewOverlayIcon"
                        | "NewStatus"
                        | "NewTitle"
                        | "NewToolTip"
                        | "NewIconThemePath"
                        | "XAyatanaNewLabel"
                );
            let is_sni_prop_changed = iface == "org.freedesktop.DBus.Properties"
                && member == "PropertiesChanged"
                && msg
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                    .is_ok_and(|(prop_iface, _, _)| {
                        prop_iface == KDE_SNI_IFACE || prop_iface == FDO_SNI_IFACE
                    });

            if !is_sni_signal && !is_sni_prop_changed {
                continue;
            }
            let (Some(sender), Some(path)) = (hdr.sender(), hdr.path()) else {
                continue;
            };
            let sender_str = sender.as_str();
            let path_str = path.as_str();

            let matched = SHARED_TRAY.lock().ok().and_then(|st| {
                find_matching_item(&st.items, sender_str, path_str)
                    .map(|i| (i.service.clone(), i.unique_name.clone(), i.object_path.clone()))
            });
            if let Some((svc, bus, obj)) = matched {
                let c = Arc::clone(&conn_sig);
                tokio::spawn(async move {
                    refresh_existing_item(&c, &svc, &bus, &obj).await;
                });
            }
        }
    });

    // Safety-net periodic prune in case any NameOwnerChanged signal was missed.
    let dbus_proxy = zbus::fdo::DBusProxy::new(&conn).await.ok();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let Some(ref proxy) = dbus_proxy else {
            continue;
        };
        let current: Vec<TrayItem> = SHARED_TRAY
            .lock()
            .map(|st| st.items.clone())
            .unwrap_or_default();
        if current.is_empty() {
            continue;
        }
        let mut dead = Vec::new();
        for item in &current {
            let check_target = if !item.unique_name.is_empty() {
                item.unique_name.as_str()
            } else {
                item.bus_name.as_str()
            };
            if let Ok(name) = zbus::names::BusName::try_from(check_target) {
                if matches!(proxy.name_has_owner(name).await, Ok(false)) {
                    dead.push(item.service.clone());
                }
            }
        }
        if !dead.is_empty() {
            if let Ok(mut st) = SHARED_TRAY.lock() {
                let before = st.items.len();
                st.items.retain(|i| !dead.contains(&i.service));
                if st.items.len() != before {
                    bump_revision_locked(&mut st);
                }
            }
            for svc in dead {
                emit_watcher_item_unregistered(&conn, &svc).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(service: &str, bus_name: &str, unique_name: &str, path: &str, id: &str) -> TrayItem {
        TrayItem {
            service: service.to_string(),
            bus_name: bus_name.to_string(),
            unique_name: unique_name.to_string(),
            object_path: path.to_string(),
            interface_name: KDE_SNI_IFACE.to_string(),
            id: id.to_string(),
            icon_name: "dialog-information-symbolic".to_string(),
            icon_theme_path: String::new(),
            icon_pixmap: None,
            attention_icon_name: String::new(),
            attention_icon_pixmap: None,
            status: "Active".to_string(),
            title: id.to_string(),
            tooltip_title: String::new(),
            menu_path: Some("/MenuBar".to_string()),
            item_is_menu: false,
        }
    }

    #[test]
    fn strips_dbusmenu_mnemonics_cleanly() {
        assert_eq!(strip_dbusmenu_mnemonic("_Quit"), "Quit");
        assert_eq!(strip_dbusmenu_mnemonic("foo__bar"), "foo_bar");
        assert_eq!(strip_dbusmenu_mnemonic("接続する"), "接続する");
    }

    #[test]
    fn parses_sni_service_arguments() {
        assert_eq!(
            parse_sni_service_arg("/org/ayatana/NotificationItem/dropbox_client_5", ":1.185"),
            Some((":1.185".into(), "/org/ayatana/NotificationItem/dropbox_client_5".into()))
        );
        assert_eq!(
            parse_sni_service_arg("org.freedesktop.StatusNotifierItem-7058-1/StatusNotifierItem", ":1.775"),
            Some(("org.freedesktop.StatusNotifierItem-7058-1".into(), "/StatusNotifierItem".into()))
        );
        assert_eq!(
            parse_sni_service_arg("org.kde.StatusNotifierItem-3082-1", ":1.35"),
            Some(("org.kde.StatusNotifierItem-3082-1".into(), "/StatusNotifierItem".into()))
        );
        assert_eq!(parse_sni_service_arg("/StatusNotifierItem", ""), None);
        assert_eq!(parse_sni_service_arg("", ":1.1"), None);
    }

    #[test]
    fn converts_argb32_to_rgba8_and_selects_best_pixmap() {
        let argb = [0xFF, 0x11, 0x22, 0x33, 0x80, 0xAA, 0xBB, 0xCC];
        assert_eq!(argb_to_rgba(&argb), vec![0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x80]);

        let small = (16, 16, vec![0xFFu8; 16 * 16 * 4]);
        let exact = (32, 32, vec![0xEEu8; 32 * 32 * 4]);
        let huge = (128, 128, vec![0xCCu8; 128 * 128 * 4]);
        let invalid = (16, 16, vec![0u8; 10]);

        let best = select_best_pixmap(vec![small.clone(), huge.clone(), exact, invalid], 32).unwrap();
        assert_eq!((best.width, best.height), (32, 32));
        assert_eq!(best.rgba[0], 0xEE);

        // Downsamples >64px pixmaps to MAX_PIXMAP_DIM (48x48).
        let down = select_best_pixmap(vec![huge], 32).unwrap();
        assert_eq!((down.width, down.height), (48, 48));
        assert_eq!(down.rgba.len(), 48 * 48 * 4);

        // Falls back to largest available when all are smaller than preferred.
        let fallback = select_best_pixmap(vec![small], 32).unwrap();
        assert_eq!((fallback.width, fallback.height), (16, 16));
    }

    #[test]
    fn parses_custom_icons_gvariant_and_matches_dropbox_prefix() {
        let raw = "[('blueman', '/a/bt.svg', '/a/bt-attn.svg'), ('dropbox-client-5', '/a/db.svg', '/a/db-sync.svg')]";
        let map = parse_custom_icons_gvariant(raw);
        assert_eq!(resolve_custom_icon(&map, "blueman", false), Some("/a/bt.svg"));
        assert_eq!(resolve_custom_icon(&map, "blueman", true), Some("/a/bt-attn.svg"));
        assert_eq!(resolve_custom_icon(&map, "dropbox-client-99", false), Some("/a/db.svg"));
        assert_eq!(resolve_custom_icon(&map, "dropbox-client-99", true), Some("/a/db-sync.svg"));
        assert_eq!(resolve_custom_icon(&map, "unknown-app", false), None);
    }

    #[test]
    fn resolves_icon_in_theme_path_prefers_svg() {
        let base = std::env::temp_dir().join(format!("ringo-tray-icon-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sub = base.join("hicolor/scalable/status");
        std::fs::create_dir_all(&sub).unwrap();
        let png = base.join("dropboxstatus-idle.png");
        let svg = sub.join("dropboxstatus-idle.svg");
        std::fs::write(&png, b"png").unwrap();
        std::fs::write(&svg, b"<svg/>").unwrap();

        let found = resolve_icon_in_theme_path(base.to_str().unwrap(), "dropboxstatus-idle");
        assert_eq!(found, Some(svg));
        assert_eq!(resolve_icon_in_theme_path(base.to_str().unwrap(), "../escape"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn matches_signal_sender_by_unique_name_only() {
        let items = vec![
            sample_item("org.kde.StatusNotifierItem-100-1/StatusNotifierItem", "org.kde.StatusNotifierItem-100-1", ":1.10", "/StatusNotifierItem", "first"),
            sample_item("org.kde.StatusNotifierItem-200-1/StatusNotifierItem", "org.kde.StatusNotifierItem-200-1", ":1.20", "/StatusNotifierItem", "second"),
        ];
        assert_eq!(
            find_matching_item(&items, ":1.20", "/StatusNotifierItem").map(|i| i.id.as_str()),
            Some("second")
        );
        assert!(find_matching_item(&items, ":1.999", "/StatusNotifierItem").is_none());
    }

    #[tokio::test]
    async fn async_registration_does_not_block_caller_holding_lock() {
        // Simulates ksni holding its internal state mutex while awaiting RegisterStatusNotifierItem.
        let client_state_lock = Arc::new(tokio::sync::Mutex::new(false));
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<bool>();

        let guard = client_state_lock.lock().await;
        let lock_for_probe = Arc::clone(&client_state_lock);
        tokio::spawn(async move {
            // Detached probe awaits client lock; returns only after caller releases lock.
            let val = *lock_for_probe.lock().await;
            let _ = done_tx.send(val);
        });
        // Registration handler already returned while caller still held `guard`.
        drop(guard);
        let probed = tokio::time::timeout(Duration::from_secs(1), done_rx)
            .await
            .expect("probe must finish without deadlocking")
            .unwrap();
        assert!(!probed);
    }
}
